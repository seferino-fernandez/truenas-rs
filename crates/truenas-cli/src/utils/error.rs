//! Render terminal failures as plain-text diagnostics and compact exit codes.
use std::{
    io::{self, Write},
    process::ExitCode,
};
use truenas_core::{Error, ErrorKind, JobId};
use truenas_frontend::{Diagnostic, changes::ChangeError};

pub(crate) fn follow_hint(id: JobId) -> String {
    format!(
        "Only a full-admin key can follow this job in a later run. Use truenas job follow {id}."
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliKind {
    Config,
    Usage,
    LocalFailure,
    StillRunning,
    Interrupted,
    Client(ErrorKind),
}

impl CliKind {
    const fn exit_code(self) -> u8 {
        match self {
            Self::Client(kind) => kind.exit_code(),
            Self::Config | Self::LocalFailure => 1,
            Self::Usage => 2,
            Self::StillRunning => 4,
            Self::Interrupted => 130,
        }
    }
}

impl From<ErrorKind> for CliKind {
    fn from(kind: ErrorKind) -> Self {
        Self::Client(kind)
    }
}

#[derive(Debug)]
pub(crate) enum Failure {
    Client {
        error: Box<Error>,
        hint: Option<String>,
    },
    Change(ChangeError),
    Config(String),
    Usage(clap::Error),
    Local(io::Error),
    Stdin(io::Error),
    StillRunning {
        job: JobId,
        message: String,
    },
    Interrupted {
        job: Option<JobId>,
    },
    StdoutClosed,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Client {
            error: Box::new(error),
            hint: None,
        }
    }
}
impl From<ChangeError> for Failure {
    fn from(error: ChangeError) -> Self {
        Self::Change(error)
    }
}
impl From<truenas_frontend::Error> for Failure {
    fn from(error: truenas_frontend::Error) -> Self {
        match error {
            truenas_frontend::Error::Client(error) => Self::from(error),
            truenas_frontend::Error::Io(error) => Self::from(Error::from(error)),
            error @ (truenas_frontend::Error::Config(_) | truenas_frontend::Error::Logging(_)) => {
                Self::Config(error.to_string())
            }
        }
    }
}
impl From<clap::Error> for Failure {
    fn from(error: clap::Error) -> Self {
        Self::Usage(error)
    }
}
impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Local(error)
    }
}
impl From<serde_json::Error> for Failure {
    fn from(error: serde_json::Error) -> Self {
        Self::Local(error.into())
    }
}

pub(crate) fn job_start_error(error: Error) -> Failure {
    let hint = if let Error::JobFollowFailed { job, .. }
    | Error::ConnectionLost { job: Some(job) } = &error
    {
        Some(follow_hint(*job))
    } else {
        None
    };
    Failure::Client {
        error: Box::new(error),
        hint,
    }
}

pub(crate) fn job_error(error: Error, id: JobId) -> Failure {
    let hint = matches!(&error, Error::SubscriptionEnded { name } if name == "core.get_jobs")
        .then(|| follow_hint(id));
    Failure::Client {
        error: Box::new(error),
        hint,
    }
}

impl Failure {
    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            Self::Client { error, .. } => CliKind::from(error.kind()).exit_code(),
            Self::Change(error) => CliKind::from(error.client_error().kind()).exit_code(),
            Self::Config(_) => CliKind::Config.exit_code(),
            Self::Usage(_) => CliKind::Usage.exit_code(),
            Self::Local(_) | Self::Stdin(_) => CliKind::LocalFailure.exit_code(),
            Self::StillRunning { .. } => CliKind::StillRunning.exit_code(),
            Self::Interrupted { .. } => CliKind::Interrupted.exit_code(),
            Self::StdoutClosed => 0,
        }
    }

    fn diagnostic(&self) -> Option<Diagnostic<CliKind>> {
        let (kind, message, job, hint) = match self {
            Self::Client { error, hint } => return Some(client_diagnostic(error, hint.as_deref())),
            Self::Change(error) => {
                return Some(Diagnostic::from_change_error_with(error, |cause| {
                    client_diagnostic(cause, None)
                }));
            }
            Self::Config(message) => (CliKind::Config, message.clone(), None, None),
            Self::Usage(_) | Self::StdoutClosed | Self::Interrupted { job: None } => return None,
            Self::Local(error) => (
                CliKind::LocalFailure,
                error.to_string(),
                None,
                Some("Check that the output destination is writable and has space.".into()),
            ),
            Self::Stdin(error) => (
                CliKind::LocalFailure,
                format!("could not read standard input: {error}"),
                None,
                None,
            ),
            Self::StillRunning { job, message } => {
                (CliKind::StillRunning, message.clone(), Some(*job), None)
            }
            Self::Interrupted { job: Some(id) } => (
                CliKind::Interrupted,
                format!("Stopped following job {id}. The job carries on."),
                Some(*id),
                None,
            ),
        };
        let mut diagnostic = Diagnostic::new(kind, message);
        if let Some(id) = job {
            diagnostic.method = Some("core.get_jobs".into());
            diagnostic.job = Some(id);
            diagnostic.hints.push(follow_hint(id));
        }
        diagnostic.hints.extend(hint);
        Some(diagnostic)
    }

    pub(crate) fn report(&self, stderr: &mut (impl Write + ?Sized)) -> ExitCode {
        let code = self.exit_code();
        if let Self::Usage(error) = self {
            let _result = write!(stderr, "{error}");
            return ExitCode::from(code);
        }
        if let Some(diagnostic) = self.diagnostic() {
            let _result = writeln!(stderr, "truenas: {}", diagnostic.message);
            for hint in diagnostic.hints {
                let _hint_result = writeln!(stderr, "  hint: {hint}");
            }
        }
        ExitCode::from(code)
    }
}

fn client_diagnostic(error: &Error, hint: Option<&str>) -> Diagnostic<CliKind> {
    let mut diagnostic = Diagnostic::from_client_error(error);
    if let Error::ConfirmationRequired { .. } = error {
        diagnostic
            .hints
            .push("Pass --yes to send. Use --dry-run to preview it.".into());
    }
    if let Some(sha256) = &diagnostic.fingerprint {
        diagnostic.hints.push(format!(
            "Verify the certificate fingerprint in TrueNAS before setting tls.fingerprint to {sha256}."
        ));
        diagnostic.hints.push(
            "For a valid certificate issued for this host, set tls.ca_file to its CA PEM file."
                .into(),
        );
    } else if diagnostic.outcome_unknown && hint.is_none() {
        diagnostic
            .hints
            .push("Check the state on TrueNAS before trying again.".into());
    } else if let Some(step) = next_step(error.kind())
        // The shared hint for this close names its usual cause instead.
        && !error.is_closed_before_login()
    {
        diagnostic.hints.push(step.into());
    }
    diagnostic.hints.extend(hint.map(str::to_owned));
    diagnostic
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "only kinds with an actionable CLI hint add one"
)]
fn next_step(kind: ErrorKind) -> Option<&'static str> {
    match kind {
        ErrorKind::LoginRejected | ErrorKind::LoginDenied | ErrorKind::LoginFailed => Some(
            "Check the configured username and API key, and verify the user has an administrative role.",
        ),
        ErrorKind::NotAuthorized => Some("Check that the key's role permits this method."),
        ErrorKind::InvalidArguments | ErrorKind::InvalidParams => {
            Some("Check the arguments for the named method.")
        }
        ErrorKind::RequestTooLarge => Some("Reduce the request size before trying again."),
        ErrorKind::UnexpectedResponse | ErrorKind::MethodUnavailable => {
            Some("Check that the system serves the requested API version.")
        }
        ErrorKind::SubscriptionEnded | ErrorKind::ClientClosed => {
            Some("Reconnect to start a new session.")
        }
        ErrorKind::Connection | ErrorKind::LoginTimeout => {
            Some("Check the configured address and whether the system is reachable.")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_client_kind_maps_to_compact_exit_codes() {
        for &kind in ErrorKind::ALL {
            let expected = if matches!(
                kind,
                ErrorKind::ConfirmationRequired
                    | ErrorKind::RequestTooLarge
                    | ErrorKind::NoChanges
                    | ErrorKind::InvalidQuery
                    | ErrorKind::InvalidParams
            ) {
                2
            } else {
                1
            };
            assert_eq!(CliKind::from(kind).exit_code(), expected, "{kind:?}");
        }
        assert_eq!(
            Failure::from(truenas_frontend::Error::from(
                truenas_frontend::ConfigError::ApiKeySourceConflict
            ))
            .exit_code(),
            1
        );
        assert_eq!(
            Failure::Usage(clap::Error::raw(
                clap::error::ErrorKind::InvalidValue,
                "invalid value",
            ))
            .exit_code(),
            2
        );
        assert_eq!(
            Failure::Local(io::Error::other("write failed")).exit_code(),
            1
        );
        assert_eq!(
            Failure::StillRunning {
                job: JobId::from(854),
                message: "still running".into(),
            }
            .exit_code(),
            4
        );
        assert_eq!(
            Failure::Interrupted {
                job: Some(JobId::from(854))
            }
            .exit_code(),
            130
        );
        assert_eq!(Failure::StdoutClosed.exit_code(), 0);
    }

    #[test]
    fn bare_question_mark_keeps_client_exit_code() {
        fn run() -> crate::Result<()> {
            Err(Error::LoginTimeout)?;
            Ok(())
        }
        assert_eq!(run().unwrap_err().exit_code(), 1);
    }

    #[test]
    fn input_missing_api_key_renders_like_client_error() {
        let render = |failure: Failure| {
            let mut buf = Vec::new();
            let code = failure.report(&mut buf);
            (String::from_utf8(buf).unwrap(), code)
        };
        assert_eq!(
            render(Failure::from(truenas_frontend::Error::Client(
                Error::MissingApiKey
            ))),
            render(Failure::from(Error::MissingApiKey))
        );
    }

    #[test]
    fn input_client_error_keeps_the_cli_hint() {
        let failure = Failure::from(truenas_frontend::Error::Client(Error::LoginTimeout));
        let diagnostic = failure.diagnostic().unwrap();
        assert_eq!(
            diagnostic.hints,
            ["Check the configured address and whether the system is reachable."]
        );
    }

    #[test]
    fn interrupted_call_says_to_check_the_state() {
        let failure = Failure::from(Error::CallInterrupted {
            reason: truenas_core::Interruption::ClientClosed,
        });
        assert_eq!(failure.exit_code(), 1);
        let diagnostic = failure.diagnostic().unwrap();
        assert!(diagnostic.outcome_unknown);
        assert_eq!(
            diagnostic.hints,
            ["Check the state on TrueNAS before trying again."]
        );
    }

    #[test]
    fn cli_message_includes_connection_and_io_causes() {
        for (error, expected) in [
            (
                Error::Connection(
                    "dialing",
                    io::Error::from(io::ErrorKind::ConnectionRefused).into(),
                ),
                "dialing: connection refused",
            ),
            (
                Error::from(io::Error::other("missing.key")),
                "I/O error: missing.key",
            ),
        ] {
            assert_eq!(Failure::from(error).diagnostic().unwrap().message, expected);
        }
    }

    #[test]
    fn after_change_error_sets_change_sent_and_keeps_inner_details() {
        for error in [
            Error::RateLimited {
                retry_after: std::time::Duration::from_secs(60),
            },
            Error::CallTimedOut,
        ] {
            let baseline = Failure::from(error.clone());
            let changed = Failure::from(ChangeError::AfterChange {
                cause: Box::new(error),
                context: "The change was sent and completed. Reading the record failed.",
            });
            assert_eq!(changed.exit_code(), baseline.exit_code());
            let mut expected = baseline.diagnostic().unwrap();
            expected.change_sent = true;
            expected
                .hints
                .push("The change was sent and completed. Reading the record failed.".into());
            let actual = changed.diagnostic().unwrap();
            assert_eq!(actual, expected);
        }
    }
}
