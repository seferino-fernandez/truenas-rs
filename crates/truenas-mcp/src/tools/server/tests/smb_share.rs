use super::share::{
    check_form_binding, check_policies, check_service_notes, invoke_err, invoke_ok,
};
use super::{Harness, Value, confirmation, error_kind, json};
use truenas_fake::recorded;

#[tokio::test]
async fn smb_tools_confirm_each_change_for_each_policy_and_client() {
    let share = "Share \"rs-test-smb-share\" serves \"/mnt/tank/rs-test-smb-share\".";
    check_policies(share, "sharing.smb.query", recorded::smb_shares, ("name","rs-test-smb-share"), [
        (
            "truenas_update_smb_share",
            "sharing.smb.update",
            json!({"id":1,"enabled":false}),
            json!([1,{"enabled":false}]),
            "Enabled is true. The share will be disabled.",
        ),
        (
            "truenas_delete_smb_share",
            "sharing.smb.delete",
            json!({"id":1}),
            json!([1]),
            "Deleting this share removes client access through it. The data under its path is preserved.",
        ),
    ]).await;
}

#[tokio::test]
async fn smb_confirmations_bind_both_tool_and_numeric_target() {
    check_form_binding(
        "truenas_update_smb_share",
        "truenas_delete_smb_share",
        "sharing.smb.update",
        "sharing.smb.delete",
        recorded::smb_shares,
    )
    .await;
}

#[tokio::test]
async fn smb_tools_check_access_and_change_arguments_before_connecting() {
    confirmation::assert_gated(
        ["truenas_update_smb_share", "truenas_delete_smb_share"],
        json!(1),
    )
    .await;
    let h = Harness::new(false).await;
    assert_eq!(
        error_kind(&invoke_err(&h, "truenas_update_smb_share", json!({"id":1})).await),
        "no_changes"
    );
    for args in [
        json!({"id":1,"readonly":null}),
        json!({"id":1,"enabled":true,"yes":true}),
    ] {
        assert_eq!(
            error_kind(&invoke_err(&h, "truenas_update_smb_share", args).await),
            "usage"
        );
    }
    assert_eq!(h.fake.received(), [] as [truenas_fake::Received; 0]);
}

#[tokio::test]
async fn smb_list_filters_readonly_and_create_reports_the_service_state() {
    let h = Harness::new(false).await;
    recorded::smb_shares(&h.fake, "25.10.8").unwrap();
    for sort in ["readonly", "-readonly"] {
        assert_eq!(
            error_kind(&invoke_err(&h, "truenas_list_smb_shares", json!({"sort":sort})).await),
            "usage"
        );
    }
    let list = invoke_ok(
        &h,
        "truenas_list_smb_shares",
        json!({"filter":[{"field":"readonly","op":"=","value":false}],"sort":"-name"}),
    )
    .await;
    assert_eq!(list["items"][0]["name"], "rs-test-smb-share");
    assert_eq!(
        h.requests("sharing.smb.query"),
        [
            json!([[["readonly","=",false]],{"order_by":["-name"],"limit":51,"offset":0,"select":truenas_core::SmbShare::SELECT}])
        ]
    );
    let args = json!({"name":"rs-test-smb-share","path":"/mnt/tank/rs-test-smb-share","readonly":false,"comment":""});
    let done = invoke_ok(&h, "truenas_create_smb_share", args.clone()).await;
    assert_eq!(done["status"], "done");
    assert_eq!(done["result"], list["items"][0]);
    assert_eq!(
        done["notes"],
        json!([
            "created rs-test-smb-share",
            "The SMB service (`cifs`) is not running, so this share cannot be reached yet. Start it with `truenas_start_service`."
        ])
    );
    assert_eq!(h.requests("sharing.smb.create"), [json!([args])]);
    assert_eq!(
        h.requests("service.query"),
        [json!([[["service","=","cifs"]],{"limit":1,"select":truenas_core::Service::SELECT}])]
    );
    assert_eq!(h.requests("service.start"), [] as [Value; 0]);
}

/// Test fault: absent state or no service row after a successful create.
/// The known creation outcome is kept when a service read is inconclusive.
#[tokio::test]
async fn smb_create_distinguishes_running_unknown_and_failed_service_reads() {
    check_service_notes(
        ("SMB", "cifs"),
        "truenas_create_smb_share",
        json!({"name":"rs-test-smb-share","path":"/mnt/tank/rs-test-smb-share"}),
        recorded::smb_shares,
        "created rs-test-smb-share",
    )
    .await;
}
