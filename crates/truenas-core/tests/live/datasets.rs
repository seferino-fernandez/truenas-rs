use super::{Suite, TestResult, require, rows};
use serde_json::{Value, json};
use truenas_core::{Datasets, NewDataset, query::Filter};

const FS: &str = "tank/rs-test-listed";
const VOL: &str = "tank/rs-test-volume";

pub(super) async fn dataset_list(suite: &Suite) -> TestResult {
    let _state = suite.pool_and_services.lock().await;
    let owned = json!([[["id", "in", [FS, VOL]]]]);
    let method = "pool.dataset.query";
    require(
        rows(&suite.admin, method, owned.clone()).await?.is_empty(),
        "dataset test names already exist",
    )?;
    let test = async {
        for args in [
            json!({"name":FS, "quota":1_073_741_824, "refreservation":33_554_432, "comments":"inventory-check", "compression":"ZSTD","readonly":"ON"}),
            json!({"name":VOL, "type":"VOLUME", "volsize":16_777_216,"sparse":true}),
        ] {
            suite.admin.call("pool.dataset.create", [args]).send().await?;
        }
        let datasets = suite.admin.datasets();
        let list = suite.list(method, datasets.query(), ()).await?;
        require(list.len() == 3, "expected tank, a filesystem and a volume")?;
        let volume = list.iter().find(|row| row.id.as_deref() == Some(VOL)).ok_or("missing volume")?;
        require(volume.kind.as_deref() == Some("VOLUME") && volume.quota.is_none() && volume.mountpoint.is_none()
            && volume.comments.as_deref() == (suite.target.name == "tn27").then_some("INHERIT"),
            "unexpected volume properties")?;
        check_filters(&datasets).await?;
        check_sorts(&datasets).await
    }.await;
    clean_datasets(suite, &[FS, VOL], owned, test).await
}

pub(super) async fn dataset_create(suite: &Suite) -> TestResult {
    const NAME: &str = "tank/rs-test-created";
    let _state = suite.pool_and_services.lock().await;
    let owned = json!([[["id", "=", NAME]]]);
    require(
        rows(&suite.admin, "pool.dataset.query", owned.clone())
            .await?
            .is_empty(),
        "create target already exists",
    )?;
    let datasets = suite.admin.datasets();
    let test = async {
        let with_properties = suite.target.name == "tn2510";
        let mut data = NewDataset::new(NAME);
        if with_properties {
            data = data.comments("create-check").quota(1_073_741_824);
        }
        let created = suite.typed(datasets.create(data).send()).await?;
        let listed = datasets
            .query()
            .filter(Filter::eq("id", NAME))
            .first()
            .await?
            .ok_or("created dataset missing from list")?;
        for row in [created, listed] {
            require(
                row.id.as_deref() == Some(NAME)
                    && row.kind.as_deref() == Some("FILESYSTEM")
                    && row.comments.as_deref()
                        == Some(if with_properties {
                            "create-check"
                        } else {
                            "INHERIT"
                        })
                    && row.quota.and_then(|property| property.value)
                        == with_properties.then_some(1_073_741_824),
                "unexpected created dataset properties",
            )?;
        }
        Ok(())
    }
    .await;
    clean_datasets(suite, &[NAME], owned, test).await
}

pub(super) async fn clean_datasets(
    suite: &Suite,
    names: &[&str],
    owned: Value,
    test: TestResult,
) -> TestResult {
    // A create can succeed on the VM even if its reply never reaches us.
    let mut failures = Vec::new();
    for row in rows(&suite.admin, "pool.dataset.query", owned).await? {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing scratch dataset id")?;
        require(
            names.contains(&id),
            "refusing to delete an unrelated dataset",
        )?;
        if let Err(error) = suite.admin.call("pool.dataset.delete", [id]).send().await {
            failures.push(format!("{id}: {error}"));
        }
    }
    require(
        failures.is_empty(),
        format!("dataset cleanup failed: {failures:?}; test: {test:?}"),
    )?;
    test
}

async fn check_filters(datasets: &Datasets<'_>) -> TestResult {
    for (field, op, value, expected) in [
        ("id", "=", json!(FS), vec![FS]),
        ("type", "=", json!("VOLUME"), vec![VOL]),
        ("pool", "=", json!("tank"), vec!["tank", FS, VOL]),
        ("encrypted", "=", json!(true), vec![]),
        ("encrypted", "=", json!(false), vec!["tank", FS, VOL]),
        ("locked", "=", json!(true), vec![]),
        ("locked", "=", json!(false), vec!["tank", FS, VOL]),
        ("used", ">", json!(16_777_216), vec!["tank", FS]),
        ("available", "<", json!(1_073_741_824), vec![FS]),
        ("quota", ">", json!(0), vec![FS]),
        ("quota", "<", json!(2_147_483_648_u64), vec![FS]),
        ("readonly", "=", json!(true), vec![FS]),
        ("comments", "^", json!("inventory"), vec![FS]),
        ("mountpoint", ">", json!("/mnt/tank"), vec![FS]),
        ("compression", "=", json!("zstd"), vec![FS]),
        (
            "creation",
            ">",
            json!("1970-01-01T00:00:00Z"),
            vec!["tank", FS, VOL],
        ),
        ("creation", "<", json!("1970-01-01T00:00:00Z"), vec![]),
    ] {
        let result = datasets
            .query()
            .try_filter(field, op, value)?
            .order_by("id")
            .all()
            .await?;
        require(
            result
                .iter()
                .map(|row| row.id.as_deref())
                .eq(expected.into_iter().map(Some)),
            format!("unexpected rows for {field} {op}"),
        )?;
    }
    Ok(())
}

async fn check_sorts(datasets: &Datasets<'_>) -> TestResult {
    for field in [
        "id",
        "type",
        "pool",
        "used",
        "available",
        "readonly",
        "encrypted",
        "locked",
        "mountpoint",
        "compression",
        "creation",
    ] {
        let result = datasets.query().try_sort(field)?.all().await?;
        let mut ids: Vec<_> = result.iter().filter_map(|row| row.id.as_deref()).collect();
        ids.sort_unstable();
        require(
            ids == ["tank", FS, VOL],
            format!("sort by {field} lost rows"),
        )?;
        let mut values = Vec::new();
        for row in &result {
            let mut record = serde_json::to_value(row)?;
            let cell = record.get_mut(field).ok_or("missing printed sort field")?;
            let value = if cell.is_object() {
                cell.get_mut("value")
                    .ok_or("missing property value")?
                    .take()
            } else {
                cell.take()
            };
            require(
                !value.is_null() || field == "mountpoint",
                format!("missing {field} sort value"),
            )?;
            values.push(value);
        }
        require(
            values.is_sorted_by(ascending),
            format!("unexpected {field} order: {values:?}"),
        )?;
    }
    Ok(())
}

fn ascending(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (_, Value::Null) => true,
        (Value::String(a), Value::String(b)) => a <= b,
        (Value::Bool(a), Value::Bool(b)) => a <= b,
        (Value::Number(a), Value::Number(b)) => a.as_u64() <= b.as_u64(),
        _ => false,
    }
}
/// Exercises the scratch lifecycle against both pinned API endpoints.
pub(super) async fn dataset_update_delete(suite: &Suite) -> TestResult {
    use truenas_core::{DeleteDataset, UpdateDataset};
    const PARENT: &str = "tank/rs-test-change";
    const CHILD: &str = "tank/rs-test-change/child";
    let _state = suite.pool_and_services.lock().await;
    let owned = json!([[["id", "in", [PARENT, CHILD]]]]);
    require(
        rows(&suite.admin, "pool.dataset.query", owned.clone())
            .await?
            .is_empty(),
        "dataset update/delete targets already exist",
    )?;
    let datasets = suite.admin.datasets();
    let test = async {
        datasets.create(NewDataset::new(PARENT)).send().await?;
        let update = datasets.update(
            UpdateDataset::new(PARENT)
                .comments("change-check")
                .quota(Some(1_073_741_824))
                .readonly(true),
        );
        update.preview().await?;
        let updated = suite.typed(update.send()).await?;
        require(
            updated.id.as_deref() == Some(PARENT)
                && updated.comments.as_deref() == Some("change-check")
                && updated.quota.and_then(|p| p.value) == Some(1_073_741_824)
                && updated.readonly.and_then(|p| p.value) == Some(true),
            "unexpected update result",
        )?;
        suite.typed(datasets.delete(PARENT).send()).await?;
        datasets.create(NewDataset::new(PARENT)).send().await?;
        datasets.create(NewDataset::new(CHILD)).send().await?;
        for name in [PARENT, CHILD] {
            suite
                .admin
                .snapshots()
                .create(truenas_core::NewSnapshot::new(name, "before-delete"))
                .send()
                .await?;
        }
        let delete = datasets.delete(DeleteDataset::new(PARENT).recursive(true));
        let preview = suite.typed(delete.preview()).await?;
        require(
            preview
                .at_stake
                .iter()
                .any(|s| s.contains("1 descendant datasets and 2 snapshots")),
            format!("incorrect recursive delete counts: {:?}", preview.at_stake),
        )?;
        suite.typed(delete.send()).await?;
        require(
            rows(&suite.admin, "pool.dataset.query", owned.clone())
                .await?
                .is_empty(),
            "recursive deletion left a scratch dataset",
        )
    }
    .await;
    // Only the suite's two newly created scratch datasets can be under this parent.
    if !rows(
        &suite.admin,
        "pool.dataset.query",
        json!([[["id", "=", PARENT]]]),
    )
    .await?
    .is_empty()
    {
        suite
            .admin
            .datasets()
            .delete(DeleteDataset::new(PARENT).recursive(true))
            .send()
            .await?;
    }
    test
}
