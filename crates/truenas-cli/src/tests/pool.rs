use super::{MapEnv, MemoryTerminal, Value, json, run_raw};
use truenas_core::Pool;

#[tokio::test]
async fn pool_filters_and_descending_sort_reach_the_wire() {
    let (_, _, params) = list(
        json!([]),
        &[
            "list",
            "--filter",
            "size>1.5 GiB",
            "--filter",
            "name^ta",
            "--filter",
            "id!=2",
            "--sort",
            "-name",
            "--limit",
            "2",
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        params,
        json!([[["size","!=",null],["size",">",1_610_612_736],["name","^","ta"],["id","!=",2]],
        {"select":Pool::SELECT,"order_by":["-name"],"offset":0,"limit":3}])
    );
}

#[tokio::test]
async fn invalid_pool_fields_operators_and_values_exit_two() {
    for (flag, operands, names) in [
        (
            "--sort",
            &[
                "status",
                "healthy",
                "size",
                "allocated",
                "free",
                "scan",
                "status_detail",
                "absent",
            ][..],
            "name, id",
        ),
        (
            "--filter",
            &[
                "scan=x",
                "status_detail^x",
                "absent=x",
                "healthy>1",
                "healthy=yes",
                "size=1KB",
                "id=x",
                "name!x",
            ],
            "name, id, status, healthy, size, allocated, free",
        ),
    ] {
        for value in operands {
            let out = run_raw(
                &["pool", "list", flag, value],
                MapEnv::new(),
                MemoryTerminal::new(),
            )
            .await;
            assert_eq!(out.code, 2);
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert!(stderr.contains(names), "{value}: {stderr}");
        }
    }
}

async fn list(rows: Value, args: &[&str]) -> anyhow::Result<(String, String, Value)> {
    super::typed_read("pool", "pool.query", rows, args).await
}

#[tokio::test]
async fn pool_list_exact_limit_unlimited_and_cut_table_note() {
    let raw = truenas_fake::recorded::result("25.10.8", "pool.query").unwrap();
    let row = &raw[0];
    for (count, limit, more, requested) in [
        (2, "2", false, Some(3)),
        (3, "2", true, Some(3)),
        (3, "0", false, None),
    ] {
        let (out, err, params) = list(
            json!(vec![row; count]),
            &["list", "--limit", limit, "--offset", "4", "-o", "json"],
        )
        .await
        .unwrap();
        assert_eq!(err, "");
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            value["items"].as_array().unwrap().len(),
            if more { 2 } else { count }
        );
        assert_eq!(value["more"], more);
        assert_eq!(params[1]["select"], json!(Pool::SELECT));
        assert_eq!(params[1]["offset"], 4);
        assert_eq!(params[1].get("limit"), requested.map(|n| json!(n)).as_ref());
    }
    for quiet in [false, true] {
        let mut args = vec!["list"];
        if quiet {
            args.push("-q");
        }
        let (out, err, params) = list(json!(vec![row; 101]), &args).await.unwrap();
        assert_eq!(
            params,
            json!([[],{"select":Pool::SELECT,"limit":101,"offset":0}])
        );
        assert_eq!(out.lines().count(), 101);
        if quiet {
            assert_eq!(err, "");
        } else {
            assert!(
                err.contains("showing the first 100 pools; more exist")
                    && err.contains("--limit")
                    && err.contains("--offset")
            );
        }
    }
}

/// Exercises terminal control characters and nullable bytes on the recorded row.
#[tokio::test]
async fn pool_list_table_cells_and_json_values() {
    let mut raw = truenas_fake::recorded::result("25.10.8", "pool.query.display").unwrap();
    raw[0]["name"] = json!("tank\n\t west\u{1}");
    raw[0]["free"] = Value::Null;
    raw[0]["scan"] = json!({"function":"SCRUB","state":"FINISHED","start_time":{"$date":1_795_218_347_000_i64},
        "end_time":{"$date":1_795_218_347_000_i64},"errors":0,"percentage":91.014_236_211_776_73});
    let (document, diagnostic, _) = list(raw.clone(), &["list", "-o", "json"]).await.unwrap();
    assert_eq!(diagnostic, "");
    assert_eq!(
        serde_json::from_str::<Value>(&document).unwrap(),
        json!({"items":[{
        "id":1,"name":"tank\n\t west\u{1}","status":"ONLINE","healthy":true,"size":8_053_063_680_u64,
        "allocated":5_074_944,"free":null,"status_detail":null,"scan":{"function":"SCRUB","state":"FINISHED",
        "start_time":"2026-11-20T23:45:47Z","end_time":"2026-11-20T23:45:47Z","percentage":91.014_236_211_776_73,"errors":0}
    }],"more":false})
    );
    for (state, phrase) in [
        ("FINISHED", "SCRUB FINISHED 2026-11-20T23:45Z"),
        ("SCANNING", "SCRUB SCANNING 91.0%"),
    ] {
        raw[0]["scan"]["state"] = json!(state);
        let (out, err, _) = list(raw.clone(), &["list"]).await.unwrap();
        assert_eq!(err, "");
        assert_eq!(
            out,
            format!(
                "NAME       STATUS  HEALTHY  SIZE      ALLOCATED  FREE  SCAN\ntank west  ONLINE  true     7.50 GiB  4.83 MiB   -     {phrase}\n"
            )
        );
    }
    raw[0]["scan"] = Value::Null;
    let (out, _, _) = list(raw, &["list"]).await.unwrap();
    assert!(out.lines().last().unwrap().ends_with('-'));
}

#[tokio::test]
async fn pool_list_table_cells_collapse_whitespace_and_drop_controls() {
    let raw = truenas_fake::recorded::result("25.10.8", "pool.query").unwrap();
    let mut pool = raw[0].clone();
    for (name, expected) in [
        ("tank\nwest", "tank west"),
        ("tank\twest", "tank west"),
        ("tank\n\twest", "tank west"),
        ("\n\ttank", " tank"),
        ("tank\t\n", "tank "),
        ("tank\u{1}west", "tankwest"),
    ] {
        pool["name"] = json!(name);
        let (out, err, _) = list(json!([pool]), &["list"]).await.unwrap();
        assert_eq!(err, "");
        let row = out.split_once('\n').unwrap().1;
        let (cell, _) = row.split_once("  ONLINE").unwrap();
        assert_eq!(cell, expected, "name {name:?}");
    }
}
