//! Bounded waits on the job feed of the server's shared connection.

use std::time::Duration;

use rmcp::{
    ErrorData, RoleServer,
    model::{CallToolResponse, ProgressNotificationParam},
    service::RequestContext,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use truenas_core::{Client, Error, Job, JobHandle, JobId, JobState, query::Queryable};

use super::{AppTools, ToolCallContext, diagnostic::Diagnostic, schema_for_type};

#[derive(Deserialize, JsonSchema)]
struct Arguments {
    id: JobId,
    #[serde(default = "default_wait")]
    #[schemars(range(max = 300))]
    wait_secs: u32,
}

fn default_wait() -> u32 {
    20
}

#[derive(Serialize)]
struct FollowResult {
    id: JobId,
    /// The last reported state, or null if the lookup has not answered.
    state: Option<JobState>,
    /// Completion percentage, when supplied.
    percent: Option<i64>,
    /// Progress description, when supplied.
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Diagnostic>,
}

pub(super) fn routes() -> [super::Route; 4] {
    [
        route(),
        list_route(),
        show_route(),
        super::write::route::<truenas_frontend::changes::AbortJob>(
            "truenas_abort_job",
            "Request a job abort",
            "Ask TrueNAS to abort a job. This is a request and the work may carry on or be left partly done.",
        ),
    ]
}

fn route() -> super::Route {
    super::Rules::fixed("core.get_jobs").route(
        "truenas_follow_job",
        (
            "Follow a job",
            "Wait for a job to finish or return its latest progress after wait_secs. Cancelling the wait leaves the job running.",
        ),
        schema_for_type::<Arguments>(),
        |ctx| Box::pin(run(ctx)),
    )
}

async fn run(ctx: ToolCallContext<'_, AppTools>) -> Result<CallToolResponse, ErrorData> {
    let Ok(args) =
        serde_json::from_value::<Arguments>(Value::Object(ctx.arguments.unwrap_or_default()))
    else {
        return Ok(Diagnostic::usage(
            "Supply a numeric job id and an optional wait_secs from 0 to 300.".into(),
        )
        .into());
    };
    if args.wait_secs > 300 {
        return Ok(Diagnostic::usage("wait_secs must be at most 300.".into()).into());
    }
    let client = &ctx.service.identity.client;
    let request = &ctx.request_context;
    tokio::select! {
        biased;
        () = request.ct.cancelled() => Err(ErrorData::new(rmcp::model::ErrorCode(-32800), "Request cancelled.", None)),
        result = follow(args, client, request) => result,
    }
}

async fn follow(
    args: Arguments,
    client: &Client,
    request: &RequestContext<RoleServer>,
) -> Result<CallToolResponse, ErrorData> {
    let deadline = tokio::time::sleep(Duration::from_secs(args.wait_secs.into())).deadline();
    let mut reply = FollowResult {
        id: args.id,
        state: None,
        percent: None,
        description: None,
        result: None,
        error: None,
    };
    let jobs = client.jobs();
    let lookup = jobs.follow(args.id);
    // A zero wait reads one snapshot. A positive wait shares its deadline
    // between acquiring that snapshot and observing subsequent reports.
    let snapshot = if args.wait_secs == 0 {
        lookup.await
    } else {
        match tokio::time::timeout_at(deadline, lookup).await {
            Ok(snapshot) => snapshot,
            Err(_) => return Ok(super::ok_json(&reply).into()),
        }
    };
    let mut job = match snapshot {
        Ok(job) => job,
        Err(error) => return Ok(Diagnostic::from(error).result().into()),
    };
    let completed = tokio::time::timeout_at(deadline, observe(&mut job, request)).await;
    let progress = job.latest();
    let outcome = match completed {
        Ok(result) => Some(result?),
        Err(_)
            if matches!(
                progress.state,
                JobState::Success | JobState::Failed | JobState::Aborted
            ) =>
        {
            Some(job.wait().await)
        }
        Err(_) => None,
    };
    reply.state = Some(progress.state);
    reply.percent = progress.percent;
    reply.description = progress.description;
    match outcome {
        Some(Ok(value)) => reply.result = Some(value),
        Some(Err(
            error @ (Error::JobAborted | Error::JobFailed(_) | Error::InvalidArguments(_)),
        )) => reply.error = Some(error.into()),
        Some(Err(error)) => return Ok(Diagnostic::from(error).result().into()),
        None => {}
    }
    Ok(super::ok_json(&reply).into())
}

async fn observe(
    job: &mut JobHandle<Value>,
    request: &RequestContext<RoleServer>,
) -> Result<truenas_core::Result<Value>, ErrorData> {
    if let Some(token) = request.meta.get_progress_token() {
        let mut last = None;
        while let Some(report) = job.progress().await {
            let progress = match report {
                Ok(progress) => progress,
                Err(error) => return Ok(Err(error)),
            };
            let Some(percent) = progress
                .percent
                .filter(|p| last.is_none_or(|previous| *p > previous))
            else {
                continue;
            };
            let amount = serde_json::Number::from(percent)
                .as_f64()
                .ok_or_else(|| ErrorData::internal_error("Invalid job percentage.", None))?;
            let mut note = ProgressNotificationParam::new(token.clone(), amount).with_total(100.0);
            if let Some(text) = progress.description {
                note = note.with_message(text);
            }
            request.peer.notify_progress(note).await.map_err(|_send| {
                ErrorData::internal_error("Could not deliver job progress.", None)
            })?;
            last = Some(percent);
        }
    }
    Ok(job.wait().await)
}

fn list_route() -> super::Route {
    super::list::route::<Job>(
        "truenas_list_jobs",
        "List jobs",
        "List jobs visible to this key with their progress and results. Narrow with filter, sort, limit and offset.",
    )
}

#[derive(Deserialize, JsonSchema)]
struct Target {
    id: JobId,
}

fn show_route() -> super::Route {
    super::Rules::fixed(Job::METHOD).route(
        "truenas_get_job",
        (
            "Show a job",
            "Read a visible job by id, including its progress, times and result.",
        ),
        schema_for_type::<Target>(),
        |ctx| Box::pin(show(ctx)),
    )
}

async fn show(ctx: ToolCallContext<'_, AppTools>) -> Result<CallToolResponse, ErrorData> {
    let args = Value::Object(ctx.arguments.unwrap_or_default());
    let target: Target = match super::write::arguments(args, "Supply a numeric job id.") {
        Ok(target) => target,
        Err(error) => return Ok(error.result().into()),
    };
    let client = &ctx.service.identity.client;
    Ok(match client.jobs().get(target.id).await {
        Ok(job) => super::ok_json(&job),
        Err(error) => Diagnostic::from(error).result(),
    }
    .into())
}
