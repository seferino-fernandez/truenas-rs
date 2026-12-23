//! Inspect and manage directories shared over SMB.
use super::exec::WriteFlags;
use crate::{CommandClient, Ui};
use clap::Subcommand;
use truenas_core::{SmbShare, query::Queryable};
use truenas_frontend::changes::{DeleteSmbShare, NewSmbShare, TypedChange, UpdateSmbShare};

pub(crate) type Window = super::list::Window<SmbShare>;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Area(&[
    ("list", SmbShare::METHOD),
    ("create", NewSmbShare::METHOD),
    ("update", UpdateSmbShare::METHOD),
    ("delete", DeleteSmbShare::METHOD),
]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List shared directories. A share is unreachable until the SMB service (cifs) runs.
    #[command(after_long_help = "Examples:\n  truenas smb-share list --filter readonly=true")]
    List(Window),
    #[command(about = "Share a directory. It is unreachable until the SMB service (cifs) runs.")]
    #[command(
        after_long_help = "Examples:\n  truenas smb-share create media --path /mnt/tank/media --dry-run"
    )]
    Create {
        #[command(flatten)]
        data: NewSmbShare,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Change a share. It is unreachable until the SMB service (cifs) runs.")]
    #[command(
        after_long_help = "Examples:\n  truenas smb-share update 7 --readonly true --dry-run"
    )]
    Update {
        #[command(flatten)]
        data: UpdateSmbShare,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(
        about = "Remove a share and preserve its data. Shares are unreachable until the SMB service (cifs) runs."
    )]
    #[command(after_long_help = "Examples:\n  truenas smb-share delete 7 --dry-run")]
    Delete {
        #[command(flatten)]
        data: DeleteSmbShare,
        #[command(flatten)]
        flags: WriteFlags,
    },
}

const HEADERS: [&str; 6] = ["ID", "NAME", "PATH", "ENABLED", "READONLY", "COMMENT"];

fn row(share: &SmbShare) -> [String; 6] {
    [
        share.id.map_or_default(|id| id.to_string()),
        share.name.clone().unwrap_or_default(),
        share.path.clone().unwrap_or_default(),
        share.enabled.map_or_default(|v| v.to_string()),
        share.readonly.map_or_default(|v| v.to_string()),
        share.comment.clone().unwrap_or_default(),
    ]
}

super::exec::crud_run!("SMB share", "SMB shares");
