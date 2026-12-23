//! NFS share tools.
use super::{list, write};
use truenas_core::NfsShare;
use truenas_frontend::changes::{DeleteNfsShare, NewNfsShare, UpdateNfsShare};

pub(super) fn routes() -> [super::Route; 4] {
    [
        route(),
        write::route::<NewNfsShare>(
            "truenas_create_nfs_share",
            "Create an NFS share",
            "Create an NFS share for a directory. This does not start the NFS service: check `truenas_list_services`, and start `nfs` with `truenas_start_service` if it is not running.",
        ),
        write::route::<UpdateNfsShare>(
            "truenas_update_nfs_share",
            "Update an NFS share",
            "Change access settings or the comment on an NFS share. Check its service with `truenas_list_services`.",
        ),
        write::route::<DeleteNfsShare>(
            "truenas_delete_nfs_share",
            "Delete an NFS share",
            "Remove access through an NFS share and preserve its data. Check the NFS service with `truenas_list_services`.",
        ),
    ]
}

fn route() -> super::Route {
    list::route::<NfsShare>(
        "truenas_list_nfs_shares",
        "List NFS shares",
        "List shared directories and their access settings. Use truenas_list_services to check whether the NFS service (nfs) is running.",
    )
}
