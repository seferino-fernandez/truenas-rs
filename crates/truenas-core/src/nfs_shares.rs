//! NFS shares and the service through which clients reach them.

use crate::query::{
    Filter, Query, Queryable,
    fields::{Field, FieldMap, FieldType, Sort},
};
use crate::{
    Call, Client, Error, NfsShareId, Resource, Result,
    call::{MethodResult, decode_result},
    shares,
};
use serde::Serialize;

const PROTOCOL: shares::Protocol = shares::Protocol {
    query: "sharing.nfs.query",
    readonly: "ro",
    readonly_label: "Ro",
};

/// A directory shared over NFS.
#[derive(Debug, serde::Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct NfsShare {
    /// Server-assigned share identifier.
    pub id: Option<NfsShareId>,
    /// Shared directory.
    pub path: Option<String>,
    /// Whether this share is enabled.
    pub enabled: Option<bool>,
    /// Whether clients have read-only access.
    pub ro: Option<bool>,
    /// Networks permitted to access this share.
    pub networks: Option<Vec<String>>,
    /// Hosts permitted to access this share.
    pub hosts: Option<Vec<String>>,
    /// Share comment.
    pub comment: Option<String>,
}

/// A new directory share. Creation leaves the NFS service in its current state.
#[derive(Clone, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct NewNfsShare {
    /// Directory to share.
    path: String,
    /// Permit a network (repeatable).
    #[serde(skip_serializing_if = "Option::is_none")]
    networks: Option<Vec<String>>,
    /// Permit a host (repeatable).
    #[serde(skip_serializing_if = "Option::is_none")]
    hosts: Option<Vec<String>>,
    #[serde(flatten)]
    settings: Settings,
}

impl NewNfsShare {
    /// Selects the directory to share.
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            networks: None,
            hosts: None,
            path: path.into(),
            settings: Settings::default(),
        }
    }
    /// Sets the list of permitted network CIDRs.
    #[must_use]
    pub fn networks(mut self, networks: Vec<String>) -> Self {
        self.networks = Some(networks);
        self
    }

    /// Sets the list of permitted hosts.
    #[must_use]
    pub fn hosts(mut self, hosts: Vec<String>) -> Self {
        self.hosts = Some(hosts);
        self
    }
}

shares::change_parameters!(UpdateNfsShare, NfsShareId, ro);
shares::share_settings!(NewNfsShare, ro);
shares::share_settings!(UpdateNfsShare, ro);

/// NFS share operations on one connection.
#[non_exhaustive]
pub struct NfsShares<'a>(&'a Client);

impl Client {
    /// Accesses NFS shares.
    pub fn nfs_shares(&self) -> NfsShares<'_> {
        NfsShares(self)
    }
}

impl NfsShare {
    /// Top-level wire keys decoded by this record.
    pub const SELECT: &'static [&'static str] = &[
        "id", "path", "enabled", "ro", "networks", "hosts", "comment",
    ];

    fn changed(result: MethodResult<'_>) -> Result<Self> {
        let share: Self = decode_result(result)?;
        shares::check_present([("id", share.id.is_some()), ("path", share.path.is_some())])?;
        Ok(share)
    }
}

impl Queryable for NfsShare {
    const METHOD: &'static str = PROTOCOL.query;

    fn query(client: &Client) -> Query<Self> {
        Query::selected(client, Self::SELECT)
    }

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("id", FieldType::Number, true, Sort::Plain, false),
        Field::plain("path", FieldType::Text, true, Sort::Plain, false),
        Field::plain("enabled", FieldType::Boolean, true, Sort::Plain, false),
        Field::plain("ro", FieldType::Boolean, true, Sort::Plain, false),
        Field::plain(
            "networks",
            FieldType::List,
            true,
            Sort::Refused("a network list cannot be sorted"),
            false,
        ),
        Field::plain(
            "hosts",
            FieldType::List,
            true,
            Sort::Refused("a host list cannot be sorted"),
            false,
        ),
        Field::plain("comment", FieldType::Text, true, Sort::Plain, false),
    ]);
}

impl NfsShares<'_> {
    /// Queries shared directories.
    #[doc(alias = "sharing.nfs.query")]
    pub fn query(&self) -> Query<NfsShare> {
        NfsShare::query(self.0)
    }

    /// Builds a share creation call.
    #[doc(alias = "sharing.nfs.create")]
    pub fn create(&self, data: NewNfsShare) -> Call<NfsShare> {
        self.0
            .call("sharing.nfs.create", [data])
            .decode_with(NfsShare::changed)
    }

    /// Builds a destructive change to an existing share.
    ///
    /// An update with no changes returns [`Error::NoChanges`] when previewed or sent.
    #[doc(alias = "sharing.nfs.update")]
    pub fn update(&self, data: UpdateNfsShare) -> Call<NfsShare> {
        self.0
            .call("sharing.nfs.update", (data.id, &data))
            .require_changes(data.has_changes(), "enabled, ro or comment")
            .with_at_stake(data, |client, data| {
                Box::pin(async move { client.nfs_shares().at_stake(data.id, Some(data)).await })
            })
            .decode_with(NfsShare::changed)
    }

    /// Builds a destructive call to remove a share while preserving the directory.
    #[doc(alias = "sharing.nfs.delete")]
    pub fn delete(&self, id: NfsShareId) -> Call<()> {
        self.0
            .call("sharing.nfs.delete", [id])
            .with_at_stake(id, |client, id| {
                Box::pin(async move { client.nfs_shares().at_stake(*id, None).await })
            })
            .decode_deleted()
    }

    async fn at_stake(&self, id: NfsShareId, data: Option<&UpdateNfsShare>) -> Result<Vec<String>> {
        let share = self
            .query()
            .filter(Filter::eq("id", id))
            .first()
            .await?
            .ok_or_else(|| Resource::NfsShare.missing(id))?;
        let networks = share
            .networks
            .ok_or_else(|| Error::unexpected(PROTOCOL.query, Some("networks")))?;
        let hosts = share
            .hosts
            .ok_or_else(|| Error::unexpected(PROTOCOL.query, Some("hosts")))?;
        let path = share
            .path
            .ok_or_else(|| Error::unexpected(PROTOCOL.query, Some("path")))?;
        shares::effects(
            PROTOCOL,
            format!("Share {id} serves {path:?}. Networks: {networks:?}. Hosts: {hosts:?}."),
            shares::AccessSettings {
                enabled: share.enabled,
                readonly: share.ro,
                comment: share.comment.as_deref(),
            },
            data.map(|d| shares::AccessSettings {
                enabled: d.enabled,
                readonly: d.settings.ro,
                comment: d.settings.comment.as_deref(),
            }),
        )
    }
}
