use super::{
    BTreeMap, CallToolRequestParams, Harness, Value, arguments, call_tool, complete, error_field,
    error_hints, error_kind, error_message, error_text, form_preview, json, ok_payload,
};
use rmcp::ServerHandler as _;
use truenas_fake::recorded;

/// Test fault: the snapshot disappears between create and read-back.
/// The caller is told that creation succeeded even though the new snapshot could not be returned.
#[tokio::test]
async fn snapshot_tools_share_exact_dataset_and_read_back_created_record() {
    let h = Harness::new(false).await;
    let id = "tank/rs-test-snapshots@early";
    recorded::snapshot_created(&h.fake, "27.0.0-RC.1").unwrap();
    let window = json!({"dataset":"tank/rs-test-snapshots","filter":[{"field":"used","op":">","value":0}],"sort":"-creation","offset":1,"limit":2});
    let result = call_tool(&h.tools, "truenas_list_snapshots", window).await;
    let page = ok_payload(&result);
    let record = json!({
        "id": "tank/rs-test-snapshots@early",
        "dataset": "tank/rs-test-snapshots",
        "snapshot_name": "early",
        "pool": "tank",
        "used": 81_920,
        "creation": "2026-11-30T19:39:15Z"
    });
    assert_eq!(page["items"], json!([record]));
    assert_eq!(page["more"], false);
    let args = json!({"dataset":"tank/rs-test-snapshots","name":"early"});
    let done = call_tool(&h.tools, "truenas_create_snapshot", args.clone()).await;
    assert_eq!(
        ok_payload(&done),
        json!({"status":"done","notes":["created tank/rs-test-snapshots@early"],"result":record})
    );
    let extra = json!({"properties":["creation","used"]});
    assert_eq!(
        h.requests("pool.snapshot.query"),
        [
            json!([[["pool","!=","boot-pool"],["dataset","=","tank/rs-test-snapshots"],["properties.used.parsed",">",0]], {"extra":extra,"order_by":["-properties.creation.parsed"],"limit":3,"offset":1,"select":truenas_core::Snapshot::SELECT}]),
            json!([[["id","=",id]],{"extra":extra,"limit":1,"select":truenas_core::Snapshot::SELECT}]),
        ]
    );
    assert_eq!(
        h.requests("pool.snapshot.create"),
        [json!([{"dataset":"tank/rs-test-snapshots","name":"early"}])]
    );
    h.fake.answer("pool.snapshot.query", json!([]));
    let failed = call_tool(&h.tools, "truenas_create_snapshot", args).await;
    assert_eq!(error_kind(&failed), "unexpected_response");
    assert_eq!(
        error_message(&failed),
        "unexpected response from TrueNAS to pool.snapshot.query"
    );
    let text = error_text(&failed);
    assert_eq!(error_field(text, "change_sent"), Some("true"));
    assert!(
        error_hints(text)
            .iter()
            .any(|hint| hint.contains("snapshot was created"))
    );
}

#[tokio::test]
async fn snapshot_tools_reject_bad_ids_and_dataset_types_before_connecting() {
    let h = Harness::new(false).await;
    for (name, args) in [
        (
            "truenas_create_snapshot",
            json!({"dataset":"tank@media","name":"nightly"}),
        ),
        (
            "truenas_create_snapshot",
            json!({"dataset":"","name":"nightly"}),
        ),
        (
            "truenas_create_snapshot",
            json!({"dataset":"tank/media","name":""}),
        ),
        (
            "truenas_create_snapshot",
            json!({"dataset":"tank/media","name":"a@b"}),
        ),
        ("truenas_list_snapshots", json!({"dataset":null})),
        ("truenas_list_snapshots", json!({"dataset":12})),
        ("truenas_list_snapshots", json!({"descendants":true})),
    ] {
        let result = call_tool(&h.tools, name, args).await;
        assert_eq!(error_kind(&result), "usage");
    }
    assert_eq!(h.requests("pool.snapshot.create"), [] as [Value; 0]);
    assert_eq!(h.fake.received(), [] as [truenas_fake::Received; 0]);
}

#[tokio::test]
async fn snapshot_confirmation_obeys_settings_and_client_capabilities() {
    use super::ConfirmDestructive::{Auto, Off};
    for (tool, method, id, field, effects) in [
        (
            "truenas_delete_snapshot",
            "pool.snapshot.delete",
            "tank/rs-test-snapshots@early",
            "deleted",
            json!([
                "This snapshot was created at 2026-11-30T19:38:57Z.",
                "It uses 65536 bytes.",
                "This snapshot will be destroyed and cannot be brought back."
            ]),
        ),
        (
            "truenas_rollback_snapshot",
            "pool.snapshot.rollback",
            "tank/rs-test-snapshots@late",
            "rolled_back",
            json!([
                "Everything written to the dataset since this snapshot will be lost.",
                "Newer snapshots on this dataset: 0."
            ]),
        ),
    ] {
        let expected =
            json!({"method":method,"params":[id],"class":"destructive","at_stake":effects});
        for (policy, form) in super::confirmation::clients() {
            let mut h = Harness::new(false).await;
            h.tools = h.tools.with_confirm_destructive(policy);
            recorded::snapshot_changes(&h.fake, "25.10.8").unwrap();
            let case = super::Confirmation {
                tool,
                args: json!({"id":id}),
                preview: &expected,
            };
            let result = case.run(&h, form, || {}, || {}).await;
            let reads = if method == "pool.snapshot.delete" {
                1
            } else {
                2
            };
            let sends_directly = policy == Off || (policy == Auto && !form);
            let previews = if sends_directly || result.is_none() {
                1
            } else {
                2
            };
            assert_eq!(h.requests("pool.snapshot.query").len(), reads * previews);
            if let Some(done) = result {
                assert_eq!(
                    done,
                    json!({"status":"done","result":{"id":id,(field):true},"notes":[]})
                );
                assert_eq!(h.requests(method), [json!([id])]);
            }
        }
    }
}

#[tokio::test]
async fn snapshot_tools_gate_access_validate_ids_and_bind_confirmations() {
    let id = "tank/rs-test-snapshots@early";
    let accept = BTreeMap::from([(
        "confirm".into(),
        json!({"action":"accept","content":{"confirm":true}}),
    )]);
    for (tool, other) in [
        ("truenas_delete_snapshot", "truenas_rollback_snapshot"),
        ("truenas_rollback_snapshot", "truenas_delete_snapshot"),
    ] {
        let ro = Harness::new(true).await;
        assert!(ro.tools.get_tool(tool).is_none());
        for dry in [false, true] {
            let refused = call_tool(&ro.tools, tool, json!({"id":id,"dry_run":dry})).await;
            assert_eq!(error_kind(&refused), "access_refused");
        }
        assert_eq!(ro.fake.received(), [] as [super::Received; 0]);

        let h = Harness::new(false).await;
        for invalid in [json!({"id":"a@b@c"}), json!({"id":id,"yes":true})] {
            assert_eq!(
                error_kind(&call_tool(&h.tools, tool, invalid).await),
                "usage"
            );
        }
        assert_eq!(h.fake.received(), [] as [super::Received; 0]);
        recorded::snapshot_changes(&h.fake, "25.10.8").unwrap();
        let challenge = h
            .tools
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(arguments(json!({"id":id}))),
                h.capable(),
            )
            .await
            .unwrap();
        let (_, state) = form_preview(challenge);
        for (name, target) in [(tool, "tank/rs-test-snapshots@late"), (other, id)] {
            let retry = CallToolRequestParams::new(name)
                .with_arguments(arguments(json!({"id":target})))
                .with_request_state(state.clone())
                .with_input_responses(accept.clone());
            let response = complete(h.tools.call_tool(retry, h.capable()).await);
            assert_eq!(error_kind(&response), "confirmation_invalid");
        }
        assert!(
            h.requests("pool.snapshot.rollback").is_empty()
                && h.requests("pool.snapshot.delete").is_empty()
        );
    }
}
