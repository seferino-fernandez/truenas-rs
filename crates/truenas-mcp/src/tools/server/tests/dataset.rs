use rmcp::ServerHandler as _;

use super::{
    BTreeMap, CallToolRequestParams, Harness, Value, arguments, call_tool, complete, error_field,
    error_kind, error_message, error_text, form_preview, json, ok_payload,
};

#[tokio::test]
async fn dataset_list_checks_refusals_and_fits_fifty_recorded_filesystems() {
    let h = Harness::with_limit(true, 64 * 1024).await;
    let tool = "truenas_list_datasets";
    let method = "pool.dataset.query";
    for (args, reason) in [
        (json!({"sort":"quota"}), "nullable"),
        (json!({"sort":"comments"}), "nullable"),
        (
            json!({"filter":[{"field":"comments","op":"!=","value":"a"}]}),
            "TrueNAS would skip every dataset that has no comment",
        ),
    ] {
        let reply = call_tool(&h.tools, tool, args).await;
        assert_eq!(error_kind(&reply), "usage");
        assert!(error_message(&reply).contains(reason));
    }
    assert_eq!(h.requests(method), [] as [Value; 0]);
    let recording = truenas_fake::recorded::result("27.0.0-RC.1", method).unwrap();
    let fs = recording
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "tank/rs-test-listed")
        .unwrap();
    h.fake.answer(method, Value::Array(vec![fs.clone(); 51]));
    let args =
        json!({"filter":[{"field":"comments","op":"^","value":"inventory"}],"sort":"-compression"});
    let page = ok_payload(&call_tool(&h.tools, tool, args).await);
    assert_eq!(
        h.requests(method),
        [
            json!([[["user_properties.comments.parsed","^","inventory"]],{"select":truenas_core::Dataset::SELECT,"order_by":["-compression.parsed"],"limit":51,"offset":0}])
        ]
    );
    assert_eq!(page["more"], true);
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 50);
    assert_eq!(items[0]["type"], "FILESYSTEM");
    assert_eq!(items[0]["comments"], "inventory-check");
    assert_eq!(
        items[0]["quota"],
        json!({"value":1_073_741_824,"raw":"1073741824","source":"LOCAL"})
    );
    assert!(page.to_string().len() <= 64 * 1024);
}

#[tokio::test]
async fn dataset_create_checks_input_and_returns_the_record_and_note() {
    let h = Harness::new(false).await;
    let name = "tank/rs-test-created";
    let method = "pool.dataset.create";
    let tool = h.tools.get_tool("truenas_create_dataset").unwrap();
    let input = jsonschema::validator_for(&json!(tool.input_schema)).unwrap();
    for invalid in [
        json!({"id":name}),
        json!({"name":name,"quota":"1GiB"}),
        json!({"name":name,"quota":null}),
        json!({"name":name,"share_type":"APPS"}),
        json!({"name":name,"create_ancestors":null}),
        json!({"name":name,"encryption":true}),
    ] {
        assert!(!input.is_valid(&invalid));
        let old_id = invalid.get("id").is_some();
        let result = call_tool(&h.tools, "truenas_create_dataset", invalid).await;
        if old_id {
            assert!(error_message(&result).contains(r#"unknown arguments: "id"."#));
        }
        assert_eq!(error_kind(&result), "usage");
    }
    assert_eq!(h.fake.received(), [] as [truenas_fake::Received; 0]);
    h.fake.answer(
        method,
        truenas_fake::recorded::result("25.10.8", method).unwrap(),
    );
    let args = json!({"name":name,"comments":"create-check","quota":1_073_741_824,"share_type":"generic","create_ancestors":false});
    assert!(input.is_valid(&args));
    let response = call_tool(&h.tools, "truenas_create_dataset", args).await;
    let done = ok_payload(&response);
    assert_eq!(done["status"], "done");
    assert_eq!(done["notes"], json!(["created tank/rs-test-created"]));
    let row = &done["result"];
    assert_eq!(row["id"], name);
    assert_eq!(row["type"], "FILESYSTEM");
    assert_eq!(row["comments"], "create-check");
    assert_eq!(row["quota"]["value"], 1_073_741_824);
    assert_eq!(
        h.requests(method),
        [
            json!([{"name":name,"comments":"create-check","quota":1_073_741_824,"share_type":"GENERIC","create_ancestors":false}])
        ]
    );

    h.fake.answer(method, json!({"id":null}));
    let unnamed = call_tool(&h.tools, "truenas_create_dataset", json!({"name":name})).await;
    assert_eq!(error_kind(&unnamed), "unexpected_response");
    assert_eq!(
        error_field(error_text(&unnamed), "change_sent"),
        Some("true")
    );
}

#[tokio::test]
async fn dataset_tools_confirm_each_change_for_each_policy_and_client() {
    let id = "tank/rs-test-change";
    for (tool, method, args, wire) in [
        (
            "truenas_update_dataset",
            "pool.dataset.update",
            json!({"id":id,"quota":null,"readonly":false}),
            json!([id,{"quota":null,"readonly":"OFF"}]),
        ),
        (
            "truenas_delete_dataset",
            "pool.dataset.delete",
            json!({"id":id}),
            json!([id]),
        ),
    ] {
        for (policy, form) in super::confirmation::clients() {
            check_dataset_confirmation((tool, method), &args, &wire, policy, form).await;
        }
    }
}

async fn check_dataset_confirmation(
    (tool, method): (&'static str, &str),
    args: &Value,
    wire: &Value,
    policy: super::ConfirmDestructive,
    form: bool,
) {
    use super::ConfirmDestructive;
    let id = "tank/rs-test-change";
    let mut h = Harness::new(false).await;
    h.tools = h.tools.with_confirm_destructive(policy);
    truenas_fake::recorded::dataset_changes(&h.fake, "25.10.8").unwrap();
    let effects = if tool == "truenas_update_dataset" {
        vec![
            "The quota is 1073741824 bytes and will be cleared.",
            "Read-only is ON and will be set to OFF, permitting writes.",
        ]
    } else {
        vec!["Deleting tank/rs-test-change destroys its data (98304 bytes used)."]
    };
    let expected = json!({"method":method,"class":"destructive","params":wire,"at_stake":effects});
    let select = if tool == "truenas_update_dataset" {
        truenas_core::Dataset::SELECT
    } else {
        &["used", "children"]
    };
    let query = json!([[["id","=",id]],{"limit":1,"select":select}]);
    let sends_directly =
        policy == ConfirmDestructive::Off || (policy == ConfirmDestructive::Auto && !form);
    let reads = if sends_directly { 1 } else { 2 };
    let case = super::Confirmation {
        tool,
        args: args.clone(),
        preview: &expected,
    };
    let Some(done) = case
        .run(
            &h,
            form,
            || assert_eq!(h.requests("pool.dataset.query"), vec![query.clone(); 2]),
            || {},
        )
        .await
    else {
        return;
    };
    assert_dataset_done(tool, id, &done);
    assert_eq!(h.requests(method), std::slice::from_ref(wire));
    assert_eq!(h.requests("pool.dataset.query"), vec![query; reads]);
}

fn assert_dataset_done(tool: &str, id: &str, done: &Value) {
    assert_eq!(done["status"], "done");
    if tool == "truenas_update_dataset" {
        assert_eq!(done["result"]["id"], id);
        assert_eq!(done["result"]["comments"], "change-check");
        assert_eq!(done["notes"], json!(["updated tank/rs-test-change"]));
    } else {
        assert_eq!(done["result"], json!({"id":id,"deleted":true}));
        assert_eq!(done["notes"], json!([]));
    }
}

#[tokio::test]
async fn dataset_confirmation_rejects_other_targets_and_tools_and_gates_dry_runs() {
    let id = "tank/rs-test-change";
    super::confirmation::assert_gated(
        ["truenas_delete_dataset", "truenas_update_dataset"],
        json!(id),
    )
    .await;
    let h = Harness::new(false).await;
    truenas_fake::recorded::dataset_changes(&h.fake, "25.10.8").unwrap();
    for (tool, other, args) in [
        (
            "truenas_delete_dataset",
            "truenas_update_dataset",
            json!({"id":id}),
        ),
        (
            "truenas_update_dataset",
            "truenas_delete_dataset",
            json!({"id":id,"comments":"test"}),
        ),
    ] {
        let first = h
            .tools
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(arguments(args.clone())),
                h.capable(),
            )
            .await
            .unwrap();
        let (_, state) = form_preview(first);
        let accept = BTreeMap::from([(
            "confirm".into(),
            json!({"action":"accept","content":{"confirm":true}}),
        )]);
        for (name, target) in [(other, id), (tool, "tank/other")] {
            let mut altered = args.clone();
            altered["id"] = json!(target);
            if name == "truenas_delete_dataset" {
                altered.as_object_mut().unwrap().remove("comments");
            }
            let retry = CallToolRequestParams::new(name)
                .with_arguments(arguments(altered))
                .with_request_state(state.clone())
                .with_input_responses(accept.clone());
            let res = complete(h.tools.call_tool(retry, h.capable()).await);
            assert_eq!(error_kind(&res), "confirmation_invalid");
        }
    }
    assert!(
        h.requests("pool.dataset.delete").is_empty()
            && h.requests("pool.dataset.update").is_empty()
    );
}

#[tokio::test]
async fn dataset_update_requires_a_change_and_preserves_optional_values() {
    let h = Harness::new(false).await;
    let id = "tank/rs-test-change";
    let input = jsonschema::validator_for(&json!(
        h.tools
            .get_tool("truenas_update_dataset")
            .unwrap()
            .input_schema
    ))
    .unwrap();
    assert!(!input.is_valid(&json!({"id":id})));
    let empty = call_tool(&h.tools, "truenas_update_dataset", json!({"id":id})).await;
    assert_eq!(error_kind(&empty), "no_changes");
    for args in [
        json!({"id":id,"readonly":null}),
        json!({"id":id,"comments":null}),
        json!({"id":id,"quota":"none"}),
        json!({"id":id,"yes":true}),
    ] {
        assert!(!input.is_valid(&args));
        let res = call_tool(&h.tools, "truenas_update_dataset", args).await;
        assert_eq!(error_kind(&res), "usage");
    }
    assert_eq!(h.fake.received(), [] as [truenas_fake::Received; 0]);
    truenas_fake::recorded::dataset_changes(&h.fake, "25.10.8").unwrap();
    for (tool, fields, wire) in [
        (
            "truenas_update_dataset",
            json!({"comments":"text"}),
            json!({"comments":"text"}),
        ),
        (
            "truenas_update_dataset",
            json!({"quota":0}),
            json!({"quota":0}),
        ),
        (
            "truenas_delete_dataset",
            json!({"recursive":true}),
            json!({"recursive":true}),
        ),
        (
            "truenas_delete_dataset",
            json!({"recursive":false}),
            json!({"recursive":false}),
        ),
    ] {
        let mut args = fields;
        args["id"] = json!(id);
        args["dry_run"] = json!(true);
        let res = call_tool(&h.tools, tool, args).await;
        assert_eq!(ok_payload(&res)["preview"]["params"], json!([id, wire]));
    }
}
