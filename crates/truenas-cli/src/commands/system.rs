//! System commands.
use crate::{CommandClient, Ui};

use clap::Subcommand;
use truenas_core::SystemInfo;

use crate::output;

pub(crate) const METHODS: crate::help::Methods =
    crate::help::Methods::Area(&[("info", "system.info")]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Show release, host, uptime, clock, memory and processor load.
    Info,
}

pub(crate) async fn info(connection: &mut CommandClient<'_>, ui: &Ui) -> crate::Result<()> {
    let info = connection.lazy()?.system().info().await?;
    if ui.json() {
        ui.print_json(&info)
    } else {
        print_table(&info, ui)
    }
}

fn print_table(info: &SystemInfo, ui: &Ui) -> crate::Result<()> {
    let averages = info
        .loadavg
        .iter()
        .map(f64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    ui.print_record(
        [
            "VERSION",
            "HOSTNAME",
            "UPTIME_SECONDS",
            "DATETIME",
            "TIMEZONE",
            "PHYSMEM",
            "CORES",
            "LOADAVG",
        ],
        [
            &info.version,
            &info.hostname,
            &info.uptime_seconds.to_string(),
            &output::utc_minute(info.datetime)?,
            &info.timezone,
            &output::binary_size(info.physmem),
            &info.cores.to_string(),
            &averages,
        ],
    )
}
