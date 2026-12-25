mod closed_after_login;
mod closed_before_login;
mod empty_updates;
mod events;
mod jobs;
mod reconnect;
mod typed;

use super::*;
use crate::{LoginFailure, MethodClass};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use truenas_fake::{Fake, Leaf, Received};

const SERVER_ID: &str = "7fff6516-cf2e-4010-a97a-8425b38365b7";
const SUBSCRIBE: &str = "core.subscribe";
const UNSUBSCRIBE: &str = "core.unsubscribe";
const PING: &str = "core.ping";

async fn setup() -> (Fake, Client) {
    let fake = Fake::default();
    fake.answer(SUBSCRIBE, json!(SERVER_ID));
    fake.answer(UNSUBSCRIBE, Value::Null);
    fake.answer(PING, json!("pong"));
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    (fake, client)
}

// The ping reply is a wire-order barrier for all the preceding notifications.
async fn deliver(client: &Client, fake: &Fake, frames: Vec<Value>) {
    fake.before_reply(PING, frames);
    assert_eq!(client.call(PING, ()).send().await.unwrap(), "pong");
}

async fn poll_pending_pair(
    client: &Client,
    fake: &Fake,
    first: std::pin::Pin<&mut impl Future>,
    second: std::pin::Pin<&mut impl Future>,
) {
    assert!(futures_util::poll!(first).is_pending());
    assert!(futures_util::poll!(second).is_pending());
    deliver(client, fake, vec![]).await;
}

fn requests(fake: &Fake, method: &str) -> Vec<Value> {
    fake.received()
        .into_iter()
        .filter_map(|frame| {
            let Received::Text(req) = frame else {
                return None;
            };
            (req["method"] == method).then_some(req)
        })
        .collect()
}

fn builder(base_url: &str) -> ClientBuilder {
    Client::builder(base_url, "rs-admin", "test-key")
}

#[test]
fn builder_rejects_empty_or_whitespace_api_key() {
    for key in [" ", "\t", ""] {
        let result = Client::builder("https://nas.example", "rs-admin", key).connect_lazy();
        assert!(matches!(result, Err(Error::MissingApiKey)), "{key:?}");
    }
}

#[test]
fn connect_lazy_validates_url_username_key_then_trust() {
    assert!(matches!(
        Client::builder("http://nas", "", "")
            .trust(Trust::CaPem(Vec::new()))
            .connect_lazy(),
        Err(Error::InvalidConnection(PLAIN_HTTP_ERROR))
    ));
    assert!(matches!(
        Client::builder("https://nas", "", "")
            .trust(Trust::CaPem(Vec::new()))
            .connect_lazy(),
        Err(Error::InvalidConnection("username is required"))
    ));
    assert!(matches!(
        Client::builder("https://nas", "rs-admin", "  ")
            .trust(Trust::CaPem(Vec::new()))
            .connect_lazy(),
        Err(Error::MissingApiKey)
    ));
    assert!(matches!(
        Client::builder("https://nas", "rs-admin", "test-key")
            .trust(Trust::CaPem(Vec::new()))
            .connect_lazy(),
        Err(Error::InvalidConnection(_))
    ));
}

struct FnTransport<F>(F);

impl<F, D> Transport for FnTransport<F>
where
    F: Fn(&Settings) -> D + Send + Sync + 'static,
    D: Future<Output = Result<tokio::io::DuplexStream>> + Send + 'static,
{
    fn dial<'a>(&'a self, settings: &'a Settings) -> BoxFuture<'a, Result<TransportStream>> {
        let future = (self.0)(settings);
        async move { future.await.map(TransportStream::Memory) }.boxed()
    }
}

async fn memory(builder: ClientBuilder, fake: &Fake) -> Result<Client> {
    lazy_memory(builder, fake)?.connect_eager().await
}

fn lazy_memory(builder: ClientBuilder, fake: &Fake) -> Result<Client> {
    let fake = fake.clone();
    builder.lazy_with(move |_| std::future::ready(Ok(fake.in_memory().0)))
}

impl ClientBuilder {
    fn lazy_with<D>(self, dial: impl Fn(&Settings) -> D + Send + Sync + 'static) -> Result<Client>
    where
        D: Future<Output = Result<tokio::io::DuplexStream>> + Send + 'static,
    {
        self.lazy_with_transport(FnTransport(dial))
    }

    async fn connect_with<D>(
        self,
        dial: impl Fn(&Settings) -> D + Send + Sync + 'static,
    ) -> Result<Client>
    where
        D: Future<Output = Result<tokio::io::DuplexStream>> + Send + 'static,
    {
        self.lazy_with(dial)?.connect_eager().await
    }
}

fn send_static<T: Send + 'static>(_: &T) {}

async fn first_call(client: &Client, fake: &Fake) {
    assert_admin_session(&client.session().await.unwrap());
    let call = client.clone().call("core.ping", ());
    send_static(&call);
    assert_eq!(call.method(), "core.ping");
    assert_eq!(call.params().unwrap(), &json!([]));
    assert_eq!(fake.received().len(), 2);
    assert_eq!(call.send().await.unwrap(), "pong");

    assert_wire_log(&fake.received());
    client.close().await;
    assert_eq!(
        fake.received().last(),
        Some(&Received::Close(Some((1000, String::new()))))
    );
    assert!(matches!(
        client.call("core.ping", ()).send().await,
        Err(Error::ClientClosed)
    ));
}

fn assert_admin_session(session: &Session) {
    assert_eq!(session.username, "rs-admin");
    assert!(session.roles.contains("ACCOUNT_READ"));
    assert!(session.is_full_admin());
    assert!(session.may_call("core.ping"));
    assert!(session.may_subscribe("pool.query"));
}

fn assert_wire_log(log: &[Received]) {
    let [
        Received::Upgrade { path, headers },
        Received::Text(login),
        Received::Text(ping),
    ] = log
    else {
        panic!("expected an upgrade, a login and a raw call");
    };
    assert_eq!(path, "/api/v25.10.5");
    assert!(headers.iter().any(|(key, val)| key == "user-agent"
        && val == concat!("truenas-core/", env!("CARGO_PKG_VERSION")).as_bytes()));
    assert!(
        !headers
            .iter()
            .any(|(key, _)| key == "origin" || key == "sec-websocket-extensions")
    );
    assert_eq!(
        login,
        &json!({"jsonrpc":"2.0","id":1,"method":"auth.login_ex","params":[{
            "mechanism":"API_KEY_PLAIN","username":"rs-admin","api_key":"test-key","login_options":{"user_info":true}
        }]})
    );
    assert_eq!(
        ping,
        &json!({"jsonrpc":"2.0","id":2,"method":"core.ping","params":[]})
    );
}

#[test]
fn redact_masks_the_api_key_in_values_and_map_keys() {
    let mut data = json!({"client-secret-key": "uses client-secret-key", "https://u:pw@h": "x"});
    SecretScrubber::from("client-secret-key").scrub_json(&mut data);
    assert_eq!(
        data,
        json!({"********": "uses ********", "https://u:pw@h": "x"})
    );
}

#[tokio::test(start_paused = true)]
async fn first_call_in_memory() {
    let fake = Fake::default();
    fake.answer("core.ping", json!("pong"));
    let client = memory(builder("wss://nas.example"), &fake).await.unwrap();
    first_call(&client, &fake).await;
}

#[tokio::test]
async fn first_call_over_tls() {
    let fake = Fake::default();
    fake.answer("core.ping", json!("pong"));
    let server = fake.listen(Leaf::Loopback).await.unwrap();
    let ca = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(ca.path(), server.ca_pem).unwrap();
    let client = builder(&server.base_url)
        .trust(Trust::ca_file(ca.path()).unwrap())
        .connect()
        .await
        .unwrap();
    first_call(&client, &fake).await;
    server.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn generated_ca_still_checks_name_and_expiry() {
    for leaf in [Leaf::OtherHost, Leaf::Expired] {
        let fake = Fake::default();
        let server = fake.listen(leaf).await.unwrap();
        let result = builder(&server.base_url)
            .trust(Trust::CaPem(server.ca_pem))
            .connect()
            .await;
        let Err(error) = result else {
            panic!("accepted invalid certificate")
        };
        let Error::UntrustedCertificate {
            host,
            reason,
            sha256,
            sha1,
            names,
        } = &error
        else {
            panic!("expected certificate details: {error}");
        };
        assert_eq!(host, "127.0.0.1");
        let (name, failure) = match leaf {
            Leaf::OtherHost => ("other.invalid", "not valid for name"),
            Leaf::Expired => ("127.0.0.1", "expired"),
            Leaf::Loopback
            | Leaf::SelfSignedLocalhost
            | Leaf::WrongSigningKey
            | Leaf::MalformedNames => {
                panic!("expected a CA-issued invalid leaf")
            }
        };
        assert!(reason.to_lowercase().contains(failure), "{reason}");
        assert!(names.iter().any(|n| n == name));
        assert_leaf_fingerprints(&server.leaf_der, sha256, sha1);
        let message = error.report().message;
        for detail in [
            host.as_str(),
            reason,
            &sha256.to_string(),
            sha1.as_ref(),
            name,
            "tls.fingerprint",
            "tls.ca_file",
        ] {
            assert!(message.contains(detail), "{message}");
        }
        assert!(server.task.await.unwrap().is_err());
        assert_eq!(fake.received(), []);
    }
}

/// Connects with `key` to a server whose certificate names another host.
async fn certificate_for_another_host(key: &str) -> Error {
    let server = Fake::default().listen(Leaf::OtherHost).await.unwrap();
    let result = Client::builder(&server.base_url, "rs-admin", key)
        .trust(Trust::CaPem(server.ca_pem))
        .connect()
        .await;
    server.task.await.unwrap().unwrap_err();
    result.map(drop).unwrap_err()
}

#[tokio::test]
async fn rejected_certificate_masks_the_api_key_in_host_names_and_reason() {
    let masked = certificate_for_another_host("127.0.0.1").await;
    assert!(
        matches!(&masked, Error::UntrustedCertificate { host, .. } if host == "********"),
        "{masked}"
    );

    let key = "other.invalid";
    let error = certificate_for_another_host(key).await;
    let Error::UntrustedCertificate { names, reason, .. } = &error else {
        panic!("expected an untrusted certificate: {error}");
    };
    assert!(names.iter().any(|name| name == "********"));
    assert!(reason.contains("********"), "{reason}");
    for message in [error.to_string(), error.report().message] {
        assert!(!message.contains(key), "{message}");
        assert!(message.contains("********"), "{message}");
    }
}

#[tokio::test]
async fn rejected_leaf_with_unreadable_names_reports_both_fingerprints() {
    let fake = Fake::default();
    let server = fake.listen(Leaf::MalformedNames).await.unwrap();
    let (_, certificate) = x509_parser::parse_x509_certificate(&server.leaf_der).unwrap();
    certificate.subject_alternative_name().unwrap_err();

    let Err(error) = builder(&server.base_url)
        .trust(Trust::CaPem(server.ca_pem))
        .connect()
        .await
    else {
        panic!("accepted a certificate with a malformed name");
    };
    let Error::UntrustedCertificate {
        host,
        reason,
        sha256,
        sha1,
        names,
    } = error
    else {
        panic!("expected certificate details: {error}");
    };
    assert_eq!(host, "127.0.0.1");
    assert!(reason.contains("BadEncoding"), "{reason}");
    assert_leaf_fingerprints(&server.leaf_der, &sha256, &sha1);
    assert_eq!(names, [] as [String; 0]);
    server.task.await.unwrap().unwrap_err();
    assert_eq!(fake.received(), []);
}

const PLAIN_HTTP_ERROR: &str =
    "use https:// or wss:// because TrueNAS would revoke the API key over plain HTTP";
const INVALID_ADDRESS_ERROR: &str =
    "expected an https:// or wss:// address without credentials, path, query or fragment";

#[tokio::test(start_paused = true)]
async fn invalid_addresses_never_dial() {
    let fake = Fake::default();
    for (url, expected) in [
        ("http://nas", PLAIN_HTTP_ERROR),
        ("ws://nas", PLAIN_HTTP_ERROR),
        ("https://nas/api", INVALID_ADDRESS_ERROR),
        ("https://nas/a/..", INVALID_ADDRESS_ERROR),
        ("https://a@nas", INVALID_ADDRESS_ERROR),
        ("wss://nas/?key=a", INVALID_ADDRESS_ERROR),
        ("https://nas#frag", INVALID_ADDRESS_ERROR),
        ("https://", INVALID_ADDRESS_ERROR),
    ] {
        assert!(
            matches!(
                memory(builder(url), &fake).await,
                Err(Error::InvalidConnection(message)) if message == expected
            ),
            "{url}"
        );
    }
    assert_eq!(fake.received(), []);
}

#[test]
fn builder_preserves_plain_http_revocation_error() {
    for address in ["http://nas", "ws://nas"] {
        assert!(
            matches!(
                builder(address).connect_lazy(),
                Err(Error::InvalidConnection(PLAIN_HTTP_ERROR))
            ),
            "{address}"
        );
    }
}

#[test]
fn base_url_builder_accepts_pre_validated_address() {
    let base_url: BaseUrl = "https://nas".parse().unwrap();
    base_url
        .builder("rs-admin", "test-key")
        .connect_lazy()
        .unwrap();
}

#[test]
fn endpoint_rejects_userinfo() {
    for address in ["https://u:p@h", "https://u@h", "wss://u:p@h"] {
        assert!(matches!(
            builder(address).connect_lazy(),
            Err(Error::InvalidConnection(INVALID_ADDRESS_ERROR))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn version_selects_upgrade_path_and_unsuccessful_login_returns_no_client() {
    for (version, path) in [
        (ApiVersion::current(), "/api/current"),
        (ApiVersion::exact("v27.0.0").unwrap(), "/api/v27.0.0"),
    ] {
        let fake = Fake::default();
        fake.answer("auth.login_ex", rejected_login());
        assert!(matches!(
            memory(builder("https://nas:8443/").api_version(version), &fake).await,
            Err(Error::LoginFailed(LoginFailure::Rejected))
        ));
        assert!(
            matches!(&fake.received()[0], Received::Upgrade { path: actual, .. } if actual == path)
        );
    }
}

/// The refusal of a wrong key.
fn rejected_login() -> Value {
    json!({"response_type": "AUTH_ERR"})
}

/// The refusal of a key past its `expires_at`.
fn expired_login() -> Value {
    json!({"response_type": "EXPIRED"})
}

/// The refusal of a user without privileges on `/api/current` of 27.0.0-RC.1.
fn denied_login() -> Value {
    json!({"response_type": "DENIED"})
}

/// The rate-limit refusal, reduced to the fields the client reads.
fn rate_limited_login() -> Value {
    json!({"code": -32001, "data": {"error": 16, "errname": "EBUSY", "extra": null}})
}

/// Live test `logged_out_call_error` checks the post-logout codes, errname, null extra
/// and string reason. The wording of the reason here is test data.
fn ended_session() -> Value {
    json!({"code": -32001, "message": "Method call error", "data": {
        "error": 207, "errname": "ENOTAUTHENTICATED",
        "reason": "[ENOTAUTHENTICATED] Log in before calling this method.", "extra": null
    }})
}

/// A read-only login, reduced to the members and allowlist entries the client reads.
fn readonly_login() -> Value {
    json!({"response_type":"SUCCESS","user_info":{
        "pw_name":"rs-readonly","privilege":{"roles":{"$set":["READONLY_ADMIN"]},
            "allowlist":[{"method":"CALL","resource":"app.available"},{"method":"SUBSCRIBE","resource":"pool.query"}]}}})
}

#[tokio::test(start_paused = true)]
async fn terminal_login_outcomes_explain_the_failure_and_block_later_calls() {
    for (result, path, failure, explanation) in [
        (
            rejected_login(),
            "/api/v25.10.5",
            LoginFailure::Rejected,
            "TrueNAS does not distinguish a wrong key, a wrong username, a deleted or revoked key, or a user without an administrative role",
        ),
        (
            expired_login(),
            "/api/v25.10.5",
            LoginFailure::Expired,
            "the key passed its expiry date or TrueNAS just revoked it because a proxy forwarded the login over plain HTTP. Check the key's revoke reason in TrueNAS",
        ),
        (
            denied_login(),
            "/api/current",
            LoginFailure::Denied,
            "denied",
        ),
    ] {
        let fake = Fake::default();
        fake.answer("auth.login_ex", result);
        let (stream, peer) = fake.in_memory();
        let (socket, _) = tokio_tungstenite::client_async(format!("ws://nas{path}"), stream)
            .await
            .unwrap();
        let connection = Connection::start(socket, "test-key".into(), Arc::default());
        let handle = connection.clone();
        let params = json!([{"mechanism": "API_KEY_PLAIN", "username": "rs-admin",
            "api_key": "test-key", "login_options": {"user_info": true}}]);

        for error in [
            connection.login(params.clone()).await.unwrap_err(),
            handle
                .request("core.ping".into(), json!([]), None)
                .await
                .unwrap_err(),
            handle.login(params).await.unwrap_err(),
        ] {
            assert!(matches!(&error, Error::LoginFailed(actual) if actual == &failure));
            assert!(error.report().message.contains(explanation));
            assert!(!error.is_retryable());
            assert_eq!(error.retry_after(), None);
            assert!(!error.outcome_unknown());
        }
        peer.await.unwrap().unwrap();
        assert!(matches!(&fake.received()[..], [
            Received::Upgrade { .. }, Received::Text(login), Received::Close(_)
        ] if login["method"] == "auth.login_ex"));
    }
}

/// Test fault: a SCRAM response type arrives in an `API_KEY_PLAIN` login.
#[tokio::test(start_paused = true)]
async fn unrecognised_login_response_is_quoted() {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "SCRAM_RESPONSE"}));
    let Err(error) = memory(
        builder("https://nas").api_version(ApiVersion::current()),
        &fake,
    )
    .await
    else {
        panic!("expected an unrecognised login response");
    };
    assert!(
        matches!(&error, Error::LoginFailed(LoginFailure::Other(value)) if value == "SCRAM_RESPONSE")
    );
    assert_eq!(error.report().message, "login failed (\"SCRAM_RESPONSE\")");
    assert!(!error.is_retryable());
    assert_eq!(error.retry_after(), None);
    assert!(!error.outcome_unknown());
}

#[tokio::test(start_paused = true)]
async fn rate_limited_login_returns_a_hint_without_waiting_or_retrying() {
    let fake = Fake::default();
    fake.answer_error("auth.login_ex", rate_limited_login());
    let start = Instant::now();
    let Err(error) = memory(builder("https://nas"), &fake).await else {
        panic!("expected a rate-limited login");
    };
    assert!(
        matches!(error, Error::RateLimited { retry_after } if retry_after == Duration::from_secs(60))
    );
    assert!(error.is_retryable());
    assert_eq!(error.retry_after(), Some(Duration::from_secs(60)));
    assert!(!error.outcome_unknown());
    assert_eq!(
        error.report().message,
        "login rate limited; retry after 60s. TrueNAS allows 20 logins a minute from one address, shared with everything else at that address"
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(
        matches!(&fake.received()[..], [Received::Upgrade { .. }, Received::Text(login), ..]
        if login["method"] == "auth.login_ex")
    );
    assert_eq!(
        fake.received()
            .iter()
            .filter(|item| matches!(item, Received::Text(_)))
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn ended_session_loses_the_connection_without_replaying_pending_calls() {
    let fake = Fake::default();
    fake.stall("user.query");
    fake.answer_error("auth.me", ended_session());
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let pending = client.call("user.query", ()).send();
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());

    let error = client.call("auth.me", ()).send().await.unwrap_err();
    assert!(matches!(error, Error::SessionEnded));
    assert!(
        error
            .report()
            .message
            .contains("may already have taken effect")
    );
    assert!(!error.is_retryable());
    assert_eq!(error.retry_after(), None);
    assert!(error.outcome_unknown());
    assert!(matches!(
        pending.await,
        Err(Error::ConnectionLost { job: None })
    ));
    assert!(
        matches!(&fake.received()[2..], [Received::Text(query), Received::Text(me)]
        if query["method"] == "user.query" && me["method"] == "auth.me")
    );
    fake.answer("core.ping", json!("pong"));
    assert_eq!(client.call("core.ping", ()).send().await.unwrap(), "pong");
    assert!(
        matches!(&fake.received()[4..], [Received::Upgrade { .. }, Received::Text(login), Received::Text(ping)]
        if login["method"] == "auth.login_ex" && login["id"] == 4 && ping["id"] == 5 && ping["method"] == "core.ping")
    );
}

#[tokio::test(start_paused = true)]
async fn calls_own_their_arguments_and_use_server_privileges_only_for_inspection() {
    let fake = Fake::default();
    fake.answer("auth.login_ex", readonly_login());
    fake.answer("core.ping", json!("pong"));
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let session = client.session().await.unwrap();
    assert_eq!(session.username, "rs-readonly");
    assert!(!session.is_full_admin());
    assert!(session.may_call("app.available"));
    assert!(!session.may_call("pool.query"));
    assert!(session.may_subscribe("pool.query"));
    assert!(!session.may_subscribe("app.available"));
    assert!(!session.may_call("core.ping"));

    let typed = client.call("core.ping", ()).decode::<String>();
    send_static(&typed);
    assert_eq!(typed.send().await.unwrap(), "pong");
    assert_eq!(
        client
            .call("core.ping", ())
            .decode::<bool>()
            .raw()
            .send()
            .await
            .unwrap(),
        json!("pong")
    );
    assert!(matches!(
        client.call("core.ping", ()).decode::<bool>().send().await,
        Err(Error::UnexpectedResponse { method: Some(method), field: None }) if method == "core.ping"
    ));

    let before = fake.received().len();
    assert!(matches!(
        client.call("core.ping", json!({})).send().await,
        Err(Error::InvalidParams)
    ));
    drop(client.call("discarded", ()));
    assert_eq!(fake.received().len(), before);
    let args = (json!([]), None::<u32>);
    let call = client.call("user.query", args);
    assert_eq!(call.params().unwrap(), &json!([[]]));
    assert!(matches!(
        call.send().await,
        Err(Error::MethodUnavailable { code: -32601, method }) if method == "user.query"
    ));
    assert_eq!(
        fake.received().last(),
        Some(&Received::Text(
            json!({"jsonrpc":"2.0","id":5,"method":"user.query","params":[[]]})
        ))
    );
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn raw_previews_match_wire_without_preflight_or_class_refusal() {
    let fake = Fake::default();
    let client = memory(builder("wss://nas.example"), &fake).await.unwrap();

    for (method, args, params, assigned) in [
        (
            "pool.snapshot.delete",
            (json!("tank/rs18-ds@rs18-snap2"), None::<Value>),
            json!(["tank/rs18-ds@rs18-snap2"]),
            Some(MethodClass::Destructive),
        ),
        (
            "zfs.resource.snapshot.query",
            (json!([["email", "=", null]]), None),
            json!([[["email", "=", null]]]),
            None,
        ),
    ] {
        assert_eq!(MethodClass::lookup(method), assigned);
        let before = fake.received();
        let call = client.call(method, args);
        assert_eq!(call.class(), MethodClass::Destructive);
        let preview = call.preview().await.unwrap();
        assert_eq!(preview.method, method);
        assert_eq!(preview.params, params);
        assert_eq!(preview.class, call.class());
        assert_eq!(preview.at_stake, [] as [String; 0]);
        assert_eq!(
            preview.to_string(),
            format!("{method} (destructive)\n{params}")
        );
        assert_eq!(
            serde_json::to_value(&preview).unwrap(),
            json!({"method":method,"params":params,"class":"destructive","at_stake":[]})
        );
        assert_eq!(fake.received(), before);

        assert!(matches!(
            call.send().await,
            Err(Error::MethodUnavailable { code: -32601, method: unavailable })
                if unavailable == method
        ));
        let log = fake.received();
        assert!(
            matches!(log.strip_prefix(before.as_slice()), Some([Received::Text(sent)])
            if sent["method"] == preview.method && sent["params"] == preview.params)
        );
    }
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn invalid_raw_arguments_cannot_be_previewed() {
    let fake = Fake::default();
    let client = memory(builder("wss://nas.example"), &fake).await.unwrap();
    let before = fake.received();
    let call = client.call("core.ping", json!({}));
    assert_eq!(call.class(), MethodClass::Read);
    assert!(matches!(call.preview().await, Err(Error::InvalidParams)));
    assert_eq!(fake.received(), before);
    client.close().await;
}

/// 27.0.0-RC.1's answer for a method missing from the pinned API version. The reason is reworded.
fn unavailable_answer() -> Value {
    json!({
        "code": -32001, "message": "Method call error",
        "data": {"error": 201, "errname": "ENOMETHOD",
            "reason": "[ENOMETHOD] The 'query' method is unavailable in 'zfs.resource.snapshot'",
            "extra": null, "trace": {"class": "MethodNotFoundError"}}
    })
}

/// 27.0.0-RC.1's answer to a read-only key creating a dataset. The reason is reworded.
fn unauthorized_answer() -> Value {
    json!({
        "code": -32001, "message": "Method call error",
        "data": {"error": 13, "errname": "EACCES", "reason": "[EACCES] Access is not permitted",
            "extra": null, "trace": {"class": "CallError"}}
    })
}

/// 25.10.8's answer to a duplicate snapshot. The reason is reworded.
fn duplicate_snapshot_answer() -> Value {
    json!({
        "code": -32001, "message": "Method call error",
        "data": {"error": 17, "errname": "EEXIST",
            "reason": "[EEXIST] Snapshot creation failed for tank/rs18-ds@rs18-snap2: snapshot 'tank/rs18-ds@rs18-snap2' cannot be created because the dataset already exists",
            "extra": null, "trace": {"class": "CallError"}}
    })
}

/// 27.0.0-RC.1's answer to a duplicate snapshot. The reason is reworded.
fn invalid_snapshot_answer() -> Value {
    json!({
        "code": -32602, "message": "Invalid params",
        "data": {"error": 22, "errname": "EINVAL",
            "reason": "[EEXIST] pool.snapshot.create: rs18-snap2 is already present.",
            "extra": [["pool.snapshot.create", "rs18-snap2 is already present.", 17]],
            "trace": {"class": "ValidationError"}}
    })
}

#[tokio::test(start_paused = true)]
async fn classifies_method_unavailable_and_not_authorized() {
    let fake = Fake::default();
    fake.answer_error("zfs.resource.snapshot.query", unavailable_answer());
    fake.answer_error("pool.dataset.create", unauthorized_answer());
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    for (name, original_code) in [
        ("no.such_method", -32601),
        ("zfs.resource.snapshot.query", -32001),
    ] {
        let error = client.call(name, ()).send().await.unwrap_err();
        assert!(matches!(&error, Error::MethodUnavailable { method, code }
            if method == name && *code == original_code));
        assert!(error.report().message.contains(name));
    }
    let error = client
        .call("pool.dataset.create", ())
        .send()
        .await
        .unwrap_err();
    assert!(matches!(&error, Error::NotAuthorized { method } if method == "pool.dataset.create"));
    assert_eq!(
        error.report().message,
        "pool.dataset.create: not authorised"
    );
    assert!(!error.is_retryable());
    assert_eq!(error.retry_after(), None);
    assert!(!error.outcome_unknown());
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn api_error_preserves_the_server_reason_without_copying_arguments() {
    let fake = Fake::default();
    fake.answer_error("pool.snapshot.create", duplicate_snapshot_answer());
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let marker = "caller-argument-marker";
    let error = client
        .call(
            "pool.snapshot.create",
            [json!({"dataset":"tank/rs18-ds","name":marker})],
        )
        .send()
        .await
        .unwrap_err();
    let Error::Api(api) = &error else {
        panic!("expected an Api error: {error:?}");
    };
    assert_eq!(api.method(), "pool.snapshot.create");
    assert_eq!(api.code(), Some(-32001));
    assert_eq!(api.errname(), Some("EEXIST"));
    assert_eq!(api.errno(), Some(17));
    assert_eq!(api.extra(), Some(&Value::Null));
    assert!(api.fields().is_empty());
    let reason = "[EEXIST] Snapshot creation failed for tank/rs18-ds@rs18-snap2: snapshot 'tank/rs18-ds@rs18-snap2' cannot be created because the dataset already exists";
    assert_eq!(api.reason(), reason);
    assert_eq!(error.report().message, api.to_string());
    assert_eq!(
        error.to_string(),
        format!("pool.snapshot.create: {reason} [EEXIST]")
    );
    assert!(!format!("{error:?}").contains(marker));
    assert!(!format!("{error:?}").contains("CallError"));
    assert!(matches!(fake.received().last(), Some(Received::Text(sent))
        if sent["params"] == json!([{"dataset":"tank/rs18-ds","name":marker}])));
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn invalid_arguments_redacts_the_key_in_the_reason_fields_and_extra() {
    let fake = Fake::default();
    fake.answer_error("pool.snapshot.create", invalid_snapshot_answer());
    // Use the value present in the saved reply as this connection's test key.
    let client = memory(
        Client::builder("https://nas", "rs-admin", "rs18-snap2"),
        &fake,
    )
    .await
    .unwrap();
    let error = client
        .call("pool.snapshot.create", ())
        .send()
        .await
        .unwrap_err();
    let Error::InvalidArguments(api) = &error else {
        panic!("expected an InvalidArguments error: {error:?}");
    };
    assert_eq!(api.code(), Some(-32602));
    assert_eq!(api.errname(), Some("EINVAL"));
    assert_eq!(api.errno(), Some(22));
    assert_eq!(
        api.reason(),
        "[EEXIST] pool.snapshot.create: ******** is already present."
    );
    assert_eq!(error.report().message, api.to_string());
    let [crate::ArgumentError(path, message, errno)] = api.fields() else {
        panic!("expected exactly one validation entry");
    };
    assert_eq!(
        (path.as_deref(), message.as_str(), *errno),
        (
            Some("pool.snapshot.create"),
            "******** is already present.",
            17
        )
    );
    assert_eq!(
        api.extra(),
        Some(&json!([[
            "pool.snapshot.create",
            "******** is already present.",
            17
        ]]))
    );
    assert_eq!(
        error.to_string(),
        format!("pool.snapshot.create: {} [EINVAL]", api.reason())
    );
    let debug = format!("{error:?}");
    assert!(!debug.contains("rs18-snap2"));
    assert!(!debug.contains("ValidationError"));
    assert!(!debug.contains("extra"));
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn login_has_its_own_twenty_second_allowance() {
    let fake = Fake::default();
    fake.stall("auth.login_ex");
    let start = Instant::now();
    let client = memory(
        builder("https://nas").connect_timeout(Duration::from_secs(1)),
        &fake,
    )
    .await;
    assert!(matches!(client, Err(Error::LoginTimeout)));
    assert_eq!(start.elapsed(), Duration::from_secs(20));
    assert!(
        matches!(&fake.received()[1], Received::Text(login) if login["method"] == "auth.login_ex")
    );
}

#[tokio::test(start_paused = true)]
async fn pending_call_does_not_block_other_handles_or_close() {
    let fake = Fake::default();
    fake.stall("user.query");
    fake.answer("core.ping", json!("pong"));
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let call = client.call("user.query", ());
    let pending = call.send();
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert_eq!(client.call("core.ping", ()).send().await.unwrap(), "pong");
    let log = fake.received();
    assert!(
        matches!(&log[2..], [Received::Text(query), Received::Text(ping)]
        if query["id"] == 2 && query["method"] == "user.query" && ping["id"] == 3 && ping["method"] == "core.ping")
    );
    client.close().await;
    let error = pending.await.unwrap_err();
    assert!(matches!(
        error,
        Error::CallInterrupted {
            reason: crate::Interruption::ClientClosed
        }
    ));
    assert!(error.outcome_unknown());
}

#[tokio::test(start_paused = true)]
async fn close_tells_sent_calls_from_calls_still_waiting_for_a_slot() {
    let fake = Fake::default();
    fake.stall("user.query");
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let mut calls: Vec<_> = (0..=20)
        .map(|_| Box::pin(client.call("user.query", ()).send()))
        .collect();
    for call in &mut calls {
        assert!(futures_util::poll!(call).is_pending());
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    let sent = fake
        .received()
        .iter()
        .filter(|frame| matches!(frame, Received::Text(call) if call["method"] == "user.query"))
        .count();
    assert_eq!(sent, 20);

    client.close().await;
    let waiting = calls.pop().unwrap().await.unwrap_err();
    assert!(matches!(waiting, Error::ClientClosed));
    assert!(!waiting.outcome_unknown());
    for call in calls {
        assert!(matches!(
            call.await,
            Err(Error::CallInterrupted {
                reason: crate::Interruption::ClientClosed
            })
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn last_handle_closes_the_socket() {
    let fake = Fake::default();
    let (stream, peer) = fake.in_memory();
    let stream = Mutex::new(Some(stream));
    let client = builder("https://nas")
        .connect_with(move |_| std::future::ready(Ok(stream.lock().unwrap().take().unwrap())))
        .await
        .unwrap();
    let unsent = client.call("core.ping", ());
    drop(client);
    assert_eq!(fake.received().len(), 2);
    drop(unsent);
    peer.await.unwrap().unwrap();
    assert_eq!(
        fake.received().last(),
        Some(&Received::Close(Some((1000, String::new()))))
    );
}

fn leaf_hash(
    algorithm: &'static aws_lc_rs::digest::Algorithm,
    der: &[u8],
    separator: &str,
) -> String {
    aws_lc_rs::digest::digest(algorithm, der)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(separator)
}

fn assert_leaf_fingerprints(der: &[u8], sha256: &crate::Fingerprint, sha1: &str) {
    assert_eq!(
        sha256.to_string(),
        leaf_hash(&aws_lc_rs::digest::SHA256, der, "")
    );
    assert_eq!(
        sha1,
        leaf_hash(&aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY, der, "")
    );
}

fn configured(base_url: &str) -> ClientBuilder {
    builder(base_url)
        .connect_timeout(Duration::from_secs(4))
        .call_timeout(Duration::from_secs(2))
}

#[tokio::test]
async fn configuration_trusts_ecdsa_fingerprint_despite_name_chain_or_expiry() {
    for leaf in [Leaf::SelfSignedLocalhost, Leaf::OtherHost, Leaf::Expired] {
        let fake = Fake::default();
        let server = fake.listen(leaf).await.unwrap();
        let pin = leaf_hash(&aws_lc_rs::digest::SHA256, &server.leaf_der, ":").to_uppercase();
        let client = configured(&server.base_url)
            .trust(Trust::Fingerprint(pin.parse().unwrap()))
            .api_version(ApiVersion::current())
            .connect()
            .await
            .unwrap();
        assert!(
            matches!(&fake.received()[..], [Received::Upgrade { path, .. }, Received::Text(login)]
            if path == "/api/current" && login["params"][0]["username"] == "rs-admin" && login["params"][0]["api_key"] == "test-key")
        );
        client.close().await;
        server.task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn trusted_fingerprint_rejects_wrong_handshake_signature_before_login() {
    let fake = Fake::default();
    let server = fake.listen(Leaf::WrongSigningKey).await.unwrap();
    let pin = leaf_hash(&aws_lc_rs::digest::SHA256, &server.leaf_der, "")
        .parse()
        .unwrap();
    let Err(Error::CannotConnect { cause, .. }) = builder(&server.base_url)
        .trust(Trust::Fingerprint(pin))
        .connect()
        .await
    else {
        panic!("expected the TLS handshake to fail with a bad signature")
    };
    assert!(
        matches!(
            cause.get_ref().and_then(|err| err.downcast_ref()),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::BadSignature
            ))
        ),
        "{cause}"
    );
    assert!(server.task.await.unwrap().is_err());
    assert_eq!(fake.received(), []);
}

#[tokio::test]
async fn trusted_fingerprint_rejects_another_leaf_before_upgrade() {
    let fake = Fake::default();
    let server = fake.listen(Leaf::Loopback).await.unwrap();
    let different = fake.listen(Leaf::Loopback).await.unwrap();
    let pin = leaf_hash(&aws_lc_rs::digest::SHA256, &different.leaf_der, "")
        .parse()
        .unwrap();
    different.task.abort();
    let Err(error) = builder(&server.base_url)
        .trust(Trust::Fingerprint(pin))
        .connect()
        .await
    else {
        panic!("accepted another leaf")
    };
    assert!(
        matches!(error, Error::UntrustedCertificate { reason, sha256, .. }
        if reason.contains("does not match") && sha256.to_string() == leaf_hash(&aws_lc_rs::digest::SHA256, &server.leaf_der, ""))
    );
    assert!(server.task.await.unwrap().is_err());
    assert_eq!(fake.received(), []);
}

#[test]
fn fingerprint_requires_exactly_64_hex_digits() {
    for invalid in [
        "0".repeat(63),
        "0".repeat(65),
        "x1".repeat(32),
        "a ".repeat(32),
    ] {
        assert!(matches!(
            invalid.parse::<crate::Fingerprint>(),
            Err(Error::InvalidConnection(_))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn redirect_reports_status_and_target_before_login() {
    let fake = Fake::default();
    fake.redirect_upgrade();
    let Err(error) = memory(builder("https://nas"), &fake).await else {
        panic!("expected redirect")
    };
    let location = "https://127.0.0.1:443/api/v25.10.5";
    assert!(
        matches!(&error, Error::Redirected { status: 307, target: Some(target) } if target == location)
    );
    assert!(error.report().message.contains(location));
    assert!(error.report().message.contains("307"));
    assert!(matches!(&fake.received()[..], [Received::Upgrade { .. }]));
}

/// Test fault: the upgrade gets a 302 with a missing, non-text or credential-bearing Location.
async fn send_redirect(peer: tokio::io::DuplexStream, header: &[u8]) {
    let mut peer = BufReader::new(peer);
    let mut line = Vec::new();
    loop {
        line.clear();
        assert_ne!(peer.read_until(b'\n', &mut line).await.unwrap(), 0);
        if line == b"\r\n" {
            break;
        }
    }
    let peer = peer.get_mut();
    peer.write_all(b"HTTP/1.1 302 Found\r\n").await.unwrap();
    peer.write_all(header).await.unwrap();
    peer.write_all(b"\r\n").await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn redirect_location_variants_are_not_retryable() {
    let cases = [
        (b"".as_slice(), None),
        (b"Location: https://nas/\xff\r\n".as_slice(), None),
        (
            b"Location: https://nas/api/current?token=private-value\r\n".as_slice(),
            Some("https://nas/api/current?token=private-value"),
        ),
    ];
    for (header, expected_target) in cases {
        let error = upgrade_redirect(builder("https://nas"), header).await;
        assert!(
            matches!(&error, Error::Redirected { status: 302, target }
            if target.as_deref() == expected_target),
            "{error}"
        );
        assert!(!error.is_retryable());
        assert_eq!(error.retry_after(), None);
        let target = expected_target.map_or_else(String::new, |target| format!(" to {target}"));
        assert_eq!(
            error.report().message,
            format!(
                "the server answered with a redirect (HTTP 302){target}; redirects are not followed, so check the URL and any reverse proxy"
            )
        );
    }
}

async fn upgrade_redirect(builder: ClientBuilder, header: &[u8]) -> Error {
    let (client, peer) = tokio::io::duplex(4096);
    let client = Mutex::new(Some(client));
    let connect = builder
        .connect_with(move |_| std::future::ready(Ok(client.lock().unwrap().take().unwrap())));
    let (result, ()) = tokio::join!(connect, send_redirect(peer, header));
    let Err(error) = result else {
        panic!("expected redirect");
    };
    error
}

const REDIRECT_API_KEY: &str = r#"hunter2"&tail"#;
const REDIRECT_KEY_FORMS: [(&str, &str); 3] = [
    ("raw", REDIRECT_API_KEY),
    ("JSON-escaped", r#"hunter2\"&tail"#),
    ("form-encoded", "hunter2%22%26tail"),
];

#[tokio::test]
async fn raw_and_typed_calls_return_data_as_sent() {
    let (fake, client) = setup().await;
    let row = json!({"description":"password=hunter2 https://u:pw@nas", "password":"hunter2",
        "url":"https://u:pw@nas", "Authorization":"Bearer abc"});
    fake.answer("core.get_jobs", json!([row]));
    assert_eq!(
        client.call("core.get_jobs", ()).send().await.unwrap(),
        json!([row])
    );
    let mut record = truenas_fake::jobs::job_with_sensitive_result("test-key").unwrap();
    record["progress"]["description"] = row["description"].clone();
    record["result"] = row.clone();
    fake.answer("core.get_jobs", json!([record]));
    let job = client.jobs().get(crate::JobId::from(854)).await.unwrap();
    assert_eq!(
        job.progress
            .as_ref()
            .and_then(|progress| progress.description.as_deref()),
        row["description"].as_str()
    );
    assert_eq!(job.result.as_ref(), Some(&row));
}

#[test]
fn upgrade_failure_scrubs_key_with_context() {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let error = upgrade_error(
        WsError::Utf8("password=hunter2 a%22b%26c end".into()),
        &SecretScrubber::from(r#"a"b&c"#),
    );
    assert!(
        error.to_string().contains("password=hunter2 ******** end"),
        "{error}"
    );
}

#[test]
fn upgrade_io_failure_preserves_kind_and_masks_all_key_forms() {
    let error = upgrade_error(
        io::Error::new(
            io::ErrorKind::InvalidData,
            r#"bad peer: a"b&c a\"b&c a%22b%26c"#,
        )
        .into(),
        &SecretScrubber::from(r#"a"b&c"#),
    );
    let Error::CannotConnect { cause, .. } = error else {
        panic!("expected a transport error");
    };
    assert_eq!(cause.kind(), io::ErrorKind::InvalidData);
    assert_eq!(cause.to_string(), "bad peer: ******** ******** ********");
}

#[test]
fn api_error_preserves_reason_except_for_key_forms() {
    let error = Error::from_rpc(
        "disk.query",
        json!({"code":-32001,"data":{
            "reason":r#"password=hunter2 a"b&c a\"b&c a%22b%26c end"#
        }}),
        &SecretScrubber::from(r#"a"b&c"#),
    );
    let expected = "password=hunter2 ******** ******** ******** end";
    assert_eq!(error.report().message, format!("disk.query: {expected}"));
    assert!(error.to_string().ends_with(expected), "{error}");
}

async fn assert_redirect_scrubs_key(
    status: u16,
    redirect: impl AsyncFn(ClientBuilder, String) -> Error,
) {
    let mut leaked = Vec::new();
    for (form, representation) in REDIRECT_KEY_FORMS {
        let header = format!("Location: https://nas/{representation}/api\r\n");
        let builder = Client::builder("https://nas", "rs-admin", REDIRECT_API_KEY);
        let error = redirect(builder, header).await;
        let Error::Redirected {
            status: actual,
            target: Some(target),
        } = &error
        else {
            panic!("expected a redirect with a target for the {form} case");
        };
        assert_eq!(*actual, status);
        let display = error.to_string();
        let report_message = error.report().message;
        for (output, text) in [
            ("target", target.as_str()),
            ("Display", display.as_str()),
            ("report.message", report_message.as_str()),
        ] {
            if REDIRECT_KEY_FORMS.iter().any(|(_, key)| text.contains(key)) {
                leaked.push((form, output));
            }
        }
    }
    assert!(leaked.is_empty(), "API key survived in {leaked:?}");
}

#[tokio::test(start_paused = true)]
async fn upgrade_redirect_scrubs_api_key() {
    assert_redirect_scrubs_key(302, async |builder, header| {
        upgrade_redirect(builder, header.as_bytes()).await
    })
    .await;
}

#[tokio::test]
async fn missing_pinned_version_checks_once_over_the_same_tls_trust() {
    let fake = Fake::default();
    fake.missing_version();
    let server = fake.listen(Leaf::SelfSignedLocalhost).await.unwrap();
    let pin = leaf_hash(&aws_lc_rs::digest::SHA256, &server.leaf_der, "")
        .parse()
        .unwrap();
    let Err(error) = builder(&server.base_url)
        .trust(Trust::Fingerprint(pin))
        .connect()
        .await
    else {
        panic!("expected an unserved API version");
    };
    assert!(
        matches!(&error, Error::ApiVersionNotServed { requested, served }
        if requested == ApiVersion::PINNED && served.as_ref().is_some_and(|served| served == &[
        "v25.04.0", "v25.04.1", "v25.04.2", "v25.10.0", "v25.10.1", "v25.10.2"
        ]))
    );
    assert_eq!(
        error.report().message,
        "This TrueNAS serves API versions up to v25.10.2. truenas-rs asks for v25.10.5, which needs TrueNAS 25.10.6 or later."
    );
    assert!(!error.is_retryable());
    server.task.await.unwrap().unwrap();
    let log = fake.received();
    let [
        Received::Upgrade { path, .. },
        Received::Get { path: get, headers },
    ] = log.as_slice()
    else {
        panic!("expected exactly one upgrade and one versions GET: {log:?}");
    };
    assert_eq!(path, "/api/v25.10.5");
    assert_eq!(get, "/api/versions");
    assert_eq!(
        headers,
        &[
            (
                "host".to_owned(),
                server
                    .base_url
                    .trim_start_matches("https://")
                    .as_bytes()
                    .to_vec()
            ),
            ("connection".to_owned(), b"close".to_vec()),
        ]
    );
}

/// The example versions are the ones 27.0.0-RC.1 serves.
/// Live test `versions_http_response` checks the 200 status, JSON content type, content length,
/// connection close and string array used in the first response.
/// Test fault: the peer omits the headers or returns an object instead of a version list.
/// A complete list delimited by connection close is accepted. An object reports the
/// versions as unavailable.
#[tokio::test(start_paused = true)]
async fn served_versions_read_is_fresh_and_unauthenticated() {
    let (fake, client) = setup().await;
    let body = r#"["v27.0.0","v25.10.5"]"#;
    for head in [
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ),
        "HTTP/1.1 200 OK\r\n\r\n".to_owned(),
    ] {
        fake.answer_versions(format!("{head}{body}").into_bytes());
        assert_eq!(
            client.served_api_versions().await.unwrap(),
            ["v25.10.5", "v27.0.0"]
        );
    }
    fake.answer_versions(b"HTTP/1.1 200 OK\r\n\r\n{}".to_vec());
    assert_eq!(client.served_api_versions().await, None);
    client.close().await;
    assert_eq!(client.served_api_versions().await, None);
    let requests = fake.received();
    let [
        Received::Upgrade { .. },
        Received::Text(_),
        first,
        second,
        third,
        Received::Close(_),
    ] = requests.as_slice()
    else {
        panic!("expected one login, three versions reads and close");
    };
    assert_eq!(first, second);
    assert_eq!(first, third);
    let Received::Get { path, headers } = first else {
        panic!("expected an HTTP GET")
    };
    assert_eq!(path, "/api/versions");
    assert_eq!(
        headers,
        &[
            ("host".into(), b"nas".to_vec()),
            ("connection".into(), b"close".to_vec())
        ]
    );
}

/// Test fault: the versions GET returns a 404, a truncated body, an invalid version or an oversized body.
#[tokio::test(start_paused = true)]
async fn versions_probe_failures_preserve_the_requested_version() {
    let mut oversized = b"HTTP/1.1 200 OK\r\n\r\n[\"v25.10.2\"]".to_vec();
    oversized.resize(64 * 1024 + 1, b' ');
    for response in [
        b"HTTP/1.1 404 Not Found\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\n\r\n[\"v25.10.2\"]".to_vec(),
        b"HTTP/1.1 200 OK\r\n\r\n[\"not a version\"]".to_vec(),
        oversized,
    ] {
        let fake = Fake::default();
        fake.missing_version();
        fake.answer_versions(response);
        let Err(error) = memory(
            builder("https://nas").api_version(ApiVersion::current()),
            &fake,
        )
        .await
        else {
            panic!("expected an unserved API version");
        };
        assert!(
            matches!(&error, Error::ApiVersionNotServed { requested, served: None }
            if requested == "current")
        );
        assert_eq!(
            error.report().message,
            "truenas-rs asks for current. The address may not be a TrueNAS API at all."
        );
        assert!(matches!(
            fake.received().as_slice(),
            [Received::Upgrade { .. }, Received::Get { .. }]
        ));
    }
}

/// Live test `versions_http_response` checks for a content length and no transfer encoding.
/// Test fault: the peer splits the versions list across HTTP chunks.
/// Decoding the chunks lets a valid list still explain which versions the peer serves.
#[tokio::test(start_paused = true)]
async fn versions_probe_decodes_chunks_for_an_exact_override() {
    let fake = Fake::default();
    fake.missing_version();
    let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    let first = r#"["v25.10.2","v25.10.1","v25.10.0","#;
    let last = r#""v25.04.2","v25.04.1","v25.04.0"]"#;
    fake.answer_versions(
        format!(
            "{head}{:x}\r\n{first}\r\n{:x}\r\n{last}\r\n0\r\n\r\n",
            first.len(),
            last.len()
        )
        .into_bytes(),
    );
    let Err(error) = memory(
        builder("https://nas").api_version(ApiVersion::exact("v27.0.0").unwrap()),
        &fake,
    )
    .await
    else {
        panic!("expected an unserved API version");
    };
    assert_eq!(
        error.report().message,
        "This TrueNAS serves API versions up to v25.10.2. truenas-rs asks for v27.0.0."
    );
    assert!(matches!(
        fake.received().as_slice(),
        [Received::Upgrade { path, .. }, Received::Get { .. }] if path == "/api/v27.0.0"
    ));
}

/// Test fault: the versions GET redirects, including with missing or non-text Location.
#[tokio::test(start_paused = true)]
async fn versions_probe_reports_redirects_without_following_them() {
    for (reply, status, target) in [
        (
            b"HTTP/1.1 307 Temporary Redirect\r\nLocation: https://nas/test-key?token=private-value\r\n\r\n".as_slice(),
            307,
            Some("https://nas/********?token=private-value"),
        ),
        (b"HTTP/1.1 304 Not Modified\r\n\r\n".as_slice(), 304, None),
        (b"HTTP/1.1 302 Found\r\nLocation: https://nas/\xff\r\n\r\n".as_slice(), 302, None),
    ] {
        let fake = Fake::default();
        fake.missing_version();
        fake.answer_versions(reply.to_vec());
        let Err(error) = memory(builder("https://nas"), &fake).await else {
            panic!("expected a redirect");
        };
        assert!(matches!(&error, Error::Redirected { status: actual, target: actual_target }
            if *actual == status && actual_target.as_deref() == target), "{error}");
        assert!(error.report().message.contains(&status.to_string()));
        if let Some(target) = target {
            assert!(error.report().message.contains(target));
        }
        assert!(!error.is_retryable());
        assert!(matches!(fake.received().as_slice(), [Received::Upgrade { .. }, Received::Get { .. }]));
    }
}

#[tokio::test(start_paused = true)]
async fn versions_probe_redirect_scrubs_api_key() {
    assert_redirect_scrubs_key(307, async |builder, header| {
        let fake = Fake::default();
        fake.missing_version();
        fake.answer_versions(
            format!("HTTP/1.1 307 Temporary Redirect\r\n{header}\r\n").into_bytes(),
        );
        let Err(error) = memory(builder, &fake).await else {
            panic!("expected a redirect");
        };
        error
    })
    .await;
}

/// Test fault: the peer never answers the versions GET.
/// The connect timeout bounds that request, so the caller still receives the original version error.
#[tokio::test(start_paused = true)]
async fn stalled_versions_probe_uses_the_connect_timeout() {
    let fake = Fake::default();
    fake.missing_version();
    let (silent, _peer) = tokio::io::duplex(4096);
    let streams = Arc::new(Mutex::new([fake.in_memory().0, silent].into_iter()));
    let dial = Arc::clone(&streams);
    let start = Instant::now();
    let duration = Duration::from_secs(2);
    let Err(error) = builder("https://nas")
        .connect_timeout(duration)
        .connect_with(move |_| std::future::ready(Ok(dial.lock().unwrap().next().unwrap())))
        .await
    else {
        panic!("expected the diagnostic to time out");
    };
    assert!(matches!(
        error,
        Error::ApiVersionNotServed { served: None, .. }
    ));
    assert_eq!(start.elapsed(), duration);
    assert!(streams.lock().unwrap().next().is_none());
}

#[tokio::test(start_paused = true)]
async fn config_connect_timeout_spans_dial_and_upgrade() {
    let config = configured("https://nas");
    let (client, _silent_peer) = tokio::io::duplex(4096);
    let start = Instant::now();
    let client = Mutex::new(Some(client));
    let Err(error) = config
        .connect_with(move |_| {
            let client = client.lock().unwrap().take().unwrap();
            async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok(client)
            }
        })
        .await
    else {
        panic!("expected upgrade timeout")
    };
    assert!(
        matches!(error, Error::CannotConnect { ref cause, .. } if cause.kind() == io::ErrorKind::TimedOut)
    );
    assert_eq!(start.elapsed(), Duration::from_secs(4));
}

#[tokio::test(start_paused = true)]
async fn config_call_timeout_applies_to_unanswered_calls() {
    let fake = Fake::default();
    fake.stall("user.query");
    let client = memory(configured("https://nas"), &fake).await.unwrap();
    let start = Instant::now();
    assert!(matches!(
        client.call("user.query", ()).send().await,
        Err(Error::CallTimedOut)
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(2));
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn request_limit_counts_serialized_bytes_and_sends_nothing_on_rejection() {
    let fake = Fake::default();
    // `TrueNAS` rejects an oversized hostname as an invalid argument, so a request that
    // reaches it shows the client did not refuse the size.
    fake.answer_error(
        "core.ping_remote",
        json!({"code": -32602, "message": "Invalid parameters",
            "data": {"errname": "EINVAL", "reason": "Hostname exceeds the permitted length"}}),
    );
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let baseline = fake.received();
    let envelope = json!({
        "jsonrpc": "2.0", "id": 2, "method": "core.ping_remote",
        "params": [{"type": "ICMP", "hostname": "", "timeout": 1}]
    });
    let room = 64 * 1024 - envelope.to_string().len();
    let hostname = format!("{}{}", "é".repeat(room / 2), "a".repeat(room % 2));
    let oversized = client
        .call(
            "core.ping_remote",
            (&json!({"type": "ICMP", "hostname": format!("{hostname}a"), "timeout": 1}),),
        )
        .send()
        .await
        .unwrap_err();
    assert!(matches!(oversized, Error::RequestTooLarge));
    assert!(!oversized.outcome_unknown());
    assert_eq!(fake.received(), baseline);

    let expected = client
        .call(
            "core.ping_remote",
            (&json!({"type": "ICMP", "hostname": hostname, "timeout": 1}),),
        )
        .send()
        .await
        .unwrap_err();
    assert!(matches!(expected, Error::InvalidArguments(_)));
    assert!(
        matches!(&fake.received()[baseline.len()..], [Received::Text(request)] if request.to_string().len() == 64 * 1024)
    );
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn timeout_override_shares_the_connection_and_preserves_the_original_allowance() {
    let fake = Fake::default();
    fake.stall("user.query");
    let client = memory(
        builder("https://nas").call_timeout(Duration::from_secs(7)),
        &fake,
    )
    .await
    .unwrap();
    let short = client.with_call_timeout(Duration::from_secs(2));
    let started = Instant::now();
    let original = client.call("user.query", ()).send();
    tokio::pin!(original);
    assert!(futures_util::poll!(&mut original).is_pending());
    assert!(matches!(
        short.call("user.query", ()).send().await,
        Err(Error::CallTimedOut)
    ));
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert!(matches!(original.await, Err(Error::CallTimedOut)));
    assert_eq!(started.elapsed(), Duration::from_secs(7));
    assert!(
        matches!(&fake.received()[..], [Received::Upgrade { .. }, Received::Text(login),
            Received::Text(long_call), Received::Text(short_call)]
            if login["method"] == "auth.login_ex" && long_call["id"] == 2 && short_call["id"] == 3)
    );
    short.close().await;
    assert!(matches!(
        client.call("user.query", ()).send().await,
        Err(Error::ClientClosed)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_null_id_error_leaves_pending_calls_and_the_connection_intact() {
    let fake = Fake::default();
    fake.answer_with_null_id_error("user.query");
    fake.answer("core.ping", json!("pong"));
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let short = client.with_call_timeout(Duration::from_secs(2));
    let pending = short.call("user.query", ()).send();
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert_eq!(client.call("core.ping", ()).send().await.unwrap(), "pong");
    assert!(matches!(pending.await, Err(Error::CallTimedOut)));
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn silent_peer_gets_a_ping_at_thirty_seconds_and_loses_pending_calls_at_forty() {
    let fake = Fake::default();
    fake.stall("user.query");
    fake.silence_on_ping();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let started = Instant::now();
    let pending = client.call("user.query", ()).send();
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());

    tokio::time::sleep(Duration::from_secs(29)).await;
    assert!(
        matches!(&fake.received()[2..], [Received::Text(call)] if call["method"] == "user.query")
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(started.elapsed(), Duration::from_secs(30));
    assert_eq!(
        fake.received().last(),
        Some(&Received::Other("ping", Vec::new()))
    );
    assert!(futures_util::poll!(&mut pending).is_pending());
    let error = pending.await.unwrap_err();
    assert_eq!(started.elapsed(), Duration::from_secs(40));
    assert!(matches!(error, Error::ConnectionLost { job: None }));
    assert!(error.outcome_unknown());
    assert!(
        error
            .report()
            .message
            .contains("may or may not have taken effect")
    );
}

// Port 1 is reserved and nothing listens on it. A port that was just freed could be
// given to a parallel test before this one dials it. A port that is bound but not
// listening makes macOS time out instead of refusing.
fn refused_address() -> std::net::SocketAddr {
    (std::net::Ipv4Addr::LOCALHOST, 1).into()
}

#[tokio::test]
async fn tcp_tries_addresses_in_order_with_nodelay() {
    use std::net::{Ipv4Addr, TcpListener};
    let closed = refused_address();
    let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let second = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addresses = [
        closed,
        first.local_addr().unwrap(),
        second.local_addr().unwrap(),
    ];
    let tcp = connect_tcp(addresses.as_slice()).await.unwrap();
    assert_eq!(tcp.peer_addr().unwrap(), first.local_addr().unwrap());
    assert!(tcp.nodelay().unwrap());
}

/// Reruns `test` in a child process whose system store is `system.pem` in a new directory,
/// so parallel tests keep their own roots. Returns that directory in the child and `None`
/// in the parent, after the child has passed.
fn redirected_system_store(test: &str) -> Option<std::path::PathBuf> {
    const CHILD: &str = "TRUENAS_TEST_ROOT_DIRECTORY";
    if let Some(directory) = std::env::var_os(CHILD) {
        return Some(directory.into());
    }
    let dir = tempfile::tempdir().unwrap();
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("ws_client::tests::{test}"),
            "--nocapture",
        ])
        .env(CHILD, dir.path())
        .env("SSL_CERT_FILE", dir.path().join("system.pem"))
        .env_remove("SSL_CERT_DIR")
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("1 passed"));
    None
}

#[tokio::test]
async fn unreadable_system_store_names_the_file_in_the_error() {
    let Some(dir) = redirected_system_store("unreadable_system_store_names_the_file_in_the_error")
    else {
        return;
    };
    let server = Fake::default().listen(Leaf::Loopback).await.unwrap();
    let Err(error) = configured(&server.base_url).connect().await else {
        panic!("expected an empty system store to be rejected")
    };
    let message = error.to_string();
    assert!(
        message.contains("the system trust store contains no usable root certificates: "),
        "{message}"
    );
    let missing = dir.join("system.pem");
    assert!(
        message.contains(&missing.display().to_string()),
        "{message}"
    );
    assert!(server.task.await.unwrap().is_err());
}

#[tokio::test]
async fn system_store_is_replaced_by_configured_ca() {
    let Some(dir) = redirected_system_store("system_store_is_replaced_by_configured_ca") else {
        return;
    };
    let trusted = Fake::default().listen(Leaf::Loopback).await.unwrap();
    std::fs::write(dir.join("system.pem"), &trusted.ca_pem).unwrap();
    let client = configured(&trusted.base_url).connect().await.unwrap();
    client.close().await;
    trusted.task.await.unwrap().unwrap();

    let fake = Fake::default();
    let server = fake.listen(Leaf::Loopback).await.unwrap();
    std::fs::write(dir.join("system.pem"), &server.ca_pem).unwrap();
    let explicit = dir.join("explicit.pem");
    std::fs::write(&explicit, trusted.ca_pem).unwrap();
    let config = configured(&server.base_url).trust(Trust::ca_file(explicit).unwrap());
    assert!(matches!(
        config.connect().await,
        Err(Error::UntrustedCertificate { .. })
    ));
    assert!(server.task.await.unwrap().is_err());
    assert_eq!(fake.received(), []);
}

#[tokio::test]
async fn unreachable_address_reports_cause_and_retry_hint() {
    let base = format!("https://{}", refused_address());
    let Err(error) = builder(&base).connect().await else {
        panic!("expected connection refusal")
    };
    assert!(
        matches!(&error, Error::CannotConnect { cause, .. } if cause.kind() == io::ErrorKind::ConnectionRefused)
    );
    assert_eq!(error.retry_after(), Some(Duration::from_secs(1)));
}

#[test]
fn client_and_builder_debug_redact_api_key() {
    let secret = "super-secret-api-key-value";
    let builder = Client::builder("https://nas.example", "admin", secret);
    let builder_debug = format!("{builder:?}");
    assert!(!builder_debug.contains(secret));
    assert!(builder_debug.contains("[REDACTED]"));

    let client = builder.connect_lazy().unwrap();
    let client_debug = format!("{client:?}");
    assert!(!client_debug.contains(secret));
    assert!(client_debug.contains("[REDACTED]"));
}

#[tokio::test]
async fn client_from_config_connects_with_configured_trust() {
    let fake = Fake::default();
    let server = fake.listen(Leaf::Loopback).await.unwrap();
    let base_url: BaseUrl = server.base_url.parse().unwrap();
    let mut config = Config::new(base_url, "rs-admin", "test-key");
    config.trust = Trust::CaPem(server.ca_pem);
    let client = Client::from_config(&config).connect().await.unwrap();
    assert_eq!(client.session().await.unwrap().username, "rs-admin");
    client.close().await;
    server.task.await.unwrap().unwrap();
}
