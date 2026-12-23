//! Inspect and manage directories shared over NFS.
use super::exec::WriteFlags;
use crate::{CommandClient, Ui};
use clap::Subcommand;
use truenas_core::{NfsShare, query::Queryable};
use truenas_frontend::changes::{DeleteNfsShare, NewNfsShare, TypedChange, UpdateNfsShare};

pub(crate) type Window = super::list::Window<NfsShare>;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Area(&[
    ("list", NfsShare::METHOD),
    ("create", NewNfsShare::METHOD),
    ("update", UpdateNfsShare::METHOD),
    ("delete", DeleteNfsShare::METHOD),
]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List shared directories. A share is unreachable until the NFS service (nfs) runs.
    #[command(
        after_long_help = "Examples:\n  truenas nfs-share list --filter networks=192.0.2.0/24"
    )]
    List(Window),
    #[command(about = "Share a directory. It is unreachable until the NFS service (nfs) runs.")]
    #[command(
        after_long_help = "Examples:\n  truenas nfs-share create /mnt/tank/media --network 192.0.2.0/24 --dry-run"
    )]
    Create {
        #[command(flatten)]
        data: NewNfsShare,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Change a share. It is unreachable until the NFS service (nfs) runs.")]
    #[command(after_long_help = "Examples:\n  truenas nfs-share update 7 --ro true --dry-run")]
    Update {
        #[command(flatten)]
        data: UpdateNfsShare,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(
        about = "Remove a share and preserve its data. Shares are unreachable until the NFS service (nfs) runs."
    )]
    #[command(after_long_help = "Examples:\n  truenas nfs-share delete 7 --dry-run")]
    Delete {
        #[command(flatten)]
        data: DeleteNfsShare,
        #[command(flatten)]
        flags: WriteFlags,
    },
}

const HEADERS: [&str; 7] = [
    "ID", "PATH", "ENABLED", "RO", "NETWORKS", "HOSTS", "COMMENT",
];

fn row(share: &NfsShare) -> [String; 7] {
    [
        share.id.map_or_default(|id| id.to_string()),
        share.path.clone().unwrap_or_default(),
        share.enabled.map_or_default(|v| v.to_string()),
        share.ro.map_or_default(|v| v.to_string()),
        share.networks.as_deref().unwrap_or_default().join(", "),
        share.hosts.as_deref().unwrap_or_default().join(", "),
        share.comment.clone().unwrap_or_default(),
    ]
}

super::exec::crud_run!("NFS share", "NFS shares");
