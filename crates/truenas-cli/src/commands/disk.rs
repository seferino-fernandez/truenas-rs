//! Disk inspection commands.

use crate::output;
use clap::Subcommand;
use truenas_core::{Disk, query::Queryable};

use crate::{CommandClient, Ui};

pub(crate) const METHODS: crate::help::Methods =
    crate::help::Methods::Area(&[("list", Disk::METHOD)]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List disk identities, capacities and pool membership.
    List(super::list::Window<Disk>),
}

const HEADERS: [&str; 6] = ["NAME", "TYPE", "SIZE", "POOL", "MODEL", "SERIAL"];

fn row(disk: &Disk) -> [String; 6] {
    [
        disk.name.clone().unwrap_or_default(),
        disk.kind.clone().unwrap_or_default(),
        disk.size.map_or_default(output::binary_size),
        disk.pool.clone().unwrap_or_default(),
        disk.model.clone().unwrap_or_default(),
        disk.serial.clone().unwrap_or_default(),
    ]
}

pub(crate) async fn list(
    connection: &mut CommandClient<'_>,
    args: &super::list::Window<Disk>,
    ui: &Ui,
) -> crate::Result<()> {
    super::list::run(connection.lazy()?, args, ui, ("disks", HEADERS), |disk| {
        Ok(row(disk))
    })
    .await
}
