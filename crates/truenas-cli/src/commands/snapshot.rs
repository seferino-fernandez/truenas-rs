//! Snapshot listing, creation, deletion and rollback.
use crate::{CommandClient, Ui, output, ui::Notes};

use super::exec::{ChangeCall, WriteFlags, run_delete, run_void, table};
use clap::Subcommand;
use truenas_core::{Snapshot, query::Queryable};
use truenas_frontend::changes::{DeleteSnapshot, NewSnapshot, RollbackSnapshot, TypedChange};

pub(crate) type Window = super::list::Window<Snapshot>;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Area(&[
    ("list", Snapshot::METHOD),
    ("create", NewSnapshot::METHOD),
    ("delete", DeleteSnapshot::METHOD),
    ("rollback", RollbackSnapshot::METHOD),
]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List snapshots, their creation times and space usage.
    List {
        /// Show only snapshots belonging to this exact dataset.
        #[arg(long, value_name = "NAME")]
        dataset: Option<String>,
        #[command(flatten)]
        window: Window,
    },
    #[command(about = "Create a named snapshot and read its properties.")]
    #[command(
        after_long_help = "Examples:\n  truenas snapshot create tank/media nightly --dry-run"
    )]
    Create {
        #[command(flatten)]
        data: NewSnapshot,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Delete a snapshot.")]
    #[command(
        after_long_help = "Examples:\n  truenas snapshot delete tank/media@nightly --dry-run"
    )]
    Delete {
        #[command(flatten)]
        data: DeleteSnapshot,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Roll a dataset back to a snapshot.")]
    #[command(
        after_long_help = "Examples:\n  truenas snapshot rollback tank/media@nightly --dry-run"
    )]
    Rollback {
        #[command(flatten)]
        data: RollbackSnapshot,
        #[command(flatten)]
        flags: WriteFlags,
    },
}

const HEADERS: [&str; 3] = ["ID", "CREATION", "USED"];

fn row(snapshot: &Snapshot) -> crate::Result<[String; 3]> {
    Ok([
        snapshot.id.clone().unwrap_or_default(),
        snapshot
            .creation
            .map(output::utc_minute)
            .transpose()?
            .unwrap_or_default(),
        snapshot.used.map_or_default(output::binary_size),
    ])
}

pub(crate) async fn run(
    connection: &mut CommandClient<'_>,
    command: &Command,
    ui: &Ui,
) -> crate::Result<()> {
    match command {
        Command::List { dataset, window } => {
            let mut query = Snapshot::query(connection.lazy()?);
            if let Some(dataset) = dataset {
                query = query.for_dataset(dataset);
            }
            let page = window.read(query).await?;
            ui.print(&page, "snapshots", HEADERS, row)
        }
        Command::Create { data, flags } => {
            table(connection, ui, HEADERS, row)
                .change(data.clone(), flags, Notes::UnlessQuiet)
                .await
        }
        Command::Delete { data, flags } => {
            let call = ChangeCall {
                data: data.clone(),
                flags,
                notes: Notes::UnlessQuiet,
            };
            run_delete(connection, ui, call, "snapshot").await
        }
        Command::Rollback { data, flags } => {
            let call = ChangeCall {
                data: data.clone(),
                flags,
                notes: Notes::UnlessQuiet,
            };
            run_void(connection, ui, call, |out| {
                format!("Rolled the dataset back to {}.", out.id)
            })
            .await
        }
    }
}
