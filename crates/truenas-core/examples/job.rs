//! Preview a scrub. Pass `--send` to start it and follow its progress.
//! Supply the pool as a positional argument. `--send` requires an explicit pool;
//! preview-only runs default to `tank`.

mod common;

use std::io::{self, Write};

use truenas_core::ScrubAction;

#[tokio::main]
async fn main() -> common::ExampleResult {
    let mut send = false;
    let mut pool = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--send" => send = true,
            name if !name.starts_with('-') && pool.is_none() => pool = Some(arg),
            _ => return Err("usage: job [POOL] [--send]".into()),
        }
    }
    if send && pool.is_none() {
        return Err("usage: job [POOL] [--send]".into());
    }

    let mut out = io::stdout();
    let client = common::builder()?.connect().await?;
    let scrub = client
        .pools()
        .scrub(pool.as_deref().unwrap_or("tank"), ScrubAction::Start);
    writeln!(out, "{}", scrub.preview().await?)?;
    if send {
        let mut job = scrub.start().await?;
        writeln!(out, "Job {} ({})", job.id(), job.method())?;

        // A scrub cannot be aborted. Its stop action is a separate call.
        let abort = job.abort();
        writeln!(out, "Abort preview only: {}", abort.preview().await?)?;

        while let Some(report) = job.progress().await {
            let report = report?;
            match report.percent {
                Some(percent) => writeln!(out, "{:?} {percent:.0}%", report.state)?,
                None => writeln!(out, "{:?}", report.state)?,
            }
        }
        job.wait().await?;
        writeln!(out, "The scrub's job is done.")?;
    }

    client.close().await;
    Ok(())
}
