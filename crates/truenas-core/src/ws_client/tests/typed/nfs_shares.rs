use super::*;
use crate::{NewNfsShare, NfsShare, NfsShareId, UpdateNfsShare};
use std::assert_matches;

#[test]
fn nfs_share_select_matches_decoder_on_both_releases() {
    assert_selected_records::<NfsShare>("sharing.nfs.query", NfsShare::SELECT, &[]);
}

#[tokio::test(start_paused = true)]
async fn nfs_create_preserves_omissions_and_explicit_empty_lists() {
    check_write(
        "sharing.nfs.create",
        json!([{"path":"/mnt/tank/media"}]),
        |c| c.nfs_shares().create(NewNfsShare::new("/mnt/tank/media")),
    )
    .await;
    let data = NewNfsShare::new("/mnt/tank/media")
        .hosts(vec![])
        .networks(vec!["192.0.2.0/24".into()])
        .ro(false)
        .comment("");
    check_write(
        "sharing.nfs.create",
        json!([{"path":"/mnt/tank/media","hosts":[],"networks":["192.0.2.0/24"],"ro":false,"comment":""}]),
        |client| client.nfs_shares().create(data),
    ).await;
}

#[tokio::test(start_paused = true)]
async fn nfs_previews_read_the_target_and_send_exactly_the_reviewed_call() {
    let target = r#"Share 1 serves "/mnt/tank/rs-test-nfs-share". Networks: ["192.0.2.0/24"]. Hosts: ["198.51.100.7"]."#;
    for update in [true, false] {
        let (fake, client) = super::super::setup().await;
        recorded::nfs_shares(&fake, "25.10.8").unwrap();
        let shares = client.nfs_shares();
        let reads = [(
            "sharing.nfs.query",
            json!([[["id","=",1]],{"limit":1,"select":NfsShare::SELECT}]),
        )];
        if update {
            verify_preview(
                &fake,
                shares.update(
                    UpdateNfsShare::new(NfsShareId::from(1))
                        .enabled(false)
                        .ro(true)
                        .comment("new"),
                ),
                (
                    "sharing.nfs.update",
                    json!([1,{"enabled":false,"ro":true,"comment":"new"}]),
                ),
                &reads,
                &[
                    target,
                    "Enabled is true. The share will be disabled.",
                    "Ro is false. The share will be made read-only.",
                    r#"The comment will change from "scratch NFS share" to "new"."#,
                ],
            )
            .await;
        } else {
            verify_preview(
                &fake,
                shares.delete(NfsShareId::from(1)),
                ("sharing.nfs.delete", json!([1])),
                &reads,
                &[target, "Deleting this share removes client access through it. The data under its path is preserved."],
            ).await;
        }
    }
}

/// Source: `vm::nfs_share_lifecycle` queries the scratch path after deleting its share.
#[tokio::test(start_paused = true)]
async fn missing_nfs_share_prevents_update_and_delete_previews() {
    let (fake, client) = super::super::setup().await;
    fake.answer("sharing.nfs.query", json!([]));
    let shares = client.nfs_shares();
    for call in [
        shares
            .update(UpdateNfsShare::new(NfsShareId::from(17)).ro(false))
            .raw(),
        shares.delete(NfsShareId::from(17)).raw(),
    ] {
        assert_matches!(call.preview().await.map(drop),
            Err(crate::Error::NotFound { resource: crate::Resource::NfsShare, id: crate::ResourceId::Number(missing) }) if missing == 17
        );
    }
    let log = request_log(&fake);
    assert_eq!(log.len(), 3);
    for read in &log[1..] {
        assert_eq!(read["method"], "sharing.nfs.query");
        assert_eq!(
            read["params"],
            json!([[["id","=",17]],{"limit":1,"select":NfsShare::SELECT}])
        );
    }
}

#[tokio::test(start_paused = true)]
async fn nfs_recordings_decode_on_both_releases() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let (fake, client) = super::super::setup().await;
        recorded::nfs_shares(&fake, release).unwrap();
        for (method, enabled, ro, comment) in [
            ("sharing.nfs.query", true, false, "scratch NFS share"),
            ("sharing.nfs.create", true, false, "scratch NFS share"),
            ("sharing.nfs.update", false, true, "updated NFS share"),
        ] {
            let raw = recorded::result(release, method).unwrap();
            let row = if method == "sharing.nfs.query" {
                raw[0].clone()
            } else {
                raw
            };
            let mut future = row.clone();
            future["future_field"] = json!(42);
            for value in [row, future] {
                let decoded: NfsShare = serde_json::from_value(value).unwrap();
                assert_eq!(
                    json!(decoded),
                    json!({"id":1,"path":"/mnt/tank/rs-test-nfs-share","enabled":enabled,"ro":ro,"networks":["192.0.2.0/24"],"hosts":["198.51.100.7"],"comment":comment})
                );
            }
        }
        client
            .nfs_shares()
            .delete(NfsShareId::from(1))
            .send()
            .await
            .unwrap();
    }
}

/// Test fault: omit an identity field from the recorded query and change results.
/// A query row can be partial. A changed share must identify its path and id.
#[tokio::test(start_paused = true)]
async fn nfs_changes_require_identity_and_send_only_requested_fields() {
    let (fake, client) = super::super::setup().await;
    let shares = client.nfs_shares();
    let recorded = recorded::result("25.10.8", "sharing.nfs.create").unwrap();
    for field in ["id", "path"] {
        let mut partial = recorded.clone();
        partial.as_object_mut().unwrap().remove(field).unwrap();
        fake.answer("sharing.nfs.query", json!([partial]));
        assert_eq!(
            json!(shares.query().first().await.unwrap().unwrap())[field],
            serde_json::Value::Null
        );
        for (method, call) in [
            (
                "sharing.nfs.create",
                shares.create(NewNfsShare::new("/mnt/tank/media")),
            ),
            (
                "sharing.nfs.update",
                shares.update(UpdateNfsShare::new(NfsShareId::from(1)).ro(true)),
            ),
        ] {
            fake.answer(method, partial.clone());
            assert_matches!(
                call.send().await,
                Err(crate::Error::UnexpectedResponse { method: Some(named), field: Some(absent) })
                    if named == method && absent == field
            );
        }
    }
    assert_eq!(
        request_params(&fake, "sharing.nfs.update"),
        [json!([1, {"ro":true}]), json!([1, {"ro":true}])]
    );
}
