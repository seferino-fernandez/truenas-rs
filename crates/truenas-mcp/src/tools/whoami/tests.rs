use std::assert_matches;
use std::collections::BTreeSet;

use rmcp::ServerHandler;
use serde_json::{Value, json};
use truenas_core::ApiVersion;
use truenas_fake::{Fake, Leaf, Received};

use super::AppTools;
use crate::tools::test_support::{
    call_tool, context, error_field, error_hints, error_kind, error_message, error_text,
    fake_config, ok_payload, tools_with_config,
};

async fn check_advertised_whoami(tools: &AppTools) {
    let list = tools.list_tools(None, context(tools)).await.unwrap();
    let whoami = list
        .tools
        .iter()
        .find(|tool| tool.name == "truenas_whoami")
        .unwrap();
    let annotations = whoami.annotations.as_ref().unwrap();
    assert_eq!(whoami.title.as_deref(), Some("Show session identity"));
    assert_eq!(annotations.read_only_hint, Some(true));
    assert_eq!(annotations.destructive_hint, Some(false));
    assert_eq!(annotations.open_world_hint, Some(false));
    assert!(whoami.output_schema.is_none());
}

#[tokio::test]
async fn whoami_reports_login_and_settings_without_another_request() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let (mut config, _ca) = fake_config(&listener);
    config.read_only = false;
    config.api_version = ApiVersion::current();
    let tools = tools_with_config(&config, 1024 * 1024)
        .with_confirm_destructive(truenas_frontend::ConfirmDestructive::Off);
    check_advertised_whoami(&tools).await;
    let refusal = call_tool(&tools, "truenas_whoami", json!({"unexpected": true})).await;
    assert_eq!(error_kind(&refusal), "usage");
    assert_eq!(fake.received(), [] as [Received; 0]);

    let user: Value =
        serde_json::from_str(include_str!("../../../../truenas-fake/fixtures/admin.json")).unwrap();
    let roles: BTreeSet<String> =
        serde_json::from_value(user["privilege"]["roles"]["$set"].clone()).unwrap();
    let expected = json!({
        "username": user["pw_name"], "roles": roles, "full_admin": true,
        "read_only": false, "base_url": listener.base_url, "api_version": "current",
        "confirm_destructive": "off",
    });
    for _ in 0..2 {
        let result = call_tool(&tools, "truenas_whoami", json!({})).await;
        assert_eq!(ok_payload(&result), expected);
    }
    let size = expected.to_string().len();
    for (limit, over_budget) in [(size, false), (size - 1, true)] {
        let bounded = AppTools::new(tools.identity.clone(), limit)
            .with_confirm_destructive(truenas_frontend::ConfirmDestructive::Off);
        let result = call_tool(&bounded, "truenas_whoami", json!({})).await;
        if over_budget {
            assert_eq!(error_kind(&result), "response_too_large");
            assert_eq!(
                error_hints(error_text(&result)),
                vec!["Ask the server operator to raise max_response_bytes."]
            );
        } else {
            assert_eq!(ok_payload(&result), expected);
        }
    }
    assert_matches!(fake.received().as_slice(),
        [Received::Upgrade { path, .. }, Received::Text(login)]
            if path == "/api/current" && login["method"] == "auth.login_ex"
    );
}

#[tokio::test]
async fn whoami_login_failures_use_the_shared_error_contract() {
    let responses = [
        (
            json!({"response_type":"AUTH_ERR"}),
            "login_rejected",
            json!({}),
        ),
        (
            json!({"response_type":"EXPIRED"}),
            "login_expired",
            json!({}),
        ),
        (json!({"response_type":"DENIED"}), "login_denied", json!({})),
        (
            json!({"response_type":"SCRAM_RESPONSE"}),
            "login_failed",
            json!({}),
        ),
        (
            json!({"code":-32601}),
            "method_unavailable",
            json!({"method":"auth.login_ex"}),
        ),
        (
            json!({"code":-32602,"data":{"errname":"EINVAL","reason":"invalid login"}}),
            "invalid_arguments",
            json!({"method":"auth.login_ex","errname":"EINVAL"}),
        ),
        (
            json!({"code":-32001,"data":{"errname":"EBUSY"}}),
            "rate_limited",
            json!({"retry_after_secs":60}),
        ),
        (
            json!({"code":-32001,"data":{"errname":"ENOTAUTHENTICATED"}}),
            "session_ended",
            json!({"outcome_unknown":true}),
        ),
    ];
    for (answer, kind, details) in responses {
        let fake = Fake::default();
        if answer.get("code").is_some() {
            fake.answer_error("auth.login_ex", answer);
        } else {
            fake.answer("auth.login_ex", answer);
        }
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let (config, _ca) = fake_config(&listener);
        let tools = tools_with_config(&config, 1024 * 1024);
        check_advertised_whoami(&tools).await;
        let result = call_tool(&tools, "truenas_whoami", json!({})).await;
        assert_eq!(error_kind(&result), kind);
        let text = error_text(&result);
        assert_eq!(error_field(text, "method"), details["method"].as_str());
        assert_eq!(error_field(text, "errname"), details["errname"].as_str());
        let expected_wait = details["retry_after_secs"].as_u64().map(|n| n.to_string());
        assert_eq!(
            error_field(text, "retry_after_secs"),
            expected_wait.as_deref()
        );
        assert_eq!(
            error_field(text, "retryable").is_some(),
            details["retry_after_secs"].is_number()
        );
        let unknown = details["outcome_unknown"] == true;
        assert_eq!(error_field(text, "outcome_unknown").is_some(), unknown);
        if unknown {
            let message = error_message(&result);
            assert!(message.contains("change may have happened"));
            assert!(message.contains("Read the current state before sending it again"));
        }
    }
}

#[tokio::test]
async fn whoami_close_before_login_reports_the_reason_and_allowlist_hint() {
    let reason = truenas_fake::NOT_ALLOWED;
    let fake = Fake::default();
    fake.close_instead_of_answering("auth.login_ex", 1008, reason);
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let (config, _ca) = fake_config(&listener);
    let tools = tools_with_config(&config, 1024 * 1024);
    check_advertised_whoami(&tools).await;
    let result = call_tool(&tools, "truenas_whoami", json!({})).await;
    assert_eq!(error_kind(&result), "connection");
    assert!(error_field(error_text(&result), "outcome_unknown").is_none());
    assert_eq!(
        error_message(&result),
        format!(
            "login did not complete, so nothing was sent: TrueNAS closed the connection with code 1008: {reason}"
        )
    );
    assert_eq!(
        error_hints(error_text(&result)),
        vec![truenas_frontend::CLOSED_BEFORE_LOGIN]
    );

    let backing_off = call_tool(&tools, "truenas_whoami", json!({})).await;
    assert_eq!(error_kind(&backing_off), "cannot_connect");
    assert!(error_message(&backing_off).contains(reason));
    assert!(error_hints(error_text(&backing_off)).contains(&truenas_frontend::CLOSED_BEFORE_LOGIN));
    assert!(
        fake.received()
            .iter()
            .all(|item| !matches!(item, Received::Text(call) if call["method"] != "auth.login_ex"))
    );
}
