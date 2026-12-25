use super::KEY;
use serde_json::{Value, json};
use std::assert_matches;
use truenas_fake::{Fake, Received};

pub(super) const SUBSCRIBE: &str = "core.subscribe";
pub(super) const EVENT_NAME: &str = "api_key.query";

pub(super) fn subscription_peer() -> Fake {
    let fake = Fake::default();
    fake.answer(SUBSCRIBE, json!("7fff6516-cf2e-4010-a97a-8425b38365b7"));
    fake.answer("core.unsubscribe", Value::Null);
    fake
}

pub(super) fn event_frame(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "method": "collection_update", "params": {
        "msg": "changed", "collection": EVENT_NAME, "id": id,
        "fields": {"api_key": "event-key"}, "extra": {"id": id, "detail": format!("line one\n{KEY}")}
    }})
}

pub(super) fn expected_event(id: u64) -> Value {
    json!({"kind": "changed", "collection": EVENT_NAME, "id": id,
        "fields": {"api_key": "event-key"}, "extra": {"id": id, "detail": format!("line one\n{KEY}")}})
}

pub(super) fn assert_subscribed_as(fake: &Fake, name: &str) {
    let requests = fake
        .received()
        .into_iter()
        .filter_map(|frame| {
            let Received::Text(request) = frame else {
                return None;
            };
            (request.get("method").and_then(Value::as_str) == Some(SUBSCRIBE)).then_some(request)
        })
        .collect::<Vec<_>>();
    assert_matches!(requests.as_slice(), [request] if request["params"] == json!([name]));
}
