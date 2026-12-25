//! Service runtime state and boot configuration.

use crate::{
    Call, Client, Error, Result,
    query::{
        Filter, Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort},
    },
};
use serde::{Deserialize, Serialize};

impl Queryable for Service {
    const METHOD: &'static str = "service.query";

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("service", FieldType::Text, true, Sort::Plain, false),
        Field::plain(
            "state",
            FieldType::Text,
            true,
            Sort::Refused("TrueNAS refuses sorting by service state"),
            false,
        ),
        Field::plain("enable", FieldType::Boolean, true, Sort::Plain, false),
        Field::plain("id", FieldType::Number, true, Sort::Plain, false),
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::selected(client, Self::SELECT)
    }
}

/// A service as reported by the connected system.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Service {
    /// Name used in service calls.
    pub service: Option<String>,
    /// Runtime state as reported by the system.
    pub state: Option<String>,
    /// Whether the service starts at boot.
    pub enable: Option<bool>,
    /// Server-assigned service identifier.
    pub id: Option<u64>,
}

impl Service {
    /// Top-level wire keys decoded by this record.
    pub const SELECT: &'static [&'static str] = &["service", "state", "enable", "id"];
}

enum ServiceAction {
    Stop,
    Restart,
}

impl ServiceAction {
    fn call(self, client: &Client, name: String) -> Call<bool> {
        let method = match self {
            Self::Stop => "service.stop",
            Self::Restart => "service.restart",
        };
        client
            .call(method, (&name,))
            .with_at_stake((self, name), |client, (action, name)| {
                Box::pin(action.at_stake(client, name))
            })
            .decode()
    }

    async fn at_stake(&self, client: &Client, name: &str) -> Result<Vec<String>> {
        let row = client.services().get(name).await?;
        let (state, effect) = match (row.state.as_deref(), self) {
            (Some("RUNNING"), Self::Stop) => {
                ("running", "Stopping it interrupts clients using it.")
            }
            (Some("RUNNING"), Self::Restart) => {
                ("running", "Restarting it interrupts clients using it.")
            }
            (Some("STOPPED"), Self::Stop) => ("stopped", "Stopping it changes nothing."),
            (Some("STOPPED"), Self::Restart) => ("stopped", "Restarting it starts the service."),
            _ => return Err(Error::unexpected("service.query", Some("state"))),
        };
        Ok(vec![format!("The service is {state}."), effect.into()])
    }
}

/// The target and boot setting of a service update.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct UpdateService {
    // The target is a separate positional argument on the wire.
    #[serde(skip)]
    service: String,
    #[serde(flatten)]
    boot: BootSetting,
}

#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct BootSetting {
    enable: bool,
}

impl UpdateService {
    /// Selects a service by name and sets whether it starts at boot.
    pub fn new(service: impl Into<String>, enable: bool) -> Self {
        Self {
            service: service.into(),
            boot: BootSetting { enable },
        }
    }
}

/// Services on an authenticated system.
#[non_exhaustive]
pub struct Services<'a>(&'a Client);

impl Client {
    /// Accesses services on this connection.
    pub fn services(&self) -> Services<'_> {
        Services(self)
    }
}

impl Services<'_> {
    /// Builds a query for service records.
    #[doc(alias = "service.query")]
    pub fn query(&self) -> Query<Service> {
        Service::query(self.0)
    }

    /// Reads one service record by name.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] when no matching service exists, or any error of
    /// [`Call::send`].
    #[doc(alias = "service.query")]
    pub async fn get(&self, name: &str) -> Result<Service> {
        self.query()
            .filter(Filter::eq("service", name))
            .first()
            .await?
            .ok_or_else(|| self.0.missing_name(crate::Resource::Service, name))
    }

    /// Builds a call to start a named service.
    #[doc(alias = "service.start")]
    pub fn start(&self, service: impl Into<String>) -> Call<bool> {
        self.0.call("service.start", (service.into(),)).decode()
    }

    /// Builds a destructive call to stop a named service.
    #[doc(alias = "service.stop")]
    pub fn stop(&self, service: impl Into<String>) -> Call<bool> {
        ServiceAction::Stop.call(self.0, service.into())
    }

    /// Builds a destructive call to restart a named service.
    #[doc(alias = "service.restart")]
    pub fn restart(&self, service: impl Into<String>) -> Call<bool> {
        ServiceAction::Restart.call(self.0, service.into())
    }

    /// Builds a call to change whether a service starts at boot.
    ///
    /// The result is the service's id.
    #[doc(alias = "service.update")]
    pub fn update(&self, update: UpdateService) -> Call<u64> {
        self.0
            .call("service.update", (update.service, update.boot))
            .decode()
    }
}
