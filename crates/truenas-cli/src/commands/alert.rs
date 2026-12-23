//! System alert inspection.
use crate::{CommandClient, Ui};

use clap::Subcommand;

use crate::output::utc_minute;

pub(crate) const METHODS: crate::help::Methods =
    crate::help::Methods::Area(&[("list", "alert.list")]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List all current system alerts.
    List,
}

pub(crate) async fn list(connection: &mut CommandClient<'_>, ui: &Ui) -> crate::Result<()> {
    let alerts = connection.lazy()?.alerts().list().await?;
    ui.print(
        &alerts.into(),
        "alerts",
        ["LEVEL", "DATETIME", "DISMISSED", "FORMATTED"],
        |alert| {
            Ok([
                alert.level.clone(),
                utc_minute(alert.datetime)?,
                alert.dismissed.to_string(),
                alert.formatted.clone().unwrap_or_default(),
            ])
        },
    )
}
