//! Query datasets and snapshots. With `--send`, create, update, and remove a
//! scratch dataset under `tank`. Every change is previewed before it is sent.

mod common;
#[path = "common/send.rs"]
mod send;

use std::io::{self, Write};

use truenas_core::{NewDataset, UpdateDataset, query::Filter};

#[tokio::main]
async fn main() -> common::ExampleResult {
    let (builder, send) = send::settings()?;
    let mut out = io::stdout();
    let client = builder.connect().await?;

    let info = client.system().info().await?;
    writeln!(out, "{} runs TrueNAS {}", info.hostname, info.version)?;

    let datasets = client.datasets();
    let rows = datasets
        .query()
        .filter(Filter::starts_with("id", "tank/"))
        .order_by("id")
        .all()
        .await?;
    for row in rows {
        writeln!(out, "{:?} uses {:?} bytes", row.id, row.used)?;
    }
    let media = datasets
        .query()
        .filter(Filter::eq("id", "tank/media"))
        .first()
        .await?;
    let snapshots = client
        .snapshots()
        .query()
        .filter(Filter::starts_with("id", "tank/media@"))
        .count()
        .await?;
    writeln!(out, "tank/media: {media:?}")?;
    writeln!(out, "Snapshots of tank/media: {snapshots}")?;

    let create = datasets.create(NewDataset::new("tank/scratch-typed"));
    writeln!(out, "{}", create.preview().await?)?;
    if send {
        let created = create.send().await?;
        let id = created.id.ok_or("dataset creation returned no id")?;
        let update = datasets.update(UpdateDataset::new(&id).comments("Typed example"));
        writeln!(out, "{}", update.preview().await?)?;
        update.send().await?;

        let delete = datasets.delete(id);
        writeln!(out, "{}", delete.preview().await?)?;
        delete.send().await?;
    }

    client.close().await;
    Ok(())
}
