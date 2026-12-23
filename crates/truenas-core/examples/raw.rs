//! Call methods by name, decode a result, and build a raw job.
//! Pass `--send` to run the bulk ping job and create `tank/scratch-raw`.

mod common;
#[path = "common/send.rs"]
mod send;

use std::io::{self, Write};

use serde_json::json;
use truenas_core::NewDataset;

#[tokio::main]
async fn main() -> common::ExampleResult {
    let (builder, send) = send::settings()?;
    let client = builder.connect().await?;

    let users = client
        .call(
            "user.query",
            json!([[["builtin", "=", false]], {"limit": 10}]),
        )
        .send()
        .await?;
    let mut out = io::stdout();
    writeln!(out, "{users}")?;
    let version = client
        .call("system.version", ())
        .decode::<String>()
        .send()
        .await?;
    writeln!(out, "TrueNAS {version}")?;

    // A job uses the same positional arguments and returns its result as JSON.
    let ping = client.job("core.bulk", json!(["core.ping", [[]]]));
    writeln!(out, "{}", ping.preview().await?)?;
    if send {
        let result = ping.run().await?;
        writeln!(out, "{result}")?;
    }

    // Keep the typed builder's arguments and receive the entire JSON result.
    let create = client
        .datasets()
        .create(NewDataset::new("tank/scratch-raw"))
        .raw();
    writeln!(out, "{}", create.preview().await?)?;
    if send {
        let result = create.send().await?;
        writeln!(out, "{result}")?;
    }

    client.close().await;
    Ok(())
}
