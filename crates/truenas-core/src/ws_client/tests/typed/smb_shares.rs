use super::*;
use crate::{NewSmbShare, SmbShare, SmbShareId, UpdateSmbShare};
use std::assert_matches;

#[test]
fn smb_share_select_matches_decoder_on_both_releases() {
    assert_selected_records::<SmbShare>("sharing.smb.query", SmbShare::SELECT, &[]);
}

#[tokio::test(start_paused = true)]
async fn smb_share_creates_send_only_the_supplied_fields() {
    let new = || NewSmbShare::new("media", "/mnt/tank/media");
    check_write(
        "sharing.smb.create",
        json!([{"name":"media","path":"/mnt/tank/media"}]),
        |c| c.smb_shares().create(new()),
    )
    .await;
    check_write(
        "sharing.smb.create",
        json!([{"name":"media","path":"/mnt/tank/media","readonly":false,"comment":""}]),
        |c| c.smb_shares().create(new().readonly(false).comment("")),
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn smb_share_preview_reads_one_id_and_sends_the_reviewed_change() {
    for update in [true, false] {
        let fake = Fake::default();
        recorded::smb_shares(&fake, "25.10.8").unwrap();
        let client = memory(builder("https://nas"), &fake).await.unwrap();
        let reads = [(
            "sharing.smb.query",
            json!([[["id","=",1]],{"limit":1,"select":SmbShare::SELECT}]),
        )];
        let target = "Share \"rs-test-smb-share\" serves \"/mnt/tank/rs-test-smb-share\".";
        if update {
            let call = client.smb_shares().update(
                UpdateSmbShare::new(SmbShareId::from(1))
                    .enabled(false)
                    .readonly(true)
                    .comment("replace"),
            );
            let row = verify_preview(
                &fake,
                call,
                (
                    "sharing.smb.update",
                    json!([1,{"enabled":false,"readonly":true,"comment":"replace"}]),
                ),
                &reads,
                &[
                    target,
                    "Enabled is true. The share will be disabled.",
                    "Readonly is false. The share will be made read-only.",
                    "The comment will change from \"\" to \"replace\".",
                ],
            )
            .await;
            assert_eq!(row.enabled, Some(false));
        } else {
            verify_preview(&fake,client.smb_shares().delete(SmbShareId::from(1)),("sharing.smb.delete",json!([1])),&reads,&[target,"Deleting this share removes client access through it. The data under its path is preserved."]).await;
        }
    }
}

/// Source: `vm::smb_share_lifecycle` filters for the share after deleting it.
#[tokio::test(start_paused = true)]
async fn missing_share_prevents_both_previews() {
    let (fake, client) = super::super::setup().await;
    fake.answer("sharing.smb.query", json!([]));
    for call in [
        client
            .smb_shares()
            .update(UpdateSmbShare::new(SmbShareId::from(42)).enabled(true))
            .raw(),
        client.smb_shares().delete(SmbShareId::from(42)).raw(),
    ] {
        assert_matches!(call.preview().await.map(drop),
            Err(crate::Error::NotFound { resource: crate::Resource::SmbShare, id: crate::ResourceId::Number(missing) }) if missing == 42
        );
    }
    let log = request_log(&fake);
    assert_eq!(log.len(), 3);
    for read in &log[1..] {
        assert_eq!(read["method"], "sharing.smb.query");
        assert_eq!(
            read["params"],
            json!([[["id","=",42]],{"limit":1,"select":SmbShare::SELECT}])
        );
    }
}

#[tokio::test(start_paused = true)]
async fn smb_recordings_decode_across_releases_and_ignore_extra_keys() {
    for (release, id) in [("25.10.8", 1), ("27.0.0-RC.1", 1)] {
        let (fake, client) = super::super::setup().await;
        recorded::smb_shares(&fake, release).unwrap();
        for (method, changed) in [
            ("sharing.smb.query", false),
            ("sharing.smb.create", false),
            ("sharing.smb.update", true),
        ] {
            let raw = recorded::result(release, method).unwrap();
            let row = if method == "sharing.smb.query" {
                assert_eq!(raw.as_array().unwrap().len(), 1);
                raw[0].clone()
            } else {
                raw
            };
            let mut extended = row.clone();
            extended["future_field"] = json!(42);
            for wire in [row, extended] {
                let decoded: SmbShare = serde_json::from_value(wire).unwrap();
                assert_eq!(
                    serde_json::to_value(decoded).unwrap(),
                    json!({"id":id,"name":"rs-test-smb-share","path":"/mnt/tank/rs-test-smb-share","enabled":!changed,"readonly":changed,"comment":if changed {"updated scratch share"} else {""}})
                );
            }
        }
        client
            .smb_shares()
            .delete(SmbShareId::from(id))
            .send()
            .await
            .unwrap();
    }
}

/// Test fault: remove identity fields from the recorded query and write replies.
/// A list can show a partial row, but a change must identify the share it affected.
#[tokio::test(start_paused = true)]
async fn smb_query_accepts_partial_rows_but_changes_require_identity() {
    let (fake, client) = super::super::setup().await;
    let shares = client.smb_shares();
    let recorded = recorded::result("25.10.8", "sharing.smb.create").unwrap();
    for field in ["id", "name", "path"] {
        let mut row = recorded.clone();
        row.as_object_mut().unwrap().remove(field).unwrap();
        fake.answer("sharing.smb.query", json!([&row]));
        let listed = shares.query().first().await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(listed).unwrap()[field],
            serde_json::Value::Null
        );
        fake.answer("sharing.smb.create", row.clone());
        fake.answer("sharing.smb.update", row);
        for call in [
            shares.create(NewSmbShare::new("media", "/mnt/tank/media")),
            shares.update(UpdateSmbShare::new(SmbShareId::from(1)).enabled(true)),
        ] {
            assert_matches!(
                call.send().await,
                Err(crate::Error::UnexpectedResponse { field: Some(absent), .. }) if absent == field
            );
        }
    }
}
