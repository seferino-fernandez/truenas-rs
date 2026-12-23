//! Recorded legacy scrub jobs and the envelope for hand-written job events.

use serde_json::{Value, json};

/// Complete scrub job notifications captured by the live suite on 25.10.8.
pub const SCRUB_25: &str = include_str!("../fixtures/25.10.8/pool.scrub.scrub.json");
/// Complete scrub job notifications captured by the live suite on 27.0.0-RC.1.
pub const SCRUB_27: &str = include_str!("../fixtures/27.0.0-RC.1/pool.scrub.scrub.json");

/// Serves the id and early notifications in wire order, directly from the supplied sequence.
///
/// # Errors
/// Reports a sequence missing its initial job identity.
pub fn accept(fake: &crate::Fake, frames: Vec<Value>) -> std::io::Result<()> {
    let first = frames
        .first()
        .ok_or_else(|| std::io::Error::other("empty job sequence"))?;
    let method = first
        .pointer("/params/fields/method")
        .and_then(Value::as_str)
        .ok_or_else(|| std::io::Error::other("missing job method"))?
        .to_owned();
    let id = first
        .pointer("/params/id")
        .and_then(Value::as_u64)
        .ok_or_else(|| std::io::Error::other("missing job id"))?;
    fake.answer(&method, json!(id));
    fake.before_reply(&method, frames);
    Ok(())
}

/// Wraps job fields in the `core.get_jobs` notification envelope.
pub fn event(kind: &str, fields: &Value) -> Value {
    json!({"jsonrpc":"2.0","method":"collection_update","params":{
        "msg":kind, "collection":"core.get_jobs", "id":fields.get("id"), "fields":fields
    }})
}

/// Test fault: a job result contains credentials inside an otherwise readable object.
/// The base row is the running scrub from the recorded 25.10.8 sequence.
///
/// # Errors
/// Reports an unreadable scrub recording or missing job fields.
pub fn job_with_sensitive_result(key: &str) -> std::io::Result<Value> {
    let mut frames: Value = serde_json::from_str(SCRUB_25)?;
    let row = frames
        .pointer_mut("/2/params/fields")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| std::io::Error::other("missing scrub row"))?;
    row.insert(
        "result".into(),
        json!({"password":"private value","message":key,"count":3}),
    );
    Ok(Value::Object(std::mem::take(row)))
}
