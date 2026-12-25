use super::{
    Args, ChangeError, ChangeNote, ChangeOutcome, Deleted, Deserialize, JsonSchema, RolledBack,
    TypedChange, after_change_error, flatten_target, ready_deleted, ready_outcome,
};
use std::{fmt, str::FromStr};
use truenas_core::{Call, Client, Snapshot};

fn component(value: String) -> Result<String, &'static str> {
    if value.is_empty() || value.contains('@') {
        Err("Supply a nonempty dataset and snapshot name without @.")
    } else {
        Ok(value)
    }
}

fn parse_component(value: &str) -> Result<String, &'static str> {
    component(value.to_owned())
}

fn deserialize_component<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    component(String::deserialize(d)?).map_err(serde::de::Error::custom)
}

/// Validated `<dataset>@<name>` snapshot identifier.
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema)]
#[schemars(transparent)]
pub struct SnapshotId(String);

impl SnapshotId {
    /// Returns the underlying `<dataset>@<name>` identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the wrapper and returns the underlying identifier.
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl AsRef<str> for SnapshotId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SnapshotId {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .parse::<truenas_core::NewSnapshot>()
            .map(|snapshot| Self(snapshot.id()))
    }
}

impl<'de> Deserialize<'de> for SnapshotId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Arguments for `pool.snapshot.create`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct NewSnapshot {
    /// Dataset to snapshot.
    #[arg(value_parser = parse_component)]
    #[serde(deserialize_with = "deserialize_component")]
    #[schemars(with = "String")]
    dataset: String,
    /// Name of the new snapshot.
    #[arg(value_parser = parse_component)]
    #[serde(deserialize_with = "deserialize_component")]
    #[schemars(with = "String")]
    name: String,
}

impl From<&NewSnapshot> for truenas_core::NewSnapshot {
    fn from(args: &NewSnapshot) -> Self {
        Self::new(&args.dataset, &args.name)
    }
}

impl TypedChange for NewSnapshot {
    const METHOD: &'static str = "pool.snapshot.create";
    const USAGE: &'static str = "Supply a nonempty dataset and snapshot name without @.";
    type Wire = Snapshot;
    type Output = Snapshot;
    type State = String;

    fn build(self, client: &Client) -> (Call<Self::Wire>, Self::State) {
        let data = truenas_core::NewSnapshot::from(&self);
        let id = data.id();
        (client.snapshots().create(data), id)
    }

    async fn finish(
        client: Client,
        _wire: Self::Wire,
        id: Self::State,
    ) -> Result<ChangeOutcome<Self::Output>, ChangeError> {
        let record = client.snapshots().get(&id).await.map_err(|cause| {
            after_change_error(
                cause,
                "pool.snapshot.query",
                "The snapshot was created. Reading its record failed.",
            )
        })?;
        Ok(ChangeOutcome {
            output: record,
            notes: vec![ChangeNote::Message(format!("created {id}"))],
        })
    }
}

#[derive(Clone, Args, Deserialize, JsonSchema)]
struct SnapshotTarget {
    /// Dataset and snapshot name joined by @.
    #[arg(value_name = "DATASET@NAME")]
    #[schemars(with = "String")]
    id: SnapshotId,
}

macro_rules! snapshot_action {
    ($name:ident, $method:literal, $op:ident, $output:ty, $finish:expr) => {
        flatten_target!($name, $method, SnapshotTarget);

        impl $name {
            /// Returns the validated snapshot identifier.
            pub fn id(&self) -> &SnapshotId {
                &self.target.id
            }
        }

        impl TypedChange for $name {
            const METHOD: &'static str = $method;
            const USAGE: &'static str = "Supply a snapshot id as <dataset>@<name>.";
            type Wire = ();
            type Output = $output;
            type State = String;

            fn build(self, client: &Client) -> (Call<()>, String) {
                let id = self.target.id.into_inner();
                let call = client.snapshots().$op(&id);
                (call, id)
            }

            fn finish(
                _client: Client,
                (): (),
                id: String,
            ) -> impl Future<Output = Result<ChangeOutcome<$output>, ChangeError>> + Send {
                ($finish)(id)
            }
        }
    };
}

snapshot_action!(
    DeleteSnapshot,
    "pool.snapshot.delete",
    delete,
    Deleted<String>,
    ready_deleted
);

snapshot_action!(
    RollbackSnapshot,
    "pool.snapshot.rollback",
    rollback,
    RolledBack,
    |id| ready_outcome(
        RolledBack {
            id,
            rolled_back: true,
        },
        Vec::new(),
    )
);
