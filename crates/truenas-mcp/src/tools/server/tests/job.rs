use super::*;

const FOLLOW: &str = "truenas_follow_job";
const JOBS: &str = "core.get_jobs";

#[tokio::test]
async fn pool_scrub_returns_the_id_without_following() {
    let h = Harness::new(false).await;
    let method = "pool.scrub.scrub";
    let frames: Value = serde_json::from_str(truenas_fake::jobs::SCRUB_25).unwrap();
    h.fake.answer(method, frames[0]["params"]["id"].clone());
    for (action, wire) in [
        (None, "START"),
        (Some("pause"), "PAUSE"),
        (Some("stop"), "STOP"),
    ] {
        let mut args = json!({"name":"tank"});
        if let Some(action) = action {
            args["action"] = json!(action);
        }
        let reply = call_tool(&h.tools, "truenas_scrub_pool", args).await;
        assert_eq!(
            ok_payload(&reply),
            json!({
                "status":"done", "result":854, "notes":["Use truenas_follow_job with id 854 to follow this job. Only a full-admin key can follow it later."]
            })
        );
        assert_eq!(h.requests(method).last(), Some(&json!(["tank", wire])));
    }
    assert_eq!(h.requests(JOBS), [] as [Value; 0]);
    assert_eq!(h.requests("core.subscribe"), [] as [Value; 0]);
}

async fn harness(limit: usize) -> Harness {
    let h = Harness::with_limit(false, limit).await;
    h.fake.answer(
        "core.subscribe",
        json!("7fff6516-cf2e-4010-a97a-8425b38365b7"),
    );
    h
}

fn row() -> Value {
    let frames: Vec<Value> = serde_json::from_str(truenas_fake::jobs::SCRUB_25).unwrap();
    frames[2]["params"]["fields"].clone()
}

async fn follow_ok(h: &Harness, args: Value) -> Value {
    ok_payload(&call_tool(&h.tools, FOLLOW, args).await)
}

async fn follow_err(h: &Harness, args: Value) -> rmcp::model::CallToolResult {
    let reply = call_tool(&h.tools, FOLLOW, args).await;
    assert_eq!(reply.is_error, Some(true), "{reply:?}");
    reply
}

#[tokio::test]
async fn raw_job_returns_its_id_and_follow_can_time_out_with_null_progress() {
    let h = harness(4096).await;
    h.fake.answer("pool.scrub.scrub", json!(854));
    let started = h
        .call_ok(json!({"method":"pool.scrub.scrub","params":["tank","START"]}))
        .await;
    assert_eq!(started, json!({"status":"done","result":854,"notes":[]}));
    assert_eq!(h.requests(JOBS), [] as [Value; 0]);
    let mut running = row();
    running["progress"]["percent"] = Value::Null;
    h.fake.answer(JOBS, json!([running]));
    assert_eq!(
        follow_ok(&h, json!({"id":854,"wait_secs":1})).await,
        json!({"id":854,"state":"RUNNING","percent":null,"description":"[recorded text]"})
    );
    assert_eq!(h.requests("core.job_abort"), [] as [Value; 0]);
}

#[tokio::test]
async fn follow_keeps_untyped_results_and_enforces_the_byte_budget() {
    let h = harness(1024).await;
    let mut job = row();
    job["state"] = json!("SUCCESS");
    job["method"] = json!("core.bulk");
    job["result"] = json!([{"job_id":null,"result":"pong","error":null}]);
    h.fake.answer(JOBS, json!([job]));
    assert_eq!(
        follow_ok(&h, json!({"id":854})).await["result"],
        json!([{"job_id":null,"result":"pong","error":null}])
    );
    job["result"] = json!("a".repeat(2048));
    h.fake.answer(JOBS, json!([job]));
    assert_eq!(
        error_kind(&follow_err(&h, json!({"id":854})).await),
        "response_too_large"
    );
}

#[tokio::test]
async fn follow_distinguishes_job_outcomes_from_lookup_and_usage_errors() {
    let h = harness(4096).await;
    for args in [
        json!({"id":854,"wait_secs":301}),
        json!({"id":854,"yes":true}),
        json!({}),
    ] {
        assert_eq!(error_kind(&follow_err(&h, args).await), "usage");
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    h.fake.answer(JOBS, json!([]));
    assert_eq!(
        error_kind(&follow_err(&h, json!({"id":854})).await),
        "not_found"
    );
    let mut job = row();
    for (state, kind, message, method, errname) in [
        ("ABORTED", "job_aborted", "job aborted", None, None),
        (
            "FAILED",
            "job_failed",
            "pool.scrub.scrub: [EACCES] This key cannot run the requested scrub. [EACCES]",
            Some("pool.scrub.scrub"),
            Some("EACCES"),
        ),
    ] {
        job["state"] = json!(state);
        if state == "FAILED" {
            job["error"] = json!("[EACCES] This key cannot run the requested scrub.");
            job["exc_info"] = json!({"type":"CALL","errno":13,"errname":"EACCES"});
        }
        h.fake.answer(JOBS, json!([job]));
        let value = follow_ok(&h, json!({"id":854})).await;
        assert_eq!(
            value,
            json!({"id":854,"state":state,"description":"[recorded text]","percent":76,
            "error":{"kind":kind,"message":message,"method":method,"errname":errname,"hints":[],
            "retryable":false,"retry_after_secs":null,"outcome_unknown":false,"change_sent":false,"resource":null,"id":null,"job":null,"fingerprint":null}})
        );
    }
}

#[tokio::test]
async fn follow_bounds_a_stalled_lookup_and_zero_wait_reads_one_snapshot() {
    use std::time::{Duration, Instant};

    let h = harness(4096).await;
    h.fake.stall(JOBS);
    let start = Instant::now();
    let timed_out = tokio::time::timeout(
        Duration::from_secs(2),
        follow_ok(&h, json!({"id":854,"wait_secs":1})),
    )
    .await
    .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert_eq!(
        timed_out,
        json!({"id":854,"state":null,"percent":null,"description":null})
    );
    assert_eq!(h.requests(JOBS).len(), 1);
    h.fake.answer(JOBS, json!([row()]));
    let snapshot = follow_ok(&h, json!({"id":854,"wait_secs":0})).await;
    assert_eq!(
        snapshot,
        json!({"id":854,"state":"RUNNING","percent":76,"description":"[recorded text]"})
    );
}

#[tokio::test]
async fn job_reads_translate_the_window_and_preserve_results() {
    let h = Harness::new(true).await;
    let job =
        truenas_fake::jobs::job_with_sensitive_result(crate::tools::test_support::TEST_API_KEY)
            .unwrap();
    h.fake.answer(JOBS, json!([job]));
    let args = json!({"filter":[{"field":"description","op":"^","value":"["}],"sort":"-percent","limit":1,"offset":0});
    let reply = call_tool(&h.tools, "truenas_list_jobs", args).await;
    let page = ok_payload(&reply);
    assert_eq!(
        h.requests(JOBS),
        [
            json!([[["progress.description","^","["]],{"order_by":["-progress.percent"],"limit":2,"offset":0,"select":truenas_core::Job::SELECT}])
        ]
    );
    let expected = json!({
        "id":854,"method":"pool.scrub.scrub","state":"RUNNING","percent":76,
        "description":"[recorded text]","time_started":"2026-11-24T01:16:52Z",
        "time_finished":null,"abortable":false,"error":null,
        "result":job["result"]
    });
    assert_eq!(page, json!({"items":[expected],"more":false}));
    h.fake.answer(JOBS, json!([job]));
    let show = call_tool(&h.tools, "truenas_get_job", json!({"id":854})).await;
    assert_eq!(ok_payload(&show), expected);
    assert_eq!(h.requests(JOBS).last(), Some(&json!([[["id", "=", 854]]])));
    // The read-only key's job list is empty.
    h.fake.answer(JOBS, json!([]));
    let hidden = call_tool(&h.tools, "truenas_get_job", json!({"id":854})).await;
    assert_eq!(error_kind(&hidden), "not_found");
}

#[tokio::test]
async fn job_abort_sends_the_previewed_id_once_and_reports_only_the_request() {
    let h = Harness::new(false).await;
    let name = "truenas_abort_job";
    h.fake.answer(JOBS, json!([row()]));
    h.fake.answer(
        "core.job_abort",
        truenas_fake::recorded::result("27.0.0-RC.1", "core.job_abort").unwrap(),
    );
    assert_eq!(
        error_kind(&call_tool(&h.tools, name, json!({"id":854,"yes":true})).await),
        "usage"
    );
    let preview = ok_payload(&call_tool(&h.tools, name, json!({"id":854,"dry_run":true})).await);
    assert_eq!(
        preview,
        json!({"status":"preview","preview":{
            "method":"core.job_abort","params":[854],"class":"destructive","at_stake":[
                "Job 854 (pool.scrub.scrub) is RUNNING at 76%: [recorded text].",
                "The work may carry on or be left partly done."
            ]
        }})
    );
    let pending = h
        .tools
        .call_tool(
            CallToolRequestParams::new(name).with_arguments(arguments(json!({"id":854}))),
            h.capable(),
        )
        .await
        .unwrap();
    let (shown, state) = form_preview(pending);
    assert_eq!(shown, preview["preview"]);
    assert_eq!(h.requests("core.job_abort"), [] as [Value; 0]);
    let retry = CallToolRequestParams::new(name)
        .with_arguments(arguments(json!({"id":854})))
        .with_request_state(state)
        .with_input_responses(BTreeMap::from([(
            "confirm".into(),
            json!({"action":"accept","content":{"confirm":true}}),
        )]));
    let done = complete(h.tools.call_tool(retry.clone(), h.capable()).await);
    assert_eq!(
        ok_payload(&done),
        json!({"status":"done","result":{"id":854,"abort_requested":true},"notes":[]})
    );
    let replay = complete(h.tools.call_tool(retry, h.capable()).await);
    assert_eq!(error_kind(&replay), "confirmation_invalid");
    assert_eq!(h.requests("core.job_abort"), [json!([854])]);
    assert_eq!(h.requests(JOBS).len(), 2);
}
