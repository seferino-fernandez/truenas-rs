use super::*;
use std::assert_matches;

#[test]
fn service_select_matches_decoder_on_both_releases() {
    assert_selected_records::<crate::Service>("service.query", crate::Service::SELECT, &[]);
}

#[tokio::test(start_paused = true)]
async fn destructive_service_previews_read_the_target_then_send_the_previewed_call() {
    for (method, preflight, state, effect) in [
        (
            "service.stop",
            "service.start",
            "running",
            "Stopping it interrupts clients using it.",
        ),
        (
            "service.stop",
            "service.stop",
            "stopped",
            "Stopping it changes nothing.",
        ),
        (
            "service.restart",
            "service.start",
            "running",
            "Restarting it interrupts clients using it.",
        ),
        (
            "service.restart",
            "service.stop",
            "stopped",
            "Restarting it starts the service.",
        ),
    ] {
        let fake = Fake::default();
        recorded::ftp_change(&fake, preflight).unwrap();
        fake.answer(method, recorded::result("25.10.8", method).unwrap());
        let client = memory(builder("https://nas"), &fake).await.unwrap();
        let call = if method == "service.stop" {
            client.services().stop("ftp")
        } else {
            client.services().restart("ftp")
        };
        let sent = verify_preview(
            &fake,
            call,
            (method, json!(["ftp"])),
            &[(
                "service.query",
                json!([[["service","=","ftp"]],{"limit":1,"select":crate::Service::SELECT}]),
            )],
            &[&format!("The service is {state}."), effect],
        )
        .await;
        assert!(sent);
    }
}

/// Source: the live suite's `empty_service_query` queries this absent service.
#[tokio::test(start_paused = true)]
async fn absent_service_refuses_the_preview() {
    let fake = Fake::default();
    fake.answer("service.query", json!([]));
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let services = client.services();
    for call in [
        services.stop("rs-test-no-such-service"),
        services.restart("rs-test-no-such-service"),
    ] {
        assert_matches!(call.preview().await.map(drop),
            Err(crate::Error::NotFound { resource: crate::Resource::Service, id: crate::ResourceId::Name(missing) }) if missing == "rs-test-no-such-service"
        );
        assert_eq!(requests(&fake, call.method()), [] as [serde_json::Value; 0]);
    }
}

#[tokio::test(start_paused = true)]
async fn missing_service_redacts_key_from_message_and_id() {
    let fake = Fake::default();
    fake.answer("service.query", json!([]));
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let result = client.services().stop("missing-test-key").preview().await;
    let report = result.err().unwrap().report();
    assert_eq!(json!(report.id), "missing-********");
    assert_eq!(report.message, "service \"missing-********\" not found");
    assert!(!json!(report).to_string().contains("test-key"));
}

#[tokio::test(start_paused = true)]
async fn services_get_reads_one_record_or_returns_not_found() {
    let fake = Fake::default();
    recorded::ftp_change(&fake, "service.start").unwrap();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let service = client.services().get("ftp").await.unwrap();
    assert_eq!(service.service.as_deref(), Some("ftp"));
    assert_eq!(service.state.as_deref(), Some("RUNNING"));
    assert_eq!(
        request_params(&fake, "service.query"),
        [json!([[["service","=","ftp"]],{"limit":1,"select":crate::Service::SELECT}])]
    );
    fake.answer("service.query", json!([]));
    assert_matches!(
        client.services().get("missing").await,
        Err(crate::Error::NotFound { resource: crate::Resource::Service, id: crate::ResourceId::Name(missing) }) if missing == "missing"
    );
}
