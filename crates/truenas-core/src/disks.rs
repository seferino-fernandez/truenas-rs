//! Disk inventory and pool membership.

use crate::{
    Client,
    query::{
        Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort},
    },
};
use serde::{Deserialize, Serialize};

impl Queryable for Disk {
    const METHOD: &'static str = "disk.query";

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("name", FieldType::Text, true, Sort::Plain, false),
        Field::plain("serial", FieldType::Text, true, Sort::Plain, false),
        Field::plain("identifier", FieldType::Text, true, Sort::Plain, false),
        Field::plain("size", FieldType::Size, true, Sort::Plain, true),
        Field::plain("type", FieldType::Text, true, Sort::Plain, true),
        Field::plain(
            "pool",
            FieldType::Text,
            true,
            Sort::Refused("TrueNAS refuses sorting disks by pool"),
            true,
        ),
        Field::plain(
            "model",
            FieldType::Text,
            true,
            Sort::Refused("disk model is nullable"),
            true,
        ),
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::new(client, Self::METHOD)
            .with_extra([("pools".into(), true.into())].into_iter().collect())
    }
}

/// Disk inventory on an authenticated system.
#[non_exhaustive]
pub struct Disks<'a>(&'a Client);

impl Client {
    /// Accesses disk inventory on this connection.
    pub fn disks(&self) -> Disks<'_> {
        Disks(self)
    }
}

impl Disks<'_> {
    /// Queries disks with their pool membership.
    #[doc(alias = "disk.query")]
    pub fn query(&self) -> Query<Disk> {
        Disk::query(self.0)
    }
}

/// Selected fields of a disk inventory record.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Disk {
    /// Device name.
    pub name: Option<String>,
    /// Device type as reported by the system.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Capacity in bytes.
    pub size: Option<u64>,
    /// Pool containing the disk.
    pub pool: Option<String>,
    /// Model name.
    pub model: Option<String>,
    /// Hardware serial number.
    pub serial: Option<String>,
    /// Identifier assigned by the system.
    pub identifier: Option<String>,
}
