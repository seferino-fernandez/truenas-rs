use super::{MapEnv, MemoryTerminal, Value, json, run_raw, typed_read};

#[tokio::test]
async fn dataset_list_prints_values_and_sends_property_paths() {
    let method = "pool.dataset.query";
    let rows = truenas_fake::recorded::result("25.10.8", method).unwrap();
    let (table, _, params) = typed_read(
        "dataset",
        method,
        rows.clone(),
        &["list", "--filter", "quota>1MiB", "--sort", "-mountpoint"],
    )
    .await
    .unwrap();
    assert_eq!(
        params,
        json!([[["quota.parsed","!=",null],["quota.parsed",">",1_048_576]],{"select":truenas_core::Dataset::SELECT,"limit":101,"offset":0,"order_by":["nulls_last:-mountpoint"]}])
    );
    let mut lines = table.lines();
    assert!(lines.next().unwrap().split_whitespace().eq([
        "ID",
        "TYPE",
        "USED",
        "AVAILABLE",
        "QUOTA",
        "ENCRYPTED",
        "LOCKED",
        "READONLY",
        "COMMENTS"
    ]));
    for (id, tail) in [
        (
            "tank/rs-test-listed",
            &["1.00", "GiB", "false", "false", "true", "inventory-check"][..],
        ),
        (
            "tank/rs-test-volume",
            &["-", "false", "false", "false", "-"][..],
        ),
    ] {
        let row = lines.clone().find(|line| line.starts_with(id)).unwrap();
        assert!(
            row.split_whitespace().collect::<Vec<_>>().ends_with(tail),
            "{row}"
        );
    }

    let (text, _, _) = typed_read("dataset", method, rows, &["list", "-o", "json"])
        .await
        .unwrap();
    let page: Value = serde_json::from_str(&text).unwrap();
    let fs = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "tank/rs-test-listed")
        .unwrap();
    assert_eq!(fs["type"], "FILESYSTEM");
    assert_eq!(
        fs["quota"],
        json!({"value":1_073_741_824,"raw":"1073741824","source":"LOCAL"})
    );
    assert_eq!(fs["compression"]["value"], "zstd");
    assert_eq!(fs["pool"], "tank");
    assert_eq!(fs["mountpoint"], "/mnt/tank/rs-test-listed");
    assert!(fs["creation"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn dataset_create_prints_the_created_row_and_sends_one_write() {
    use super::{Fake, Leaf, assert_one_write, run_tls_command};
    let method = "pool.dataset.create";
    let name = "tank/rs-test-created";
    for table in [true, false] {
        let fake = Fake::default();
        fake.answer(
            method,
            truenas_fake::recorded::result("25.10.8", method).unwrap(),
        );
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec!["create", name];
        let params = if table {
            json!([{"name":name}])
        } else {
            args.extend([
                "-o",
                "json",
                "-q",
                "--yes",
                "--quota",
                "1GiB",
                "--share-type",
                "smb",
                "--comments",
                "create-check",
                "--create-ancestors",
            ]);
            json!([{"name":name,"quota":1_073_741_824,"share_type":"SMB","comments":"create-check","create_ancestors":true}])
        };
        let mut preview = args.clone();
        preview.push("--dry-run");
        if table {
            preview.extend(["-o", "json"]);
        }
        super::assert_write_preview(&listener, "dataset", &preview, method, &params)
            .await
            .unwrap();
        assert_eq!(fake.received(), [] as [super::Received; 0]);
        let output = run_tls_command(&listener, "dataset", &args, "", |_| {})
            .await
            .unwrap();
        assert!(output.success(), "{output:?}");
        if table {
            assert_eq!(output.stderr, b"created tank/rs-test-created\n");
            let stdout = String::from_utf8(output.stdout).unwrap();
            let mut lines = stdout.lines();
            assert_eq!(
                lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
                [
                    "ID",
                    "TYPE",
                    "USED",
                    "AVAILABLE",
                    "QUOTA",
                    "ENCRYPTED",
                    "LOCKED",
                    "READONLY",
                    "COMMENTS"
                ]
            );
            let line = lines.next().unwrap();
            assert!(
                line.starts_with(name)
                    && line.contains("FILESYSTEM")
                    && line.ends_with("create-check")
            );
            assert!(lines.next().is_none());
        } else {
            assert_eq!(output.stderr, b"");
            let row: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(row["id"], name);
            assert_eq!(row["quota"]["value"], 1_073_741_824);
            assert_eq!(row["comments"], "create-check");
        }
        listener.task.await.unwrap().unwrap();
        assert_eq!(
            assert_one_write(&fake.received(), method, &params),
            [] as [&Value; 0]
        );
    }
}

#[tokio::test]
async fn dataset_commands_gate_previews_and_preserve_wire_arguments() {
    use super::{Fake, Leaf, run_tls_command};
    let id = "tank/rs-test-change";
    for (verb, flags, wire) in [
        (
            "update",
            vec![
                "--quota",
                "1.5KiB",
                "--comments",
                "new",
                "--readonly",
                "false",
            ],
            json!({"quota":1536,"comments":"new","readonly":"OFF"}),
        ),
        ("update", vec!["--quota", "none"], json!({"quota":null})),
        ("delete", vec!["--recursive"], json!({"recursive":true})),
    ] {
        let fake = Fake::default();
        truenas_fake::recorded::dataset_changes(&fake, "25.10.8").unwrap();
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let run = async |args: &[&str], config: &str| {
            run_tls_command(&listener, "dataset", args, config, |_| {})
                .await
                .unwrap()
        };
        let mut args = vec![verb, id, "-o", "json"];
        args.extend(flags);
        let refused = run(&args, "").await;
        super::assert_confirmation(&refused, &format!("pool.dataset.{verb}")).unwrap();
        args.push("--dry-run");
        let dry = run(&args, "").await;
        assert!(dry.success(), "{dry:?}");
        let preview: Value = serde_json::from_slice(&dry.stdout).unwrap();
        assert_eq!(preview["method"], format!("pool.dataset.{verb}"));
        assert_eq!(preview["params"], json!([id, wire]));
        assert_ne!(
            preview["at_stake"].as_array().unwrap(),
            &Vec::<Value>::new()
        );
        listener.task.await.unwrap().unwrap();
        assert!(
            !fake
                .received()
                .iter()
                .any(|r| matches!(r, super::Received::Text(r) if r["method"] == preview["method"]))
        );
    }
}

#[tokio::test]
async fn dataset_update_and_delete_print_the_result_without_readback() {
    use super::{Fake, Leaf, assert_one_write, run_tls_command};
    let id = "tank/rs-test-change";
    for (verb, json_output) in [("update", true), ("delete", true), ("delete", false)] {
        let fake = Fake::default();
        truenas_fake::recorded::dataset_changes(&fake, "25.10.8").unwrap();
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec![verb, id, "--yes"];
        let params = if verb == "update" {
            args.extend(["--readonly", "true"]);
            json!([id,{"readonly":"ON"}])
        } else {
            json!([id])
        };
        if json_output {
            args.extend(["-o", "json"]);
        }
        let done = run_tls_command(&listener, "dataset", &args, "", |_| {})
            .await
            .unwrap();
        assert!(done.success(), "{done:?}");
        if json_output {
            let result: Value = serde_json::from_slice(&done.stdout).unwrap();
            if verb == "update" {
                assert_eq!(result["id"], id);
                assert_eq!(result["comments"], "change-check");
                assert_eq!(result["quota"]["value"], 1_073_741_824);
                assert_eq!(done.stderr, b"updated tank/rs-test-change\n");
            } else {
                assert_eq!(result, json!({"id":id,"deleted":true}));
            }
        } else {
            assert_eq!(done.stdout, b"Deleted dataset tank/rs-test-change.\n");
        }
        listener.task.await.unwrap().unwrap();
        assert_eq!(
            assert_one_write(&fake.received(), &format!("pool.dataset.{verb}"), &params),
            [] as [&Value; 0]
        );
    }
}

#[tokio::test]
async fn dataset_update_names_the_required_change_flags() {
    let dir = tempfile::tempdir().unwrap();
    let config = super::write_temp_config(dir.path(), "");
    let out = run_raw(
        &[
            "dataset",
            "update",
            "tank/media",
            "-o",
            "json",
            "--config",
            config.to_str().unwrap(),
            "--base-url",
            "https://nas.example",
            "--username",
            "rs-admin",
            "--api-key",
            super::KEY,
        ],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    super::assert_text_failure(
        &out,
        2,
        "pool.dataset.update needs at least one change: comments, quota or readonly.",
    )
    .unwrap();
}

#[tokio::test]
async fn terminal_decline_of_dataset_changes_sends_only_the_target_read() {
    use super::{Fake, Leaf};
    let id = "tank/rs-test-created";
    for (args, method, params, effect) in [
        (
            vec!["delete", id],
            "pool.dataset.delete",
            r#"["tank/rs-test-created"]"#,
            "Deleting tank/rs-test-created destroys its data (98304 bytes used).",
        ),
        (
            vec!["update", id, "--quota", "none"],
            "pool.dataset.update",
            r#"["tank/rs-test-created",{"quota":null}]"#,
            "The quota is 1073741824 bytes and will be cleared.",
        ),
    ] {
        let fake = Fake::default();
        fake.answer(
            "pool.dataset.query",
            json!([truenas_fake::recorded::result("25.10.8", "pool.dataset.create").unwrap()]),
        );
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        super::call::decline_preview(
            &listener,
            "dataset",
            &args,
            &[
                &format!("{method} (destructive)"),
                params,
                "At stake:",
                effect,
                "Send this call? [y/N]",
            ],
        )
        .await
        .unwrap();
        listener.task.await.unwrap().unwrap();
        let requests = super::request_pairs(&fake).unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].0, "auth.login_ex");
        let select = if method == "pool.dataset.update" {
            truenas_core::Dataset::SELECT
        } else {
            &["used", "children"]
        };
        assert_eq!(
            requests[1],
            (
                json!("pool.dataset.query"),
                json!([[["id","=",id]],{"select":select,"limit":1}])
            )
        );
    }
}

#[tokio::test]
async fn dataset_confirmation_refusal_sends_nothing_without_a_terminal() {
    for args in [
        &["delete", "tank/media", "-o", "json"][..],
        &[
            "update",
            "tank/media",
            "--comments",
            "replacement",
            "-o",
            "json",
        ],
    ] {
        let fake = super::Fake::default();
        let listener = fake.listen(super::Leaf::Loopback).await.unwrap();
        let output = super::run_tls_command(&listener, "dataset", args, "", |_| {})
            .await
            .unwrap();
        super::assert_text_failure(&output, 2, "requires confirmation").unwrap();
        assert_eq!(fake.received(), [] as [super::Received; 0]);
    }
}

#[tokio::test]
async fn dataset_delete_requires_confirmation_for_literal_asterisks() -> anyhow::Result<()> {
    super::snapshot::assert_literal_requires_confirmation("dataset", "delete", "********").await
}

#[tokio::test]
async fn empty_updates_resolve_settings_first() -> anyhow::Result<()> {
    let fake = super::Fake::default();
    let listener = fake.listen(super::Leaf::Loopback).await?;
    for (area, id) in [
        ("dataset", "tank/media"),
        ("nfs-share", "1"),
        ("smb-share", "1"),
    ] {
        let args = ["update", id, "-o", "json"];
        let out = super::run_tls_command(&listener, area, &args, "", |spec| {
            spec.without_api_key();
        })
        .await?;
        super::assert_text_failure(&out, 1, "no API key configured")?;
    }
    let frames = fake.received();
    anyhow::ensure!(frames.is_empty(), "unexpected frames: {frames:?}");
    Ok(())
}
