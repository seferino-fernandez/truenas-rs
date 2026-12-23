use super::{Value, json, typed_read};
use truenas_fake::recorded;

/// Source for the base rows: `crates/truenas-fake/fixtures/25.10.8/alert.list.scrub-running.json`.
/// The installed alert templates contain newlines and HTML markup.
/// The sample text is project-authored.
#[tokio::test]
async fn alert_table_cleans_cells_and_json_preserves_the_message() {
    let capture = recorded::result("25.10.8", "alert.list.scrub-running").unwrap();
    let mut rows = json!([capture[0]]);
    rows[0]["formatted"] = json!("First\n\t<b>second</b>");
    let (table, err, params) = typed_read("alert", "alert.list", rows.clone(), &["list"])
        .await
        .unwrap();
    assert_eq!(params, json!([]));
    assert_eq!(err, "");
    assert_eq!(
        table
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        [
            vec!["LEVEL", "DATETIME", "DISMISSED", "FORMATTED"],
            vec![
                "CRITICAL",
                "2026-11-21T07:46Z",
                "false",
                "First",
                "<b>second</b>"
            ]
        ]
    );
    let (doc, _, _) = typed_read("alert", "alert.list", rows, &["list", "-o", "json"])
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&doc).unwrap(),
        json!({"items":[{"uuid":"c7f30f25-3d64-4908-8fed-9746c6a02e76","level":"CRITICAL","datetime":"2026-11-21T07:46:04Z","dismissed":false,"formatted":"First\n\t<b>second</b>"}],"more":false})
    );
}

#[tokio::test]
async fn app_list_prints_the_selected_fields_and_sends_the_window() {
    let raw = recorded::result("25.10.8", "app.query.deploying").unwrap();
    let (table, _, params) = typed_read(
        "app",
        "app.query",
        raw.clone(),
        &[
            "list",
            "--sort",
            "-version",
            "--filter",
            "upgrade_available=false",
            "--offset",
            "1",
            "--limit",
            "1",
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        params,
        json!([[["upgrade_available","=",false]],{"order_by":["-version"],"offset":1,"limit":2}])
    );
    assert_eq!(
        table
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        [
            ["NAME", "STATE", "VERSION", "UPGRADE_AVAILABLE"],
            ["rs25-it-tools", "DEPLOYING", "1.1.14", "false"]
        ]
    );
    let (doc, _, _) = typed_read(
        "app",
        "app.query",
        raw,
        &["list", "-o", "json", "--limit", "1"],
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&doc).unwrap(),
        json!({"items":[{"name":"rs25-it-tools","state":"DEPLOYING","version":"1.1.14","upgrade_available":false}],"more":true})
    );
}
