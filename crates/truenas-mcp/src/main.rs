//! `truenas-mcp`: Model Context Protocol server exposing the TRUENAS API as tools
//! an LLM client can call.
//!
//! Serves local MCP clients over standard input and output.

#![doc = include_str!("../README.md")]

mod shared;
mod tools;

use std::io::{Write, stderr, stdout};

use clap::{CommandFactory, Parser};
use clap_complete::CompleteEnv;
use shared::{Args, Command};
use tracing::level_filters::LevelFilter;

use rmcp::ServiceExt;
use truenas_frontend::{Config, cli, logging};

/// Applies when neither `-v`/`-q`, `TRUENAS_LOG_LEVEL` nor `[log] level` sets one.
const DEFAULT_LOG_LEVEL: LevelFilter = LevelFilter::INFO;

#[tokio::main]
async fn main() -> anyhow::Result<std::process::ExitCode> {
    // Dynamic completions: `COMPLETE=<shell> truenas-mcp`. A no-op for normal runs; exits
    // the process when handling a completion request, so it must precede any stdout use.
    CompleteEnv::with_factory(Args::command).complete();

    let args = Args::parse();

    // Static completion scripts need no config, so emit and return early.
    if let Some(Command::Completions { shell }) = &args.command {
        cli::write_completions(*shell, Args::command(), &mut stdout().lock())?;
        return Ok(std::process::ExitCode::SUCCESS);
    }

    // Man pages need no config, so emit and return early.
    if let Some(Command::Man { out_dir }) = &args.command {
        cli::write_man_pages(Args::command(), out_dir)?;
        return Ok(std::process::ExitCode::SUCCESS);
    }

    let config = match Config::load(args.config.as_deref(), &args.overrides()) {
        Ok(config) => config,
        Err(error) => {
            writeln!(stderr().lock(), "truenas-mcp: {error}")?;
            return Ok(std::process::ExitCode::from(1));
        }
    };

    for warning in config.warnings() {
        writeln!(stderr().lock(), "truenas-mcp: warning: {warning}")?;
    }
    if let Err(error) = logging::init(
        config.log_level(),
        &["truenas_core", "truenas_mcp", "rmcp"],
        anstream::AutoStream::choice(&stderr()) != anstream::ColorChoice::Never,
    ) {
        let error = truenas_frontend::Error::from(error);
        writeln!(stderr().lock(), "truenas-mcp: {error}")?;
        return Ok(std::process::ExitCode::from(1));
    }

    tracing::info!("truenas-mcp starting over stdio");
    let tools = tools::AppTools::new(
        tools::IdentityClient::new(&config)?,
        config.max_response_bytes,
    )
    .with_confirm_destructive(config.confirm_destructive);
    let service = tools.serve(rmcp::transport::io::stdio_pipes()).await?;
    service.waiting().await?;

    Ok(std::process::ExitCode::SUCCESS)
}
