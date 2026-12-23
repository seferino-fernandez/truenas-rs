use super::*;

use crate::connection::test_support::connection_events;
use tracing::Level;
use truenas_fake::NOT_ALLOWED;

/// Logs in with `api_key`, lets `close` script how the fake ends the connection in place of
/// the ping reply, checks the ping's error is unchanged, and returns the one warning logged.
fn close_event(api_key: &str, close: impl FnOnce(&Fake)) -> String {
    let mut warnings = connection_events(async {
        let fake = Fake::default();
        close(&fake);
        let client = memory(Client::builder("https://nas", "rs-admin", api_key), &fake)
            .await
            .unwrap();
        let error = client.call(PING, ()).send().await.unwrap_err();
        assert!(
            matches!(error, Error::ConnectionLost { job: None }),
            "{error:?}"
        );
        assert_eq!(error.kind(), crate::ErrorKind::ConnectionLost);
        assert!(error.outcome_unknown());
        assert!(!error.is_closed_before_login());
    })
    .into_iter()
    .filter_map(|(level, event)| (level == Level::WARN).then_some(event));
    let (Some(closed), None) = (warnings.next(), warnings.next()) else {
        panic!("expected exactly one close event");
    };
    closed
}

#[test]
fn a_close_after_login_logs_truenas_code_and_reason() {
    let closed = close_event("test-key", |fake| {
        // Test fault: TrueNAS's JSON-RPC handler closes with 1011 and the exception text
        // when it fails unexpectedly.
        fake.close_instead_of_answering(PING, 1011, "boom");
    });
    assert!(closed.contains("1011"), "{closed}");
    assert!(closed.contains("boom"), "{closed}");
}

#[test]
fn a_logged_close_reason_loses_every_form_of_the_api_key() {
    let api_key = "hunter2\"&tail";
    for reason in [
        "raw hunter2\"&tail",
        r#"json {"k":"hunter2\"&tail"}"#,
        "form q=hunter2%22%26tail",
    ] {
        let closed = close_event(api_key, |fake| {
            fake.close_instead_of_answering(PING, 1011, reason);
        });
        assert!(!closed.contains("hunter2"), "{closed}");
        assert!(closed.contains("********"), "{closed}");
    }
}

#[test]
fn a_close_without_a_reason_logs_no_reason_field() {
    let bare = close_event("test-key", |fake| {
        fake.close_without_payload_instead_of_answering(PING);
    });
    assert!(!bare.contains("code="), "{bare}");
    assert!(!bare.contains("reason="), "{bare}");

    let empty_reason = close_event("test-key", |fake| {
        fake.close_instead_of_answering(PING, 1000, "");
    });
    assert!(empty_reason.contains("code=1000"), "{empty_reason}");
    assert!(!empty_reason.contains("reason="), "{empty_reason}");
}

#[tokio::test(start_paused = true)]
async fn a_close_after_login_still_leaves_the_outcome_unknown() {
    let fake = Fake::default();
    fake.close_instead_of_answering(PING, 1008, NOT_ALLOWED);
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let error = client.call(PING, ()).send().await.unwrap_err();
    assert!(
        matches!(error, Error::ConnectionLost { job: None }),
        "{error:?}"
    );
    assert!(error.outcome_unknown());
    assert!(!error.is_closed_before_login());
    assert_eq!(requests(&fake, PING).len(), 1);
}
