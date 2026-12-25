//! Show how real call failures map to `Error` variants.
//! With `--send`, take a snapshot of `tank/media` and try to create it again.

mod common;
#[path = "common/send.rs"]
mod send;

use std::io::{self, Write};

use serde_json::json;
use truenas_core::{Error, NewSnapshot};

#[tokio::main]
async fn main() -> common::ExampleResult {
    let (builder, send) = send::settings()?;
    let client = match builder.connect().await {
        Ok(client) => client,
        Err(error) => {
            report(&error)?;
            return Err("could not connect".into());
        }
    };

    let missing = client.call("no.such_method", ()).send().await;
    show_failure(missing)?;
    // The pinned API version takes no arguments for this method.
    let invalid = client
        .call(
            "alert.list_categories",
            [json!({"include_hidden_classes": false})],
        )
        .send()
        .await;
    show_failure(invalid)?;
    // The server returns a version string. This caller asks to decode a number.
    let wrong_type = client
        .call("system.version", ())
        .decode::<u64>()
        .send()
        .await;
    show_failure(wrong_type)?;

    let mut out = io::stdout();
    let snapshots = client.snapshots();
    let create = || snapshots.create(NewSnapshot::new("tank/media", "scratch-errors"));
    let first = create();
    writeln!(out, "{}", first.preview().await?)?;
    if send {
        match first.send().await {
            Ok(snapshot) => {
                let id = snapshot.id.ok_or("snapshot creation returned no id")?;
                writeln!(out, "Created {id}")?;
                // TrueNAS refuses a duplicate as Api or InvalidArguments, depending on release.
                let duplicate = create();
                writeln!(out, "{}", duplicate.preview().await?)?;
                show_failure(duplicate.send().await)?;
            }
            Err(error) => report(&error)?,
        }
    }

    client.close().await;
    Ok(())
}

fn show_failure<T>(result: truenas_core::Result<T>) -> common::ExampleResult {
    match result {
        Err(error) => {
            report(&error)?;
            Ok(())
        }
        Ok(_) => Err("the call unexpectedly succeeded".into()),
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "every error prints the message from its report, and only selected variants need additional guidance"
)]
fn report(error: &Error) -> io::Result<()> {
    let mut err = io::stderr();
    writeln!(err, "{}", error.report().message)?;
    match error {
        Error::UntrustedCertificate { sha256, .. } => {
            writeln!(
                err,
                "After verifying the fingerprint, set TRUENAS_TLS_FINGERPRINT={sha256}"
            )?;
        }
        Error::LoginFailed(_) => writeln!(err, "Check the username and its API key")?,
        Error::ApiVersionNotServed { requested, served } => {
            writeln!(err, "Requested {requested}, reported versions: {served:?}")?;
        }
        Error::NotAuthorized { method } => writeln!(err, "Check the key's role for {method}")?,
        Error::MethodUnavailable { method, code } => {
            writeln!(err, "{method} returned code {code}")?;
        }
        Error::InvalidArguments(api) => {
            for field in api.fields() {
                writeln!(err, "{:?}: {}", field.0, field.1)?;
            }
        }
        Error::Api(api) => writeln!(err, "{} returned {:?}", api.method(), api.errname())?,
        Error::UnexpectedResponse { .. } => {
            writeln!(err, "Check the result shape with a raw call")?;
        }
        error if error.outcome_unknown() => writeln!(err, "Read state before retrying the call")?,
        error if error.is_retryable() => {
            if let Some(delay) = error.retry_after() {
                writeln!(err, "Wait {delay:?} before trying again")?;
            }
        }
        _ => {}
    }
    Ok(())
}
