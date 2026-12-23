//! Dataset listing and changes.
use crate::{CommandClient, Ui};

use clap::Subcommand;
use truenas_core::{Dataset, query::Queryable};
use truenas_frontend::changes::{DeleteDataset, NewDataset, TypedChange, UpdateDataset};

use super::exec::WriteFlags;
use crate::output::binary_size;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Area(&[
    ("list", Dataset::METHOD),
    ("create", NewDataset::METHOD),
    ("update", UpdateDataset::METHOD),
    ("delete", DeleteDataset::METHOD),
]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List filesystems and volumes, their space, quota and encryption state.
    List(Window),
    #[command(about = "Create a filesystem dataset with its parent's encryption.")]
    #[command(
        after_long_help = "Examples:\n  truenas dataset create tank/media\n  truenas dataset create tank/archive --quota 2GiB --share-type nfs --dry-run"
    )]
    Create {
        #[command(flatten)]
        data: NewDataset,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Change dataset properties.")]
    #[command(
        after_long_help = "Examples:\n  truenas dataset update tank/media --quota 2GiB --dry-run"
    )]
    Update {
        #[command(flatten)]
        flags: WriteFlags,
        #[command(flatten)]
        data: UpdateDataset,
    },
    #[command(about = "Delete a dataset and destroy its data.")]
    #[command(after_long_help = "Examples:\n  truenas dataset delete tank/media --dry-run")]
    Delete {
        #[command(flatten)]
        flags: WriteFlags,
        #[command(flatten)]
        data: DeleteDataset,
    },
}

pub(crate) type Window = super::list::Window<Dataset>;

const HEADERS: [&str; 9] = [
    "ID",
    "TYPE",
    "USED",
    "AVAILABLE",
    "QUOTA",
    "ENCRYPTED",
    "LOCKED",
    "READONLY",
    "COMMENTS",
];

fn row(row: &Dataset) -> [String; 9] {
    let bytes = |size: Option<u64>| size.map_or_default(binary_size);
    let boolean = |value: Option<bool>| value.map_or_default(|b| b.to_string());
    [
        row.id.clone().unwrap_or_default(),
        row.kind.clone().unwrap_or_default(),
        bytes(row.used),
        bytes(row.available),
        bytes(row.quota.as_ref().and_then(|p| p.value)),
        boolean(row.encrypted),
        boolean(row.locked),
        boolean(row.readonly.as_ref().and_then(|p| p.value)),
        row.comments.clone().unwrap_or_default(),
    ]
}

super::exec::crud_run!("dataset", "datasets");
