//! `truenas-mcp`: Model Context Protocol server exposing the TRUENAS API as tools
//! an LLM client can call.
//!
//! Serves local MCP clients over standard input and output.

#![doc = include_str!("../README.md")]

mod shared;
mod tools;

use std::io::{Write, stderr, stdout};
use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use clap_complete::CompleteEnv;
use shared::{Args, Command};
use tracing::level_filters::LevelFilter;

use rmcp::ServiceExt;
use truenas_frontend::{Config, LoadError, cli, logging};

/// Applies when neither `-v`/`-q`, `TRUENAS_LOG_LEVEL` nor `[log] level` sets one.
const DEFAULT_LOG_LEVEL: LevelFilter = LevelFilter::INFO;

#[tokio::main]
async fn main() -> std::io::Result<ExitCode> {
    // Dynamic completions: `COMPLETE=<shell> truenas-mcp`. A no-op for normal runs; exits
    // the process when handling a completion request, so it must precede any stdout use.
    CompleteEnv::with_factory(Args::command).complete();

    match run(&Args::parse()).await {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(error) => {
            writeln!(stderr().lock(), "truenas-mcp: {error}")?;
            Ok(ExitCode::FAILURE)
        }
    }
}

fn warn<'a>(warnings: impl IntoIterator<Item = &'a str>) -> std::io::Result<()> {
    for warning in warnings {
        writeln!(stderr().lock(), "truenas-mcp: warning: {warning}")?;
    }
    Ok(())
}

async fn run(args: &Args) -> anyhow::Result<()> {
    // Static completion scripts need no config, so emit and return early.
    if let Some(Command::Completions { shell }) = &args.command {
        cli::write_completions(*shell, Args::command(), &mut stdout().lock())?;
        return Ok(());
    }

    // Man pages need no config, so emit and return early.
    if let Some(Command::Man { out_dir }) = &args.command {
        cli::write_man_pages(Args::command(), out_dir)?;
        return Ok(());
    }

    let config = match Config::load(args.config.as_deref(), &args.overrides()) {
        Ok(config) => config,
        Err(LoadError { error, warnings }) => {
            warn(warnings.iter().map(String::as_str))?;
            return Err((*error).into());
        }
    };
    let ignored = logging::init(
        config.log_level(),
        &["truenas_core", "truenas_mcp", "rmcp"],
        anstream::AutoStream::choice(&stderr()) != anstream::ColorChoice::Never,
    )
    .map_err(truenas_frontend::Error::from)?;
    warn(config.warnings().chain(ignored.as_deref()))?;

    tracing::info!("truenas-mcp starting over stdio");
    let tools = tools::AppTools::new(
        tools::IdentityClient::new(&config)?,
        config.max_response_bytes,
    )
    .with_confirm_destructive(config.confirm_destructive);
    let service = tools.serve(rmcp::transport::io::stdio_pipes()).await?;
    service.waiting().await?;

    Ok(())
}
