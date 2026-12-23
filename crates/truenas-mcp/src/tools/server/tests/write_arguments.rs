use super::*;

async fn assert_unknown_key_messages<const N: usize>(name: &str, cases: [(Value, &str); N]) {
    let h = Harness::new(true).await;
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (args, message) in cases {
        let result = call_tool(&h.tools, name, args).await;
        assert_eq!(error_kind(&result), "usage");
        actual.push(error_message(&result).to_owned());
        expected.push(message.to_owned());
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn unknown_key_format_names_empty_key_on_argument_route() {
    assert_unknown_key_messages(
        "truenas_get_job",
        [(
            json!({"": true}),
            r#"truenas_get_job has unknown arguments: "". Allowed arguments: id."#,
        )],
    )
    .await;
}

#[tokio::test]
async fn unknown_key_format_distinguishes_commas_on_argument_route() {
    assert_unknown_key_messages(
        "truenas_get_job",
        [
            (
                json!({"a, b": true}),
                r#"truenas_get_job has unknown arguments: "a, b". Allowed arguments: id."#,
            ),
            (
                json!({"b": true, "a": true}),
                r#"truenas_get_job has unknown arguments: "a", "b". Allowed arguments: id."#,
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn unknown_key_format_names_empty_key_on_no_argument_route() {
    assert_unknown_key_messages(
        "truenas_whoami",
        [(
            json!({"": true}),
            r#"truenas_whoami takes no arguments. Unknown arguments: ""."#,
        )],
    )
    .await;
}

#[tokio::test]
async fn unknown_key_format_distinguishes_commas_on_no_argument_route() {
    assert_unknown_key_messages(
        "truenas_whoami",
        [
            (
                json!({"a, b": true}),
                r#"truenas_whoami takes no arguments. Unknown arguments: "a, b"."#,
            ),
            (
                json!({"b": true, "a": true}),
                r#"truenas_whoami takes no arguments. Unknown arguments: "a", "b"."#,
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn every_route_rejects_unknown_keys_before_retry_or_dispatch() {
    let h = Harness::new(true).await;
    assert!(h.tools.get_tool("truenas_update_dataset").is_none());
    for (name, route) in &h.tools.routes {
        if !route.rules.takes_arguments {
            continue;
        }
        let mut allowed: Vec<_> = route.tool.input_schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        allowed.sort_unstable();
        let expected = format!(
            r#"{name} has unknown arguments: "a_extra", "z_extra". Allowed arguments: {}."#,
            allowed.join(", ")
        );
        let args = json!({"z_extra":true, "a_extra":true});
        let result = call_tool(&h.tools, name, args).await;
        assert_eq!(error_kind(&result), "usage", "{name}");
        assert_eq!(error_message(&result), expected);
    }
    for (name, args, unknown) in [
        (
            "truenas_update_dataset",
            json!({"id":"tank/media","extra":true}),
            "extra",
        ),
        (
            "truenas_get_job",
            json!({"id":1,"confirmation_token":"bogus"}),
            "confirmation_token",
        ),
    ] {
        let result = call_tool(&h.tools, name, args).await;
        assert_eq!(error_kind(&result), "usage", "{name}");
        assert!(error_message(&result).contains(&format!(r#"unknown arguments: "{unknown}"."#)));
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn filter_terms_still_refuse_unknown_nested_keys() {
    let h = Harness::new(true).await;
    let args = json!({"filter":[{"field":"service","op":"=","value":"ftp","extra":false}]});
    let result = call_tool(&h.tools, "truenas_list_services", args).await;
    assert_eq!(error_kind(&result), "usage");
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn unknown_key_messages_fit_the_response_budget() {
    let h = Harness::with_limit(true, 1024).await;
    for name in ["truenas_whoami", "truenas_get_job"] {
        let args = json!({("x".repeat(4096)):true});
        let result = call_tool(&h.tools, name, args).await;
        assert_eq!(error_kind(&result), "usage");
        assert!(first_text(&result).len() <= 1024);
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn empty_updates_respect_access_before_confirmation() {
    for (tool, id, method, fields) in [
        (
            "truenas_update_dataset",
            json!("tank/media"),
            "pool.dataset.update",
            "comments, quota or readonly",
        ),
        (
            "truenas_update_nfs_share",
            json!(1),
            "sharing.nfs.update",
            "enabled, ro or comment",
        ),
        (
            "truenas_update_smb_share",
            json!(1),
            "sharing.smb.update",
            "enabled, readonly or comment",
        ),
    ] {
        let ro = Harness::new(true).await;
        for dry in [false, true] {
            let result = call_tool(&ro.tools, tool, json!({"id":id,"dry_run":dry})).await;
            assert_eq!(error_kind(&result), "access_refused");
        }
        assert_eq!(ro.fake.received(), [] as [Received; 0]);

        let mut h = Harness::with_pending_limit(1, Duration::from_secs(300)).await;
        for (policy, form) in confirmation::clients() {
            h.tools = h.tools.with_confirm_destructive(policy);
            for dry in [false, true] {
                let request = CallToolRequestParams::new(tool)
                    .with_arguments(arguments(json!({"id":id, "dry_run":dry})));
                let reply = complete(h.tools.call_tool(request, h.caller(form)).await);
                assert_eq!(error_kind(&reply), "no_changes");
                assert_eq!(
                    error_message(&reply),
                    format!("{method} needs at least one change: {fields}.")
                );
            }
        }
        // A fresh question can still use the single slot after every empty update.
        h.tools = h.tools.with_confirm_destructive(ConfirmDestructive::Auto);
        let _state = h.question(&json!({"method":method,"params":[id,{}]})).await;
        assert_eq!(h.fake.received(), [] as [Received; 0]);
    }
}
