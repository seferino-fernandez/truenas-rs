//! Shared arguments, execution, post-send read-backs, notes and outcomes for typed changes.
mod dataset;
mod job;
mod pool;
mod service;
mod shares;
mod size;
mod snapshot;

pub use dataset::{DeleteDataset, NewDataset, UpdateDataset};
pub use job::AbortJob;
pub use pool::{ScrubAction, ScrubPool};
pub use service::{RestartService, StartService, StopService, UpdateService};
pub use shares::{
    DeleteNfsShare, DeleteSmbShare, NewNfsShare, NewSmbShare, UpdateNfsShare, UpdateSmbShare,
};
pub use size::parse_size;
pub use snapshot::{DeleteSnapshot, NewSnapshot, RollbackSnapshot, SnapshotId};

use clap::{Args, ValueEnum};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use truenas_core::{Call, Client, Error as ClientError, JobCall, JobId};

use crate::unexpected_response;

/// Permission preset for a new filesystem.
#[derive(Clone, Copy, Debug, ValueEnum, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ShareType {
    /// General-purpose filesystem.
    Generic,
    /// SMB share.
    Smb,
    /// NFS share.
    Nfs,
}

impl From<ShareType> for truenas_core::ShareType {
    fn from(value: ShareType) -> Self {
        match value {
            ShareType::Generic => Self::Generic,
            ShareType::Smb => Self::Smb,
            ShareType::Nfs => Self::Nfs,
        }
    }
}

/// Directory-share protocol associated with a backing service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareProtocol {
    /// NFS directory shares (`nfs` service).
    Nfs,
    /// SMB directory shares (`cifs` service).
    Smb,
}

impl ShareProtocol {
    /// Uppercase protocol label used in user-facing notes and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nfs => "NFS",
            Self::Smb => "SMB",
        }
    }

    /// System service name that serves this share protocol.
    pub const fn service(self) -> &'static str {
        match self {
            Self::Nfs => "nfs",
            Self::Smb => "cifs",
        }
    }
}

/// A semantic follow-up note attached to a completed typed change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeNote {
    /// Front-end-agnostic prose describing what changed.
    Message(String),
    /// A share was created while its backing service is not running.
    ShareServiceNotRunning {
        /// Share protocol whose service is stopped.
        protocol: ShareProtocol,
    },
    /// A share was created, but the backing service record omitted its state.
    ShareServiceStateUnknown {
        /// Share protocol whose service state was missing.
        protocol: ShareProtocol,
    },
}

impl ChangeNote {
    /// Renders this note into prose, using `start_service` to format the
    /// front-end command or tool that starts a stopped share service.
    pub fn render(&self, start_service: impl FnOnce(&'static str) -> String) -> String {
        match self {
            Self::Message(text) => text.clone(),
            Self::ShareServiceNotRunning { protocol } => {
                let service = protocol.service();
                format!(
                    "The {} service (`{service}`) is not running, so this share cannot be reached yet. Start it with `{}`.",
                    protocol.label(),
                    start_service(service),
                )
            }
            Self::ShareServiceStateUnknown { protocol } => format!(
                "The share was created. The {} service state could not be determined.",
                protocol.label(),
            ),
        }
    }
}

/// Completed result of a [`TypedChange`] along with any follow-up notes.
#[derive(Debug)]
pub struct ChangeOutcome<T> {
    /// Typed output returned by the change or its post-send read-back.
    pub output: T,
    /// Follow-up notes describing what changed or what to do next.
    pub notes: Vec<ChangeNote>,
}

/// Failure during a [`TypedChange`].
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    /// The primary change call failed before completing.
    #[error(transparent)]
    Send(#[from] Box<ClientError>),
    /// `TrueNAS` answered the change, but its reply could not be read, or the change
    /// completed and the post-send read-back failed.
    #[error("{cause}")]
    AfterChange {
        /// The failure found after the change.
        cause: Box<ClientError>,
        /// Context explaining what is known about the change and what failed.
        context: &'static str,
    },
}

impl ChangeError {
    /// The underlying `truenas-core` error.
    pub fn client_error(&self) -> &ClientError {
        match self {
            Self::Send(error) | Self::AfterChange { cause: error, .. } => error,
        }
    }
}

impl From<ClientError> for ChangeError {
    fn from(error: ClientError) -> Self {
        Self::Send(Box::new(error))
    }
}

/// Outcome of deleting a resource by its identifier.
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Deleted<Id> {
    /// Identifier of the deleted resource.
    pub id: Id,
    /// Always `true` once deletion succeeds.
    pub deleted: bool,
}

impl<Id> Deleted<Id> {
    /// Records that the resource identified by `id` was deleted.
    pub const fn new(id: Id) -> Self {
        Self { id, deleted: true }
    }
}

/// Outcome of rolling a dataset back to a snapshot.
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RolledBack {
    /// Snapshot identifier the dataset was rolled back to.
    pub id: String,
    /// Always `true` once rollback succeeds.
    pub rolled_back: bool,
}

/// Outcome of requesting a job abort.
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AbortRequested {
    /// Job identifier sent to `core.job_abort`.
    pub id: JobId,
    /// Always `true` once the abort request is accepted.
    pub abort_requested: bool,
}

/// A typed-slice write or destructive operation executed through a single [`Call`].
pub trait TypedChange: Sized + Send + 'static {
    /// `TrueNAS` JSON-RPC method name.
    const METHOD: &'static str;
    /// Usage summary shown when front-end arguments do not parse.
    const USAGE: &'static str;
    /// Wire type decoded from the primary call.
    type Wire: DeserializeOwned + Send + 'static;
    /// Typed output returned to front ends after any post-send read-back.
    type Output: Serialize + JsonSchema + Send + 'static;
    /// Owned context carried from preparation to post-send processing.
    type State: Send + Sync + 'static;

    /// Builds the wire call and captures any state needed after sending.
    fn build(self, client: &Client) -> (Call<Self::Wire>, Self::State);

    /// Completes the change after the primary call succeeds.
    fn finish(
        client: Client,
        wire: Self::Wire,
        state: Self::State,
    ) -> impl Future<Output = Result<ChangeOutcome<Self::Output>, ChangeError>> + Send;

    /// Prepares the exact call to preview, confirm and send.
    fn prepare(self, client: &Client) -> PreparedChange<Self> {
        let (call, state) = self.build(client);
        PreparedChange {
            client: client.clone(),
            call,
            state,
        }
    }
}

/// A prepared typed change holding the exact [`Call`] that will be previewed and sent.
pub struct PreparedChange<C: TypedChange> {
    client: Client,
    call: Call<C::Wire>,
    state: C::State,
}

impl<C: TypedChange> PreparedChange<C> {
    /// Returns the exact wire call that will be sent.
    pub fn call(&self) -> &Call<C::Wire> {
        &self.call
    }

    /// Sends the prepared call and runs any post-send read-back and note generation.
    ///
    /// # Errors
    /// Returns [`ChangeError::Send`] if the primary call fails, or
    /// [`ChangeError::AfterChange`] if its reply cannot be read or a follow-up read fails
    /// after the change succeeded.
    pub async fn send(self) -> Result<ChangeOutcome<C::Output>, ChangeError> {
        let wire = self.call.send().await.map_err(|cause| {
            if matches!(cause, ClientError::UnexpectedResponse { .. }) {
                unreadable_reply(cause)
            } else {
                cause.into()
            }
        })?;
        C::finish(self.client, wire, self.state).await
    }
}

impl<C: TypedChange> AsRef<Call<C::Wire>> for PreparedChange<C> {
    fn as_ref(&self) -> &Call<C::Wire> {
        &self.call
    }
}

/// A typed-slice write or destructive operation executed through a [`JobCall`].
pub trait TypedJob: Sized + Send + 'static {
    /// `TrueNAS` JSON-RPC method name.
    const METHOD: &'static str;
    /// Usage summary shown when front-end arguments do not parse.
    const USAGE: &'static str;
    /// Wire type decoded when the job finishes.
    type Output: DeserializeOwned + Send + 'static;

    /// Prepares the job call to preview, confirm and start or follow.
    fn prepare(self, client: &Client) -> JobCall<Self::Output>;
}

/// Deserializes a present value into `Some(T)`, rejecting explicit `null` while
/// allowing fields paired with `#[serde(default)]` to be omitted.
///
/// # Errors
/// Returns the underlying deserializer error if the value cannot be decoded as `T`.
pub fn deserialize_some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// The error for a failed `read` that follows a completed change.
pub(crate) fn after_change_error(
    cause: ClientError,
    read: &str,
    context: &'static str,
) -> ChangeError {
    let cause = if matches!(cause, ClientError::NotFound { .. }) {
        unexpected_response(read, None)
    } else {
        cause
    };
    ChangeError::AfterChange {
        cause: Box::new(cause),
        context,
    }
}

/// The error for a change that `TrueNAS` answered with something unusable. Sending it again
/// could repeat it.
pub(crate) fn unreadable_reply(cause: ClientError) -> ChangeError {
    ChangeError::AfterChange {
        cause: Box::new(cause),
        context: "TrueNAS answered the change, but the reply could not be read. Check whether the change was made before sending it again.",
    }
}

pub(crate) fn ready_outcome<T>(
    output: T,
    notes: Vec<ChangeNote>,
) -> std::future::Ready<Result<ChangeOutcome<T>, ChangeError>> {
    std::future::ready(Ok(ChangeOutcome { output, notes }))
}

pub(crate) fn ready_deleted<Id>(
    id: Id,
) -> std::future::Ready<Result<ChangeOutcome<Deleted<Id>>, ChangeError>> {
    ready_outcome(Deleted::new(id), Vec::new())
}

pub(crate) fn ready_record<T>(
    method: &str,
    record: T,
    field: &str,
    identity: impl FnOnce(&T) -> Option<&str>,
    verb: &str,
) -> std::future::Ready<Result<ChangeOutcome<T>, ChangeError>> {
    let note = identity(&record).map(|id| ChangeNote::Message(format!("{verb} {id}")));
    let result = note
        .ok_or_else(|| unreadable_reply(unexpected_response(method, Some(field))))
        .map(|note| ChangeOutcome {
            output: record,
            notes: vec![note],
        });
    std::future::ready(result)
}

macro_rules! flatten_target {
    ($name:ident, $method:literal, $target:ty) => {
        #[doc = concat!("Arguments for `", $method, "`.")]
        #[derive(Clone, Args, Deserialize, JsonSchema)]
        pub struct $name {
            #[command(flatten)]
            #[serde(flatten)]
            target: $target,
        }
    };
}
pub(crate) use flatten_target;

#[cfg(test)]
mod tests;
