//! SMB shares and the service through which clients reach them.

use crate::{
    Call, Client, Error, Resource, Result, SmbShareId,
    call::{MethodResult, decode_result},
    query::{
        Filter, Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort},
    },
    shares,
};
use serde::Serialize;

const PROTOCOL: shares::Protocol = shares::Protocol {
    query: "sharing.smb.query",
    readonly: "readonly",
    readonly_label: "Readonly",
};

/// A directory shared over SMB.
#[derive(Debug, serde::Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct SmbShare {
    /// Server-assigned share identifier.
    pub id: Option<SmbShareId>,
    /// Network share name.
    pub name: Option<String>,
    /// Shared directory.
    pub path: Option<String>,
    /// Whether this share is enabled.
    pub enabled: Option<bool>,
    /// Whether clients have read-only access.
    pub readonly: Option<bool>,
    /// Share comment.
    pub comment: Option<String>,
}

/// A new directory share. Creation leaves the SMB service in its current state.
#[derive(Clone, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct NewSmbShare {
    /// Network share name.
    name: String,
    /// Directory to share.
    path: String,
    #[serde(flatten)]
    settings: Settings,
}

impl NewSmbShare {
    /// Selects the share name and directory.
    pub fn new(name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            settings: Settings::default(),
        }
    }
}

shares::change_parameters!(UpdateSmbShare, SmbShareId, readonly);
shares::share_settings!(NewSmbShare, readonly);
shares::share_settings!(UpdateSmbShare, readonly);

/// SMB share operations on one connection.
#[non_exhaustive]
pub struct SmbShares<'a>(&'a Client);

impl Client {
    /// Accesses SMB shares.
    pub fn smb_shares(&self) -> SmbShares<'_> {
        SmbShares(self)
    }
}

impl SmbShare {
    fn changed(result: MethodResult<'_>) -> Result<Self> {
        let share: Self = decode_result(result)?;
        shares::check_present([
            ("id", share.id.is_some()),
            ("name", share.name.is_some()),
            ("path", share.path.is_some()),
        ])?;
        Ok(share)
    }

    /// Top-level wire keys decoded by this record.
    pub const SELECT: &'static [&'static str] =
        &["id", "name", "path", "enabled", "readonly", "comment"];
}

impl Queryable for SmbShare {
    const METHOD: &'static str = PROTOCOL.query;

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("id", FieldType::Number, true, Sort::Plain, false),
        Field::plain("name", FieldType::Text, true, Sort::Plain, false),
        Field::plain("path", FieldType::Text, true, Sort::Plain, false),
        Field::plain("enabled", FieldType::Boolean, true, Sort::Plain, false),
        Field::plain(
            "readonly",
            FieldType::Boolean,
            true,
            Sort::Refused("TrueNAS refuses sorting by readonly"),
            false,
        ),
        Field::plain("comment", FieldType::Text, true, Sort::Plain, false),
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::selected(client, Self::SELECT)
    }
}

impl SmbShares<'_> {
    /// Queries shared directories.
    #[doc(alias = "sharing.smb.query")]
    pub fn query(&self) -> Query<SmbShare> {
        SmbShare::query(self.0)
    }

    /// Builds a share creation call.
    #[doc(alias = "sharing.smb.create")]
    pub fn create(&self, data: NewSmbShare) -> Call<SmbShare> {
        self.0
            .call("sharing.smb.create", [data])
            .decode_with(SmbShare::changed)
    }

    /// Builds a destructive change to an existing share.
    ///
    /// An update with no changes returns [`Error::NoChanges`] when previewed or sent.
    #[doc(alias = "sharing.smb.update")]
    pub fn update(&self, data: UpdateSmbShare) -> Call<SmbShare> {
        self.0
            .call("sharing.smb.update", (data.id, &data))
            .require_changes(data.has_changes(), "enabled, readonly or comment")
            .with_at_stake(data, |client, data| {
                Box::pin(async move { client.smb_shares().at_stake(data.id, Some(data)).await })
            })
            .decode_with(SmbShare::changed)
    }

    /// Builds a destructive call to remove a share while preserving the directory.
    #[doc(alias = "sharing.smb.delete")]
    pub fn delete(&self, id: SmbShareId) -> Call<()> {
        self.0
            .call("sharing.smb.delete", [id])
            .with_at_stake(id, |client, id| {
                Box::pin(async move { client.smb_shares().at_stake(*id, None).await })
            })
            .decode_deleted()
    }

    async fn at_stake(&self, id: SmbShareId, data: Option<&UpdateSmbShare>) -> Result<Vec<String>> {
        let share = self
            .query()
            .filter(Filter::eq("id", id))
            .first()
            .await?
            .ok_or_else(|| Resource::SmbShare.missing(id))?;
        let name = share
            .name
            .ok_or_else(|| Error::unexpected(PROTOCOL.query, Some("name")))?;
        let path = share
            .path
            .ok_or_else(|| Error::unexpected(PROTOCOL.query, Some("path")))?;
        shares::effects(
            PROTOCOL,
            format!("Share {name:?} serves {path:?}."),
            shares::AccessSettings {
                enabled: share.enabled,
                readonly: share.readonly,
                comment: share.comment.as_deref(),
            },
            data.map(|d| shares::AccessSettings {
                enabled: d.enabled,
                readonly: d.settings.readonly,
                comment: d.settings.comment.as_deref(),
            }),
        )
    }
}
