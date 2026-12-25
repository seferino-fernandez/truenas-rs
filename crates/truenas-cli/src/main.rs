//! `truenas`: terminal CLI for the `TrueNAS` API.

#![doc = include_str!("../README.md")]

mod commands;
mod help;
mod output;
mod ui;
mod utils;

type Result<T> = std::result::Result<T, Failure>;

use crate::commands::{
    alert, app, call, dataset, disk, job, nfs_share, pool, service, smb_share, snapshot, subscribe,
    system, update, whoami,
};
use crate::utils::{client::CommandClient, error::Failure};
use clap::{ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand};
use clap_complete::env::Shells;
use clap_verbosity_flag::{LogLevel, Verbosity, VerbosityFilter};
use std::path::PathBuf;
use std::process::ExitCode;
use truenas_frontend::cli::{self, CompletionShell, ConnectionArgs};
use truenas_frontend::logging::LevelFilter;
use truenas_frontend::{ConfigOverrides, LoadError};
use ui::{OutputFormat, Ui};

/// Applies when neither `-v`/`-q`, `TRUENAS_LOG_LEVEL` nor `[log] level` sets one.
const DEFAULT_LOG_LEVEL: LevelFilter = LevelFilter::ERROR;

const OUTPUT_HELP: &str = "Method classes:
  read         Looks something up. Changes none of your data or settings.
  write        Makes a reversible change without losing data or cutting off access.
  destructive  Can lose data or interrupt access. Prompts at a terminal. Use --yes to send without asking.

Documentation: https://github.com/seferino-fernandez/truenas-rs
Issue tracker: https://github.com/seferino-fernandez/truenas-rs/issues

Output:
  Records render as aligned tables by default (-o table|json|csv).
  A raw call prints its result as JSON; subscribe streams NDJSON (one JSON object per line).
  A dry run prints the preview on stdout. Notes and plain-text errors go to stderr.
  Color is controlled by NO_COLOR, CLICOLOR, CLICOLOR_FORCE, TERM=dumb, and TTY detection.

Exit codes:
  0    Done. A closed stdout pipe is also 0.
  1    Runtime, configuration, or aborted (declined confirmation) error.
  2    Usage error or non-interactive confirmation refusal (use --yes or --dry-run).
  3    Check failed.
  4    Queued or still running (wait timeout passed).
  130  Interrupted (SIGINT). A job already started carries on.";

#[derive(Parser)]
#[command(
    name = "truenas",
    about = "TrueNAS from the terminal",
    version,
    color = ColorChoice::Auto,
    after_long_help = OUTPUT_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Output format (table, json, or csv).
    #[arg(short = 'o', long = "output", global = true, value_enum, default_value_t = OutputFormat::Table)]
    output: OutputFormat,

    #[expect(
        clippy::doc_markdown,
        reason = "clap renders this doc comment verbatim as --help text, so backticks would show"
    )]
    /// Path to config.toml [env: TRUENAS_CONFIG]. A path named here or by
    /// TRUENAS_CONFIG must exist.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(flatten)]
    connection: ConnectionArgs<true>,

    // Its help text comes from `CliLogLevel`.
    #[command(flatten)]
    verbosity: Verbosity<CliLogLevel>,
}

/// Counts `-v` and `-q` from [`DEFAULT_LOG_LEVEL`].
struct CliLogLevel;

impl LogLevel for CliLogLevel {
    fn default_filter() -> VerbosityFilter {
        DEFAULT_LOG_LEVEL.into()
    }

    fn verbose_help() -> Option<&'static str> {
        Some("Log more than errors: -v warn, -vv info, -vvv debug, -vvvv trace")
    }

    fn verbose_long_help() -> Option<&'static str> {
        Some(
            "Log more than errors: -v warn, -vv info, -vvv debug, -vvvv trace. -v and -q override \
             TRUENAS_LOG_LEVEL and log.level in config.toml. RUST_LOG overrides them all",
        )
    }

    fn quiet_help() -> Option<&'static str> {
        Some("Log nothing and leave out notes. A failure still prints its error")
    }
}

impl Cli {
    fn tagged_command() -> clap::Command {
        Self::command().mut_subcommands(help::tag)
    }

    fn parse_args<I, T>(args: I) -> clap::error::Result<Self>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let mut matches = Self::tagged_command().try_get_matches_from(args)?;
        Self::from_arg_matches_mut(&mut matches)
    }

    fn overrides(&self) -> ConfigOverrides {
        ConfigOverrides::from_flags(&self.connection).with_logging(
            self.verbosity
                .is_present()
                .then(|| self.verbosity.tracing_level_filter()),
            DEFAULT_LOG_LEVEL,
        )
    }

    fn presentation(&self) -> ui::Presentation {
        ui::Presentation {
            format: self.output,
            quiet: self.verbosity.is_silent(),
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Show system status and host information (shortcut for `system info`).
    #[command(add = crate::help::Methods::Fixed("system.info"))]
    Status,
    /// Show the login identity and connection settings.
    #[command(add = whoami::METHODS)]
    Whoami,
    /// Inspect the system.
    #[command(subcommand)]
    #[command(add = system::METHODS)]
    System(system::Command),
    /// List filesystems and volumes; create filesystems; update and delete datasets.
    #[command(subcommand)]
    #[command(add = dataset::METHODS)]
    Dataset(dataset::Command),
    /// Manage NFS shares. A share is unreachable until the NFS service (nfs) runs.
    #[command(subcommand)]
    #[command(add = nfs_share::METHODS)]
    NfsShare(nfs_share::Command),
    /// Manage SMB shares. A share is unreachable until the SMB service (cifs) runs.
    #[command(subcommand)]
    #[command(add = smb_share::METHODS)]
    SmbShare(smb_share::Command),
    /// List, create, delete and roll back dataset snapshots.
    #[command(subcommand)]
    #[command(add = snapshot::METHODS)]
    Snapshot(snapshot::Command),
    /// Inspect system alerts.
    #[command(subcommand)]
    #[command(add = alert::METHODS)]
    Alert(alert::Command),
    /// Inspect installed apps.
    #[command(subcommand)]
    #[command(add = app::METHODS)]
    App(app::Command),
    /// Inspect system disks.
    #[command(subcommand)]
    #[command(add = disk::METHODS)]
    Disk(disk::Command),
    /// Inspect system updates.
    #[command(subcommand)]
    #[command(add = update::METHODS)]
    Update(update::Command),
    /// Inspect storage pools and start, pause or stop scrubs.
    #[command(subcommand)]
    #[command(add = pool::METHODS)]
    Pool(pool::Command),
    /// List, start, update, stop and restart system services.
    #[command(subcommand)]
    #[command(add = service::METHODS)]
    Service(service::Command),
    /// List, show, follow and request an abort for jobs.
    #[command(
        subcommand,
        after_long_help = "Once the connection that started a job closes, only a full-admin key can see, follow or abort it."
    )]
    #[command(add = job::METHODS)]
    Job(job::Command),
    Call(call::Args),
    #[command(add = subscribe::METHODS)]
    Subscribe(subscribe::Args),
    /// Generate a shell completion script (bash, elvish, fish, nushell,
    /// powershell, zsh).
    #[command(after_long_help = "Examples:\n  truenas completions bash")]
    Completions {
        /// Shell to generate the completion script for.
        shell: CompletionShell,
    },
    #[expect(
        clippy::doc_markdown,
        reason = "clap renders this doc comment verbatim as --help text, so backticks would show"
    )]
    /// Generate man pages for the CLI and all subcommands into <OUT_DIR>.
    #[command(after_long_help = "Examples:\n  truenas man ./man")]
    Man {
        /// Directory to write the generated man pages into (created if missing).
        out_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(shell) = std::env::var_os("COMPLETE").filter(|name| !name.is_empty() && name != "0")
    {
        let ui = Ui::unparsed(Box::new(ui::StdioTerminal));
        return ui.finish(dynamic_completion(std::path::Path::new(&shell), &argv, &ui));
    }

    run_cli(
        argv,
        truenas_frontend::Config::load,
        Box::new(ui::StdioTerminal),
    )
    .await
}

async fn run_cli<I, T, L>(args: I, load_config: L, terminal: Box<dyn ui::Terminal>) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString>,
    L: FnOnce(
        Option<&std::path::Path>,
        &ConfigOverrides,
    ) -> std::result::Result<truenas_frontend::Config, LoadError>,
{
    let argv: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
    let cli = match Cli::parse_args(&argv) {
        Ok(cli) => cli,
        Err(error) => {
            let ui = Ui::unparsed(terminal);
            let result = if error.use_stderr() {
                Err(Failure::Usage(error))
            } else {
                ui.stdout(|out| write!(out, "{error}"))
            };
            return ui.finish(result);
        }
    };
    let ui = Ui::new(cli.presentation(), terminal);
    let mut handle = None;
    let result = try_main(&cli, &ui, &mut handle, load_config).await;
    if let Some(client) = handle {
        client.close().await;
    }
    ui.finish(result)
}

// CompleteEnv converts writer errors to clap text, losing the I/O kind needed
// to distinguish a closed pipe. Use its shell adapters with our stdout writer.
fn dynamic_completion(shell: &std::path::Path, argv: &[std::ffi::OsString], ui: &Ui) -> Result<()> {
    let shells = Shells::builtins();
    let name = shell
        .file_stem()
        .unwrap_or(shell.as_os_str())
        .to_string_lossy();
    let completer = shells.completer(&name).ok_or_else(|| {
        clap::Error::raw(
            clap::error::ErrorKind::InvalidValue,
            format!(
                "unknown completion shell {name}, expected one of {}",
                shells.names().collect::<Vec<_>>().join(", ")
            ),
        )
    })?;
    let mut cmd = Cli::tagged_command();
    cmd.build();
    let mut args = argv.iter().cloned();
    let mut executable = PathBuf::from(
        args.next()
            .ok_or_else(|| std::io::Error::other("missing executable name"))?,
    );
    let words = args
        .skip_while(|arg| arg != "--")
        .skip(1)
        .collect::<Vec<_>>();
    let cwd = std::env::current_dir().ok();
    ui.stdout(|out| {
        if words.is_empty() {
            if executable.components().count() > 1
                && let Some(dir) = &cwd
            {
                executable = dir.join(&executable);
            }
            let command_name = cmd.get_name();
            completer.write_registration(
                "COMPLETE",
                command_name,
                command_name,
                &executable.to_string_lossy(),
                out,
            )
        } else {
            completer.write_complete(&mut cmd, words, cwd.as_deref(), out)
        }
    })
}

async fn try_main(
    cli: &Cli,
    ui: &Ui,
    handle: &mut Option<truenas_core::Client>,
    load_config: impl FnOnce(
        Option<&std::path::Path>,
        &ConfigOverrides,
    ) -> std::result::Result<truenas_frontend::Config, LoadError>,
) -> Result<()> {
    if let Command::Completions { shell } = &cli.command {
        return ui.stdout(|out| cli::write_completions(*shell, Cli::tagged_command(), out));
    }
    if let Command::Man { out_dir } = &cli.command {
        return cli::write_man_pages(Cli::tagged_command(), out_dir).map_err(|error| {
            std::io::Error::other(format!(
                "could not write man pages in {}: {error}",
                out_dir.display()
            ))
            .into()
        });
    }
    let config = match load_config(cli.config.as_deref(), &cli.overrides()) {
        Ok(config) => config,
        Err(LoadError { error, warnings }) => {
            ui.warn(warnings.iter().map(String::as_str))?;
            return Err((*error).into());
        }
    };
    ui.init_logging(&config)?;
    let mut client = CommandClient { config, handle };
    dispatch_connected(&cli.command, &mut client, ui).await
}

#[expect(
    clippy::cognitive_complexity,
    reason = "flat dispatch over top-level async subcommands; each .await desugaring counts as a branch"
)]
async fn dispatch_connected(
    command: &Command,
    client: &mut CommandClient<'_>,
    ui: &Ui,
) -> Result<()> {
    match command {
        Command::Completions { .. } | Command::Man { .. } => Ok(()),
        Command::Status | Command::System(system::Command::Info) => system::info(client, ui).await,
        Command::Job(command) => job::run(client, command, ui).await,
        Command::Call(args) => call::run(client, args, ui).await,
        Command::Dataset(command) => dataset::run(client, command, ui).await,
        Command::NfsShare(command) => nfs_share::run(client, command, ui).await,
        Command::SmbShare(command) => smb_share::run(client, command, ui).await,
        Command::Snapshot(command) => snapshot::run(client, command, ui).await,
        Command::Alert(alert::Command::List) => alert::list(client, ui).await,
        Command::App(app::Command::List(args)) => app::list(client, args, ui).await,
        Command::Disk(disk::Command::List(args)) => disk::list(client, args, ui).await,
        Command::Update(update::Command::Status) => update::status(client, ui).await,
        Command::Pool(command) => pool::run(client, command, ui).await,
        Command::Service(command) => service::run(client, command, ui).await,
        Command::Whoami => whoami::run(client, ui).await,
        Command::Subscribe(args) => subscribe::run(client, args, ui).await,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../../truenas-frontend/tests/support/connection.rs"]
mod connection_test;
