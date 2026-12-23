use super::{Suite, TestResult, require};
use serde_json::{json, to_value};
use truenas_core::{Disk, Disks, query::Queryable};

pub(super) async fn disk_list(suite: &Suite) -> TestResult {
    let disks = suite.admin.disks();
    let mut inventory = suite.typed(disks.query().all()).await?;
    require(
        inventory.len() == 3
            && inventory
                .iter()
                .filter(|d| d.pool.as_deref() == Some("tank"))
                .count()
                == 2,
        "expected three disks including two tank members",
    )?;
    check_disk_filters(&disks).await?;
    check_disk_sorts(&disks).await?;

    // Every disk is an HDD, so this can only show that both sort directions are
    // accepted, not that they order the rows.
    inventory.sort_by(|a, b| a.name.cmp(&b.name));
    let expected = to_value(&inventory)?;
    for key in ["type", "-type"] {
        let mut rows = disks.query().try_sort(key)?.all().await?;
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        require(
            rows.iter().map(|d| d.kind.as_deref()).eq([Some("HDD"); 3])
                && to_value(&rows)? == expected,
            format!("expected {key} to return the same three HDDs"),
        )?;
    }
    for (field, reason) in [("pool", "TrueNAS refuses"), ("model", "nullable")] {
        require(
            Disk::FIELDS
                .sort(field)
                .is_err_and(|error| error.to_string().contains(reason)),
            format!("expected {field} sort refusal"),
        )?;
    }
    Ok(())
}

async fn check_disk_filters(disks: &Disks<'_>) -> TestResult {
    for (field, op, value, expected) in [
        ("name", "=", json!("vdb"), vec!["vdb"]),
        ("serial", "=", json!("TNRSDATA2"), vec!["vdc"]),
        ("identifier", "=", json!("{serial}TNRSBOOT"), vec!["vda"]),
        ("size", ">", json!(8_589_934_592_u64), vec!["vda"]),
        ("type", "=", json!("HDD"), vec!["vda", "vdb", "vdc"]),
        ("type", "!=", json!("HDD"), vec![]),
        ("type", "=", json!("SSD"), vec![]),
        ("pool", "=", json!("tank"), vec!["vdb", "vdc"]),
        ("model", ">", json!("A"), vec![]),
    ] {
        let rows = disks
            .query()
            .try_filter(field, op, value.clone())?
            .order_by("name")
            .all()
            .await?;
        let names = rows.iter().map(|d| d.name.as_deref());
        require(
            names.eq(expected.into_iter().map(Some)),
            format!("unexpected disks for {field} {op} {value}"),
        )?;
    }
    Ok(())
}

async fn check_disk_sorts(disks: &Disks<'_>) -> TestResult {
    // Boot, data1, data2 have distinct names, serials and identifiers in the same order.
    for field in ["name", "serial", "identifier"] {
        let ascending = disks.query().try_sort(field)?.all().await?;
        let descending = disks.query().try_sort(&format!("-{field}"))?.all().await?;
        let names = ascending.iter().map(|d| d.name.as_deref());
        require(
            names.clone().eq([Some("vda"), Some("vdb"), Some("vdc")])
                && descending.iter().map(|d| d.name.as_deref()).eq(names.rev()),
            format!("unexpected ascending or descending order for {field}"),
        )?;
    }
    let ascending = disks.query().try_sort("size")?.all().await?;
    let descending = disks.query().try_sort("-size")?.all().await?;
    // Both data disks have the same size. Compare sizes so the tie can appear in either order.
    let sizes = ascending.iter().map(|d| d.size);
    require(
        sizes.clone().eq([
            Some(8_589_934_592),
            Some(8_589_934_592),
            Some(34_359_738_368),
        ]) && descending.iter().map(|d| d.size).eq(sizes.rev()),
        "unexpected ascending or descending order for size",
    )
}
