//! MCP tool implementations for the TRUENAS API.

use std::sync::Arc;

use rmcp::handler::server::{common::schema_for_type, tool::ToolCallContext};
use rmcp::model::Tool;

mod budget;
mod call;
mod confirm;
mod dataset;
mod diagnostic;
mod handler;
mod job;
mod list;
mod method;
mod nfs_share;
mod pool;
mod schema;
mod server;
mod service;
mod smb_share;
mod snapshot;
mod system;
#[cfg(test)]
pub(crate) mod test_support;
mod whoami;
mod write;

pub(crate) use handler::AppTools;
pub(crate) use whoami::IdentityClient;

use truenas_core::MethodClass;

#[derive(Clone, Copy)]
enum Method {
    Fixed(&'static str),
    Session,
    FromArguments { access: MethodClass },
}

#[derive(Clone, Copy)]
struct Rules {
    method: Method,
    list_hint: Option<&'static str>,
    takes_arguments: bool,
}

type Handler = Arc<dyn for<'a> Fn(ToolCallContext<'a, AppTools>) -> Reply<'a> + Send + Sync>;

#[derive(Clone)]
struct Route {
    rules: Rules,
    tool: Tool,
    advertised: bool,
    call: Handler,
}

type Reply<'a> = std::pin::Pin<
    Box<dyn Future<Output = Result<rmcp::model::CallToolResponse, rmcp::ErrorData>> + Send + 'a>,
>;

impl Rules {
    fn fixed(method: &'static str) -> Self {
        Self {
            method: Method::Fixed(method),
            list_hint: None,
            takes_arguments: true,
        }
    }

    fn class(self) -> MethodClass {
        match self.method {
            Method::Fixed(method) => MethodClass::of(method),
            Method::Session => MethodClass::Read,
            Method::FromArguments { access } => access,
        }
    }

    fn confirmable(self) -> bool {
        matches!(self.method, Method::FromArguments { .. }) || self.class() != MethodClass::Read
    }

    fn route(
        self,
        name: &'static str,
        (title, description): (&'static str, &'static str),
        input: Arc<rmcp::model::JsonObject>,
        run: impl for<'a> Fn(ToolCallContext<'a, AppTools>) -> Reply<'a> + Send + Sync + 'static,
    ) -> Route {
        use rmcp::model::ToolAnnotations;
        let class = self.class();
        let description = match class {
            MethodClass::Write => format!("{description} (write)"),
            MethodClass::Destructive => format!(
                "{description} With confirmation enabled, destructive calls request confirmation with a preview before sending. (destructive)"
            ),
            MethodClass::Read => description.to_owned(),
            _ => format!("{description} ({class})"),
        };
        let tool = Tool::new(name, description, input)
            .with_title(title)
            .with_annotations(
                ToolAnnotations::with_title(title)
                    .read_only(class == MethodClass::Read)
                    .destructive(class == MethodClass::Destructive)
                    .idempotent(false)
                    .open_world(false),
            );
        Route {
            rules: self,
            tool,
            advertised: false,
            call: Arc::new(run),
        }
    }
}

pub(super) fn ok_json<R: serde::Serialize>(value: &R) -> rmcp::model::CallToolResult {
    match serde_json::to_string(value) {
        Ok(text) => {
            rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(text)])
        }
        Err(error) => diagnostic::Diagnostic::from(truenas_core::Error::from(
            std::io::Error::other(format!("failed to serialize tool result: {error}")),
        ))
        .result(),
    }
}

fn read_result<R: serde::Serialize>(
    result: truenas_core::Result<R>,
) -> rmcp::model::CallToolResponse {
    match result {
        Ok(value) => ok_json(&value),
        Err(error) => diagnostic::Diagnostic::from(error).result(),
    }
    .into()
}
