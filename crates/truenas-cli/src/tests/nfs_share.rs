use super::{Fake, Leaf, Value, json, request_pairs, run_tls_command, typed_read};
use truenas_core::{NfsShare, Service};
use truenas_fake::recorded;

#[tokio::test]
async fn nfs_terminal_decline_preserves_the_share() {
    super::share::check_decline("nfs-share", "sharing.nfs", recorded::nfs_shares,
        r#"Share 1 serves "/mnt/tank/rs-test-nfs-share". Networks: ["192.0.2.0/24"]. Hosts: ["198.51.100.7"]."#,
        ("--ro", r#"[1,{"ro":true}]"#, "Ro is false. The share will be made read-only.")).await.unwrap();
}

#[tokio::test]
async fn nfs_filters_compare_whole_members_and_refuse_sorting() {
    let method = "sharing.nfs.query";
    for field in ["networks", "hosts"] {
        for (op, wire) in [("=", "rin"), ("!=", "rnin")] {
            let (_, _, params) = typed_read(
                "nfs-share",
                method,
                recorded::result("25.10.8", method).unwrap(),
                &["list", "--filter", &format!("{field}{op}member")],
            )
            .await
            .unwrap();
            assert_eq!(
                params,
                json!([[[field,wire,"member"]],{"limit":101,"offset":0,"select":NfsShare::SELECT}])
            );
        }
    }
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    for args in [
        vec!["list", "--sort", "networks"],
        vec!["list", "--sort", "-hosts"],
        vec!["update", "1"],
    ] {
        let out = run_tls_command(&listener, "nfs-share", &args, "", |_| {})
            .await
            .unwrap();
        assert_eq!(out.code, 2);
        if args[0] == "update" {
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert!(
                stderr.contains(
                    "sharing.nfs.update needs at least one change: enabled, ro or comment."
                )
            );
        }
    }
    assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
}

/// Source: `vm::service_lifecycle` observes running and stopped service rows.
/// Test fault: omit the filtered service state after a successful create.
/// The completed create is reported when its reachability is unknown.
#[tokio::test]
async fn nfs_create_sends_repeatable_flags_and_reports_the_service() {
    for (state, quiet, message) in [
        (
            Some("STOPPED"),
            false,
            "The NFS service (`nfs`) is not running, so this share cannot be reached yet. Start it with `truenas service start nfs`.",
        ),
        (Some("RUNNING"), false, ""),
        (Some("STOPPED"), true, ""),
        (
            None,
            false,
            "The share was created. The NFS service state could not be determined.",
        ),
    ] {
        let fake = Fake::default();
        recorded::nfs_shares(&fake, "25.10.8").unwrap();
        let mut row = json!({"service":"nfs"});
        if let Some(state) = state {
            row["state"] = json!(state);
        }
        fake.answer("service.query", json!([row]));
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec![
            "create",
            "/mnt/tank/media",
            "--network",
            "10.0.0.0/24",
            "--network",
            "192.0.2.0/24",
            "--host",
            "one",
            "--host",
            "two",
            "--ro",
            "false",
            "--comment",
            "supplied",
            "-o",
            "json",
        ];
        let params = json!([{"path":"/mnt/tank/media","networks":["10.0.0.0/24","192.0.2.0/24"],"hosts":["one","two"],"ro":false,"comment":"supplied"}]);
        if quiet {
            args.push("-q");
        }
        args.push("--dry-run");
        super::assert_write_preview(&listener, "nfs-share", &args, "sharing.nfs.create", &params)
            .await
            .unwrap();
        args.pop();
        let out = run_tls_command(&listener, "nfs-share", &args, "", |_| {})
            .await
            .unwrap();
        assert!(out.success(), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        let expected = if quiet {
            String::new()
        } else if message.is_empty() {
            "created /mnt/tank/rs-test-nfs-share\n".into()
        } else {
            format!("created /mnt/tank/rs-test-nfs-share\n{message}\n")
        };
        assert_eq!(stderr, expected);
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["hosts"],
            json!(["198.51.100.7"])
        );
        listener.task.await.unwrap().unwrap();
        let calls = request_pairs(&fake).unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1], (json!("sharing.nfs.create"), params));
        assert_eq!(
            calls[2],
            (
                json!("service.query"),
                json!([[["service","=","nfs"]],{"limit":1,"select":Service::SELECT}])
            )
        );
    }
}

#[tokio::test]
async fn nfs_destructive_commands_gate_preview_and_send() {
    let cases = [
        (
            "update",
            vec!["--enabled", "false", "--ro", "true", "--comment", "changed"],
            json!([1,{"enabled":false,"ro":true,"comment":"changed"}]),
        ),
        ("delete", vec![], json!([1])),
    ];
    let result = json!({
        "id":1, "path":"/mnt/tank/rs-test-nfs-share", "enabled":false, "ro":true,
        "networks":["192.0.2.0/24"], "hosts":["198.51.100.7"], "comment":"updated NFS share",
    });
    super::share::check_destructive(
        "nfs-share",
        "sharing.nfs",
        recorded::nfs_shares,
        cases,
        result,
    )
    .await
    .unwrap();
}

/// Query rows can contain a subset of the fields.
#[tokio::test]
async fn nfs_table_separates_members_and_marks_empty_lists() {
    let rows = json!([
        {"id":2,"networks":["192.168.5.0/24","10.1.0.0/16"],"hosts":[]},
        {"id":3,"networks":[],"hosts":["10.9.9.1","10.9.9.2"]},
    ]);
    let (out, _, _) = typed_read("nfs-share", "sharing.nfs.query", rows, &["list"])
        .await
        .unwrap();
    let cells: Vec<Vec<_>> = out
        .lines()
        .skip(1)
        .map(|row| {
            row.split("  ")
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect()
        })
        .collect();
    assert_eq!(
        cells,
        [
            ["2", "-", "-", "-", "192.168.5.0/24, 10.1.0.0/16", "-", "-"],
            ["3", "-", "-", "-", "-", "10.9.9.1, 10.9.9.2", "-"],
        ]
    );
}

/// Test fault: no service row after a successful create.
/// The caller is told the share already exists when the service read fails.
#[tokio::test]
async fn nfs_missing_service_reports_completed_create() {
    let fake = Fake::default();
    recorded::nfs_shares(&fake, "25.10.8").unwrap();
    fake.answer("service.query", json!([]));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let out = run_tls_command(
        &listener,
        "nfs-share",
        &["create", "/mnt/tank/media", "-o", "json"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    let stderr = super::assert_text_failure(&out, 1, "unexpected response from TrueNAS").unwrap();
    super::assert_readback_failure(
        &stderr,
        "The share was created. Reading the NFS service failed.",
    );
    listener.task.await.unwrap().unwrap();
    let log = request_pairs(&fake).unwrap();
    assert_eq!(
        log[1..],
        [
            (
                json!("sharing.nfs.create"),
                json!([{"path":"/mnt/tank/media"}])
            ),
            (
                json!("service.query"),
                json!([[["service","=","nfs"]],{"limit":1,"select":Service::SELECT}])
            ),
        ]
    );
}

#[tokio::test]
async fn nfs_delete_dry_run_closes_after_preview_read() -> anyhow::Result<()> {
    let fake = Fake::default();
    recorded::nfs_shares(&fake, "25.10.8")?;
    let listener = fake.listen(Leaf::Loopback).await?;
    let out = run_tls_command(
        &listener,
        "nfs-share",
        &["delete", "1", "--dry-run", "-o", "json"],
        "",
        |_| {},
    )
    .await?;
    anyhow::ensure!(out.success(), "{out:?}");
    let preview: Value = serde_json::from_slice(&out.stdout)?;
    anyhow::ensure!(preview["method"] == "sharing.nfs.delete");
    anyhow::ensure!(preview["params"] == json!([1]));
    anyhow::ensure!(preview["class"] == "destructive");
    anyhow::ensure!(
        preview["at_stake"][0]
            .as_str()
            .unwrap()
            .contains("/mnt/tank/rs-test-nfs-share")
    );
    super::assert_normal_close(&fake);
    Ok(())
}
