use super::share::check_destructive;
use super::{
    Fake, Leaf, MapEnv, MemoryTerminal, Value, assert_one_write, assert_text_failure, json,
    run_raw, run_tls_command, typed_read,
};
use truenas_core::{Service, SmbShare};
use truenas_fake::recorded;

#[tokio::test]
async fn smb_list_prints_all_six_fields_and_sends_the_filter() {
    let method = "sharing.smb.query";
    let (out, _, wire) = typed_read(
        "smb-share",
        method,
        recorded::result("25.10.8", method).unwrap(),
        &["list", "--filter", "readonly=false", "--sort", "-path"],
    )
    .await
    .unwrap();
    let rows: Vec<Vec<_>> = out
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec!["ID", "NAME", "PATH", "ENABLED", "READONLY", "COMMENT"],
            vec![
                "1",
                "rs-test-smb-share",
                "/mnt/tank/rs-test-smb-share",
                "true",
                "false",
                "-"
            ]
        ]
    );
    assert_eq!(
        wire,
        json!([[["readonly","=",false]],{"order_by":["-path"],"limit":101,"offset":0,"select":SmbShare::SELECT}])
    );
}

#[tokio::test]
async fn smb_create_reports_service_even_when_piped_and_honors_quiet() {
    let name = "rs-test-smb-share";
    let path = "/mnt/tank/rs-test-smb-share";
    for quiet in [true, false] {
        let fake = Fake::default();
        recorded::smb_shares(&fake, "25.10.8").unwrap();
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec!["create", name, "--path", path, "-o", "json"];
        if quiet {
            args.push("-q");
        }
        let mut dry = args.clone();
        dry.push("--dry-run");
        super::assert_write_preview(
            &listener,
            "smb-share",
            &dry,
            "sharing.smb.create",
            &json!([{"name":name,"path":path}]),
        )
        .await
        .unwrap();
        assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
        let out = run_tls_command(&listener, "smb-share", &args, "", |_| {})
            .await
            .unwrap();
        assert!(out.success(), "{out:?}");
        let row: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            row,
            json!({"id":1,"name":name,"path":path,"enabled":true,"readonly":false,"comment":""})
        );
        let note = String::from_utf8(out.stderr).unwrap();
        if quiet {
            assert_eq!(note, "");
        } else {
            assert!(note.contains("not running") && note.contains("truenas service start cifs"));
        }
        listener.task.await.unwrap().unwrap();
        assert_create_and_service_read(
            &super::request_pairs(&fake).unwrap(),
            json!([{"name":name,"path":path}]),
        );
    }
}

async fn share_table_change(
    args: &[&str],
    expected_row: [&str; 6],
) -> anyhow::Result<(Fake, Vec<u8>)> {
    let fake = Fake::default();
    recorded::smb_shares(&fake, "25.10.8")?;
    let listener = fake.listen(Leaf::Loopback).await?;
    let out = run_tls_command(&listener, "smb-share", args, "", |_| {}).await?;
    assert!(out.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout)?;
    let cells: Vec<Vec<_>> = stdout
        .lines()
        .map(|line| {
            line.split("  ")
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect()
        })
        .collect();
    assert_eq!(
        cells,
        [
            ["ID", "NAME", "PATH", "ENABLED", "READONLY", "COMMENT"],
            expected_row
        ]
    );
    listener.task.await??;
    Ok((fake, out.stderr))
}

#[tokio::test]
async fn smb_create_sends_optional_flags_and_prints_the_returned_table_row() {
    for (flag, readonly) in [("true", true), ("false", false)] {
        let (fake, _) = share_table_change(
            &[
                "create",
                "media",
                "--path",
                "/mnt/tank/media",
                "--comment",
                "media files",
                "--readonly",
                flag,
            ],
            [
                "1",
                "rs-test-smb-share",
                "/mnt/tank/rs-test-smb-share",
                "true",
                "false",
                "-",
            ],
        )
        .await
        .unwrap();
        assert_create_and_service_read(
            &super::request_pairs(&fake).unwrap(),
            json!([{"name":"media","path":"/mnt/tank/media","comment":"media files","readonly":readonly}]),
        );
    }
}

#[tokio::test]
async fn smb_update_sends_optional_flags_and_prints_the_returned_table_row() {
    let (fake, stderr) = share_table_change(
        &[
            "update",
            "1",
            "--enabled",
            "true",
            "--readonly",
            "false",
            "--comment",
            "new comment",
            "--yes",
        ],
        [
            "1",
            "rs-test-smb-share",
            "/mnt/tank/rs-test-smb-share",
            "false",
            "true",
            "updated scratch share",
        ],
    )
    .await
    .unwrap();
    assert_eq!(stderr, b"updated rs-test-smb-share\n");
    assert_eq!(
        assert_one_write(
            &fake.received(),
            "sharing.smb.update",
            &json!([1,{"enabled":true,"readonly":false,"comment":"new comment"}])
        ),
        [] as [&Value; 0]
    );
}

#[tokio::test]
async fn smb_destructive_commands_gate_preview_and_send() {
    check_destructive(
        "smb-share",
        "sharing.smb",
        recorded::smb_shares,
        [
            (
                "update",
                vec![
                    "--enabled",
                    "false",
                    "--readonly",
                    "true",
                    "--comment",
                    "updated scratch share",
                ],
                json!([1,{"enabled":false,"readonly":true,"comment":"updated scratch share"}]),
            ),
            ("delete", vec![], json!([1])),
        ],
        json!({"id":1,"name":"rs-test-smb-share","path":"/mnt/tank/rs-test-smb-share",
                    "enabled":false,"readonly":true,"comment":"updated scratch share"}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn smb_update_requires_a_change_and_readonly_cannot_sort() {
    let dir = tempfile::tempdir().unwrap();
    let config = super::write_temp_config(dir.path(), "");
    let config_str = config.to_str().unwrap();
    for (args, expected) in [
        (
            vec![
                "smb-share",
                "update",
                "1",
                "--config",
                config_str,
                "--base-url",
                "https://nas.example",
                "--username",
                "rs-admin",
                "--api-key",
                super::KEY,
            ],
            vec!["sharing.smb.update needs at least one change: enabled, readonly or comment."],
        ),
        (
            vec!["smb-share", "list", "--sort", "-readonly"],
            vec!["refuses sorting by readonly"],
        ),
    ] {
        let out = run_raw(&args, MapEnv::new(), MemoryTerminal::new()).await;
        assert_eq!(out.code, 2);
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(expected.iter().all(|flag| text.contains(flag)), "{text}");
    }
}

#[tokio::test]
async fn smb_terminal_decline_preserves_the_share() {
    super::share::check_decline(
        "smb-share",
        "sharing.smb",
        recorded::smb_shares,
        r#"Share "rs-test-smb-share" serves "/mnt/tank/rs-test-smb-share"."#,
        (
            "--readonly",
            r#"[1,{"readonly":true}]"#,
            "Readonly is false. The share will be made read-only.",
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn smb_delete_prints_a_sentence() {
    let fake = Fake::default();
    recorded::smb_shares(&fake, "25.10.8").unwrap();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_tls_command(
        &listener,
        "smb-share",
        &["delete", "1", "--yes"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(output.stdout, b"Deleted SMB share 1.\n");
    listener.task.await.unwrap().unwrap();
    assert_eq!(
        assert_one_write(&fake.received(), "sharing.smb.delete", &json!([1])),
        [] as [&Value; 0]
    );
}

/// Test fault: the filtered service read returns no row after creating the share.
/// The completed change is identified so a caller can avoid repeating it.
#[tokio::test]
async fn smb_create_service_read_failure_preserves_the_creation_outcome() {
    let fake = Fake::default();
    recorded::smb_shares(&fake, "25.10.8").unwrap();
    fake.answer("service.query", json!([]));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let name = "rs-test-smb-share";
    let path = "/mnt/tank/rs-test-smb-share";
    let out = run_tls_command(
        &listener,
        "smb-share",
        &["create", name, "--path", path, "-o", "json"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    let stderr = assert_text_failure(&out, 1, "unexpected response from TrueNAS").unwrap();
    super::assert_readback_failure(
        &stderr,
        "The share was created. Reading the SMB service failed.",
    );
    listener.task.await.unwrap().unwrap();
    assert_create_and_service_read(
        &super::request_pairs(&fake).unwrap(),
        json!([{"name":name,"path":path}]),
    );
}

fn assert_create_and_service_read(requests: &[(Value, Value)], params: Value) {
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests.first().map(|(method, _)| method),
        Some(&json!("auth.login_ex"))
    );
    assert_eq!(
        requests.get(1),
        Some(&(json!("sharing.smb.create"), params))
    );
    assert_eq!(
        requests.get(2),
        Some(&(
            json!("service.query"),
            json!([[["service","=","cifs"]],{"limit":1,"select":Service::SELECT}])
        ))
    );
}
