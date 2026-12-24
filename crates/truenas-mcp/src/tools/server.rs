//! The rmcp [`ServerHandler`] implementation for [`AppTools`]: server info,
//! tool listing, and the checks every tool call goes through.

use std::sync::Arc;

use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, Implementation, PaginatedRequestParams,
    ProtocolVersion, ServerCapabilities, Tool,
};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    model::{ListToolsResult, ServerConfig},
    service::RequestContext,
};
use truenas_core::MethodClass;

use super::budget::ResultBudget;
use super::diagnostic::Diagnostic;
use super::handler::AppTools;
use super::schema::close_object_map;
use truenas_frontend::ConfirmDestructive;

/// Hardens a tool's advertised schemas in place: closes the input schema and,
/// when present, the output schema (sets `additionalProperties: false` and an
/// explicit `required` on every object node). Called once per tool by
/// [`AppTools::new`], so `list_tools`, `get_tool` and `call_tool` all read the
/// same closed schemas.
pub(super) fn close_tool_schemas(tool: &mut Tool) {
    close_object_map(Arc::make_mut(&mut tool.input_schema));
    if let Some(output) = tool.output_schema.as_mut() {
        close_object_map(Arc::make_mut(output));
    }
}

fn quoted_keys(keys: &[&str]) -> String {
    keys.iter()
        .map(|key| format!("{key:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn unknown_arguments(tool: &Tool, args: Option<&rmcp::model::JsonObject>) -> Option<String> {
    let args = args?;
    let properties = tool
        .input_schema
        .get("properties")
        .and_then(serde_json::Value::as_object);
    let mut unknown: Vec<_> = args
        .keys()
        .filter(|key| !properties.is_some_and(|p| p.contains_key(*key)))
        .map(String::as_str)
        .collect();
    if unknown.is_empty() {
        return None;
    }
    unknown.sort_unstable();
    let mut allowed: Vec<_> = properties
        .into_iter()
        .flat_map(|p| p.keys())
        .map(String::as_str)
        .collect();
    allowed.sort_unstable();
    Some(format!(
        "{} has unknown arguments: {}. Allowed arguments: {}.",
        tool.name,
        quoted_keys(&unknown),
        allowed.join(", ")
    ))
}

impl AppTools {
    fn instructions(&self) -> String {
        let level = self.identity.access;
        let mode = if self.identity.read_only {
            "read-only (`read_only = true`)"
        } else {
            "read-write (`read_only = false`)"
        };
        let policy = serde_json::json!(self.confirm_destructive);
        let mut text = format!(
            "This unofficial MCP server administers one TrueNAS system through its API. \
             It is running in {mode} mode with `confirm_destructive = {policy}`. \
             The API key's role determines what TrueNAS itself allows."
        );
        text.push_str(
            "\n\nA read looks something up and changes none of the user's data or settings. A write makes a reversible change without data loss or loss of access. \
             A destructive method can lose data or interrupt access. Methods with no known class are treated as destructive.",
        );
        if truenas_core::access::allowed(MethodClass::Write, level) {
            text.push_str(
                "\n\nChanges. Use `dry_run: true` to get `status: preview` without sending the change. \
                 Check the preview against what was asked before sending or confirming. \
                 `status: done` reports a completed request.",
            );
        }
        if truenas_core::access::allowed(MethodClass::Destructive, level) {
            text.push_str("\n\nConfirmation. ");
            text.push_str(match self.confirm_destructive {
                ConfirmDestructive::Auto => {
                    "Destructive methods show a preview in a confirmation form when the client supports form elicitation. \
                     Otherwise they run directly unless `dry_run: true` is set."
                }
                ConfirmDestructive::Require => {
                    "Destructive methods require confirmation via form elicitation. \
                     Without form elicitation, the server returns a `confirmation_required` error. \
                     Use a client with form elicitation or set `confirm_destructive = \"auto\"` or `\"off\"`."
                }
                ConfirmDestructive::Off => {
                    "Destructive methods are sent directly unless you set `dry_run: true`."
                }
            });
        }
        text.push_str(
            "\n\nRaw requests take positional JSON arguments. Use the connected system's method schema to check the arguments it accepts.\
             \n\nLists return `items` and `more`. Where `offset` is supported and `more` is true, advance by the number of items returned.\
             \n\nJob starts return an id. Following a job waits for completion or returns the latest available progress when `wait_secs` runs out.\
             \n\nTool errors are returned as plain text with `hint:` lines. If `outcome_unknown: true` is present, the change may have happened. \
             Read the current state before trying again.",
        );
        text
    }
}

impl ServerHandler for AppTools {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::default();
        // Named explicitly rather than taken from `ProtocolVersion::LATEST`,
        // which follows the SDK and may move past what this server implements.
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
            .with_description(env!("CARGO_PKG_DESCRIPTION"));
        info.instructions = Some(self.instructions());
        info
    }

    /// Advertises the tools available at the configured access level.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the handler builds its response only when the returned future is polled"
    )]
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.advertised.clone())
            .with_ttl_ms(300_000)
            .with_cache_scope(CacheScope::Private))
    }

    /// Runs a tool call through argument checks, confirmation retry handling,
    /// the tool itself and the response budget. An unknown tool name returns
    /// `invalid_params`.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        tracing::info!(tool = %request.name, "call_tool");
        let Some(route) = self.routes.get(&request.name) else {
            return Err(McpError::invalid_params(
                format!("tool {} not found", request.name),
                None,
            ));
        };
        let rules = route.rules;
        let budget = ResultBudget::for_request(rules, &request);
        if rules.takes_arguments
            && let Some(message) = unknown_arguments(&route.tool, request.arguments.as_ref())
        {
            return Ok(budget
                .apply(Diagnostic::usage(message), self.max_response_bytes)?
                .into());
        }
        let mut ctx = ToolCallContext::new(self, request, context);
        let response = match super::confirm::check_retry(&mut ctx, route) {
            Ok(Some(call)) => call.send.await?,
            Ok(None) => {
                if !rules.takes_arguments
                    && let Some(args) = &ctx.arguments
                    && !args.is_empty()
                {
                    let mut keys: Vec<_> = args.keys().map(String::as_str).collect();
                    keys.sort_unstable();
                    let message = format!(
                        "{} takes no arguments. Unknown arguments: {}.",
                        ctx.name,
                        quoted_keys(&keys)
                    );
                    Diagnostic::usage(message).into()
                } else {
                    (route.call)(ctx).await?
                }
            }
            Err(error) => error.diagnostic().result().into(),
        };
        let CallToolResponse::Complete(result) = response else {
            return Ok(response);
        };
        Ok(budget.apply(result, self.max_response_bytes)?.into())
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.routes
            .get(name)
            .filter(|route| route.advertised)
            .map(|route| route.tool.clone())
    }
}

#[cfg(test)]
mod tests;
