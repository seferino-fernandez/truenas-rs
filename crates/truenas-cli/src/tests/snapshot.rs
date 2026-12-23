use super::{
    Fake, Leaf, MapEnv, MemoryTerminal, Value, assert_one_write, assert_text_failure,
    assert_write_preview, json, run_raw, run_tls_command, typed_read,
};
use truenas_core::Snapshot;
use truenas_fake::recorded;

#[tokio::test]
async fn snapshot_list_renders_time_and_bytes_and_selects_one_dataset() {
    let method = "pool.snapshot.query";
    let rows = recorded::result("25.10.8", method).unwrap();
    let (table, _, params) = typed_read(
        "snapshot",
        method,
        rows,
        &[
            "list",
            "--dataset",
            "tank/rs-test-snapshots",
            "--filter",
            "creation>2024-01-01T00:00:00Z",
            "--sort",
            "-used",
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        params,
        json!([[["pool","!=","boot-pool"],["dataset","=","tank/rs-test-snapshots"],["properties.creation.rawvalue",">","1704067200"]],{"extra":{"properties":["creation","used"]},"order_by":["-properties.used.parsed"],"limit":101,"offset":0,"select":Snapshot::SELECT}])
    );
    let mut lines = table.lines();
    assert!(
        lines
            .next()
            .unwrap()
            .split_whitespace()
            .eq(["ID", "CREATION", "USED"])
    );
    assert!(lines.next().unwrap().split_whitespace().eq([
        "tank/rs-test-snapshots@early",
        "2026-11-30T19:38Z",
        "64.00",
        "KiB",
    ]));
    assert!(lines.next().unwrap().split_whitespace().eq([
        "tank/rs-test-snapshots@late",
        "2026-11-30T19:38Z",
        "0",
        "B",
    ]));
}

#[tokio::test]
async fn snapshot_create_reads_back_space_after_one_write() {
    let id = "tank/rs-test-snapshots@early";
    let (dataset, name) = id.split_once('@').unwrap();
    let method = "pool.snapshot.create";
    let params = json!([{"dataset":"tank/rs-test-snapshots","name":"early"}]);
    let fake = Fake::default();
    recorded::snapshot_created(&fake, "27.0.0-RC.1").unwrap();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    assert_write_preview(
        &listener,
        "snapshot",
        &["create", dataset, name, "-o", "json", "--dry-run"],
        method,
        &params,
    )
    .await
    .unwrap();
    assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
    let output = run_tls_command(
        &listener,
        "snapshot",
        &["create", dataset, name, "-o", "json"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    assert!(output.success(), "{output:?}");
    assert_eq!(output.stderr, b"created tank/rs-test-snapshots@early\n");
    let row: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        row,
        json!({
            "id": "tank/rs-test-snapshots@early",
            "dataset": "tank/rs-test-snapshots",
            "snapshot_name": "early",
            "pool": "tank",
            "used": 81_920,
            "creation": "2026-11-30T19:39:15Z"
        })
    );
    listener.task.await.unwrap().unwrap();
    let frames = fake.received();
    let reads = assert_one_write(&frames, method, &params);
    assert_eq!(reads.len(), 1);
    assert_eq!(
        reads[0]["params"],
        json!([[["id","=",id]],{"limit":1,"extra":{"properties":["creation","used"]},"select":Snapshot::SELECT}])
    );
}

#[tokio::test]
async fn duplicate_snapshot_is_exit_one_on_both_releases() {
    for (release, errname) in [("25.10.8", "EEXIST"), ("27.0.0-RC.1", "EINVAL")] {
        let fake = Fake::default();
        recorded::snapshot_duplicate(&fake, release).unwrap();
        let stderr = create_failure(&fake, "tank/rs18-ds", "rs18-snap2", errname)
            .await
            .unwrap();
        assert!(stderr.contains(errname), "{stderr}");
    }
}

/// Test fault: the snapshot disappears between create and read-back.
/// The creation is reported, so the caller can distinguish it from the failed read-back.
#[tokio::test]
async fn snapshot_readback_failure_reports_the_completed_create() {
    let fake = Fake::default();
    recorded::snapshot_created(&fake, "27.0.0-RC.1").unwrap();
    fake.answer("pool.snapshot.query", json!([]));
    let stderr = create_failure(
        &fake,
        "tank/rs-test-snapshots",
        "early",
        "unexpected response from TrueNAS",
    )
    .await
    .unwrap();
    super::assert_readback_failure(
        &stderr,
        "The snapshot was created. Reading its record failed.",
    );
}

async fn create_failure(
    fake: &Fake,
    dataset: &str,
    name: &str,
    expected: &str,
) -> anyhow::Result<String> {
    let listener = fake.listen(Leaf::Loopback).await?;
    let output = run_tls_command(
        &listener,
        "snapshot",
        &["create", dataset, name, "-o", "json"],
        "",
        |_| {},
    )
    .await?;
    listener.task.await??;
    assert_text_failure(&output, 1, expected)
}

async fn snapshot_change_listener() -> anyhow::Result<(Fake, super::Listener)> {
    let fake = Fake::default();
    recorded::snapshot_changes(&fake, "25.10.8")?;
    let listener = fake.listen(Leaf::Loopback).await?;
    Ok((fake, listener))
}

pub(super) async fn assert_literal_requires_confirmation(
    command: &str,
    verb: &str,
    target: &str,
) -> anyhow::Result<()> {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await?;
    let output = run_tls_command(
        &listener,
        command,
        &[verb, target, "-o", "json"],
        "",
        |_| {},
    )
    .await?;
    assert_text_failure(&output, 2, "requires confirmation")?;
    assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
    Ok(())
}

#[tokio::test]
async fn snapshot_delete_requires_confirmation_for_literal_asterisks() -> anyhow::Result<()> {
    assert_literal_requires_confirmation("snapshot", "delete", "tank/media@********").await
}

#[tokio::test]
async fn snapshot_rollback_requires_confirmation_for_literal_asterisks() -> anyhow::Result<()> {
    assert_literal_requires_confirmation("snapshot", "rollback", "tank/media@********").await
}

#[tokio::test]
async fn destructive_snapshot_commands_gate_and_preview_before_sending() {
    for (verb, method, id, field, sentence) in [
        (
            "delete",
            "pool.snapshot.delete",
            "tank/rs-test-snapshots@early",
            "deleted",
            "Deleted snapshot tank/rs-test-snapshots@early.\n",
        ),
        (
            "rollback",
            "pool.snapshot.rollback",
            "tank/rs-test-snapshots@late",
            "rolled_back",
            "Rolled the dataset back to tank/rs-test-snapshots@late.\n",
        ),
    ] {
        let (fake, listener) = snapshot_change_listener().await.unwrap();
        let run = async |args: &[&str], config: &str| {
            run_tls_command(&listener, "snapshot", args, config, |_| {})
                .await
                .unwrap()
        };
        let dry = [verb, id, "--dry-run", "-o", "json"];
        let refused = run(&[verb, id, "-o", "json"], "").await;
        super::assert_confirmation(&refused, method).unwrap();
        assert_eq!(run(&[verb, "a@b@c"], "").await.code, 2);
        assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
        let dry = run(&dry, "").await;
        assert!(dry.success(), "{dry:?}");
        let preview: Value = serde_json::from_slice(&dry.stdout).unwrap();
        assert_eq!(preview["class"], "destructive");
        assert_eq!(preview["method"], method);
        assert_eq!(preview["params"], json!([id]));
        assert_ne!(preview["at_stake"], json!([]));
        listener.task.await.unwrap().unwrap();
        for json_output in [true, false] {
            let (sender, send_listener) = snapshot_change_listener().await.unwrap();
            let mut args = vec![verb, id, "--yes"];
            if json_output {
                args.extend(["-o", "json"]);
            }
            let done = run_tls_command(&send_listener, "snapshot", &args, "", |_| {})
                .await
                .unwrap();
            assert!(done.success(), "{done:?}");
            if json_output {
                assert_eq!(
                    serde_json::from_slice::<Value>(&done.stdout).unwrap(),
                    json!({"id":id,(field):true})
                );
            } else {
                assert_eq!(done.stdout, sentence.as_bytes());
            }
            send_listener.task.await.unwrap().unwrap();
            assert_eq!(
                assert_one_write(&sender.received(), method, &json!([id])),
                [] as [&Value; 0]
            );
        }
    }
}

#[tokio::test]
async fn terminal_decline_shows_snapshot_losses_and_sends_only_preflight_reads() {
    for (verb, effects, reads) in [
        (
            "delete",
            &[
                "This snapshot was created at 2026-11-30T19:38:57Z.",
                "It uses 65536 bytes.",
                "This snapshot will be destroyed and cannot be brought back.",
            ][..],
            1,
        ),
        (
            "rollback",
            &[
                "Everything written to the dataset since this snapshot will be lost.",
                "Newer snapshots on this dataset: 1.",
                "TrueNAS refuses rollback while newer snapshots exist. This call does not request their destruction.",
            ],
            2,
        ),
    ] {
        let (fake, listener) = snapshot_change_listener().await.unwrap();
        let heading = format!("pool.snapshot.{verb} (destructive)");
        let mut expected = vec![
            heading.as_str(),
            r#"["tank/rs-test-snapshots@early"]"#,
            "At stake:",
        ];
        expected.extend_from_slice(effects);
        expected.push("Send this call? [y/N]");
        super::call::decline_preview(
            &listener,
            "snapshot",
            &[verb, "tank/rs-test-snapshots@early"],
            &expected,
        )
        .await
        .unwrap();
        listener.task.await.unwrap().unwrap();
        let messages = fake
            .received()
            .into_iter()
            .filter_map(|f| {
                if let truenas_fake::Received::Text(r) = f {
                    Some(r)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(messages.len(), 1 + reads);
        assert_eq!(messages[0]["method"], "auth.login_ex");
        assert!(
            messages[1..]
                .iter()
                .all(|r| r["method"] == "pool.snapshot.query")
        );
    }
}

#[tokio::test]
async fn snapshot_create_accepts_a_name_after_double_dash() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    assert_write_preview(
        &listener,
        "snapshot",
        &[
            "create",
            "-o",
            "json",
            "--dry-run",
            "tank/media",
            "--",
            "-nightly",
        ],
        "pool.snapshot.create",
        &json!([{"dataset":"tank/media","name":"-nightly"}]),
    )
    .await
    .unwrap();
    assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
}

#[tokio::test]
async fn snapshot_create_rejects_invalid_components_during_parsing() {
    for (dataset, name) in [
        ("", "nightly"),
        ("tank/media", ""),
        ("tank@media", "nightly"),
        ("tank/media", "a@b"),
    ] {
        let out = run_raw(
            &["snapshot", "create", dataset, name],
            MapEnv::new(),
            MemoryTerminal::new(),
        )
        .await;
        assert_eq!(out.code, 2);
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("Supply a nonempty dataset and snapshot name without @.")
        );
    }
}
