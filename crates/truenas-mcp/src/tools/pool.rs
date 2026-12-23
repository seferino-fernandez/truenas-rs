//! Storage pool list and scrub tools.

use super::{list, write};
use truenas_core::Pool;
use truenas_frontend::changes::ScrubPool;

pub(super) fn routes() -> [super::Route; 2] {
    [
        list_route(),
        write::job_route::<ScrubPool>(
            "truenas_scrub_pool",
            "Scrub a pool",
            "Start, pause or stop a pool scrub. Returns the job id immediately. Use truenas_follow_job to follow it.",
        ),
    ]
}

pub(super) fn list_route() -> super::Route {
    list::route::<Pool>(
        "truenas_list_pools",
        "List storage pools",
        "Read pool health, capacity in bytes and scan progress. When more is true, advance offset by the number of returned items.",
    )
}
