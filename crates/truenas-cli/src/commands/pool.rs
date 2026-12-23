//! Pool listing and scrubs.
use crate::{CommandClient, Ui};

use clap::{Subcommand, ValueEnum as _};
use truenas_core::{
    Pool, PoolScan,
    pools::{ScanFunction, ScanState},
    query::Queryable,
};
use truenas_frontend::changes::{ScrubPool, TypedJob};

use super::exec::{JobWaitFlags, WriteFlags, start_job};
use crate::output;

pub(crate) const METHODS: crate::help::Methods =
    crate::help::Methods::Area(&[("list", Pool::METHOD), ("scrub", ScrubPool::METHOD)]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List pool health, capacity and scans.
    List(Window),
    #[command(about = "Start, pause or stop a pool scrub.")]
    #[command(
        after_long_help = "The scrub job cannot be aborted. Use --action stop to stop the scrub.\n\nExamples:\n  truenas pool scrub tank\n  truenas pool scrub tank --action stop"
    )]
    Scrub(Scrub),
}

#[derive(clap::Args)]
pub(crate) struct Scrub {
    #[command(flatten)]
    data: ScrubPool,
    #[command(flatten)]
    wait: JobWaitFlags,
    #[command(flatten)]
    flags: WriteFlags,
}

pub(crate) async fn run(
    connection: &mut CommandClient<'_>,
    command: &Command,
    ui: &Ui,
) -> crate::Result<()> {
    match command {
        Command::List(args) => {
            super::list::run(connection.lazy()?, args, ui, ("pools", HEADERS), row).await
        }
        Command::Scrub(args) => scrub(connection, args, ui).await,
    }
}

async fn scrub(connection: &mut CommandClient<'_>, args: &Scrub, ui: &Ui) -> crate::Result<()> {
    let client = connection.lazy()?;
    let job = args.data.clone().prepare(client);
    let Some(job) = args
        .flags
        .preview_or_confirm(job, ui, crate::ui::Notes::UnlessQuiet)
        .await?
    else {
        return Ok(());
    };
    if let Some(()) = start_job(job, args.wait, ui).await? {
        if ui.json() {
            ui.print_json(&truenas_core::JobState::Success)?;
        } else {
            let action = args
                .data
                .action
                .to_possible_value()
                .ok_or_else(|| std::io::Error::other("unknown scrub action"))?;
            let name = output::safe_cell(&args.data.name);
            ui.stdout(|out| writeln!(out, "Scrub {} finished on pool {name}.", action.get_name()))?;
        }
    }
    Ok(())
}

pub(crate) type Window = super::list::Window<Pool>;

const HEADERS: [&str; 7] = [
    "NAME",
    "STATUS",
    "HEALTHY",
    "SIZE",
    "ALLOCATED",
    "FREE",
    "SCAN",
];

fn row(pool: &Pool) -> crate::Result<[String; 7]> {
    let bytes = |value: Option<u64>| value.map_or_default(output::binary_size);
    Ok([
        pool.name.clone().unwrap_or_default(),
        pool.status
            .as_ref()
            .map_or_default(|status| status.as_str().to_owned()),
        pool.healthy.map_or_default(|healthy| healthy.to_string()),
        bytes(pool.size),
        bytes(pool.allocated),
        bytes(pool.free),
        pool.scan
            .as_ref()
            .map(scan_phrase)
            .transpose()?
            .unwrap_or_default(),
    ])
}

fn scan_phrase(scan: &PoolScan) -> crate::Result<String> {
    let details = if scan.state == Some(ScanState::Scanning) {
        scan.percentage.map(|percent| format!("{percent:.1}%"))
    } else {
        scan.end_time.map(output::utc_minute).transpose()?
    };
    let mut phrase = [
        scan.function.as_ref().map(ScanFunction::as_str),
        scan.state.as_ref().map(ScanState::as_str),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    if let Some(detail) = details {
        phrase.push(' ');
        phrase.push_str(&detail);
    }
    Ok(phrase)
}
