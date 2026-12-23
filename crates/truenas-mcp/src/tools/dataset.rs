//! Dataset list and change tools.

use super::{list, write};
use truenas_core::Dataset;
use truenas_frontend::changes::{DeleteDataset, NewDataset, UpdateDataset};

pub(super) fn routes() -> [super::Route; 4] {
    [
        route(),
        write::route::<NewDataset>(
            "truenas_create_dataset",
            "Create a filesystem dataset",
            "Create a filesystem with inherited encryption. Use dry_run to preview the call.",
        ),
        write::route::<UpdateDataset>(
            "truenas_update_dataset",
            "Update a dataset",
            "Change dataset properties and return its record.",
        ),
        write::route::<DeleteDataset>(
            "truenas_delete_dataset",
            "Delete a dataset",
            "Destroy a dataset and optionally its descendants and snapshots.",
        ),
    ]
}

fn route() -> super::Route {
    list::route::<Dataset>(
        "truenas_list_datasets",
        "List filesystems and volumes",
        "Read dataset space in bytes, quota, encryption, lock state and properties. When more is true, advance offset by the number of returned items.",
    )
}
