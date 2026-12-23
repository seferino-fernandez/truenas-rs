//! Installed app inspection.

use clap::Subcommand;
use truenas_core::{App, query::Queryable};

use crate::{CommandClient, Ui};

pub(crate) const METHODS: crate::help::Methods =
    crate::help::Methods::Area(&[("list", App::METHOD)]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List installed apps and upgrade availability.
    List(super::list::Window<App>),
}

const HEADERS: [&str; 4] = ["NAME", "STATE", "VERSION", "UPGRADE_AVAILABLE"];

fn row(app: &App) -> [String; 4] {
    [
        app.name.clone().unwrap_or_default(),
        app.state
            .as_ref()
            .map_or_default(|state| state.as_str().to_owned()),
        app.version.clone().unwrap_or_default(),
        app.upgrade_available
            .map_or_default(|available| available.to_string()),
    ]
}

pub(crate) async fn list(
    connection: &mut CommandClient<'_>,
    args: &super::list::Window<App>,
    ui: &Ui,
) -> crate::Result<()> {
    super::list::run(connection.lazy()?, args, ui, ("apps", HEADERS), |app| {
        Ok(row(app))
    })
    .await
}
