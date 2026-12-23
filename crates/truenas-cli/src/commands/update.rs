//! System update commands.
use crate::{CommandClient, Ui};

use clap::Subcommand;

pub(crate) const METHODS: crate::help::Methods =
    crate::help::Methods::Area(&[("status", "update.status")]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Show update status and the available version.
    Status,
}

pub(crate) async fn status(connection: &mut CommandClient<'_>, ui: &Ui) -> crate::Result<()> {
    let status = connection.lazy()?.updates().status().await?;
    if ui.json() {
        ui.print_json(&status)
    } else {
        ui.print_record(
            ["CODE", "NEW_VERSION"],
            [
                status.code.as_str(),
                status.new_version.as_deref().unwrap_or_default(),
            ],
        )
    }
}
