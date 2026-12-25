//! A programmable, unofficial `TrueNAS` WebSocket peer for client tests.
//!
//! The log contains the complete requests, including the test credentials.

pub mod jobs;
pub mod recorded;
mod tls;

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

pub use tls::{Leaf, Listener, LoopbackTls, loopback_tls};

/// The close reason `TrueNAS` 27.0.0-RC.1 sent, right after the upgrade, to an address
/// outside System > General > Allowed IP Addresses. Its close code was not recorded.
pub const NOT_ALLOWED: &str = "You are not allowed to access this resource";

/// One item received by the peer, in wire order.
#[derive(Clone, Debug, PartialEq)]
pub enum Received {
    /// The requested URI and HTTP headers before switching protocols.
    Upgrade {
        /// Request target.
        path: String,
        /// Headers sent by the client.
        headers: Vec<(String, Vec<u8>)>,
    },
    /// A plain HTTP GET.
    Get {
        /// Request target.
        path: String,
        /// Headers sent by the client.
        headers: Vec<(String, Vec<u8>)>,
    },
    /// A text frame carrying JSON.
    Text(Value),
    /// A WebSocket close frame and its status code and reason, when present.
    Close(Option<(u16, String)>),
    /// Another WebSocket message and its payload.
    Other(&'static str, Vec<u8>),
}

enum Answer {
    Result(Value),
    ByParams(Vec<(Value, Value)>),
    Error(Value),
    NullIdError,
    Stall,
    Close(Option<(u16, String)>),
}

/// What the peer does once a call's reply frames are sent.
enum AfterReply {
    KeepOpen,
    /// Send a close frame (or a close with no payload) and stop answering.
    Close(Option<CloseFrame>),
}

/// The reply delay, the frames to send and what follows them.
type Replies = (Duration, Vec<Value>, AfterReply);

#[derive(Default)]
struct State {
    redirect_upgrade: bool,
    missing_version: bool,
    silence_on_ping: bool,
    versions_response: Option<Vec<u8>>,
    close_reply_gate: Option<oneshot::Receiver<()>>,
    login_reply_delay: Duration,
    answers: HashMap<String, Answer>,
    received: Vec<(Received, Instant)>,
    before_reply: HashMap<String, Vec<Value>>,
    pushed: Vec<mpsc::UnboundedSender<Value>>,
}

/// A script of method results and the ordered log shared by its connections.
#[derive(Clone, Default)]
pub struct Fake {
    state: Arc<Mutex<State>>,
}

impl Fake {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Answers the upgrade with a 307 and an HTTPS `Location`.
    pub fn redirect_upgrade(&self) {
        self.state().redirect_upgrade = true;
    }

    /// Rejects the upgrade with a 404 on an unserved API path.
    /// Live test `unserved_version_upgrade_returns_404` checks the status, and
    /// `api_version_not_served_lists_available_versions` checks the client's
    /// `ApiVersionNotServed` error and decoded version list.
    pub fn missing_version(&self) {
        self.state().missing_version = true;
    }

    /// Overrides the versions GET with wire bytes the test supplies.
    /// Test fault: a versions GET that receives an unusable HTTP response.
    pub fn answer_versions(&self, response: Vec<u8>) {
        self.state().versions_response = Some(response);
    }

    /// Test fault: the peer withholds its close reply until the sender signals or drops.
    pub fn delay_close_reply(&self, release: oneshot::Receiver<()>) {
        self.state().close_reply_gate = Some(release);
    }

    /// Test fault: the peer delays the login reply, to exercise the separate login allowance.
    pub fn delay_login_reply(&self, delay: Duration) {
        self.state().login_reply_delay = delay;
    }

    /// Registers a JSON-RPC success result, including for the login method.
    pub fn answer(&self, method: &str, result: Value) {
        self.state()
            .answers
            .insert(method.to_owned(), Answer::Result(result));
    }

    /// Registers the error object from a hand-written JSON-RPC reply.
    pub fn answer_error(&self, method: &str, error: Value) {
        self.state()
            .answers
            .insert(method.to_owned(), Answer::Error(error));
    }

    /// Test fault: the peer answers a valid call with a parse error carrying a null ID,
    /// which correlates with no pending request.
    pub fn answer_with_null_id_error(&self, method: &str) {
        self.state()
            .answers
            .insert(method.to_owned(), Answer::NullIdError);
    }

    /// Test fault: the peer leaves a call or login unanswered until the client times out.
    pub fn stall(&self, method: &str) {
        self.state()
            .answers
            .insert(method.to_owned(), Answer::Stall);
    }

    /// Test fault: the peer sends a close frame with this code and reason instead of
    /// answering the method, then reads until the client hangs up. Closing in place of
    /// the login reply with [`NOT_ALLOWED`] reproduces the Allowed IP Addresses refusal.
    pub fn close_instead_of_answering(&self, method: &str, code: u16, reason: &str) {
        self.state().answers.insert(
            method.to_owned(),
            Answer::Close(Some((code, reason.to_owned()))),
        );
    }

    /// Test fault: like [`Fake::close_instead_of_answering`], but the close frame carries
    /// no payload, so the client sees neither a code nor a reason.
    pub fn close_without_payload_instead_of_answering(&self, method: &str) {
        self.state()
            .answers
            .insert(method.to_owned(), Answer::Close(None));
    }

    /// Test fault: the peer goes silent on ping but leaves the transport open.
    pub fn silence_on_ping(&self) {
        self.state().silence_on_ping = true;
    }

    /// Sends test-selected frames before the next reply to the named method.
    /// Test faults: the first job event precedes the start reply carrying its id, or a
    /// job event arrives before a query reply with older state. Live test
    /// `scratch_key_created_event` observes a notification triggered by a call on the same connection.
    pub fn before_reply(&self, method: &str, frames: Vec<Value>) {
        self.state().before_reply.insert(method.to_owned(), frames);
    }

    /// Sends test-selected frames onto active WebSocket connections without
    /// waiting for another client request.
    pub fn push(&self, frames: &[Value]) {
        let mut state = self.state();
        state.pushed.retain(|tx| {
            !tx.is_closed() && frames.iter().all(|frame| tx.send(frame.clone()).is_ok())
        });
    }

    /// Returns a snapshot of everything this peer has received.
    pub fn received(&self) -> Vec<Received> {
        self.state()
            .received
            .iter()
            .map(|(frame, _)| frame.clone())
            .collect()
    }

    /// Returns each received item and its receipt time in receive-log order.
    pub fn received_at(&self) -> Vec<(Received, Instant)> {
        self.state().received.clone()
    }

    /// Opens a byte stream connected to this peer without TCP or TLS.
    pub fn in_memory(&self) -> (DuplexStream, JoinHandle<io::Result<()>>) {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let fake = self.clone();
        (
            client,
            tokio::spawn(async move { fake.serve(server).await }),
        )
    }

    async fn serve<S: AsyncRead + AsyncWrite + Unpin>(&self, stream: S) -> io::Result<()> {
        let (read, mut write) = tokio::io::split(stream);
        let mut read = BufReader::new(read);
        let mut request_line = Vec::new();
        (&mut read)
            .take(8192)
            .read_until(b'\n', &mut request_line)
            .await?;
        if request_line.starts_with(b"GET /api/versions ") {
            return self.serve_versions(read, write, request_line).await;
        }
        let upgrade_stream = tokio::io::join(io::Cursor::new(request_line).chain(read), &mut write);
        let socket = match tokio_tungstenite::accept_hdr_async(upgrade_stream, self.clone()).await {
            Ok(socket) => socket,
            Err(tokio_tungstenite::tungstenite::Error::Http(response))
                if response.status() == StatusCode::NOT_FOUND =>
            {
                drop(response);
                return write.shutdown().await;
            }
            Err(error) => return Err(io::Error::other(error)),
        };
        self.serve_socket(socket).await
    }

    async fn serve_socket<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut socket: tokio_tungstenite::WebSocketStream<S>,
    ) -> io::Result<()> {
        let (push_tx, mut push_rx) = mpsc::unbounded_channel();
        {
            let mut state = self.state();
            state.pushed.retain(|tx| !tx.is_closed());
            state.pushed.push(push_tx);
        }
        loop {
            tokio::select! {
                Some(frame) = push_rx.recv() => {
                    socket
                        .send(Message::text(frame.to_string()))
                        .await
                        .map_err(io::Error::other)?;
                }
                next = socket.next() => {
                    let Some(next) = next else {
                        break;
                    };
                    if !self.handle_message(next.map_err(io::Error::other)?, &mut socket).await? {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    async fn handle_message<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        message: Message,
        socket: &mut tokio_tungstenite::WebSocketStream<S>,
    ) -> io::Result<bool> {
        let received_at = Instant::now();
        if let Message::Text(text) = &message {
            return self.send_replies(text.as_str(), received_at, socket).await;
        }
        let (close_gate, silence) = {
            let mut state = self.state();
            state.received.push((log_entry(&message), received_at));
            let close_gate = if message.is_close() {
                state.close_reply_gate.take()
            } else {
                None
            };
            (close_gate, message.is_ping() && state.silence_on_ping)
        };
        match message {
            Message::Close(_) => {
                if let Some(release) = close_gate {
                    let _released = release.await;
                }
                socket.flush().await.map_err(io::Error::other)?;
                return Ok(false);
            }
            Message::Ping(_) => {
                if silence {
                    // Reading the transport directly bypasses tungstenite's queued pong.
                    tokio::io::copy(socket.get_mut(), &mut tokio::io::sink()).await?;
                    return Ok(false);
                }
                socket.flush().await.map_err(io::Error::other)?;
            }
            Message::Text(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
        }
        Ok(true)
    }

    async fn serve_versions(
        &self,
        read: impl AsyncRead + Unpin,
        mut write: impl AsyncWrite + Unpin,
        mut head: Vec<u8>,
    ) -> io::Result<()> {
        let mut read = BufReader::new(read.take(8192));
        loop {
            let offset = head.len();
            if read.read_until(b'\n', &mut head).await? == 0 {
                return Err(io::Error::other("incomplete versions request"));
            }
            if head.get(offset..) == Some(b"\r\n") {
                break;
            }
        }
        let received_at = Instant::now();
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        if !request
            .parse(&head)
            .map_err(io::Error::other)?
            .is_complete()
            || request.version != Some(1)
        {
            return Err(io::Error::other("expected an HTTP/1.1 versions request"));
        }
        let response = {
            let mut state = self.state();
            let frame = Received::Get {
                path: request.path.unwrap_or_default().to_owned(),
                headers: request
                    .headers
                    .iter()
                    .map(|h| (h.name.to_ascii_lowercase(), h.value.to_vec()))
                    .collect(),
            };
            state.received.push((frame, received_at));
            state
                .versions_response
                .clone()
                .unwrap_or_else(versions_response)
        };
        write.write_all(&response).await?;
        write.shutdown().await
    }

    async fn send_replies(
        &self,
        text: &str,
        received_at: Instant,
        socket: &mut tokio_tungstenite::WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    ) -> io::Result<bool> {
        let (delay, frames, after) = self.reply_frames(text, received_at)?;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        for reply in frames {
            socket
                .send(Message::text(reply.to_string()))
                .await
                .map_err(io::Error::other)?;
        }
        let AfterReply::Close(close_frame) = after else {
            return Ok(true);
        };
        socket.close(close_frame).await.map_err(io::Error::other)?;
        // Log anything the client still sends, so a test can show no call followed.
        while let Some(Ok(message)) = socket.next().await {
            self.state()
                .received
                .push((log_entry(&message), Instant::now()));
        }
        Ok(false)
    }

    fn reply_frames(&self, text: &str, received_at: Instant) -> io::Result<Replies> {
        let request: Value = serde_json::from_str(text).inspect_err(|_parse_error| {
            self.state().received.push((
                Received::Other("text", text.as_bytes().to_vec()),
                received_at,
            ));
        })?;
        let mut state = self.state();
        state
            .received
            .push((Received::Text(request.clone()), received_at));
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::other("expected a method name"))?;
        let id = request
            .get("id")
            .ok_or_else(|| io::Error::other("missing id"))?;
        let mut frames = state.before_reply.remove(method).unwrap_or_default();
        frames.extend(answer(
            method,
            id,
            request.get("params"),
            state.answers.get(method),
        )?);
        let delay = if method == "auth.login_ex" {
            state.login_reply_delay
        } else {
            Duration::ZERO
        };
        let after = match state.answers.get(method) {
            Some(Answer::Close(frame)) => {
                AfterReply::Close(frame.as_ref().map(|(code, reason)| CloseFrame {
                    code: (*code).into(),
                    reason: reason.as_str().into(),
                }))
            }
            _ => AfterReply::KeepOpen,
        };
        Ok((delay, frames, after))
    }
}

fn answer(
    method: &str,
    id: &Value,
    params: Option<&Value>,
    answer: Option<&Answer>,
) -> io::Result<Option<Value>> {
    let result = match answer {
        Some(Answer::Result(result)) => result.clone(),
        Some(Answer::ByParams(cases)) => cases
            .iter()
            .find(|(args, _)| Some(args) == params)
            .ok_or_else(|| io::Error::other(format!("unexpected parameters for {method}")))?
            .1
            .clone(),
        Some(Answer::Error(error)) => {
            return Ok(Some(json!({"jsonrpc":"2.0","id":id,"error":error})));
        }
        Some(Answer::NullIdError) => {
            return Ok(Some(json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": "Could not parse request"}
            })));
        }
        Some(Answer::Stall | Answer::Close(..)) => return Ok(None),
        None if method == "auth.login_ex" => login()?,
        None => return Ok(Some(unknown_method(id))),
    };
    Ok(Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
}

/// The receive-log entry for a WebSocket message.
fn log_entry(message: &Message) -> Received {
    match message {
        Message::Text(text) => serde_json::from_str(text.as_str()).map_or_else(
            |_parse_error| Received::Other("text", text.as_bytes().to_vec()),
            Received::Text,
        ),
        Message::Close(frame) => Received::Close(
            frame
                .as_ref()
                .map(|f| (f.code.into(), f.reason.to_string())),
        ),
        Message::Ping(bytes) => Received::Other("ping", bytes.to_vec()),
        Message::Pong(bytes) => Received::Other("pong", bytes.to_vec()),
        Message::Binary(bytes) => Received::Other("binary", bytes.to_vec()),
        Message::Frame(frame) => Received::Other("frame", frame.payload().to_vec()),
    }
}

/// Answers the upgrade, by default with HTTP/1.1 101.
impl Callback for Fake {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        let received_at = Instant::now();
        let mut state = self.state();
        let frame = Received::Upgrade {
            path: request.uri().to_string(),
            headers: request
                .headers()
                .iter()
                .map(|(name, value)| (name.to_string(), value.as_bytes().to_vec()))
                .collect(),
        };
        state.received.push((frame, received_at));
        if state.redirect_upgrade {
            let mut redirect = ErrorResponse::new(None);
            *redirect.status_mut() = StatusCode::TEMPORARY_REDIRECT;
            redirect.headers_mut().insert(
                "location",
                tokio_tungstenite::tungstenite::http::HeaderValue::from_static(
                    "https://127.0.0.1:443/api/v25.10.5",
                ),
            );
            return Err(redirect);
        }
        if state.missing_version {
            let mut missing = ErrorResponse::new(None);
            *missing.status_mut() = StatusCode::NOT_FOUND;
            return Err(missing);
        }
        Ok(response)
    }
}

/// The versions response of a 25.10.3 system.
/// Live test `versions_http_response` checks HTTP/1.1 200, the JSON content type,
/// content length, connection close and a nonempty array of version strings.
fn versions_response() -> Vec<u8> {
    let body = r#"["v25.04.0","v25.04.1","v25.04.2","v25.10.0","v25.10.1","v25.10.2"]"#;
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).into_bytes()
}

/// A successful admin login result, reduced to the members the client reads.
fn login() -> io::Result<Value> {
    let user: Value = serde_json::from_str(include_str!("../fixtures/admin.json"))?;
    Ok(json!({"response_type": "SUCCESS", "authenticator": "LEVEL_1", "user_info": user}))
}

/// The error object `TrueNAS` returns for an unknown method.
fn unknown_method(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method does not exist"}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[tokio::test(start_paused = true)]
    async fn returns_registered_answers_by_method_and_logs_the_original_arguments() {
        let fake = Fake::default();
        fake.answer("core.ping", json!("pong"));
        let (stream, task) = fake.in_memory();
        let (mut socket, _) = tokio_tungstenite::client_async("ws://peer/api/current", stream)
            .await
            .unwrap();
        let request = json!({"jsonrpc":"2.0","id":23,"method":"core.ping","params":[]});
        socket
            .send(Message::text(request.to_string()))
            .await
            .unwrap();
        let reply = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&reply).unwrap(),
            json!({"jsonrpc":"2.0","id":23,"result":"pong"})
        );
        socket.close(None).await.unwrap();
        task.await.unwrap().unwrap();
        let log = fake.received();
        assert_matches!(&log[..], [Received::Upgrade {path, ..}, Received::Text(value), Received::Close(None)] if path == "/api/current" && value == &request);
    }

    #[tokio::test(start_paused = true)]
    async fn pushes_unprompted_frames_on_an_active_connection() {
        let fake = Fake::default();
        let (stream, task) = fake.in_memory();
        let (mut socket, _) = tokio_tungstenite::client_async("ws://peer/api/current", stream)
            .await
            .unwrap();
        // Wait until the server finishes the upgrade and registers its push channel.
        tokio::task::yield_now().await;
        let notice = json!({"jsonrpc":"2.0","method":"collection_update","params":{"collection":"core.get_jobs"}});
        fake.push(std::slice::from_ref(&notice));
        let received = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&received).unwrap(), notice);
        socket.close(None).await.unwrap();
        task.await.unwrap().unwrap();
    }
}
