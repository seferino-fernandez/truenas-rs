use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use futures_util::{
    Sink, SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, value::RawValue};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout_at};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{
    Bytes, Error as WebSocketError, Message,
    protocol::{CloseFrame, frame::coding::CloseCode},
};

use crate::{
    Error, Interruption, LoginFailure, Result, Session, call::decode_json, secret::SecretScrubber,
};

#[cfg(test)]
pub(crate) mod test_support {
    use std::fmt::Write as _;
    use std::future::Future;
    use std::sync::{Arc, LazyLock, Mutex};
    use tracing::{
        Dispatch, Event, Id, Level, Metadata, Subscriber,
        field::{Field, Visit},
        span::{Attributes, Record},
    };

    #[derive(Clone, Default)]
    pub(super) struct ConnectionEvents(Arc<Mutex<Vec<(Level, String)>>>);

    /// Never receives an event. With a single subscriber registered, `tracing` decides
    /// whether a log statement is wanted by asking the thread that reaches it first. A
    /// parallel test without a subscriber then turns that statement off for every test.
    /// With a second one registered it asks them all.
    static SECOND_SUBSCRIBER: LazyLock<Dispatch> =
        LazyLock::new(|| Dispatch::new(ConnectionEvents::default()));

    impl ConnectionEvents {
        /// Records the connection events `scenario` logs on this thread.
        pub(super) fn record(&self, scenario: impl FnOnce()) {
            LazyLock::force(&SECOND_SUBSCRIBER);
            tracing::subscriber::with_default(self.clone(), scenario);
        }

        pub(super) fn warning_count(&self) -> usize {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|(level, _)| *level == Level::WARN)
                .count()
        }
    }

    struct Fields(String);

    impl Visit for Fields {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                write!(self.0, "{value:?}").unwrap();
            } else {
                write!(self.0, " {}={value:?}", field.name()).unwrap();
            }
        }
    }

    impl Subscriber for ConnectionEvents {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            matches!(
                metadata.target(),
                "truenas_core::connection"
                    | "truenas_core::connection::subscriptions"
                    | "truenas_core::ws_client::reconnect"
            )
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0
                .lock()
                .unwrap()
                .push((*event.metadata().level(), fields.0));
        }
    }

    /// Runs `scenario` on a paused runtime and returns the connection events it logged,
    /// each with its fields after the message as ` name=value`.
    pub(crate) fn connection_events(scenario: impl Future<Output = ()>) -> Vec<(Level, String)> {
        let events = ConnectionEvents::default();
        events.record(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
                .block_on(scenario);
        });
        events.0.lock().unwrap().clone()
    }

    pub(crate) fn assert_connection_events(
        scenario: impl Future<Output = ()>,
        expected: &[(Level, &str)],
    ) {
        let events = connection_events(scenario);
        let actual: Vec<_> = events
            .iter()
            .map(|(level, message)| (*level, message.as_str()))
            .collect();
        assert_eq!(actual, expected);
    }
}

mod jobs;
use crate::jobs::COLLECTION;
use jobs::Jobs;
pub(crate) use jobs::{JobInterest, JobRequest};
mod subscriptions;
use subscriptions::{Listener, ListenerKind, Operation, Subscriptions};

type Reply<T> = oneshot::Sender<Result<T>>;

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_IN_FLIGHT: usize = 20;
const IDLE_BEFORE_PING: Duration = Duration::from_secs(30);
const PING_GRACE: Duration = Duration::from_secs(10);

enum Rpc {
    Login(Reply<Value>),
    Call(String, Reply<Box<RawValue>>),
    Subscribe(String),
    Unsubscribe(String),
}

impl Rpc {
    fn method(&self) -> &str {
        match self {
            Self::Login(_) => "auth.login_ex",
            Self::Subscribe(_) => "core.subscribe",
            Self::Unsubscribe(_) => "core.unsubscribe",
            Self::Call(method, _) => method,
        }
    }

    fn closed(&self) -> bool {
        match self {
            Self::Call(_, reply) => reply.is_closed(),
            Self::Login(reply) => reply.is_closed(),
            Self::Subscribe(_) | Self::Unsubscribe(_) => false,
        }
    }
}

enum Submission {
    Rpc(Rpc),
    Job(JobRequest, Reply<crate::jobs::Tracking>),
}

enum RequestKind {
    Rpc(Rpc),
    Job(jobs::Tag),
}

struct PendingCall {
    kind: RequestKind,
    deadline: Option<Instant>,
}

impl PendingCall {
    fn expired(&self, jobs: &mut Jobs) -> bool {
        match &self.kind {
            RequestKind::Rpc(rpc) => {
                rpc.closed() || self.deadline.is_some_and(|end| Instant::now() >= end)
            }
            RequestKind::Job(tag) => jobs.expired(*tag),
        }
    }
}

enum Command {
    Request(Submission, Value, Option<Instant>),
    Subscribe(String, Listener),
    Release(String),
    PruneJobs,
    Close,
}

enum Status {
    Open,
    Closing,
    Closed,
    Lost,
    LoginFailed(LoginFailure),
    ClosedBeforeLogin(Error),
}

#[derive(Clone)]
pub(crate) struct Connection {
    commands: mpsc::UnboundedSender<Command>,
    status: watch::Receiver<Status>,
}

impl Connection {
    pub(crate) fn start<S: AsyncRead + AsyncWrite + Send + Unpin + 'static>(
        socket: WebSocketStream<S>,
        api_key: SecretScrubber,
        last_id: Arc<Mutex<u64>>,
    ) -> Self {
        let (commands, inbox) = mpsc::unbounded_channel();
        let (status_tx, status) = watch::channel(Status::Open);
        tokio::spawn(run(socket, inbox, status_tx, api_key, last_id));
        Self { commands, status }
    }

    pub(crate) fn ensure_open(&self) -> Result<()> {
        match &*self.status.borrow() {
            Status::Open if self.commands.is_closed() => Err(Error::ConnectionLost { job: None }),
            Status::Open => Ok(()),
            Status::Closing | Status::Closed => Err(Error::ClientClosed),
            Status::Lost => Err(Error::ConnectionLost { job: None }),
            Status::LoginFailed(failure) => Err(Error::LoginFailed(failure.clone())),
            Status::ClosedBeforeLogin(error) => Err(error.clone()),
        }
    }

    fn disconnected(&self) -> Error {
        self.ensure_open()
            .err()
            .unwrap_or(Error::ConnectionLost { job: None })
    }

    pub(crate) async fn login(&self, params: Value) -> Result<Session> {
        let result = self
            .submit(
                |reply| Submission::Rpc(Rpc::Login(reply)),
                params,
                Instant::now().checked_add(Duration::from_secs(20)),
            )
            .await?;
        Session::from_login(&result)
    }

    pub(crate) async fn request(
        &self,
        method: String,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<Box<RawValue>> {
        self.submit(
            |reply| Submission::Rpc(Rpc::Call(method, reply)),
            params,
            deadline,
        )
        .await
    }

    pub(crate) async fn track_job(
        &self,
        mut request: JobRequest,
        params: Value,
        translate: Option<crate::call::ErrorTranslator>,
        deadline: Option<Instant>,
    ) -> Result<(crate::jobs::Tracking, JobInterest)> {
        self.listen(COLLECTION.to_owned(), ListenerKind::Internal, deadline)
            .await?;
        if let Some(translate) = translate {
            request.with_error_translation(translate);
        }
        let interest = JobInterest(self.commands.clone());
        let tracking = self
            .submit(|reply| Submission::Job(request, reply), params, deadline)
            .await?;
        Ok((tracking, interest))
    }

    async fn submit<T>(
        &self,
        kind: impl FnOnce(Reply<T>) -> Submission,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<T> {
        self.ensure_open()?;
        let (reply, receive) = oneshot::channel();
        let kind = kind(reply);
        let timed_out = if matches!(kind, Submission::Rpc(Rpc::Login(_))) {
            Error::LoginTimeout
        } else {
            Error::CallTimedOut
        };
        self.commands
            .send(Command::Request(kind, params, deadline))
            .map_err(|_closed| self.disconnected())?;
        let response = match deadline {
            Some(end) => match timeout_at(end, receive).await {
                Ok(response) => response,
                Err(_elapsed) => return Err(timed_out),
            },
            None => receive.await,
        };
        response.unwrap_or_else(|_closed| {
            if deadline.is_some_and(|end| Instant::now() >= end) {
                Err(timed_out)
            } else {
                Err(self.disconnected())
            }
        })
    }

    pub(crate) async fn subscribe(
        &self,
        name: String,
        deadline: Option<Instant>,
    ) -> Result<crate::Subscription> {
        self.ensure_open()?;
        let commands = self.commands.clone();
        let release = name.clone();
        let (publisher, stream) = crate::event::Publisher::new(move || {
            let _connection_gone = commands.send(Command::Release(release.clone()));
        });
        self.listen(name, ListenerKind::Reader(publisher), deadline)
            .await?;
        Ok(stream)
    }

    async fn listen(
        &self,
        name: String,
        kind: ListenerKind,
        deadline: Option<Instant>,
    ) -> Result<()> {
        let (ready, receive) = oneshot::channel();
        self.commands
            .send(Command::Subscribe(name, Listener::new(kind, ready)))
            .map_err(|_closed| self.disconnected())?;
        let ack = match deadline {
            Some(end) => timeout_at(end, receive)
                .await
                .map_err(|_elapsed| Error::CallTimedOut)?,
            None => receive.await,
        };
        ack.map_err(|_closed| self.disconnected())?
    }

    pub(crate) async fn close(&self) {
        let mut status = self.status.clone();
        let _already_closed = self.commands.send(Command::Close);
        let _terminal_status = status
            .wait_for(|s| {
                matches!(
                    s,
                    Status::Closed
                        | Status::Lost
                        | Status::LoginFailed(_)
                        | Status::ClosedBeforeLogin(_)
                )
            })
            .await;
    }
}

#[derive(Default)]
struct Requests {
    pending: HashMap<u64, PendingCall>,
    queued: VecDeque<(u64, PendingCall, String)>,
    last_id: Arc<Mutex<u64>>,
}

#[derive(Default)]
struct Driver {
    requests: Requests,
    jobs: Jobs,
    subscriptions: Subscriptions,
    logged_in: bool,
}

impl Driver {
    /// Returns false if there are no unused request IDs left.
    fn enqueue(
        &mut self,
        submission: Submission,
        params: &Value,
        deadline: Option<Instant>,
    ) -> bool {
        let (method, closed) = match &submission {
            Submission::Rpc(rpc) => (rpc.method(), rpc.closed()),
            Submission::Job(request, reply) => (request.method(), reply.is_closed()),
        };
        if closed || deadline.is_some_and(|end| Instant::now() >= end) {
            return true;
        }
        let mut last_id = self
            .requests
            .last_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(id) = last_id.checked_add(1) else {
            return false;
        };
        // The parameters print themselves. Putting them in a `json!` object would copy them.
        let method = Value::from(method);
        let frame = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":{method},"params":{params}}}"#);
        if frame.len() > MAX_REQUEST_BYTES {
            drop(last_id);
            match submission {
                Submission::Rpc(Rpc::Call(_, reply)) => {
                    let _caller_gone = reply.send(Err(Error::RequestTooLarge));
                }
                Submission::Rpc(Rpc::Login(reply)) => {
                    let _caller_gone = reply.send(Err(Error::RequestTooLarge));
                }
                Submission::Job(_, reply) => {
                    let _caller_gone = reply.send(Err(Error::RequestTooLarge));
                }
                Submission::Rpc(Rpc::Subscribe(name)) => {
                    self.subscriptions
                        .subscribed(&name, Err(Error::RequestTooLarge));
                }
                // We cannot retire the server-side handle on this connection.
                Submission::Rpc(Rpc::Unsubscribe(_)) => return false,
            }
        } else {
            *last_id = id;
            drop(last_id);
            let kind = match submission {
                Submission::Rpc(rpc) => RequestKind::Rpc(rpc),
                Submission::Job(request, reply) => {
                    RequestKind::Job(self.jobs.register(id, request, reply, deadline))
                }
            };
            // Reuse vacant capacity when earlier callers have gone away.
            let queue = &mut self.requests.queued;
            if queue.len() == queue.capacity() {
                queue.retain(|(_, waiting, _)| !waiting.expired(&mut self.jobs));
            }
            queue.push_back((id, PendingCall { kind, deadline }, frame));
        }
        true
    }

    fn after_subscription(&mut self, op: Option<Operation>, action: ReplyAction) -> ReplyAction {
        if self.schedule(op) {
            action
        } else {
            ReplyAction::Lost
        }
    }

    fn subscribe(&mut self, name: String, listener: Listener) -> bool {
        let op = self.subscriptions.join(name, listener);
        self.schedule(op)
    }

    fn schedule(&mut self, op: Option<Operation>) -> bool {
        op.is_none_or(|op| {
            let (call, params) = op.request();
            self.enqueue(Submission::Rpc(call), &params, None)
        })
    }

    fn next_frame(&mut self) -> Option<Message> {
        // A caller timeout does not release a slot at the server.
        if self.requests.pending.len() == MAX_IN_FLIGHT {
            return None;
        }
        while let Some((id, call, request)) = self.requests.queued.pop_front() {
            // A sent subscribe must keep its slot until the ID arrives for cleanup.
            // An unsent one can disappear with its last waiting reader.
            if let RequestKind::Rpc(Rpc::Subscribe(name)) = &call.kind
                && !self.subscriptions.wanted(name)
            {
                continue;
            }
            // The server may have ended the feed after acknowledging this start.
            if let RequestKind::Job(tag) = call.kind
                && !self.subscriptions.active_internal(COLLECTION)
            {
                self.jobs.fail(
                    tag,
                    Error::SubscriptionEnded {
                        name: COLLECTION.to_owned(),
                    },
                );
            }
            if !call.expired(&mut self.jobs) {
                if let RequestKind::Job(tag) = call.kind {
                    self.jobs.sent(tag);
                }
                self.requests.pending.insert(id, call);
                return Some(Message::text(request));
            }
        }
        None
    }

    fn collection_update(&mut self, params: Value, api_key: &SecretScrubber) {
        if params.get("collection").and_then(Value::as_str) == Some(COLLECTION)
            && (self.subscriptions.active_internal(COLLECTION) || self.jobs.has_pending())
        {
            self.jobs.publish(&params, api_key);
        }
        self.subscriptions.publish(params);
    }

    /// Fails every sent call and job start, whose outcome is unknown once the client
    /// closes. Unsent calls, the login and job lookups end with the connection.
    fn interrupt_sent(&mut self) {
        let error = Error::CallInterrupted {
            reason: Interruption::ClientClosed,
        };
        for (_, call) in self.requests.pending.drain() {
            if let RequestKind::Rpc(Rpc::Call(_, reply)) = call.kind {
                let _caller_gone = reply.send(Err(error.clone()));
            }
        }
        self.jobs.interrupt_starts(&error);
    }

    fn end_subscription(&mut self, name: &str, redacted: &str) {
        self.subscriptions.ended(name, redacted);
        if name == COLLECTION {
            self.jobs.end_subscription(redacted);
        }
    }
}

enum PingState {
    Idle,
    Queued,
    AwaitingTraffic,
}

struct Keepalive {
    deadline: Instant,
    ping: PingState,
}

impl Keepalive {
    fn idle() -> Self {
        Self {
            deadline: Self::deadline_after(IDLE_BEFORE_PING),
            ping: PingState::Idle,
        }
    }

    fn deadline_after(delay: Duration) -> Instant {
        let now = Instant::now();
        now.checked_add(delay).unwrap_or(now)
    }

    /// Returns false when the peer has missed its deadline to send traffic.
    fn timer_elapsed(&mut self) -> bool {
        if !matches!(self.ping, PingState::Idle) {
            return false;
        }
        self.ping = PingState::Queued;
        self.deadline = Self::deadline_after(PING_GRACE);
        true
    }

    fn next_ping(&mut self) -> Option<Message> {
        if matches!(self.ping, PingState::Queued) {
            self.ping = PingState::AwaitingTraffic;
            Some(Message::Ping(Bytes::new()))
        } else {
            None
        }
    }
}

enum Shutdown {
    Close,
    Lost,
    SessionEnded,
    ClosedBeforeLogin(Error),
}

type SocketHalves<S> = (
    SplitSink<WebSocketStream<S>, Message>,
    SplitStream<WebSocketStream<S>>,
);

async fn run<S: AsyncRead + AsyncWrite + Unpin>(
    socket: WebSocketStream<S>,
    mut inbox: mpsc::UnboundedReceiver<Command>,
    status: watch::Sender<Status>,
    api_key: SecretScrubber,
    last_id: Arc<Mutex<u64>>,
) {
    let mut halves = socket.split();
    let mut driver = Driver {
        requests: Requests {
            last_id,
            ..Requests::default()
        },
        ..Driver::default()
    };
    match drive(&mut halves, &mut inbox, &mut driver, &status, &api_key).await {
        Shutdown::Close => {
            if matches!(*status.borrow(), Status::Closing) {
                driver.interrupt_sent();
            }
            drop(inbox);
            drop(driver);
            let (writer, reader) = halves;
            if let Ok(mut closing_socket) = writer.reunite(reader) {
                close_socket(&mut closing_socket).await;
            }
            if matches!(*status.borrow(), Status::Closing) {
                status.send_replace(Status::Closed);
            }
        }
        Shutdown::Lost => {
            tracing::info!("lost TrueNAS connection");
            status.send_replace(Status::Lost);
        }
        Shutdown::SessionEnded => {}
        Shutdown::ClosedBeforeLogin(error) => {
            tracing::info!("TrueNAS closed the connection before login");
            status.send_replace(Status::ClosedBeforeLogin(error));
        }
    }
}

async fn drive<S: AsyncRead + AsyncWrite + Unpin>(
    (writer, reader): &mut SocketHalves<S>,
    inbox: &mut mpsc::UnboundedReceiver<Command>,
    driver: &mut Driver,
    status: &watch::Sender<Status>,
    api_key: &SecretScrubber,
) -> Shutdown {
    let mut keepalive = Keepalive::idle();
    let mut needs_flush = false;
    loop {
        if !needs_flush {
            match stage_frame(writer, &mut keepalive, driver).await {
                Ok(staged) => needs_flush = staged,
                Err(_error) => return Shutdown::Lost,
            }
        }
        tokio::select! {
            command = inbox.recv() => match command {
                Some(Command::Request(call, params, deadline)) => {
                    if !driver.enqueue(call, &params, deadline) {
                        return Shutdown::Lost;
                    }
                }
                Some(Command::Subscribe(name, listener)) => {
                    if !driver.subscribe(name, listener) { return Shutdown::Lost; }
                }
                Some(Command::Release(name)) => {
                    let op = driver.subscriptions.release(&name);
                    if !driver.schedule(op) { return Shutdown::Lost; }
                }
                Some(Command::PruneJobs) => driver.jobs.prune(),
                Some(Command::Close) | None => {
                    status.send_replace(Status::Closing);
                    return Shutdown::Close;
                }
            },
            message = reader.next() => {
                keepalive = Keepalive::idle();
                match message {
                    Some(Ok(Message::Text(text))) => match dispatch(&text, driver, api_key, status) {
                        ReplyAction::Continue => {}
                        ReplyAction::Close => return Shutdown::Close,
                        ReplyAction::Drop => return Shutdown::SessionEnded,
                        ReplyAction::Lost => return Shutdown::Lost,
                    }
                    // tungstenite queues the automatic pong while reading.
                    Some(Ok(Message::Ping(_))) => needs_flush = true,
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(frame))) if !driver.logged_in => {
                        let frame = frame.as_ref().map(|f| (u16::from(f.code), f.reason.as_str()));
                        return Shutdown::ClosedBeforeLogin(Error::closed_before_login(frame, api_key));
                    }
                    Some(Ok(Message::Close(frame))) => {
                        log_close(frame.as_ref(), api_key);
                        return Shutdown::Lost;
                    }
                    Some(Ok(Message::Binary(_) | Message::Frame(_)) | Err(_)) | None => return Shutdown::Lost,
                }
            }
            sent = writer.flush(), if needs_flush => {
                if sent.is_err() {
                    return Shutdown::Lost;
                }
                needs_flush = false;
            }
            () = sleep_until(keepalive.deadline) => {
                if !keepalive.timer_elapsed() {
                    return Shutdown::Lost;
                }
            }
        }
    }
}

/// Logs the close frame `TrueNAS` sent on a logged-in connection: its code, when present,
/// and its reason, when not empty, with this client's API key removed. After login a reason
/// usually holds the text of an exception in `TrueNAS`'s own JSON-RPC handler.
fn log_close(frame: Option<&CloseFrame>, api_key: &SecretScrubber) {
    let code = frame.map(|f| u16::from(f.code));
    let reason = frame
        .map(|f| f.reason.as_str())
        .filter(|reason| !reason.is_empty())
        .map(|reason| api_key.scrub_text(reason));
    tracing::warn!(code, reason, "TrueNAS closed the connection");
}

async fn stage_frame(
    writer: &mut (impl Sink<Message, Error = WebSocketError> + Unpin),
    keepalive: &mut Keepalive,
    driver: &mut Driver,
) -> std::result::Result<bool, WebSocketError> {
    let Some(frame) = keepalive.next_ping().or_else(|| driver.next_frame()) else {
        return Ok(false);
    };
    // The split sink is empty immediately after a flush, so feed just stages
    // the frame. The select loop drives the actual writes alongside reads.
    writer.feed(frame).await?;
    Ok(true)
}

enum ReplyAction {
    Continue,
    Close,
    Drop,
    Lost,
}

/// One JSON-RPC message, split into members that are still JSON text.
///
/// Splitting a large reply costs far less than decoding it, which is left to its caller
/// so that the driver can go on serving other calls.
struct Frame<'a>(HashMap<String, &'a RawValue>);

impl<'a> Frame<'a> {
    fn parse(text: &'a str) -> Option<Self> {
        serde_json::from_str(text).ok().map(Self)
    }

    /// Decodes a member, treating one that does not match `T` as absent.
    fn read<T: DeserializeOwned>(&self, member: &str) -> Option<T> {
        serde_json::from_str(self.0.get(member)?.get()).ok()
    }

    fn is_json_rpc(&self) -> bool {
        self.read::<String>("jsonrpc").as_deref() == Some("2.0")
    }

    fn result(&self, method: &str, api_key: &SecretScrubber) -> Result<&'a RawValue> {
        let error = match (self.0.get("result"), self.0.get("error")) {
            (Some(result), None) if self.is_json_rpc() => return Ok(result),
            (None, Some(error)) if self.is_json_rpc() => decode_json(error).map_or_else(
                |error| error,
                |error| Error::from_rpc(method, error, api_key),
            ),
            _ => Error::undecoded(None),
        };
        Err(error.in_reply_to(method, api_key))
    }
}

fn notification(frame: &Frame<'_>, driver: &mut Driver, api_key: &SecretScrubber) -> bool {
    if !frame.0.contains_key("id") && frame.is_json_rpc() {
        match frame.read::<String>("method").as_deref() {
            Some("collection_update") => {
                if let Some(params) = frame.read("params") {
                    driver.collection_update(params, api_key);
                } else {
                    tracing::warn!("ignoring malformed collection_update");
                }
                return true;
            }
            Some("notify_unsubscribed") => {
                let params = frame.read::<Value>("params").unwrap_or_default();
                if let Some(name) = params.get("collection").and_then(Value::as_str) {
                    driver.end_subscription(name, &api_key.scrub_text(name));
                }
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Delivers the reply and reports what to do with the connection.
fn dispatch(
    text: &str,
    driver: &mut Driver,
    api_key: &SecretScrubber,
    status: &watch::Sender<Status>,
) -> ReplyAction {
    let Some(frame) = Frame::parse(text) else {
        tracing::warn!("ignoring WebSocket text that is not a JSON object");
        return ReplyAction::Continue;
    };
    if notification(&frame, driver, api_key) {
        return ReplyAction::Continue;
    }
    let Some(call) = frame
        .read("id")
        .and_then(|id: u64| driver.requests.pending.remove(&id))
    else {
        tracing::warn!("ignoring message without a pending request");
        return ReplyAction::Continue;
    };
    if call.expired(&mut driver.jobs) {
        return ReplyAction::Continue;
    }
    match call.kind {
        RequestKind::Rpc(Rpc::Subscribe(name)) => {
            let id = frame
                .result("core.subscribe", api_key)
                .and_then(decode_json::<String>)
                .map_err(|error| error.in_reply_to("core.subscribe", api_key));
            let action = after_reply(&id, status);
            let op = driver.subscriptions.subscribed(&name, id);
            driver.after_subscription(op, action)
        }
        RequestKind::Rpc(Rpc::Unsubscribe(name)) => {
            if frame
                .result("core.unsubscribe", api_key)
                .and_then(decode_json::<()>)
                .is_err()
            {
                // The old subscription may still be live. Disconnecting releases
                // it before another reader can open a replacement.
                return ReplyAction::Lost;
            }
            let op = driver.subscriptions.retired(&name);
            driver.after_subscription(op, ReplyAction::Continue)
        }
        RequestKind::Rpc(Rpc::Login(reply)) => {
            let result = frame
                .result("auth.login_ex", api_key)
                .and_then(decode_json)
                .and_then(|value| login_result(value, api_key));
            driver.logged_in |= result.is_ok();
            finish_call(result, reply, status)
        }
        RequestKind::Job(tag) => {
            let action = match driver.jobs.replied(tag, &frame, api_key, status) {
                jobs::Answer::Finished(action) => action,
                jobs::Answer::Lookup(request, reply, deadline, params) => {
                    if driver.enqueue(Submission::Job(request, reply), &params, deadline) {
                        ReplyAction::Continue
                    } else {
                        ReplyAction::Lost
                    }
                }
            };
            driver.jobs.prune();
            action
        }
        RequestKind::Rpc(Rpc::Call(method, reply)) => {
            let result = frame.result(&method, api_key).map(RawValue::to_owned);
            finish_call(result, reply, status)
        }
    }
}

fn finish_call<T>(
    result: Result<T>,
    reply: Reply<T>,
    status: &watch::Sender<Status>,
) -> ReplyAction {
    let action = after_reply(&result, status);
    let _caller_gone = reply.send(result);
    action
}

// Publish the terminal state before waking the caller or dropping other replies.
fn after_reply<T>(result: &Result<T>, status: &watch::Sender<Status>) -> ReplyAction {
    match result {
        Err(Error::LoginFailed(failure)) if failure.is_permanent() => {
            status.send_replace(Status::LoginFailed(failure.clone()));
            ReplyAction::Close
        }
        Err(Error::SessionEnded) => {
            tracing::info!("lost TrueNAS connection: session ended");
            status.send_replace(Status::Lost);
            ReplyAction::Drop
        }
        _ => ReplyAction::Continue,
    }
}

fn login_result(value: Value, api_key: &SecretScrubber) -> Result<Value> {
    match value.get("response_type").and_then(Value::as_str) {
        Some("SUCCESS") => Ok(value),
        Some(other) => Err(Error::LoginFailed(LoginFailure::from_response(
            other, api_key,
        ))),
        None => Err(Error::unexpected("auth.login_ex", Some("response_type"))),
    }
}

async fn close_socket<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) {
    let _peer_may_time_out = tokio::time::timeout(Duration::from_secs(2), async {
        let frame = CloseFrame {
            code: CloseCode::Normal,
            reason: "".into(),
        };
        if socket.close(Some(frame)).await.is_ok() {
            while let Some(Ok(message)) = socket.next().await {
                if message.is_close() {
                    break;
                }
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    mod job_feed;
    use super::test_support::ConnectionEvents;
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncWriteExt as _, DuplexStream};
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::protocol::Role;

    fn deadline(seconds: u64) -> Option<Instant> {
        Instant::now().checked_add(Duration::from_secs(seconds))
    }

    async fn wire() -> (Connection, WebSocketStream<DuplexStream>) {
        let (client, server) = tokio::io::duplex(4096);
        let socket = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        (
            Connection::start(socket, SecretScrubber::from("test-key"), Arc::default()),
            WebSocketStream::from_raw_socket(server, Role::Server, None).await,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn close_waits_at_most_two_seconds_for_a_silent_peer() {
        let (connection, mut peer) = wire().await;
        let start = Instant::now();
        connection.close().await;
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        assert!(
            matches!(peer.next().await, Some(Ok(Message::Close(Some(frame)))) if frame.code == CloseCode::Normal)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn socket_loss_fails_pending_and_future_requests() {
        let (connection, mut peer) = wire().await;
        let request = connection.request("core.ping".into(), json!([]), deadline(60));
        tokio::pin!(request);
        assert!(futures_util::poll!(&mut request).is_pending());
        assert!(matches!(peer.next().await, Some(Ok(Message::Text(_)))));
        drop(peer);
        assert!(matches!(
            request.await,
            Err(Error::ConnectionLost { job: None })
        ));
        assert!(matches!(
            connection
                .request("core.ping".into(), json!([]), deadline(60))
                .await,
            Err(Error::ConnectionLost { job: None })
        ));
    }

    #[test]
    fn a_statement_first_reached_on_another_thread_is_still_recorded() {
        fn log() {
            tracing::warn!(target: "truenas_core::connection", "probe");
        }
        let events = ConnectionEvents::default();
        events.record(|| {
            std::thread::spawn(log).join().unwrap();
            log();
        });
        assert_eq!(events.warning_count(), 1);
    }

    #[test]
    fn stray_replies_warn_and_event_notifications_do_not() {
        let events = ConnectionEvents::default();
        let mut driver = Driver::default();
        let (status, _receiver) = watch::channel(Status::Open);
        let api_key = SecretScrubber::from("test-key");
        events.record(|| {
            let event = r#"{"jsonrpc":"2.0","method":"collection_update","params":{
                "msg":"removed","collection":"pool.snapshottask.query","id":3}}"#;
            assert!(matches!(
                dispatch(event, &mut driver, &api_key, &status),
                ReplyAction::Continue
            ));
            assert_eq!(events.warning_count(), 0);

            // Test fault: neither reply has a pending call.
            let stray_replies = [
                r#"{"jsonrpc":"2.0","id":1,"result":"pong"}"#,
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Could not parse request"}}"#,
            ];
            for (index, reply) in stray_replies.into_iter().enumerate() {
                assert!(matches!(
                    dispatch(reply, &mut driver, &api_key, &status),
                    ReplyAction::Continue
                ));
                assert_eq!(events.warning_count(), index + 1);
            }
        });
    }

    async fn request_from(peer: &mut WebSocketStream<DuplexStream>) -> Value {
        let text = peer.next().await.unwrap().unwrap().into_text().unwrap();
        serde_json::from_str(&text).unwrap()
    }

    async fn pong_reply(peer: &mut WebSocketStream<DuplexStream>, request: &Value) {
        let reply = json!({"jsonrpc": "2.0", "id": request["id"], "result": "pong"});
        peer.send(Message::text(reply.to_string())).await.unwrap();
    }

    /// Test fault: the peer sends replies that break the JSON-RPC envelope.
    #[tokio::test(start_paused = true)]
    async fn only_a_valid_envelope_completes_a_call() {
        let (connection, mut peer) = wire().await;
        for (members, accepted) in [
            (r#""jsonrpc":"2.0","result":null"#, true),
            (r#""jsonrpc":"2.0","result":1,"result":2"#, true),
            (
                r#""jsonrpc":"2.0","result":1,"method":"collection_update""#,
                true,
            ),
            (r#""jsonrpc":"2.0""#, false),
            (r#""result":1"#, false),
            (r#""jsonrpc":2.0,"result":1"#, false),
            (r#""jsonrpc":"1.0","result":1"#, false),
            (r#""jsonrpc":"2.0","result":1,"error":{"code":1}"#, false),
            (r#""jsonrpc":"2.0","result":null,"error":null"#, false),
            (r#""jsonrpc":"2.0","result":1,"error":1e999"#, false),
            (r#""jsonrpc":"2.0","error":null"#, false),
            (r#""jsonrpc":"2.0","error":"text""#, false),
            (r#""jsonrpc":"2.0","error":{"code":"text"}"#, false),
        ] {
            let call = connection.request("core.ping".into(), json!([]), deadline(60));
            let reply = async {
                let id = &request_from(&mut peer).await["id"];
                let text = format!(r#"{{"id":{id},{members}}}"#);
                peer.send(Message::text(text)).await.unwrap();
            };
            let (result, ()) = tokio::join!(call, reply);
            match result {
                Ok(_) => assert!(accepted, "{members}"),
                Err(Error::UnexpectedResponse { method, .. }) => {
                    assert!(!accepted, "{members}");
                    assert_eq!(method.as_deref(), Some("core.ping"), "{members}");
                }
                Err(error) => panic!("{members}: {error}"),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn queues_in_order_and_keeps_a_timed_out_server_slot_until_its_reply() {
        let (connection, mut peer) = wire().await;
        let first = connection.request("core.ping".into(), json!([]), deadline(2));
        let remaining = futures_util::future::join_all(
            (1..MAX_IN_FLIGHT)
                .map(|_| connection.request("core.ping".into(), json!([]), deadline(60))),
        );
        tokio::pin!(first, remaining);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut remaining).is_pending());
        let first_request = request_from(&mut peer).await;
        let second_request = request_from(&mut peer).await;
        assert_eq!(first_request["id"], 1);
        assert_eq!(second_request["id"], 2);
        for id in 3..=20 {
            assert_eq!(request_from(&mut peer).await["id"], id);
        }

        let mut abandoned =
            Box::pin(connection.request("disk.query".into(), json!([]), deadline(60)));
        assert!(futures_util::poll!(&mut abandoned).is_pending());
        drop(abandoned);
        let queued_timeout = connection.request("core.ping".into(), json!([]), deadline(2));
        let queued_first = connection.request("user.query".into(), json!([]), deadline(60));
        let queued_second = connection.request("pool.query".into(), json!([]), deadline(60));
        tokio::pin!(queued_timeout, queued_first, queued_second);
        assert!(futures_util::poll!(&mut queued_timeout).is_pending());
        assert!(futures_util::poll!(&mut queued_first).is_pending());
        assert!(futures_util::poll!(&mut queued_second).is_pending());
        let started = Instant::now();
        for error in [first.await.unwrap_err(), queued_timeout.await.unwrap_err()] {
            assert!(matches!(error, Error::CallTimedOut));
            assert!(error.outcome_unknown());
            assert!(error.report().message.contains("may still complete"));
        }
        assert_eq!(started.elapsed(), Duration::from_secs(2));
        assert!(
            timeout(Duration::from_secs(1), peer.next()).await.is_err(),
            "no extra request or cancellation may reach the peer at the limit"
        );

        pong_reply(&mut peer, &first_request).await;
        let user_request = request_from(&mut peer).await;
        assert_eq!(user_request["method"], "user.query");
        timeout(Duration::from_secs(1), peer.next())
            .await
            .unwrap_err();

        pong_reply(&mut peer, &second_request).await;
        let pool_request = request_from(&mut peer).await;
        assert_eq!(pool_request["method"], "pool.query");
    }

    #[tokio::test(start_paused = true)]
    async fn a_text_response_during_ping_grace_restarts_the_idle_timer() {
        let (connection, mut peer) = wire().await;
        let call = connection.request("core.ping".into(), json!([]), deadline(60));
        tokio::pin!(call);
        assert!(futures_util::poll!(&mut call).is_pending());
        let request = request_from(&mut peer).await;
        let started = Instant::now();
        assert!(matches!(peer.next().await, Some(Ok(Message::Ping(_)))));
        assert_eq!(started.elapsed(), IDLE_BEFORE_PING);
        // Write a text frame directly so the peer does not flush an automatic pong.
        // Test fault: a delayed call reply arrives in place of a pong.
        let text = json!({"jsonrpc": "2.0", "id": request["id"], "result": "pong"}).to_string();
        let mut frame = vec![0x81, u8::try_from(text.len()).unwrap()];
        frame.extend(text.bytes());
        tokio::time::advance(Duration::from_secs(5)).await;
        peer.get_mut().write_all(&frame).await.unwrap();
        assert_eq!(call.await.unwrap().get(), r#""pong""#);
        let received = Instant::now();
        assert!(matches!(peer.next().await, Some(Ok(Message::Ping(_)))));
        assert_eq!(received.elapsed(), IDLE_BEFORE_PING);
    }

    #[tokio::test(start_paused = true)]
    async fn a_bare_close_before_the_login_is_submitted_fails_that_login_unsent() {
        let (connection, mut peer) = wire().await;
        peer.close(None).await.unwrap();
        let mut status = connection.status.clone();
        let _closed = status
            .wait_for(|s| matches!(s, Status::ClosedBeforeLogin(_)))
            .await
            .unwrap();
        let error = connection.login(json!([{}])).await.unwrap_err();
        assert!(error.is_closed_before_login());
        assert_eq!(
            error.report().message,
            "login did not complete, so nothing was sent: TrueNAS closed the connection without a code or reason"
        );
        // Closing a refused connection returns at once instead of waiting forever.
        timeout(Duration::from_secs(1), connection.close())
            .await
            .unwrap();
    }

    #[test]
    fn a_dropped_socket_logs_the_loss_without_claiming_truenas_closed_it() {
        test_support::assert_connection_events(
            async {
                let (connection, peer) = wire().await;
                drop(peer);
                let mut status = connection.status.clone();
                let _lost = status
                    .wait_for(|s| matches!(s, Status::Lost))
                    .await
                    .unwrap();
            },
            &[(tracing::Level::INFO, "lost TrueNAS connection")],
        );
    }

    #[test]
    fn non_permanent_login_failure_keeps_connection_status_open() {
        let (status, receiver) = watch::channel(Status::Open);
        let transient: Result<()> = Err(Error::LoginFailed(LoginFailure::Other(
            "SCRAM_RESPONSE".into(),
        )));
        assert!(matches!(
            after_reply(&transient, &status),
            ReplyAction::Continue
        ));
        assert!(matches!(*receiver.borrow(), Status::Open));

        let permanent: Result<()> = Err(Error::LoginFailed(LoginFailure::Rejected));
        assert!(matches!(
            after_reply(&permanent, &status),
            ReplyAction::Close
        ));
        assert!(matches!(
            *receiver.borrow(),
            Status::LoginFailed(LoginFailure::Rejected)
        ));
    }
}
