//! Redacted plain-text diagnostics for MCP tool failures.

use rmcp::model::{CallToolResult, ContentBlock};
use serde::{Deserialize, Serialize};
use truenas_core::{Error, ErrorKind};
use truenas_frontend::changes::ChangeError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum McpKind {
    Config,
    Usage,
    ConfirmationInvalid,
    ResponseTooLarge,
    MethodNotListed,
    #[serde(untagged)]
    Client(ErrorKind),
}

impl McpKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Client(kind) => kind.as_str(),
            Self::Config => truenas_frontend::CONFIG_ERROR_KIND,
            Self::Usage => "usage",
            Self::ConfirmationInvalid => "confirmation_invalid",
            Self::ResponseTooLarge => "response_too_large",
            Self::MethodNotListed => "method_not_listed",
        }
    }
}

impl From<ErrorKind> for McpKind {
    fn from(kind: ErrorKind) -> Self {
        Self::Client(kind)
    }
}

const CHANGE_SENT: &str = "change_sent: true";
const OUTCOME_UNKNOWN: &str = "outcome_unknown: true";

pub(super) const UNKNOWN_OUTCOME_WARNING: &str =
    " The change may have happened. Read the current state before sending it again.";

#[derive(Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct Diagnostic(truenas_frontend::Diagnostic<McpKind>);

impl Diagnostic {
    fn new(kind: McpKind, message: String) -> Self {
        Self(truenas_frontend::Diagnostic::new(kind, message))
    }

    fn from_client_error(error: &Error) -> Self {
        let mut diagnostic = truenas_frontend::Diagnostic::from_client_error(error);
        if matches!(error, Error::ConfirmationRequired { .. }) {
            diagnostic.hints.push(
                "Use a client with form elicitation, or set confirm_destructive = \"auto\" or \"off\"."
                    .into(),
            );
        }
        if let Error::JobFollowFailed { job, .. } = error {
            diagnostic.message = format!(
                "{}. Use truenas_follow_job with id {job}.{UNKNOWN_OUTCOME_WARNING}",
                diagnostic.message
            );
        } else if diagnostic.outcome_unknown {
            diagnostic.message.push_str(UNKNOWN_OUTCOME_WARNING);
        } else if matches!(error, Error::LoginFailed(_)) {
            diagnostic.hints.push(
                "Ask the server operator to check the login credentials and the user's administrative role."
                    .into(),
            );
        }
        Self(diagnostic)
    }

    pub(super) fn pending_limit(wait: std::time::Duration, mut diagnostic: Self) -> Self {
        diagnostic.0.message =
            "Too many confirmations are pending. Nothing was sent. Try again shortly.".into();
        diagnostic.0.retryable = true;
        diagnostic.0.retry_after_secs = Some(
            wait.as_secs()
                .saturating_add(u64::from(wait.subsec_nanos() != 0)),
        );
        diagnostic
    }

    pub(super) fn method_not_listed() -> Self {
        Self::new(
            McpKind::MethodNotListed,
            "The method does not exist, the key may not call it, or TrueNAS left it out of the list."
                .into(),
        )
    }

    pub(super) fn confirmation_invalid() -> Self {
        let mut diagnostic = Self::new(
            McpKind::ConfirmationInvalid,
            "Invalid confirmation state.".into(),
        );
        diagnostic.0.hints.push("call the tool again".into());
        diagnostic
    }

    pub(super) fn render_text(&self) -> String {
        let d = &self.0;
        let mut lines = vec![format!("{}: {}", d.kind.as_str(), d.message)];
        if let Some(method) = &d.method {
            lines.push(format!("method: {method}"));
        }
        if let Some(errname) = &d.errname {
            lines.push(format!("errname: {errname}"));
        }
        if let Some(resource) = d.resource {
            lines.push(format!("resource: {resource}"));
        }
        if let Some(id) = &d.id {
            lines.push(format!("id: {id}"));
        }
        if let Some(job) = d.job {
            lines.push(format!("job: {job}"));
        }
        if let Some(fingerprint) = &d.fingerprint {
            lines.push(format!("fingerprint: {fingerprint}"));
        }
        if d.change_sent {
            lines.push(CHANGE_SENT.into());
        }
        if d.outcome_unknown {
            lines.push(OUTCOME_UNKNOWN.into());
        }
        if d.retryable {
            lines.push("retryable: true".into());
        }
        if let Some(wait) = d.retry_after_secs {
            lines.push(format!("retry_after_secs: {wait}"));
        }
        for hint in &d.hints {
            lines.push(format!("hint: {hint}"));
        }
        lines.join("\n")
    }

    pub(super) fn result(&self) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(self.render_text())])
    }

    pub(super) fn invalid_usage(message: String) -> Self {
        Self::new(McpKind::Usage, message)
    }

    pub(super) fn usage(message: String) -> CallToolResult {
        let diagnostic = Self::invalid_usage(message);
        diagnostic.result()
    }

    pub(super) fn oversized(message: String, hint: &str) -> CallToolResult {
        let mut diagnostic = Self::new(McpKind::ResponseTooLarge, message);
        diagnostic.0.hints.push(hint.into());
        diagnostic.result()
    }

    /// Cuts the text to `limit` bytes. What says whether a change was sent is kept, because
    /// without it a caller could send the change twice.
    pub(super) fn shorten_error_text(text: &str, limit: usize) -> CallToolResult {
        const SHORTENED: &str = " [shortened]";
        if text.len() <= limit {
            return CallToolResult::error(vec![ContentBlock::text(text)]);
        }
        let mut kept = vec![SHORTENED];
        kept.extend(
            [CHANGE_SENT, OUTCOME_UNKNOWN]
                .into_iter()
                .filter(|flag| text.lines().any(|line| line == *flag)),
        );
        if kept.contains(&CHANGE_SENT) {
            // A sent change puts its context in the last hint.
            kept.extend(text.lines().last());
        }
        let suffix = kept.join("\n");
        let available = limit.saturating_sub(suffix.len());
        let cut = text.floor_char_boundary(available.min(text.len()));
        let prefix = text.get(..cut).unwrap_or_default();
        let mut shortened = format!("{prefix}{suffix}");
        if shortened.len() > limit {
            let hard = shortened.floor_char_boundary(limit);
            shortened.truncate(hard);
        }
        CallToolResult::error(vec![ContentBlock::text(shortened)])
    }
}

impl From<Error> for Diagnostic {
    fn from(error: Error) -> Self {
        Self::from_client_error(&error)
    }
}

impl From<ChangeError> for Diagnostic {
    fn from(error: ChangeError) -> Self {
        Self(truenas_frontend::Diagnostic::from_change_error_with(
            &error,
            |cause| Self::from_client_error(cause).0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use truenas_core::Resource;

    use super::*;

    #[tokio::test]
    async fn untrusted_certificate_diagnostic_keeps_sha256_fingerprint() {
        let server = truenas_fake::Fake::default()
            .listen(truenas_fake::Leaf::OtherHost)
            .await
            .unwrap();
        let Err(error) = truenas_core::Client::builder(&server.base_url, "rs-admin", "test-key")
            .trust(truenas_core::Trust::CaPem(server.ca_pem))
            .connect()
            .await
        else {
            panic!("expected the certificate for a different host to be rejected");
        };
        let Error::UntrustedCertificate { sha256, .. } = &error else {
            panic!("expected certificate details: {error}");
        };
        let expected = sha256.to_string();
        assert!(Diagnostic::from(error).render_text().contains(&expected));
        assert!(server.task.await.unwrap().is_err());
    }

    #[test]
    fn oversized_error_text_is_shortened_within_limit() {
        let diagnostic = Diagnostic::from(Error::NotFound {
            resource: Resource::Service,
            id: "s".repeat(2048).into(),
        });
        let result = Diagnostic::shorten_error_text(&diagnostic.render_text(), 1024);
        assert_eq!(result.is_error, Some(true));
        assert!(result.structured_content.is_none());
        let text = &result.content[0].as_text().unwrap().text;
        assert!(text.len() <= 1024);
        assert!(text.starts_with("not_found:"));
        assert!(text.ends_with("[shortened]"));
    }

    #[test]
    fn failed_first_lookup_names_the_job_and_follow_tool() {
        let diagnostic = Diagnostic::from(Error::JobFollowFailed {
            job: truenas_core::JobId::from(854),
            source: Box::new(Error::RateLimited {
                retry_after: std::time::Duration::from_secs(60),
            }),
        });
        let text = diagnostic.render_text();
        assert!(text.starts_with("job_follow_failed:"));
        assert!(text.contains("job 854 was started"));
        assert!(text.contains("Use truenas_follow_job with id 854."));
        assert!(text.contains("outcome_unknown: true"));
        assert!(text.contains(
            "The change may have happened. Read the current state before sending it again."
        ));
    }

    #[test]
    fn after_change_error_sets_change_sent_and_adds_context_hint() {
        let changed = Diagnostic::from(ChangeError::AfterChange {
            cause: Box::new(Error::RateLimited {
                retry_after: std::time::Duration::from_secs(60),
            }),
            context: "The change was sent and completed. Reading the record failed.",
        });
        let text = changed.render_text();
        assert!(text.contains("rate_limited:"));
        assert!(text.contains("change_sent: true"));
        assert!(text.contains("retryable: true"));
        assert!(text.contains("retry_after_secs: 60"));
        assert!(text.contains("The change was sent and completed. Reading the record failed."));
    }

    #[test]
    fn unclassified_refusals_use_shared_prose_before_mcp_guidance() {
        let diag = json!(Diagnostic::from(Error::ConfirmationRequired {
            method: "core.bulk".into(),
            unclassified: true,
        }));
        assert_eq!(
            diag["hints"],
            json!([
                truenas_frontend::UNKNOWN_CLASS,
                "Use a client with form elicitation, or set confirm_destructive = \"auto\" or \"off\"."
            ])
        );
    }
}
