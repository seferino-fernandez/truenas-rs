//! Registration and preview handling for typed writes.
use super::{
    AppTools, ToolCallContext,
    confirm::{self, Envelope},
    diagnostic::Diagnostic,
    schema_for_type,
};
use rmcp::{
    ErrorData,
    model::{CallToolResponse, CallToolResult},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use truenas_frontend::changes::{TypedChange, TypedJob};

#[derive(Deserialize, JsonSchema)]
pub(super) struct Flags {
    #[serde(default)]
    pub(super) dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
struct WriteArgs<T> {
    #[serde(flatten)]
    data: T,
    #[serde(flatten)]
    flags: Flags,
}

fn input_schema<T: JsonSchema + 'static>() -> std::sync::Arc<rmcp::model::JsonObject> {
    let mut input = schema_for_type::<WriteArgs<T>>();
    let map = std::sync::Arc::make_mut(&mut input);
    // The tool carries the operation description. Only its fields describe its arguments.
    map.remove("description");
    map.insert("title".into(), json!(T::schema_name()));
    input
}

fn parse_write_args<T: DeserializeOwned>(
    ctx: &ToolCallContext<'_, AppTools>,
    usage: &str,
) -> Result<WriteArgs<T>, Box<Diagnostic>> {
    let usage = format!("{usage} Optionally supply dry_run.");
    arguments(
        Value::Object(ctx.arguments.clone().unwrap_or_default()),
        &usage,
    )
}

async fn dispatch_write<T, C, R, F>(
    ctx: ToolCallContext<'_, AppTools>,
    call: C,
    dry_run: bool,
    send: impl FnOnce(C) -> F,
) -> Result<CallToolResponse, ErrorData>
where
    C: AsRef<truenas_core::Call<T>>,
    R: Serialize,
    F: Future<Output = Result<Envelope<R>, Box<Diagnostic>>> + Send + 'static,
{
    confirm::dispatch(ctx, call, dry_run, move |call| {
        let outcome = send(call);
        async move { Ok(response(outcome.await).into()) }
    })
    .await
}

pub(super) fn route<C>(
    name: &'static str,
    title: &'static str,
    description: &'static str,
) -> super::Route
where
    C: TypedChange + DeserializeOwned + JsonSchema,
{
    super::Rules::fixed(C::METHOD).route(name, (title, description), input_schema::<C>(), |ctx| {
        Box::pin(run_change::<C>(ctx))
    })
}

pub(super) fn job_route<J>(
    name: &'static str,
    title: &'static str,
    description: &'static str,
) -> super::Route
where
    J: TypedJob + DeserializeOwned + JsonSchema,
{
    super::Rules::fixed(J::METHOD).route(name, (title, description), input_schema::<J>(), |ctx| {
        Box::pin(run_job::<J>(ctx))
    })
}

async fn run_change<C>(ctx: ToolCallContext<'_, AppTools>) -> Result<CallToolResponse, ErrorData>
where
    C: TypedChange + DeserializeOwned,
{
    let args: WriteArgs<C> = match parse_write_args(&ctx, C::USAGE) {
        Ok(args) => args,
        Err(error) => return Ok(error.result().into()),
    };
    let prepared = args.data.prepare(&ctx.service.identity.client);
    dispatch_write(ctx, prepared, args.flags.dry_run, |prepared| async move {
        let outcome = prepared
            .send()
            .await
            .map_err(|error| Box::new(Diagnostic::from(error)))?;
        Ok(Envelope::Done {
            result: outcome.output,
            notes: outcome
                .notes
                .iter()
                .map(|note| note.render(|_| "truenas_start_service".into()))
                .collect(),
        })
    })
    .await
}

async fn run_job<J>(ctx: ToolCallContext<'_, AppTools>) -> Result<CallToolResponse, ErrorData>
where
    J: TypedJob + DeserializeOwned,
{
    let args: WriteArgs<J> = match parse_write_args(&ctx, J::USAGE) {
        Ok(args) => args,
        Err(error) => return Ok(error.result().into()),
    };
    let job = args.data.prepare(&ctx.service.identity.client);
    dispatch_write(ctx, job, args.flags.dry_run, |job| async move {
        let id = job
            .start_only()
            .await
            .map_err(|error| Box::new(Diagnostic::from(error)))?;
        Ok(Envelope::Done {
            result: id,
            notes: vec![format!(
                "Use truenas_follow_job with id {id} to follow this job. Only a full-admin key can follow it later."
            )],
        })
    })
    .await
}

pub(super) fn arguments<T: DeserializeOwned>(
    args: Value,
    usage: &str,
) -> Result<T, Box<Diagnostic>> {
    serde_json::from_value(args).map_err(|_invalid| Diagnostic::invalid_usage(usage.into()).into())
}

pub(super) fn response<R: Serialize>(
    outcome: Result<Envelope<R>, Box<Diagnostic>>,
) -> CallToolResult {
    match outcome {
        Ok(envelope) => super::ok_json(&envelope),
        Err(error) => error.result(),
    }
}
