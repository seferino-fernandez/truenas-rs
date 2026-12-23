use super::{Value, json, typed_read};

#[tokio::test]
async fn disk_list_prints_binary_sizes_and_json_identifiers() {
    let rows = truenas_fake::recorded::result("25.10.8", "disk.query").unwrap();
    let (out, err, params) = typed_read(
        "disk",
        "disk.query",
        rows.clone(),
        &["list", "--filter", "size>1GiB", "--sort", "-type"],
    )
    .await
    .unwrap();
    assert_eq!(
        params,
        json!([[["size","!=",null],["size",">",1_073_741_824]],{"extra":{"pools":true},"limit":101,"offset":0,"order_by":["-type"]}])
    );
    assert_eq!(err, "");
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
        ["NAME", "TYPE", "SIZE", "POOL", "MODEL", "SERIAL"]
    );
    assert_eq!(
        lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
        ["vda", "HDD", "32.00", "GiB", "boot-pool", "-", "TNRSBOOT"]
    );
    let (document, _, _) = typed_read("disk", "disk.query", rows, &["list", "-o", "json"])
        .await
        .unwrap();
    let page: Value = serde_json::from_str(&document).unwrap();
    assert_eq!(page["more"], false);
    assert_eq!(
        page["items"][0],
        json!({"name":"vda","type":"HDD","size":34_359_738_368_u64,"pool":"boot-pool","model":null,"serial":"TNRSBOOT","identifier":"{serial}TNRSBOOT"})
    );
}

#[tokio::test]
async fn update_status_prints_one_record() {
    let raw = truenas_fake::recorded::result("25.10.8", "update.status").unwrap();
    let (table, _, params) = typed_read("update", "update.status", raw.clone(), &["status"])
        .await
        .unwrap();
    assert_eq!(params, json!([]));
    assert_eq!(
        table
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        [["CODE", "NEW_VERSION"], ["NORMAL", "-"]]
    );
    let (doc, _, _) = typed_read("update", "update.status", raw, &["status", "-o", "json"])
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&doc).unwrap(),
        json!({"code":"NORMAL","new_version":null})
    );
}
