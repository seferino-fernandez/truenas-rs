//! Alerts raised by the system.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Client, Result, Timestamp};

/// Alerts on an authenticated connection.
#[non_exhaustive]
pub struct Alerts<'a>(&'a Client);

impl Client {
    /// Accesses the system's alerts.
    pub fn alerts(&self) -> Alerts<'_> {
        Alerts(self)
    }
}

impl Alerts<'_> {
    /// Reads every current alert, including dismissed alerts.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    #[doc(alias = "alert.list")]
    pub async fn list(&self) -> Result<Vec<Alert>> {
        self.0.call("alert.list", ()).decode().send().await
    }
}

/// A system alert. The printed record includes its identity and current message.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Alert {
    /// Alert identifier.
    pub uuid: String,
    /// Severity reported by the system.
    pub level: String,
    /// Time the alert was raised.
    #[serde(serialize_with = "Timestamp::serialize_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::rendered_schema")
    )]
    pub datetime: Timestamp,
    /// Time the alert last occurred. Left out when the alert is serialized.
    #[serde(skip_serializing)]
    pub last_occurrence: Timestamp,
    /// Whether the alert was dismissed.
    pub dismissed: bool,
    /// Rendered message, if supplied.
    pub formatted: Option<String>,
    /// Class-specific arguments in their original JSON form. Left out when the alert is
    /// serialized.
    #[serde(skip_serializing)]
    pub args: Value,
}
