use super::*;
use std::assert_matches;

use truenas_fake::NOT_ALLOWED;

fn assert_refused(error: &Error, detail: &str) {
    assert_eq!(error.kind(), crate::ErrorKind::Connection, "{error:?}");
    assert!(!error.outcome_unknown());
    assert!(error.is_closed_before_login());
    let message = error.report().message;
    assert_eq!(
        message,
        format!(
            "login did not complete, so nothing was sent: TrueNAS closed the connection {detail}"
        )
    );
}

#[tokio::test(start_paused = true)]
async fn eager_connect_reports_the_close_reason_and_that_nothing_was_sent() {
    let fake = Fake::default();
    fake.close_instead_of_answering("auth.login_ex", 1008, NOT_ALLOWED);
    let Err(error) = memory(builder("https://nas"), &fake).await else {
        panic!("connected despite the close");
    };
    assert_refused(&error, &format!("with code 1008: {NOT_ALLOWED}"));
}

#[tokio::test(start_paused = true)]
async fn first_lazy_call_fails_unsent_and_the_backoff_keeps_the_close_reason() {
    let fake = Fake::default();
    fake.answer(PING, json!("pong"));
    fake.close_instead_of_answering("auth.login_ex", 1008, NOT_ALLOWED);
    let client = lazy_memory(builder("https://nas"), &fake).unwrap();
    let error = client.call(PING, ()).send().await.unwrap_err();
    assert_refused(&error, &format!("with code 1008: {NOT_ALLOWED}"));
    assert_eq!(requests(&fake, PING), [] as [Value; 0]);
    assert_eq!(requests(&fake, "auth.login_ex").len(), 1);

    let backing_off = client.call(PING, ()).send().await.unwrap_err();
    assert_matches!(backing_off, Error::CannotConnect { .. });
    assert!(backing_off.is_closed_before_login());
    assert!(!backing_off.outcome_unknown());
    assert_eq!(
        backing_off.report().message,
        format!(
            "cannot connect: TrueNAS closed the connection with code 1008: {NOT_ALLOWED}; retry in 1s"
        )
    );
    assert_eq!(requests(&fake, "auth.login_ex").len(), 1);

    fake.answer("auth.login_ex", readonly_login());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(client.call(PING, ()).send().await.unwrap(), "pong");
    assert_eq!(requests(&fake, "auth.login_ex").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_close_reason_loses_the_api_key_and_an_empty_one_still_explains() {
    for (reason, detail) in [
        (
            "key test-key is not allowed",
            "with code 1008: key ******** is not allowed",
        ),
        ("", "with code 1000 and no reason"),
    ] {
        let fake = Fake::default();
        let code = if reason.is_empty() { 1000 } else { 1008 };
        fake.close_instead_of_answering("auth.login_ex", code, reason);
        let Err(error) = memory(builder("https://nas"), &fake).await else {
            panic!("connected despite the close");
        };
        assert_refused(&error, detail);
        assert!(!format!("{error:?}").contains("test-key"));
    }
}
