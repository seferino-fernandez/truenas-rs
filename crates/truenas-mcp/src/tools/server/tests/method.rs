use super::*;
use truenas_core::ApiVersion;
use truenas_fake::recorded;

const TOOL: &str = "truenas_describe_method";
const METHODS: &str = "core.get_methods";

async fn describe_ok(h: &Harness, args: Value) -> Value {
    ok_payload(&call_tool(&h.tools, TOOL, args).await)
}

async fn describe_err(h: &Harness, args: Value) -> rmcp::model::CallToolResult {
    let reply = call_tool(&h.tools, TOOL, args).await;
    assert_eq!(reply.is_error, Some(true), "{reply:?}");
    reply
}

/// Method metadata comes from each release's recorded `core.get_methods.json`.
/// Live test `method_describe` compares the pinned and current metadata on 27.
/// Live test `versions_http_response` checks the HTTP/1.1 200 status and a JSON array of strings.
/// Test fault: this response omits the headers the live test checks.
/// A complete list is read up to connection close when the peer omits its content length.
#[tokio::test]
async fn describes_the_recorded_method_for_each_release() {
    for (release, version, selector, newest) in [
        ("25.10.8", ApiVersion::pinned(), "v25.10.5", "v25.10.5"),
        ("27.0.0-RC.1", ApiVersion::current(), "current", "v27.0.0"),
        (
            "27.0.0-RC.1",
            ApiVersion::exact("v25.10.1").unwrap(),
            "v25.10.1",
            "v27.0.0",
        ),
    ] {
        let h = Harness::with_version(true, 4096, version).await;
        let recording = recorded::result(release, METHODS).unwrap();
        assert!(recording.to_string().len() > 4096);
        h.fake.answer(METHODS, recording.clone());
        h.fake.answer_versions(
            format!("HTTP/1.1 200 OK\r\n\r\n[\"{newest}\",\"v25.04.0\"]").into_bytes(),
        );
        for (method, class) in [
            ("alert.list_categories", "read"),
            ("alert.dismiss", "unknown"),
        ] {
            let value = describe_ok(&h, json!({"method":method})).await;
            assert_eq!(value["method"], method);
            assert_eq!(value["class"], class);
            assert_eq!(value["job"], false);
            assert_eq!(value["accepts"], recording[method]["accepts"]);
            assert_eq!(value["client_api_version"], selector);
            assert_eq!(value["described_api_version"], newest);
            assert!(value["notes"][0].as_str().unwrap().contains("key's role"));
            assert!(
                value["notes"][0]
                    .as_str()
                    .unwrap()
                    .contains("omit callable methods")
            );
            assert!(
                value["notes"][1]
                    .as_str()
                    .unwrap()
                    .contains("newest API version")
            );
        }
        assert_eq!(h.requests(METHODS), [json!(["alert"]), json!(["alert"])]);
    }
}

/// Test fault: a 503 prevents the tool from reading the version while method metadata remains available.
/// The schema already read is returned, with its version unknown.
#[tokio::test]
async fn preserves_live_schema_when_the_version_is_unavailable() {
    let h = Harness::new(true).await;
    let method = "pool.scrub.scrub";
    let accepts = json!([{"_name_":"name","type":"string","description":"A pool chosen for this test."},
        {"_name_":"action","type":"string","enum":["START","STOP","PAUSE"]}]);
    h.fake
        .answer(METHODS, json!({(method):{"accepts":accepts,"job":true}}));
    h.fake
        .answer_versions(b"HTTP/1.1 503 Service Unavailable\r\n\r\n".to_vec());
    let value = describe_ok(&h, json!({"method":method})).await;
    assert_eq!(h.requests(METHODS), [json!(["pool.scrub"])]);
    assert_eq!(value["class"], "write");
    assert_eq!(value["job"], true);
    assert_eq!(value["accepts"], accepts);
    assert!(value["described_api_version"].is_null());
    assert!(
        value["notes"][1]
            .as_str()
            .unwrap()
            .contains("could not be read")
    );
}

/// Live test `absent_service_methods` checks the empty object for an unknown service.
/// The constructed schema is larger than the response budget.
#[tokio::test]
async fn rejects_unlisted_methods_and_oversized_descriptions() {
    let h = Harness::with_limit(true, 64 * 1024).await;
    for args in [
        json!({}),
        json!({"method":"core.ping","yes":true}),
        json!({"method":"ping"}),
    ] {
        assert_eq!(error_kind(&describe_err(&h, args).await), "usage");
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    h.fake.answer(METHODS, json!({}));
    let absent = describe_err(&h, json!({"method":"api_key.revoke"})).await;
    assert_eq!(error_kind(&absent), "method_not_listed");
    let message = error_message(&absent);
    for case in ["does not exist", "key may not call", "left it out"] {
        assert!(message.contains(case));
    }
    h.fake.answer(METHODS, json!({"core.ping":{"accepts":[]}}));
    let malformed = describe_err(&h, json!({"method":"core.ping"})).await;
    assert!(
        error_message(&malformed).contains("core.get_methods: core.ping is missing or has an"),
        "{malformed:?}"
    );
    let method = "directoryservices.update";
    let accepts = json!([{"_name_":"directoryservices_update","type":"object","description":"x".repeat(70_000)}]);
    h.fake
        .answer(METHODS, json!({(method):{"accepts":accepts,"job":true}}));
    let large = describe_err(&h, json!({"method":method})).await;
    assert_eq!(error_kind(&large), "response_too_large");
    assert!(error_message(&large).contains("max_response_bytes (65536)"));
}
