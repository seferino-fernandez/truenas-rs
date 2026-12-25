use super::*;
use crate::connection::test_support::assert_connection_events;
use crate::{Delivery, Event, EventKind, Subscription};
use futures_util::{StreamExt, poll};
use std::assert_matches;
use tokio::time::timeout;
use tracing::Level;

const KEYS: &str = "api_key.query";

/// Subscribes to `*`, which gets its own subscription ID.
async fn wildcard(fake: &Fake, client: &Client) -> Subscription {
    fake.answer(SUBSCRIBE, json!("cd456884-7d86-45f5-9ad1-a71cb3bb8468"));
    client.subscribe("*").await.unwrap()
}

/// A record removal, with no fields.
fn removed(id: u64) -> Value {
    json!({"jsonrpc":"2.0","method":"collection_update","params":{
        "msg":"removed","collection":KEYS,"id":id}})
}

/// Live test `notify_unsubscribed_frame` checks the full JSON-RPC frame, including the null error.
/// Test fault: the subscription ends before its acknowledgement.
/// The early end is retained so the stream reports it after acknowledgement.
fn ended(name: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"notify_unsubscribed","params":{"collection":name,"error":null}})
}

async fn event(stream: &mut Subscription) -> Event {
    let Some(Ok(Delivery::Event(event))) = StreamExt::next(stream).await else {
        panic!("expected an event");
    };
    event
}

#[test]
fn update_without_msg_warns_and_is_dropped() {
    let mut malformed = removed(18);
    let params = malformed["params"].as_object_mut().unwrap();
    assert!(params.remove("msg").is_some());
    params.insert("id".into(), json!("malformed-frame-sentinel"));
    assert_ignored_update(malformed);
}

#[test]
fn update_without_params_warns_and_is_dropped() {
    let mut malformed = removed(18);
    assert!(
        malformed
            .as_object_mut()
            .unwrap()
            .remove("params")
            .is_some()
    );
    assert_ignored_update(malformed);
}

fn assert_ignored_update(malformed: Value) {
    assert_connection_events(
        async {
            let (fake, client) = setup().await;
            let mut named = client.subscribe(KEYS).await.unwrap();
            let mut any = wildcard(&fake, &client).await;
            deliver(&client, &fake, vec![malformed, removed(27)]).await;
            for reader in [&mut named, &mut any] {
                let change = event(reader).await;
                assert_eq!(change.collection, KEYS);
                assert_eq!(change.id, Some(json!(27)));
                assert!(poll!(Box::pin(reader.next())).is_pending());
            }
        },
        // Compare every logged field so the warning excludes the sentinel and all payload fields.
        &[
            (Level::INFO, "connecting to TrueNAS"),
            (Level::WARN, "ignoring malformed collection_update"),
        ],
    );
}

#[tokio::test(start_paused = true)]
async fn shared_readers_wait_for_ack_and_last_drop_unsubscribes() {
    let (fake, client) = setup().await;
    fake.stall(SUBSCRIBE);
    let first = client.subscribe(KEYS);
    let second = client.subscribe(KEYS);
    tokio::pin!(first, second);
    poll_pending_pair(&client, &fake, first.as_mut(), second.as_mut()).await;
    let sent = requests(&fake, SUBSCRIBE);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["params"], json!([KEYS]));
    assert!(
        poll!(&mut first).is_pending(),
        "first subscription resolved before TrueNAS acknowledged"
    );
    assert!(
        poll!(&mut second).is_pending(),
        "second subscription resolved before TrueNAS acknowledged"
    );
    deliver(
        &client,
        &fake,
        vec![
            json!({"jsonrpc":"2.0","id":sent[0]["id"],"result":SERVER_ID}),
            removed(18),
        ],
    )
    .await;
    let (a, b) = tokio::join!(first, second);
    let (mut a, mut b) = (a.unwrap(), b.unwrap());
    for reader in [&mut a, &mut b] {
        let change = event(reader).await;
        assert_eq!(change.id, Some(json!(18)));
        assert_eq!(change.kind, EventKind::Removed);
        assert_eq!(change.fields, None);
    }
    drop(a);
    deliver(&client, &fake, vec![removed(27)]).await;
    assert_eq!(requests(&fake, UNSUBSCRIBE), [] as [Value; 0]);
    assert_eq!(event(&mut b).await.id, Some(json!(27)));
    drop(b);
    deliver(&client, &fake, vec![]).await;
    let canceled = requests(&fake, UNSUBSCRIBE);
    assert_eq!(canceled.len(), 1);
    assert_eq!(canceled[0]["params"], json!([SERVER_ID]));
}

#[tokio::test(start_paused = true)]
async fn lag_reports_exact_loss_and_new_readers_get_no_history() {
    let (fake, client) = setup().await;
    let mut slow = client.subscribe(KEYS).await.unwrap();
    let capacity = u64::try_from(crate::event::CAPACITY).unwrap();
    let mut fast = wildcard(&fake, &client).await;
    for id in 0..capacity + 3 {
        deliver(&client, &fake, vec![removed(id)]).await;
        assert_eq!(event(&mut fast).await.id, Some(json!(id)));
    }
    let mut fresh = client.subscribe(KEYS).await.unwrap();
    assert!(poll!(Box::pin(fresh.next())).is_pending());
    assert_matches!(slow.next().await, Some(Ok(Delivery::Missed(3))));
    for id in 3..capacity + 3 {
        assert_eq!(event(&mut slow).await.id, Some(json!(id)));
    }
    deliver(&client, &fake, vec![removed(18)]).await;
    assert_eq!(event(&mut fresh).await.id, Some(json!(18)));
    assert_eq!(requests(&fake, SUBSCRIBE)[1]["params"], json!(["*"]));
}

#[tokio::test(start_paused = true)]
async fn source_end_is_terminal_even_when_it_precedes_ack() {
    let (fake, client) = setup().await;
    let name = r#"reporting.realtime:{"interval":2}"#;
    fake.before_reply(SUBSCRIBE, vec![ended(name)]);
    let mut stream = client.subscribe(name).await.unwrap();
    assert_eq!(requests(&fake, SUBSCRIBE)[0]["params"], json!([name]));
    assert_matches!(stream.next().await, Some(Err(Error::SubscriptionEnded { name: actual })) if actual == name);
    assert!(stream.next().await.is_none());
    let mut again = client.subscribe(name).await.unwrap();
    let mut any = wildcard(&fake, &client).await;
    deliver(&client, &fake, vec![ended(name), removed(18)]).await;
    assert_matches!(
        again.next().await,
        Some(Err(Error::SubscriptionEnded { .. }))
    );
    assert!(again.next().await.is_none());
    assert_eq!(event(&mut any).await.collection, KEYS);
}

#[tokio::test(start_paused = true)]
async fn an_ended_source_named_after_the_api_key_masks_it() {
    let (fake, client) = setup().await;
    let name = "source.test-key";
    let mut stream = client.subscribe(name).await.unwrap();
    deliver(&client, &fake, vec![ended(name)]).await;
    assert_matches!(stream.next().await, Some(Err(Error::SubscriptionEnded { name: shown })) if shown == "source.********");
}

#[tokio::test(start_paused = true)]
async fn lost_connection_ends_all_readers_without_resubscribing() {
    let (fake, client) = setup().await;
    let mut keys = client.subscribe(KEYS).await.unwrap();
    let mut any = wildcard(&fake, &client).await;
    fake.silence_on_ping();
    for stream in [&mut keys, &mut any] {
        assert_matches!(
            stream.next().await,
            Some(Err(Error::ConnectionLost { job: None }))
        );
        assert!(stream.next().await.is_none());
    }
    deliver(&client, &fake, vec![]).await;
    assert_eq!(requests(&fake, "auth.login_ex").len(), 2);
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn refused_name_returns_not_authorized_and_can_be_requested_again() {
    let (fake, client) = setup().await;
    // A read-only key gets this refusal for a misspelled name.
    fake.answer_error(SUBSCRIBE, unauthorized_answer());
    let name = "definitely.not_an_event";
    assert_matches!(
        client.subscribe(name).await.map(drop),
        Err(Error::NotAuthorized { .. })
    );
    assert_eq!(requests(&fake, SUBSCRIBE)[0]["params"], json!([name]));
    fake.answer(SUBSCRIBE, json!(SERVER_ID));
    let mut quiet = client.subscribe(name).await.unwrap();
    deliver(&client, &fake, vec![removed(18)]).await;
    timeout(Duration::from_secs(1), quiet.next())
        .await
        .unwrap_err();
}

#[tokio::test(start_paused = true)]
async fn canceled_subscribe_releases_late_acknowledgement() {
    let (fake, client) = setup().await;
    fake.stall(SUBSCRIBE);
    let short = client.with_call_timeout(Duration::from_secs(1));
    assert_matches!(
        short.subscribe(KEYS).await.map(drop),
        Err(Error::CallTimedOut)
    );
    let id = requests(&fake, SUBSCRIBE)[0]["id"].clone();
    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","id":id,"result":SERVER_ID})],
    )
    .await;
    deliver(&client, &fake, vec![]).await;
    assert_eq!(
        requests(&fake, UNSUBSCRIBE)[0]["params"],
        json!([SERVER_ID])
    );
}

#[tokio::test(start_paused = true)]
async fn subscription_delivers_fields_as_sent() {
    let (fake, client) = setup().await;
    let mut stream = client.subscribe(KEYS).await.unwrap();
    let payload = json!({"msg":"changed","collection":KEYS,
        "fields":{"api_key":"private","name":"test-key","password":"hunter2","url":"https://u:pw@nas","Authorization":"Bearer abc"}, "extra":{"id":30}});
    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","method":"collection_update","params":payload})],
    )
    .await;
    let change = event(&mut stream).await;
    assert_eq!(change.kind, EventKind::Changed);
    assert_eq!(change.id, None);
    assert_eq!(change.fields.as_ref().unwrap()["api_key"], "private");
    assert_eq!(change.extra, Some(json!({"id":30})));
    assert_eq!(
        serde_json::to_value(&change).unwrap()["fields"],
        payload["fields"]
    );
    assert!(!format!("{change:?}").contains("private"));
    let future_kind: Event =
        serde_json::from_value(json!({"msg":"replaced","collection":KEYS,"id":null})).unwrap();
    assert_eq!(future_kind.kind, EventKind::Other("replaced".into()));
    assert_eq!(future_kind.id, Some(Value::Null));
}

#[tokio::test(start_paused = true)]
async fn new_reader_waits_out_previous_unsubscribe() {
    let (fake, client) = setup().await;
    let name = "reporting.realtime";
    let first = client.subscribe(name).await.unwrap();
    fake.stall(UNSUBSCRIBE);
    drop(first);
    let replacement = client.subscribe(name);
    tokio::pin!(replacement);
    assert!(poll!(&mut replacement).is_pending());
    deliver(&client, &fake, vec![ended(name)]).await;
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 1);
    assert!(poll!(&mut replacement).is_pending());
    let stop = requests(&fake, UNSUBSCRIBE);
    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","id":stop[0]["id"],"result":null})],
    )
    .await;
    let mut stream = replacement.await.unwrap();
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 2);
    assert!(poll!(Box::pin(stream.next())).is_pending());
}
