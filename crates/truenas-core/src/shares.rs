//! Common access changes for directory shares.
use crate::{Error, Result};

#[derive(Clone, Copy)]
pub(crate) struct AccessSettings<'a> {
    pub enabled: Option<bool>,
    pub readonly: Option<bool>,
    pub comment: Option<&'a str>,
}

/// The names one protocol uses.
#[derive(Clone, Copy)]
pub(crate) struct Protocol {
    pub query: &'static str,
    pub readonly: &'static str,
    pub readonly_label: &'static str,
}

/// Fails on the first of `fields` that a created or updated share came back without.
pub(crate) fn check_present<const N: usize>(fields: [(&'static str, bool); N]) -> Result<()> {
    match fields.into_iter().find(|(_, present)| !present) {
        Some((field, _)) => Err(Error::undecoded(Some(field.to_owned()))),
        None => Ok(()),
    }
}

pub(crate) fn effects(
    protocol: Protocol,
    target: String,
    current: AccessSettings<'_>,
    changes: Option<AccessSettings<'_>>,
) -> Result<Vec<String>> {
    let mut effects = vec![target];
    if let Some(changes) = changes {
        if let Some(next) = changes.enabled {
            let current = current
                .enabled
                .ok_or_else(|| Error::unexpected(protocol.query, Some("enabled")))?;
            let effect = if next { "enabled" } else { "disabled" };
            effects.push(format!("Enabled is {current}. The share will be {effect}."));
        }
        if let Some(next) = changes.readonly {
            let current = current
                .readonly
                .ok_or_else(|| Error::unexpected(protocol.query, Some(protocol.readonly)))?;
            let effect = if next { "read-only" } else { "writable" };
            effects.push(format!(
                "{} is {current}. The share will be made {effect}.",
                protocol.readonly_label
            ));
        }
        if let Some(next) = changes.comment {
            let current = current
                .comment
                .ok_or_else(|| Error::unexpected(protocol.query, Some("comment")))?;
            effects.push(format!(
                "The comment will change from {current:?} to {next:?}."
            ));
        }
    } else {
        effects.push("Deleting this share removes client access through it. The data under its path is preserved.".into());
    }
    Ok(effects)
}

macro_rules! share_settings {
    ($ty:ty, $readonly:ident) => {
        impl $ty {
            /// Sets the share comment.
            #[must_use]
            pub fn comment(mut self, comment: impl Into<String>) -> Self {
                self.settings.comment = Some(comment.into());
                self
            }

            /// Sets whether clients have read-only access.
            #[must_use]
            pub fn $readonly(mut self, readonly: bool) -> Self {
                self.settings.$readonly = Some(readonly);
                self
            }
        }
    };
}
pub(crate) use share_settings;

macro_rules! change_parameters {
    ($name:ident, $id:ident, $readonly:ident) => {
        #[derive(Clone, Default, Serialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        struct Settings {
            /// Set the share comment.
            #[serde(skip_serializing_if = "Option::is_none")]
            comment: Option<String>,
            /// Set read-only access.
            #[serde(skip_serializing_if = "Option::is_none")]
            $readonly: Option<bool>,
        }

        /// Changes to one share, identified by its numeric id.
        #[derive(Clone, Serialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[non_exhaustive]
        pub struct $name {
            /// Numeric share id.
            #[serde(skip)]
            id: $id,
            #[serde(flatten)]
            settings: Settings,
            /// Enable or disable this share.
            #[serde(skip_serializing_if = "Option::is_none")]
            enabled: Option<bool>,
        }

        impl $name {
            /// Selects the share whose settings will change.
            pub fn new(id: $id) -> Self {
                Self {
                    id,
                    settings: Settings::default(),
                    enabled: None,
                }
            }

            fn has_changes(&self) -> bool {
                self.enabled.is_some()
                    || self.settings.comment.is_some()
                    || self.settings.$readonly.is_some()
            }

            /// Enables or disables the share.
            #[must_use]
            pub fn enabled(mut self, enabled: bool) -> Self {
                self.enabled = Some(enabled);
                self
            }
        }
    };
}
pub(crate) use change_parameters;
