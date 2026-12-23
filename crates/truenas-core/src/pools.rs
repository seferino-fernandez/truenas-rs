//! Storage pools and their scans.

use crate::query::{
    Query, Queryable,
    fields::{Field, FieldMap, FieldType, Sort},
};
use crate::{Client, Timestamp, wire::wire_names};
use serde::{Deserialize, Serialize};

/// Action sent to a pool scrub job.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all(serialize = "UPPERCASE", deserialize = "lowercase"))]
#[non_exhaustive]
pub enum ScrubAction {
    /// Begin checking the pool.
    #[default]
    Start,
    /// Pause the current scan.
    Pause,
    /// Stop the current scan.
    Stop,
}

impl Queryable for Pool {
    const METHOD: &'static str = "pool.query";

    /// Printed fields and supported operations for a pool query.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("name", FieldType::Text, true, Sort::Plain, false),
        Field::plain("id", FieldType::Number, true, Sort::Plain, false),
        Field::plain("status", FieldType::Text, true, SERVER_REFUSES, false),
        Field::plain("healthy", FieldType::Boolean, true, SERVER_REFUSES, false),
        Field::plain("size", FieldType::Size, true, SERVER_REFUSES, true),
        Field::plain("allocated", FieldType::Size, true, SERVER_REFUSES, true),
        Field::plain("free", FieldType::Size, true, SERVER_REFUSES, true),
        Field::plain(
            "scan",
            FieldType::Object,
            false,
            Sort::Refused("structured scan"),
            true,
        ),
        Field::plain(
            "status_detail",
            FieldType::Text,
            false,
            Sort::Refused("nullable detail"),
            true,
        ),
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::selected(client, Self::SELECT)
    }
}

const SERVER_REFUSES: Sort = Sort::Refused("TrueNAS refuses this pool sort");

/// The storage pools of an authenticated system.
#[non_exhaustive]
pub struct Pools<'a>(&'a Client);

impl Client {
    /// Accesses storage pools on this connection.
    pub fn pools(&self) -> Pools<'_> {
        Pools(self)
    }
}

impl Pools<'_> {
    /// Builds a job to start, pause or stop a scrub of the named pool.
    #[doc(alias = "pool.scrub.scrub")]
    pub fn scrub(&self, name: impl Into<String>, action: ScrubAction) -> crate::JobCall<()> {
        self.0
            .job("pool.scrub.scrub", (name.into(), Some(action)))
            .decode()
    }

    /// Builds a query for storage pool records.
    #[doc(alias = "pool.query")]
    pub fn query(&self) -> Query<Pool> {
        Pool::query(self.0)
    }
}

wire_names! {
    /// Availability of a pool.
    PoolStatus {
        /// All devices are available.
        Online => "ONLINE",
        /// The pool has lost redundancy.
        Degraded => "DEGRADED",
        /// The pool is offline.
        Offline => "OFFLINE",
        /// The pool cannot be accessed.
        Faulted => "FAULTED",
        /// A required device is unavailable.
        Unavail => "UNAVAIL"
    }
}

wire_names! {
    /// Operation performed by a pool scan.
    ScanFunction {
        /// Check stored data.
        Scrub => "SCRUB",
        /// Restore redundancy.
        Resilver => "RESILVER"
    }
}

wire_names! {
    /// Progress state of a pool scan.
    ScanState {
        /// The scan is in progress.
        Scanning => "SCANNING",
        /// The scan completed.
        Finished => "FINISHED",
        /// The scan was canceled.
        Canceled => "CANCELED"
    }
}

/// The selected pool fields reported by the server.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Pool {
    /// Server-assigned pool identifier.
    pub id: Option<u64>,
    /// Pool name.
    pub name: Option<String>,
    /// Current availability.
    pub status: Option<PoolStatus>,
    /// Additional status information.
    pub status_detail: Option<String>,
    /// Whether the pool is healthy.
    pub healthy: Option<bool>,
    /// Total capacity in bytes.
    pub size: Option<u64>,
    /// Bytes in use.
    pub allocated: Option<u64>,
    /// Bytes available.
    pub free: Option<u64>,
    /// Latest scan, when reported.
    pub scan: Option<PoolScan>,
}

impl Pool {
    /// Top-level wire keys decoded by this record.
    pub const SELECT: &'static [&'static str] = &[
        "id",
        "name",
        "status",
        "status_detail",
        "healthy",
        "size",
        "allocated",
        "free",
        "scan",
    ];
}

/// A scan as reported within a pool record.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct PoolScan {
    /// Operation being performed.
    pub function: Option<ScanFunction>,
    /// State of the scan.
    pub state: Option<ScanState>,
    /// Time the scan began.
    #[serde(default, serialize_with = "Timestamp::serialize_optional_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::optional_schema")
    )]
    pub start_time: Option<Timestamp>,
    /// Time the scan ended, when known.
    #[serde(default, serialize_with = "Timestamp::serialize_optional_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::optional_schema")
    )]
    pub end_time: Option<Timestamp>,
    /// Percentage completed.
    pub percentage: Option<f64>,
    /// Errors reported while checking this pool.
    pub errors: Option<u64>,
}
