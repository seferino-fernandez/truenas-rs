//! SMB share tools.
use super::{list, write};
use truenas_core::SmbShare;
use truenas_frontend::changes::{DeleteSmbShare, NewSmbShare, UpdateSmbShare};

pub(super) fn routes() -> [super::Route; 4] {
    [
        route(),
        write::route::<NewSmbShare>(
            "truenas_create_smb_share",
            "Create an SMB share",
            "Create an SMB share for a directory. This does not start the SMB service: check `truenas_list_services`, and start `cifs` with `truenas_start_service` if it is not running.",
        ),
        write::route::<UpdateSmbShare>(
            "truenas_update_smb_share",
            "Update an SMB share",
            "Change access settings or the comment on an SMB share. Check its service with `truenas_list_services`.",
        ),
        write::route::<DeleteSmbShare>(
            "truenas_delete_smb_share",
            "Delete an SMB share",
            "Remove access through an SMB share and preserve its data. Check the SMB service with `truenas_list_services`.",
        ),
    ]
}

fn route() -> super::Route {
    list::route::<SmbShare>(
        "truenas_list_smb_shares",
        "List SMB shares",
        "List shared directories and their access settings. Use truenas_list_services to check whether the SMB service (cifs) is running.",
    )
}
