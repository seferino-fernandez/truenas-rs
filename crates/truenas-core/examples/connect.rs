//! Connect, read the retained login record, and close.
//! Set `TRUENAS_TLS_FINGERPRINT` to a verified SHA-256 leaf fingerprint when the
//! `TrueNAS` certificate is outside the system trust store.

mod common;

use std::io::{self, Write};

#[tokio::main]
async fn main() -> common::ExampleResult {
    let client = common::builder()?.connect().await?;
    let session = client.session().await?;
    writeln!(
        io::stdout(),
        "User {} with roles {:?}",
        session.username,
        session.roles
    )?;
    client.close().await;
    Ok(())
}
