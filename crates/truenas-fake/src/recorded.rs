//! Real typed method results written by the live suite into this crate.

use std::{fs::File, io, path::Path};

use serde_json::Value;

/// Loads the complete result written by `just record` for a release and method.
///
/// The source for `pool.query` is the live suite's `vm::pool_list` case on each release.
/// Each list case also captures the same query without select under
/// `.unselected`. The `.display` fixtures retain the original pool rows and the
/// original listed filesystem used for exact CLI output and MCP byte budgets.
/// Snapshot create and query results come from the live suite's `vm::snapshot_lifecycle`.
/// Delete and rollback are captured by `vm::snapshot_delete_rollback`.
/// Dataset rows come from the live suite's `vm::dataset_list` on each release.
/// Dataset updates, deletions and the `.delete-preview` target row come from
/// the live suite's `vm::dataset_update_delete`.
/// Created filesystems come from the live suite's `vm::dataset_create` on each release.
/// Disk and update results come from `vm::disk_list` and `vm::update_status` on each release.
/// Service results other than stop and restart come from the live suite's
/// `vm::service_lifecycle` case.
/// Alert and app lists, including the named variants, are captured per release.
/// The alert service description comes from `vm::method_describe` on each release.
/// The source for `system.info` is the live suite's `vm::system_info` case.
/// Visible job rows come from `vm::job_list_show` on each release.
/// The `core.job_abort` results come from replies to legacy aborts.
///
/// # Errors
/// Reports a missing or malformed recorded response.
pub fn result(release: &str, method: &str) -> io::Result<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(release)
        .join(format!("{method}.json"));
    Ok(serde_json::from_reader(File::open(path)?)?)
}

/// Serves the recorded results from the live suite's `vm::smb_share_lifecycle`
/// and the SMB service row from the same release's `service.query` recording.
///
/// # Errors
/// Reports missing or malformed recordings.
pub fn smb_shares(fake: &crate::Fake, release: &str) -> io::Result<()> {
    directory_shares(fake, release, "sharing.smb", "cifs")
}

/// Serves NFS replies recorded by `vm::nfs_share_lifecycle` and the service
/// row recorded by `vm::service_lifecycle` on the same release.
///
/// # Errors
/// Reports missing or malformed recordings.
pub fn nfs_shares(fake: &crate::Fake, release: &str) -> io::Result<()> {
    directory_shares(fake, release, "sharing.nfs", "nfs")
}

fn directory_shares(
    fake: &crate::Fake,
    release: &str,
    prefix: &str,
    service: &str,
) -> io::Result<()> {
    for verb in ["query", "create", "update", "delete"] {
        let method = format!("{prefix}.{verb}");
        fake.answer(&method, result(release, &method)?);
    }
    let services = result(release, "service.query")?;
    let row = services
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["service"] == service))
        .ok_or_else(|| io::Error::other(format!("missing recorded {service} service")))?;
    fake.answer("service.query", serde_json::json!([row]));
    Ok(())
}

/// Serves the changed dataset row and the update and delete results from
/// `vm::dataset_update_delete`, which also counts snapshots on the parent and child.
///
/// # Errors
/// Reports a missing or malformed recording.
pub fn dataset_changes(fake: &crate::Fake, release: &str) -> io::Result<()> {
    let row = result(release, "pool.dataset.update")?;
    fake.answer("pool.dataset.query", serde_json::json!([&row]));
    fake.answer("pool.snapshot.query", serde_json::json!(2));
    fake.answer("pool.dataset.update", row);
    fake.answer(
        "pool.dataset.delete",
        result(release, "pool.dataset.delete")?,
    );
    Ok(())
}

/// Serves the recorded 25.10.8 write result and a constructed read-back of the FTP service row.
///
/// # Errors
/// Reports a missing recording or an unsupported method.
pub fn ftp_change(fake: &crate::Fake, method: &str) -> io::Result<()> {
    let (state, enable) = match method {
        "service.stop" => ("STOPPED", false),
        "service.start" | "service.restart" => ("RUNNING", false),
        "service.update" => ("STOPPED", true),
        _ => return Err(io::Error::other("expected a service write")),
    };
    fake.answer(method, result("25.10.8", method)?);
    fake.answer(
        "service.query",
        serde_json::json!([{"id":6, "service":"ftp", "enable":enable, "state":state}]),
    );
    Ok(())
}

/// Serves the recorded snapshot queries, delete and latest rollback.
///
/// The two rows come from `vm::snapshot_lifecycle`. The previews read whole rows (the rollback needs `createtxg`), so the rows come
/// from the `.unselected` capture.
///
/// # Errors
/// Reports a missing or malformed recording.
pub fn snapshot_changes(fake: &crate::Fake, release: &str) -> io::Result<()> {
    let query = "pool.snapshot.query";
    let rows = result(release, &format!("{query}.unselected"))?;
    let extra = serde_json::json!({"properties":["creation","used"]});
    let mut cases = Vec::new();
    for row in rows
        .as_array()
        .ok_or_else(|| io::Error::other("expected snapshot rows"))?
    {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::other("missing snapshot id"))?;
        cases.push((
            serde_json::json!([[["id","=",id]],{"limit":1,"extra":extra}]),
            serde_json::json!([row]),
        ));
    }
    cases.push((
        serde_json::json!([[["dataset","=","tank/rs-test-snapshots"]],{"extra":extra}]),
        rows,
    ));
    fake.state()
        .answers
        .insert(query.into(), crate::Answer::ByParams(cases));
    for method in ["pool.snapshot.delete", "pool.snapshot.rollback"] {
        fake.answer(method, result(release, method)?);
    }
    Ok(())
}

/// Serves the create and exact-id read-back captured by `vm::snapshot_lifecycle`.
///
/// # Errors
/// Reports a missing recording or a missing row for the created id.
pub fn snapshot_created(fake: &crate::Fake, release: &str) -> io::Result<()> {
    let create = result(release, "pool.snapshot.create")?;
    let list = result(release, "pool.snapshot.query")?;
    let id = create
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other("created snapshot has no id"))?;
    let row = list
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
        })
        .ok_or_else(|| io::Error::other("created snapshot missing from recording"))?;
    fake.answer("pool.snapshot.create", create);
    fake.answer("pool.snapshot.query", serde_json::json!([row]));
    Ok(())
}

/// Answers a duplicate create with the release's recorded error structure and
/// project-authored explanations.
///
/// # Errors
/// Reports an unknown recording release.
pub fn snapshot_duplicate(fake: &crate::Fake, release: &str) -> io::Result<()> {
    use serde_json::json;
    let error = match release {
        "25.10.8" => json!({"code":-32001,"message":"Method call error","data":{
            "error":17,"errname":"EEXIST","reason":"[EEXIST] The snapshot name tank/rs18-ds@rs18-snap2 is in use.",
            "extra":null,"trace":{"class":"CallError"}}}),
        "27.0.0-RC.1" => json!({"code":-32602,"message":"Invalid params","data":{
            "error":22,"errname":"EINVAL","reason":"[EEXIST] Choose a different snapshot name for rs18-snap2.",
            "extra":[["pool.snapshot.create","Choose a different snapshot name for rs18-snap2.",17]],
            "trace":{"class":"ValidationError"}}}),
        _ => return Err(io::Error::other("unknown snapshot release")),
    };
    fake.answer_error("pool.snapshot.create", error);
    Ok(())
}
