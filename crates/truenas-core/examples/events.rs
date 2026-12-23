//! Subscribe before reading the current datasets. Read them again on overflow.

mod common;

use std::io::{self, Write};

use truenas_core::Delivery;

#[tokio::main]
async fn main() -> common::ExampleResult {
    let mut out = io::stdout();
    let client = common::builder()?.connect().await?;
    let mut events = client.subscribe("pool.dataset.query").await?;
    let datasets = client.datasets();
    let initial_count = datasets.query().count().await?;
    writeln!(out, "{initial_count} datasets at subscription")?;

    while let Some(delivery) = events.next().await {
        match delivery {
            Ok(Delivery::Event(event) | Delivery::Undecoded(event)) => {
                writeln!(out, "{}", serde_json::to_string(&event)?)?;
            }
            Ok(Delivery::Missed(count)) => {
                let current = datasets.query().count().await?;
                writeln!(
                    out,
                    "Missed {count} events. Current dataset count: {current}"
                )?;
            }
            Err(error) => {
                // An error is the last item. The caller can subscribe again.
                return Err(error.into());
            }
            Ok(_) => {}
        }
    }

    drop(events);
    client.close().await;
    Ok(())
}
