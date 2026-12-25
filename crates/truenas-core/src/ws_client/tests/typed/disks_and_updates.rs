use super::{Fake, builder, json, memory, recorded};
use crate::{Disk, UpdateCode, UpdateStatus, query::Queryable};
use serde_json::Value;

#[tokio::test(start_paused = true)]
async fn every_disk_query_ending_requests_pools() {
    let fake = Fake::default();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let disks = client.disks();
    let method = "disk.query";
    fake.answer(method, recorded::result("25.10.8", method).unwrap());
    assert_eq!(disks.query().all().await.unwrap().len(), 3);
    assert!(disks.query().offset(1).first().await.unwrap().is_some());
    fake.answer(method, json!(2));
    let count = disks
        .query()
        .filter(crate::query::Filter::eq("pool", "tank"))
        .offset(1)
        .limit(1)
        .order_by("name")
        .count()
        .await
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        super::request_params(&fake, method),
        [
            json!([[],{"extra":{"pools":true}}]),
            json!([[],{"extra":{"pools":true},"limit":1,"offset":1}]),
            json!([[["pool","=","tank"]],{"extra":{"pools":true},"count":true}]),
        ]
    );
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn disk_type_sorts_send_order_by_and_request_pools() {
    let fake = Fake::default();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let method = "disk.query";
    fake.answer(method, recorded::result("25.10.8", method).unwrap());
    for key in ["type", "-type"] {
        client
            .disks()
            .query()
            .try_sort(key)
            .unwrap()
            .all()
            .await
            .unwrap();
    }
    assert_eq!(
        super::request_params(&fake, method),
        [
            json!([[],{"order_by":["type"],"extra":{"pools":true}}]),
            json!([[],{"order_by":["-type"],"extra":{"pools":true}}]),
        ]
    );
    client.close().await;
}

#[test]
fn disk_field_map_guards_nullable_comparisons_and_refuses_unsupported_sorts() {
    for (name, value) in [
        ("size", json!(8)),
        ("type", json!("HDD")),
        ("pool", json!("tank")),
        ("model", json!("A")),
    ] {
        for op in ["<", ">"] {
            assert_eq!(
                json!(Disk::FIELDS.filter(name, op, value.clone()).unwrap()),
                json!([[name, "!=", null], [name, op, value]])
            );
        }
    }
    for name in ["name", "serial", "identifier", "type"] {
        let key = format!("-{name}");
        assert_eq!(Disk::FIELDS.sort(&key).unwrap(), key);
    }
    for name in ["size", "model"] {
        for key in [name.to_owned(), format!("-{name}")] {
            let sent = Disk::FIELDS.sort(&key).unwrap();
            assert_eq!(sent, format!("nulls_last:{key}"));
        }
    }
    assert!(
        Disk::FIELDS
            .sort("pool")
            .unwrap_err()
            .to_string()
            .contains("TrueNAS refuses")
    );
}

#[test]
fn disks_and_updates_decode_both_recordings_and_ignore_unknown_fields() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let mut disks = recorded::result(release, "disk.query").unwrap();
        let mut status = recorded::result(release, "update.status").unwrap();
        for _ in 0..2 {
            let rows: Vec<Disk> = serde_json::from_value(disks.clone()).unwrap();
            assert_eq!(rows.len(), 3);
            let data = rows
                .iter()
                .find(|row| row.name.as_deref() == Some("vdb"))
                .unwrap();
            assert_eq!(
                json!(data),
                json!({"name":"vdb","type":"HDD","size":8_589_934_592_u64,"pool":"tank","model":null,"serial":"TNRSDATA1","identifier":"{serial}TNRSDATA1"})
            );
            let update: UpdateStatus = serde_json::from_value(status.clone()).unwrap();
            assert_eq!(update.code, UpdateCode::Normal);
            assert_eq!(json!(update), json!({"code":"NORMAL","new_version":null}));
            for row in disks.as_array_mut().unwrap() {
                row["future_field"] = json!(42);
            }
            status["future_field"] = json!(true);
            status["status"]["nested_future_field"] = json!(true);
        }
    }
}

/// The baseline comes from the two recorded `update.status.json` fixtures.
/// Test fault: a response carries a future update code.
#[test]
fn update_status_extracts_the_version_and_preserves_future_codes() {
    let version = json!({"new_version":{"version":"27.1"}});
    for (code, status, expected) in [
        ("NORMAL", version.clone(), Some("27.1")),
        ("ERROR", version, None),
        ("NORMAL", Value::Null, None),
        ("FUTURE", Value::Null, None),
    ] {
        let result: UpdateStatus =
            serde_json::from_value(json!({"code":code,"status":status})).unwrap();
        assert_eq!(result.new_version.as_deref(), expected);
        if code == "FUTURE" {
            assert_eq!(result.code, UpdateCode::Other("FUTURE".into()));
        }
        assert_eq!(result.code.as_str(), code);
    }
}
