//! Shared flat diagnostic schema and helpers for both front ends.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use truenas_core::{Error as ClientError, ErrorKind, JobId, Resource, ResourceId};

use crate::changes::ChangeError;

/// Canonical prose attached when a method has no assigned class and is treated as destructive.
pub const UNKNOWN_CLASS: &str = "This client has no class for this method, so it is treated as destructive. That says nothing about what the method does.";

/// Hint attached when `TrueNAS` closed the connection before login. It is fixed rather
/// than chosen from the close reason, whose wording `TrueNAS` may change.
pub const CLOSED_BEFORE_LOGIN: &str = "The usual cause is System → General → Allowed IP Addresses in TrueNAS leaving out this client's address. Behind a reverse proxy, TrueNAS sees the proxy's address, not this client's.";

/// Shared flat diagnostic emitted by both front ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Diagnostic", description = "")]
pub struct Diagnostic<K> {
    /// Machine-readable failure classification.
    #[schemars(description = "")]
    pub kind: K,
    /// Error text followed by its causes.
    #[schemars(description = "")]
    pub message: String,
    /// Actionable next steps and context for the failure.
    #[schemars(description = "")]
    pub hints: Vec<String>,
    /// Failed method, if known.
    #[schemars(description = "")]
    pub method: Option<String>,
    /// Error name supplied by the server.
    #[schemars(description = "")]
    pub errname: Option<String>,
    /// Whether a retry is advised.
    #[schemars(description = "")]
    pub retryable: bool,
    /// Suggested delay before retrying.
    #[schemars(description = "")]
    pub retry_after_secs: Option<u64>,
    /// Whether the call may have taken effect.
    #[schemars(description = "")]
    pub outcome_unknown: bool,
    /// Whether `TrueNAS` answered the change before the failure, so that sending it again
    /// could repeat it.
    #[schemars(description = "")]
    pub change_sent: bool,
    /// Type of the missing resource.
    #[schemars(description = "")]
    pub resource: Option<Resource>,
    /// Requested name or numeric identifier of a missing resource.
    #[schemars(description = "")]
    pub id: Option<ResourceId>,
    /// Known id of an affected running job.
    #[schemars(description = "")]
    pub job: Option<JobId>,
    /// SHA-256 fingerprint of a rejected certificate.
    #[schemars(description = "")]
    pub fingerprint: Option<String>,
}

impl<K> Diagnostic<K> {
    /// Creates a diagnostic for a surface-only failure with default empty/false metadata.
    pub fn new(kind: K, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            hints: Vec::new(),
            method: None,
            errname: None,
            retryable: false,
            retry_after_secs: None,
            outcome_unknown: false,
            change_sent: false,
            resource: None,
            id: None,
            job: None,
            fingerprint: None,
        }
    }

    /// Converts a `truenas-core` error into a diagnostic, with every
    /// [`truenas_core::ErrorReport`] field and the shared hints.
    pub fn from_client_error(error: &ClientError) -> Self
    where
        K: From<ErrorKind>,
    {
        let report = error.report();
        let mut hints = Vec::new();
        if error.is_unclassified() {
            hints.push(UNKNOWN_CLASS.into());
        }
        if let Some(wait) = report.retry_after_secs {
            hints.push(format!("Wait {wait} seconds before trying again."));
        }
        if error.is_closed_before_login() {
            hints.push(CLOSED_BEFORE_LOGIN.into());
        }
        Self {
            kind: K::from(report.kind),
            message: report.message,
            hints,
            method: report.method,
            errname: report.errname,
            retryable: report.retryable,
            retry_after_secs: report.retry_after_secs,
            outcome_unknown: report.outcome_unknown,
            change_sent: false,
            resource: report.resource,
            id: report.id,
            job: report.job,
            fingerprint: report.fingerprint,
        }
    }

    /// Builds a diagnostic for a [`ChangeError`], letting the surface construct the
    /// underlying client diagnostic before attaching any post-change flag and context hint.
    pub fn from_change_error_with(
        error: &ChangeError,
        build: impl FnOnce(&ClientError) -> Self,
    ) -> Self {
        match error {
            ChangeError::Send(cause) => build(cause),
            ChangeError::AfterChange { cause, context } => {
                let mut diagnostic = build(cause);
                diagnostic.change_sent = true;
                diagnostic.hints.push((*context).into());
                diagnostic
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use schemars::{JsonSchema, generate::SchemaSettings};
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use truenas_core::{Error, ErrorKind, JobId, MethodClass, Resource, ResourceId};

    use super::{CLOSED_BEFORE_LOGIN, Diagnostic, UNKNOWN_CLASS};
    use crate::changes::ChangeError;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "snake_case")]
    enum TestKind {
        Usage,
        #[serde(untagged)]
        Client(ErrorKind),
    }

    impl From<ErrorKind> for TestKind {
        fn from(kind: ErrorKind) -> Self {
            Self::Client(kind)
        }
    }

    #[test]
    fn new_populates_defaults_and_serializes_all_thirteen_fields() {
        let diagnostic = Diagnostic::new(TestKind::Usage, "bad argument");
        let value = serde_json::to_value(&diagnostic).unwrap();
        assert_eq!(
            value,
            json!({
                "kind": "usage",
                "message": "bad argument",
                "hints": [],
                "method": null,
                "errname": null,
                "retryable": false,
                "retry_after_secs": null,
                "outcome_unknown": false,
                "change_sent": false,
                "resource": null,
                "id": null,
                "job": null,
                "fingerprint": null,
            })
        );
        let decoded: Diagnostic<TestKind> = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, diagnostic);
    }

    #[test]
    fn from_client_error_copies_report_fields_and_adds_retry_hint() {
        let rate_limited = Error::RateLimited {
            retry_after: Duration::from_secs(45),
        };
        let diagnostic = Diagnostic::<TestKind>::from_client_error(&rate_limited);
        assert_eq!(diagnostic.kind, TestKind::Client(ErrorKind::RateLimited));
        assert_eq!(diagnostic.message, rate_limited.report().message);
        assert!(diagnostic.retryable);
        assert_eq!(diagnostic.retry_after_secs, Some(45));
        assert!(!diagnostic.change_sent);
        assert_eq!(diagnostic.hints, ["Wait 45 seconds before trying again."]);

        let missing = Error::NotFound {
            resource: Resource::Dataset,
            id: ResourceId::from("tank/data".to_owned()),
        };
        let missing_diag = Diagnostic::<TestKind>::from_client_error(&missing);
        assert_eq!(missing_diag.kind, TestKind::Client(ErrorKind::NotFound));
        assert_eq!(missing_diag.resource, Some(Resource::Dataset));
        assert_eq!(
            missing_diag.id,
            Some(ResourceId::from("tank/data".to_owned()))
        );
        assert_eq!(missing_diag.hints, [] as [&str; 0]);

        let lost = Error::ConnectionLost {
            job: Some(JobId::from(42)),
        };
        let lost_diag = Diagnostic::<TestKind>::from_client_error(&lost);
        assert!(lost_diag.outcome_unknown);
        assert_eq!(lost_diag.job, Some(JobId::from(42)));
    }

    #[test]
    fn from_client_error_adds_unclassified_note_only_when_unclassified() {
        let unclassified = Error::AccessRefused {
            method: "core.bulk".into(),
            class: MethodClass::Destructive,
            level: MethodClass::Write,
            unclassified: true,
        };
        let unclassified_diag = Diagnostic::<TestKind>::from_client_error(&unclassified);
        assert_eq!(unclassified_diag.method.as_deref(), Some("core.bulk"));
        assert_eq!(unclassified_diag.hints, [UNKNOWN_CLASS]);
        assert!(!UNKNOWN_CLASS.starts_with(' '));
        assert!(UNKNOWN_CLASS.ends_with("That says nothing about what the method does."));

        let classified = Error::AccessRefused {
            method: "service.stop".into(),
            class: MethodClass::Destructive,
            level: MethodClass::Write,
            unclassified: false,
        };
        assert_eq!(
            Diagnostic::<TestKind>::from_client_error(&classified).hints,
            [] as [&str; 0]
        );
    }

    #[tokio::test]
    async fn a_close_before_login_names_the_allowed_addresses_setting() {
        let fake = truenas_fake::Fake::default();
        fake.close_instead_of_answering("auth.login_ex", 1008, truenas_fake::NOT_ALLOWED);
        let listener = fake.listen(truenas_fake::Leaf::Loopback).await.unwrap();
        let Err(error) = truenas_core::Client::builder(&listener.base_url, "rs-admin", "test-key")
            .trust(truenas_core::Trust::CaPem(listener.ca_pem.clone()))
            .connect()
            .await
        else {
            panic!("connected despite the close");
        };
        let diagnostic = Diagnostic::<TestKind>::from_client_error(&error);
        assert_eq!(diagnostic.kind, TestKind::Client(ErrorKind::Connection));
        assert!(!diagnostic.outcome_unknown);
        assert!(
            diagnostic
                .message
                .ends_with(&format!("code 1008: {}", truenas_fake::NOT_ALLOWED)),
            "{}",
            diagnostic.message
        );
        assert_eq!(diagnostic.hints, [CLOSED_BEFORE_LOGIN]);
        assert!(CLOSED_BEFORE_LOGIN.contains("System → General → Allowed IP Addresses"));
        assert!(CLOSED_BEFORE_LOGIN.contains("reverse proxy"));

        let unrelated = Error::Connection("dial failed", std::io::Error::other("refused").into());
        assert_eq!(
            Diagnostic::<TestKind>::from_client_error(&unrelated).hints,
            [] as [&str; 0]
        );
    }

    #[test]
    fn change_error_helpers_preserve_send_and_annotate_after_change() {
        let send = ChangeError::from(Error::CallTimedOut);
        assert_eq!(send.client_error().kind(), ErrorKind::CallTimedOut);
        let send_diag =
            Diagnostic::<TestKind>::from_change_error_with(&send, Diagnostic::from_client_error);
        assert!(!send_diag.change_sent);
        assert!(send_diag.outcome_unknown);
        assert_eq!(send_diag.hints, [] as [&str; 0]);

        let after = ChangeError::AfterChange {
            cause: Box::new(Error::RateLimited {
                retry_after: Duration::from_secs(60),
            }),
            context: "The change was sent and completed. Reading the record failed.",
        };
        assert_eq!(after.client_error().kind(), ErrorKind::RateLimited);
        let after_diag = Diagnostic::<TestKind>::from_change_error_with(&after, |cause| {
            let mut diagnostic = Diagnostic::<TestKind>::from_client_error(cause);
            diagnostic.hints.push("surface hint".into());
            diagnostic
        });
        assert!(after_diag.change_sent);
        assert_eq!(
            after_diag.hints,
            [
                "Wait 60 seconds before trying again.",
                "surface hint",
                "The change was sent and completed. Reading the record failed.",
            ]
        );
    }

    #[test]
    fn schema_is_named_diagnostic_closed_and_has_no_descriptions() {
        let mut generator = SchemaSettings::draft2020_12()
            .for_serialize()
            .into_generator();
        let reference = generator.subschema_for::<Diagnostic<TestKind>>();
        assert_eq!(json!(reference), json!({"$ref": "#/$defs/Diagnostic"}));
        let defs = generator.take_definitions(false);
        let schema = defs.get("Diagnostic").expect("Diagnostic definition");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("description").is_none());
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 13);
        for (name, prop) in properties {
            assert!(
                prop.get("description").is_none(),
                "unexpected description on {name}: {prop}"
            );
        }

        let mut payload = serde_json::to_value(Diagnostic::new(TestKind::Usage, "bad")).unwrap();
        payload
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), Value::Bool(true));
        let _err = serde_json::from_value::<Diagnostic<TestKind>>(payload).unwrap_err();
    }
}
