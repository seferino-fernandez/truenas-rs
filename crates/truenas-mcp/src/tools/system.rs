//! Read the system's release, clock and hardware through the typed client.

use rmcp::handler::server::common::schema_for_empty_input;
use truenas_core::{Alert, SystemInfo, UpdateStatus, query::List};

use super::handler::AppTools;

pub(super) fn routes() -> [super::Route; 3] {
    [
        super::Rules {
            method: super::Method::Fixed("alert.list"),
            list_hint: Some("Raise max_response_bytes or use truenas alert list."),
            takes_arguments: false,
        }
        .route(
            "truenas_list_alerts",
            (
                "List system alerts",
                "Read all current system alerts.",
            ),
            schema_for_empty_input(),
            |ctx| Box::pin(async move { Ok(super::read_result(ctx.service.alert_list().await)) }),
        ),
        super::Rules {
            method: super::Method::Fixed("update.status"),
            list_hint: None,
            takes_arguments: false,
        }
        .route(
            "truenas_get_update_status",
            (
                "Show update status",
                "Read the outcome of the update check and the available version.",
            ),
            schema_for_empty_input(),
            |ctx| Box::pin(async move { Ok(super::read_result(ctx.service.update_status().await)) }),
        ),
        super::Rules {
            method: super::Method::Fixed("system.info"),
            list_hint: None,
            takes_arguments: false,
        }
        .route(
            "truenas_get_system_info",
            (
                "Show system information",
                "Read the release, host, uptime, UTC clock, time zone, memory in bytes, processor count and load averages.",
            ),
            schema_for_empty_input(),
            |ctx| Box::pin(async move { Ok(super::read_result(ctx.service.system_info().await)) }),
        ),
    ]
}

impl AppTools {
    async fn alert_list(&self) -> truenas_core::Result<List<Alert>> {
        self.identity.client.alerts().list().await.map(Into::into)
    }

    async fn update_status(&self) -> truenas_core::Result<UpdateStatus> {
        self.identity.client.updates().status().await
    }

    async fn system_info(&self) -> truenas_core::Result<SystemInfo> {
        self.identity.client.system().info().await
    }
}
