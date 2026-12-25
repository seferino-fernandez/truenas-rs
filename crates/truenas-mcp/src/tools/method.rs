//! Read one service's live schema and return only the requested method.

use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use truenas_core::{Client, MethodClass};
use truenas_frontend::unexpected_response;

use super::{AppTools, ToolCallContext, diagnostic::Diagnostic, schema_for_type};

#[derive(Deserialize, JsonSchema)]
struct Arguments {
    method: String,
}

#[derive(Deserialize)]
struct Entry {
    accepts: Vec<Value>,
    job: bool,
}

#[derive(Serialize)]
struct Description<'a> {
    method: &'a str,
    accepts: Vec<Value>,
    job: bool,
    class: String,
    described_api_version: Option<String>,
    client_api_version: &'a str,
    notes: [&'static str; 2],
}

pub(super) fn routes() -> [super::Route; 1] {
    [super::Rules::fixed("core.get_methods").route(
        "truenas_describe_method",
        (
            "Describe a method",
            "Read a method's argument schema from the connected system before making a raw call.",
        ),
        schema_for_type::<Arguments>(),
        |ctx| Box::pin(async move { Ok(run(ctx).await.into()) }),
    )]
}

async fn run(ctx: ToolCallContext<'_, AppTools>) -> CallToolResult {
    let arguments = Value::Object(ctx.arguments.unwrap_or_default());
    let Ok(Arguments { method }) = serde_json::from_value(arguments) else {
        return Diagnostic::usage("Supply a method name.".into());
    };
    let Some((service, _)) = method
        .rsplit_once('.')
        .filter(|(service, name)| !service.is_empty() && !name.is_empty())
    else {
        return Diagnostic::usage("Supply a method name including its service.".into());
    };
    let identity = &ctx.service.identity;
    let Entry { accepts, job } = match Entry::read(&identity.client, service, &method).await {
        Ok(Some(entry)) => entry,
        Ok(None) => return Diagnostic::method_not_listed().result(),
        Err(error) => return Diagnostic::from(error).result(),
    };
    let described_api_version = identity
        .client
        .served_api_versions()
        .await
        .and_then(|mut versions| versions.pop());
    let version_note = if described_api_version.is_some() {
        "The schema describes this release's newest API version, even when the client uses an older version."
    } else {
        "The schema describes this release's newest API version. That version could not be read."
    };
    super::ok_json(&Description {
        method: &method,
        accepts,
        job,
        class: MethodClass::lookup(&method)
            .map_or_else(|| "unknown".into(), |class| class.to_string()),
        described_api_version,
        client_api_version: &identity.api_version,
        notes: [
            "Only methods this key's role may call are listed. TrueNAS can omit callable methods.",
            version_note,
        ],
    })
}

impl Entry {
    async fn read(
        client: &Client,
        service: &str,
        method: &str,
    ) -> truenas_core::Result<Option<Self>> {
        let mut methods = client
            .call("core.get_methods", [service])
            .decode::<Map<String, Value>>()
            .send()
            .await?;
        methods
            .remove(method)
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_decode| unexpected_response("core.get_methods", Some(method)))
    }
}
