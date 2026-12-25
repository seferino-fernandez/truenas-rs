//! An async client for the `TrueNAS` API, with typed methods for everyday
//! storage administration and raw calls for other methods.
//!
//! # Quick start
//!
//! Build a client with the `TrueNAS` address, the key's username and the key.
//! [`ClientBuilder::connect`] opens a connection and logs in before returning.
//!
//! ```no_run
//! use truenas_core::Client;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let key = std::env::var("TRUENAS_API_KEY")?;
//!     let client = Client::builder("https://nas.example", "admin", key)
//!         .connect()
//!         .await?;
//!     let info = client.system().info().await?;
//!     println!("{}", info.version);
//!     client.close().await;
//!     Ok(())
//! }
//! ```
//!
//! # Reads return, changes are sent
//!
//! Await a read directly or end a [`query::Query`] with
//! [`all()`](query::Query::all), [`first()`](query::Query::first) or
//! [`count()`](query::Query::count). A change returns a [`Call`] or a [`JobCall`].
//! A [`Call`] exposes its [method class](Call::class) and
//! [preview](Call::preview) before [`send()`](Call::send) consumes it.
//!
//! The call previewed is the call sent. A preview describes the state as of
//! the time it is taken. The client sends the call without rechecking that state.
//!
//! ```no_run
//! # use truenas_core::{Client, NewDataset};
//! # async fn create_scratch(client: &Client) -> truenas_core::Result<()> {
//! let create = client.datasets().create(NewDataset::new("tank/scratch"));
//! println!("{}", create.preview().await?);
//! create.send().await?;
//! # Ok(()) }
//! ```
//!
//! # Any other method
//!
//! Use [`Client::call`] for a raw call and [`Client::job`] for a raw job.
//! Supply positional arguments that serialize as a JSON array, or `()` for
//! no arguments. Use [`Call::decode`] to decode a JSON result into your own type
//! and [`Call::raw`] to keep the entire JSON result of a typed call.
//!
//! ```no_run
//! # use truenas_core::{Client, NewDataset};
//! # async fn raw_calls(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//! let version = client.call("system.version", ()).decode::<String>().send().await?;
//! let users = client.call("user.query", json!([[["builtin", "=", false]]])).send().await?;
//! println!("TrueNAS {version}: {users}");
//!
//! let ping = client.job("core.bulk", json!(["core.ping", [[]]]));
//! println!("{}", ping.preview().await?);
//! println!("{}", ping.run().await?);
//!
//! let create = client.datasets().create(NewDataset::new("tank/scratch-raw")).raw();
//! println!("{}", create.preview().await?);
//! let created = create.send().await?;
//! println!("{created}");
//! # Ok(()) }
//! ```
//!
//! # Typed areas
//!
//! | Area | Reach it with | `TrueNAS` methods |
//! | --- | --- | --- |
//! | System | [`Client::system`] | `system.info` |
//! | Alerts | [`Client::alerts`] | `alert.list` |
//! | Disks | [`Client::disks`] | `disk.query` |
//! | Apps | [`Client::apps`] | `app.query` |
//! | Updates | [`Client::updates`] | `update.status` |
//! | Pools | [`Client::pools`] | `pool.query`, `pool.scrub.scrub` |
//! | Services | [`Client::services`] | `service.query`, `service.start`, `service.stop`, `service.restart`, `service.update` |
//! | Datasets | [`Client::datasets`] | `pool.dataset.query`, `pool.dataset.create`, `pool.dataset.update`, `pool.dataset.delete` |
//! | Snapshots | [`Client::snapshots`] | `pool.snapshot.query`, `pool.snapshot.create`, `pool.snapshot.delete`, `pool.snapshot.rollback` |
//! | SMB shares | [`Client::smb_shares`] | `sharing.smb.query`, `sharing.smb.create`, `sharing.smb.update`, `sharing.smb.delete` |
//! | NFS shares | [`Client::nfs_shares`] | `sharing.nfs.query`, `sharing.nfs.create`, `sharing.nfs.update`, `sharing.nfs.delete` |
//! | Jobs | [`Client::jobs`] | `core.get_jobs`, `core.job_abort` |
//!
//! Search these docs by a `TrueNAS` method name such as `pool.dataset.delete`.
//!
//! # Jobs
//!
//! [`JobCall::start`] returns a [`JobHandle`] as soon as the job can be followed.
//! [`JobCall::run`] starts the job and waits for its result. [`JobHandle::progress`]
//! delivers the latest report, so a slow reader can skip intermediate reports.
//! [`JobHandle::wait`] returns the outcome and has no deadline of its own.
//! Wrap it in `tokio::time::timeout` to stop waiting while the job keeps running.
//!
//! [`JobHandle::abort`] builds a call. Sending it requests an abort.
//! Abort is not an undo. An `ABORTED` state does not prove that the work
//! stopped or was rolled back. A pool scrub cannot be aborted. To stop it,
//! use the scrub's [stop action](ScrubAction::Stop).
//!
//! [`Jobs::follow`] attaches to a job by ID. Once the connection that started
//! a job is gone, only a full-admin key can find, follow or abort it again.
//! A job that sends no events cannot be followed.
//!
//! ```no_run
//! # use truenas_core::{Client, JobId, ScrubAction};
//! # async fn start_scrub(client: &Client) -> truenas_core::Result<()> {
//! let scrub = client.pools().scrub("tank", ScrubAction::Start);
//! println!("{}", scrub.preview().await?);
//! let mut job = scrub.start().await?;
//! println!("{}", job.abort().preview().await?);
//! while let Some(report) = job.progress().await {
//!     let report = report?;
//!     println!("{:?} {:?}", report.state, report.percent);
//! }
//! job.wait().await?;
//! # Ok(()) }
//! # async fn follow_job(client: &Client, id: JobId) -> truenas_core::Result<()> {
//! let mut job = client.jobs().follow(id).await?;
//! match tokio::time::timeout(std::time::Duration::from_secs(30), job.wait()).await {
//!     Ok(result) => { result?; }
//!     Err(_) => println!("Stopped waiting for job {}", job.id()),
//! }
//! # Ok(()) }
//! ```
//!
//! # Events
//!
//! [`Client::subscribe`] sends the name as written. The client has no list of
//! valid names. `TrueNAS` accepts a mistyped name from a full-admin key and
//! delivers nothing. For any other key it refuses the name as not authorised.
//! Subscribe first, then query the state. If [`Delivery::Missed`] arrives,
//! read the state again. An error is always the last item in the stream.
//! A lost connection ends subscriptions and job follows. Reconnect and
//! subscribe or follow again explicitly.
//!
//! ```no_run
//! # use truenas_core::{Client, Delivery};
//! # async fn watch_pools(client: &Client) -> truenas_core::Result<()> {
//! let mut events = client.subscribe("pool.query").await?;
//! let pools = client.pools().query().all().await?;
//! println!("{} pools at subscription", pools.len());
//! while let Some(delivery) = events.next().await {
//!     match delivery {
//!         Ok(Delivery::Event(event)) => println!("{:?} {}", event.kind, event.collection),
//!         Ok(Delivery::Missed(count)) => {
//!             let pools = client.pools().query().all().await?;
//!             println!("Missed {count} events. Read {} pools again.", pools.len());
//!         }
//!         Err(error) => return Err(error),
//!         Ok(_) => {}
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! # Errors
//!
//! Every operation that contacts `TrueNAS` returns [`Error`]. The checked filters and
//! sorts return a [`QueryError`](query::QueryError), which `?` converts into one, and
//! [`Trust::ca_file`] returns the I/O error. [`Error::outcome_unknown`] tells
//! whether a failed change may still have taken effect, and [`Error::retry_after`]
//! gives a delay when a retry is advised. [`Error::report`] collects the details for
//! display or logs.
//!
//! # Access policy
//!
//! An application that sends calls on someone's behalf can check each one with an
//! [`access::Policy`]. It refuses calls above a [`MethodClass`] and asks for
//! confirmation before destructive ones.
//!
//! # Supported releases
//!
//! `TrueNAS` 25.10.8 is the supported floor. `TrueNAS` 27.0.0-RC.1 is tested.
//! Release candidates and nightlies are outside the support promise.
//! The pinned API version is `v25.10.5` on both releases. See
//! [COMPATIBILITY.md](https://github.com/seferino-fernandez/truenas-rs/blob/main/COMPATIBILITY.md)
//! for the release policy and [`ApiVersion`] for how to request another version.
//!
//! # What you need
//!
//! - A Tokio runtime. Public signatures use no Tokio types.
//! - An API key and the name of its user. Connections require TLS.
//! - Cargo features are off by default. Enable `schema` for
//!   `schemars::JsonSchema` on public models.
//!
//! # Logging
//!
//! Keep the `tungstenite` log target below `TRACE`. At `TRACE` it prints
//! every frame in hex, including the login frame with your API key.
//! The transport emits those logs directly.

#![deny(clippy::exhaustive_enums, clippy::exhaustive_structs)]

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

pub mod access;
mod api_version;
/// Positional JSON-RPC calls.
pub mod call;
mod connection;
pub mod datasets;
pub mod snapshots;
pub use datasets::{Dataset, Datasets, DeleteDataset, NewDataset, ShareType, UpdateDataset};
pub use snapshots::{NewSnapshot, Snapshot, Snapshots};
pub mod alerts;
pub use alerts::{Alert, Alerts};
pub mod apps;
pub use apps::{App, AppState, Apps};
pub mod disks;
pub use disks::{Disk, Disks};
pub mod updates;
pub use updates::{UpdateCode, UpdateStatus, Updates};
pub mod event;
pub use event::{Delivery, Event, EventKind, Subscription};
pub mod jobs;
pub use jobs::{Job, JobCall, JobHandle, JobProgress, JobRowProgress, JobState, Jobs};
mod ids;
pub use ids::{JobId, NfsShareId, SmbShareId};
mod method_class;
pub mod pools;
pub mod query;
pub use pools::{Pool, PoolScan, Pools, ScrubAction};
pub mod nfs_shares;
pub mod services;
mod shares;
pub use nfs_shares::{NewNfsShare, NfsShare, NfsShares, UpdateNfsShare};
pub mod smb_shares;
pub use services::{Service, Services, UpdateService};
pub use smb_shares::{NewSmbShare, SmbShare, SmbShares, UpdateSmbShare};
mod session;
pub mod system;
pub mod wire;
pub use system::{System, SystemInfo};
pub use wire::{Property, Timestamp};
mod trust;
mod versions;
mod ws_client;

pub use api_version::ApiVersion;
pub use call::{Call, Preview};
pub use method_class::MethodClass;
pub use session::Session;
pub use trust::{Fingerprint, Trust};
pub use ws_client::{BaseUrl, Client, ClientBuilder, Config};

/// Error types.
pub mod error;
/// Secret-string wrapper that redacts in `Debug`.
pub mod secret;

pub use error::{
    ApiError, ArgumentError, Error, ErrorKind, ErrorReport, Interruption, LoginFailure, Resource,
    ResourceId,
};
pub use secret::{ExposeSecret, SecretString};

/// Crate `Result` alias.
pub type Result<T> = std::result::Result<T, Error>;
