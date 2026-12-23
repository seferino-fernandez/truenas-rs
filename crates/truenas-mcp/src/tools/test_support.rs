//! The one test harness for calling MCP tools.
//!
//! Every tool test calls through [`ServerHandler::call_tool`], the path a real
//! request takes, so argument checks, destructive-tool
//! confirmation and the response budget apply exactly as they do in
//! production.

use super::handler::AppTools;
use super::whoami::IdentityClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, Extensions,
    JsonObject, NumberOrString, ProtocolVersion,
};
use rmcp::service::{RequestContext, serve_directly};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::Value;

use truenas_fake::Listener;
use truenas_frontend::Config;

/// The API key every test client sends during login.
pub(crate) const TEST_API_KEY: &str = "test-key";

pub(crate) fn tools_at(base_url: String, max_response_bytes: usize) -> AppTools {
    tools_with_config(&session_config(base_url), max_response_bytes)
}

fn session_config(base_url: String) -> Config {
    let file = tempfile::NamedTempFile::new().unwrap();
    let env = truenas_frontend::MapEnv::new()
        .with("TRUENAS_BASE_URL", base_url)
        .with("TRUENAS_USERNAME", "configured-login")
        .with("TRUENAS_API_KEY", TEST_API_KEY);
    Config::load_with_env(
        Some(file.path()),
        &truenas_frontend::ConfigOverrides::default(),
        &env,
    )
    .unwrap()
}

pub(super) fn fake_config(listener: &Listener) -> (Config, tempfile::NamedTempFile) {
    let mut config = session_config(listener.base_url.clone());
    let ca = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(ca.path(), &listener.ca_pem).unwrap();
    config.trust = truenas_core::Trust::ca_file(ca.path()).unwrap();
    (config, ca)
}

pub(super) fn tools_with_config(config: &Config, max_response_bytes: usize) -> AppTools {
    AppTools::new(IdentityClient::new(config).unwrap(), max_response_bytes)
}

/// A request context for a local stdio client. Confirmation is skipped unless
/// [`confirmable`] marks it. The connection serving the peer closes on return.
pub(crate) fn context(tools: &AppTools) -> RequestContext<RoleServer> {
    let (server_transport, _client_transport) = tokio::io::duplex(4096);
    let running = serve_directly::<RoleServer, _, _, _, _>(tools.clone(), server_transport, None);
    let mut context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
    context.extensions = Extensions::default();
    context
}

/// Marks `context` as coming from a client that can answer a confirmation:
/// protocol 2026-07-28 with form elicitation.
pub(crate) fn confirmable(mut context: RequestContext<RoleServer>) -> RequestContext<RoleServer> {
    context
        .meta
        .set_protocol_version(ProtocolVersion::V_2026_07_28);
    context
        .meta
        .set_client_capabilities(ClientCapabilities::builder().enable_elicitation().build());
    context
}

/// `arguments` as the object a tool call carries.
pub(crate) fn arguments(arguments: Value) -> JsonObject {
    let Value::Object(object) = arguments else {
        panic!("tool arguments are an object");
    };
    object
}

/// Calls tool `name` through [`ServerHandler::call_tool`].
pub(crate) async fn call(
    tools: &AppTools,
    name: &str,
    arguments: Value,
) -> Result<CallToolResponse, McpError> {
    ServerHandler::call_tool(
        tools,
        CallToolRequestParams::new(name.to_string()).with_arguments(self::arguments(arguments)),
        context(tools),
    )
    .await
}

/// Calls tool `name` over stdio and returns its result, panicking on a
/// protocol error or a response that is not complete.
pub(crate) async fn call_tool(tools: &AppTools, name: &str, arguments: Value) -> CallToolResult {
    complete(call(tools, name, arguments).await)
}

/// The result a [`call`] completed with, panicking on a protocol error or a
/// response that is not complete.
pub(crate) fn complete(response: Result<CallToolResponse, McpError>) -> CallToolResult {
    let response = response.unwrap_or_else(|error| panic!("tools/call is answered: {error:?}"));
    if let CallToolResponse::Complete(result) = response {
        result
    } else {
        panic!("expected a complete response, got {response:?}")
    }
}

/// The text of a result's first content block.
pub(crate) fn first_text(result: &CallToolResult) -> &str {
    result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map_or("", |text| text.text.as_str())
}

pub(super) fn ok_payload(result: &CallToolResult) -> Value {
    assert_eq!(result.is_error, Some(false), "{result:?}");
    assert!(result.structured_content.is_none());
    assert_eq!(result.content.len(), 1);
    serde_json::from_str(first_text(result)).unwrap()
}

pub(super) fn error_text(result: &CallToolResult) -> &str {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert!(result.structured_content.is_none());
    assert_eq!(result.content.len(), 1);
    first_text(result)
}

pub(super) fn error_kind(result: &CallToolResult) -> &str {
    let text = error_text(result);
    text.split_once(':').map_or(text, |(kind, _)| kind)
}

pub(super) fn error_message(result: &CallToolResult) -> &str {
    let text = error_text(result);
    let first_line = text.lines().next().unwrap_or("");
    first_line
        .split_once(": ")
        .map_or(first_line, |(_, msg)| msg)
}

pub(super) fn error_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}: ");
    text.lines()
        .skip(1)
        .find_map(|line| line.strip_prefix(&prefix))
}

pub(super) fn error_hints(text: &str) -> Vec<&str> {
    text.lines()
        .skip(1)
        .filter_map(|line| line.strip_prefix("hint: "))
        .collect()
}
