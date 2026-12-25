use super::{Fake, builder, check_write, json, memory, recorded, request_params};
use crate::{NewSnapshot, Snapshot, query::Filter};
use std::assert_matches;

#[test]
fn snapshot_select_matches_decoder_on_both_releases() {
    // Creation time and space used are decoded from the properties container.
    super::assert_selected_records::<Snapshot>(
        "pool.snapshot.query",
        Snapshot::SELECT,
        &[("creation", "properties"), ("used", "properties")],
    );
}

/// Window replies use the two rows from the live `snapshot_lifecycle` case.
#[tokio::test(start_paused = true)]
async fn snapshot_queries_keep_boot_filter_and_properties_at_every_ending() {
    let fake = Fake::default();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let method = "pool.snapshot.query";
    let query = || {
        client
            .snapshots()
            .query()
            .filter(Filter::eq("dataset", "tank/rs-test-snapshots"))
    };
    let rows = recorded::result("25.10.8", method).unwrap();
    fake.answer(method, rows.clone());
    assert_eq!(query().all().await.unwrap().len(), 2);
    fake.answer(method, json!([rows[0]]));
    assert_eq!(
        query().first().await.unwrap().unwrap().id.as_deref(),
        Some("tank/rs-test-snapshots@early")
    );
    fake.answer(method, json!(2));
    assert_eq!(query().limit(1).offset(3).count().await.unwrap(), 2);
    let filters = json!([
        ["pool", "!=", "boot-pool"],
        ["dataset", "=", "tank/rs-test-snapshots"]
    ]);
    let extra = json!({"properties":["creation","used"]});
    assert_eq!(
        request_params(&fake, method),
        [
            json!([filters, {"extra":extra,"select":Snapshot::SELECT}]),
            json!([filters, {"extra":extra,"select":Snapshot::SELECT,"limit":1}]),
            json!([filters, {"extra":extra,"count":true}]),
        ]
    );
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn snapshot_preview_matches_the_single_create() {
    check_write(
        "pool.snapshot.create",
        json!([{"dataset":"tank/media","name":"nightly"}]),
        |c| {
            c.snapshots()
                .create(NewSnapshot::new("tank/media", "nightly"))
        },
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn snapshot_create_reads_back_a_boot_pool_snapshot() {
    let (fake, client) = super::super::setup().await;
    let id = "boot-pool/ROOT@t";
    let create = "pool.snapshot.create";
    let query = "pool.snapshot.query";
    // Keep the recorded create and query properties and relabel the snapshot.
    let mut created = recorded::result("25.10.8", create).unwrap();
    let mut rows = recorded::result("25.10.8", query).unwrap();
    for row in [&mut created, &mut rows[0]] {
        row["id"] = json!(id);
        row["name"] = json!(id);
        row["dataset"] = json!("boot-pool/ROOT");
        row["pool"] = json!("boot-pool");
        row["snapshot_name"] = json!("t");
    }
    fake.answer(create, created);
    fake.answer(query, json!([rows[0]]));

    client
        .snapshots()
        .create(NewSnapshot::new("boot-pool/ROOT", "t"))
        .send()
        .await
        .unwrap();
    let snapshot = client.snapshots().get(id).await.unwrap();
    assert_eq!(snapshot.id.as_deref(), Some(id));
    assert_eq!(snapshot.pool.as_deref(), Some("boot-pool"));
    assert_eq!(snapshot.used, Some(65_536));
    assert_eq!(
        request_params(&fake, create),
        [json!([{"dataset":"boot-pool/ROOT","name":"t"}])]
    );
    assert_eq!(
        request_params(&fake, query),
        [
            json!([[["id","=","boot-pool/ROOT@t"]],{"extra":{"properties":["creation","used"]},"limit":1,"select":Snapshot::SELECT}])
        ]
    );
    fake.answer(query, json!([]));
    assert_matches!(
        client.snapshots().get(id).await,
        Err(crate::Error::NotFound { resource: crate::Resource::Snapshot, id: crate::ResourceId::Name(missing) }) if missing == id
    );
}

#[test]
fn snapshot_recordings_decode_with_unknown_fields() {
    // Each release has two query rows in recorded order, followed by its create reply.
    for (release, expected) in [
        (
            "25.10.8",
            [
                (
                    "tank/rs-test-snapshots@early",
                    "early",
                    Some(65_536),
                    "2026-11-30T19:38:57Z",
                ),
                (
                    "tank/rs-test-snapshots@late",
                    "late",
                    Some(0),
                    "2026-11-30T19:38:58Z",
                ),
                (
                    "tank/rs-test-snapshots@early",
                    "early",
                    Some(0),
                    "2026-11-30T19:38:57Z",
                ),
            ],
        ),
        (
            "27.0.0-RC.1",
            [
                (
                    "tank/rs-test-snapshots@early",
                    "early",
                    Some(81_920),
                    "2026-11-30T19:39:15Z",
                ),
                (
                    "tank/rs-test-snapshots@late",
                    "late",
                    Some(0),
                    "2026-11-30T19:39:16Z",
                ),
                (
                    "tank/rs-test-snapshots@early",
                    "early",
                    None,
                    "2026-11-30T19:39:15Z",
                ),
            ],
        ),
    ] {
        let list = recorded::result(release, "pool.snapshot.query").unwrap();
        let rows = list.as_array().unwrap();
        assert_eq!(rows.len(), 2, "{release}");
        let created = recorded::result(release, "pool.snapshot.create").unwrap();
        for (wire, (id, name, used, creation)) in rows.iter().chain([&created]).zip(expected) {
            let check = |row: Snapshot| {
                assert_eq!(row.id.as_deref(), Some(id), "{release}");
                assert_eq!(row.dataset.as_deref(), Some("tank/rs-test-snapshots"));
                assert_eq!(row.pool.as_deref(), Some("tank"));
                assert_eq!(row.snapshot_name.as_deref(), Some(name), "{release} {id}");
                assert_eq!(row.used, used, "{release} {id}");
                assert_eq!(
                    row.creation.unwrap().rfc3339().unwrap(),
                    creation,
                    "{release} {id}"
                );
            };
            check(serde_json::from_value(wire.clone()).unwrap());
            let mut extended = wire.clone();
            extended["future_field"] = json!(true);
            check(serde_json::from_value(extended).unwrap());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn snapshot_previews_read_only_the_target_and_dataset_then_send_the_exact_change() {
    use crate::MethodClass;
    let extra = json!({"properties":["creation","used"]});
    for (release, time, used) in [
        ("25.10.8", "2026-11-30T19:38:57Z", 65536),
        ("27.0.0-RC.1", "2026-11-30T19:39:15Z", 81920),
    ] {
        for (method, id) in [
            ("pool.snapshot.delete", "tank/rs-test-snapshots@early"),
            ("pool.snapshot.rollback", "tank/rs-test-snapshots@late"),
        ] {
            let fake = Fake::default();
            recorded::snapshot_changes(&fake, release).unwrap();
            let client = memory(builder("https://nas"), &fake).await.unwrap();
            let (call, effects) = if method == "pool.snapshot.delete" {
                (
                    client.snapshots().delete(id),
                    vec![
                        format!("This snapshot was created at {time}."),
                        format!("It uses {used} bytes."),
                        "This snapshot will be destroyed and cannot be brought back.".into(),
                    ],
                )
            } else {
                (
                    client.snapshots().rollback(id),
                    vec![
                        "Everything written to the dataset since this snapshot will be lost."
                            .into(),
                        "Newer snapshots on this dataset: 0.".into(),
                    ],
                )
            };
            let preview = call.preview().await.unwrap();
            assert_eq!(preview.class, MethodClass::Destructive);
            assert_eq!(preview.method, method);
            assert_eq!(preview.params, json!([id]));
            assert_eq!(preview.at_stake, effects);
            let reads = super::request_log(&fake);
            let mut expected = vec![json!([[["id","=",id]],{"extra":extra,"limit":1}])];
            if method == "pool.snapshot.rollback" {
                expected.push(json!([[["dataset","=","tank/rs-test-snapshots"]],{"extra":extra}]));
            }
            assert_eq!(reads[0]["method"], "auth.login_ex");
            assert_eq!(reads.len(), 1 + expected.len());
            assert_eq!(request_params(&fake, "pool.snapshot.query"), expected);
            call.send().await.unwrap();
            let log = super::request_log(&fake);
            assert_eq!(log[..reads.len()], reads);
            let writes: Vec<_> = log[1..]
                .iter()
                .filter(|r| MethodClass::of(r["method"].as_str().unwrap()) != MethodClass::Read)
                .collect();
            assert_eq!(writes.len(), 1);
            assert_eq!(log.len(), reads.len() + 1);
            assert_eq!(writes[0]["method"], method);
            assert_eq!(writes[0]["params"], preview.params);
        }
    }
}

/// Source: `vm::snapshot_delete_rollback` queries a snapshot after deleting it.
#[tokio::test(start_paused = true)]
async fn absent_snapshot_fails_both_previews_without_sending() {
    let (fake, client) = super::super::setup().await;
    fake.answer("pool.snapshot.query", json!([]));
    let snapshots = client.snapshots();
    for call in [
        snapshots.delete("tank/missing@a"),
        snapshots.rollback("tank/missing@a"),
    ] {
        assert_matches!(call.preview().await.map(drop),
            Err(crate::Error::NotFound { resource: crate::Resource::Snapshot, id: crate::ResourceId::Name(missing) }) if missing == "tank/missing@a"
        );
    }
    assert!(
        super::request_log(&fake)
            .iter()
            .all(|r| r["method"] == "auth.login_ex" || r["method"] == "pool.snapshot.query")
    );
}

#[tokio::test(start_paused = true)]
async fn rollback_to_an_older_snapshot_warns_that_the_server_will_refuse() {
    let (fake, client) = super::super::setup().await;
    recorded::snapshot_changes(&fake, "27.0.0-RC.1").unwrap();
    let preview = client
        .snapshots()
        .rollback("tank/rs-test-snapshots@early")
        .preview()
        .await
        .unwrap();
    assert_eq!(
        preview.at_stake,
        [
            "Everything written to the dataset since this snapshot will be lost.",
            "Newer snapshots on this dataset: 1.",
            "TrueNAS refuses rollback while newer snapshots exist. This call does not request their destruction."
        ]
    );
    assert_eq!(
        request_params(&fake, "pool.snapshot.rollback"),
        [] as [serde_json::Value; 0]
    );
}
