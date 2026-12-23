//! FTP service lifecycle, leaving the service as found.

use truenas_core::{Service, UpdateService, query::Filter};

use super::{Suite, TestResult, require};

async fn ftp(suite: &Suite) -> TestResult<Service> {
    suite
        .admin
        .services()
        .query()
        .filter(Filter::eq("service", "ftp"))
        .first()
        .await?
        .ok_or_else(|| "service.query omitted ftp".into())
}

pub(super) async fn service_lifecycle(suite: &Suite) -> TestResult {
    let _guard = suite.pool_and_services.lock().await;
    let services = suite.admin.services();
    let rows = suite.list("service.query", services.query(), ()).await?;
    let original = rows
        .iter()
        .find(|row| row.service.as_deref() == Some("ftp"))
        .ok_or("missing ftp")?;
    let running = match original.state.as_deref() {
        Some("RUNNING") => true,
        Some("STOPPED") => false,
        _ => return Err("ftp has no stable running state".into()),
    };
    let enabled = original.enable.ok_or("missing ftp enable")?;
    let id = original.id.ok_or("missing ftp id")?;
    let exercise: TestResult = async {
        require(
            suite.typed(services.start("ftp").send()).await?,
            "ftp start returned false",
        )?;
        require(
            ftp(suite).await?.state.as_deref() == Some("RUNNING"),
            "ftp did not start",
        )?;
        for (call, expected) in [
            (services.stop("ftp"), "STOPPED"),
            (services.restart("ftp"), "RUNNING"),
        ] {
            let preview = call.preview().await?;
            require(!preview.at_stake.is_empty(), "missing service impact")?;
            require(
                suite.typed(call.send()).await?,
                format!("{} returned false", preview.method),
            )?;
            require(
                ftp(suite).await?.state.as_deref() == Some(expected),
                format!("expected ftp to be {expected}"),
            )?;
        }
        let updated = suite
            .typed(services.update(UpdateService::new("ftp", !enabled)).send())
            .await?;
        require(
            updated == id && ftp(suite).await?.enable == Some(!enabled),
            "ftp boot setting did not change",
        )
    }
    .await;

    // Attempt both restorations even if either change or its read-back failed.
    let boot = services
        .update(UpdateService::new("ftp", enabled))
        .send()
        .await;
    let restore_state = if running {
        services.start("ftp")
    } else {
        services.stop("ftp")
    }
    .send()
    .await;
    let restored = ftp(suite).await?;
    require(
        restored.enable == Some(enabled) && restored.state == original.state,
        format!(
            "ftp restoration failed: state {:?}, enable {:?}",
            restored.state, restored.enable
        ),
    )?;
    boot?;
    restore_state?;
    exercise
}
