//! Session identity and the effective server settings exposed by `truenas_whoami`.

use rmcp::handler::server::common::schema_for_empty_input;
use serde::Serialize;
use truenas_core::{Client, MethodClass};
use truenas_frontend::{Config, ConfirmDestructive, SessionIdentity};

use super::handler::AppTools;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(crate) struct IdentityClient {
    pub(super) client: Client,
    base_url: String,
    pub(super) api_version: String,
    pub(super) read_only: bool,
    pub(super) access: MethodClass,
}

impl IdentityClient {
    pub(crate) fn new(config: &Config) -> truenas_core::Result<Self> {
        let client = config.builder().connect_lazy()?;
        let api_version = config.api_version.as_str();
        Ok(Self {
            client,
            base_url: config.base_url.as_str().to_owned(),
            api_version: api_version.into(),
            read_only: config.read_only,
            access: config.mcp_access(),
        })
    }
}

#[derive(Serialize)]
struct Identity {
    #[serde(flatten)]
    session: SessionIdentity,
    read_only: bool,
    confirm_destructive: ConfirmDestructive,
}

pub(super) fn routes() -> [super::Route; 1] {
    [super::Rules {
        method: super::Method::Session,
        list_hint: None,
        takes_arguments: false,
    }
    .route(
        "truenas_whoami",
        (
            "Show session identity",
            "Show the authenticated user, roles and effective server settings.",
        ),
        schema_for_empty_input(),
        |ctx| Box::pin(async move { Ok(super::read_result(ctx.service.whoami().await)) }),
    )]
}

impl AppTools {
    async fn whoami(&self) -> truenas_core::Result<Identity> {
        let identity = &self.identity;
        let session = identity.client.session().await?;
        Ok(Identity {
            session: SessionIdentity::new(session, &identity.base_url, &identity.api_version),
            read_only: identity.read_only,
            confirm_destructive: self.confirm_destructive,
        })
    }
}
