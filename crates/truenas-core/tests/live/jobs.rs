use super::{Suite, TestResult, require};
use serde_json::json;
use truenas_core::{Job, query::Filter};

pub(super) async fn job_list_show(suite: &Suite) -> TestResult {
    let jobs = suite.admin.jobs();
    // Record only our own known read-only ping job, including its untyped result.
    let mut ping = suite
        .admin
        .job("core.bulk", json!(["core.ping", [[]]]))
        .start()
        .await?;
    let _result = ping.wait().await?;
    let id = ping.id();
    let page = suite
        .list(
            "core.get_jobs",
            jobs.query().filter(Filter::eq("id", id)),
            json!([[["id", "=", id]]]),
        )
        .await?;
    let [row] = page.as_slice() else {
        return Err("expected the ping job in the list".into());
    };
    let shown = jobs.get(id).await?;
    require(
        shown.id == Some(id)
            && shown.method.as_deref() == Some("core.bulk")
            && shown.result == Some(json!([{"job_id":null,"result":"pong","error":null}]))
            && json!(shown) == json!(row),
        "listed and shown ping job differ",
    )?;

    for (field, op, bound) in [
        ("percent", ">", json!(-1)),
        ("description", "^", json!("")),
        ("time_started", ">", json!("1970-01-01T00:00:00Z")),
    ] {
        let rows = jobs
            .query()
            .try_filter(field, op, bound)?
            .try_sort(field)?
            .all()
            .await?;
        require(
            !rows.is_empty() && ordered(&rows, field),
            format!("unexpected filtered job order for {field}"),
        )?;
    }
    Ok(())
}

fn ordered(rows: &[Job], field: &str) -> bool {
    match field {
        "percent" => {
            let percents = rows
                .iter()
                .map(|r| r.progress.as_ref().and_then(|p| p.percent));
            percents.clone().all(|p| p.is_some_and(|p| p >= 0)) && percents.is_sorted()
        }
        "description" => {
            let descriptions = rows
                .iter()
                .map(|r| r.progress.as_ref().and_then(|p| p.description.as_deref()));
            descriptions.clone().all(|d| d.is_some()) && descriptions.is_sorted()
        }
        _ => {
            let times = rows.iter().map(|r| {
                r.time_started
                    .and_then(truenas_core::Timestamp::to_system_time)
            });
            times
                .clone()
                .all(|t| t.is_some_and(|t| t >= std::time::UNIX_EPOCH))
                && times.is_sorted()
        }
    }
}
