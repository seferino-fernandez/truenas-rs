use std::{fmt, path::PathBuf};
use thiserror::Error;

/// The library error for a reply that lacks something `method` promises. `field` names
/// it when one field is to blame.
pub fn unexpected_response(method: &str, field: Option<&str>) -> truenas_core::Error {
    truenas_core::Error::UnexpectedResponse {
        method: Some(method.to_owned()),
        field: field.map(str::to_owned),
    }
}

/// An invalid or conflicting configuration value.
///
/// # Examples
///
/// ```
/// use truenas_frontend::ConfigError;
///
/// assert_eq!(
///     ConfigError::ApiKeySourceConflict.to_string(),
///     "set either api_key or api_key_file, not both"
/// );
/// ```
#[derive(Debug, Clone, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The environment supplied a response budget below the minimum.
    #[error("{key} value {raw} is {reason}")]
    ResponseBudget {
        /// Source variable.
        key: &'static str,
        /// Rejected number.
        raw: String,
        /// Allowed range and default.
        reason: String,
    },
    /// The configuration file sets both `api_key` and `api_key_file`.
    #[error("set either api_key or api_key_file, not both")]
    ApiKeySourceConflict,

    /// The file named by a path argument or `TRUENAS_CONFIG` does not exist.
    #[error(
        "config file {}{} does not exist",
        .path.display(),
        if *.set_by_env { " set by TRUENAS_CONFIG" } else { "" }
    )]
    FileNotFound {
        /// The path that does not exist.
        path: PathBuf,
        /// Whether `TRUENAS_CONFIG` named the path, rather than the caller.
        set_by_env: bool,
    },

    /// The configuration file is not valid TOML for the expected shape.
    ///
    /// The message never quotes the offending line or value, because a
    /// config line can hold the API key.
    #[error(
        "invalid config file {}: {}",
        .path.display(),
        Located::new(*.line, *.column, .message)
    )]
    Parse {
        /// Path of the file that failed to parse.
        path: PathBuf,
        /// One-based line of the error, or zero when unknown.
        line: usize,
        /// One-based column of the error, or zero when unknown.
        column: usize,
        /// Diagnostic describing the setting or syntax without source values.
        message: String,
    },

    /// A `TRUENAS_*` environment variable holds a value that does not parse.
    #[error("invalid {key} value {raw:?}: {reason}")]
    InvalidEnvValue {
        /// Name of the variable.
        key: String,
        /// The value as set, before trimming.
        raw: String,
        /// Why the value does not parse.
        reason: String,
    },

    /// A connection setting from the environment is invalid.
    #[error("invalid {setting}: {reason}")]
    InvalidConnectionValue {
        /// Configuration setting name.
        setting: &'static str,
        /// The expected form of the setting.
        reason: String,
    },

    /// A required connection setting has no value.
    #[error("{0} is required")]
    MissingSetting(&'static str),

    /// The resolved configuration sets both TLS trust settings.
    #[error("set either tls.ca_file or tls.fingerprint, not both")]
    TlsTrustSourceConflict,
}

/// Formats a parse message as `line {line}, column {column}: {message}`, or the
/// message alone when the line is zero (unknown).
pub(crate) struct Located<'a> {
    line: usize,
    column: usize,
    message: &'a str,
}

impl<'a> Located<'a> {
    /// Pairs `message` with its `line` and `column`; a zero line is unknown.
    pub(crate) const fn new(line: usize, column: usize, message: &'a str) -> Self {
        Self {
            line,
            column,
            message,
        }
    }
}

impl fmt::Display for Located<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "line {}, column {}: ", self.line, self.column)?;
        }
        f.write_str(self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_errors_keep_their_messages() {
        let path = PathBuf::from("/tmp/typo.toml");
        for (error, expected) in [
            (
                ConfigError::FileNotFound {
                    path: path.clone(),
                    set_by_env: false,
                },
                "config file /tmp/typo.toml does not exist",
            ),
            (
                ConfigError::FileNotFound {
                    path: path.clone(),
                    set_by_env: true,
                },
                "config file /tmp/typo.toml set by TRUENAS_CONFIG does not exist",
            ),
            (
                ConfigError::Parse {
                    path: path.clone(),
                    line: 2,
                    column: 5,
                    message: "boom".to_string(),
                },
                "invalid config file /tmp/typo.toml: line 2, column 5: boom",
            ),
            (
                ConfigError::Parse {
                    path,
                    line: 0,
                    column: 0,
                    message: "boom".to_string(),
                },
                "invalid config file /tmp/typo.toml: boom",
            ),
            (
                ConfigError::InvalidEnvValue {
                    key: "TRUENAS_X".to_string(),
                    raw: " soon".to_string(),
                    reason: "invalid digit".to_string(),
                },
                r#"invalid TRUENAS_X value " soon": invalid digit"#,
            ),
        ] {
            assert_eq!(error.to_string(), expected);
        }
    }
    #[test]
    fn input_errors_keep_their_display_and_kind() {
        for (error, expected) in [
            (
                ConfigError::ApiKeySourceConflict,
                "configuration error: set either api_key or api_key_file, not both",
            ),
            (
                ConfigError::FileNotFound {
                    path: "/etc/truenas.toml".into(),
                    set_by_env: true,
                },
                "configuration error: config file /etc/truenas.toml set by TRUENAS_CONFIG does not exist",
            ),
        ] {
            let error = crate::Error::from(error);
            assert!(std::error::Error::source(&error).is_none());
            assert_eq!(error.kind(), crate::CONFIG_ERROR_KIND);
            assert_eq!(error.to_string(), expected);
        }
    }
}
