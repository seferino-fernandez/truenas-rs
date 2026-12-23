//! Shared session identity payload reported by `whoami`.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Serialize;
use truenas_core::Session;

use crate::Config;

/// Authenticated session identity and effective connection settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "")]
pub struct SessionIdentity {
    /// Authenticated username.
    #[schemars(description = "")]
    pub username: String,
    /// Roles granted to the authenticated session.
    #[schemars(description = "")]
    pub roles: BTreeSet<String>,
    /// Whether the session holds full administrative privileges.
    #[schemars(description = "")]
    pub full_admin: bool,
    /// Base URL of the connected `TrueNAS` system.
    #[schemars(description = "")]
    pub base_url: String,
    /// Configured API version selector.
    #[schemars(description = "")]
    pub api_version: String,
}

impl SessionIdentity {
    /// Builds a session identity from the authenticated session and effective settings.
    pub fn new(
        session: Session,
        base_url: impl Into<String>,
        api_version: impl Into<String>,
    ) -> Self {
        Self {
            full_admin: session.is_full_admin(),
            username: session.username,
            roles: session.roles,
            base_url: base_url.into(),
            api_version: api_version.into(),
        }
    }

    /// Builds a session identity from the authenticated session and resolved [`Config`].
    pub fn from_config(session: Session, config: &Config) -> Self {
        Self::new(
            session,
            config.base_url.as_str(),
            config.api_version.as_str(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::SessionIdentity;
    use crate::{Config, ConfigOverrides, ConfirmDestructive, MapEnv};
    use schemars::{JsonSchema, generate::SchemaSettings};
    use serde::Serialize;
    use serde_json::{Value, json};
    use truenas_core::ApiVersion;
    use truenas_fake::{Fake, Leaf};

    #[derive(Serialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Flattened {
        #[serde(flatten)]
        session: SessionIdentity,
        read_only: bool,
        confirm_destructive: ConfirmDestructive,
    }

    #[tokio::test]
    async fn from_config_copies_session_and_settings() {
        let fake = Fake::default();
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, &listener.ca_pem).unwrap();
        let config_path = dir.path().join("config.toml");
        std::fs::write(&config_path, "").unwrap();
        let env = MapEnv::new()
            .with("TRUENAS_BASE_URL", &listener.base_url)
            .with("TRUENAS_USERNAME", "rs-admin")
            .with("TRUENAS_API_KEY", "test-key")
            .with("TRUENAS_TLS_CA_FILE", ca.to_string_lossy())
            .with("TRUENAS_API_VERSION", "current");
        let config =
            Config::load_with_env(Some(&config_path), &ConfigOverrides::default(), &env).unwrap();
        let client = config.builder().connect().await.unwrap();
        let session = client.session().await.unwrap();
        let expected_user = session.username.clone();
        let expected_roles = session.roles.clone();
        let identity = SessionIdentity::from_config(session, &config);

        assert_eq!(identity.username, expected_user);
        assert_eq!(identity.roles, expected_roles);
        assert!(identity.full_admin);
        assert_eq!(identity.base_url, listener.base_url);
        assert_eq!(identity.api_version, ApiVersion::current().as_str());

        let payload = serde_json::to_value(&identity).unwrap();
        assert_eq!(
            payload,
            json!({
                "username": expected_user,
                "roles": expected_roles,
                "full_admin": true,
                "base_url": listener.base_url,
                "api_version": "current",
            })
        );
        client.close().await;
    }

    #[test]
    fn flattened_schema_keeps_fields_without_descriptions() {
        let mut generator = SchemaSettings::draft2020_12()
            .for_serialize()
            .into_generator();
        let _ = generator.subschema_for::<Flattened>();
        let defs = generator.take_definitions(false);
        let schema: &Value = defs.get("Flattened").expect("Flattened definition");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("description").is_none());
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 7);
        for name in ["username", "roles", "full_admin", "base_url", "api_version"] {
            assert!(
                properties[name].get("description").is_none(),
                "unexpected description on {name}: {}",
                properties[name]
            );
        }
        assert_eq!(
            schema["required"],
            json!([
                "username",
                "roles",
                "full_admin",
                "base_url",
                "api_version",
                "read_only",
                "confirm_destructive"
            ])
        );
    }
}
