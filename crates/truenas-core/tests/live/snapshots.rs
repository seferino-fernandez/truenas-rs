use super::{Suite, TestResult, after_cleanup, datasets::clean_datasets, require, rows};
use serde_json::json;
use truenas_core::{Error, NewDataset, NewSnapshot};

const DATASET: &str = "tank/rs-test-snapshots";
const FIRST: &str = "tank/rs-test-snapshots@early";
const LAST: &str = "tank/rs-test-snapshots@late";

pub(super) async fn snapshot_lifecycle(suite: &Suite) -> TestResult {
    with_scratch(suite, async || {
        let client = &suite.admin;
        let snapshots = client.snapshots();
        let create = || snapshots.create(NewSnapshot::new(DATASET, "early"));
        let created = suite.typed(create().send()).await?;
        require(created.id.as_deref() == Some(FIRST), "unexpected create id")?;
        let duplicate = create().send().await;
        let expected = match duplicate {
            Err(Error::Api(error)) => {
                suite.target.name == "tn2510" && error.errname() == Some("EEXIST")
            }
            Err(Error::InvalidArguments(_)) => suite.target.name == "tn27",
            _ => false,
        };
        require(expected, "unexpected duplicate snapshot result")?;
        // Change directory metadata so only the first snapshot retains the old blocks.
        client
            .call(
                "filesystem.mkdir",
                [json!({"path":format!("/mnt/{DATASET}/changed")})],
            )
            .send()
            .await?;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        snapshots
            .create(NewSnapshot::new(DATASET, "late"))
            .send()
            .await?;
        let unselected = json!([[["pool", "!=", "boot-pool"]],
            {"extra": {"properties": ["creation", "used"]}, "order_by": ["id"]}]);
        let list = suite
            .list(
                "pool.snapshot.query",
                snapshots.query().order_by("id"),
                unselected,
            )
            .await?;
        require(
            list.iter()
                .map(|r| r.id.as_deref())
                .eq([Some(FIRST), Some(LAST)]),
            "unexpected non-boot snapshot list",
        )?;
        check_properties(&snapshots, &list).await
    })
    .await
}

pub(super) async fn snapshot_delete_rollback(suite: &Suite) -> TestResult {
    with_scratch(suite, async || {
        let snapshots = suite.admin.snapshots();
        for name in ["early", "late"] {
            snapshots
                .create(NewSnapshot::new(DATASET, name))
                .send()
                .await?;
        }
        let check = snapshots.rollback(FIRST).preview().await?;
        require(
            check
                .at_stake
                .iter()
                .any(|s| s.contains("Newer snapshots on this dataset: 1.")),
            "missing newer snapshot",
        )?;
        let delete = snapshots.delete(LAST);
        delete.preview().await?;
        suite.typed(delete.send()).await?;
        require(
            matches!(
                snapshots.delete(LAST).preview().await,
                Err(Error::NotFound { resource: truenas_core::Resource::Snapshot, id: truenas_core::ResourceId::Name(missing) }) if missing == LAST
            ),
            "deleted snapshot still visible",
        )?;
        let rollback = snapshots.rollback(FIRST);
        let preview = rollback.preview().await?;
        require(
            preview
                .at_stake
                .iter()
                .any(|s| s.contains("Newer snapshots on this dataset: 0.")),
            "latest snapshot expected",
        )?;
        suite.typed(rollback.send()).await
    })
    .await
}

async fn with_scratch(suite: &Suite, operation: impl AsyncFnOnce() -> TestResult) -> TestResult {
    let _state = suite.pool_and_services.lock().await;
    let client = &suite.admin;
    let owned = json!([[["id", "=", DATASET]]]);
    require(
        rows(client, "pool.dataset.query", owned.clone())
            .await?
            .is_empty(),
        "snapshot scratch dataset exists",
    )?;
    let test = async {
        client
            .datasets()
            .create(NewDataset::new(DATASET))
            .send()
            .await?;
        operation().await
    }
    .await;
    let cleanup = async {
        let existing = rows(
            client,
            "pool.snapshot.query",
            json!([[["dataset", "=", DATASET]]]),
        )
        .await?;
        for row in existing {
            let id = row
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or("missing cleanup snapshot id")?;
            require([FIRST, LAST].contains(&id), "unexpected scratch snapshot")?;
            client.call("pool.snapshot.delete", [id]).send().await?;
        }
        clean_datasets(suite, &[DATASET], owned).await
    }
    .await;
    after_cleanup(test, cleanup)
}

async fn check_properties(
    snapshots: &truenas_core::Snapshots<'_>,
    list: &[truenas_core::Snapshot],
) -> TestResult {
    let [early, late] = list else {
        return Err("expected both snapshots".into());
    };
    require(
        early.used.ok_or("early used missing")? > late.used.ok_or("late used missing")?
            && early.creation.ok_or("early time missing")?.rfc3339()?
                < late.creation.ok_or("late time missing")?.rfc3339()?,
        "snapshot test needs distinct space and times",
    )?;
    for (field, op, value, absent, first) in [
        ("used", "=", json!(early.used), json!(1), LAST),
        (
            "creation",
            "<",
            json!(late.creation.ok_or("late time missing")?.rfc3339()?),
            json!("1970-01-01T00:00:00Z"),
            FIRST,
        ),
    ] {
        for (bound, expected) in [(value, Some(FIRST)), (absent, None)] {
            let found = snapshots
                .query()
                .try_filter(field, op, bound)?
                .all()
                .await?;
            require(
                found
                    .iter()
                    .map(|row| row.id.as_deref())
                    .eq(expected.map(Some)),
                format!("wrong {field} filter"),
            )?;
        }
        for (key, expected) in [
            (field.to_owned(), first),
            (
                format!("-{field}"),
                if first == FIRST { LAST } else { FIRST },
            ),
        ] {
            let row = snapshots.query().try_sort(&key)?.first().await?;
            require(
                row.and_then(|r| r.id).as_deref() == Some(expected),
                format!("wrong {key} sort"),
            )?;
        }
    }
    Ok(())
}
