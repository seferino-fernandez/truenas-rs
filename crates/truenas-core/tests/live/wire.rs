use std::{
    io,
    time::{Duration, Instant},
};

use futures_util::{SinkExt as _, StreamExt as _};
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};
use truenas_core::{ApiVersion, ExposeSecret as _, SecretString};

use super::{ADMIN, Suite, Target, TestResult, UNSERVED_API_VERSION, require};

type Socket = WebSocketStream<TlsStream<TcpStream>>;

async fn tls_connection(target: &Target) -> TestResult<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(target.address()).await?;
    Ok(target
        .tls_connector()?
        .connect(ServerName::try_from("localhost")?, tcp)
        .await?)
}

async fn login(target: &Target, key: &SecretString, case: &str) -> TestResult<Socket> {
    let (mut socket, _) = client_async(
        format!("wss://localhost:{}/api/{}", target.port, ApiVersion::PINNED),
        tls_connection(target).await?,
    )
    .await?;
    let login = json!({"jsonrpc": "2.0", "id": 1, "method": "auth.login_ex",
        "params": [{"mechanism": "API_KEY_PLAIN", "username": ADMIN, "api_key": key.expose_secret()}]});
    // A transport error or an unexpected reply here must never print the login frame.
    socket
        .send(Message::Text(login.to_string().into()))
        .await
        .map_err(|_transport_error| format!("{case} could not send login"))?;
    let Some(Ok(Message::Text(reply))) = socket.next().await else {
        return Err(format!("{case} did not receive a login reply").into());
    };
    let reply: Value = serde_json::from_str(&reply)
        .map_err(|_decode_error| format!("invalid {case} login reply"))?;
    require(
        reply
            .pointer("/result/response_type")
            .and_then(Value::as_str)
            == Some("SUCCESS"),
        format!("{case} login did not succeed"),
    )?;
    Ok(socket)
}

pub(super) async fn silent_control(suite: &Suite, key: SecretString) -> TestResult {
    let socket = login(&suite.target, &key, "silent control").await?;
    let started = Instant::now();
    // Only poll for the peer to close. Never flush an automatic WebSocket pong.
    let mut stream = socket.into_inner();
    let mut byte = [0];
    let received = stream.read(&mut byte).await;
    let closed = matches!(received, Ok(0))
        || matches!(&received, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof);
    require(
        closed && started.elapsed() >= Duration::from_secs(55),
        format!(
            "silent control expected closure near 60 s, got {received:?} after {:?}",
            started.elapsed()
        ),
    )
}

async fn send(socket: &mut Socket, id: u64, method: &str, params: Value) -> TestResult {
    let call = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    socket.send(Message::Text(call.to_string().into())).await?;
    Ok(())
}

async fn receive(socket: &mut Socket) -> TestResult<Value> {
    while let Some(message) = socket.next().await {
        match message? {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Close(frame) => return Err(format!("connection closed: {frame:?}").into()),
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => (),
        }
    }
    Err("connection ended before the next JSON frame".into())
}

pub(super) async fn notify_unsubscribed_frame(suite: &Suite) -> TestResult {
    timeout(Duration::from_secs(30), async {
        let mut socket = login(&suite.target, &suite.admin_key, "subscription test").await?;
        send(
            &mut socket,
            2,
            "core.subscribe",
            json!(["reporting.realtime"]),
        )
        .await?;
        let reply = receive(&mut socket).await?;
        let id = reply
            .get("result")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("expected a subscription id, got {reply}"))?;
        // Wait for the source to deliver an event before asking it to stop.
        let event = receive(&mut socket).await?;
        require(
            event.get("method").and_then(Value::as_str) == Some("collection_update")
                && event.pointer("/params/collection").and_then(Value::as_str)
                    == Some("reporting.realtime"),
            format!("expected a reporting.realtime event, got {event}"),
        )?;

        send(&mut socket, 3, "core.unsubscribe", json!([id])).await?;
        let mut acknowledged = false;
        let mut ended = false;
        while !acknowledged || !ended {
            let frame = receive(&mut socket).await?;
            if frame.get("id").and_then(Value::as_u64) == Some(3) {
                require(
                    frame == json!({"jsonrpc": "2.0", "id": 3, "result": null}),
                    format!("unexpected unsubscribe reply: {frame}"),
                )?;
                acknowledged = true;
            } else if frame.get("method").and_then(Value::as_str) == Some("notify_unsubscribed") {
                require(
                    frame
                        == json!({"jsonrpc": "2.0", "method": "notify_unsubscribed",
                        "params": {"collection": "reporting.realtime", "error": null}}),
                    format!("unexpected subscription-ending frame: {frame}"),
                )?;
                ended = true;
            }
        }
        Ok(())
    })
    .await?
}

pub(super) async fn logged_out_call_error(suite: &Suite) -> TestResult {
    timeout(Duration::from_secs(30), async {
        let mut socket = login(&suite.target, &suite.admin_key, "logout test").await?;
        send(&mut socket, 2, "auth.logout", json!([])).await?;
        let logout = receive(&mut socket).await?;
        require(
            logout == json!({"jsonrpc": "2.0", "id": 2, "result": true}),
            "auth.logout did not succeed",
        )?;
        send(&mut socket, 3, "auth.me", json!([])).await?;
        let reply = receive(&mut socket).await?;
        for (path, expected) in [
            ("/jsonrpc", json!("2.0")),
            ("/id", json!(3)),
            ("/error/code", json!(-32001)),
            ("/error/data/error", json!(207)),
            ("/error/data/errname", json!("ENOTAUTHENTICATED")),
            ("/error/data/extra", Value::Null),
        ] {
            require(
                reply.pointer(path) == Some(&expected),
                format!("auth.me after logout: expected {path} to be {expected}"),
            )?;
        }
        require(
            reply
                .pointer("/error/data/reason")
                .is_some_and(Value::is_string),
            "auth.me after logout: expected a reason string",
        )
    })
    .await?
}

async fn http_get(target: &Target, path: &str, headers: &str) -> TestResult<TlsStream<TcpStream>> {
    let mut stream = tls_connection(target).await?;
    stream
        .write_all(
            format!(
                "GET {path} HTTP/1.1\r\nHost: localhost:{}\r\n{headers}\r\n",
                target.port
            )
            .as_bytes(),
        )
        .await?;
    Ok(stream)
}

pub(super) async fn versions_http_response(suite: &Suite) -> TestResult {
    timeout(Duration::from_secs(15), async {
        let stream = http_get(&suite.target, "/api/versions", "Connection: close\r\n").await?;
        let mut bytes = Vec::new();
        let read = stream.take(64 * 1024).read_to_end(&mut bytes).await;
        // The HTTP content length below detects a truncated body independently of TLS shutdown.
        if let Err(error) = read
            && error.kind() != io::ErrorKind::UnexpectedEof
        {
            return Err(error.into());
        }
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut response = httparse::Response::new(&mut headers);
        let httparse::Status::Complete(body_start) = response.parse(&bytes)? else {
            return Err("incomplete /api/versions response head".into());
        };
        require(
            bytes.starts_with(b"HTTP/1.1 200 OK\r\n"),
            "expected HTTP/1.1 200 OK from /api/versions",
        )?;

        let body = bytes
            .get(body_start..)
            .ok_or("missing /api/versions body")?;
        let content_length = body.len().to_string();
        for (name, expected) in [
            ("Content-Type", Some(b"application/json".as_slice())),
            ("Connection", Some(b"close".as_slice())),
            ("Content-Length", Some(content_length.as_bytes())),
            ("Transfer-Encoding", None),
            ("Location", None),
        ] {
            let actual: Vec<_> = response
                .headers
                .iter()
                .filter(|header| header.name.eq_ignore_ascii_case(name))
                .map(|header| header.value)
                .collect();
            require(
                actual.iter().copied().eq(expected),
                format!("unexpected /api/versions header {name}: {actual:?}"),
            )?;
        }
        let versions: Vec<String> = serde_json::from_slice(body)?;
        require(
            !versions.is_empty(),
            "expected /api/versions to list versions",
        )
    })
    .await?
}

pub(super) async fn unserved_version_upgrade_returns_404(suite: &Suite) -> TestResult {
    timeout(Duration::from_secs(15), async {
        let path = format!("/api/{UNSERVED_API_VERSION}");
        let stream = http_get(
            &suite.target,
            &path,
            "Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
        )
        .await?;
        let mut line = Vec::new();
        BufReader::new(stream.take(8192))
            .read_until(b'\n', &mut line)
            .await?;
        let mut response = httparse::Response::new(&mut []);
        // Parsing only the status line leaves the header block incomplete.
        let parsed = response.parse(&line);
        require(
            line.ends_with(b"\r\n") && parsed.is_ok() && response.code == Some(404),
            format!(
                "expected HTTP 404 for the {path} upgrade on {}, got {:?}",
                suite.target.release(),
                String::from_utf8_lossy(&line)
            ),
        )
    })
    .await?
}

pub(super) async fn absent_service_methods(suite: &Suite) -> TestResult {
    let result = suite
        .admin
        .call("core.get_methods", ["nosuchservice"])
        .send()
        .await?;
    require(
        result == json!({}),
        format!("expected an empty method object, got {result}"),
    )
}

pub(super) async fn empty_service_query(suite: &Suite) -> TestResult {
    let result = suite
        .admin
        .call(
            "service.query",
            json!([[["service", "=", "rs-test-no-such-service"]]]),
        )
        .send()
        .await?;
    require(
        result == json!([]),
        format!("expected an empty service array, got {result}"),
    )
}
