//! Filesystems and volumes in storage pools.

pub(crate) mod change;
pub use change::{DeleteDataset, UpdateDataset};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    Call, Client, Property, Timestamp,
    query::{
        Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort, TimeFormat},
    },
    wire::parsed,
};

impl Queryable for Dataset {
    const METHOD: &'static str = "pool.dataset.query";

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("id", FieldType::Text, true, Sort::Plain, false),
        Field::plain("type", FieldType::Text, true, Sort::Plain, false),
        parsed_field("used", "used.parsed", FieldType::Size),
        parsed_field("available", "available.parsed", FieldType::Size),
        Field {
            nullable: true,
            sort: Sort::Refused("quota is nullable"),
            ..parsed_field("quota", "quota.parsed", FieldType::Size)
        },
        Field::plain("encrypted", FieldType::Boolean, true, Sort::Plain, false),
        Field::plain("locked", FieldType::Boolean, true, Sort::Plain, false),
        parsed_field("readonly", "readonly.parsed", FieldType::Boolean),
        Field {
            sort: Sort::Refused("comments is nullable"),
            refuse_ne: Some("TrueNAS would skip every dataset that has no comment"),
            ..parsed_field(
                "comments",
                "user_properties.comments.parsed",
                FieldType::Text,
            )
        },
        Field::plain("pool", FieldType::Text, true, Sort::Plain, false),
        Field::plain("mountpoint", FieldType::Text, true, Sort::NullsLast, true),
        parsed_field("compression", "compression.parsed", FieldType::Text),
        parsed_field(
            "creation",
            "creation.parsed",
            FieldType::Time(TimeFormat::Milliseconds),
        ),
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::selected(client, Self::SELECT)
    }
}

const fn parsed_field(name: &'static str, path: &'static str, kind: FieldType) -> Field {
    Field {
        filter_path: path,
        sort_path: path,
        ..Field::plain(name, kind, true, Sort::Plain, false)
    }
}

/// Dataset operations on an authenticated connection.
#[non_exhaustive]
pub struct Datasets<'a>(&'a Client);

impl Client {
    /// Accesses datasets in storage pools.
    pub fn datasets(&self) -> Datasets<'_> {
        Datasets(self)
    }
}

impl Datasets<'_> {
    /// Queries filesystems and volumes.
    #[doc(alias = "pool.dataset.query")]
    pub fn query(&self) -> Query<Dataset> {
        Dataset::query(self.0)
    }

    /// Builds a filesystem creation call that inherits the parent's encryption.
    #[doc(alias = "pool.dataset.create")]
    pub fn create(&self, data: NewDataset) -> Call<Dataset> {
        self.0.call("pool.dataset.create", [data]).decode()
    }
}

/// Permission preset for a new filesystem.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all(serialize = "UPPERCASE", deserialize = "lowercase"))]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub enum ShareType {
    /// General-purpose filesystem.
    Generic,
    /// SMB share.
    Smb,
    /// NFS share.
    Nfs,
}

/// Filesystem creation parameters. Unset fields use the system's defaults.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct NewDataset {
    name: String,
    /// Dataset comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comments: Option<String>,
    /// Space limit in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<u64>,
    /// Permission preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_type: Option<ShareType>,
    /// Whether missing parent datasets should be created.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create_ancestors: Option<bool>,
}

impl NewDataset {
    /// Selects the full name of the filesystem to create.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            comments: None,
            quota: None,
            share_type: None,
            create_ancestors: None,
        }
    }

    /// Sets the dataset comment.
    #[must_use]
    pub fn comments(mut self, value: impl Into<String>) -> Self {
        self.comments = Some(value.into());
        self
    }

    /// Limits the filesystem to this many bytes.
    #[must_use]
    pub fn quota(mut self, value: u64) -> Self {
        self.quota = Some(value);
        self
    }

    /// Selects a permission preset.
    #[must_use]
    pub fn share_type(mut self, value: ShareType) -> Self {
        self.share_type = Some(value);
        self
    }

    /// Sets whether to create missing parents.
    #[must_use]
    pub fn create_ancestors(mut self, value: bool) -> Self {
        self.create_ancestors = Some(value);
        self
    }
}

/// Selected fields of a filesystem or volume.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Dataset {
    /// Full dataset name.
    pub id: Option<String>,
    /// Dataset type as reported by the system.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Space used in bytes.
    #[serde(default, deserialize_with = "parsed")]
    pub used: Option<u64>,
    /// Space available in bytes.
    #[serde(default, deserialize_with = "parsed")]
    pub available: Option<u64>,
    /// Space limit in bytes, when one is set.
    #[serde(default, deserialize_with = "quota")]
    pub quota: Option<Property<u64>>,
    /// Whether this dataset is encrypted.
    pub encrypted: Option<bool>,
    /// Whether this dataset is locked.
    pub locked: Option<bool>,
    /// Read-only setting and its source.
    pub readonly: Option<Property<bool>>,
    /// Comment reported by the system.
    #[serde(
        rename(deserialize = "user_properties"),
        default,
        deserialize_with = "comments"
    )]
    #[cfg_attr(feature = "schema", schemars(rename = "comments"))]
    pub comments: Option<String>,
    /// Pool containing the dataset.
    pub pool: Option<String>,
    /// Filesystem mount path.
    pub mountpoint: Option<String>,
    /// Compression setting and its source.
    pub compression: Option<Property<String>>,
    /// Time the dataset was created.
    #[serde(
        default,
        deserialize_with = "parsed",
        serialize_with = "Timestamp::serialize_optional_utc"
    )]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::optional_schema")
    )]
    pub creation: Option<Timestamp>,
}

impl Dataset {
    /// Top-level wire keys decoded by this record.
    pub const SELECT: &'static [&'static str] = &[
        "id",
        "type",
        "used",
        "available",
        "quota",
        "encrypted",
        "locked",
        "readonly",
        "user_properties",
        "pool",
        "mountpoint",
        "compression",
        "creation",
    ];
}

fn quota<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Property<u64>>, D::Error> {
    Ok(Option::<Property<u64>>::deserialize(d)?.filter(|p| p.value.is_some()))
}

fn comments<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct UserProperties {
        #[serde(default, deserialize_with = "parsed")]
        comments: Option<String>,
    }
    Ok(Option::<UserProperties>::deserialize(d)?.and_then(|p| p.comments))
}
