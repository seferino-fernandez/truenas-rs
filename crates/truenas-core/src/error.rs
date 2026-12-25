//! Error types for the `truenas-core` crate.
//!
//! Every operation that contacts `TrueNAS` returns [`Error`](enum@Error) through the
//! crate-level [`Result`] alias. [`Error::report`] builds a serializable diagnostic.

use std::error::Error as _;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::secret::SecretScrubber;

/// Maximum UTF-8 bytes retained in an upstream error message.
pub(crate) const MAX_ERROR_MESSAGE_BYTES: usize = 8 * 1024;

/// Maximum UTF-8 bytes retained in the path of a field that did not match.
const MAX_FIELD_PATH_BYTES: usize = 256;

/// Rounds up, so waiting the reported number of seconds is always long enough.
fn whole_seconds(delay: Duration) -> u64 {
    delay
        .as_secs()
        .saturating_add(u64::from(delay.subsec_nanos() != 0))
}

/// Errors returned by `truenas-core`.
///
/// A variant either shows its inner error in its message or returns it from
/// [`std::error::Error::source`], never both, so a chain printer such as
/// anyhow's `{:#}` prints each cause once.
///
/// The enum is non-exhaustive, so callers should include a fallback match arm.
///
/// # Examples
///
/// ```
/// use truenas_core::Error;
///
/// let error = Error::CallTimedOut;
/// assert_eq!(error.kind().as_str(), "call_timed_out");
/// assert!(error.outcome_unknown());
/// assert!(!error.is_retryable());
/// ```
#[derive(Clone, Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The method exceeds the configured access level.
    #[error("{method} ({class}) exceeds access level {level}.")]
    AccessRefused {
        /// Requested method.
        method: String,
        /// Effective method class.
        class: crate::MethodClass,
        /// Highest permitted class.
        level: crate::MethodClass,
        /// The method has no assigned class.
        unclassified: bool,
    },
    /// Sending requires confirmation and nobody can be asked.
    #[error("{method} requires confirmation.")]
    ConfirmationRequired {
        /// Requested method.
        method: String,
        /// The method has no assigned class.
        unclassified: bool,
    },
    /// The caller declined the change.
    #[error("{method} was not confirmed. Nothing was sent.")]
    Declined {
        /// Requested method.
        method: String,
        /// The method has no assigned class.
        unclassified: bool,
    },
    /// A WebSocket client setting cannot be used.
    #[error("invalid connection setting: {0}")]
    InvalidConnection(&'static str),

    /// A transport step failed before login.
    #[error("{0}")]
    Connection(&'static str, #[source] Arc<std::io::Error>),

    /// A connection attempt failed or its retry delay has not yet elapsed.
    #[error("cannot connect: {cause}; retry in {}s", whole_seconds(*.retry_in))]
    CannotConnect {
        /// The transport or login failure from the last attempt.
        cause: Arc<std::io::Error>,
        /// Time until the next attempt.
        retry_in: Duration,
    },

    /// The server presented a certificate that the selected trust policy rejected.
    #[error(
        "untrusted certificate for {host}: {reason}. Names: {names:?}. SHA-256: {sha256}. SHA-1: {sha1}. After verifying the fingerprint, set tls.fingerprint = \"{sha256}\". For a valid certificate issued for this host, set tls.ca_file to its CA PEM file."
    )]
    UntrustedCertificate {
        /// Requested host.
        host: String,
        /// The verification failure.
        reason: String,
        /// SHA-256 of the complete leaf certificate.
        sha256: crate::Fingerprint,
        /// SHA-1 of that same certificate for comparison in the web interface.
        sha1: Box<str>,
        /// Names from the leaf certificate, empty if they cannot be read.
        names: Vec<String>,
    },

    /// The server returned a 3xx response.
    ///
    /// It is never followed or retryable, even if the `Location` header is missing or
    /// cannot be read as text.
    #[error(
        "the server answered with a redirect (HTTP {status}){}; redirects are not followed, so check the URL and any reverse proxy",
        redirect_target(.target.as_deref())
    )]
    Redirected {
        /// HTTP redirect status code.
        status: u16,
        /// The target with the client's API key removed, if the server supplied a readable `Location` header.
        target: Option<String>,
    },

    /// The requested WebSocket API version is unavailable at the configured address.
    #[error("{}", crate::versions::message(.requested, .served.as_deref()))]
    ApiVersionNotServed {
        /// API path segment requested by the client.
        requested: String,
        /// Versions reported by the system if the diagnostic GET succeeded.
        served: Option<Vec<String>>,
    },

    /// The serialized request exceeds the server's 64 KiB limit.
    #[error("request too large: TrueNAS accepts at most 64 KiB")]
    RequestTooLarge,

    /// The deadline passed before the client received a reply.
    #[error("call timed out: the operation may still complete")]
    CallTimedOut,

    /// The server did not accept the supplied key and username.
    #[error("login failed ({0})")]
    LoginFailed(LoginFailure),

    /// `TrueNAS` exhausted the shared login budget for the source address.
    #[error(
        "login rate limited; retry after {}s. TrueNAS allows 20 logins a minute from one address, shared with everything else at that address",
        whole_seconds(*.retry_after)
    )]
    RateLimited {
        /// How long to wait before attempting another login.
        retry_after: Duration,
    },

    /// The login did not finish within its fixed allowance.
    #[error("login timed out after 20 seconds")]
    LoginTimeout,

    /// The server's JSON-RPC envelope or result could not be decoded.
    ///
    /// Names what did not match and never the value `TrueNAS` sent. A path can hold a key
    /// that `TrueNAS` chose, such as an app name, with the API key removed.
    #[error("unexpected response from TrueNAS{}", unexpected_place(.method.as_deref(), .field.as_deref()))]
    UnexpectedResponse {
        /// The method that was called or the event source that reported, when known.
        method: Option<String>,
        /// Path of the field that was missing or had an unexpected form, such as
        /// `[0].topology.data`, when one field is to blame.
        field: Option<String>,
    },

    /// A typed update provided no changed properties.
    #[error("{method} needs at least one change: {fields}.")]
    NoChanges {
        /// Requested update method.
        method: String,
        /// Properties supported by this typed update.
        fields: &'static str,
    },
    /// A filter or sort by printed name was refused before anything was sent.
    #[error(transparent)]
    InvalidQuery(#[from] crate::query::QueryError),
    /// The parameters could not be serialized to a positional array.
    #[error("call parameters must serialize to a JSON array, or () for no arguments")]
    InvalidParams,

    /// This `TrueNAS` API version does not provide the requested method.
    #[error("{method}: method unavailable (JSON-RPC error {code})")]
    MethodUnavailable {
        /// The method that was called.
        method: String,
        /// The JSON-RPC error code.
        code: i64,
    },

    /// The authenticated role cannot call this method.
    #[error("{method}: not authorised")]
    NotAuthorized {
        /// The method that was refused.
        method: String,
    },

    /// `TrueNAS` rejected the call's arguments.
    #[error("{0}")]
    InvalidArguments(ApiError),

    /// `TrueNAS` refused or failed the call.
    #[error("{0}")]
    Api(ApiError),

    /// The server ended this event source.
    #[error("TrueNAS ended the subscription to {name}")]
    SubscriptionEnded {
        /// Event name from the notification, with the API key removed.
        name: String,
    },

    /// The job ended in FAILED with an error from the server.
    #[error("{0}")]
    JobFailed(ApiError),

    /// No matching resource is visible to this key.
    #[error("{resource} {id} not found")]
    NotFound {
        /// Type of the missing resource.
        resource: Resource,
        /// Requested name or numeric identifier.
        id: ResourceId,
    },

    /// A newly started job produced neither an event nor a query row.
    #[error("this job cannot be followed")]
    JobCannotBeFollowed,

    /// The job was started and is running, but the first lookup after its id arrived
    /// without a job event failed or timed out.
    #[error("job {job} was started and is still running. Its first lookup failed")]
    JobFollowFailed {
        /// Identifier returned by the start call.
        job: crate::JobId,
        /// The failure from looking up the accepted job.
        source: Box<Self>,
    },

    /// The server stopped tracking the aborted job.
    #[error("job aborted")]
    JobAborted,

    /// An established WebSocket was lost.
    #[error("connection lost: {}", lost_outcome(*.job))]
    ConnectionLost {
        /// Identifier of the job being followed, when known.
        job: Option<crate::JobId>,
    },

    /// `TrueNAS` no longer recognises the authenticated session.
    #[error("session ended: a pending call may already have taken effect")]
    SessionEnded,

    /// The client was explicitly closed. No call or job start was sent.
    #[error("client closed")]
    ClientClosed,

    /// The connection stopped waiting for the reply to a call already sent.
    #[error("call interrupted by {reason}: it may or may not have taken effect")]
    CallInterrupted {
        /// What ended the wait.
        reason: Interruption,
    },

    /// Local I/O failure.
    #[error("I/O error")]
    Io(#[source] Arc<std::io::Error>),

    /// No API key was provided by any source.
    #[error(
        "no API key configured; set TRUENAS_API_KEY, TRUENAS_API_KEY_FILE, \
         --api-key, or api_key in config.toml"
    )]
    MissingApiKey,
}

/// What ended the wait for the reply to a call already sent.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Interruption {
    /// [`Client::close`](crate::Client::close) ran.
    #[error("closing the client")]
    ClientClosed,
    /// `TrueNAS` ended the job subscription before accepting the job.
    #[error("the end of the job subscription")]
    JobSubscriptionEnded,
}

/// The outcome `TrueNAS` reported in a failed login result.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum LoginFailure {
    /// `TrueNAS` returned `AUTH_ERR`.
    #[error(
        "rejected: TrueNAS does not distinguish a wrong key, a wrong username, a deleted or revoked key, or a user without an administrative role"
    )]
    Rejected,
    /// `TrueNAS` returned `EXPIRED`.
    #[error(
        "expired: the key passed its expiry date or TrueNAS just revoked it because a proxy forwarded the login over plain HTTP. Check the key's revoke reason in TrueNAS"
    )]
    Expired,
    /// `TrueNAS` returned `DENIED`.
    ///
    /// 27.0.0-RC.1 does so on `/api/current` for a user without privileges.
    #[error("denied")]
    Denied,
    /// An unrecognised response type, with the API key removed.
    #[error("{0:?}")]
    Other(String),
}

/// Resource named by a failed lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Resource {
    /// A dataset.
    Dataset,
    /// A snapshot.
    Snapshot,
    /// An NFS share.
    NfsShare,
    /// An SMB share.
    SmbShare,
    /// A service.
    Service,
    /// A job.
    Job,
}

/// A resource name or server-assigned number, in the form used in the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
#[non_exhaustive]
pub enum ResourceId {
    /// A dataset, snapshot or service name.
    Name(String),
    /// A share or job identifier.
    Number(u64),
}

impl From<String> for ResourceId {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

impl From<u64> for ResourceId {
    fn from(number: u64) -> Self {
        Self::Number(number)
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => write!(f, "{name:?}"),
            Self::Number(number) => number.fmt(f),
        }
    }
}

impl Resource {
    pub(crate) fn missing(self, id: impl Into<ResourceId>) -> Error {
        Error::NotFound {
            resource: self,
            id: id.into(),
        }
    }
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Dataset => "dataset",
            Self::Snapshot => "snapshot",
            Self::NfsShare => "NFS share",
            Self::SmbShare => "SMB share",
            Self::Service => "service",
            Self::Job => "job",
        })
    }
}

impl From<std::io::Error> for Error {
    fn from(cause: std::io::Error) -> Self {
        Self::Io(Arc::new(cause))
    }
}

macro_rules! error_kinds {
    ($($name:ident = $text:literal, $exit:literal => $pattern:pat),+ $(,)?) => {
        /// Machine-readable failure classification.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[non_exhaustive]
        pub enum ErrorKind {
            $(#[doc = concat!("The ", $text, " failure.")]
              #[serde(rename = $text)] $name,)+
        }

        impl ErrorKind {
            /// Every library error kind.
            pub const ALL: &'static [Self] = &[$(Self::$name),+];

            /// Stable spelling in serialized diagnostics.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$name => $text),+ }
            }

            /// Process exit code for this kind of failure in the CLI.
            pub const fn exit_code(self) -> u8 {
                match self { $(Self::$name => $exit),+ }
            }
        }

        impl Error {
            /// The stable kind for machine-readable diagnostics.
            pub const fn kind(&self) -> ErrorKind {
                match self {
                    $($pattern => ErrorKind::$name),+
                }
            }
        }
    };
}

error_kinds! {
    AccessRefused = "access_refused", 1 => Error::AccessRefused { .. },
    ConfirmationRequired = "confirmation_required", 2 => Error::ConfirmationRequired { .. },
    Declined = "declined", 1 => Error::Declined { .. },
    Api = "api", 1 => Error::Api(_),
    InvalidArguments = "invalid_arguments", 1 => Error::InvalidArguments(_),
    JobFailed = "job_failed", 1 => Error::JobFailed(_),
    NotFound = "not_found", 1 => Error::NotFound { .. },
    JobCannotBeFollowed = "job_cannot_be_followed", 1 => Error::JobCannotBeFollowed,
    JobFollowFailed = "job_follow_failed", 1 => Error::JobFollowFailed { .. },
    JobAborted = "job_aborted", 1 => Error::JobAborted,
    MethodUnavailable = "method_unavailable", 1 => Error::MethodUnavailable { .. },
    UnexpectedResponse = "unexpected_response", 1 => Error::UnexpectedResponse { .. },
    SubscriptionEnded = "subscription_ended", 1 => Error::SubscriptionEnded { .. },
    ClientClosed = "client_closed", 1 => Error::ClientClosed,
    RequestTooLarge = "request_too_large", 2 => Error::RequestTooLarge,
    InvalidConnection = "invalid_connection", 1 => Error::InvalidConnection(_),
    MissingApiKey = "missing_api_key", 1 => Error::MissingApiKey,
    Io = "io", 1 => Error::Io(_),
    NoChanges = "no_changes", 2 => Error::NoChanges { .. },
    InvalidParams = "invalid_params", 2 => Error::InvalidParams,
    CannotConnect = "cannot_connect", 1 => Error::CannotConnect { .. },
    UntrustedCertificate = "untrusted_certificate", 1 => Error::UntrustedCertificate { .. },
    Redirected = "redirected", 1 => Error::Redirected { .. },
    ApiVersionNotServed = "api_version_not_served", 1 => Error::ApiVersionNotServed { .. },
    Connection = "connection", 1 => Error::Connection(..),
    LoginTimeout = "login_timeout", 1 => Error::LoginTimeout,
    NotAuthorized = "not_authorized", 1 => Error::NotAuthorized { .. },
    RateLimited = "rate_limited", 1 => Error::RateLimited { .. },
    ConnectionLost = "connection_lost", 1 => Error::ConnectionLost { .. },
    SessionEnded = "session_ended", 1 => Error::SessionEnded,
    CallTimedOut = "call_timed_out", 1 => Error::CallTimedOut,
    CallInterrupted = "call_interrupted", 1 => Error::CallInterrupted { .. },
    LoginRejected = "login_rejected", 1 => Error::LoginFailed(LoginFailure::Rejected),
    LoginExpired = "login_expired", 1 => Error::LoginFailed(LoginFailure::Expired),
    LoginDenied = "login_denied", 1 => Error::LoginFailed(LoginFailure::Denied),
    LoginFailed = "login_failed", 1 => Error::LoginFailed(LoginFailure::Other(_)),
    // Add new kinds at the end. One added earlier changes the number of every later kind.
    InvalidQuery = "invalid_query", 2 => Error::InvalidQuery(_),
}

/// Structured details of one failure, shared by both front ends.
#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct ErrorReport {
    /// Stable failure classification.
    pub kind: ErrorKind,
    /// Error text followed by its causes.
    pub message: String,
    /// Failed method, if known.
    pub method: Option<String>,
    /// Error name supplied by the server.
    pub errname: Option<String>,
    /// Whether a retry is advised.
    pub retryable: bool,
    /// Suggested delay before retrying.
    pub retry_after_secs: Option<u64>,
    /// Whether the call may have taken effect.
    pub outcome_unknown: bool,
    /// Type of the missing resource.
    pub resource: Option<Resource>,
    /// Requested name or numeric identifier of a missing resource.
    pub id: Option<ResourceId>,
    /// Known id of an affected running job.
    pub job: Option<crate::JobId>,
    /// SHA-256 fingerprint of a rejected certificate.
    pub fingerprint: Option<String>,
}

impl LoginFailure {
    pub(crate) const fn is_permanent(&self) -> bool {
        match self {
            Self::Rejected | Self::Expired | Self::Denied => true,
            Self::Other(_) => false,
        }
    }

    pub(crate) fn from_response(response_type: &str, api_key: &SecretScrubber) -> Self {
        match response_type {
            "AUTH_ERR" => Self::Rejected,
            "EXPIRED" => Self::Expired,
            "DENIED" => Self::Denied,
            other => Self::Other(bound_message(api_key.scrub_text(other))),
        }
    }
}

fn lost_outcome(job: Option<crate::JobId>) -> impl fmt::Display {
    fmt::from_fn(move |f| match job {
        Some(id) => write!(
            f,
            "job {id} is still running. Only a full-admin key can find the job again"
        ),
        None => f.write_str("the call may or may not have taken effect"),
    })
}

fn unexpected_place<'a>(method: Option<&'a str>, field: Option<&'a str>) -> impl fmt::Display + 'a {
    fmt::from_fn(move |f| {
        if let Some(method) = method {
            write!(f, " to {method}")?;
        }
        if let Some(field) = field {
            write!(f, ": {field} is missing or has an unexpected form")?;
        }
        Ok(())
    })
}

fn redirect_target(target: Option<&str>) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| match target {
        Some(target) => write!(f, " to {target}"),
        None => Ok(()),
    })
}

/// The close frame `TrueNAS` sent before login completed, with the API key removed.
#[derive(Debug)]
struct ClosedBeforeLogin {
    code: Option<u16>,
    reason: String,
}

impl fmt::Display for ClosedBeforeLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(code) if self.reason.is_empty() => {
                write!(
                    f,
                    "TrueNAS closed the connection with code {code} and no reason"
                )
            }
            Some(code) => write!(
                f,
                "TrueNAS closed the connection with code {code}: {}",
                self.reason
            ),
            None => f.write_str("TrueNAS closed the connection without a code or reason"),
        }
    }
}

impl std::error::Error for ClosedBeforeLogin {}

impl Error {
    /// A reply that did not match, before its method is known. [`Self::in_reply_to`] adds it.
    pub(crate) const fn undecoded(field: Option<String>) -> Self {
        Self::UnexpectedResponse {
            method: None,
            field,
        }
    }

    /// A reply to `method` that did not match, because of `field` when one is to blame.
    /// Both are names from this crate. Pass anything else through [`Self::in_reply_to`].
    pub(crate) fn unexpected(method: &str, field: Option<&str>) -> Self {
        Self::UnexpectedResponse {
            method: Some(method.to_owned()),
            field: field.map(str::to_owned),
        }
    }

    /// Adds the method to a decoding failure, which knows only the field that did not
    /// match, and removes the API key from both.
    pub(crate) fn in_reply_to(self, method: &str, api_key: &SecretScrubber) -> Self {
        let Self::UnexpectedResponse {
            method: None,
            field,
        } = self
        else {
            return self;
        };
        Self::UnexpectedResponse {
            method: Some(api_key.scrub_text(method)),
            field: field.map(|path| bound(api_key.scrub_text(&path), MAX_FIELD_PATH_BYTES)),
        }
    }

    /// A close frame that arrived before login, so no call was sent.
    pub(crate) fn closed_before_login(
        frame: Option<(u16, &str)>,
        api_key: &SecretScrubber,
    ) -> Self {
        let closed = ClosedBeforeLogin {
            code: frame.map(|(code, _)| code),
            reason: frame.map_or_else(String::new, |(_, reason)| {
                bound_message(api_key.scrub_text(reason))
            }),
        };
        Self::Connection(
            "login did not complete, so nothing was sent",
            Arc::new(std::io::Error::other(closed)),
        )
    }

    /// Whether `TrueNAS` closed the WebSocket before login completed.
    ///
    /// It does so for an address outside its Allowed IP Addresses. Also true while
    /// backing off after such a close.
    #[must_use]
    pub fn is_closed_before_login(&self) -> bool {
        let (Self::Connection(_, cause) | Self::CannotConnect { cause, .. }) = self else {
            return false;
        };
        cause
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<ClosedBeforeLogin>)
    }

    pub(crate) fn cannot_connect(cause: std::io::Error, api_key: &SecretScrubber) -> Self {
        let message = cause.to_string();
        let cause = match api_key.scrub_changed(&message) {
            Some(scrubbed) => std::io::Error::new(cause.kind(), scrubbed),
            None => cause,
        };
        Self::CannotConnect {
            cause: cause.into(),
            retry_in: Duration::from_secs(1),
        }
    }

    /// Whether this failure advises retrying the call.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        self.retry_after().is_some()
    }

    /// How long `TrueNAS` advises waiting before retrying, if it gave a hint.
    #[must_use]
    pub const fn retry_after(&self) -> Option<Duration> {
        if let Self::CannotConnect { retry_in, .. } = self {
            Some(*retry_in)
        } else if let Self::RateLimited { retry_after } = self {
            Some(*retry_after)
        } else {
            None
        }
    }

    /// Whether the outcome of the call or its running job is unknown.
    ///
    /// When `true`, a change may have taken effect. Read the current state before
    /// sending it again.
    #[must_use]
    pub const fn outcome_unknown(&self) -> bool {
        matches!(
            self,
            Self::ConnectionLost { .. }
                | Self::SessionEnded
                | Self::CallTimedOut
                | Self::CallInterrupted { .. }
                | Self::JobFollowFailed { .. }
        )
    }

    /// Whether the refused method has no assigned class and was treated as destructive.
    #[must_use]
    pub const fn is_unclassified(&self) -> bool {
        matches!(
            self,
            Self::AccessRefused {
                unclassified: true,
                ..
            } | Self::ConfirmationRequired {
                unclassified: true,
                ..
            } | Self::Declined {
                unclassified: true,
                ..
            }
        )
    }

    /// Whether this failure indicates that the requested resource was not found.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
            || matches!(self, Self::Api(api) if api.errname() == Some("ENOENT"))
    }

    /// Returns a redacted, user-safe error message including any source chain.
    ///
    /// API keys are stripped when errors are constructed and server tracebacks
    /// are never included.
    #[must_use]
    pub fn public_message(&self) -> String {
        let mut message = self.to_string();
        let mut source = self.source();
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        message
    }

    /// Builds the diagnostic, including its message and structured details.
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "optional details are populated only by variants carrying their source values"
    )]
    pub fn report(&self) -> ErrorReport {
        let message = self.public_message();
        let (method, errname) = match self {
            Self::Api(api) | Self::InvalidArguments(api) | Self::JobFailed(api) => (
                Some(api.method().to_owned()),
                api.errname().map(str::to_owned),
            ),
            Self::MethodUnavailable { method, .. }
            | Self::NotAuthorized { method }
            | Self::NoChanges { method, .. }
            | Self::AccessRefused { method, .. }
            | Self::ConfirmationRequired { method, .. }
            | Self::Declined { method, .. } => (Some(method.clone()), None),
            Self::UnexpectedResponse { method, .. } => (method.clone(), None),
            _ => (None, None),
        };
        let (resource, id) = match self {
            Self::NotFound { resource, id } => (Some(*resource), Some(id.clone())),
            _ => (None, None),
        };
        ErrorReport {
            kind: self.kind(),
            message,
            method,
            errname,
            retryable: self.is_retryable(),
            retry_after_secs: self.retry_after().map(whole_seconds),
            outcome_unknown: self.outcome_unknown(),
            resource,
            id,
            job: match self {
                Self::JobFollowFailed { job, .. } => Some(*job),
                Self::ConnectionLost { job } => *job,
                _ => None,
            },
            fingerprint: match self {
                Self::UntrustedCertificate { sha256, .. } => Some(sha256.to_string()),
                _ => None,
            },
        }
    }

    /// Keeps only the documented call-error fields from the wire response.
    pub(crate) fn from_rpc(
        method: &str,
        mut error: serde_json::Value,
        api_key: &SecretScrubber,
    ) -> Self {
        let Some(code) = error.get("code").and_then(serde_json::Value::as_i64) else {
            return Self::unexpected(&api_key.scrub_text(method), Some("error.code"));
        };
        let data = error
            .get_mut("data")
            .map_or(serde_json::Value::Null, serde_json::Value::take);
        let errname = data.get("errname").and_then(serde_json::Value::as_str);
        match (code, errname) {
            (-32001, Some("EBUSY")) if method == "auth.login_ex" => Self::RateLimited {
                retry_after: Duration::from_secs(60),
            },
            (_, Some("ENOTAUTHENTICATED")) => Self::SessionEnded,
            (-32601, _) | (-32001, Some("ENOMETHOD")) => Self::MethodUnavailable {
                method: api_key.scrub_text(method),
                code,
            },
            (-32001, Some("EACCES")) => Self::NotAuthorized {
                method: api_key.scrub_text(method),
            },
            _ => {
                // A refusal by the JSON-RPC layer, such as a reached limit, has no `data`.
                let reason = [data.get("reason"), error.get("message")]
                    .into_iter()
                    .flatten()
                    .find_map(serde_json::Value::as_str)
                    .unwrap_or("no reason given");
                let api = ApiError::from_details(method, Some(code), reason, &data, api_key);
                if code == -32602 {
                    Self::InvalidArguments(api)
                } else {
                    Self::Api(api)
                }
            }
        }
    }
}

/// `TrueNAS`'s details for a failed call, with the API key removed at construction.
#[derive(Clone)]
#[non_exhaustive]
pub struct ApiError {
    method: Box<str>,
    code: Option<i64>,
    errname: Option<Box<str>>,
    errno: Option<i64>,
    reason: Box<str>,
    fields: Box<[ArgumentError]>,
    extra: Option<Box<serde_json::Value>>,
}

impl ApiError {
    pub(crate) fn from_details(
        method: &str,
        code: Option<i64>,
        reason: &str,
        details: &serde_json::Value,
        api_key: &SecretScrubber,
    ) -> Self {
        use serde_json::Value;
        let extra = details.get("extra").cloned().map(|mut extra| {
            api_key.scrub_json(&mut extra);
            Box::new(extra)
        });
        let validation = code == Some(-32602)
            || (code.is_none()
                && details.get("type").and_then(Value::as_str) == Some("VALIDATION"));
        let fields = if validation {
            extra
                .as_deref()
                .and_then(|value| Vec::deserialize(value).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            method: api_key.scrub_text(method).into(),
            code,
            reason: bound_message(api_key.scrub_text(reason)).into(),
            errno: details
                .get(if code.is_some() { "error" } else { "errno" })
                .and_then(Value::as_i64),
            errname: details
                .get("errname")
                .and_then(Value::as_str)
                .map(|name| api_key.scrub_text(name).into()),
            fields: fields.into_boxed_slice(),
            extra,
        }
    }

    /// The method that was called.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The JSON-RPC error code, or `None` for a failure received in a job event.
    pub const fn code(&self) -> Option<i64> {
        self.code
    }

    /// The `TrueNAS` error name, when sent.
    pub fn errname(&self) -> Option<&str> {
        self.errname.as_deref()
    }

    /// The `TrueNAS` errno, when sent.
    pub const fn errno(&self) -> Option<i64> {
        self.errno
    }

    /// The reason given by `TrueNAS`, with the API key removed.
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// The argument errors from a validation response.
    pub fn fields(&self) -> &[ArgumentError] {
        &self.fields
    }

    /// The `TrueNAS` `extra` member with the API key removed, when sent.
    pub fn extra(&self) -> Option<&serde_json::Value> {
        self.extra.as_deref()
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.method, self.reason)?;
        if let Some(errname) = &self.errname {
            write!(f, " [{errname}]")?;
        }
        Ok(())
    }
}

impl fmt::Debug for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiError")
            .field("method", &self.method)
            .field("code", &self.code)
            .field("errname", &self.errname)
            .field("errno", &self.errno)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// A `TrueNAS` validation entry containing an optional argument path, message and errno.
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct ArgumentError(
    /// The argument path, when present.
    pub Option<String>,
    /// The validation message with the API key removed.
    pub String,
    /// The validation errno for this argument.
    pub i64,
);

/// Truncates `message` to [`MAX_ERROR_MESSAGE_BYTES`] on a character boundary.
fn bound_message(message: String) -> String {
    bound(message, MAX_ERROR_MESSAGE_BYTES)
}

/// Truncates `text` to `limit` bytes on a character boundary.
fn bound(mut text: String, limit: usize) -> String {
    text.truncate(text.floor_char_boundary(limit));
    text
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::io;
    use std::time::Duration;

    use super::{Error, MAX_ERROR_MESSAGE_BYTES};
    use crate::{SecretString, secret::SecretScrubber};

    const SENTINEL: &str = "sentinel-body-value";

    fn interrupted() -> Error {
        Error::CallInterrupted {
            reason: crate::Interruption::ClientClosed,
        }
    }

    #[test]
    fn login_failure_permanence_matches_known_terminal_variants() {
        use super::LoginFailure;

        assert!(LoginFailure::Rejected.is_permanent());
        assert!(LoginFailure::Expired.is_permanent());
        assert!(LoginFailure::Denied.is_permanent());
        assert!(!LoginFailure::Other("SCRAM_RESPONSE".into()).is_permanent());
    }

    fn connection_kind_cases(cert: Error) -> [(Error, &'static str); 12] {
        use super::LoginFailure;

        [
            (
                Error::cannot_connect(
                    io::ErrorKind::ConnectionRefused.into(),
                    &SecretScrubber::from("test-key"),
                ),
                "cannot_connect",
            ),
            (cert, "untrusted_certificate"),
            (
                Error::Redirected {
                    status: 307,
                    target: None,
                },
                "redirected",
            ),
            (
                Error::ApiVersionNotServed {
                    requested: crate::ApiVersion::PINNED.into(),
                    served: None,
                },
                "api_version_not_served",
            ),
            (
                Error::Connection("connect", io::Error::from(io::ErrorKind::TimedOut).into()),
                "connection",
            ),
            (Error::LoginTimeout, "login_timeout"),
            (Error::LoginFailed(LoginFailure::Rejected), "login_rejected"),
            (Error::LoginFailed(LoginFailure::Expired), "login_expired"),
            (Error::LoginFailed(LoginFailure::Denied), "login_denied"),
            (
                Error::LoginFailed(LoginFailure::Other("SCRAM_RESPONSE".into())),
                "login_failed",
            ),
            (
                Error::NotAuthorized {
                    method: "user.query".into(),
                },
                "not_authorized",
            ),
            (
                Error::RateLimited {
                    retry_after: Duration::from_secs(60),
                },
                "rate_limited",
            ),
        ]
    }

    fn refusal_kind_cases() -> [(Error, &'static str); 5] {
        [
            (
                <crate::Pool as crate::query::Queryable>::FIELDS
                    .sort("scan")
                    .unwrap_err()
                    .into(),
                "invalid_query",
            ),
            (
                Error::NoChanges {
                    method: "pool.dataset.update".into(),
                    fields: "comments, quota or readonly",
                },
                "no_changes",
            ),
            (
                Error::AccessRefused {
                    method: "service.start".into(),
                    class: crate::MethodClass::Write,
                    level: crate::MethodClass::Read,
                    unclassified: false,
                },
                "access_refused",
            ),
            (
                Error::ConfirmationRequired {
                    method: "service.stop".into(),
                    unclassified: false,
                },
                "confirmation_required",
            ),
            (
                Error::Declined {
                    method: "service.stop".into(),
                    unclassified: false,
                },
                "declined",
            ),
        ]
    }

    async fn rejected_certificate() -> Error {
        use truenas_fake::{Fake, Leaf};

        let server = Fake::default().listen(Leaf::OtherHost).await.unwrap();
        crate::Client::builder(&server.base_url, "admin", SecretString::from(SENTINEL))
            .trust(crate::Trust::CaPem(server.ca_pem))
            .connect()
            .await
            .expect_err("the leaf names a different host")
    }

    #[tokio::test]
    async fn each_variant_has_its_own_kind() {
        let cert = rejected_certificate().await;
        let sentinel = SecretScrubber::from(SENTINEL);
        let rpc = |code| {
            Error::from_rpc(
                "pool.snapshot.delete",
                serde_json::json!({"code": code, "data": {
                    "reason": format!("dataset {SENTINEL} does not exist")
                }}),
                &sentinel,
            )
        };
        let cases = [
            (rpc(-32001), "api"),
            (rpc(-32602), "invalid_arguments"),
            (
                Error::JobFailed(super::ApiError::from_details(
                    "service.control",
                    None,
                    "rs18-nosuch",
                    &serde_json::Value::Null,
                    &sentinel,
                )),
                "job_failed",
            ),
            (
                Error::NotFound {
                    resource: super::Resource::Job,
                    id: 854.into(),
                },
                "not_found",
            ),
            (Error::JobCannotBeFollowed, "job_cannot_be_followed"),
            (
                Error::JobFollowFailed {
                    job: crate::JobId::from(854),
                    source: Box::new(Error::CallTimedOut),
                },
                "job_follow_failed",
            ),
            (Error::JobAborted, "job_aborted"),
            (rpc(-32601), "method_unavailable"),
            (Error::unexpected("pool.query", None), "unexpected_response"),
            (
                Error::SubscriptionEnded {
                    name: "alert.list".into(),
                },
                "subscription_ended",
            ),
            (Error::ClientClosed, "client_closed"),
            (interrupted(), "call_interrupted"),
            (Error::RequestTooLarge, "request_too_large"),
            (
                Error::InvalidConnection("username is required"),
                "invalid_connection",
            ),
            (Error::MissingApiKey, "missing_api_key"),
            (io::Error::from(io::ErrorKind::NotFound).into(), "io"),
            (Error::InvalidParams, "invalid_params"),
            (Error::ConnectionLost { job: None }, "connection_lost"),
            (Error::SessionEnded, "session_ended"),
            (Error::CallTimedOut, "call_timed_out"),
        ];
        let mut names = Vec::new();
        for (error, expected) in cases
            .into_iter()
            .chain(connection_kind_cases(cert))
            .chain(refusal_kind_cases())
        {
            assert_eq!(error.kind().as_str(), expected, "{error:?}");
            check_report(&error, expected);
            names.push(expected);
        }
        names.sort_unstable();
        let mut inventory = super::ErrorKind::ALL
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>();
        inventory.sort_unstable();
        assert_eq!(names, inventory);
    }

    fn check_report(error: &Error, expected: &str) {
        let report = serde_json::json!(error.clone().report());
        assert_eq!(report["kind"], expected);
        let keys = [
            "kind",
            "message",
            "method",
            "errname",
            "retryable",
            "retry_after_secs",
            "outcome_unknown",
            "resource",
            "id",
            "job",
            "fingerprint",
        ];
        assert_eq!(report.as_object().unwrap().len(), keys.len());
        assert!(keys.iter().all(|key| report.get(key).is_some()));
        assert!(!report.to_string().contains(SENTINEL));
    }

    #[test]
    fn missing_resource_report_names_resource_and_id() {
        let id = "tank/missing@a";
        let error = Error::NotFound {
            resource: super::Resource::Snapshot,
            id: id.to_owned().into(),
        };
        let report = serde_json::json!(error.report());
        assert_eq!(report["kind"], "not_found");
        assert_eq!(report["id"], id);
        assert_eq!(report["resource"], "snapshot");
        assert_eq!(report["message"], "snapshot \"tank/missing@a\" not found");
    }

    #[test]
    fn rpc_reason_is_redacted_before_it_is_bounded_at_a_utf8_boundary() {
        let key = SecretScrubber::from("secret&key-tail");
        let prefix = "rejected apikey=******** password=other ";
        let padding = "a".repeat(MAX_ERROR_MESSAGE_BYTES - prefix.len() - 1);
        let error = Error::from_rpc(
            "pool.snapshot.create",
            serde_json::json!({"code": -32001, "data": {
                "reason": format!("rejected apikey=secret&key-tail password=other {padding}éend"),
                "extra": {"secret&key-tail": ["secret&key-tail", {"password": "other"}]},
                "trace": {"formatted": SENTINEL}
            }}),
            &key,
        );
        let Error::Api(api) = &error else {
            panic!("expected an Api error: {error:?}");
        };
        assert_eq!(api.reason(), format!("{prefix}{padding}"));
        assert_eq!(api.reason().len(), MAX_ERROR_MESSAGE_BYTES - 1);
        assert_eq!(error.report().message, api.to_string());
        assert_eq!(
            api.extra(),
            Some(&serde_json::json!({"********": ["********", {"password": "other"}]}))
        );
        assert!(!format!("{error:?}").contains(SENTINEL));
        assert!(!error.to_string().contains(SENTINEL));
        assert!(!format!("{error:?}").contains("extra"));
    }

    #[test]
    fn api_key_is_masked_in_the_method_and_every_name_the_server_sends() {
        let key = SecretScrubber::from(SENTINEL);
        for (wire, kind) in [
            (serde_json::json!({"code": "text"}), "unexpected_response"),
            (serde_json::json!({"code": -32601}), "method_unavailable"),
            (
                serde_json::json!({"code": -32001, "data": {"errname": "EACCES"}}),
                "not_authorized",
            ),
            (
                serde_json::json!({"code": -32001, "data": {"errname": SENTINEL}}),
                "api",
            ),
        ] {
            let error = Error::from_rpc(&format!("pool.{SENTINEL}"), wire, &key);
            let report = error.report();
            assert_eq!(report.kind.as_str(), kind);
            assert_eq!(report.method.as_deref(), Some("pool.********"));
            let shown = format!("{error} {error:?} {}", serde_json::json!(report));
            assert!(!shown.contains(SENTINEL), "{shown}");
        }

        assert_eq!(
            super::LoginFailure::from_response(&format!("NEW_{SENTINEL}"), &key),
            super::LoginFailure::Other("NEW_********".into())
        );
    }

    #[test]
    fn invalid_arguments_preserves_entries_with_and_without_paths() {
        // Combine an entry without a path and one with a path.
        let missing = "'tank/rs18-ds@rs18-snap1' could not be found";
        let busy = "'tank/rs18-ds@rs18-snap1' is used by these clones: tank/rs18-clone";
        let error = Error::from_rpc(
            "pool.snapshot.delete",
            serde_json::json!({"code": -32602, "data": {
                "errname": "EINVAL",
                "error": 22,
                "reason": format!("[ENOENT] None: {missing}"),
                "extra": [[null, missing, 2], ["zfs.resource.snapshot.destroy", busy, 16]]
            }}),
            &SecretScrubber::from(SENTINEL),
        );
        let Error::InvalidArguments(api) = error else {
            panic!("expected an InvalidArguments error: {error:?}");
        };
        let [pathless, named] = api.fields() else {
            panic!(
                "expected two validation entries, got {}",
                api.fields().len()
            );
        };
        assert_eq!(
            (pathless.0.as_deref(), pathless.1.as_str(), pathless.2),
            (None, missing, 2)
        );
        assert_eq!(
            (named.0.as_deref(), named.1.as_str(), named.2),
            (Some("zfs.resource.snapshot.destroy"), busy, 16)
        );
    }

    #[test]
    fn unexpected_response_names_method_and_field_without_the_api_key() {
        let key = SecretScrubber::from(SENTINEL);
        let error = Error::undecoded(Some(format!("[0].{SENTINEL}.size")))
            .in_reply_to(&format!("pool.{SENTINEL}"), &key);
        assert_eq!(
            error.to_string(),
            "unexpected response from TrueNAS to pool.********: [0].********.size is missing or has an unexpected form"
        );
        assert_eq!(error.report().method.as_deref(), Some("pool.********"));
        assert!(!format!("{error:?}").contains(SENTINEL));

        let kept = error.in_reply_to("core.ping", &key);
        assert_eq!(kept.report().method.as_deref(), Some("pool.********"));
        assert_eq!(
            Error::undecoded(None).to_string(),
            "unexpected response from TrueNAS"
        );

        let long = Error::undecoded(Some("é".repeat(1024))).in_reply_to("app.query", &key);
        let Error::UnexpectedResponse {
            field: Some(field), ..
        } = long
        else {
            panic!("expected a bounded field: {long:?}");
        };
        assert_eq!(field.len(), super::MAX_FIELD_PATH_BYTES);
    }

    #[test]
    fn rpc_error_without_data_keeps_its_code_and_message() {
        let from_rpc = |error| Error::from_rpc("core.ping", error, &SecretScrubber::from(SENTINEL));
        let error = from_rpc(serde_json::json!({
            "code": -32000, "message": format!("Too many concurrent calls {SENTINEL}")
        }));
        let Error::Api(api) = &error else {
            panic!("expected an API error: {error:?}");
        };
        assert_eq!(api.code(), Some(-32000));
        assert_eq!(api.reason(), "Too many concurrent calls ********");

        let silent = from_rpc(serde_json::json!({"code": -32600}));
        assert_eq!(silent.to_string(), "core.ping: no reason given");

        let unreadable = from_rpc(serde_json::json!({"code": "text", "message": SENTINEL}));
        assert!(
            matches!(&unreadable, Error::UnexpectedResponse { field: Some(field), .. } if field == "error.code"),
            "{unreadable:?}"
        );
    }

    #[test]
    fn reported_retry_wait_rounds_up_to_whole_seconds() {
        for (millis, seconds) in [(1, 1), (1_000, 1), (59_001, 60), (60_000, 60)] {
            let error = Error::RateLimited {
                retry_after: Duration::from_millis(millis),
            };
            assert_eq!(error.report().retry_after_secs, Some(seconds));
            let message = error.to_string();
            assert!(
                message.contains(&format!("retry after {seconds}s.")),
                "{message}"
            );
        }
    }

    #[test]
    fn retry_hint_and_unknown_outcome_are_independent() {
        for (error, wait, unknown) in [
            (
                Error::RateLimited {
                    retry_after: Duration::from_secs(5),
                },
                Some(Duration::from_secs(5)),
                false,
            ),
            (Error::ConnectionLost { job: None }, None, true),
            (interrupted(), None, true),
            (Error::ClientClosed, None, false),
            (Error::unexpected("pool.query", None), None, false),
        ] {
            assert_eq!(error.is_retryable(), wait.is_some());
            assert_eq!(error.retry_after(), wait);
            assert_eq!(error.outcome_unknown(), unknown);
        }
    }

    #[test]
    fn is_unclassified_matches_only_unclassified_policy_refusals() {
        for (error, expected) in [
            (
                Error::AccessRefused {
                    method: "core.bulk".into(),
                    class: crate::MethodClass::Destructive,
                    level: crate::MethodClass::Write,
                    unclassified: true,
                },
                true,
            ),
            (
                Error::AccessRefused {
                    method: "service.stop".into(),
                    class: crate::MethodClass::Destructive,
                    level: crate::MethodClass::Write,
                    unclassified: false,
                },
                false,
            ),
            (
                Error::ConfirmationRequired {
                    method: "core.bulk".into(),
                    unclassified: true,
                },
                true,
            ),
            (
                Error::ConfirmationRequired {
                    method: "service.stop".into(),
                    unclassified: false,
                },
                false,
            ),
            (
                Error::Declined {
                    method: "core.bulk".into(),
                    unclassified: true,
                },
                true,
            ),
            (
                Error::Declined {
                    method: "service.stop".into(),
                    unclassified: false,
                },
                false,
            ),
            (Error::unexpected("pool.query", None), false),
        ] {
            assert_eq!(error.is_unclassified(), expected, "{error:?}");
        }
    }

    #[test]
    fn error_kind_round_trips_through_serde() {
        for &kind in super::ErrorKind::ALL {
            let value = serde_json::to_value(kind).unwrap();
            assert_eq!(value, kind.as_str());
            let decoded: super::ErrorKind = serde_json::from_value(value).unwrap();
            assert_eq!(decoded, kind);
        }
        let _err = serde_json::from_str::<super::ErrorKind>("\"unknown_kind\"").unwrap_err();
    }

    fn chain_text(error: &Error) -> String {
        let mut text = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            text.push_str(": ");
            text.push_str(&cause.to_string());
            source = cause.source();
        }
        text
    }

    #[test]
    fn chain_prints_each_cause_once() {
        let io = Error::from(io::Error::new(io::ErrorKind::NotFound, "missing.key"));
        assert_eq!(chain_text(&io).matches("missing.key").count(), 1);
    }

    #[test]
    fn report_message_per_variant() {
        let cause = std::fs::metadata("").unwrap_err();
        assert!(cause.raw_os_error().is_some());
        let expected_dial = format!("dial failed: {cause}");
        for (error, expected) in [
            (
                Error::Connection("dial failed", cause.into()),
                expected_dial.as_str(),
            ),
            (
                Error::from(io::Error::other("missing.key")),
                "I/O error: missing.key",
            ),
            (
                Error::MissingApiKey,
                "no API key configured; set TRUENAS_API_KEY, TRUENAS_API_KEY_FILE, --api-key, or api_key in config.toml",
            ),
        ] {
            let message = error.report().message;
            assert_eq!(message, expected, "for {error:?}");
            assert_eq!(error.public_message(), expected);
        }
    }

    #[test]
    fn is_not_found_matches_not_found_and_enoent_api_errors() {
        let not_found = Error::NotFound {
            resource: super::Resource::Dataset,
            id: "tank/missing".to_owned().into(),
        };
        assert!(not_found.is_not_found());

        let enoent = Error::from_rpc(
            "pool.dataset.get_instance",
            serde_json::json!({"code": -32001, "data": {"errname": "ENOENT", "reason": "missing"}}),
            &SecretScrubber::from(SENTINEL),
        );
        assert!(enoent.is_not_found());

        let other = Error::unexpected("pool.query", None);
        assert!(!other.is_not_found());
    }
}
