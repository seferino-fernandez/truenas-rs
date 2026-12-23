//! System update availability.

use crate::{Client, Result, wire::wire_names};
use serde::{Deserialize, Serialize};

/// System updates on an authenticated connection.
#[non_exhaustive]
pub struct Updates<'a>(&'a Client);

impl Client {
    /// Accesses system updates.
    pub fn updates(&self) -> Updates<'_> {
        Updates(self)
    }
}

impl Updates<'_> {
    /// Reads the status of the update check and the available version.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    #[doc(alias = "update.status")]
    pub async fn status(&self) -> Result<UpdateStatus> {
        self.0.call("update.status", ()).decode().send().await
    }
}

wire_names! {
    /// Outcome of the system's update check.
    UpdateCode {
        /// The system checked for an update.
        Normal => "NORMAL",
        /// The check reported an error.
        Error => "ERROR"
    }
}

/// Update status and the release available for installation.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct UpdateStatus {
    /// Outcome reported by the system.
    pub code: UpdateCode,
    /// Version offered by the update check.
    pub new_version: Option<String>,
}

impl<'de> Deserialize<'de> for UpdateStatus {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Response {
            code: UpdateCode,
            status: Option<Status>,
        }
        #[derive(Deserialize)]
        struct Status {
            new_version: Option<Release>,
        }
        #[derive(Deserialize)]
        struct Release {
            version: String,
        }

        let Response { code, status } = Response::deserialize(deserializer)?;
        let new_version = status
            .filter(|_| code != UpdateCode::Error)
            .and_then(|s| s.new_version)
            .map(|release| release.version);
        Ok(Self { code, new_version })
    }
}
