mod alerts_and_apps;
mod confirmation;
mod dataset;
mod nfs_share;
mod share;
mod smb_share;
mod write_arguments;
use confirmation::Confirmation;
mod job;
mod method;
mod service;
mod snapshot;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ElicitationCapability,
    NumberOrString, ProtocolVersion, UrlElicitationCapability,
};
use rmcp::{
    RoleServer, ServerHandler,
    service::{RequestContext, serve_directly},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use truenas_core::MethodClass;
use truenas_fake::{Fake, Leaf, Listener, Received};

use super::AppTools;
use crate::tools::test_support::{
    arguments, call_tool, complete, confirmable, context, error_field, error_hints, error_kind,
    error_message, error_text, fake_config, first_text, ok_payload, tools_with_config,
};
use truenas_frontend::ConfirmDestructive;

struct Harness {
    fake: Fake,
    _listener: Listener,
    tools: AppTools,
}

impl Harness {
    async fn new(read_only: bool) -> Self {
        Self::with_limit(read_only, 1024 * 1024).await
    }

    async fn with_limit(read_only: bool, limit: usize) -> Self {
        Self::with_version(read_only, limit, truenas_core::ApiVersion::pinned()).await
    }

    async fn with_version(
        read_only: bool,
        limit: usize,
        version: truenas_core::ApiVersion,
    ) -> Self {
        let fake = Fake::default();
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let (mut config, _ca) = fake_config(&listener);
        config.read_only = read_only;
        config.api_version = version;
        let tools = tools_with_config(&config, limit);
        Self {
            fake,
            _listener: listener,
            tools,
        }
    }

    async fn with_pending_limit(capacity: usize, ttl: Duration) -> Self {
        let mut h = Self::new(false).await;
        h.tools = AppTools::with_confirmation_ttl(
            h.tools.identity.clone(),
            h.tools.max_response_bytes,
            ttl,
            capacity,
        );
        h
    }

    async fn call_ok(&self, args: Value) -> Value {
        let reply = call_tool(&self.tools, "truenas_call", args).await;
        assert!(first_text(&reply).len() <= self.tools.max_response_bytes);
        ok_payload(&reply)
    }

    async fn call_err(&self, args: Value) -> rmcp::model::CallToolResult {
        let reply = call_tool(&self.tools, "truenas_call", args).await;
        assert!(first_text(&reply).len() <= self.tools.max_response_bytes);
        assert_eq!(reply.is_error, Some(true), "{reply:?}");
        reply
    }

    fn caller(&self, form: bool) -> RequestContext<RoleServer> {
        if form {
            self.capable()
        } else {
            context(&self.tools)
        }
    }

    fn capable(&self) -> RequestContext<RoleServer> {
        confirmable(context(&self.tools))
    }

    fn requests(&self, method: &str) -> Vec<Value> {
        self.fake
            .received()
            .into_iter()
            .filter_map(|frame| {
                let Received::Text(value) = frame else {
                    return None;
                };
                (value["method"] == method).then(|| value["params"].clone())
            })
            .collect()
    }

    async fn question(&self, args: &Value) -> String {
        let response = self
            .tools
            .call_tool(request(args), self.capable())
            .await
            .unwrap();
        let (preview, state) = form_preview(response);
        assert_eq!(
            preview,
            json!({"method":args["method"], "params":args["params"],
            "class":"destructive","at_stake":[]})
        );
        state
    }

    async fn retry_ok(&self, args: &Value, state: &str, answer: Value) -> Value {
        let retry = request(args)
            .with_request_state(state.to_owned())
            .with_input_responses(BTreeMap::from([("confirm".into(), answer)]));
        ok_payload(&complete(
            self.tools.clone().call_tool(retry, self.capable()).await,
        ))
    }

    async fn retry_err(
        &self,
        args: &Value,
        state: &str,
        answer: Value,
    ) -> rmcp::model::CallToolResult {
        let retry = request(args)
            .with_request_state(state.to_owned())
            .with_input_responses(BTreeMap::from([("confirm".into(), answer)]));
        let res = complete(self.tools.clone().call_tool(retry, self.capable()).await);
        assert_eq!(res.is_error, Some(true), "{res:?}");
        res
    }
}

fn request(args: &Value) -> CallToolRequestParams {
    CallToolRequestParams::new("truenas_call").with_arguments(arguments(args.clone()))
}

fn form_preview(response: CallToolResponse) -> (Value, String) {
    let CallToolResponse::InputRequired(form) = response else {
        panic!("expected form: {response:?}")
    };
    let wire = json!(form);
    let input = &wire["inputRequests"]["confirm"];
    assert_eq!(input["method"], "elicitation/create");
    assert_eq!(input["params"]["mode"], "form");
    let schema = &input["params"]["requestedSchema"];
    assert_eq!(schema["properties"]["confirm"]["type"], "boolean");
    assert_eq!(schema["required"], json!(["confirm"]));
    let message = input["params"]["message"].as_str().unwrap();
    let (_, preview) = message.split_once('\n').unwrap();
    (
        serde_json::from_str(preview).unwrap(),
        form.request_state.unwrap(),
    )
}

#[tokio::test]
async fn instructions_match_effective_settings_and_client_limits() {
    let rw = Harness::new(false).await;
    let listed = rw.tools.list_tools(None, context(&rw.tools)).await.unwrap();

    for (read_only, name) in [(true, "read_only"), (false, "read_write")] {
        let h = Harness::new(read_only).await;
        for (policy, setting) in [
            (None, "auto"),
            (Some(ConfirmDestructive::Require), "require"),
            (Some(ConfirmDestructive::Off), "off"),
        ] {
            let mut tools = h.tools.clone();
            if let Some(policy) = policy {
                tools = tools.with_confirm_destructive(policy);
            }
            let instructions = tools.get_info().instructions.unwrap();
            let (intro, body) = instructions.split_once("\n\n").unwrap();
            let config = format!("{name}/{setting}");
            assert!(instructions.chars().count() <= 2_000, "{config}");
            assert!(intro.chars().count() <= 500, "{config}");
            assert!(intro.contains("unofficial"), "{config}");
            assert!(
                intro.contains(&format!("`read_only = {read_only}`")),
                "{config}"
            );
            assert!(
                intro.contains(&format!("`confirm_destructive = \"{setting}\"`")),
                "{config}"
            );

            let changes = body.split("\n\n").find(|p| p.starts_with("Changes. "));
            assert_eq!(changes.is_some(), !read_only, "{config}");
            assert_eq!(instructions.contains("dry_run"), !read_only, "{config}");
            if let Some(changes) = changes {
                assert!(changes.contains("Check the preview against what was asked"));
            }
            let confirmation = body
                .split("\n\n")
                .find_map(|p| p.strip_prefix("Confirmation. "));
            assert_eq!(confirmation.is_some(), !read_only, "{config}");
            if let Some(confirmation) = confirmation {
                match policy {
                    None => assert!(confirmation.contains("form elicitation")),
                    Some(ConfirmDestructive::Require) => assert!(
                        confirmation.contains("confirmation_required"),
                        "{confirmation}"
                    ),
                    Some(ConfirmDestructive::Off) => assert_eq!(
                        confirmation,
                        "Destructive methods are sent directly unless you set `dry_run: true`."
                    ),
                    Some(other) => panic!("unexpected policy: {other:?}"),
                }
            }
            for word in instructions.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')) {
                assert!(
                    listed.tools.iter().all(|tool| tool.name != word),
                    "{config} mentions tool {word}"
                );
            }
            if policy.is_none() {
                insta::assert_snapshot!(format!("instructions_{name}"), instructions);
            } else if !read_only && policy == Some(ConfirmDestructive::Require) {
                insta::assert_snapshot!("instructions_read_write_require", instructions);
            }
        }
    }
}

#[tokio::test]
async fn read_only_tool_names() {
    assert_names(
        true,
        &[
            "truenas_call",
            "truenas_describe_method",
            "truenas_follow_job",
            "truenas_get_job",
            "truenas_get_system_info",
            "truenas_get_update_status",
            "truenas_list_alerts",
            "truenas_list_apps",
            "truenas_list_datasets",
            "truenas_list_disks",
            "truenas_list_jobs",
            "truenas_list_nfs_shares",
            "truenas_list_pools",
            "truenas_list_services",
            "truenas_list_smb_shares",
            "truenas_list_snapshots",
            "truenas_whoami",
        ],
    )
    .await;
}

#[tokio::test]
async fn read_write_tool_names() {
    assert_names(
        false,
        &[
            "truenas_abort_job",
            "truenas_call",
            "truenas_create_dataset",
            "truenas_create_nfs_share",
            "truenas_create_smb_share",
            "truenas_create_snapshot",
            "truenas_delete_dataset",
            "truenas_delete_nfs_share",
            "truenas_delete_smb_share",
            "truenas_delete_snapshot",
            "truenas_describe_method",
            "truenas_follow_job",
            "truenas_get_job",
            "truenas_get_system_info",
            "truenas_get_update_status",
            "truenas_list_alerts",
            "truenas_list_apps",
            "truenas_list_datasets",
            "truenas_list_disks",
            "truenas_list_jobs",
            "truenas_list_nfs_shares",
            "truenas_list_pools",
            "truenas_list_services",
            "truenas_list_smb_shares",
            "truenas_list_snapshots",
            "truenas_restart_service",
            "truenas_rollback_snapshot",
            "truenas_scrub_pool",
            "truenas_start_service",
            "truenas_stop_service",
            "truenas_update_dataset",
            "truenas_update_nfs_share",
            "truenas_update_service",
            "truenas_update_smb_share",
            "truenas_whoami",
        ],
    )
    .await;
}

async fn assert_names(read_only: bool, expected: &[&str]) {
    let h = Harness::new(read_only).await;
    let listed = h.tools.list_tools(None, context(&h.tools)).await.unwrap();
    let names = listed
        .tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(names, expected.iter().copied().collect());
}

#[tokio::test]
async fn no_argument_tools_refuse_extra_fields_before_connecting() {
    let h = Harness::new(true).await;
    for name in [
        "truenas_list_alerts",
        "truenas_whoami",
        "truenas_get_system_info",
        "truenas_get_update_status",
    ] {
        let reply = call_tool(&h.tools, name, json!({"unexpected": true})).await;
        assert_eq!(error_kind(&reply), "usage", "{name}");
        assert_eq!(
            error_message(&reply),
            format!(r#"{name} takes no arguments. Unknown arguments: "unexpected"."#)
        );
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn hidden_change_rejects_access_before_connecting() {
    let h = Harness::new(true).await;
    assert!(h.tools.get_tool("truenas_delete_snapshot").is_none());
    let reply = call_tool(
        &h.tools,
        "truenas_delete_snapshot",
        json!({"id":"tank/media@nightly"}),
    )
    .await;
    assert_eq!(error_kind(&reply), "access_refused");
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

/// `TrueNAS` lets a read-only key call these, but they write to the system or send the
/// caller's data out of it.
#[tokio::test]
async fn read_only_mode_refuses_methods_that_write_or_send_data_out() {
    let h = Harness::new(true).await;
    for method in [
        "audit.export",
        "support.similar_issues",
        "vmware.get_datastores",
        "vmware.match_datastores_with_datasets",
    ] {
        let reply = h.call_err(json!({"method": method, "params": [{}]})).await;
        assert_eq!(error_kind(&reply), "access_refused", "{method}");
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn advertised_tools_preserve_the_list_contract() {
    let mut names_by_mode: Vec<std::collections::BTreeSet<String>> = Vec::new();
    for (read_only, level) in [(true, MethodClass::Read), (false, MethodClass::Destructive)] {
        let h = Harness::new(read_only).await;
        let tools = &h.tools;
        let listed = tools.list_tools(None, context(tools)).await.unwrap();
        assert_eq!(listed, tools.list_tools(None, h.capable()).await.unwrap());
        let expected_advertised: Vec<_> = tools
            .routes
            .values()
            .filter(|route| route.advertised)
            .map(|route| route.tool.clone())
            .collect();
        assert_eq!(listed.tools, expected_advertised);
        let mut envelope = json!(listed);
        envelope.as_object_mut().unwrap().remove("tools");
        assert_eq!(
            envelope,
            json!({"resultType":"complete", "ttlMs":300_000,"cacheScope":"private"})
        );
        assert!(
            listed
                .tools
                .windows(2)
                .all(|pair| pair[0].name < pair[1].name)
        );
        let names: std::collections::BTreeSet<String> = listed
            .tools
            .iter()
            .map(|tool| tool.name.to_string())
            .collect();
        assert!(names.contains("truenas_call"), "read_only={read_only}");
        if let Some(previous_names) = names_by_mode.last() {
            assert!(
                previous_names.is_subset(&names),
                "read-write contains all read-only tools"
            );
        }
        names_by_mode.push(names);
        for tool in &listed.tools {
            assert_tool_contract(tools, tool, level);
        }
        assert_eq!(h.fake.received(), [] as [Received; 0]);
    }
}

#[tokio::test]
async fn advertised_tool_snapshots() {
    use crate::tools::Method;
    for (read_only, label) in [(true, "read_only"), (false, "read_write")] {
        let h = Harness::new(read_only).await;
        let listed = h.tools.list_tools(None, context(&h.tools)).await.unwrap();
        for tool in &listed.tools {
            let name = match h.tools.routes[&tool.name].rules.method {
                Method::FromArguments { .. } => format!("truenas_call_{label}"),
                _ if !read_only => tool.name.to_string(),
                Method::Fixed(_) | Method::Session => continue,
            };
            insta::assert_snapshot!(name, serde_json::to_string_pretty(tool).unwrap());
        }
    }
}

fn assert_tool_contract(tools: &AppTools, tool: &rmcp::model::Tool, level: MethodClass) {
    let fetched = tools.get_tool(&tool.name).unwrap();
    assert_eq!(tool, &fetched);
    assert!(Arc::ptr_eq(&tool.input_schema, &fetched.input_schema));
    assert!(tool.output_schema.is_none());
    let rules = tools.routes[&tool.name].rules;
    let raw = matches!(rules.method, crate::tools::Method::FromArguments { .. });
    assert_class_hints(tool, if raw { level } else { rules.class() }, raw);
    assert!(tool.name.chars().count() <= 32);
    assert!(tool.description.as_ref().unwrap().chars().count() <= 1024);
    assert!(serde_json::to_vec(&tool.input_schema).unwrap().len() <= 5000);
}

fn assert_class_hints(tool: &rmcp::model::Tool, worst: MethodClass, raw: bool) {
    let description = tool.description.as_ref().unwrap();
    assert_eq!(
        description.ends_with("(write)"),
        worst == MethodClass::Write
    );
    assert_eq!(
        description.ends_with("(destructive)"),
        worst == MethodClass::Destructive
    );
    let hints = tool.annotations.as_ref().unwrap();
    assert_eq!(hints.read_only_hint, Some(worst == MethodClass::Read));
    assert_eq!(
        hints.destructive_hint,
        Some(worst == MethodClass::Destructive)
    );
    assert_eq!(hints.open_world_hint, Some(raw));
    assert_eq!(hints.idempotent_hint, Some(false));
    assert!(hints.title.as_ref().is_some_and(|title| !title.is_empty()));
}

#[tokio::test]
async fn raw_call_envelopes_match_the_preview_and_wire() {
    let h = Harness::new(false).await;
    let args = json!(["cifs",{"timeout":null}]);
    let write_method = "service.start";
    let preview = h
        .call_ok(json!({"method":write_method,"params":args,"dry_run":true}))
        .await;
    assert_eq!(
        preview,
        json!({"status":"preview","preview":{"method":write_method,"params":args,
        "class":"write","at_stake":[]}})
    );
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    for (method, params, result) in [
        ("core.ping", None, json!("pong")),
        (write_method, Some(args.clone()), json!(true)),
        ("disk.query", Some(json!([])), json!([{"name":"sda"}])),
        ("service.update", Some(json!([1,{"enable":true}])), json!(1)),
    ] {
        h.fake.answer(method, result.clone());
        let mut input = json!({"method":method});
        if let Some(params) = &params {
            input["params"] = params.clone();
        }
        let done = h.call_ok(input).await;
        assert_eq!(done, json!({"status":"done","result":result,"notes":[]}));
        assert_eq!(h.requests(method), [params.unwrap_or_else(|| json!([]))]);
    }
    assert_eq!(
        h.requests(write_method),
        [preview["preview"]["params"].clone()]
    );
}

#[tokio::test]
async fn argument_and_access_refusals_leave_the_fake_untouched() {
    for (read_only, method) in [
        (true, "service.start"),
        (true, "service.stop"),
        (true, "core.bulk"),
    ] {
        let h = Harness::new(read_only).await;
        for (args, kind) in [
            (json!({"method":method}), "access_refused"),
            (json!({"method":method,"dry_run":true}), "access_refused"),
            (json!({}), "usage"),
            (json!({"method":42}), "usage"),
            (json!({"method":"core.ping","extra":null}), "usage"),
            (json!({"method":"core.ping","params":{}}), "usage"),
            (json!({"method":"core.ping","dry_run":0}), "usage"),
            (json!({"method":"core.subscribe"}), "usage"),
            (json!({"method":"core.unsubscribe"}), "usage"),
        ] {
            let result = h.call_err(args).await;
            assert_eq!(error_kind(&result), kind);
        }
        assert_eq!(h.fake.received(), [] as [Received; 0]);
    }
}

#[tokio::test]
async fn confirmation_binds_the_exact_call_and_runs_once() {
    let h = Harness::new(false).await;
    let method = "service.stop";
    h.fake.answer(method, json!(true));
    let args = json!({"method":method,"params":["cifs"]});
    let state = h.question(&args).await;
    let accept = json!({"action":"accept","content":{"confirm":true}});
    for (altered, seal) in [
        (json!({"method":"core.ping"}), state.clone()),
        (json!({"method":method,"params":["nfs"]}), state.clone()),
        (args.clone(), format!("{state}x")),
    ] {
        let refused = h.retry_err(&altered, &seal, accept.clone()).await;
        assert_eq!(error_kind(&refused), "confirmation_invalid");
        assert_eq!(
            error_hints(error_text(&refused)),
            vec!["call the tool again"]
        );
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    let done = h.retry_ok(&args, &state, accept.clone()).await;
    assert_eq!(done, json!({"status":"done","result":true,"notes":[]}));
    assert_eq!(
        error_kind(&h.retry_err(&args, &state, accept).await),
        "confirmation_invalid"
    );
    assert_eq!(h.requests(method), [args["params"].clone()]);
}

#[tokio::test]
async fn full_store_preserves_questions_and_rejects_new_confirmations() {
    let ttl = Duration::from_secs(300);
    let h = Harness::with_pending_limit(2, ttl).await;
    let method = "core.job_abort";
    h.fake.answer(method, Value::Null);
    let first = json!({"method":method,"params":[7]});
    let started = std::time::Instant::now();
    let state1 = h.question(&first).await;
    // Put the two expirations in different retry-after seconds.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let second = json!({"method":method,"params":[8]});
    let state2 = h.question(&second).await;

    let third = json!({"method":method,"params":[9]});
    for version in [ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25] {
        let mut ctx = h.capable();
        ctx.meta.set_protocol_version(version);
        let result = complete(h.tools.call_tool(request(&third), ctx).await);
        assert_eq!(error_kind(&result), "declined");
        let text = error_text(&result);
        assert_eq!(error_field(text, "retryable"), Some("true"));
        let lower = text.to_lowercase();
        assert!(lower.contains("too many confirmations are pending"));
        assert!(lower.contains("try again shortly"));
        let minimum = ttl.as_secs().saturating_sub(started.elapsed().as_secs());
        let seconds: u64 = error_field(text, "retry_after_secs")
            .unwrap()
            .parse()
            .unwrap();
        assert!((minimum..ttl.as_secs()).contains(&seconds), "{text}");
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    let accept = json!({"action":"accept","content":{"confirm":true}});
    assert_eq!(
        h.retry_ok(&first, &state1, accept.clone()).await["status"],
        "done"
    );
    let state3 = h.question(&third).await;
    assert_eq!(
        error_kind(&h.retry_err(&first, &state1, accept.clone()).await),
        "confirmation_invalid"
    );
    assert_eq!(
        h.retry_ok(&second, &state2, accept.clone()).await["status"],
        "done"
    );
    assert_eq!(h.retry_ok(&third, &state3, accept).await["status"], "done");
    assert_eq!(h.requests(method), [json!([7]), json!([8]), json!([9])]);
}

#[tokio::test]
async fn expired_entry_makes_room_for_a_new_question() {
    // Long enough for a busy machine to ask twice before the first question expires.
    let ttl = Duration::from_secs(1);
    let h = Harness::with_pending_limit(1, ttl).await;
    let args = json!({"method":"core.job_abort","params":[7]});
    let first = h.question(&args).await;
    let refused = complete(h.tools.call_tool(request(&args), h.capable()).await);
    assert_eq!(error_kind(&refused), "declined");
    assert_eq!(
        error_field(error_text(&refused), "retry_after_secs"),
        Some("1")
    );
    tokio::time::sleep(ttl).await;
    let next = h.question(&args).await;
    assert_ne!(next, first);
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn decline_timeout_and_missing_form_never_send() {
    let mut h = Harness::new(false).await;
    h.tools = h
        .tools
        .with_confirm_destructive(ConfirmDestructive::Require);
    let args = json!({"method":"core.bulk","params":[]});
    for answer in [
        json!({"action":"decline"}),
        json!({"action":"decline", "content":{"confirm":true}}),
        json!({"action":"cancel"}),
        json!({"action":"accept","content":{"confirm":false}}),
        json!({"code":-32001,"message":"Request timed out"}),
    ] {
        let state = h.question(&args).await;
        assert_eq!(
            error_kind(&h.retry_err(&args, &state, answer).await),
            "declined"
        );
    }
    let missing_form = h.call_err(args.clone()).await;
    assert_eq!(error_kind(&missing_form), "confirmation_required");
    assert!(error_hints(error_text(&missing_form)).contains(
        &"Use a client with form elicitation, or set confirm_destructive = \"auto\" or \"off\"."
    ));
    let state = h.question(&args).await;
    let retry = request(&args)
        .with_request_state(state)
        .with_input_responses(BTreeMap::from([(
            "confirm".into(),
            json!({"action":"accept","content":{"confirm":true}}),
        )]));
    let retry_refused = complete(h.tools.call_tool(retry, h.caller(false)).await);
    assert_eq!(error_text(&retry_refused), error_text(&missing_form));
    let mut url_only = h.capable();
    let mut caps = ClientCapabilities::default();
    caps.elicitation = Some(ElicitationCapability::new().with_url(UrlElicitationCapability::new()));
    url_only.meta.set_client_capabilities(caps);
    let refused = complete(h.tools.call_tool(request(&args), url_only).await);
    assert_eq!(error_text(&refused), error_text(&missing_form));
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn legacy_form_elicitation_uses_the_clients_answer() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let h = Harness::with_pending_limit(1, Duration::from_secs(300)).await;
    let method = "core.job_abort";
    h.fake.answer(method, Value::Null);
    for (answer, error) in [
        (
            json!({"error":{"code":-32001,"message":"Request timed out"}}),
            true,
        ),
        (
            json!({"result":{"action":"accept","content":{"confirm":true}}}),
            false,
        ),
    ] {
        let (transport, client) = tokio::io::duplex(16 * 1024);
        let running = serve_directly::<RoleServer, _, _, _, _>(h.tools.clone(), transport, None);
        let mut ctx = confirmable(RequestContext::new(
            NumberOrString::Number(12),
            running.peer().clone(),
        ));
        ctx.meta.set_protocol_version(ProtocolVersion::V_2025_11_25);
        let client = async {
            let mut peer = BufReader::new(client);
            let mut line = String::new();
            peer.read_line(&mut line).await.unwrap();
            let question: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(question["method"], "elicitation/create");
            assert!(
                question["params"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(method)
            );
            let refused = complete(
                h.tools
                    .call_tool(request(&json!({"method":method,"params":[8]})), h.capable())
                    .await,
            );
            assert_eq!(error_kind(&refused), "declined");
            assert_eq!(error_field(error_text(&refused), "retryable"), Some("true"));
            assert_eq!(h.fake.received(), [] as [Received; 0]);
            let mut reply = answer;
            reply["jsonrpc"] = json!("2.0");
            reply["id"] = question["id"].clone();
            peer.write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        };
        let (response, ()) = tokio::join!(
            h.tools
                .call_tool(request(&json!({"method":method,"params":[7]})), ctx),
            client
        );
        let completed = complete(response);
        if error {
            assert_eq!(error_kind(&completed), "declined");
        } else {
            assert_eq!(
                ok_payload(&completed),
                json!({"status":"done","result":null,"notes":[]})
            );
        }
    }
    assert_eq!(h.requests(method), [json!([7])]);
}

#[tokio::test]
async fn raw_results_preserve_diagnostics_data_and_the_payload_budget() {
    let h = Harness::new(false).await;
    let method = "disk.query";
    let params = json!([{"********":"prefix********suffix","field":["********"]}]);
    let args = json!({"method":method,"params":params});
    h.fake.answer_error(
        method,
        json!({"code":-32601,"message":"Method does not exist"}),
    );
    let diagnostic = h.call_err(args.clone()).await;
    assert_eq!(error_kind(&diagnostic), "method_unavailable");
    assert_eq!(error_field(error_text(&diagnostic), "method"), Some(method));
    assert_eq!(h.requests(method), [params]);

    let disks: Vec<_> = (0..32)
        .map(|number| json!({"number":number, "password":"hunter2", "name":"test-key", "url":"https://u:pw@nas", "Authorization":"Bearer abc"}))
        .collect();
    h.fake.answer(method, json!(disks));
    let done = h.call_ok(args.clone()).await;
    assert_eq!(done["result"], json!(disks));
    let size = done.to_string().len();
    for (limit, over) in [(size, false), (size - 1, true), (1024, true)] {
        let bounded = AppTools::new(h.tools.identity.clone(), limit);
        let reply = call_tool(&bounded, "truenas_call", args.clone()).await;
        assert!(first_text(&reply).len() <= limit);
        if over {
            assert_eq!(error_kind(&reply), "response_too_large");
            let text = error_text(&reply);
            assert!(
                error_hints(text)
                    .iter()
                    .any(|hint| hint.contains("method's own arguments"))
            );
            for part in [
                size.to_string(),
                limit.to_string(),
                "max_response_bytes".into(),
            ] {
                assert!(text.contains(&part));
            }
        } else {
            assert_eq!(ok_payload(&reply), done);
        }
    }
}

#[tokio::test]
async fn diagnostic_preserves_reason_except_for_api_key_forms() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let (mut config, _ca) = fake_config(&listener);
    config.api_key = r#"a"b&c"#.into();
    let tools = tools_with_config(&config, 4096);
    fake.answer_error(
        "disk.query",
        json!({"code":-32001,"data":{
            "reason":r#"password=hunter2 a"b&c a\"b&c a%22b%26c end"#
        }}),
    );
    let response = call_tool(&tools, "truenas_call", json!({"method":"disk.query"})).await;
    assert_eq!(
        error_message(&response),
        "disk.query: password=hunter2 ******** ******** ******** end"
    );
}

#[tokio::test]
async fn oversized_sent_write_reports_completion_and_forbids_resending() {
    let h = Harness::with_limit(false, 1024).await;
    let method = "pool.dataset.create";
    let name = "tank/media";
    let value = "映像".repeat(256);
    let params = json!([{"name":name, "user_properties":[{"key":"media:label","value":value}]}]);
    let args = json!({"method":method, "params":params});
    let mut dry_run = args.clone();
    dry_run["dry_run"] = json!(true);
    let preview = h.call_err(dry_run).await;
    assert_eq!(error_kind(&preview), "response_too_large");
    assert!(!error_text(&preview).contains("was sent"));
    assert_eq!(h.fake.received(), [] as [Received; 0]);

    let result = json!({"id":name, "user_properties":{"media:label":{"value":value}}});
    let size = json!({"status":"done","result":result,"notes":[]})
        .to_string()
        .len();
    h.fake.answer(method, result);
    let error = h.call_err(args).await;
    assert_eq!(error_kind(&error), "response_too_large");
    let text = error_text(&error);
    assert!(error_field(text, "retryable").is_none());
    assert!(error_field(text, "outcome_unknown").is_none());
    for part in [
        &size.to_string(),
        "1024",
        "sent and completed",
        "Only its result",
        "Do not send it again",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(h.requests(method), [params]);
}

#[tokio::test]
async fn oversized_confirmation_question_keeps_the_whole_preview() {
    let h = Harness::with_limit(false, 1024).await;
    let params = json!(["service.stop", vec![json!(["cifs"]); 256]]);
    let args = json!({"method":"core.bulk", "params":params});
    assert!(params.to_string().len() > h.tools.max_response_bytes);
    h.question(&args).await;
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn oversized_api_error_is_shortened_within_limit() {
    let h = Harness::with_limit(true, 1024).await;
    let method = "disk.query";
    let reason = format!("[EINVAL] {}", "読\"\n".repeat(400));
    h.fake.answer_error(
        method,
        json!({"code":-32602,"message":"Invalid params",
        "data":{"errname":"EINVAL","reason":reason}}),
    );
    let error = h.call_err(json!({"method":method})).await;
    assert_eq!(error_kind(&error), "invalid_arguments");
    let text = error_text(&error);
    assert!(text.len() <= 1024);
    assert!(text.starts_with("invalid_arguments: disk.query: [EINVAL]"));
    assert!(text.ends_with("[shortened]"));
}

#[tokio::test]
async fn shared_handles_and_explicit_confirmation_setting() {
    let h = Harness::new(false).await;
    let original = &h.tools;
    let shared = original.clone();
    let off = shared
        .clone()
        .with_confirm_destructive(ConfirmDestructive::Off);
    assert_eq!(original.confirm_destructive, ConfirmDestructive::Auto);
    assert_eq!(shared.confirm_destructive, original.confirm_destructive);
    assert_eq!(off.confirm_destructive, ConfirmDestructive::Off);
    assert!(original.shares_state_with(&shared));
    assert!(!original.shares_state_with(&off));
    let method = "service.stop";
    h.fake.answer(method, json!(true));
    let args = json!({"method":method,"params":["cifs"]});
    let direct = call_tool(&off, "truenas_call", args.clone()).await;
    assert_eq!(ok_payload(&direct)["status"], "done");
    let result = complete(off.call_tool(request(&args), h.capable()).await);
    assert_eq!(ok_payload(&result)["status"], "done");
    assert_eq!(h.requests(method), [json!(["cifs"]), json!(["cifs"])]);
}

#[tokio::test]
async fn readme_tool_rows_match_the_advertised_tools() {
    let readme = include_str!("../../../README.md");
    let table = readme
        .split_once("\n## Tools\n")
        .unwrap()
        .1
        .split("\n## ")
        .next()
        .unwrap();
    let rows: BTreeMap<_, _> = table
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("| `")?;
            let (name, _) = rest.split_once('`')?;
            let read_only = rest.trim_end_matches('|').rsplit('|').next()?.trim();
            Some((name, read_only))
        })
        .collect();
    for read_only in [true, false] {
        let h = Harness::new(read_only).await;
        let visible: BTreeMap<_, _> = rows
            .iter()
            .filter(|(_, ro)| !read_only || **ro != "No")
            .map(|(&name, &ro)| (name, ro))
            .collect();
        assert_eq!(visible.len(), h.tools.advertised.len());
        for tool in &h.tools.advertised {
            let cell = visible[tool.name.as_ref()];
            let expected = if tool.name == "truenas_call" {
                "When read-only"
            } else if tool.annotations.as_ref().unwrap().read_only_hint == Some(true) {
                "Yes"
            } else {
                "No"
            };
            assert_eq!(cell, expected, "{}", tool.name);
        }
    }
}

#[tokio::test]
async fn system_info_validates_recorded_output_and_argument_errors() {
    let h = Harness::new(true).await;
    let refused = call_tool(&h.tools, "truenas_get_system_info", json!({"extra": true})).await;
    assert_eq!(error_kind(&refused), "usage");
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    let raw = truenas_fake::recorded::result("27.0.0-RC.1", "system.info").unwrap();
    h.fake.answer("system.info", raw.clone());
    let result = call_tool(&h.tools, "truenas_get_system_info", json!({})).await;
    assert_eq!(
        ok_payload(&result),
        json!({
            "version": raw["version"],
            "hostname": raw["hostname"],
            "uptime_seconds": raw["uptime_seconds"],
            "datetime": "2026-11-23T19:40:40Z",
            "timezone": raw["timezone"],
            "physmem": 4_108_406_784_u64,
            "cores": raw["cores"],
            "loadavg": raw["loadavg"],
        })
    );
}

#[tokio::test]
async fn disk_and_update_tools_return_recorded_fields() {
    let h = Harness::new(true).await;
    for (tool, method, args, refused, expected_params) in [
        (
            "truenas_list_disks",
            "disk.query",
            json!({"limit":1,"sort":"-size"}),
            json!({"sort":"pool"}),
            json!([[],{"extra":{"pools":true},"limit":2,"offset":0,"order_by":["nulls_last:-size"]}]),
        ),
        (
            "truenas_get_update_status",
            "update.status",
            json!({}),
            json!({"extra":1}),
            json!([]),
        ),
    ] {
        let invalid = call_tool(&h.tools, tool, refused).await;
        assert_eq!(error_kind(&invalid), "usage");
        assert_eq!(h.requests(method), [] as [Value; 0]);
        let raw = truenas_fake::recorded::result("27.0.0-RC.1", method).unwrap();
        h.fake.answer(method, raw);
        let result = call_tool(&h.tools, tool, args).await;
        let expected = if tool == "truenas_list_disks" {
            json!({"items":[{"name":"vda","type":"HDD","size":34_359_738_368_u64,"pool":"boot-pool","model":null,"serial":"TNRSBOOT","identifier":"{serial}TNRSBOOT"}],"more":true})
        } else {
            json!({"code":"NORMAL","new_version":null})
        };
        assert_eq!(ok_payload(&result), expected);
        assert_eq!(h.requests(method), [expected_params]);
    }
}

#[tokio::test]
async fn every_list_tool_schema_names_the_fields_its_map_accepts() {
    use truenas_core::query::{Queryable, fields::FieldMap};
    let maps: [(&str, FieldMap); 9] = [
        ("truenas_list_apps", truenas_core::App::FIELDS),
        ("truenas_list_datasets", truenas_core::Dataset::FIELDS),
        ("truenas_list_disks", truenas_core::Disk::FIELDS),
        ("truenas_list_jobs", truenas_core::Job::FIELDS),
        ("truenas_list_nfs_shares", truenas_core::NfsShare::FIELDS),
        ("truenas_list_pools", truenas_core::Pool::FIELDS),
        ("truenas_list_services", truenas_core::Service::FIELDS),
        ("truenas_list_smb_shares", truenas_core::SmbShare::FIELDS),
        ("truenas_list_snapshots", truenas_core::Snapshot::FIELDS),
    ];
    let h = Harness::new(true).await;
    let mut checked = 0;
    for tool in &h.tools.advertised {
        let input = json!(tool.input_schema);
        let Some(sort) = input["properties"]["sort"]["description"].as_str() else {
            continue;
        };
        let name = tool.name.as_ref();
        let (_, map) = maps
            .iter()
            .find(|(listed, _)| *listed == name)
            .unwrap_or_else(|| panic!("{name} has no field map in this test"));
        let items = &input["properties"]["filter"]["items"];
        let term = items["$ref"].as_str().map_or(items, |path| {
            input.pointer(path.strip_prefix('#').unwrap()).unwrap()
        });
        assert_eq!(
            term["properties"]["field"]["enum"],
            json!(map.filter_names().collect::<Vec<_>>()),
            "{name}"
        );
        assert_eq!(term["required"].as_array().unwrap().len(), 3);
        let listed = sort
            .strip_prefix("Sort by ")
            .and_then(|rest| rest.split_once(", optionally prefixed"))
            .unwrap_or_else(|| panic!("{name}: {sort:?}"))
            .0;
        let listed: std::collections::BTreeSet<_> = listed
            .split(", ")
            .flat_map(|part| part.split(" or "))
            .collect();
        let sortable = map.sort_names().collect();
        assert_eq!(listed, sortable, "{name}");
        checked += 1;
    }
    assert_eq!(checked, maps.len());
}

#[tokio::test]
async fn pool_list_checks_arguments_and_looks_ahead_once() {
    let h = Harness::new(true).await;
    let name = "truenas_list_pools";
    for bad in [
        json!({"limit":0}),
        json!({"limit":1001}),
        json!({"offset":-1}),
        json!({"extra":true}),
        json!({"filter":[{"field":"name","op":"=","value":true}]}),
        json!({"filter":[{"field":"free","op":">","value":"1G"}]}),
        json!({"filter":[{"field":"size","op":"^","value":8}]}),
        json!({"filter":[{"field":"scan","op":"=","value":"SCRUB"}]}),
        json!({"filter":[{"field":"absent","op":"=","value":0}]}),
        json!({"filter":[{"field":"name","op":"in","value":["tank"]}]}),
        json!({"sort":"size"}),
    ] {
        let refused = call_tool(&h.tools, name, bad).await;
        assert_eq!(error_kind(&refused), "usage");
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
    let raw = truenas_fake::recorded::result("27.0.0-RC.1", "pool.query.display").unwrap();
    let expected = json!({"id":1,"name":"tank","status":"ONLINE","healthy":true,"status_detail":null,
        "size":8_053_063_680_u64,"allocated":9_019_392,"free":8_044_044_288_u64,"scan":null});
    for (args, count, shown, more) in [
        (json!({}), 51, 50, true),
        (json!({"limit":1,"offset":5}), 1, 1, false),
        (
            json!({"filter":[{"field":"free","op":">","value":1024},{"field":"healthy","op":"=","value":true}],"sort":"-id"}),
            1,
            1,
            false,
        ),
    ] {
        h.fake.answer("pool.query", json!(vec![&raw[0]; count]));
        let result = call_tool(&h.tools, name, args).await;
        assert_eq!(
            ok_payload(&result),
            json!({"items":vec![&expected;shown],"more":more})
        );
    }
    assert_eq!(
        h.requests("pool.query"),
        [
            json!([[],{"select":truenas_core::Pool::SELECT,"limit":51,"offset":0}]),
            json!([[],{"select":truenas_core::Pool::SELECT,"limit":2,"offset":5}]),
            json!([[["free","!=",null],["free",">",1024],["healthy","=",true]], {"select":truenas_core::Pool::SELECT,"order_by":["-id"],"limit":51,"offset":0}])
        ]
    );
}

#[tokio::test]
async fn pool_list_rejects_oversized_response_with_narrowing_hint() {
    let h = Harness::with_limit(true, 64 * 1024).await;
    let raw = truenas_fake::recorded::result("27.0.0-RC.1", "pool.query.display").unwrap();
    h.fake.answer("pool.query", json!(vec![&raw[0]; 100]));
    let ok = call_tool(&h.tools, "truenas_list_pools", json!({"limit": 100})).await;
    assert_eq!(ok_payload(&ok)["items"].as_array().unwrap().len(), 100);

    h.fake.answer("pool.query", json!(vec![&raw[0]; 600]));
    let over = call_tool(&h.tools, "truenas_list_pools", json!({"limit": 600})).await;
    assert_eq!(error_kind(&over), "response_too_large");
    assert!(
        error_hints(error_text(&over))
            .iter()
            .any(|hint| hint.contains("filter") && hint.contains("limit"))
    );
}

#[tokio::test]
async fn advertised_writes_use_shared_field_descriptions() {
    use truenas_frontend::changes::*;
    fn check<T: schemars::JsonSchema>(tools: &AppTools, name: &str) {
        let shared = schemars::schema_for!(T);
        let route = tools.get_tool(name).unwrap();
        for (id, field) in shared.get("properties").unwrap().as_object().unwrap() {
            let description = field["description"].as_str().unwrap();
            assert_eq!(
                route.input_schema["properties"][id]["description"], description,
                "{name} {id}"
            );
        }
    }
    let h = Harness::new(false).await;
    check::<AbortJob>(&h.tools, "truenas_abort_job");
    check::<ScrubPool>(&h.tools, "truenas_scrub_pool");
    check::<StartService>(&h.tools, "truenas_start_service");
    check::<StopService>(&h.tools, "truenas_stop_service");
    check::<RestartService>(&h.tools, "truenas_restart_service");
    check::<UpdateService>(&h.tools, "truenas_update_service");
    check::<NewSnapshot>(&h.tools, "truenas_create_snapshot");
    check::<DeleteSnapshot>(&h.tools, "truenas_delete_snapshot");
    check::<RollbackSnapshot>(&h.tools, "truenas_rollback_snapshot");
    check::<DeleteNfsShare>(&h.tools, "truenas_delete_nfs_share");
    check::<DeleteSmbShare>(&h.tools, "truenas_delete_smb_share");
    check::<NewDataset>(&h.tools, "truenas_create_dataset");
    check::<NewSmbShare>(&h.tools, "truenas_create_smb_share");
    check::<NewNfsShare>(&h.tools, "truenas_create_nfs_share");
    check::<UpdateDataset>(&h.tools, "truenas_update_dataset");
    check::<UpdateSmbShare>(&h.tools, "truenas_update_smb_share");
    check::<UpdateNfsShare>(&h.tools, "truenas_update_nfs_share");
    check::<DeleteDataset>(&h.tools, "truenas_delete_dataset");
}

#[tokio::test]
async fn confirmation_sealed_by_one_server_instance_is_rejected_by_another() {
    let first = Harness::new(false).await;
    let second = AppTools::new(first.tools.identity.clone(), first.tools.max_response_bytes);
    let method = "core.job_abort";
    first.fake.answer(method, Value::Null);
    let args = json!({"method": method, "params": [7]});

    let state = first.question(&args).await;
    let form_retry = request(&args)
        .with_request_state(state)
        .with_input_responses(BTreeMap::from([(
            "confirm".into(),
            json!({"action": "accept", "content": {"confirm": true}}),
        )]));
    let rejected_form = complete(
        second
            .call_tool(form_retry, confirmable(context(&second)))
            .await,
    );
    assert_eq!(error_kind(&rejected_form), "confirmation_invalid");
    assert_eq!(first.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn cancelled_confirmation_declines_without_asking_or_consuming_slot() {
    let h = Harness::with_pending_limit(1, Duration::from_secs(300)).await;
    let args = json!({"method": "core.job_abort", "params": [7]});
    let ctx = h.capable();
    ctx.ct.cancel();
    let reply = complete(h.tools.call_tool(request(&args), ctx).await);
    assert_eq!(error_kind(&reply), "declined");
    assert_eq!(
        error_field(error_text(&reply), "method"),
        Some("core.job_abort")
    );
    // The cancelled call did not consume the single pending slot.
    let _state = h.question(&args).await;
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn unknown_tool_returns_invalid_params() {
    let h = Harness::new(false).await;
    let error = h
        .tools
        .call_tool(
            CallToolRequestParams::new("no_such_tool"),
            context(&h.tools),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn unclassified_confirmations_include_shared_prose_with_leading_space() {
    let h = Harness::new(false).await;
    let suffix = format!(" {}", truenas_frontend::UNKNOWN_CLASS);
    for (args, note) in [
        (
            json!({"method": "core.bulk", "params": []}),
            suffix.as_str(),
        ),
        (json!({"method": "core.job_abort", "params": [7]}), ""),
    ] {
        let reply = h
            .tools
            .call_tool(request(&args), h.capable())
            .await
            .unwrap();
        let CallToolResponse::InputRequired(form) = reply else {
            panic!("expected form: {reply:?}");
        };
        let wire = json!(form);
        let message = wire["inputRequests"]["confirm"]["params"]["message"]
            .as_str()
            .unwrap();
        assert!(
            message.starts_with(&format!(
                "Check this preview against what was asked. Send this call?{note}\n"
            )),
            "{message:?}"
        );
    }
    assert_eq!(h.fake.received(), [] as [Received; 0]);
}
