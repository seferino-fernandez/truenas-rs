use super::{Harness, call_tool, error_hints, error_kind, error_text, json, ok_payload};
use truenas_fake::recorded;

/// Source for the base rows: `crates/truenas-fake/fixtures/25.10.8/alert.list.scrub-running.json`.
/// Test fault: a long formatted message puts the alert list over the byte budget.
#[tokio::test]
async fn alert_list_rejects_arguments_and_enforces_byte_budget() {
    let h = Harness::with_limit(true, 1024).await;
    let tool = "truenas_list_alerts";
    for flag in ["limit", "offset", "sort", "filter"] {
        let refused = call_tool(&h.tools, tool, json!({(flag):1})).await;
        assert_eq!(error_kind(&refused), "usage");
    }
    assert_eq!(h.requests("alert.list"), [] as [serde_json::Value; 0]);
    let mut raw = recorded::result("25.10.8", "alert.list.scrub-running").unwrap();
    h.fake.answer("alert.list", raw.clone());
    let result = call_tool(&h.tools, tool, json!({})).await;
    assert_eq!(
        ok_payload(&result)["items"][0],
        json!({"datetime":"2026-11-21T07:46:04Z","dismissed":false,"formatted":"[recorded text]","level":"CRITICAL","uuid":"c7f30f25-3d64-4908-8fed-9746c6a02e76"})
    );
    assert_eq!(h.requests("alert.list"), [json!([])]);
    raw[1]["formatted"] = json!("a".repeat(1024));
    h.fake.answer("alert.list", raw);
    let refused = call_tool(&h.tools, tool, json!({})).await;
    assert_eq!(error_kind(&refused), "response_too_large");
    assert_eq!(
        error_hints(error_text(&refused)),
        vec!["Raise max_response_bytes or use truenas alert list."]
    );
}

#[tokio::test]
async fn app_list_projects_the_recorded_rows_and_narrows_on_the_wire() {
    let h = Harness::new(true).await;
    let method = "app.query";
    let raw = recorded::result("27.0.0-RC.1", "app.query.running").unwrap();
    h.fake.answer(method, raw);
    let args =
        json!({"filter":[{"field":"state","op":"=","value":"RUNNING"}],"sort":"name","limit":1});
    let result = call_tool(&h.tools, "truenas_list_apps", args).await;
    assert_eq!(
        ok_payload(&result),
        json!({"items":[{"name":"rs25-custom","state":"RUNNING","version":"1.0.0","upgrade_available":false}],"more":true})
    );
    assert_eq!(
        h.requests(method),
        [json!([[["state","=","RUNNING"]],{"offset":0,"order_by":["name"],"limit":2}])]
    );
}
