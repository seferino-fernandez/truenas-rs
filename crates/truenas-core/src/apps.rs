//! Installed applications.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    Client,
    query::{
        Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort},
    },
    wire::wire_names,
};

impl Queryable for App {
    const METHOD: &'static str = "app.query";

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("name", FieldType::Text, true, Sort::Plain, false),
        Field::plain("state", FieldType::Text, true, Sort::Plain, false),
        Field::plain("version", FieldType::Text, true, Sort::Plain, false),
        Field::plain(
            "upgrade_available",
            FieldType::Boolean,
            true,
            Sort::Plain,
            false,
        ),
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::new(client, Self::METHOD)
    }
}

/// Apps on an authenticated connection.
#[non_exhaustive]
pub struct Apps<'a>(&'a Client);

impl Client {
    /// Accesses installed apps.
    pub fn apps(&self) -> Apps<'_> {
        Apps(self)
    }
}

impl Apps<'_> {
    /// Queries installed apps.
    #[doc(alias = "app.query")]
    pub fn query(&self) -> Query<App> {
        App::query(self.0)
    }
}

wire_names! {
    /// Lifecycle state of an installed app.
    AppState {
        /// The app crashed.
        Crashed => "CRASHED",
        /// Deployment is in progress.
        Deploying => "DEPLOYING",
        /// The app is running.
        Running => "RUNNING",
        /// The app has stopped.
        Stopped => "STOPPED",
        /// Shutdown is in progress.
        Stopping => "STOPPING"
    }
}

/// An installed app. The catalogue and workload details retain their JSON structure.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct App {
    /// Installed app name.
    pub name: Option<String>,
    /// Lifecycle state.
    pub state: Option<AppState>,
    /// Installed version.
    pub version: Option<String>,
    /// Whether an upgrade is available.
    pub upgrade_available: Option<bool>,
    /// Catalogue metadata. Left out when the app is serialized.
    #[serde(skip_serializing)]
    pub metadata: Option<Map<String, Value>>,
    /// Active workloads and resources. Left out when the app is serialized.
    #[serde(skip_serializing)]
    pub active_workloads: Option<Map<String, Value>>,
    /// Published portals. Left out when the app is serialized.
    #[serde(skip_serializing)]
    pub portals: Option<Map<String, Value>>,
}
