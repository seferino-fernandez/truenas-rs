//! Point-in-time copies of datasets.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;

use crate::{
    Call, Client, Result, Timestamp,
    query::{
        Filter, Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort, TimeFormat},
    },
};

/// The boot pool is named `boot-pool` on every supported release.
const BOOT_POOL: &str = "boot-pool";

impl Queryable for Snapshot {
    const METHOD: &'static str = "pool.snapshot.query";

    /// Printed fields and their filter and sort paths.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("id", FieldType::Text, true, Sort::Plain, false),
        Field::plain("dataset", FieldType::Text, true, Sort::Plain, false),
        Field::plain("snapshot_name", FieldType::Text, true, Sort::Plain, false),
        Field::plain("pool", FieldType::Text, true, Sort::Plain, false),
        Field {
            filter_path: "properties.creation.rawvalue",
            sort_path: "properties.creation.parsed",
            ..Field::plain(
                "creation",
                FieldType::Time(TimeFormat::SecondsText),
                true,
                Sort::Plain,
                false,
            )
        },
        Field {
            filter_path: "properties.used.parsed",
            sort_path: "properties.used.parsed",
            ..Field::plain("used", FieldType::Size, true, Sort::Plain, false)
        },
    ]);

    fn query(client: &Client) -> Query<Self> {
        all_pools(client).filter(Filter::ne("pool", BOOT_POOL))
    }
}

fn all_pools(client: &Client) -> Query<Snapshot> {
    // The rollback preview shares snapshot_query and decodes createtxg, which this omits.
    snapshot_query(client).select(Snapshot::SELECT)
}

impl Query<Snapshot> {
    /// Restricts the query to snapshots belonging to this exact dataset.
    pub fn for_dataset(self, dataset: &str) -> Self {
        self.filter(Filter::eq("dataset", dataset))
    }
}

/// Snapshot operations on an authenticated connection.
#[non_exhaustive]
pub struct Snapshots<'a>(&'a Client);

impl Client {
    /// Accesses dataset snapshots.
    pub fn snapshots(&self) -> Snapshots<'_> {
        Snapshots(self)
    }
}

impl Snapshots<'_> {
    /// Queries non-boot snapshots with creation time and space usage.
    #[doc(alias = "pool.snapshot.query")]
    pub fn query(&self) -> Query<Snapshot> {
        Snapshot::query(self.0)
    }

    /// Reads one snapshot record by id across all pools, including the boot pool.
    ///
    /// # Errors
    /// Returns [`crate::Error::NotFound`] when no matching snapshot exists, or any error of
    /// [`Call::send`].
    #[doc(alias = "pool.snapshot.query")]
    pub async fn get(&self, id: &str) -> Result<Snapshot> {
        self.all_pools()
            .filter(Filter::eq("id", id))
            .first()
            .await?
            .ok_or_else(|| self.0.missing_name(crate::Resource::Snapshot, id))
    }

    pub(crate) fn all_pools(&self) -> Query<Snapshot> {
        all_pools(self.0)
    }

    /// Builds a destructive call to delete one snapshot.
    ///
    /// The call does not ask to remove clones that depend on it.
    #[doc(alias = "pool.snapshot.delete")]
    pub fn delete(&self, id: impl Into<String>) -> Call<()> {
        SnapshotAction::Delete.call(self.0, id.into())
    }

    /// Builds a destructive call to roll a dataset back to the named snapshot.
    ///
    /// Everything written to the dataset since the snapshot is lost. `TrueNAS` refuses
    /// the call while newer snapshots exist, and this call does not ask to remove them.
    #[doc(alias = "pool.snapshot.rollback")]
    pub fn rollback(&self, id: impl Into<String>) -> Call<()> {
        SnapshotAction::Rollback.call(self.0, id.into())
    }

    /// Builds a call to create a named snapshot.
    #[doc(alias = "pool.snapshot.create")]
    pub fn create(&self, data: NewSnapshot) -> Call<Snapshot> {
        self.0.call("pool.snapshot.create", [data]).decode()
    }
}

fn snapshot_query<T: serde::de::DeserializeOwned>(client: &Client) -> Query<T> {
    Query::new(client, Snapshot::METHOD).with_extra(
        [("properties".into(), json!(["creation", "used"]))]
            .into_iter()
            .collect(),
    )
}

enum SnapshotAction {
    Delete,
    Rollback,
}

impl SnapshotAction {
    fn call(self, client: &Client, id: String) -> Call<()> {
        let call = match self {
            Self::Delete => client.call("pool.snapshot.delete", [&id]).decode_deleted(),
            Self::Rollback => client.call("pool.snapshot.rollback", [&id]).decode(),
        };
        call.with_at_stake((self, id), |connection, (action, id)| {
            Box::pin(action.at_stake(connection, id))
        })
    }

    async fn at_stake(&self, client: &Client, id: &str) -> Result<Vec<String>> {
        let mut sentences = Vec::new();
        match self {
            Self::Delete => {
                let snapshot: Snapshot = named_snapshot(client, id).await?;
                if let Some(time) = snapshot.creation {
                    sentences.push(format!("This snapshot was created at {}.", time.rfc3339()?));
                }
                if let Some(bytes) = snapshot.used {
                    sentences.push(format!("It uses {bytes} bytes."));
                }
                sentences
                    .push("This snapshot will be destroyed and cannot be brought back.".into());
            }
            Self::Rollback => {
                let target: RollbackTarget = named_snapshot(client, id).await?;
                let rows: Vec<CreationGroup> = snapshot_query(client)
                    .filter(Filter::eq("dataset", target.dataset))
                    .all()
                    .await?;
                let newer = rows
                    .iter()
                    .filter(|row| row.createtxg > target.group.createtxg)
                    .count();
                sentences.push(
                    "Everything written to the dataset since this snapshot will be lost.".into(),
                );
                sentences.push(format!("Newer snapshots on this dataset: {newer}."));
                if newer > 0 {
                    sentences.push("TrueNAS refuses rollback while newer snapshots exist. This call does not request their destruction.".into());
                }
            }
        }
        Ok(sentences)
    }
}

// Top-level createtxg is decimal text on both releases; creation time can tie.
#[derive(Deserialize)]
struct CreationGroup {
    #[serde(deserialize_with = "transaction_group")]
    createtxg: u64,
}

fn transaction_group<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<u64, D::Error> {
    String::deserialize(d)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
struct RollbackTarget {
    dataset: String,
    #[serde(flatten)]
    group: CreationGroup,
}

async fn named_snapshot<T: serde::de::DeserializeOwned>(client: &Client, id: &str) -> Result<T> {
    snapshot_query(client)
        .filter(Filter::eq("id", id))
        .first()
        .await?
        .ok_or_else(|| client.missing_name(crate::Resource::Snapshot, id))
}

/// Dataset and local snapshot name sent to the create method.
#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct NewSnapshot {
    dataset: String,
    name: String,
}

impl NewSnapshot {
    /// Returns the fully qualified snapshot id, `<dataset>@<name>`.
    pub fn id(&self) -> String {
        format!("{}@{}", self.dataset, self.name)
    }

    /// Selects a dataset and the name of its new snapshot.
    ///
    /// The parts are not checked. Parse a `<dataset>@<name>` id to reject a malformed one.
    ///
    /// # Examples
    ///
    /// ```
    /// use truenas_core::NewSnapshot;
    ///
    /// let snapshot = NewSnapshot::new("tank/media", "before-upgrade");
    /// assert_eq!(snapshot.id(), "tank/media@before-upgrade");
    ///
    /// assert!("tank/media@before-upgrade".parse::<NewSnapshot>().is_ok());
    /// assert!("tank/media".parse::<NewSnapshot>().is_err());
    /// ```
    pub fn new(dataset: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            dataset: dataset.into(),
            name: name.into(),
        }
    }
}

impl std::str::FromStr for NewSnapshot {
    type Err = &'static str;

    fn from_str(id: &str) -> std::result::Result<Self, Self::Err> {
        let (dataset, name) = id
            .split_once('@')
            .filter(|(dataset, name)| {
                !dataset.is_empty() && !name.is_empty() && !name.contains('@')
            })
            .ok_or("Supply a snapshot id as <dataset>@<name>.")?;
        Ok(Self::new(dataset, name))
    }
}

/// Selected fields of a snapshot. Properties may be absent from a create reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Snapshot {
    /// Fully qualified snapshot name.
    pub id: Option<String>,
    /// Dataset the snapshot belongs to.
    pub dataset: Option<String>,
    /// Name after the at sign.
    pub snapshot_name: Option<String>,
    /// Pool containing the dataset.
    pub pool: Option<String>,
    /// Time of creation.
    #[serde(serialize_with = "Timestamp::serialize_optional_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::optional_schema")
    )]
    pub creation: Option<Timestamp>,
    /// Space retained by the snapshot in bytes.
    pub used: Option<u64>,
}

impl<'de> Deserialize<'de> for Snapshot {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        WireSnapshot::deserialize(d).map(Into::into)
    }
}

impl Snapshot {
    /// Top-level wire keys decoded by this record; creation and used are read from `properties`.
    pub const SELECT: &'static [&'static str] =
        &["id", "dataset", "snapshot_name", "pool", "properties"];
}

#[derive(Deserialize)]
struct WireSnapshot {
    id: Option<String>,
    dataset: Option<String>,
    snapshot_name: Option<String>,
    pool: Option<String>,
    properties: Option<Properties>,
}

#[derive(Default, Deserialize)]
struct Properties {
    #[serde(default, deserialize_with = "crate::wire::parsed")]
    creation: Option<Creation>,
    #[serde(default, deserialize_with = "crate::wire::parsed")]
    used: Option<u64>,
}

struct Creation(Timestamp);

impl<'de> Deserialize<'de> for Creation {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireTime {
            Date(Timestamp),
            Seconds(i64),
        }
        match WireTime::deserialize(d)? {
            WireTime::Date(date) => Ok(Self(date)),
            WireTime::Seconds(seconds) => Timestamp::from_seconds(seconds)
                .map(Self)
                .ok_or_else(|| serde::de::Error::custom("snapshot time outside timestamp range")),
        }
    }
}

impl From<WireSnapshot> for Snapshot {
    fn from(row: WireSnapshot) -> Self {
        let properties = row.properties.unwrap_or_default();
        Self {
            id: row.id,
            dataset: row.dataset,
            snapshot_name: row.snapshot_name,
            pool: row.pool,
            creation: properties.creation.map(|t| t.0),
            used: properties.used,
        }
    }
}
