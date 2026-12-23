use super::{
    Harness, confirmation, error_kind, json,
    share::{check_form_binding, check_policies, invoke_err, invoke_ok},
};
use truenas_fake::recorded;

#[tokio::test]
async fn nfs_tools_confirm_for_each_policy_and_client() {
    let share = r#"Share 1 serves "/mnt/tank/rs-test-nfs-share". Networks: ["192.0.2.0/24"]. Hosts: ["198.51.100.7"]."#;
    let cases = [
        (
            "truenas_update_nfs_share",
            "sharing.nfs.update",
            json!({"id":1,"enabled":false}),
            json!([1,{"enabled":false}]),
            "Enabled is true. The share will be disabled.",
        ),
        (
            "truenas_delete_nfs_share",
            "sharing.nfs.delete",
            json!({"id":1}),
            json!([1]),
            "Deleting this share removes client access through it. The data under its path is preserved.",
        ),
    ];
    check_policies(
        share,
        "sharing.nfs.query",
        recorded::nfs_shares,
        ("path", "/mnt/tank/rs-test-nfs-share"),
        cases,
    )
    .await;
}

#[tokio::test]
async fn nfs_confirmations_bind_tool_and_target() {
    check_form_binding(
        "truenas_update_nfs_share",
        "truenas_delete_nfs_share",
        "sharing.nfs.update",
        "sharing.nfs.delete",
        recorded::nfs_shares,
    )
    .await;
}

#[tokio::test]
async fn nfs_tools_send_supplied_arguments_and_report_service_state() {
    let h = Harness::new(false).await;
    recorded::nfs_shares(&h.fake, "25.10.8").unwrap();
    let create = json!({"path":"/mnt/tank/test","networks":["10.0.0.0/24","192.0.2.0/24"],"hosts":[],"ro":false,"comment":""});
    let done = invoke_ok(&h, "truenas_create_nfs_share", create.clone()).await;
    assert_eq!(done["status"], "done");
    assert_eq!(
        done["notes"],
        json!([
            "created /mnt/tank/rs-test-nfs-share",
            "The NFS service (`nfs`) is not running, so this share cannot be reached yet. Start it with `truenas_start_service`."
        ])
    );
    assert_eq!(h.requests("sharing.nfs.create"), [json!([create])]);
    assert_eq!(
        h.requests("service.query"),
        [json!([[["service","=","nfs"]],{"limit":1,"select":truenas_core::Service::SELECT}])]
    );
    let update = invoke_ok(
        &h,
        "truenas_update_nfs_share",
        json!({"id":1,"enabled":false,"ro":true,"comment":"update","dry_run":true}),
    )
    .await;
    assert_eq!(update["status"], "preview");
    assert_eq!(
        update["preview"]["params"],
        json!([1,{"enabled":false,"ro":true,"comment":"update"}])
    );
    assert_eq!(
        h.requests("sharing.nfs.query"),
        [json!([[["id","=",1]],{"limit":1,"select":truenas_core::NfsShare::SELECT}])]
    );
}

#[tokio::test]
async fn nfs_tools_check_access_and_member_filters() {
    confirmation::assert_gated(
        ["truenas_update_nfs_share", "truenas_delete_nfs_share"],
        json!(1),
    )
    .await;
    let h = Harness::new(false).await;
    assert_eq!(
        error_kind(&invoke_err(&h, "truenas_update_nfs_share", json!({"id":1})).await),
        "no_changes"
    );
    for args in [
        json!({"id":1,"enabled":null}),
        json!({"id":1,"ro":null}),
        json!({"id":1,"comment":null}),
        json!({"id":1,"ro":false,"yes":true}),
    ] {
        assert_eq!(
            error_kind(&invoke_err(&h, "truenas_update_nfs_share", args).await),
            "usage"
        );
    }
    for sort in ["hosts", "-networks"] {
        assert_eq!(
            error_kind(&invoke_err(&h, "truenas_list_nfs_shares", json!({"sort":sort})).await),
            "usage"
        );
    }
    assert_eq!(h.fake.received(), [] as [truenas_fake::Received; 0]);
    recorded::nfs_shares(&h.fake, "25.10.8").unwrap();
    let filters = json!([
        {"field":"networks","op":"=","value":"192.0.2.0/24"},
        {"field":"hosts","op":"!=","value":"198.51.100.8"},
    ]);
    let list = invoke_ok(&h, "truenas_list_nfs_shares", json!({"filter":filters})).await;
    assert_eq!(list["items"][0]["hosts"], json!(["198.51.100.7"]));
    assert_eq!(
        h.requests("sharing.nfs.query"),
        [
            json!([[["networks","rin","192.0.2.0/24"],["hosts","rnin","198.51.100.8"]],{"limit":51,"offset":0,"select":truenas_core::NfsShare::SELECT}])
        ]
    );
}

#[tokio::test]
async fn nfs_create_distinguishes_running_unknown_and_failed_service_reads() {
    super::share::check_service_notes(
        ("NFS", "nfs"),
        "truenas_create_nfs_share",
        json!({"path":"/mnt/tank/rs-test-nfs-share"}),
        recorded::nfs_shares,
        "created /mnt/tank/rs-test-nfs-share",
    )
    .await;
}
