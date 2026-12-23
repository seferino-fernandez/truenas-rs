use std::{path::PathBuf, time::Duration};
use tracing::level_filters::LevelFilter;
use truenas_core::{ApiVersion, BaseUrl, Fingerprint, SecretString, access::Confirmation};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParseError {
    Invalid(String),
    ResponseBudget(String),
}

impl ParseError {
    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Self::Invalid(reason.into())
    }

    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::Invalid(reason) | Self::ResponseBudget(reason) => reason,
        }
    }

    pub(crate) fn into_reason(self) -> String {
        match self {
            Self::Invalid(reason) | Self::ResponseBudget(reason) => reason,
        }
    }
}

pub(crate) type Parsed<T> = Result<T, ParseError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Redaction {
    Never,
    IfCredentials,
    Always,
}

impl Redaction {
    pub(crate) fn should_redact(self, raw: &str) -> bool {
        match self {
            Self::Never => false,
            Self::IfCredentials => address_may_contain_credentials(raw),
            Self::Always => true,
        }
    }
}

/// Minimum size of one MCP response in bytes.
pub const MIN_RESPONSE_BYTES: usize = 1024;

/// Default maximum size of one MCP response in bytes (64 KiB).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 65_536;

/// Confirmation policy for destructive MCP calls.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    serde::Deserialize,
    Eq,
    schemars::JsonSchema,
    PartialEq,
    serde::Serialize,
)]
#[serde(rename_all = "kebab-case")]
#[schemars(with = "String", extend("enum" = ["auto", "require", "off"]))]
pub enum ConfirmDestructive {
    /// Prompt when the client supports form elicitation; send directly otherwise.
    #[default]
    Auto,
    /// Require form elicitation, refusing when the client cannot prompt.
    Require,
    /// Send without confirmation.
    Off,
}

impl From<ConfirmDestructive> for Confirmation {
    fn from(policy: ConfirmDestructive) -> Self {
        match policy {
            ConfirmDestructive::Off => Self::Off,
            ConfirmDestructive::Auto => Self::Auto,
            ConfirmDestructive::Require => Self::Require,
        }
    }
}

pub(crate) fn confirm(value: &str) -> Parsed<ConfirmDestructive> {
    match value {
        "auto" => Ok(ConfirmDestructive::Auto),
        "require" => Ok(ConfirmDestructive::Require),
        "off" => Ok(ConfirmDestructive::Off),
        _ => Err(ParseError::invalid("expected auto, require or off")),
    }
}

pub(crate) fn boolean(value: &str) -> Parsed<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(ParseError::invalid("expected true or false")),
    }
}

pub(crate) fn budget(value: &str) -> Parsed<usize> {
    let bytes = value
        .parse::<i128>()
        .map_err(|err| ParseError::invalid(err.to_string()))?;
    if bytes < MIN_RESPONSE_BYTES as i128 {
        return Err(ParseError::ResponseBudget(format!(
            "below the minimum of {MIN_RESPONSE_BYTES} bytes (1 KiB). The default is 64 KiB."
        )));
    }
    Ok(usize::try_from(bytes).unwrap_or(usize::MAX))
}

/// Parsed log directive, retaining an invalid directive for the startup warning.
#[derive(Clone, Debug, Default)]
pub struct LogConfig(Option<Result<LevelFilter, String>>);

impl From<LevelFilter> for LogConfig {
    fn from(level: LevelFilter) -> Self {
        Self(Some(Ok(level)))
    }
}
impl LogConfig {
    /// Selects the flag, configured level or binary default, and any fallback warning.
    pub fn resolve_level(
        &self,
        flag: Option<LevelFilter>,
        default: LevelFilter,
    ) -> (LevelFilter, Option<String>) {
        match (flag, &self.0) {
            (Some(level), _) => (level, None),
            (None, Some(Ok(level))) => (*level, None),
            (None, Some(Err(raw))) => (
                default,
                Some(format!(
                    "ignoring invalid log level {raw:?} (expected trace, debug, info, warn, error or off); using {default}"
                )),
            ),
            (None, None) => (default, None),
        }
    }
}

pub(crate) const LOG: fn(&str) -> Parsed<LogConfig> = |value| {
    Ok(LogConfig(Some(
        value.trim().parse().map_err(|_error| value.to_owned()),
    )))
};
pub(crate) fn url(value: &str) -> Parsed<BaseUrl> {
    value.parse().map_err(|err| {
        if let truenas_core::Error::InvalidConnection(reason) = err
            && reason.starts_with("use https")
        {
            return ParseError::invalid(reason);
        }
        ParseError::invalid(
            "expected a browser address without credentials, path, query or fragment",
        )
    })
}

fn address_may_contain_credentials(value: &str) -> bool {
    // A rejected address can contain userinfo even if it cannot be parsed as a URL.
    value.contains('@')
}
pub(crate) fn username(value: &str) -> Parsed<String> {
    if value.trim().is_empty() {
        Err(ParseError::invalid("username is required"))
    } else {
        Ok(value.into())
    }
}
pub(crate) const KEY: fn(&str) -> Parsed<SecretString> = |value| Ok(value.into());
pub(crate) const PATH: fn(&str) -> Parsed<PathBuf> = |value| Ok(value.into());
pub(crate) fn version(value: &str) -> Parsed<ApiVersion> {
    value.parse().map_err(|_error| {
        ParseError::invalid("expected current or an exact API version such as v27.0.0")
    })
}
pub(crate) fn fingerprint(value: &str) -> Parsed<Fingerprint> {
    value.parse().map_err(|_error| {
        ParseError::invalid("expected 64 hexadecimal digits with optional colons")
    })
}
pub(crate) fn duration(value: &str) -> Parsed<Duration> {
    let seconds = value
        .parse::<u64>()
        .map_err(|err| ParseError::invalid(err.to_string()))?;
    if seconds == 0 {
        Err(ParseError::invalid("expected at least 1 second"))
    } else {
        Ok(Duration::from_secs(seconds))
    }
}

#[derive(Clone)]
pub(crate) struct FlagParser<T> {
    key: &'static str,
    redaction: Redaction,
    possible_values: Option<&'static [&'static str]>,
    parse: fn(&str) -> Parsed<T>,
}

impl<T> FlagParser<T> {
    pub(crate) const fn new(
        key: &'static str,
        redaction: Redaction,
        possible_values: Option<&'static [&'static str]>,
        parse: fn(&str) -> Parsed<T>,
    ) -> Self {
        Self {
            key,
            redaction,
            possible_values,
            parse,
        }
    }
}

impl<T: Clone + Send + Sync + 'static> clap::builder::TypedValueParser for FlagParser<T> {
    type Value = T;
    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> clap::error::Result<T> {
        let error = |reason: &str| {
            let message = if self.redaction.should_redact(&value.to_string_lossy()) {
                let flag = arg.and_then(clap::Arg::get_long).unwrap_or(self.key);
                format!("invalid --{flag}: {reason}")
            } else {
                let argument = arg.map_or_else(|| format!("--{}", self.key), ToString::to_string);
                let rejected = value.to_str().map_or_else(
                    || format!("'{}'", value.as_encoded_bytes().escape_ascii()),
                    |value| format!("'{}'", value.escape_debug()),
                );
                format!("invalid value {rejected} for '{argument}': {reason}")
            };
            clap::Error::raw(clap::error::ErrorKind::ValueValidation, message).with_cmd(cmd)
        };
        let value = value.to_str().ok_or_else(|| error("expected UTF-8"))?;
        (self.parse)(value).map_err(|err| error(err.reason()))
    }
    fn possible_values(
        &self,
    ) -> Option<Box<dyn Iterator<Item = clap::builder::PossibleValue> + '_>> {
        self.possible_values.map(|values| {
            Box::new(
                values
                    .iter()
                    .copied()
                    .map(clap::builder::PossibleValue::new),
            ) as Box<dyn Iterator<Item = _>>
        })
    }
}
