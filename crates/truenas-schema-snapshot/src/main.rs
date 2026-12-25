//! Capture the pinned API schema from the disposable `TrueNAS` floor VM.

mod snapshot;

use std::{env, fmt::Write, fs, net::Ipv4Addr, path::Path};

use aws_lc_rs::digest::{SHA256, digest};
use serde_json::Value;
use truenas_core::{ApiVersion, Client, SecretString, Trust};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Adds the path to a failed file operation.
fn with_path<T, E: std::fmt::Display>(path: &Path, result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|error| format!("{}: {error}", path.display()).into())
}

const FLOOR_VM: &str = "tn2510";
const FLOOR_RELEASE: &str = "TrueNAS-25.10.8";
const FLOOR_PORT: u16 = 25443;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some(FLOOR_VM.as_ref()) || args.next().is_some() {
        return Err("select the TrueNAS 25.10.8 floor with just snapshot tn2510".into());
    }

    let methods = capture().await?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema-snapshot");
    snapshot::write(&directory, methods)
}

async fn capture() -> Result<Value> {
    let home = dirs::home_dir().ok_or("cannot find the home directory for the disposable VM")?;
    let vm_root = home.join("vms/truenas-rs");
    let cert_path = vm_root
        .join("probes/out")
        .join(format!("cert_{FLOOR_VM}.der"));
    let cert = with_path(&cert_path, fs::read(&cert_path))?;
    let mut fingerprint = String::new();
    for byte in digest(&SHA256, &cert).as_ref() {
        write!(fingerprint, "{byte:02x}")?;
    }
    let key_path = vm_root
        .join("secrets")
        .join(FLOOR_VM)
        .join("rs-admin.apikey");
    let key = with_path(&key_path, fs::read_to_string(&key_path))?;
    let address = format!("wss://{}:{FLOOR_PORT}", Ipv4Addr::LOCALHOST);
    let client = Client::builder(address, "rs-admin", SecretString::from(key.trim()))
        .api_version(ApiVersion::pinned())
        .trust(Trust::Fingerprint(fingerprint.parse()?))
        .connect()
        .await?;
    let result = floor_methods(&client).await;
    client.close().await;
    result
}

async fn floor_methods(client: &Client) -> Result<Value> {
    if !client.session().await?.is_full_admin() {
        return Err("the schema capture requires a FULL_ADMIN session".into());
    }

    let version = client
        .call("system.version", ())
        .decode::<String>()
        .send()
        .await?;
    if version != FLOOR_RELEASE {
        return Err(format!("schema capture needs {FLOOR_RELEASE}, got {version}").into());
    }

    Ok(client.call("core.get_methods", ()).send().await?)
}
