//! Snapshot list and change tools.

use super::{list, write};
use schemars::JsonSchema;
use serde::Deserialize;
use truenas_core::{Snapshot, query::Queryable};
use truenas_frontend::changes::{DeleteSnapshot, NewSnapshot, RollbackSnapshot};

#[derive(Deserialize, JsonSchema)]
struct SnapshotWindow {
    /// Select only snapshots of this exact dataset.
    #[serde(default, deserialize_with = "truenas_frontend::deserialize_some")]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    dataset: Option<String>,
    #[serde(flatten)]
    window: list::Window<Snapshot>,
}

pub(super) fn routes() -> [super::Route; 4] {
    [
        route(),
        write::route::<NewSnapshot>(
            "truenas_create_snapshot",
            "Create a snapshot",
            "Create a named snapshot and return its current properties. Use dry_run to preview the call.",
        ),
        write::route::<DeleteSnapshot>(
            "truenas_delete_snapshot",
            "Delete a snapshot",
            "Delete a snapshot.",
        ),
        write::route::<RollbackSnapshot>(
            "truenas_rollback_snapshot",
            "Roll back a dataset",
            "Roll a dataset back to a snapshot.",
        ),
    ]
}

fn route() -> super::Route {
    list::window_route(
        "truenas_list_snapshots",
        "List snapshots",
        "List snapshot names, creation times and space in bytes. Select one dataset or narrow with filters, sorting and pagination.",
        |client, args: SnapshotWindow| {
            let mut query = Snapshot::query(client);
            if let Some(dataset) = args.dataset {
                query = query.for_dataset(&dataset);
            }
            (query, args.window)
        },
    )
}
