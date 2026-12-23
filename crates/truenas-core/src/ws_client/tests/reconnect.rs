use super::*;
use crate::connection::test_support::assert_connection_events;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{
    sync::Notify,
    time::{advance, pause},
};
use tracing::Level;

fn assert_login_once(log: &[Received]) {
    assert!(
        matches!(log, [Received::Upgrade { .. }, Received::Text(login)]
        if login["method"] == "auth.login_ex" && login["id"] == 1)
    );
}

async fn assert_login_timeout_starts_backoff(fake: &Fake, client: &Client) {
    fake.stall("auth.login_ex");
    assert!(matches!(client.session().await, Err(Error::LoginTimeout)));
    assert!(matches!(
        client.session().await,
        Err(Error::CannotConnect { retry_in, .. }) if retry_in == Duration::from_secs(1)
    ));
}

#[test]
fn logs_connecting_and_eager_attempt_failure() {
    assert_connection_events(
        async {
            let fake = Fake::default();
            fake.stall("auth.login_ex");
            let result = memory(builder("https://nas"), &fake).await;
            assert!(matches!(result, Err(Error::LoginTimeout)));
        },
        &[
            (Level::INFO, "connecting to TrueNAS"),
            (Level::WARN, "TrueNAS connection attempt failed"),
        ],
    );
}

#[test]
fn logs_connection_loss_reconnect_failure_and_backoff_refusal() {
    assert_connection_events(
        async {
            let fake = Fake::default();
            fake.stall("user.query");
            fake.silence_on_ping();
            let client = lazy_memory(builder("https://nas"), &fake).unwrap();
            assert!(matches!(
                client.call("user.query", ()).send().await,
                Err(Error::ConnectionLost { job: None })
            ));

            assert_login_timeout_starts_backoff(&fake, &client).await;
        },
        &[
            (Level::INFO, "connecting to TrueNAS"),
            (Level::INFO, "lost TrueNAS connection"),
            (Level::INFO, "reconnecting to TrueNAS"),
            (Level::WARN, "TrueNAS connection attempt failed"),
            (Level::WARN, "TrueNAS connection attempt refused"),
        ],
    );
}

#[test]
fn logs_session_end_as_connection_loss() {
    assert_connection_events(
        async {
            let fake = Fake::default();
            fake.answer_error("auth.me", ended_session());
            let client = memory(builder("https://nas"), &fake).await.unwrap();
            assert!(matches!(
                client.call("auth.me", ()).send().await,
                Err(Error::SessionEnded)
            ));
        },
        &[
            (Level::INFO, "connecting to TrueNAS"),
            (Level::INFO, "lost TrueNAS connection: session ended"),
        ],
    );
}

#[test]
fn lazy_validates_settings_and_eager_connect_requires_a_runtime() {
    for invalid in [
        builder("http://nas"),
        Client::builder("https://nas", "", "test-key"),
        Client::builder("https://nas", "rs-admin", ""),
        builder("https://nas").trust(Trust::CaPem(Vec::new())),
    ] {
        let _ = invalid.connect_lazy().unwrap_err();
    }
    builder("https://nas").connect_lazy().unwrap();
    assert!(matches!(
        builder("https://nas").connect().now_or_never(),
        Some(Err(Error::InvalidConnection(
            "connect requires a Tokio runtime"
        )))
    ));
}

#[tokio::test(start_paused = true)]
async fn lazy_session_connects_once_and_returns_the_login_snapshot() {
    let fake = Fake::default();
    let client = lazy_memory(builder("https://nas"), &fake).unwrap();
    advance(Duration::from_secs(120)).await;
    assert_eq!(fake.received(), []);
    assert_admin_session(&client.session().await.unwrap());
    assert_admin_session(&client.session().await.unwrap());
    assert_login_once(&fake.received());
}

#[tokio::test(start_paused = true)]
async fn idle_loss_waits_for_demand_and_refreshes_the_login_snapshot() {
    let fake = Fake::default();
    fake.stall("user.query");
    fake.silence_on_ping();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    assert_admin_session(&client.session().await.unwrap());
    fake.stall("pool.query");
    let (users_result, pools_result) = tokio::join!(
        biased;
        client.call("user.query", ()).send(),
        client.call("pool.query", ()).send()
    );
    assert!(matches!(
        users_result,
        Err(Error::ConnectionLost { job: None })
    ));
    assert!(matches!(
        pools_result,
        Err(Error::ConnectionLost { job: None })
    ));
    let before = fake.received();
    assert!(
        matches!(&before[2..], [Received::Text(users), Received::Text(pools), Received::Other("ping", _)]
        if users["method"] == "user.query" && users["id"] == 2 &&
           pools["method"] == "pool.query" && pools["id"] == 3)
    );
    advance(Duration::from_secs(120)).await;
    tokio::task::yield_now().await;
    assert_eq!(fake.received(), before);

    fake.answer("auth.login_ex", readonly_login());
    let start = Instant::now();
    assert_eq!(client.session().await.unwrap().username, "rs-readonly");
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(
        matches!(&fake.received()[before.len()..], [Received::Upgrade { .. }, Received::Text(login)]
        if login["method"] == "auth.login_ex" && login["id"] == 4)
    );
}

#[tokio::test(start_paused = true)]
async fn failed_attempts_double_to_sixty_seconds_and_login_resets_backoff() {
    let fake = Fake::default();
    fake.stall("auth.login_ex");
    let client = lazy_memory(builder("https://nas"), &fake).unwrap();
    for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
        assert!(matches!(client.session().await, Err(Error::LoginTimeout)));
        let remaining = Duration::from_millis(250);
        advance(Duration::from_secs(seconds).checked_sub(remaining).unwrap()).await;
        let log = fake.received();
        let start = Instant::now();
        let error = client.call("core.ping", ()).send().await.unwrap_err();
        assert_eq!(
            error.report().message,
            "cannot connect: login timed out after 20 seconds; retry in 0.25s"
        );
        assert!(matches!(error, Error::CannotConnect { cause, retry_in }
                if cause.to_string() == Error::LoginTimeout.to_string() && retry_in == remaining));
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(fake.received(), log);
        advance(remaining).await;
    }

    fake.answer("auth.login_ex", readonly_login());
    assert_eq!(client.session().await.unwrap().username, "rs-readonly");
    fake.answer_error("auth.me", ended_session());
    assert!(matches!(
        client.call("auth.me", ()).send().await,
        Err(Error::SessionEnded)
    ));
    assert_login_timeout_starts_backoff(&fake, &client).await;
}

#[tokio::test(start_paused = true)]
async fn rate_limited_login_preserves_the_cause_for_a_full_minute() {
    let fake = Fake::default();
    fake.answer_error("auth.login_ex", rate_limited_login());
    let client = lazy_memory(builder("https://nas"), &fake).unwrap();
    let failure = client.session().await.unwrap_err();
    assert!(matches!(failure, Error::RateLimited { .. }));
    fake.answer("auth.login_ex", readonly_login());
    advance(Duration::from_secs(59)).await;
    assert!(
        matches!(client.session().await, Err(Error::CannotConnect { cause, retry_in })
        if cause.to_string() == failure.to_string() && retry_in == Duration::from_secs(1))
    );
    advance(Duration::from_secs(1)).await;
    assert_eq!(client.session().await.unwrap().username, "rs-readonly");
    assert_eq!(
        fake.received()
            .iter()
            .filter(|frame| matches!(frame, Received::Upgrade { .. }))
            .count(),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn final_login_errors_survive_later_demand() {
    for (answer, expected, version) in [
        (
            rejected_login(),
            LoginFailure::Rejected,
            ApiVersion::pinned(),
        ),
        (expired_login(), LoginFailure::Expired, ApiVersion::pinned()),
        (denied_login(), LoginFailure::Denied, ApiVersion::current()),
    ] {
        let fake = Fake::default();
        let client = memory(builder("https://nas").api_version(version), &fake)
            .await
            .unwrap();
        fake.answer_error("auth.me", ended_session());
        assert!(matches!(
            client.call("auth.me", ()).send().await,
            Err(Error::SessionEnded)
        ));
        fake.answer("auth.login_ex", answer);
        assert!(matches!(client.session().await, Err(Error::LoginFailed(f)) if f == expected));
        advance(Duration::from_secs(120)).await;
        fake.answer("auth.login_ex", readonly_login());
        assert!(
            matches!(client.call("core.ping", ()).send().await, Err(Error::LoginFailed(f)) if f == expected)
        );
        assert_eq!(
            fake.received()
                .iter()
                .filter(|f| matches!(f, Received::Upgrade { .. }))
                .count(),
            2
        );
    }
}

async fn refused_dial_error() -> io::Error {
    TcpStream::connect(refused_address()).await.unwrap_err()
}

#[tokio::test]
async fn reconnect_waiter_gets_the_second_attempts_retry_delay() {
    let code = refused_dial_error().await.raw_os_error().unwrap();
    pause();
    let dials = Arc::new(AtomicUsize::new(0));
    let second_started = Arc::new(Notify::new());
    let release_second = Arc::new(Notify::new());
    let dial_count = Arc::clone(&dials);
    let started = Arc::clone(&second_started);
    let release = Arc::clone(&release_second);
    let client = builder("https://nas")
        .lazy_with(move |settings| {
            let prior_dials = dial_count.fetch_add(1, Ordering::Relaxed);
            let started_signal = Arc::clone(&started);
            let release_gate = Arc::clone(&release);
            let api_key = settings.api_key.clone();
            async move {
                if prior_dials == 1 {
                    started_signal.notify_one();
                    release_gate.notified().await;
                }
                let cause = io::Error::from_raw_os_error(code);
                Err(Error::cannot_connect(cause, &api_key))
            }
        })
        .unwrap();

    let first = client.session().await.unwrap_err();
    assert!(matches!(first, Error::CannotConnect { .. }));
    assert_eq!(first.retry_after(), Some(Duration::from_secs(1)));
    advance(Duration::from_secs(1)).await;

    let reconnect = client.session();
    let waiter = client.call(PING, ()).send();
    tokio::pin!(reconnect, waiter);
    assert!(futures_util::poll!(&mut reconnect).is_pending());
    tokio::time::timeout(Duration::from_secs(1), second_started.notified())
        .await
        .expect("the second dial should start");
    assert!(futures_util::poll!(&mut waiter).is_pending());
    release_second.notify_one();

    assert!(matches!(reconnect.await, Err(Error::CannotConnect { .. })));
    let Err(Error::CannotConnect { retry_in, .. }) = waiter.await else {
        panic!("expected the waiter to receive the second dial's failure");
    };
    assert_eq!(dials.load(Ordering::Relaxed), 2);
    assert_eq!(retry_in, Duration::from_secs(2));
}

#[tokio::test]
async fn backoff_call_preserves_the_dial_errors_os_cause() {
    let socket_error = refused_dial_error().await;
    let kind = socket_error.kind();
    let code = socket_error.raw_os_error().unwrap();
    pause();
    let dial_error = Mutex::new(Some(socket_error));
    let client = builder("https://nas")
        .lazy_with(move |settings| {
            let cause = dial_error.lock().unwrap().take().expect("only one dial");
            std::future::ready(Err(Error::cannot_connect(cause, &settings.api_key)))
        })
        .unwrap();

    assert!(matches!(
        client.session().await,
        Err(Error::CannotConnect { .. })
    ));
    let error = client.call(PING, ()).send().await.unwrap_err();
    let Error::CannotConnect { cause, .. } = error else {
        panic!("expected CannotConnect during backoff, got {error:?}");
    };
    assert_eq!((cause.kind(), cause.raw_os_error()), (kind, Some(code)));
}

fn delayed_dial(fake: &Fake) -> Client {
    let peer = fake.clone();
    builder("https://nas")
        .lazy_with(move |_| {
            let peer = peer.clone();
            async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok(peer.in_memory().0)
            }
        })
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn callers_share_the_attempt_and_keep_individual_deadlines() {
    let fake = Fake::default();
    fake.stall("user.query");
    let client = delayed_dial(&fake);
    let first = client
        .with_call_timeout(Duration::from_secs(1))
        .call("core.ping", ())
        .send();
    let second = client
        .with_call_timeout(Duration::from_secs(4))
        .call("user.query", ())
        .send();
    tokio::pin!(first, second);
    let start = Instant::now();
    assert!(futures_util::poll!(&mut first).is_pending());
    assert!(futures_util::poll!(&mut second).is_pending());
    assert!(matches!(first.await, Err(Error::CallTimedOut)));
    assert_eq!(start.elapsed(), Duration::from_secs(1));
    assert!(matches!(second.await, Err(Error::CallTimedOut)));
    assert_eq!(start.elapsed(), Duration::from_secs(4));
    assert!(
        matches!(fake.received().as_slice(), [Received::Upgrade { .. }, Received::Text(login), Received::Text(query)]
        if login["method"] == "auth.login_ex" && query["method"] == "user.query")
    );
}

#[tokio::test(start_paused = true)]
async fn login_finishes_after_its_only_waiter_times_out() {
    let fake = Fake::default();
    let client = delayed_dial(&fake);
    let short = client.with_call_timeout(Duration::from_secs(1));
    assert!(matches!(short.session().await, Err(Error::CallTimedOut)));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        matches!(fake.received().as_slice(), [Received::Upgrade { .. }, Received::Text(login)]
        if login["method"] == "auth.login_ex")
    );
    assert_admin_session(&client.session().await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn close_during_login_waits_for_close_and_prevents_redial() {
    let fake = Fake::default();
    fake.stall("auth.login_ex");
    let client = lazy_memory(builder("https://nas"), &fake).unwrap();
    let pending = client.call("core.ping", ()).send();
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let start = Instant::now();
    client.close().await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(matches!(pending.await, Err(Error::ClientClosed)));
    assert!(matches!(client.session().await, Err(Error::ClientClosed)));
    assert!(
        matches!(fake.received().as_slice(), [Received::Upgrade { .. }, Received::Text(login), Received::Close(Some((1000, _)))]
        if login["method"] == "auth.login_ex")
    );
}
