//! Connection settings shared by the runnable examples.

use std::{env, error::Error, io};

use truenas_core::{Client, ClientBuilder, Trust};

pub(super) type ExampleResult<T = ()> = Result<T, Box<dyn Error>>;

pub(super) fn builder() -> ExampleResult<ClientBuilder> {
    let base_url = required("TRUENAS_BASE_URL")?;
    let username = required("TRUENAS_USERNAME")?;
    let key = required("TRUENAS_API_KEY")?;
    let builder = Client::builder(base_url, username, key);
    match env::var("TRUENAS_TLS_FINGERPRINT") {
        Ok(fingerprint) => Ok(builder.trust(Trust::Fingerprint(fingerprint.parse()?))),
        Err(env::VarError::NotPresent) => Ok(builder),
        Err(error) => Err(format!("TRUENAS_TLS_FINGERPRINT: {error}").into()),
    }
}

fn required(name: &str) -> io::Result<String> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        Ok(_) | Err(env::VarError::NotPresent) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("set {name} to a nonempty value"),
        )),
        Err(env::VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be valid UTF-8"),
        )),
    }
}
