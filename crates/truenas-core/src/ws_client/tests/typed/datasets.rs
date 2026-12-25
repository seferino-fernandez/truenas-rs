use super::{json, recorded, verify_preview};
use crate::{Dataset, query::Queryable};
use serde_json::Value;
use std::assert_matches;

#[test]
fn dataset_select_matches_decoder_on_both_releases() {
    // The decoded comment is named for its contents; the wire key is its container.
    super::assert_selected_records::<Dataset>(
        "pool.dataset.query",
        Dataset::SELECT,
        &[("comments", "user_properties")],
    );
}

#[test]
fn datasets_decode_both_recordings_with_unknown_fields() {
    for (release, unset) in [("25.10.8", None), ("27.0.0-RC.1", Some("INHERIT"))] {
        let mut raw = recorded::result(release, "pool.dataset.query").unwrap();
        check_recording(&raw, unset);
        for wire in raw.as_array_mut().unwrap() {
            wire["future"] = json!(true);
            wire["compression"]["future"] = json!(123);
        }
        check_recording(&raw, unset);
    }
}

fn check_recording(raw: &Value, unset: Option<&str>) {
    let rows: Vec<Dataset> = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(rows.len(), 3);
    for (row, wire) in rows.iter().zip(raw.as_array().unwrap()) {
        let out = json!(row);
        assert_eq!(out.as_object().unwrap().len(), 13);
        for name in ["id", "type", "pool", "mountpoint", "encrypted", "locked"] {
            assert_eq!(out[name], wire[name]);
        }
        for name in ["used", "available"] {
            assert!(out[name].is_u64());
            assert_eq!(out[name], wire[name]["parsed"]);
        }
        assert_eq!(json!(row.creation.unwrap()), wire["creation"]["parsed"]);
        assert!(out["creation"].as_str().unwrap().ends_with('Z'));
        check_properties(row, &out, unset);
    }
}

fn check_properties(row: &Dataset, out: &Value, unset: Option<&str>) {
    match row.id.as_deref().unwrap() {
        "tank/rs-test-listed" => {
            assert_eq!(row.comments.as_deref(), Some("inventory-check"));
            assert_eq!(
                out["quota"],
                json!({"value":1_073_741_824,"raw":"1073741824","source":"LOCAL"})
            );
            assert_eq!(
                out["readonly"],
                json!({"value":true,"raw":"on","source":"LOCAL"})
            );
            assert_eq!(
                out["compression"],
                json!({"value":"zstd","raw":"zstd","source":"LOCAL"})
            );
        }
        "tank/rs-test-volume" => {
            assert_eq!(row.kind.as_deref(), Some("VOLUME"));
            assert_eq!(row.comments.as_deref(), unset);
            assert!(out["quota"].is_null() && out["mountpoint"].is_null());
        }
        "tank" => assert!(out["quota"].is_null()),
        other => panic!("unexpected dataset {other}"),
    }
}

#[test]
fn dataset_filters_translate_printed_fields_and_explain_refusals() {
    for (field, path, value) in [
        ("id", "id", json!("tank")),
        ("type", "type", json!("VOLUME")),
        ("pool", "pool", json!("tank")),
        ("used", "used.parsed", json!(1024)),
        ("available", "available.parsed", json!(2048)),
        ("readonly", "readonly.parsed", json!(true)),
        ("encrypted", "encrypted", json!(true)),
        ("locked", "locked", json!(false)),
        ("compression", "compression.parsed", json!("zstd")),
    ] {
        assert_eq!(Dataset::FIELDS.sort(field).unwrap(), path);
        assert_eq!(
            json!(Dataset::FIELDS.filter(field, "=", value.clone()).unwrap()),
            json!([[path, "=", value]])
        );
    }
    assert_eq!(Dataset::FIELDS.sort("creation").unwrap(), "creation.parsed");
    for op in ["=", ">", "<", "^"] {
        let terms = Dataset::FIELDS
            .filter("comments", op, json!("alpha"))
            .unwrap();
        assert_eq!(
            json!(terms),
            json!([["user_properties.comments.parsed", op, "alpha"]])
        );
    }
    assert!(
        Dataset::FIELDS
            .filter("comments", "!=", json!("alpha"))
            .unwrap_err()
            .to_string()
            .contains("TrueNAS would skip every dataset that has no comment")
    );
    for field in ["comments", "quota"] {
        assert!(
            Dataset::FIELDS
                .sort(field)
                .unwrap_err()
                .to_string()
                .contains("nullable")
        );
    }
    for op in ["<", ">"] {
        let terms = Dataset::FIELDS.filter("quota", op, json!(10)).unwrap();
        assert_eq!(
            json!(terms),
            json!([["quota.parsed", "!=", null], ["quota.parsed", op, 10]])
        );
    }
    assert_eq!(
        Dataset::FIELDS.sort("-mountpoint").unwrap(),
        "nulls_last:-mountpoint"
    );
    assert_eq!(
        json!(
            Dataset::FIELDS
                .filter("creation", "<", json!("1970-01-01T00:00:01.5Z"))
                .unwrap()
        ),
        json!([["creation.parsed","<",{"$date":1500}]])
    );
}

#[tokio::test(start_paused = true)]
async fn dataset_create_preview_matches_defaults_and_explicit_fields_on_wire() {
    use crate::{NewDataset, ShareType};
    let name = "tank/rs-test-created";
    for (data, expected) in [
        (NewDataset::new(name), json!({"name":name})),
        (
            NewDataset::new(name)
                .comments("archive")
                .quota(4096)
                .share_type(ShareType::Nfs)
                .create_ancestors(false),
            json!({"name":name,"comments":"archive","quota":4096,"share_type":"NFS","create_ancestors":false}),
        ),
    ] {
        super::check_write("pool.dataset.create", json!([expected]), |client| {
            client.datasets().create(data)
        })
        .await;
    }
}

#[test]
fn dataset_create_decodes_both_recordings_with_extra_fields() {
    for (release, comment, quota) in [
        ("25.10.8", "create-check", Some(1_073_741_824)),
        ("27.0.0-RC.1", "INHERIT", None),
    ] {
        let mut raw = recorded::result(release, "pool.dataset.create").unwrap();
        let row: Dataset = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(row.id.as_deref(), Some("tank/rs-test-created"));
        assert_eq!(row.kind.as_deref(), Some("FILESYSTEM"));
        assert_eq!(row.comments.as_deref(), Some(comment));
        assert_eq!(row.quota.as_ref().and_then(|p| p.value), quota);
        raw["future_field"] = json!([42]);
        assert_eq!(
            json!(serde_json::from_value::<Dataset>(raw).unwrap()),
            json!(row)
        );
    }
}

/// The current row comes from `vm::dataset_create`; counts and writes from `vm::dataset_update_delete`.
#[tokio::test(start_paused = true)]
async fn dataset_preflights_read_only_the_target_and_send_the_previewed_change() {
    use crate::{DeleteDataset, UpdateDataset};
    let id = "tank/rs-test-created";
    let update_query = json!([[["id","=",id]],{"limit":1,"select":Dataset::SELECT}]);
    for recursive in [None, Some(false), Some(true)] {
        let (fake, client) = super::super::setup().await;
        recorded::dataset_changes(&fake, "25.10.8").unwrap();
        fake.answer(
            "pool.dataset.query",
            json!([recorded::result("25.10.8", "pool.dataset.create").unwrap()]),
        );
        let datasets = client.datasets();
        if let Some(recursive) = recursive {
            let tank_effect;
            let (call, params, reads, effects) = if recursive {
                let rows = recorded::result("25.10.8", "pool.dataset.query.unselected").unwrap();
                let root = rows
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["id"] == "tank")
                    .unwrap();
                let used = root["used"]["parsed"].as_u64().unwrap();
                tank_effect = format!("Deleting tank destroys its data ({used} bytes used).");
                fake.answer(
                    "pool.dataset.query",
                    json!([{"used":root.get("used").unwrap(), "children":root.get("children").unwrap()}]),
                );
                (
                    datasets.delete(DeleteDataset::new("tank").recursive(true)),
                    json!(["tank",{"recursive":true}]),
                    vec![
                        (
                            "pool.dataset.query",
                            json!([[["id","=","tank"]],{"limit":1,"select":["used","children"]}]),
                        ),
                        (
                            "pool.snapshot.query",
                            json!([[["OR",[["dataset","=","tank"],["dataset","^","tank/"]]]],{"count":true,"extra":{"properties":["creation","used"]}}]),
                        ),
                    ],
                    vec![
                        tank_effect.as_str(),
                        "Recursive deletion destroys 2 descendant datasets and 2 snapshots.",
                    ],
                )
            } else {
                (
                    datasets.delete(id),
                    json!([id]),
                    vec![(
                        "pool.dataset.query",
                        json!([[["id","=",id]],{"limit":1,"select":["used","children"]}]),
                    )],
                    vec!["Deleting tank/rs-test-created destroys its data (98304 bytes used)."],
                )
            };
            verify_preview(
                &fake,
                call,
                ("pool.dataset.delete", params),
                &reads,
                &effects,
            )
            .await;
        } else {
            let call = datasets.update(
                UpdateDataset::new(id)
                    .comments("replacement")
                    .quota(Some(0))
                    .readonly(true),
            );
            verify_preview(&fake, call, ("pool.dataset.update",
                json!([id,{"comments":"replacement","quota":0,"readonly":"ON"}])), &[("pool.dataset.query",update_query.clone())],
                &[r#"The comment is "create-check" and will be replaced with "replacement"."#,
                "The quota is 1073741824 bytes and will become 0 bytes, below the 98304 bytes in use.",
                "Read-only is OFF and will be set to ON, preventing writes."]).await;
        }
    }
}

/// `vm::dataset_update_delete` checks the exact scratch id is absent after deletion.
#[tokio::test(start_paused = true)]
async fn missing_dataset_refuses_update_and_delete_previews() {
    let (fake, client) = super::super::setup().await;
    fake.answer("pool.dataset.query", json!([]));
    let datasets = client.datasets();
    let id = "tank/rs-test-change";
    for call in [
        datasets.delete(id).raw(),
        datasets
            .update(crate::UpdateDataset::new(id).comments("change-check"))
            .raw(),
    ] {
        assert_matches!(call.preview().await.map(drop),
            Err(crate::Error::NotFound { resource: crate::Resource::Dataset, id: crate::ResourceId::Name(missing) }) if missing == id
        );
        assert_eq!(
            super::request_params(&fake, call.method()),
            [] as [Value; 0]
        );
    }
    assert_eq!(
        super::request_params(&fake, "pool.dataset.query"),
        [
            json!([[["id","=",id]],{"limit":1,"select":["used","children"]}]),
            json!([[["id","=",id]],{"limit":1,"select":Dataset::SELECT}])
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn dataset_changes_decode_both_recordings_and_keep_unknown_fields_compatible() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let (fake, client) = super::super::setup().await;
        recorded::dataset_changes(&fake, release).unwrap();
        let datasets = client.datasets();
        let mut wire = recorded::result(release, "pool.dataset.update").unwrap();
        let row: Dataset = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(row.id.as_deref(), Some("tank/rs-test-change"));
        assert_eq!(row.comments.as_deref(), Some("change-check"));
        assert_eq!(
            row.quota.as_ref().and_then(|p| p.value),
            Some(1_073_741_824)
        );
        assert_eq!(row.readonly.as_ref().and_then(|p| p.value), Some(true));
        wire["future"] = json!({"extra":42});
        fake.answer("pool.dataset.update", wire);
        let call = datasets
            .update(crate::UpdateDataset::new("tank/rs-test-change").comments("change-check"));
        assert_eq!(
            call.params().unwrap(),
            &json!(["tank/rs-test-change", {"comments":"change-check"}])
        );
        assert_eq!(json!(call.send().await.unwrap()), json!(row));
        datasets.delete("tank/rs-test-change").send().await.unwrap();
    }
}

/// The pinned `pool.dataset.delete` result allows null.
#[tokio::test(start_paused = true)]
async fn dataset_delete_accepts_null_and_raw_preserves_the_wire_result() {
    let (fake, client) = super::super::setup().await;
    let datasets = client.datasets();
    fake.answer("pool.dataset.delete", Value::Null);
    datasets.delete("tank/old").send().await.unwrap();
    fake.answer(
        "pool.dataset.delete",
        recorded::result("25.10.8", "pool.dataset.delete").unwrap(),
    );
    assert_eq!(
        datasets.delete("tank/old").raw().send().await.unwrap(),
        json!(true)
    );
}
