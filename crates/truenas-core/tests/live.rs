//! Opt-in tests for disposable `TrueNAS` test systems. Run the whole binary with `just live <vm>`.

use truenas_core::ExposeSecret as _;

#[path = "live/datasets.rs"]
mod datasets;
use datasets::{dataset_create, dataset_list, dataset_update_delete};

#[path = "live/disks.rs"]
mod disks;
use disks::disk_list;

#[path = "live/jobs.rs"]
mod jobs;
use jobs::job_list_show;

#[path = "live/nfs_shares.rs"]
mod nfs_shares;
#[path = "live/proxy.rs"]
mod proxy;
#[path = "live/record.rs"]
mod record;
use nfs_shares::nfs_share_lifecycle;
use proxy::{RecordingProxy, Upstream};
#[path = "live/smb_shares.rs"]
mod smb_shares;
use smb_shares::smb_share_lifecycle;
#[path = "live/services.rs"]
mod services;
use services::service_lifecycle;
#[path = "live/snapshots.rs"]
mod snapshots;
use snapshots::{snapshot_delete_rollback, snapshot_lifecycle};
#[path = "live/wire.rs"]
mod wire;
use wire::{
    absent_service_methods, empty_service_query, logged_out_call_error, notify_unsubscribed_frame,
    silent_control, unserved_version_upgrade_returns_404, versions_http_response,
};

use std::{
    env, fmt, fs,
    io::{self, Write as _},
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use aws_lc_rs::digest::{SHA256, digest};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
use serde_json::{Value, json};
use tokio::{runtime::Runtime, sync::Mutex, time};
use tokio_rustls::TlsConnector;
use truenas_core::{
    ApiVersion, Client, ClientBuilder, Error, Fingerprint, JobId, LoginFailure, SecretString,
    Timestamp, Trust,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const ADMIN: &str = "rs-admin";
const READ_ONLY: &str = "rs-readonly";
const SCRATCH_PREFIX: &str = "rs-test-";
const UNSERVED_API_VERSION: &str = "v99.0.0";

struct Target {
    name: String,
    port: u16,
    certificate: CertificateDer<'static>,
    fingerprint: Fingerprint,
}

impl Target {
    fn load(home: &Path) -> TestResult<Self> {
        let name = env::var("LIVE_VM")
            .map_err(|_env_error| "select tn2510 or tn27 with just live <vm>")?;
        let port = match name.as_str() {
            "tn2510" => 25443,
            "tn27" => 27443,
            _ => return Err("select tn2510 or tn27 with just live <vm>".into()),
        };
        let certificate = CertificateDer::from_pem_file(
            home.join("probes/out").join(format!("cert_{name}.pem")),
        )?;
        let fingerprint = fmt::from_fn(|f| {
            for byte in digest(&SHA256, certificate.as_ref()).as_ref() {
                write!(f, "{byte:02x}")?;
            }
            Ok(())
        })
        .to_string()
        .parse()?;
        Ok(Self {
            name,
            port,
            certificate,
            fingerprint,
        })
    }

    fn release(&self) -> &'static str {
        if self.name == "tn2510" {
            "25.10.8"
        } else {
            "27.0.0-RC.1"
        }
    }

    fn address(&self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port)
    }

    fn tls_connector(&self) -> TestResult<TlsConnector> {
        let mut roots = RootCertStore::empty();
        roots.add(self.certificate.clone())?;
        proxy::tls_connector(roots)
    }

    fn upstream(&self) -> TestResult<Upstream> {
        Ok(Upstream::new(
            self.address().into(),
            ServerName::try_from("localhost")?,
            self.tls_connector()?,
        ))
    }

    fn fingerprint_client(&self, key: SecretString) -> ClientBuilder {
        Client::builder(format!("wss://{}", self.address()), ADMIN, key)
            .trust(Trust::Fingerprint(self.fingerprint.clone()))
    }

    async fn ca_client(&self, home: &Path, key: SecretString) -> TestResult<Client> {
        // The default certificate's only SAN is localhost. Check every address the
        // local resolver gives the client before using that name with a credential.
        let mut addresses = tokio::net::lookup_host(("localhost", self.port))
            .await?
            .peekable();
        require(
            addresses.peek().is_some() && addresses.all(|address| address.ip().is_loopback()),
            "localhost must resolve exclusively to loopback addresses",
        )?;
        let trust = Trust::ca_file(
            home.join("probes/out")
                .join(format!("cert_{}.pem", self.name)),
        )?;
        Ok(
            Client::builder(format!("wss://localhost:{}", self.port), READ_ONLY, key)
                .trust(trust)
                .connect()
                .await?,
        )
    }
}

struct Suite {
    target: Target,
    proxy: Option<RecordingProxy>,
    admin: Client,
    admin_key: SecretString,
    read_only_key: SecretString,
    read_only: Client,
    // Take this lock around any pool-wide or service changes and their restoration.
    pool_and_services: Mutex<()>,
    // Keep other calls off the read-only connection while testing keepalive.
    read_only_calls: Mutex<()>,
}

impl Suite {
    async fn start() -> TestResult<Self> {
        let home = dirs::home_dir()
            .ok_or("a home directory is required for the VM tooling")?
            .join("vms/truenas-rs");
        let target = Target::load(&home)?;
        let secrets = home.join("secrets").join(&target.name);
        let admin_key = read_key(&secrets, ADMIN)?;
        let proxy = if env::var_os("LIVE_RECORD").is_some() {
            Some(RecordingProxy::start(target.upstream()?).await?)
        } else {
            None
        };
        let admin = match &proxy {
            Some(proxy) => {
                Client::builder(proxy.base_url(), ADMIN, admin_key.clone())
                    .trust(Trust::CaPem(proxy.ca_pem().to_vec()))
                    .connect()
                    .await?
            }
            None => {
                target
                    .fingerprint_client(admin_key.clone())
                    .connect()
                    .await?
            }
        };
        let read_only_key = read_key(&secrets, READ_ONLY)?;
        let suite = Self {
            read_only: target.ca_client(&home, read_only_key.clone()).await?,
            target,
            proxy,
            admin,
            admin_key,
            read_only_key,
            pool_and_services: Mutex::new(()),
            read_only_calls: Mutex::new(()),
        };
        suite
            .check_clean()
            .await
            .map_err(|error| format!("before tests: {error}"))?;
        Ok(suite)
    }

    async fn finish(&self) -> TestResult {
        let clean = self.check_clean().await;
        tokio::join!(self.admin.close(), self.read_only.close());
        if let Some(proxy) = &self.proxy {
            proxy.shutdown();
        }
        clean.map_err(|error| format!("after tests: {error}").into())
    }

    async fn check_clean(&self) -> TestResult {
        if let Ok(filter) = env::var("LIVE_RECORD")
            && CASES
                .iter()
                .filter(|name| name.contains(&filter))
                .all(|&name| matches!(name, "vm::alert_list" | "vm::app_list"))
        {
            return Ok(());
        }
        let _state = self.pool_and_services.lock().await;
        self.check_storage_and_services().await?;
        self.check_accounts().await
    }

    async fn check_storage_and_services(&self) -> TestResult {
        let pools = rows(&self.admin, "pool.query", json!([])).await?;
        require(
            matches!(pools.as_slice(), [pool] if pool["name"] == "tank"
                && pool["status"] == "ONLINE" && pool["healthy"] == true),
            "expected one healthy, online pool named tank",
        )?;
        let datasets = rows(
            &self.admin,
            "pool.dataset.query",
            json!([[], {"extra": {"flat": true, "properties": []}}]),
        )
        .await?;
        require(
            matches!(datasets.as_slice(), [dataset] if dataset["id"] == "tank"),
            "expected only the tank root dataset",
        )?;

        let tank = json!([[["pool", "=", "tank"]]]);
        for (method, params) in [
            ("pool.snapshot.query", tank),
            ("sharing.smb.query", json!([])),
            ("sharing.nfs.query", json!([])),
        ] {
            let count = rows(&self.admin, method, params).await?.len();
            require(
                count == 0,
                format!("expected no rows from {method}, got {count}"),
            )?;
        }
        only_update_alerts(&self.admin).await?;
        let active = json!([[["state", "in", ["RUNNING", "WAITING"]]]]);
        require(
            rows(&self.admin, "core.get_jobs", active).await?.is_empty(),
            "expected no running or waiting jobs",
        )?;
        require(
            self.admin
                .call("docker.config", ())
                .send()
                .await?
                .get("pool")
                .is_some_and(Value::is_null),
            "expected Docker to have no pool",
        )?;

        let services = rows(&self.admin, "service.query", json!([])).await?;
        require(
            !services.is_empty()
                && services
                    .iter()
                    .all(|service| service["enable"] == false && service["state"] == "STOPPED"),
            "expected every service to be disabled and stopped",
        )
    }

    async fn check_accounts(&self) -> TestResult {
        let local = json!([[["builtin", "=", false]]]);
        for (method, field) in [("user.query", "username"), ("group.query", "group")] {
            let records = rows(&self.admin, method, local.clone()).await?;
            require(
                records.len() == 3
                    && [ADMIN, READ_ONLY, "truenas_admin"]
                        .into_iter()
                        .all(|name| records.iter().any(|entry| entry[field] == name)),
                format!("unexpected local accounts or groups in {method}"),
            )?;
        }
        let keys = rows(&self.admin, "api_key.query", json!([])).await?;
        require(
            keys.len() == 2
                && [ADMIN, READ_ONLY].into_iter().all(|username| {
                    keys.iter().any(|key| {
                        key["username"] == username
                            && key["name"] == format!("truenas-rs-{username}")
                            && key["revoked"] == false
                    })
                }),
            "expected only the two provisioned, unrevoked keys",
        )
    }

    async fn with_key(
        &self,
        suffix: &str,
        expires_at: Option<u64>,
        test: impl AsyncFnOnce(u64, SecretString) -> TestResult,
    ) -> TestResult {
        let name = format!("{SCRATCH_PREFIX}{suffix}-{}", std::process::id());
        let args = match expires_at {
            Some(millis) => {
                json!({"name": name, "username": ADMIN, "expires_at": {"$date": millis}})
            }
            None => json!({"name": name, "username": ADMIN}),
        };
        let result = async {
            let mut created = self.admin.call("api_key.create", [args]).send().await?;
            let id = created
                .get("id")
                .and_then(Value::as_u64)
                .ok_or("api_key.create omitted id")?;
            let secret = created
                .get_mut("key")
                .ok_or("api_key.create omitted key")?
                .take();
            let key = secret
                .as_str()
                .filter(|key| !key.is_empty())
                .ok_or("api_key.create returned an invalid key field")?;
            if let Some(millis) = expires_at {
                require(
                    created.pointer("/expires_at/$date").and_then(Value::as_u64) == Some(millis),
                    "api_key.create returned a different expiry",
                )?;
            }
            test(id, key.into()).await
        }
        .await;

        // Find the object by its exact name even if decoding the create result failed.
        let cleanup = self.delete_key(&name).await;
        after_cleanup(result, cleanup)
    }

    async fn delete_key(&self, name: &str) -> TestResult {
        let keys = rows(&self.admin, "api_key.query", json!([[["name", "=", name]]])).await?;
        for key in keys {
            require(
                key.get("name").and_then(Value::as_str) == Some(name)
                    && key.get("username").and_then(Value::as_str) == Some(ADMIN),
                "refusing to delete an API key outside this test",
            )?;
            let id = key
                .get("id")
                .and_then(Value::as_u64)
                .ok_or("api_key.query omitted id")?;
            let deleted = self.admin.call("api_key.delete", [id]).send().await?;
            require(
                deleted == true,
                format!("api_key.delete did not delete {name}"),
            )?;
        }
        Ok(())
    }
}

fn read_key(secrets: &Path, username: &str) -> TestResult<SecretString> {
    let key = fs::read_to_string(secrets.join(format!("{username}.apikey")))?;
    require(
        !key.trim().is_empty(),
        format!("empty API key file for {username}"),
    )?;
    Ok(key.trim().into())
}

/// Reports a failed test and a failed cleanup together, so neither hides the other.
fn after_cleanup(test: TestResult, cleanup: TestResult) -> TestResult {
    match (test, cleanup) {
        (Err(failure), Err(cleanup)) => Err(format!("{failure}; cleanup failed: {cleanup}").into()),
        (test, cleanup) => test.and(cleanup),
    }
}

fn require(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into().into())
    }
}

async fn rows(client: &Client, method: &str, params: Value) -> TestResult<Vec<Value>> {
    serde_json::from_value(
        client
            .call(method, params)
            .send()
            .await
            .map_err(|error| format!("{method}: {}", error.report().message))?,
    )
    .map_err(|_decode_error| format!("expected an array from {method}").into())
}

/// Returns every raw alert, failing on any class other than `HasUpdate`.
///
/// `TrueNAS` raises `HasUpdate` when a newer release is published, so it can appear on an
/// otherwise clean VM.
async fn only_update_alerts(client: &Client) -> TestResult<Vec<Value>> {
    let alerts = rows(client, "alert.list", json!([])).await?;
    let unexpected: Vec<_> = alerts
        .iter()
        .map(|alert| &alert["klass"])
        .filter(|class| *class != "HasUpdate")
        .collect();
    require(
        unexpected.is_empty(),
        format!("expected no alerts except HasUpdate, got {unexpected:?}"),
    )?;
    Ok(alerts)
}

async fn ping(client: &Client) -> TestResult {
    require(
        client.call("core.ping", ()).send().await? == "pong",
        "core.ping did not return pong",
    )
}

async fn connection_error(builder: ClientBuilder) -> TestResult<Error> {
    match builder.connect().await {
        Ok(client) => {
            client.close().await;
            Err("connection unexpectedly succeeded".into())
        }
        Err(error) => Ok(error),
    }
}

async fn refused_login(builder: ClientBuilder, expected: LoginFailure) -> TestResult {
    let error = connection_error(builder).await?;
    require(
        matches!(&error, Error::LoginFailed(actual) if *actual == expected),
        format!("expected {expected}, got {}", error.report().message),
    )
}

async fn login_session_and_raw_ping(suite: &Suite) -> TestResult {
    let admin = suite.admin.session().await?;
    require(
        admin.username == ADMIN && admin.is_full_admin() && admin.may_call("user.create"),
        "unexpected full-admin login session",
    )?;
    let reader = suite.read_only.session().await?;
    require(
        reader.username == READ_ONLY
            && reader.roles.contains("READONLY_ADMIN")
            && !reader.is_full_admin()
            && reader.may_call("system.info")
            && !reader.may_call("user.create"),
        "unexpected read-only login session",
    )?;
    ping(&suite.admin).await
}

/// Checks who can see, follow and abort another connection's legacy sleep job.
async fn follow_another_connections_job(suite: &Suite) -> TestResult {
    let _reader = suite.read_only_calls.lock().await;
    let starter = suite
        .target
        .fingerprint_client(suite.admin_key.clone())
        .connect()
        .await?;
    let mut original = starter
        .job("core.job_test", json!([{"sleep": 2}]))
        .start()
        .await?;
    let id = original.id();
    let followed = async {
        let mut job = suite.admin.jobs().follow(id).await?;
        require(
            job.id() == id
                && job.method() == original.method()
                && job.time_started() == original.time_started(),
            "follow returned a different job",
        )?;
        require(
            matches!(
                suite.read_only.jobs().follow(id).await,
                Err(Error::NotFound { resource: truenas_core::Resource::Job, id: truenas_core::ResourceId::Number(missing) }) if missing == u64::from(id)
            ),
            "read-only follow should report job not found",
        )?;
        require(
            time::timeout(Duration::from_secs(30), job.wait()).await?? == true,
            "unexpected result from followed sleep job",
        )
    }
    .await;
    // Even if a visibility assertion failed, finish the job before the clean check.
    time::timeout(Duration::from_secs(30), original.wait()).await??;
    starter.close().await;
    followed?;
    suite.typed(suite.admin.jobs().abort(id).send()).await
}

async fn bulk_ping_job_reaches_success(suite: &Suite) -> TestResult {
    let mut job = suite
        .admin
        .job("core.bulk", json!(["core.ping", [[]]]))
        .start()
        .await?;
    require(
        job.method() == "core.bulk" && job.id() > JobId::from(0),
        "unexpected job identity",
    )?;
    let result = time::timeout(Duration::from_secs(30), async {
        let mut last = None;
        while let Some(report) = job.progress().await {
            last = Some(report?.state);
        }
        require(
            last == Some(truenas_core::JobState::Success),
            "missing final SUCCESS event",
        )?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(job.wait().await?)
    })
    .await??;
    require(
        result == json!([{"job_id": null, "result": "pong", "error": null}]),
        "unexpected bulk ping result",
    )
}

async fn wrong_key_is_rejected(suite: &Suite) -> TestResult {
    let (id, material) = suite
        .admin_key
        .expose_secret()
        .split_once('-')
        .ok_or("provisioned admin key has no key ID separator")?;
    // Preserve the real ID and replace all secret material to exercise bad-key login.
    let replacement = if material.bytes().all(|byte| byte == b'A') {
        "B"
    } else {
        "A"
    };
    let wrong_key = format!("{id}-{}", replacement.repeat(material.len()));
    refused_login(
        suite.target.fingerprint_client(wrong_key.into()),
        LoginFailure::Rejected,
    )
    .await
}

async fn revoked_key_is_rejected(suite: &Suite) -> TestResult {
    suite
        .with_key("revoked", None, async |id, key| {
            suite
                .admin
                .call("api_key.revoke", (id, "truenas-rs live test"))
                .send()
                .await?;
            let records = rows(&suite.admin, "api_key.query", json!([[["id", "=", id]]])).await?;
            require(
                matches!(records.as_slice(), [record] if record["revoked"] == true),
                "api_key.revoke did not mark the throwaway key revoked",
            )?;
            refused_login(suite.target.fingerprint_client(key), LoginFailure::Rejected).await
        })
        .await
}

async fn scratch_key_created_event(suite: &Suite) -> TestResult {
    let mut events = suite.admin.subscribe("api_key.query").await?;
    suite
        .with_key("event", None, async move |id, _key| {
            time::timeout(Duration::from_secs(10), async {
                while let Some(item) = events.next().await {
                    if let truenas_core::Delivery::Event(event) = item?
                        && event.kind == truenas_core::EventKind::Added
                        && event.collection == "api_key.query"
                        && event.id.as_ref().and_then(Value::as_u64) == Some(id)
                    {
                        return require(
                            event.fields.as_ref().and_then(|fields| fields.get("name"))
                                == Some(&json!(format!(
                                    "{SCRATCH_PREFIX}event-{}",
                                    std::process::id()
                                ))),
                            "the event omitted the created scratch key's name",
                        );
                    }
                }
                Err("subscription ended before the scratch key event".into())
            })
            .await?
        })
        .await
}

async fn alert_list(suite: &Suite) -> TestResult {
    let _state = suite.pool_and_services.lock().await;
    let alerts = suite.typed(suite.admin.alerts().list()).await?;
    if env::var_os("LIVE_RECORD").is_none() {
        let raw = only_update_alerts(&suite.admin).await?;
        require(
            alerts
                .iter()
                .map(|alert| Some(alert.uuid.as_str()))
                .eq(raw.iter().map(|alert| alert["uuid"].as_str())),
            "typed alerts differ from the raw alert.list reply",
        )?;
    }
    Ok(())
}

async fn app_list(suite: &Suite) -> TestResult {
    let apps = suite.admin.apps();
    let rows = suite.typed(apps.query().all()).await?;
    if env::var_os("LIVE_RECORD").is_none() {
        return require(rows.is_empty(), "expected no apps on clean");
    }

    check_app_field(&apps, &rows, "name", |app| app.name.clone()).await?;
    check_app_field(&apps, &rows, "version", |app| app.version.clone()).await?;
    check_app_field(&apps, &rows, "state", |app| {
        app.state.as_ref().map(|s| s.as_str().to_owned())
    })
    .await?;
    check_app_field(&apps, &rows, "upgrade_available", |app| {
        app.upgrade_available
    })
    .await
}

async fn check_app_field<T: Ord + Into<Value>>(
    apps: &truenas_core::Apps<'_>,
    rows: &[truenas_core::App],
    field: &str,
    get: impl Fn(&truenas_core::App) -> Option<T>,
) -> TestResult {
    let sample = rows
        .iter()
        .find_map(&get)
        .ok_or_else(|| format!("no recorded app has {field}"))?;
    let mut expected_names: Vec<_> = rows
        .iter()
        .filter(|app| get(app).as_ref() == Some(&sample))
        .map(|app| &app.name)
        .collect();
    expected_names.sort_unstable();
    let matched = apps
        .query()
        .try_filter(field, "=", sample.into())?
        .all()
        .await?;
    let mut names: Vec<_> = matched.iter().map(|app| &app.name).collect();
    names.sort_unstable();
    require(
        names == expected_names,
        format!("unexpected app filter on {field}"),
    )?;

    let mut expected: Vec<_> = rows.iter().map(&get).collect();
    expected.sort_unstable();
    for key in [field.to_owned(), format!("-{field}")] {
        let sorted = apps.query().try_sort(&key)?.all().await?;
        let actual: Vec<_> = sorted.iter().map(&get).collect();
        require(actual == expected, format!("unexpected app order on {key}"))?;
        expected.reverse();
    }
    Ok(())
}

async fn update_status(suite: &Suite) -> TestResult {
    let start = Instant::now();
    let status = suite.typed(suite.admin.updates().status()).await?;
    writeln!(
        io::stderr().lock(),
        "{} update.status took {:?}, code {}",
        suite.target.name,
        start.elapsed(),
        status.code.as_str()
    )?;
    let raw = suite.admin.call("update.status", ()).send().await?;
    let release = raw
        .pointer("/status/new_version")
        .ok_or("expected update.status to carry status.new_version")?;
    require(
        status.code == truenas_core::UpdateCode::Normal
            && raw.get("code").is_some_and(|code| code == "NORMAL"),
        "expected the update check to succeed",
    )?;
    require(
        status.new_version.as_deref() == release["version"].as_str()
            && status.new_version.is_none() == release.is_null(),
        "typed update version differs from the raw update.status reply",
    )?;
    writeln!(
        io::stderr().lock(),
        "{} offers update {:?}",
        suite.target.name,
        status.new_version
    )?;
    Ok(())
}

async fn system_info(suite: &Suite) -> TestResult {
    let info = suite.typed(suite.admin.system().info()).await?;
    require(
        info.version == suite.target.release()
            && !info.hostname.is_empty()
            && info.uptime_seconds > 0.0
            && info.datetime.to_system_time().is_some()
            && !info.timezone.is_empty()
            && info.physmem > 0
            && info.cores > 0
            && info.loadavg.len() == 3,
        "unexpected system.info result",
    )
}

async fn pool_list(suite: &Suite) -> TestResult {
    let pools = suite.admin.pools();
    let _state = suite.pool_and_services.lock().await;
    let rows = suite.list("pool.query", pools.query(), ()).await?;
    require(
        matches!(rows.as_slice(), [pool] if pool.name.as_deref() == Some("tank")
        && pool.healthy == Some(true)),
        "expected one healthy tank pool",
    )?;
    require(
        pools.query().limit(1).offset(1).first().await?.is_none()
            && pools.query().offset(1).count().await? == 1,
        "unexpected pool query window or count",
    )
}

/// Compares the accepted job's lifetime with the scan.
async fn pool_scrub(suite: &Suite) -> TestResult {
    use truenas_core::{
        ScrubAction,
        pools::{ScanFunction, ScanState},
    };
    let _lock = suite.pool_and_services.lock().await;
    let pools = suite.admin.pools();
    let scrub: TestResult<_> = async {
        let (id, started) = suite
            .typed(async {
                let mut job = pools.scrub("tank", ScrubAction::Start).start().await?;
                job.wait().await?;
                Ok((job.id(), job.time_started()))
            })
            .await?;
        let finished = scrub_job_finished(&suite.admin, id).await?;
        Ok((id, started, finished))
    }
    .await;
    let pool = pools.query().first().await?.ok_or("missing tank pool")?;
    let scan = pool.scan.ok_or("missing scan after pool scrub")?;
    if scan.state == Some(ScanState::Scanning) {
        pools.scrub("tank", ScrubAction::Stop).run().await?;
        let after = pools
            .query()
            .first()
            .await?
            .and_then(|updated| updated.scan);
        require(
            after.is_some_and(|stopped| {
                matches!(
                    stopped.state,
                    Some(ScanState::Canceled | ScanState::Finished)
                )
            }),
            "scan still active after stop",
        )?;
        writeln!(
            io::stderr().lock(),
            "{} stopped the active scrub",
            suite.target.name
        )?;
    }
    let (id, started, finished) = scrub?;
    let scan_end = scan.end_time.map(Timestamp::rfc3339).transpose()?;
    let job_end = finished.rfc3339()?;
    let timing = format!(
        "{} scrub job {id}: scan end_time {}, job time_finished {job_end}",
        suite.target.name,
        scan_end.as_deref().unwrap_or("missing"),
    );
    writeln!(io::stderr().lock(), "{timing}")?;
    require(
        scan.function == Some(ScanFunction::Scrub) && scan.state == Some(ScanState::Finished),
        format!("expected a finished scrub, got {:?}: {timing}", scan.state),
    )?;
    let scan_started = scan
        .start_time
        .and_then(Timestamp::to_system_time)
        .ok_or("missing or invalid scrub start_time")?;
    require(
        scan_started >= started,
        format!("scan started at {scan_started:?} before job started at {started:?}: {timing}"),
    )?;
    let scan_finished = scan
        .end_time
        .and_then(Timestamp::to_system_time)
        .ok_or("missing or invalid scrub end_time")?;
    let job_finished = finished
        .to_system_time()
        .ok_or("invalid job time_finished")?;
    // Allow one second for the scan's whole-second clock.
    require(
        job_finished
            .checked_add(Duration::from_secs(1))
            .is_some_and(|limit| scan_finished <= limit),
        format!("scrub ended after its job: {timing}"),
    )
}

async fn scrub_job_finished(client: &Client, id: JobId) -> TestResult<Timestamp> {
    let jobs = rows(client, "core.get_jobs", json!([[["id", "=", id]]])).await?;
    let [job] = jobs.as_slice() else {
        return Err(format!("expected one core.get_jobs row for scrub job {id}").into());
    };
    let finished = job
        .get("time_finished")
        .ok_or("job omitted time_finished")?;
    serde_json::from_value(finished.clone())
        .map_err(|error| format!("invalid job time_finished: {error}").into())
}

/// Read-only checks use stable predicates because space accounting can change between calls.
async fn pool_filters_and_sorts(suite: &Suite) -> TestResult {
    let _reader = suite.read_only_calls.lock().await;
    let pools = suite.read_only.pools();
    for (name, op, value, matches) in [
        ("name", "=", json!("tank"), true),
        ("name", "!=", json!("tank"), false),
        ("id", "=", json!(1), true),
        ("status", "=", json!("ONLINE"), true),
        ("healthy", "=", json!(true), true),
        ("size", ">", json!(0), true),
        ("allocated", ">", json!(0), true),
        ("free", "<", json!(1), false),
    ] {
        let rows = pools.query().try_filter(name, op, value)?.all().await?;
        require(
            if matches {
                matches!(rows.as_slice(), [p] if p.name.as_deref() == Some("tank"))
            } else {
                rows.is_empty()
            },
            format!("pool filter {name} {op} returned unexpected rows"),
        )?;
    }
    for key in ["name", "-name", "id", "-id"] {
        let rows = pools.query().try_sort(key)?.all().await?;
        require(
            matches!(rows.as_slice(), [p] if p.id == Some(1)),
            format!("pool sort {key} returned unexpected rows"),
        )?;
    }
    check_pool_operators(pools).await
}

async fn check_pool_operators(pools: truenas_core::Pools<'_>) -> TestResult {
    use truenas_core::query::Filter;
    for (term, expected) in [
        (Filter::eq("id", 1), 1),
        (Filter::ne("id", 1), 0),
        (Filter::gt("id", 0), 1),
        (Filter::lt("id", 1), 0),
        (Filter::starts_with("name", "ta"), 1),
        (Filter::one_of("name", ["tank"]), 1),
        (
            Filter::any([Filter::eq("id", 0), Filter::eq("name", "tank")]),
            1,
        ),
        (Filter::op("id", ">=", 1), 1),
    ] {
        let count = pools.query().filter(term.clone()).count().await?;
        require(
            count == expected,
            format!("pool filter {term:?} counted {count}"),
        )?;
    }
    let refused = pools.query().order_by("status").all().await;
    require(
        matches!(refused, Err(Error::Api(ref error)) if error.errname() == Some("EINVAL")),
        format!("unexpected answer to pool.query order_by status: {refused:?}"),
    )
}

async fn server_time(client: &Client) -> TestResult<u64> {
    client
        .call("system.info", ())
        .send()
        .await?
        .pointer("/datetime/$date")
        .and_then(Value::as_u64)
        .ok_or_else(|| "system.info omitted datetime.$date".into())
}

async fn expired_key_reports_expired(suite: &Suite) -> TestResult {
    let now = Duration::from_millis(server_time(&suite.admin).await?);
    let expires = now
        .as_secs()
        .checked_add(60)
        .and_then(|seconds| seconds.checked_mul(1_000))
        .ok_or("server time overflows a one-minute expiry")?;
    suite
        .with_key("expiring", Some(expires), async |_id, key| {
            let remaining = expires.saturating_sub(server_time(&suite.admin).await?);
            time::sleep(Duration::from_millis(remaining).saturating_add(Duration::from_secs(2)))
                .await;
            refused_login(suite.target.fingerprint_client(key), LoginFailure::Expired).await
        })
        .await
}

async fn read_only_denial_names_method(suite: &Suite) -> TestResult {
    const METHOD: &str = "cloudsync.credentials.update";
    const CREDENTIAL_ID: i64 = -1;
    let _connection = suite.read_only_calls.lock().await;
    // 27.0.0-RC.1 validates the arguments of `user.create` before authorising it, so
    // this uses a rename that both releases deny. An update to an absent ID cannot
    // rename a credential even if authorisation fails open.
    require(
        rows(
            &suite.read_only,
            "cloudsync.credentials.query",
            json!([[["id", "=", CREDENTIAL_ID]]]),
        )
        .await?
        .is_empty(),
        "the denial test requires an absent cloud credential ID",
    )?;
    let params = json!([CREDENTIAL_ID, {"name": "rs-test-cred-ro"}]);
    match suite.read_only.call(METHOD, params).send().await {
        Err(ref error @ Error::NotAuthorized { ref method }) if method == METHOD => require(
            error.report().message.contains(METHOD),
            format!("denial message omitted {METHOD}"),
        ),
        Err(error) => {
            Err(format!("expected authorisation denial for {METHOD}, got {error}").into())
        }
        Ok(_) => Err(format!("{METHOD} unexpectedly succeeded as read-only").into()),
    }
}

/// Reads the alert service's schema. Only 27.0.0-RC.1 advertises options on this read.
async fn method_describe(suite: &Suite) -> TestResult {
    const METHOD: &str = "alert.list_categories";
    let describe = |client: &Client| client.call("core.get_methods", ["alert"]).send();
    let pinned = suite.typed(describe(&suite.admin)).await?;
    let entry = pinned.get(METHOD).ok_or("alert.list_categories missing")?;
    if suite.target.name == "tn27" {
        let current = suite
            .target
            .fingerprint_client(suite.admin_key.clone())
            .api_version(ApiVersion::current())
            .connect()
            .await?;
        require(
            pinned == describe(&current).await?,
            "alert descriptions differ between endpoints",
        )?;
        require(
            entry
                .pointer("/accepts/0/properties/include_hidden_classes/type")
                .and_then(Value::as_str)
                == Some("boolean"),
            "missing advertised include_hidden_classes option",
        )?;
        let options = [json!({"include_hidden_classes": false})];
        require(
            matches!(suite.admin.call(METHOD, &options).send().await,
            Err(Error::InvalidArguments(ref api)) if api.code() == Some(-32602) && api.errname() == Some("EINVAL")),
            "pinned endpoint did not reject the extra argument",
        )?;
        require(
            current.call(METHOD, options).send().await?.is_array(),
            "current endpoint did not return categories",
        )?;
        current.close().await;
    }
    Ok(())
}

async fn method_unavailable_preserves_wire_code(suite: &Suite) -> TestResult {
    let newer_method_code = if suite.target.name == "tn27" {
        -32001
    } else {
        -32601
    };
    for (method, params, expected) in [
        (
            "zfs.resource.snapshot.query",
            json!([{"paths": ["tank"], "recursive": true}]),
            newer_method_code,
        ),
        ("no.such_method", json!([]), -32601),
    ] {
        match suite.admin.call(method, params).send().await {
            Err(Error::MethodUnavailable {
                method: actual,
                code,
            }) if actual == method && code == expected => (),
            Err(error) => {
                return Err(format!(
                    "expected {method} unavailable with code {expected}, got {error}"
                )
                .into());
            }
            Ok(_) => return Err(format!("{method} unexpectedly succeeded").into()),
        }
    }
    Ok(())
}

async fn api_version_not_served_lists_available_versions(suite: &Suite) -> TestResult {
    let error = connection_error(
        suite
            .target
            .fingerprint_client(suite.admin_key.clone())
            .api_version(ApiVersion::exact(UNSERVED_API_VERSION)?),
    )
    .await?;
    require(
        matches!(&error, Error::ApiVersionNotServed { requested, served: Some(served) }
        if requested == UNSERVED_API_VERSION
            && served.iter().any(|version| version == ApiVersion::PINNED)
            && !served.iter().any(|version| version == UNSERVED_API_VERSION)),
        format!(
            "expected an unserved {UNSERVED_API_VERSION} with {} listed, got {error:?}",
            ApiVersion::PINNED
        ),
    )
}

async fn keepalive_holds_idle_connection(suite: &Suite) -> TestResult {
    let _connection = suite.read_only_calls.lock().await;
    let control = async {
        // 27.0's silent socket stays open beyond this case's idle window.
        if suite.target.name == "tn2510" {
            suite
                .with_key("silent-control", None, async |_id, key| {
                    time::timeout(Duration::from_secs(75), silent_control(suite, key)).await?
                })
                .await?;
        }
        Ok(())
    };
    let kept_alive = async {
        ping(&suite.read_only).await?;
        // This boot event stays quiet on a running VM. The subscription belongs
        // to the original socket, while session() and calls can reconnect.
        let mut ready = suite.read_only.subscribe("system.ready").await?;
        tokio::select! {
            biased;
            delivery = ready.next() => {
                Err(format!("system.ready subscription did not stay idle: {delivery:?}").into())
            }
            result = async {
                time::sleep(Duration::from_secs(65)).await;
                suite.read_only.session().await?;
                ping(&suite.read_only).await
            } => result,
        }
    };
    let (control, kept_alive) = tokio::join!(control, kept_alive);
    control.and(kept_alive)
}

struct Runner {
    runtime: Runtime,
    suite: Suite,
    remaining: AtomicUsize,
    // Serialize live cases in-process when recording through the shared admin proxy.
    record_lock: Option<std::sync::Mutex<()>>,
}

fn run_case(test: impl AsyncFnOnce(&Suite) -> TestResult) -> Result<(), String> {
    static RUNNER: OnceLock<Result<Runner, String>> = OnceLock::new();
    let runner = RUNNER
        .get_or_init(|| {
            let runtime = Runtime::new().map_err(|error| error.to_string())?;
            let suite = runtime
                .block_on(Suite::start())
                .map_err(|error| error.to_string())?;
            let record_lock = suite.proxy.is_some().then(|| std::sync::Mutex::new(()));
            let filter = env::var("LIVE_RECORD").unwrap_or_default();
            let selected = CASES.iter().filter(|name| name.contains(&filter)).count();
            Ok(Runner {
                runtime,
                suite,
                remaining: AtomicUsize::new(selected),
                record_lock,
            })
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let serial = runner.record_lock.as_ref().map(|lock| {
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    let result = runner.runtime.block_on(test(&runner.suite));
    let finish = if runner.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
        runner.runtime.block_on(runner.suite.finish())
    } else {
        Ok(())
    };
    drop(serial);
    match (result, finish) {
        (Err(failure), Err(finish)) => {
            Err(format!("{}: {failure}; {finish}", runner.suite.target.name))
        }
        (Err(error), Ok(())) | (Ok(()), Err(error)) => {
            Err(format!("{}: {error}", runner.suite.target.name))
        }
        (Ok(()), Ok(())) => Ok(()),
    }
}

// The last selected wrapper checks cleanliness even after a failed case.
macro_rules! live_tests {
    ($($case:ident),+ $(,)?) => {
        const CASES: &[&str] = &[$(concat!("vm::", stringify!($case))),+];
        mod vm {
            $(
                #[test]
                #[ignore = "needs a TrueNAS VM; run with just live"]
                fn $case() -> Result<(), String> {
                    super::run_case(super::$case)
                }
            )+
        }
    };
}

live_tests!(
    alert_list,
    app_list,
    dataset_create,
    dataset_update_delete,
    dataset_list,
    disk_list,
    job_list_show,
    update_status,
    service_lifecycle,
    smb_share_lifecycle,
    nfs_share_lifecycle,
    snapshot_lifecycle,
    snapshot_delete_rollback,
    pool_list,
    pool_scrub,
    pool_filters_and_sorts,
    system_info,
    bulk_ping_job_reaches_success,
    follow_another_connections_job,
    scratch_key_created_event,
    login_session_and_raw_ping,
    wrong_key_is_rejected,
    revoked_key_is_rejected,
    expired_key_reports_expired,
    read_only_denial_names_method,
    method_describe,
    method_unavailable_preserves_wire_code,
    api_version_not_served_lists_available_versions,
    keepalive_holds_idle_connection,
    notify_unsubscribed_frame,
    versions_http_response,
    unserved_version_upgrade_returns_404,
    logged_out_call_error,
    absent_service_methods,
    empty_service_query,
);
