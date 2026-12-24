//! Enforce the serialized response byte budget on MCP tool results.

use rmcp::ErrorData;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use serde::Deserialize;
use serde_json::Value;
use truenas_core::MethodClass;

use super::diagnostic::Diagnostic;

const RAISE_LIMIT: &str = "Ask the server operator to raise max_response_bytes.";
const RAW_READ_HINT: &str =
    "Narrow the result with the method's own arguments or raise max_response_bytes.";

pub(super) const LIST_HINT: &str =
    "Narrow the list with filter and limit or raise max_response_bytes.";

pub(super) enum ResultBudget {
    Raw(MethodClass),
    List(&'static str),
    Fixed,
}

impl ResultBudget {
    pub(super) fn for_request(rules: super::Rules, request: &CallToolRequestParams) -> Self {
        if matches!(rules.method, super::Method::FromArguments { .. })
            && let Some(method) = request
                .arguments
                .as_ref()
                .and_then(|a| a.get("method"))
                .and_then(Value::as_str)
        {
            Self::Raw(MethodClass::of(method))
        } else if let Some(hint) = rules.list_hint {
            Self::List(hint)
        } else {
            Self::Fixed
        }
    }

    pub(super) fn apply(
        &self,
        result: CallToolResult,
        limit: usize,
    ) -> Result<CallToolResult, ErrorData> {
        let text = result
            .content
            .first()
            .and_then(|block| block.as_text())
            .ok_or_else(|| ErrorData::internal_error("Tool result has no text content.", None))?
            .text
            .as_str();
        let size = text.len();
        if size <= limit {
            return Ok(result);
        }
        if result.is_error == Some(true) {
            return Ok(Diagnostic::shorten_error_text(text, limit));
        }
        Ok(self.oversized(size, limit, || is_done(text)))
    }

    /// Calls `done` only when the message depends on it: never for list tools or raw reads.
    fn oversized(&self, size: usize, limit: usize, done: impl Fn() -> bool) -> CallToolResult {
        let mut message = format!("The {size}-byte result exceeds max_response_bytes ({limit}).");
        let hint = match self {
            Self::List(hint) => hint,
            Self::Raw(MethodClass::Read) => RAW_READ_HINT,
            Self::Raw(_) | Self::Fixed if done() => {
                message.push_str(" The call was sent and completed. Only its result was too large to return. Do not send it again.");
                RAISE_LIMIT
            }
            Self::Raw(_) | Self::Fixed => RAISE_LIMIT,
        };
        Diagnostic::oversized(message, hint)
    }
}

/// Whether the result reports a completed request, read without building the rest of it.
fn is_done(text: &str) -> bool {
    #[derive(Deserialize)]
    struct Envelope<'a> {
        status: &'a str,
    }

    serde_json::from_str::<Envelope<'_>>(text).is_ok_and(|envelope| envelope.status == "done")
}

#[cfg(test)]
mod tests;
