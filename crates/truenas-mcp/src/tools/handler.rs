//! [`AppTools`]: the rmcp tool handler. Owns the API client and routes tool
//! calls through a single route map, built once per process.

use std::sync::Arc;
use std::{borrow::Cow, collections::BTreeMap, ops::Deref};

use rmcp::model::Tool;

use super::confirm::PendingConfirmations;
use super::server::close_tool_schemas;
use super::whoami::IdentityClient;
use super::{Route, call};
use truenas_frontend::ConfirmDestructive;

/// MCP tool handler for the TRUENAS API.
///
/// A cheap handle: cloning it bumps one reference count, so every request
/// shares the client, the route map and the advertised tools built by
/// [`AppTools::new`].
#[derive(Clone)]
pub(crate) struct AppTools(Arc<Inner>);

/// The state every [`AppTools`] handle shares.
#[derive(Clone)]
pub(crate) struct Inner {
    /// The lazy WebSocket client and its resolved public settings.
    pub(super) identity: IdentityClient,
    /// Every route (including hidden routes so their handlers retain validation
    /// and access ordering), with closed schemas.
    pub(super) routes: BTreeMap<Cow<'static, str>, Route>,
    /// The tools `tools/list` advertises: every advertised route's tool, sorted
    /// by name and sharing its schema pointers with [`Self::routes`].
    pub(super) advertised: Vec<Tool>,
    /// Maximum payload size in bytes.
    pub(super) max_response_bytes: usize,
    /// Confirmation policy for destructive tools.
    pub(crate) confirm_destructive: ConfirmDestructive,
    /// The pending confirmations, shared by every handle so each runs
    /// its tool at most once.
    pub(super) pending_confirmations: Arc<PendingConfirmations>,
}

impl AppTools {
    /// Builds a handler around an already-constructed client, with
    /// destructive-tool confirmation on.
    ///
    /// Builds the route map and closes each tool's schemas once, so requests
    /// never rebuild routes or copy schemas. Build once per server and clone
    /// the result.
    ///
    /// `max_response_bytes` caps the serialized size of each tool result; see
    /// [`truenas_frontend::Config::max_response_bytes`].
    pub(crate) fn new(identity: IdentityClient, max_response_bytes: usize) -> Self {
        Self::with_confirmation_ttl(
            identity,
            max_response_bytes,
            super::confirm::CONFIRMATION_TTL,
            super::confirm::MAX_PENDING,
        )
    }

    pub(super) fn with_confirmation_ttl(
        identity: IdentityClient,
        max_response_bytes: usize,
        ttl: std::time::Duration,
        capacity: usize,
    ) -> Self {
        let mut routes = BTreeMap::new();
        for mut route in [
            call::route(identity.access),
            super::list::route::<truenas_core::App>(
                "truenas_list_apps",
                "List installed apps",
                "Read installed app names, states, versions and upgrade availability. When more is true, advance offset by the number of returned items.",
            ),
            super::list::route::<truenas_core::Disk>(
                "truenas_list_disks",
                "List system disks",
                "Read disk identifiers, models, serial numbers, capacity in bytes and pool membership. When more is true, advance offset by the number of returned items.",
            ),
        ]
        .into_iter()
        .chain(super::whoami::routes())
        .chain(super::system::routes())
        .chain(super::nfs_share::routes())
        .chain(super::smb_share::routes())
        .chain(super::pool::routes())
        .chain(super::dataset::routes())
        .chain(super::snapshot::routes())
        .chain(super::service::routes())
        .chain(super::job::routes())
        .chain(super::method::routes())
        {
            close_tool_schemas(&mut route.tool);
            route.advertised =
                truenas_core::access::allowed(route.rules.class(), identity.access);
            routes.insert(route.tool.name.clone(), route);
        }
        let advertised = routes
            .values()
            .filter(|route| route.advertised)
            .map(|route| route.tool.clone())
            .collect();
        Self(Arc::new(Inner {
            identity,
            routes,
            advertised,
            max_response_bytes,
            confirm_destructive: ConfirmDestructive::default(),
            pending_confirmations: Arc::new(PendingConfirmations::new(ttl, capacity)),
        }))
    }

    /// Sets the confirmation policy for destructive tools; see
    /// [`truenas_frontend::Config::confirm_destructive`].
    #[must_use]
    pub(crate) fn with_confirm_destructive(mut self, policy: ConfirmDestructive) -> Self {
        // Unshared right after `new`, so this updates in place.
        Arc::make_mut(&mut self.0).confirm_destructive = policy;
        self
    }

    /// The advertised tools, sorted by name with schemas already closed.
    #[cfg(test)]
    pub(crate) fn advertised(&self) -> &[Tool] {
        &self.0.advertised
    }

    /// Whether `self` and `other` share one [`Inner`].
    #[cfg(test)]
    pub(crate) fn shares_state_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Deref for AppTools {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}
