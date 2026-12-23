//! System identity, clock and hardware information.

use serde::{Deserialize, Serialize};

use crate::{Client, Result, Timestamp};

/// The system area of an authenticated client.
#[non_exhaustive]
pub struct System<'a>(&'a Client);

impl Client {
    /// Accesses system information on this connection.
    pub fn system(&self) -> System<'_> {
        System(self)
    }
}

impl System<'_> {
    /// Reads the system's release, clock, memory and processor load.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`](crate::Call::send).
    #[doc(alias = "system.info")]
    pub async fn info(&self) -> Result<SystemInfo> {
        self.0.call("system.info", ()).decode().send().await
    }
}

/// Selected fields from `system.info`. JSON output renders the clock in UTC.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct SystemInfo {
    /// Installed release.
    pub version: String,
    /// Host name reported by the system.
    pub hostname: String,
    /// Seconds since boot, including the fractional part.
    pub uptime_seconds: f64,
    /// System clock at the time of the call.
    #[serde(serialize_with = "Timestamp::serialize_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::rendered_schema")
    )]
    pub datetime: Timestamp,
    /// Configured time zone.
    pub timezone: String,
    /// Physical memory in bytes.
    pub physmem: u64,
    /// Number of logical processors.
    pub cores: u32,
    /// System load averages.
    pub loadavg: Vec<f64>,
}
