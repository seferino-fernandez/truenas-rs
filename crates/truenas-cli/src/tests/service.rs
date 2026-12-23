use super::{Fake, Leaf, Listener, Received, Value, assert_text_failure, json, run_tls_command};

async fn ftp_listener(method: &str) -> anyhow::Result<(Fake, Listener)> {
    let fake = Fake::default();
    truenas_fake::recorded::ftp_change(&fake, method)?;
    let listener = fake.listen(Leaf::Loopback).await?;
    Ok((fake, listener))
}

fn assert_service_write_and_readback(frames: &[Received], method: &str, params: &Value) {
    let reads = super::assert_one_write(frames, method, params);
    let requests: Vec<_> = reads
        .iter()
        .map(|read| (&read["method"], &read["params"]))
        .collect();
    assert_eq!(
        requests,
        [(
            &json!("service.query"),
            &json!([[["service","=","ftp"]],{"limit":1,"select":truenas_core::Service::SELECT}])
        )]
    );
}

#[tokio::test]
async fn terminal_shows_service_impact_and_decline_sends_only_the_read() {
    for (verb, effect) in [
        ("stop", "Stopping it interrupts clients using it."),
        ("restart", "Restarting it interrupts clients using it."),
    ] {
        let (fake, listener) = ftp_listener("service.start").await.unwrap();
        super::call::decline_preview(
            &listener,
            "service",
            &[verb, "ftp"],
            &[
                format!("service.{verb} (destructive)").as_str(),
                r#"["ftp"]"#,
                "At stake:",
                "The service is running.",
                effect,
                "Send this call? [y/N]",
            ],
        )
        .await
        .unwrap();
        listener.task.await.unwrap().unwrap();
        let methods: Vec<_> = fake
            .received()
            .into_iter()
            .filter_map(|frame| match frame {
                Received::Text(request) => Some(request["method"].clone()),
                Received::Close(_)
                | Received::Other(..)
                | Received::Get { .. }
                | Received::Upgrade { .. } => None,
            })
            .collect();
        assert_eq!(methods, ["auth.login_ex", "service.query"]);
    }
}

#[tokio::test]
async fn service_stop_requires_confirmation_for_literal_asterisks() -> anyhow::Result<()> {
    super::snapshot::assert_literal_requires_confirmation("service", "stop", "********").await
}

#[tokio::test]
async fn destructive_service_commands_gate_preview_and_send() {
    for (verb, method, state, note, effect) in [
        (
            "stop",
            "service.stop",
            "STOPPED",
            "Sent the service stop request.\n",
            "Stopping it interrupts clients using it.",
        ),
        (
            "restart",
            "service.restart",
            "RUNNING",
            "Sent the service restart request.\n",
            "Restarting it interrupts clients using it.",
        ),
    ] {
        let (fake, listener) = ftp_listener("service.start").await.unwrap();
        let run = async |args: &[&str], config: &str| {
            run_tls_command(&listener, "service", args, config, |_| {}).await
        };
        let dry = [verb, "ftp", "-o", "json", "--dry-run"];
        let refused = run(&[verb, "ftp", "-o", "json"], "").await.unwrap();
        super::assert_confirmation(&refused, method).unwrap();
        assert_eq!(fake.received(), [] as [Received; 0]);
        let preview = run(&dry, "").await.unwrap();
        assert!(preview.success(), "{preview:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&preview.stdout).unwrap(),
            json!({"method":method,"class":"destructive","params":["ftp"],"at_stake":["The service is running.", effect]})
        );
        listener.task.await.unwrap().unwrap();
        assert!(
            !fake
                .received()
                .iter()
                .any(|r| matches!(r, Received::Text(v) if v["method"] == method))
        );

        let (sender, send_listener) = ftp_listener(method).await.unwrap();
        let done = run_tls_command(
            &send_listener,
            "service",
            &[verb, "ftp", "-o", "json", "--yes"],
            "",
            |_| {},
        )
        .await
        .unwrap();
        assert!(done.success(), "{done:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&done.stdout).unwrap(),
            json!({"id":6, "service":"ftp", "state":state,"enable":false})
        );
        assert_eq!(String::from_utf8(done.stderr).unwrap(), note);
        send_listener.task.await.unwrap().unwrap();
        assert_service_write_and_readback(&sender.received(), method, &json!(["ftp"]));
    }
}

#[tokio::test]
async fn service_commands_preview_then_send_one_write_and_read_the_record() {
    for (verb, flags, method, params, state, enable, note) in [
        (
            "start",
            &[][..],
            "service.start",
            json!(["ftp"]),
            "RUNNING",
            false,
            "Sent the service start request.\n",
        ),
        (
            "update",
            &["--enable", "true", "--yes"][..],
            "service.update",
            json!(["ftp", {"enable":true}]),
            "STOPPED",
            true,
            "Enabled service startup at boot.\n",
        ),
    ] {
        let (fake, listener) = ftp_listener(method).await.unwrap();
        let mut args = vec![verb, "ftp", "-o", "json"];
        args.extend_from_slice(flags);
        let mut preview = args.clone();
        preview.push("-n");
        super::assert_write_preview(&listener, "service", &preview, method, &params)
            .await
            .unwrap();
        assert_eq!(fake.received(), [] as [Received; 0]);
        let output = run_tls_command(&listener, "service", &args, "", |_| {})
            .await
            .unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({"service":"ftp","state":state,"enable":enable,"id":6})
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap(), note);
        listener.task.await.unwrap().unwrap();
        assert_service_write_and_readback(&fake.received(), method, &params);
    }
}

#[tokio::test]
async fn service_list_filters_state_and_refuses_sorting_it() {
    let (fake, listener) = ftp_listener("service.start").await.unwrap();
    let refused = run_tls_command(
        &listener,
        "service",
        &["list", "--sort", "state", "-o", "json"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    assert_text_failure(&refused, 2, "state").unwrap();
    assert_eq!(fake.received(), [] as [Received; 0]);
    let result = run_tls_command(
        &listener,
        "service",
        &["list", "--filter", "state=RUNNING", "--sort", "-enable"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    assert!(result.success());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "SERVICE  STATE    ENABLE\nftp      RUNNING  false\n"
    );
    listener.task.await.unwrap().unwrap();
    assert!(fake.received().iter().any(|r| matches!(r, Received::Text(v) if v["method"] == "service.query" && v["params"] == json!([[["state","=","RUNNING"]], {"offset":0,"limit":101,"order_by":["-enable"],"select":truenas_core::Service::SELECT}]))));
}

/// Live test `empty_service_query` checks that a query with no matches returns an empty array.
/// Test fault: the service disappears between a successful write and read-back.
/// The completed write is reported, so the caller can distinguish it from the failed read-back.
#[tokio::test]
async fn completed_service_write_reports_readback_failure() {
    let fake = Fake::default();
    fake.answer(
        "service.start",
        truenas_fake::recorded::result("25.10.8", "service.start").unwrap(),
    );
    fake.answer("service.query", json!([]));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_tls_command(
        &listener,
        "service",
        &["start", "ftp", "-o", "json"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    let stderr = assert_text_failure(&output, 1, "unexpected response from TrueNAS").unwrap();
    super::assert_readback_failure(
        &stderr,
        "The change was sent and completed. Reading the service record failed.",
    );
    listener.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn service_list_api_error_closes_the_connection() -> anyhow::Result<()> {
    let fake = Fake::default();
    fake.answer_error(
        "service.query",
        json!({"code": -32601, "message": "Method not found"}),
    );
    let listener = fake.listen(Leaf::Loopback).await?;
    let out = run_tls_command(&listener, "service", &["list", "-o", "json"], "", |_| {}).await?;
    assert_text_failure(&out, 1, "service.query")?;
    super::assert_normal_close(&fake);
    Ok(())
}
