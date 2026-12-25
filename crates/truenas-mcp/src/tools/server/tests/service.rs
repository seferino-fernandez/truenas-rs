use super::*;
use crate::tools::Method;

#[tokio::test]
async fn service_confirmation_obeys_the_setting_and_client_capabilities() {
    for (tool, method, after, effect) in [
        (
            "truenas_stop_service",
            "service.stop",
            "STOPPED",
            "Stopping it interrupts clients using it.",
        ),
        (
            "truenas_restart_service",
            "service.restart",
            "RUNNING",
            "Restarting it interrupts clients using it.",
        ),
    ] {
        let expected = json!({"method":method,"class":"destructive","params":["ftp"],"at_stake":["The service is running.", effect]});
        for (policy, form) in confirmation::clients() {
            check_confirmation(tool, after, &expected, policy, form).await;
        }
    }
}

async fn check_confirmation(
    tool: &'static str,
    after: &str,
    expected: &Value,
    policy: ConfirmDestructive,
    form: bool,
) {
    use ConfirmDestructive::{Auto, Off};
    let method = expected["method"].as_str().unwrap();
    let mut h = Harness::new(false).await;
    h.tools = h.tools.with_confirm_destructive(policy);
    truenas_fake::recorded::ftp_change(&h.fake, "service.start").unwrap();
    let case = Confirmation {
        tool,
        args: json!({"service":"ftp"}),
        preview: expected,
    };
    let Some(value) = case
        .run(
            &h,
            form,
            || assert_eq!(h.requests("service.query").len(), 2),
            || truenas_fake::recorded::ftp_change(&h.fake, method).unwrap(),
        )
        .await
    else {
        return;
    };
    assert_service_done(&value, tool, after);
    assert_eq!(h.requests(method), [json!(["ftp"])]);
    let queries = h.requests("service.query");
    let sends_directly = policy == Off || (policy == Auto && !form);
    let query_count = if sends_directly { 2 } else { 3 };
    let read_back =
        json!([[["service","=","ftp"]],{"limit":1,"select":truenas_core::Service::SELECT}]);
    assert_eq!(
        (queries.len(), queries.last()),
        (query_count, Some(&read_back))
    );
}

fn assert_service_done(value: &Value, tool: &str, after: &str) {
    assert_eq!(value["status"], "done");
    let note = if tool == "truenas_stop_service" {
        "Sent the service stop request."
    } else {
        "Sent the service restart request."
    };
    assert_eq!(value["notes"], json!([note]));
    assert_eq!(
        value["result"],
        json!({"service":"ftp","id":6,"state":after,"enable":false})
    );
}

#[tokio::test]
async fn service_confirmation_binds_tool_and_name_and_checks_access_before_preview() {
    let ro = Harness::new(true).await;
    for tool in ["truenas_stop_service", "truenas_restart_service"] {
        assert!(ro.tools.get_tool(tool).is_none());
        for dry in [false, true] {
            let refused = call_tool(&ro.tools, tool, json!({"service":"ftp","dry_run":dry})).await;
            assert_eq!(error_kind(&refused), "access_refused");
        }
    }
    assert_eq!(ro.fake.received(), [] as [Received; 0]);

    let h = Harness::new(false).await;
    truenas_fake::recorded::ftp_change(&h.fake, "service.stop").unwrap();
    let first = h
        .tools
        .call_tool(
            CallToolRequestParams::new("truenas_stop_service")
                .with_arguments(arguments(json!({"service":"ftp"}))),
            h.capable(),
        )
        .await
        .unwrap();
    let (_, state) = form_preview(first);
    let accept = BTreeMap::from([(
        "confirm".into(),
        json!({"action":"accept","content":{"confirm":true}}),
    )]);
    for (tool, name) in [
        ("truenas_stop_service", "cifs"),
        ("truenas_restart_service", "ftp"),
    ] {
        let retry = CallToolRequestParams::new(tool)
            .with_arguments(arguments(json!({"service":name})))
            .with_request_state(state.clone())
            .with_input_responses(accept.clone());
        let refused = complete(h.tools.call_tool(retry, h.capable()).await);
        assert_eq!(error_kind(&refused), "confirmation_invalid");
    }
    assert_eq!(h.requests("service.query").len(), 1);
    assert!(h.requests("service.stop").is_empty() && h.requests("service.restart").is_empty());
}

#[tokio::test]
async fn writes_require_access_even_for_preview_and_reject_invalid_inputs() {
    for (name, method, args, params) in write_examples() {
        let read = Harness::new(true).await;
        let write = Harness::new(false).await;
        let tool = write.tools.get_tool(name).unwrap();
        let mut preview = args.clone();
        preview["dry_run"] = json!(true);
        for request in [args.clone(), preview.clone()] {
            let result = call_tool(&read.tools, name, request).await;
            assert_eq!(error_kind(&result), "access_refused");
        }
        let result = call_tool(&write.tools, name, preview).await;
        assert_eq!(
            ok_payload(&result),
            json!({"status":"preview","preview":{"method":method,"class":"write","params":params,"at_stake":[]}})
        );
        let input = jsonschema::validator_for(&json!(tool.input_schema)).unwrap();
        for invalid in invalid_write_inputs(name, args.clone()) {
            assert!(!input.is_valid(&invalid));
            let refused = call_tool(&write.tools, name, invalid).await;
            assert_eq!(error_kind(&refused), "usage");
        }
        assert_eq!(read.fake.received(), [] as [Received; 0]);
        assert_eq!(write.fake.received(), [] as [Received; 0]);
        let literal = masked_write_input(name, args);
        let _reply = call_tool(&write.tools, name, literal).await;
        let requests = write.requests(method);
        assert!(
            matches!(requests.as_slice(), [sent] if sent.to_string().contains(r#""********""#)),
            "{method}: {requests:?}"
        );
    }
}

fn write_examples() -> [(&'static str, &'static str, Value, Value); 7] {
    [
        (
            "truenas_create_nfs_share",
            "sharing.nfs.create",
            json!({"path":"/mnt/tank/media"}),
            json!([{"path":"/mnt/tank/media"}]),
        ),
        (
            "truenas_create_smb_share",
            "sharing.smb.create",
            json!({"name":"media","path":"/mnt/tank/media"}),
            json!([{"name":"media","path":"/mnt/tank/media"}]),
        ),
        (
            "truenas_scrub_pool",
            "pool.scrub.scrub",
            json!({"name":"tank"}),
            json!(["tank", "START"]),
        ),
        (
            "truenas_create_snapshot",
            "pool.snapshot.create",
            json!({"dataset":"tank/media","name":"nightly"}),
            json!([{"dataset":"tank/media","name":"nightly"}]),
        ),
        (
            "truenas_create_dataset",
            "pool.dataset.create",
            json!({"name":"tank/scratch"}),
            json!([{"name":"tank/scratch"}]),
        ),
        (
            "truenas_start_service",
            "service.start",
            json!({"service":"ftp"}),
            json!(["ftp"]),
        ),
        (
            "truenas_update_service",
            "service.update",
            json!({"service":"ftp","enable":false}),
            json!(["ftp",{"enable":false}]),
        ),
    ]
}

fn masked_write_input(name: &str, mut masked: Value) -> Value {
    match name {
        "truenas_scrub_pool"
        | "truenas_create_smb_share"
        | "truenas_create_dataset"
        | "truenas_create_snapshot" => {
            masked["name"] = json!("********");
        }
        "truenas_create_nfs_share" => masked["path"] = json!("********"),
        _ => masked["service"] = json!("********"),
    }
    masked
}

fn invalid_write_inputs(name: &str, mut with_yes: Value) -> Vec<Value> {
    with_yes["yes"] = json!(true);
    let mut inputs = vec![with_yes];
    match name {
        "truenas_create_nfs_share" => inputs.extend([
            json!({}),
            json!({"path":"/mnt/tank/media","networks":null}),
            json!({"path":"/mnt/tank/media","hosts":"x"}),
            json!({"path":"/mnt/tank/media","ro":null}),
        ]),
        "truenas_create_smb_share" => inputs.extend([
            json!({"name":"media"}),
            json!({"name":"media","path":null}),
            json!({"name":"media","path":"/mnt/tank/media","readonly":null}),
        ]),
        "truenas_update_service" => inputs.extend([
            json!({"service":"ftp"}),
            json!({"service":"ftp","enable":"false"}),
            json!({"service":"ftp","enable":true,"extra":1}),
        ]),
        "truenas_scrub_pool" => inputs.extend([
            json!({"action":"start"}),
            json!({"name":"tank","action":"abort"}),
        ]),
        _ => {}
    }
    inputs
}

/// Live test `empty_service_query` checks that a query with no matching service returns an empty array.
/// Test fault: the service disappears between a successful write and read-back.
/// The caller is told the change completed even though the resulting state could not be read.
#[tokio::test]
async fn service_done_contains_the_record_and_cli_note() {
    for (name, method, args, params, state, enable, note) in [
        (
            "truenas_start_service",
            "service.start",
            json!({"service":"ftp"}),
            json!(["ftp"]),
            "RUNNING",
            false,
            "Sent the service start request.",
        ),
        (
            "truenas_update_service",
            "service.update",
            json!({"service":"ftp","enable":true}),
            json!(["ftp",{"enable":true}]),
            "STOPPED",
            true,
            "Enabled service startup at boot.",
        ),
    ] {
        let h = Harness::new(false).await;
        truenas_fake::recorded::ftp_change(&h.fake, method).unwrap();
        let result = call_tool(&h.tools, name, args.clone()).await;
        let done = ok_payload(&result);
        assert_eq!(
            done,
            json!({"status":"done","notes":[note],"result":{"id":6,"service":"ftp","state":state,"enable":enable}})
        );
        assert_eq!(h.requests(method), [params]);
        assert_eq!(
            h.requests("service.query"),
            [json!([[["service","=","ftp"]],{"limit":1,"select":truenas_core::Service::SELECT}])]
        );

        h.fake.answer("service.query", json!([]));
        let failed = call_tool(&h.tools, name, args).await;
        assert_eq!(error_kind(&failed), "unexpected_response");
        assert_eq!(
            error_message(&failed),
            "unexpected response from TrueNAS to service.query"
        );
        let text = error_text(&failed);
        assert_eq!(error_field(text, "change_sent"), Some("true"));
        assert!(
            error_hints(text)
                .iter()
                .any(|hint| hint.contains("change was sent and completed"))
        );
    }
}

#[tokio::test]
async fn service_list_validates_fields_and_returns_a_window() {
    let h = Harness::new(true).await;
    let tool = h.tools.get_tool("truenas_list_services").unwrap();
    let input = jsonschema::validator_for(&json!(tool.input_schema)).unwrap();
    for field in ["service", "enable", "id", "state", "pids"] {
        assert_eq!(
            input.is_valid(&json!({"filter":[{"field":field,"op":"=","value":false}]})),
            field != "pids"
        );
    }
    let refused = call_tool(&h.tools, "truenas_list_services", json!({"sort":"-state"})).await;
    assert_eq!(error_kind(&refused), "usage");
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    truenas_fake::recorded::ftp_change(&h.fake, "service.update").unwrap();
    let result = call_tool(
        &h.tools,
        "truenas_list_services",
        json!({"filter":[{"field":"enable","op":"=","value":true}],"sort":"service","limit":1}),
    )
    .await;
    assert_eq!(
        ok_payload(&result),
        json!({"items":[{"id":6,"service":"ftp","state":"STOPPED","enable":true}],"more":false})
    );
    assert_eq!(
        h.requests("service.query"),
        [
            json!([[["enable","=",true]],{"order_by":["service"],"limit":2,"offset":0,"select":truenas_core::Service::SELECT}])
        ]
    );
}

#[tokio::test]
async fn every_change_tool_obeys_the_access_decision() {
    use truenas_core::access::{self, Decision};
    use truenas_fake::recorded;
    let mut h = Harness::new(false).await;
    h.tools = h
        .tools
        .with_confirm_destructive(ConfirmDestructive::Require);
    let release = "25.10.8";
    recorded::dataset_changes(&h.fake, release).unwrap();
    recorded::snapshot_changes(&h.fake, release).unwrap();
    recorded::nfs_shares(&h.fake, release).unwrap();
    recorded::smb_shares(&h.fake, release).unwrap();
    recorded::ftp_change(&h.fake, "service.start").unwrap();
    h.fake.answer(
        "core.get_jobs",
        recorded::result(release, "core.get_jobs.unselected").unwrap(),
    );
    for route in h.tools.routes.values() {
        let Method::Fixed(method) = route.rules.method else {
            continue;
        };
        let class = route.rules.class();
        if class == MethodClass::Read {
            continue;
        }
        let tool = &route.tool;
        let args = change_arguments(&tool.name);
        let mut dry_run = args.clone();
        dry_run["dry_run"] = json!(true);
        let sent = h.requests(method).len();
        let reply = call_tool(&h.tools, &tool.name, dry_run).await;
        assert_eq!(h.requests(method).len(), sent, "dry run sent {method}");
        let preview = ok_payload(&reply);
        assert_eq!(preview["status"], "preview", "{method}: {preview}");
        assert_eq!(preview["preview"]["method"], method);
        assert_eq!(preview["preview"]["class"], json!(class));

        let before = h.fake.received();
        let challenge = MethodClass::with_test_class(
            method,
            MethodClass::Destructive,
            h.tools.call_tool(
                CallToolRequestParams::new(tool.name.clone())
                    .with_arguments(arguments(args.clone())),
                h.capable(),
            ),
        )
        .await
        .unwrap();
        let (shown, _state) = form_preview(challenge);
        assert_eq!(shown["method"], method);
        assert_eq!(shown["class"], "destructive");
        assert_eq!(h.requests(method).len(), sent, "{method}");
        if class == MethodClass::Write {
            assert_eq!(h.fake.received(), before, "{method}");
        }

        let raw = h.tools.identity.client.call(method, ());
        let expected = access::Policy::new(MethodClass::Destructive, access::Confirmation::Require)
            .decide(raw)
            .await;
        let result = call_tool(&h.tools, &tool.name, args).await;
        match expected {
            Ok(Decision::Send { .. }) => assert_eq!(h.requests(method).len(), sent + 1, "{method}"),
            Err(truenas_core::Error::ConfirmationRequired { .. }) => {
                assert_eq!(error_kind(&result), "confirmation_required");
                assert_eq!(error_field(error_text(&result), "method"), Some(method));
                assert_eq!(h.requests(method).len(), sent);
            }
            _ => panic!("unexpected non-interactive decision for {method}"),
        }
    }
}

#[tokio::test]
async fn read_only_mode_refuses_every_change_tool() {
    let h = Harness::new(true).await;
    let mut checked = 0;
    for route in h.tools.routes.values() {
        if !matches!(route.rules.method, Method::Fixed(_))
            || route.rules.class() == MethodClass::Read
        {
            continue;
        }
        let name = &route.tool.name;
        let reply = call_tool(&h.tools, name, change_arguments(name)).await;
        assert_eq!(error_kind(&reply), "access_refused", "{name}");
        checked += 1;
    }
    assert_ne!(checked, 0);
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

fn change_arguments(name: &str) -> Value {
    match name {
        "truenas_create_nfs_share" => json!({"path":"/mnt/tank/media"}),
        "truenas_create_smb_share" => json!({"name":"media","path":"/mnt/tank/media"}),
        "truenas_update_nfs_share" => json!({"id":1,"enabled":false}),
        "truenas_update_smb_share" => json!({"id":5,"enabled":false}),
        "truenas_delete_nfs_share" => json!({"id":1}),
        "truenas_delete_smb_share" => json!({"id":5}),
        "truenas_abort_job" => json!({"id":89}),
        "truenas_scrub_pool" => json!({"name":"tank"}),
        "truenas_create_snapshot" => json!({"dataset":"tank/rs-test-snapshots","name":"early"}),
        "truenas_delete_snapshot" => {
            json!({"id":"tank/rs-test-snapshots@early"})
        }
        "truenas_rollback_snapshot" => json!({"id":"tank/rs-test-snapshots@late"}),
        "truenas_create_dataset" => json!({"name":"tank/rs-test-change"}),
        "truenas_delete_dataset" => json!({"id":"tank/rs-test-change"}),
        "truenas_update_dataset" => json!({"id":"tank/rs-test-change","readonly":false}),
        "truenas_start_service" | "truenas_stop_service" | "truenas_restart_service" => {
            json!({"service":"ftp"})
        }
        "truenas_update_service" => json!({"service":"ftp","enable":false}),
        unknown => panic!("missing change arguments for {unknown}"),
    }
}
