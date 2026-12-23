//! The raw-call tool.

use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{CallToolResponse, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use truenas_core::{Call, MethodClass, access};

use super::{
    AppTools, ToolCallContext,
    confirm::{self, Envelope},
    diagnostic::Diagnostic,
    schema_for_type,
};

#[derive(Deserialize, JsonSchema)]
struct Arguments {
    method: String,
    #[serde(default)]
    params: Vec<Value>,
    #[serde(flatten)]
    flags: super::write::Flags,
}

pub(super) fn route(access: MethodClass) -> super::Route {
    let read_only = !access::allowed(MethodClass::Write, access);
    let destructive = access::allowed(MethodClass::Destructive, access);
    let title = "Call a TrueNAS method";
    let description = match access {
        MethodClass::Read => {
            "Call a read method by name with positional JSON arguments. Job methods return an id immediately for truenas_follow_job."
        }
        MethodClass::Write => {
            "Call a read or write method by name. Use dry_run to preview a change. Job methods return an id immediately for truenas_follow_job. (write)"
        }
        MethodClass::Destructive => {
            "Call a method by name. Use dry_run to preview it. With confirmation enabled, destructive and unknown methods show the preview first. Job methods return an id immediately for truenas_follow_job. (destructive)"
        }
        _ => "Call a method permitted by the configured access mode.",
    };
    let tool = Tool::new("truenas_call", description, schema_for_type::<Arguments>())
        .with_title(title)
        .with_annotations(
            ToolAnnotations::with_title(title)
                .read_only(read_only)
                .destructive(destructive)
                .idempotent(false)
                .open_world(true),
        );
    super::Route {
        rules: super::Rules {
            method: super::Method::FromArguments { access },
            list_hint: None,
            takes_arguments: true,
        },
        tool,
        advertised: false,
        call: Arc::new(|context| Box::pin(run(context))),
    }
}

async fn run(ctx: ToolCallContext<'_, AppTools>) -> Result<CallToolResponse, ErrorData> {
    let server = ctx.service;
    let Ok(args) = serde_json::from_value::<Arguments>(Value::Object(
        ctx.arguments.clone().unwrap_or_default(),
    )) else {
        return Ok(Diagnostic::usage("Supply method as a string, params as an optional array and dry_run as an optional boolean.".into()).into());
    };
    if matches!(args.method.as_str(), "core.subscribe" | "core.unsubscribe") {
        return Ok(Diagnostic::usage(
            "Subscriptions require an event consumer. Events have nowhere to go through this tool."
                .into(),
        )
        .into());
    }
    let client = &server.identity.client;
    let call = client.call(args.method, args.params);
    confirm::dispatch(ctx, call, args.flags.dry_run, send).await
}

pub(super) async fn send(call: Call<Value>) -> Result<CallToolResponse, ErrorData> {
    Ok(match call.send().await {
        Ok(result) => super::ok_json(&Envelope::Done {
            result,
            notes: Vec::new(),
        }),
        Err(error) => Diagnostic::from(error).result(),
    }
    .into())
}
