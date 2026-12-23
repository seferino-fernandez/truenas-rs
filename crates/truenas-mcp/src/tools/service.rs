//! Service tools and their typed write results.

use super::{list, write};
use truenas_core::Service;
use truenas_frontend::changes::{RestartService, StartService, StopService, UpdateService};

pub(super) fn routes() -> [super::Route; 5] {
    [
        list_route(),
        write::route::<StartService>(
            "truenas_start_service",
            "Start a service",
            "Start a named service and read its state. Use dry_run to preview the call.",
        ),
        write::route::<StopService>(
            "truenas_stop_service",
            "Stop a service",
            "Stop a service and read its state.",
        ),
        write::route::<RestartService>(
            "truenas_restart_service",
            "Restart a service",
            "Restart a service and read its state.",
        ),
        write::route::<UpdateService>(
            "truenas_update_service",
            "Set service startup",
            "Set whether a service starts at boot and read its record. Use dry_run to preview the call.",
        ),
    ]
}

fn list_route() -> super::Route {
    list::route::<Service>(
        "truenas_list_services",
        "List services",
        "List service names, runtime states and boot settings. When more is true, advance offset by the number of returned items.",
    )
}
