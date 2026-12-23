use anyhow::Context as _;
use serde_json::{Value, json};
use truenas_fake::{Fake, Leaf, recorded};

use super::{assert_text_failure, run_tls_command, typed_read};

struct ListCase {
    noun: &'static str,
    method: &'static str,
    recording: &'static str,
    pointer: &'static str,
    table: [&'static str; 2],
    item: &'static str,
}

const LISTS: &[ListCase] = &[
    ListCase {
        noun: "pool",
        method: "pool.query",
        recording: "pool.query.display",
        pointer: "/0",
        table: [
            "NAME  STATUS  HEALTHY  SIZE      ALLOCATED  FREE      SCAN",
            "tank  ONLINE  true     7.50 GiB  4.83 MiB   7.49 GiB  -",
        ],
        item: r#"{
            "id": 1, "name": "tank", "status": "ONLINE", "healthy": true,
            "size": 8053063680, "allocated": 5074944, "free": 8047988736,
            "status_detail": null, "scan": {"function": null, "state": null,
                "start_time": null, "end_time": null, "percentage": null, "errors": null}
        }"#,
    },
    ListCase {
        noun: "dataset",
        method: "pool.dataset.query",
        recording: "pool.dataset.query.display",
        pointer: "/0",
        table: [
            "ID                   TYPE        USED       AVAILABLE    QUOTA     ENCRYPTED  LOCKED  READONLY  COMMENTS",
            "tank/rs-test-listed  FILESYSTEM  32.00 MiB  1023.90 MiB  1.00 GiB  false      false   true      inventory-check",
        ],
        item: r#"{
            "id": "tank/rs-test-listed", "type": "FILESYSTEM", "used": 33554432,
            "available": 1073643520, "quota": {"value": 1073741824, "raw": "1073741824", "source": "LOCAL"},
            "encrypted": false, "locked": false, "readonly": {"value": true, "raw": "on", "source": "LOCAL"},
            "comments": "inventory-check", "pool": "tank", "mountpoint": "/mnt/tank/rs-test-listed",
            "compression": {"value": "zstd", "raw": "zstd", "source": "LOCAL"}, "creation": "2026-11-23T23:46:03Z"
        }"#,
    },
    ListCase {
        noun: "snapshot",
        method: "pool.snapshot.query",
        recording: "pool.snapshot.query",
        pointer: "/0",
        table: [
            "ID                            CREATION           USED",
            "tank/rs-test-snapshots@early  2026-11-30T19:38Z  64.00 KiB",
        ],
        item: r#"{
            "id": "tank/rs-test-snapshots@early", "creation": "2026-11-30T19:38:57Z",
            "used": 65536, "dataset": "tank/rs-test-snapshots", "snapshot_name": "early", "pool": "tank"
        }"#,
    },
    ListCase {
        noun: "nfs-share",
        method: "sharing.nfs.query",
        recording: "sharing.nfs.query",
        pointer: "/0",
        table: [
            "ID  PATH                         ENABLED  RO     NETWORKS      HOSTS         COMMENT",
            "1   /mnt/tank/rs-test-nfs-share  true     false  192.0.2.0/24  198.51.100.7  scratch NFS share",
        ],
        item: r#"{"id":1,"path":"/mnt/tank/rs-test-nfs-share","enabled":true,"ro":false,"networks":["192.0.2.0/24"],"hosts":["198.51.100.7"],"comment":"scratch NFS share"}"#,
    },
    ListCase {
        noun: "smb-share",
        method: "sharing.smb.query",
        recording: "sharing.smb.query",
        pointer: "/0",
        table: [
            "ID  NAME               PATH                         ENABLED  READONLY  COMMENT",
            "1   rs-test-smb-share  /mnt/tank/rs-test-smb-share  true     false     -",
        ],
        item: r#"{
            "id": 1, "name": "rs-test-smb-share", "path": "/mnt/tank/rs-test-smb-share",
            "enabled": true, "readonly": false, "comment": ""
        }"#,
    },
    ListCase {
        noun: "service",
        method: "service.query",
        recording: "service.query",
        pointer: "/1",
        table: ["SERVICE  STATE    ENABLE", "ftp      STOPPED  false"],
        item: r#"{"id": 6, "service": "ftp", "state": "STOPPED", "enable": false}"#,
    },
    ListCase {
        noun: "disk",
        method: "disk.query",
        recording: "disk.query",
        pointer: "/0",
        table: [
            "NAME  TYPE  SIZE       POOL       MODEL  SERIAL",
            "vda   HDD   32.00 GiB  boot-pool  -      TNRSBOOT",
        ],
        item: r#"{
            "name": "vda", "type": "HDD", "size": 34359738368, "pool": "boot-pool",
            "model": null, "serial": "TNRSBOOT", "identifier": "{serial}TNRSBOOT"
        }"#,
    },
    ListCase {
        noun: "alert",
        method: "alert.list",
        recording: "alert.list.scrub-running",
        pointer: "/0",
        table: [
            "LEVEL     DATETIME           DISMISSED  FORMATTED",
            "CRITICAL  2026-11-21T07:46Z  false      [recorded text]",
        ],
        item: r#"{
            "level": "CRITICAL", "datetime": "2026-11-21T07:46:04Z", "dismissed": false,
            "formatted": "[recorded text]", "uuid": "c7f30f25-3d64-4908-8fed-9746c6a02e76"
        }"#,
    },
    ListCase {
        noun: "app",
        method: "app.query",
        recording: "app.query.deploying",
        pointer: "/0",
        table: [
            "NAME           STATE      VERSION  UPGRADE_AVAILABLE",
            "rs25-it-tools  DEPLOYING  1.1.14   false",
        ],
        item: r#"{"name": "rs25-it-tools", "state": "DEPLOYING", "version": "1.1.14", "upgrade_available": false}"#,
    },
    ListCase {
        noun: "job",
        method: "core.get_jobs",
        recording: "pool.scrub.scrub",
        pointer: "/2/params/fields",
        table: [
            "ID   METHOD            STATE    PERCENT  DESCRIPTION      TIME_STARTED",
            "854  pool.scrub.scrub  RUNNING  76       [recorded text]  2026-11-24T01:16Z",
        ],
        item: r#"{
            "id": 854, "method": "pool.scrub.scrub", "state": "RUNNING", "percent": 76,
            "description": "[recorded text]", "time_started": "2026-11-24T01:16:52Z",
            "time_finished": null, "abortable": false, "error": null, "result": null
        }"#,
    },
];

const NUMERIC_IDS: &[(&str, &str, &[&str])] = &[
    ("job", "show", &[]),
    ("job", "abort", &["--yes"]),
    ("job", "follow", &[]),
    ("smb-share", "update", &["--comment", "x"]),
    ("smb-share", "delete", &["--yes"]),
    ("nfs-share", "delete", &["--yes"]),
    ("nfs-share", "update", &["--comment", "x"]),
];

#[tokio::test]
async fn list_output_and_numeric_id_contracts() -> anyhow::Result<()> {
    for case in LISTS {
        check_list(case)
            .await
            .with_context(|| format!("{} list", case.noun))?;
    }
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await?;
    for &(noun, verb, flags) in NUMERIC_IDS {
        for id in ["banana", "-1", ""] {
            let mut args = vec![verb, "-o", "json"];
            args.extend_from_slice(flags);
            args.extend(["--", id]);
            let output = run_tls_command(&listener, noun, &args, "", |_| {}).await?;
            let requests = fake.received();
            anyhow::ensure!(
                requests.is_empty(),
                "{noun} {verb} {id:?} sent {requests:?}: {output:?}"
            );
            assert_text_failure(&output, 2, "invalid value")
                .with_context(|| format!("{noun} {verb} {id:?}"))?;
        }
    }
    Ok(())
}

async fn check_list(case: &ListCase) -> anyhow::Result<()> {
    let recording = recorded::result("25.10.8", case.recording)?;
    let row = recording
        .pointer(case.pointer)
        .context("missing recorded row")?;
    let rows = json!([row]);
    let (table, _, _) = typed_read(case.noun, case.method, rows.clone(), &["list"]).await?;
    assert_eq!(
        table,
        format!("{}\n{}\n", case.table[0], case.table[1]),
        "{} list",
        case.noun
    );
    let (document, _, _) =
        typed_read(case.noun, case.method, rows, &["list", "-o", "json"]).await?;
    let actual: Value = serde_json::from_str(&document)
        .with_context(|| format!("expected JSON, got {document:?}"))?;
    let expected: Value = serde_json::from_str(case.item)?;
    assert_eq!(
        actual,
        json!({"items": [expected], "more": false}),
        "{} list -o json",
        case.noun
    );
    Ok(())
}
