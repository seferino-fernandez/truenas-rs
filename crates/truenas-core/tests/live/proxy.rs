//! Loopback TLS/WebSocket recording proxy for capturing `Suite::typed` wire traffic.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    ops::ControlFlow,
    sync::{Arc, Mutex as StdMutex, PoisonError},
};

use futures_util::{SinkExt as _, StreamExt as _};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::server::{Callback, ErrorResponse, Request, Response},
    },
};

use super::TestResult;

const CONTROL_METHODS: &[&str] = &["auth.login_ex", "core.subscribe", "core.unsubscribe"];

/// Builds a `rustls` client connector trusting the supplied root certificates.
pub(super) fn tls_connector(roots: RootCertStore) -> TestResult<TlsConnector> {
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Upstream TLS/WebSocket target forwarded to by [`RecordingProxy`].
#[derive(Clone)]
pub(super) struct Upstream {
    address: SocketAddr,
    server_name: ServerName<'static>,
    connector: TlsConnector,
}

impl Upstream {
    pub(super) fn new(
        address: SocketAddr,
        server_name: ServerName<'static>,
        connector: TlsConnector,
    ) -> Self {
        Self {
            address,
            server_name,
            connector,
        }
    }

    fn ws_url(&self, path: &str) -> String {
        if let ServerName::DnsName(name) = &self.server_name {
            format!("wss://{}:{}{path}", name.as_ref(), self.address.port())
        } else {
            format!("wss://{}{path}", self.address)
        }
    }
}

/// Loopback TLS/WebSocket proxy that forwards traffic transparently and records
/// JSON-RPC replies and `core.get_jobs` events during scoped capture windows.
pub(super) struct RecordingProxy {
    address: SocketAddr,
    ca_pem: Vec<u8>,
    recorder: Arc<Recorder>,
    task: JoinHandle<()>,
}

impl RecordingProxy {
    pub(super) async fn start(upstream: Upstream) -> TestResult<Self> {
        let tls = truenas_fake::loopback_tls()?;
        let acceptor = TlsAcceptor::from(Arc::new(tls.server_config));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let recorder = Arc::new(Recorder::default());
        let task = tokio::spawn(accept_loop(
            listener,
            acceptor,
            upstream,
            Arc::clone(&recorder),
        ));
        Ok(Self {
            address,
            ca_pem: tls.ca_pem,
            recorder,
            task,
        })
    }

    pub(super) fn base_url(&self) -> String {
        format!("wss://{}", self.address)
    }

    pub(super) fn ca_pem(&self) -> &[u8] {
        &self.ca_pem
    }

    pub(super) fn shutdown(&self) {
        self.task.abort();
    }

    /// Runs `operation` inside an exclusive wire-observation window and returns
    /// its result together with the correlated `(method, value)` captures.
    pub(super) async fn capture<F: Future>(
        &self,
        operation: F,
    ) -> TestResult<(F::Output, Vec<(String, Value)>)> {
        let mut guard = self.recorder.open()?;
        let output = operation.await;
        let captured = guard.finish();
        Ok((output, captured))
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Window {
    pending: HashMap<u64, String>,
    replies: Vec<(String, Value)>,
    job_events: Vec<Value>,
}

impl Window {
    fn finish(self) -> Vec<(String, Value)> {
        let Self {
            replies,
            job_events,
            ..
        } = self;
        replies
            .into_iter()
            .map(|(method, result)| {
                if let Some(job_id) = result.as_u64() {
                    let matching: Vec<Value> = job_events
                        .iter()
                        .filter(|frame| {
                            frame.pointer("/params/id").and_then(Value::as_u64) == Some(job_id)
                                && frame
                                    .pointer("/params/fields/method")
                                    .and_then(Value::as_str)
                                    == Some(method.as_str())
                        })
                        .cloned()
                        .collect();
                    if !matching.is_empty() {
                        return (method, Value::Array(matching));
                    }
                }
                (method, result)
            })
            .collect()
    }
}

#[derive(Default)]
struct Recorder {
    active: StdMutex<Option<Window>>,
}

impl Recorder {
    fn open(&self) -> TestResult<WindowGuard<'_>> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if active.is_some() {
            return Err("recording window already active".into());
        }
        *active = Some(Window::default());
        Ok(WindowGuard {
            recorder: self,
            finished: false,
        })
    }

    fn take(&self) -> Option<Window> {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn observe_client_text(&self, text: &str) {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(window) = active.as_mut() else {
            return;
        };
        let Ok(frame) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let Some(id) = frame.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            return;
        };
        // Never retain control methods or `auth.login_ex` payloads.
        if CONTROL_METHODS.contains(&method) {
            return;
        }
        window.pending.insert(id, method.to_owned());
    }

    fn observe_server_text(&self, text: &str) {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(window) = active.as_mut() else {
            return;
        };
        let Ok(mut frame) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if let Some(id) = frame.get("id").and_then(Value::as_u64) {
            if let Some(method) = window.pending.remove(&id)
                && let Some(result) = frame.get_mut("result")
            {
                window.replies.push((method, result.take()));
            }
            return;
        }
        if frame.get("method").and_then(Value::as_str) == Some("collection_update")
            && frame.pointer("/params/collection").and_then(Value::as_str) == Some("core.get_jobs")
        {
            window.job_events.push(frame);
        }
    }
}

struct WindowGuard<'a> {
    recorder: &'a Recorder,
    finished: bool,
}

impl WindowGuard<'_> {
    fn finish(&mut self) -> Vec<(String, Value)> {
        self.finished = true;
        self.recorder.take().map_or_default(Window::finish)
    }
}

impl Drop for WindowGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _discarded = self.recorder.take();
        }
    }
}

async fn accept_loop(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    upstream: Upstream,
    recorder: Arc<Recorder>,
) {
    while let Ok((tcp, _)) = listener.accept().await {
        let acceptor = acceptor.clone();
        let upstream = upstream.clone();
        let recorder = Arc::clone(&recorder);
        tokio::spawn(async move {
            if let Err(_connection_error) =
                bridge_connection(tcp, acceptor, upstream, recorder).await
            {}
        });
    }
}

struct CapturePath<'a>(&'a mut String);

impl Callback for CapturePath<'_> {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        if let Some(target) = request.uri().path_and_query() {
            target.as_str().clone_into(self.0);
        }
        Ok(response)
    }
}

async fn bridge_connection(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    upstream: Upstream,
    recorder: Arc<Recorder>,
) -> TestResult {
    let client_tls = acceptor.accept(tcp).await?;
    let mut path = String::from("/");
    let client_ws = tokio_tungstenite::accept_hdr_async(client_tls, CapturePath(&mut path)).await?;
    let upstream_tcp = TcpStream::connect(upstream.address).await?;
    let upstream_tls = upstream
        .connector
        .connect(upstream.server_name.clone(), upstream_tcp)
        .await?;
    let (upstream_ws, _response) =
        tokio_tungstenite::client_async(upstream.ws_url(&path), upstream_tls).await?;
    forward_frames(client_ws, upstream_ws, &recorder).await;
    Ok(())
}

async fn forward_frames<C, U>(
    client_ws: WebSocketStream<C>,
    upstream_ws: WebSocketStream<U>,
    recorder: &Recorder,
) where
    C: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    let (mut client_tx, mut client_rx) = client_ws.split();
    let (mut upstream_tx, mut upstream_rx) = upstream_ws.split();
    let mut client_closed = false;
    let mut upstream_closed = false;
    loop {
        let flow = tokio::select! {
            message = client_rx.next(), if !client_closed => {
                forward_one(message, &mut upstream_tx, &mut client_closed, |text| {
                    recorder.observe_client_text(text);
                })
                .await
            }
            message = upstream_rx.next(), if !upstream_closed => {
                forward_one(message, &mut client_tx, &mut upstream_closed, |text| {
                    recorder.observe_server_text(text);
                })
                .await
            }
        };
        if flow.is_break() || (client_closed && upstream_closed) {
            break;
        }
    }
}

async fn forward_one<S>(
    next: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    sink: &mut S,
    closed: &mut bool,
    observe: impl FnOnce(&str),
) -> ControlFlow<()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    let Some(Ok(message)) = next else {
        return ControlFlow::Break(());
    };
    if let Message::Text(ref text) = message {
        observe(text);
    }
    if matches!(message, Message::Close(_)) {
        *closed = true;
    }
    if sink.send(message).await.is_err() {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}
