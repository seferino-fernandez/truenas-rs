use rmcp::ServerHandler as _;

use super::{
    BTreeMap, CallToolRequestParams, Confirmation, Harness, Value, arguments, call_tool, complete,
    confirmation, error_field, error_hints, error_kind, error_message, error_text, form_preview,
    json, ok_payload,
};

pub(super) async fn invoke_ok(h: &Harness, tool: &str, args: Value) -> Value {
    ok_payload(&call_tool(&h.tools, tool, args).await)
}

pub(super) async fn invoke_err(
    h: &Harness,
    tool: &str,
    args: Value,
) -> rmcp::model::CallToolResult {
    let reply = call_tool(&h.tools, tool, args).await;
    assert_eq!(reply.is_error, Some(true), "{reply:?}");
    reply
}

pub(super) async fn check_policies(
    share: &str,
    query_method: &str,
    setup: fn(&truenas_fake::Fake, &str) -> std::io::Result<()>,
    identity: (&str, &str),
    cases: [(&'static str, &str, Value, Value, &str); 2],
) {
    for (tool, method, args, params, effect) in cases {
        let preview = json!({"method":method,"class":"destructive","params":params,"at_stake":[share,effect]});
        for (policy, form) in confirmation::clients() {
            let mut h = Harness::new(false).await;
            h.tools = h.tools.with_confirm_destructive(policy);
            setup(&h.fake, "25.10.8").unwrap();
            let select = match query_method {
                "sharing.nfs.query" => truenas_core::NfsShare::SELECT,
                "sharing.smb.query" => truenas_core::SmbShare::SELECT,
                other => panic!("unknown share query {other}"),
            };
            let query = json!([[["id","=",1]],{"limit":1,"select":select}]);
            let case = Confirmation {
                tool,
                args: args.clone(),
                preview: &preview,
            };
            let done = case
                .run(
                    &h,
                    form,
                    || {
                        assert_eq!(h.requests(query_method), [query.clone(), query.clone()]);
                    },
                    || {},
                )
                .await;
            let Some(done) = done else {
                continue;
            };
            let sends_directly = policy == super::ConfirmDestructive::Off
                || (policy == super::ConfirmDestructive::Auto && !form);
            let reads = if sends_directly { 1 } else { 2 };
            assert_eq!(h.requests(query_method), vec![query; reads]);
            assert_eq!(h.requests(method), std::slice::from_ref(&params));
            assert_eq!(done["status"], "done");
            if tool.contains("_delete_") {
                assert_eq!(done["result"], json!({"id":1,"deleted":true}));
            } else {
                assert_eq!(done["result"]["enabled"], false);
                assert_eq!(done["result"][identity.0], identity.1);
                assert_eq!(done["notes"], json!([format!("updated {}", identity.1)]));
            }
        }
    }
}

pub(super) async fn check_form_binding(
    update: &'static str,
    delete: &'static str,
    update_method: &str,
    delete_method: &str,
    setup: fn(&truenas_fake::Fake, &str) -> std::io::Result<()>,
) {
    let accept = BTreeMap::from([(
        "confirm".into(),
        json!({"action":"accept","content":{"confirm":true}}),
    )]);
    for (tool, other, args) in [
        (update, delete, json!({"id":1,"comment":"x"})),
        (delete, update, json!({"id":1})),
    ] {
        let h = Harness::new(false).await;
        setup(&h.fake, "25.10.8").unwrap();
        let first = h
            .tools
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(arguments(args.clone())),
                h.capable(),
            )
            .await
            .unwrap();
        let (_, state) = form_preview(first);

        let wrong_tool = CallToolRequestParams::new(other)
            .with_arguments(arguments(json!({"id":1})))
            .with_request_state(state.clone())
            .with_input_responses(accept.clone());
        let res = complete(h.tools.call_tool(wrong_tool, h.capable()).await);
        assert_eq!(error_kind(&res), "confirmation_invalid");

        let mut wrong_id_args = args;
        wrong_id_args["id"] = json!(2);
        let wrong_id = CallToolRequestParams::new(tool)
            .with_arguments(arguments(wrong_id_args))
            .with_request_state(state)
            .with_input_responses(accept.clone());
        let wrong_id_res = complete(h.tools.call_tool(wrong_id, h.capable()).await);
        assert_eq!(error_kind(&wrong_id_res), "confirmation_invalid");

        assert!(h.requests(delete_method).is_empty() && h.requests(update_method).is_empty());
    }
}

/// Test fault: the service loses its state field or disappears after a create.
/// The successful create is reported along with the inconclusive read.
pub(super) async fn check_service_notes(
    (protocol, service): (&str, &str),
    tool: &str,
    args: Value,
    setup: fn(&truenas_fake::Fake, &str) -> std::io::Result<()>,
    created: &str,
) {
    for (row, expected) in [
        (
            json!([{"service":service,"state":"RUNNING"}]),
            json!([created]),
        ),
        (
            json!([{"service":service}]),
            json!([
                created,
                format!(
                    "The share was created. The {protocol} service state could not be determined."
                )
            ]),
        ),
        (json!([]), Value::Null),
    ] {
        let h = Harness::new(false).await;
        setup(&h.fake, "25.10.8").unwrap();
        h.fake.answer("service.query", row);
        if expected.is_null() {
            let reply = invoke_err(&h, tool, args.clone()).await;
            assert_eq!(error_kind(&reply), "unexpected_response");
            assert_eq!(
                error_message(&reply),
                "unexpected response from TrueNAS to service.query"
            );
            let text = error_text(&reply);
            assert_eq!(error_field(text, "change_sent"), Some("true"));
            let hint = format!("The share was created. Reading the {protocol} service failed.");
            assert!(error_hints(text).contains(&hint.as_str()));
        } else {
            let done = invoke_ok(&h, tool, args.clone()).await;
            assert_eq!(done["status"], "done");
            assert_eq!(done["notes"], expected);
        }
        assert_eq!(
            h.requests("service.query"),
            [json!([[["service","=",service]],{"limit":1,"select":truenas_core::Service::SELECT}])]
        );
    }
}
