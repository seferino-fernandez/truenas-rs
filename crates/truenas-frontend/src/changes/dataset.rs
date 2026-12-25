use super::{
    Args, ChangeError, ChangeOutcome, Deleted, Deserialize, JsonSchema, ShareType, TypedChange,
    parse_size, ready_deleted, ready_record,
};
use truenas_core::{Call, Client, Dataset};

// A bare CLI flag must preserve omission so MCP can also send an explicit false.
trait OptionalSwitch {
    fn optional_switch(self) -> Self;
}
impl OptionalSwitch for clap::Arg {
    fn optional_switch(self) -> Self {
        self.action(clap::ArgAction::Set)
            .num_args(0)
            .default_missing_value("true")
    }
}

/// Arguments for `pool.dataset.create`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct NewDataset {
    /// Full dataset name, including its pool.
    name: String,
    /// Comment to store on the dataset.
    #[arg(long)]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    comments: Option<String>,
    /// Space limit for the dataset in bytes.
    #[arg(long, value_name = "SIZE", value_parser = parse_size)]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "u64", skip_serializing_if = "Option::is_none")]
    quota: Option<u64>,
    /// Permission preset for this filesystem.
    #[arg(long, value_enum)]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "ShareType")]
    share_type: Option<ShareType>,
    /// Create missing parent datasets.
    #[arg(long, optional_switch())]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "bool", skip_serializing_if = "Option::is_none")]
    create_ancestors: Option<bool>,
}

#[derive(Clone, Deserialize)]
#[serde(transparent)]
struct Quota(Option<u64>);

fn parse_quota(input: &str) -> Result<Quota, &'static str> {
    if input == "none" {
        Ok(Quota(None))
    } else {
        parse_size(input).map(|n| Quota(Some(n)))
    }
}

/// Arguments for `pool.dataset.update`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
#[schemars(extend("anyOf" = [{"required":["comments"]},{"required":["quota"]},{"required":["readonly"]}]))]
pub struct UpdateDataset {
    /// Full dataset name, including its pool.
    #[arg(value_name = "NAME")]
    id: String,
    /// Replace the dataset comment.
    #[arg(long)]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    comments: Option<String>,
    /// Set or clear the dataset space limit.
    #[arg(long, value_name="SIZE|none", value_parser=parse_quota)]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "Option<u64>")]
    quota: Option<Quota>,
    /// Enable or disable read-only access.
    #[arg(long, value_name = "true|false", hide_possible_values = true)]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "bool", skip_serializing_if = "Option::is_none")]
    readonly: Option<bool>,
}

/// Arguments for `pool.dataset.delete`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct DeleteDataset {
    /// Full dataset name, including its pool.
    #[arg(value_name = "NAME")]
    pub id: String,
    /// Destroy descendant datasets and snapshots too.
    #[arg(long, optional_switch())]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "bool", skip_serializing_if = "Option::is_none")]
    recursive: Option<bool>,
}

impl From<NewDataset> for truenas_core::NewDataset {
    fn from(args: NewDataset) -> Self {
        let mut data = Self::new(args.name);
        data.comments = args.comments;
        data.quota = args.quota;
        data.share_type = args.share_type.map(Into::into);
        data.create_ancestors = args.create_ancestors;
        data
    }
}

impl From<UpdateDataset> for truenas_core::UpdateDataset {
    fn from(args: UpdateDataset) -> Self {
        let mut data = Self::new(args.id);
        if let Some(comment) = args.comments {
            data = data.comments(comment);
        }
        if let Some(limit) = args.quota {
            data = data.quota(limit.0);
        }
        if let Some(readonly) = args.readonly {
            data = data.readonly(readonly);
        }
        data
    }
}

impl From<DeleteDataset> for truenas_core::DeleteDataset {
    fn from(args: DeleteDataset) -> Self {
        let mut data = Self::new(args.id);
        if let Some(recursive) = args.recursive {
            data = data.recursive(recursive);
        }
        data
    }
}

macro_rules! dataset_record_change {
    ($name:ident, $method:literal, $usage:literal, $op:ident, $verb:literal) => {
        impl TypedChange for $name {
            const METHOD: &'static str = $method;
            const USAGE: &'static str = $usage;
            type Wire = Dataset;
            type Output = Dataset;
            type State = ();

            fn build(self, client: &Client) -> (Call<Dataset>, ()) {
                (client.datasets().$op(self.into()), ())
            }

            fn finish(
                _client: Client,
                wire: Dataset,
                (): (),
            ) -> impl Future<Output = Result<ChangeOutcome<Dataset>, ChangeError>> + Send {
                ready_record(Self::METHOD, wire, "id", |r| r.id.as_deref(), $verb)
            }
        }
    };
}

dataset_record_change!(
    NewDataset,
    "pool.dataset.create",
    "Supply name and optional filesystem creation arguments.",
    create,
    "created"
);

dataset_record_change!(
    UpdateDataset,
    "pool.dataset.update",
    "Supply id and at least one of comments, quota or readonly.",
    update,
    "updated"
);

impl TypedChange for DeleteDataset {
    const METHOD: &'static str = "pool.dataset.delete";
    const USAGE: &'static str = "Supply id and optional recursive.";
    type Wire = ();
    type Output = Deleted<String>;
    type State = String;

    fn build(self, client: &Client) -> (Call<()>, String) {
        let id = self.id.clone();
        (client.datasets().delete(self), id)
    }

    fn finish(
        _client: Client,
        (): (),
        id: String,
    ) -> impl Future<Output = Result<ChangeOutcome<Deleted<String>>, ChangeError>> + Send {
        ready_deleted(id)
    }
}
