//! Identifiers the server assigns, one type per kind of resource.

use std::{fmt, num::ParseIntError, str::FromStr};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ResourceId;

/// Defines a number that cannot be passed where another kind of id is expected.
/// It reads and prints as the bare number everywhere.
macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident;)+) => {$(
        $(#[$doc])*
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(u64);

        // The derive would copy this type's Rust documentation into every schema.
        #[cfg(feature = "schema")]
        impl schemars::JsonSchema for $name {
            fn inline_schema() -> bool {
                u64::inline_schema()
            }

            fn schema_name() -> std::borrow::Cow<'static, str> {
                u64::schema_name()
            }

            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                u64::json_schema(generator)
            }
        }

        impl From<u64> for $name {
            fn from(id: u64) -> Self {
                Self(id)
            }
        }

        impl From<$name> for u64 {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl From<$name> for ResourceId {
            fn from(id: $name) -> Self {
                Self::Number(id.0)
            }
        }

        impl From<$name> for Value {
            fn from(id: $name) -> Self {
                Self::from(id.0)
            }
        }

        impl FromStr for $name {
            type Err = ParseIntError;

            fn from_str(input: &str) -> Result<Self, ParseIntError> {
                input.parse().map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    )+};
}

ids! {
    /// A server job identifier, valid only until the `TrueNAS` API service restarts.
    ///
    /// # Examples
    ///
    /// ```
    /// use truenas_core::JobId;
    ///
    /// let id: JobId = "854".parse()?;
    /// assert_eq!(id, JobId::from(854));
    /// assert_eq!(id.to_string(), "854");
    /// # Ok::<(), std::num::ParseIntError>(())
    /// ```
    JobId;
    /// An NFS share identifier. An SMB share can have the same number.
    ///
    /// ```compile_fail
    /// # async fn example(client: &truenas_core::Client, smb: truenas_core::SmbShareId) {
    /// client.nfs_shares().delete(smb); // expected `NfsShareId`, found `SmbShareId`
    /// # }
    /// ```
    NfsShareId;
    /// An SMB share identifier. An NFS share can have the same number.
    SmbShareId;
}
