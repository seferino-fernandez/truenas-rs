use super::{Dataset, Datasets};
use crate::{
    Call, Client, Error, Result,
    call::decode_result,
    query::{Filter, Query},
};
use serde::{Deserialize, Serialize};

/// Changes to apply to a named dataset.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct UpdateDataset {
    #[serde(skip)]
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    comments: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[expect(
        clippy::option_option,
        reason = "an omitted quota preserves the limit and an explicit null clears it"
    )]
    quota: Option<Option<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readonly: Option<Readonly>,
}

const QUERY: &str = "pool.dataset.query";

#[derive(Clone, Copy, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "UPPERCASE")]
enum Readonly {
    /// Prevent writes to this dataset.
    On,
    /// Permit writes to this dataset.
    Off,
}

impl UpdateDataset {
    /// Selects the dataset without changing any properties.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            comments: None,
            quota: None,
            readonly: None,
        }
    }

    /// Replaces the dataset comment.
    #[must_use]
    pub fn comments(mut self, value: impl Into<String>) -> Self {
        self.comments = Some(value.into());
        self
    }

    /// Sets a limit in bytes, or clears it with `None`.
    #[must_use]
    pub fn quota(mut self, bytes: Option<u64>) -> Self {
        self.quota = Some(bytes);
        self
    }

    /// Enables or disables read-only access.
    #[must_use]
    pub fn readonly(mut self, value: bool) -> Self {
        self.readonly = Some(if value { Readonly::On } else { Readonly::Off });
        self
    }

    fn effects(&self, row: &Dataset) -> Result<Vec<String>> {
        let mut effects = Vec::new();
        if let Some(next) = &self.comments {
            let current = row
                .comments
                .as_ref()
                .map_or_else(|| "unset".into(), |s| format!("{s:?}"));
            effects.push(format!(
                "The comment is {current} and will be replaced with {next:?}."
            ));
        }
        if let Some(limit) = self.quota {
            let current = row
                .quota
                .as_ref()
                .and_then(|q| q.value)
                .map_or_else(|| "unset".into(), |n| format!("{n} bytes"));
            let change = match limit {
                Some(n) => {
                    let used = row
                        .used
                        .ok_or_else(|| Error::unexpected(QUERY, Some("used")))?;
                    if n < used {
                        format!("will become {n} bytes, below the {used} bytes in use")
                    } else {
                        format!("will become {n} bytes")
                    }
                }
                None => "will be cleared".into(),
            };
            effects.push(format!("The quota is {current} and {change}."));
        }
        if let Some(next) = self.readonly {
            let current = row
                .readonly
                .as_ref()
                .and_then(|p| p.value)
                .ok_or_else(|| Error::unexpected(QUERY, Some("readonly")))?;
            let change = match next {
                Readonly::On => "ON, preventing writes",
                Readonly::Off => "OFF, permitting writes",
            };
            effects.push(format!(
                "Read-only is {} and will be set to {change}.",
                if current { "ON" } else { "OFF" }
            ));
        }
        Ok(effects)
    }
}

/// A dataset selected for deletion, optionally including its descendants.
#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct DeleteDataset {
    #[serde(skip)]
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    recursive: Option<bool>,
}

impl DeleteDataset {
    /// Selects the dataset by its full name.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            recursive: None,
        }
    }

    /// Sets whether deletion includes descendants and snapshots.
    #[must_use]
    pub fn recursive(mut self, value: bool) -> Self {
        self.recursive = Some(value);
        self
    }
}

impl<T: Into<String>> From<T> for DeleteDataset {
    fn from(id: T) -> Self {
        Self::new(id)
    }
}

enum Change {
    Update(UpdateDataset),
    Delete(DeleteDataset),
}

#[derive(Deserialize)]
struct DeleteTarget {
    #[serde(deserialize_with = "crate::wire::parsed")]
    used: Option<u64>,
    #[serde(flatten)]
    tree: DatasetTree,
}

impl DeleteTarget {
    const SELECT: &[&str] = &["used", "children"];
}

#[derive(Deserialize)]
struct DatasetTree {
    children: Vec<Self>,
}

impl DatasetTree {
    fn descendants(&self) -> usize {
        let mut pending: Vec<_> = self.children.iter().collect();
        std::iter::from_fn(|| {
            let child = pending.pop()?;
            pending.extend(&child.children);
            Some(())
        })
        .count()
    }
}

impl Change {
    async fn at_stake(&self, client: &Client) -> Result<Vec<String>> {
        let id = match self {
            Self::Update(data) => &data.id,
            Self::Delete(data) => &data.id,
        };
        let target = Filter::eq("id", id.as_str());
        match self {
            Self::Update(data) => {
                let row = client
                    .datasets()
                    .query()
                    .filter(target)
                    .first()
                    .await?
                    .ok_or_else(|| client.missing_name(crate::Resource::Dataset, id))?;
                data.effects(&row)
            }
            Self::Delete(data) => {
                let row = Query::<DeleteTarget>::new(client, QUERY)
                    .select(DeleteTarget::SELECT)
                    .filter(target)
                    .first()
                    .await?
                    .ok_or_else(|| client.missing_name(crate::Resource::Dataset, id))?;
                let used = row
                    .used
                    .ok_or_else(|| Error::unexpected(QUERY, Some("used")))?;
                let mut effects = vec![format!(
                    "Deleting {id} destroys its data ({used} bytes used)."
                )];
                if data.recursive == Some(true) {
                    let prefix = format!("{id}/");
                    // Both supported releases count the whole pool on a filtered dataset count.
                    let children = row.tree.descendants();
                    let snapshots = client
                        .snapshots()
                        .all_pools()
                        .filter(Filter::any([
                            Filter::eq("dataset", id.as_str()),
                            Filter::starts_with("dataset", &prefix),
                        ]))
                        .count()
                        .await?;
                    effects.push(format!("Recursive deletion destroys {children} descendant datasets and {snapshots} snapshots."));
                }
                Ok(effects)
            }
        }
    }
}

impl Datasets<'_> {
    /// Builds a destructive call to change dataset properties.
    ///
    /// An update with no changes returns [`Error::NoChanges`] when previewed or sent.
    #[doc(alias = "pool.dataset.update")]
    pub fn update(&self, data: UpdateDataset) -> Call<Dataset> {
        self.0
            .call("pool.dataset.update", (&data.id, &data))
            .require_changes(
                data.comments.is_some() || data.quota.is_some() || data.readonly.is_some(),
                "comments, quota or readonly",
            )
            .with_at_stake(Change::Update(data), |client, change| {
                Box::pin(change.at_stake(client))
            })
            .decode()
    }

    /// Builds a destructive call to delete a dataset and its data.
    ///
    /// Descendants and snapshots are included only with [`DeleteDataset::recursive`].
    #[doc(alias = "pool.dataset.delete")]
    pub fn delete(&self, data: impl Into<DeleteDataset>) -> Call<()> {
        let data = data.into();
        let method = "pool.dataset.delete";
        let call = if data.recursive.is_some() {
            self.0.call(method, (&data.id, &data))
        } else {
            self.0.call(method, [&data.id])
        };
        call.with_at_stake(Change::Delete(data), |client, change| {
            Box::pin(change.at_stake(client))
        })
        .decode_with(|result| {
            if decode_result::<Option<bool>>(result)?.unwrap_or(true) {
                Ok(())
            } else {
                Err(Error::undecoded(None))
            }
        })
    }
}
