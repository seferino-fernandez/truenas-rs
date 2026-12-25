use crate::config::{
    self, ConfirmDestructive, DEFAULT_MAX_RESPONSE_BYTES, FlagParser, LogConfig, ParseError,
    Parsed, Redaction,
};
use crate::env::{Env, SystemEnv};
use crate::files::{
    ConfigPathSource, Document, FileWarnings, cannot_read, read_resolved_config, read_secret_file,
    resolve_config_path,
};
use crate::{ConfigError, LoadError, Result};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::level_filters::LevelFilter;
use truenas_core::{
    ApiVersion, BaseUrl, Client, ClientBuilder, ExposeSecret as _, Fingerprint, MethodClass,
    SecretString, Trust,
};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    String,
    Integer,
    Bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    File,
    Environment,
    Flag,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvMode {
    Trimmed,
    Verbatim,
    /// A file path, kept as it is even when it is not UTF-8.
    Path,
    /// Preserves whitespace and treats an empty value as explicitly set rather
    /// than falling through to a lower layer.
    Exact,
}

#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub(crate) key: &'static str,
    env: &'static str,
    mode: EnvMode,
    redaction: Redaction,
    possible_values: Option<&'static [&'static str]>,
    pub(crate) kind: Kind,
    pub(crate) expected: &'static str,
}
impl Row {
    pub(crate) fn parts(&self) -> (&str, &str) {
        self.key.split_once('.').unwrap_or(("", self.key))
    }

    fn env_error(&self, raw: String, error: ParseError) -> ConfigError {
        if self.redaction.should_redact(&raw) {
            return ConfigError::InvalidConnectionValue {
                setting: self.env,
                reason: error.into_reason(),
            };
        }
        match error {
            ParseError::ResponseBudget(reason) => ConfigError::ResponseBudget {
                key: self.env,
                raw: raw.trim().to_owned(),
                reason,
            },
            ParseError::Invalid(reason) => ConfigError::InvalidEnvValue {
                key: self.env.into(),
                raw,
                reason,
            },
        }
    }
}

macro_rules! fallback {
    ($val:expr, required, $key:literal) => {
        $val.ok_or(ConfigError::MissingSetting($key))?
    };
    ($val:expr, logging, $key:literal, $default:expr) => {
        $val.unwrap_or_default().resolve_level(None, $default)
    };
    ($val:expr, default, $key:literal, $default:expr) => {
        $val.unwrap_or_else(|| $default)
    };
}

// Each ordinary row declares its sources, parser, TOML type and default.
// The two composite settings select trust and credentials after precedence.
macro_rules! output_type {
    ($ty:ty) => {
        $ty
    };
    ($ty:ty => $output:ty) => {
        $output
    };
}
struct Setting<T> {
    row: Row,
    parse: fn(&str) -> Parsed<T>,
    /// Converts an environment value without requiring UTF-8. Set for paths only.
    native: Option<fn(OsString) -> T>,
}

impl<T: Clone> Setting<T> {
    const fn flag_parser(&self) -> FlagParser<T> {
        FlagParser::new(
            self.row.key,
            self.row.redaction,
            self.row.possible_values,
            self.parse,
        )
    }

    fn select(
        &self,
        flag: Option<&T>,
        env: &impl Env,
        file: &Document<'_>,
    ) -> Result<Option<(Layer, T)>> {
        if let Some(flag) = flag {
            return Ok(Some((Layer::Flag, flag.clone())));
        }
        if let Some(raw) = env.get(self.row.env) {
            if let Some(native) = self.native
                && !raw.is_empty()
            {
                return Ok(Some((Layer::Environment, native(raw))));
            }
            let raw = raw.into_string().map_err(|raw| {
                let error = ParseError::invalid("expected UTF-8");
                self.row
                    .env_error(raw.to_string_lossy().into_owned(), error)
            })?;
            let value = match self.row.mode {
                EnvMode::Verbatim | EnvMode::Path | EnvMode::Exact => raw.as_str(),
                EnvMode::Trimmed => raw.trim(),
            };
            if !value.is_empty() || self.row.mode == EnvMode::Exact {
                return (self.parse)(value)
                    .map(|parsed| Some((Layer::Environment, parsed)))
                    .map_err(|error| self.row.env_error(raw, error).into());
            }
        }
        file.get(self.row.key)
            .map(|value| {
                (self.parse)(value)
                    .map(|parsed| (Layer::File, parsed))
                    .map_err(|error| {
                        let reason = error.reason();
                        let mut diagnostic = format!("expected {}", self.row.expected);
                        if reason != diagnostic {
                            diagnostic.push_str("; ");
                            diagnostic.push_str(reason);
                        }
                        file.invalid(self.row.key, &diagnostic).into()
                    })
            })
            .transpose()
    }
}

macro_rules! settings {
    ($flags:ident, $env:ident, $file:ident;
        $( $(#[$doc:meta])* $name:ident: $ty:ty $(=> $output:ty)?, $key:literal,
            $details:tt, $fallback:ident($($default:expr)?); )+
        @sources {
            $( $(#[$source_doc:meta])* $source:ident: $source_ty:ty, $source_key:literal, $source_details:tt; )+
        }
    ) => {
        arguments! {
            $( $(#[$doc])* $name: $ty, $key, $details; )+
            $( $(#[$source_doc])* $source: $source_ty, $source_key, $source_details; )+
        }

        /// Binary settings with parsed values, trust and required credentials.
        #[derive(Debug, Clone)]
        pub struct Config {
            $(
                #[doc = concat!("Resolved value for `", $key, "`.")]
                pub $name: output_type!($ty $(=> $output)?),
            )+
            /// Required WebSocket credential.
            pub api_key: SecretString,
            /// Certificate trust, including any CA file contents.
            pub trust: Trust,
            file_warnings: Vec<String>,
        }

        impl Config {
            fn resolve($flags: &ConfigOverrides, $env: &impl Env, $file: &Document<'_>, warnings: &mut FileWarnings) -> Result<Self> {
                $(
                    let selected = TABLE.$name.select($flags.$name.as_ref(), $env, $file)?;
                    let $name = fallback!(selected.map(|(_, value)| value), $fallback, $key $(, $default)?);
                )+
                let sources = Sources {
                    $($source: TABLE.$source.select($flags.$source.as_ref(), $env, $file)?,)+
                };
                Ok(Self {
                    $($name,)+
                    trust: sources.trust()?,
                    api_key: sources.key(warnings)?,
                    file_warnings: std::mem::take(&mut warnings.messages),
                })
            }
        }
    };
}

// Paths can contain platform-native, non-UTF-8 bytes, from the command line and from the
// environment.
macro_rules! native_value {
    (Path) => {
        Some(PathBuf::from)
    };
    ($mode:ident) => {
        None
    };
}
macro_rules! flag_parser {
    ($setting:expr) => {
        $setting.flag_parser()
    };
    ($setting:expr, $native:expr) => {
        $native
    };
}

macro_rules! arguments {
    ($( $(#[$doc:meta])* $name:ident: $ty:ty, $key:literal,
        ($var:literal, $kind:ident, $expected:literal, $mode:ident, $redaction:ident, $values:expr, $parse:path,
         [$($long:literal $(=> $native:expr)? $(, $option:meta)*)?]); )+) => {
        struct Table { $($name: Setting<$ty>,)+ }

        const TABLE: Table = Table {
            $($name: Setting {
                row: Row {
                    key: $key,
                    env: $var,
                    kind: Kind::$kind,
                    expected: $expected,
                    mode: EnvMode::$mode,
                    redaction: Redaction::$redaction,
                    possible_values: $values,
                },
                parse: $parse,
                native: native_value!($mode),
            },)+
        };
        pub(crate) const ROWS: &[Row] = &[$(TABLE.$name.row,)+];

        /// Connection flags shared between the binaries.
        #[derive(Clone, Debug, Default, clap::Args)]
        pub struct ConnectionArgs<const GLOBAL: bool> {
            $(
                $(#[$doc])*
                $(#[arg(long = $long, global = GLOBAL, hide_short_help = true,
                        value_parser = flag_parser!(TABLE.$name $(, $native)?) $(, $option)*)])?
                pub(crate) $name: Option<$ty>,
            )+
        }

        /// Overrides supplied by the binary.
        #[derive(Debug)]
        pub struct ConfigOverrides {
            $(pub(crate) $name: Option<$ty>,)+
            pub(crate) default_log: LevelFilter,
        }

        impl ConfigOverrides {
            /// Collects the connection flags from a binary.
            pub fn from_flags<const G: bool>(flags: &ConnectionArgs<G>) -> Self {
                Self { $($name: flags.$name.clone(),)+ default_log: LevelFilter::INFO }
            }
        }
    };
}

settings! { flags, env, file;
    /// Override the upstream base URL.
    base_url: BaseUrl, "base_url",
        ("TRUENAS_BASE_URL", String, "a secure browser address", Trimmed, IfCredentials, None,
         config::url, ["base-url"]), required();
    /// Override the login username.
    username: String, "username",
        ("TRUENAS_USERNAME", String, "a nonempty string", Verbatim, Never, None,
         config::username, ["username"]), required();
    /// Request the current API or an exact version such as v27.0.0.
    api_version: ApiVersion, "api_version",
        ("TRUENAS_API_VERSION", String, "current or an exact API version", Trimmed, Never, None,
         config::version, ["api-version"]), default(ApiVersion::default());
    /// Set the connection timeout in seconds.
    connect_secs: Duration, "timeouts.connect_secs",
        ("TRUENAS_TIMEOUTS_CONNECT_SECS", Integer, "an integer of at least 1 second", Trimmed, Never, None,
         config::duration, ["connect-timeout",value_name = "SECONDS"]), default(truenas_core::Config::DEFAULT_CONNECT_TIMEOUT);
    /// Set the call timeout in seconds.
    call_secs: Duration, "timeouts.call_secs",
        ("TRUENAS_TIMEOUTS_CALL_SECS", Integer, "an integer of at least 1 second", Trimmed, Never, None,
         config::duration, ["call-timeout",value_name = "SECONDS"]), default(truenas_core::Config::DEFAULT_CALL_TIMEOUT);
    #[arg(skip)]
    log: LogConfig => (LevelFilter, Option<String>), "log.level",
        ("TRUENAS_LOG_LEVEL", String, "a string", Verbatim, Never, None,
         config::LOG, []), logging(flags.default_log);
    #[arg(skip)]
    read_only: bool, "mcp.read_only",
        ("TRUENAS_MCP_READ_ONLY", Bool, "a boolean (true or false)", Trimmed, Never, None,
         config::boolean, []), default(false);
    #[arg(skip)]
    confirm_destructive: ConfirmDestructive, "mcp.confirm_destructive",
        ("TRUENAS_MCP_CONFIRM_DESTRUCTIVE", String, "auto, require or off", Trimmed, Never, None,
         config::confirm, []), default(ConfirmDestructive::Auto);
    #[arg(skip)]
    max_response_bytes: usize, "mcp.max_response_bytes",
        ("TRUENAS_MCP_MAX_RESPONSE_BYTES", Integer, "an integer of at least 1024 bytes", Trimmed, Never, None,
         config::budget, []), default(DEFAULT_MAX_RESPONSE_BYTES);
    @sources {
        /// Override the API key (visible in process listings; prefer `TRUENAS_API_KEY` or `TRUENAS_API_KEY_FILE`).
        api_key: SecretString, "api_key",
            ("TRUENAS_API_KEY", String, "a string", Exact, Always, None,
             config::KEY, ["api-key", long_help = "Override the API key. Visible in process listings (e.g. ps); prefer TRUENAS_API_KEY, TRUENAS_API_KEY_FILE, or config.toml."]);
        #[arg(skip)]
        api_key_file: PathBuf, "api_key_file",
            ("TRUENAS_API_KEY_FILE", String, "a file path", Path, Never, None,
             config::PATH, []);
        /// Trust a certificate authority from this file.
        tls_ca_file: PathBuf, "tls.ca_file",
            ("TRUENAS_TLS_CA_FILE", String, "a file path", Path, Never, None,
             config::PATH, ["tls-ca-file" => clap::builder::PathBufValueParser::new()]);
        /// Trust a SHA-256 certificate fingerprint.
        tls_fingerprint: Fingerprint, "tls.fingerprint",
            ("TRUENAS_TLS_FINGERPRINT", String, "64 hexadecimal digits with optional colons", Trimmed, Never, None,
             config::fingerprint, ["tls-fingerprint"]);
    }
}

struct Sources {
    api_key: Option<(Layer, SecretString)>,
    api_key_file: Option<(Layer, PathBuf)>,
    tls_ca_file: Option<(Layer, PathBuf)>,
    tls_fingerprint: Option<(Layer, Fingerprint)>,
}
impl Sources {
    fn trust(&self) -> Result<Trust> {
        match (&self.tls_ca_file, &self.tls_fingerprint) {
            (Some(_), Some(_)) => Err(ConfigError::TlsTrustSourceConflict.into()),
            (Some((_, path)), None) => Trust::ca_file(path)
                .map_err(|error| cannot_read("the CA file (tls.ca_file)", &error).into()),
            (None, Some((_, pin))) => Ok(Trust::Fingerprint(pin.clone())),
            (None, None) => Ok(Trust::SystemStore),
        }
    }

    fn key(self, warnings: &mut FileWarnings) -> Result<SecretString> {
        let key = match (self.api_key, self.api_key_file) {
            (Some((Layer::File, _)), Some((Layer::File, _))) => {
                return Err(ConfigError::ApiKeySourceConflict.into());
            }
            (Some((left, key)), Some((right, _))) if left >= right => key,
            (_, Some((_, path))) => read_secret_file(&path, warnings)?,
            (Some((_, key)), None) => key,
            (None, None) => return Err(truenas_core::Error::MissingApiKey.into()),
        };
        if key.expose_secret().trim().is_empty() {
            return Err(truenas_core::Error::MissingApiKey.into());
        }
        Ok(key)
    }
}

impl ConfigOverrides {
    /// Supplies the binary's logging default and the level selected by its verbosity flags.
    #[must_use]
    pub fn with_logging(mut self, flag: Option<LevelFilter>, default: LevelFilter) -> Self {
        self.log = flag.map(LogConfig::from);
        self.default_log = default;
        self
    }

    /// Forces MCP read-only mode when the `--read-only` flag is passed.
    #[must_use]
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        if read_only {
            self.read_only = Some(true);
        }
        self
    }
}

impl Default for ConfigOverrides {
    fn default() -> Self {
        Self::from_flags(&ConnectionArgs::<false>::default())
    }
}
impl Config {
    /// Resolves the process environment and selected file.
    ///
    /// # Errors
    /// Returns a [`LoadError`] holding the warnings found so far and:
    ///
    /// - [`Error::Config`](crate::Error::Config) for a missing, invalid or conflicting
    ///   setting, or a configuration file named by `path` or `TRUENAS_CONFIG` that does
    ///   not exist.
    /// - [`Error::Io`](crate::Error::Io) when an existing configuration file, or a key or
    ///   CA file, cannot be read.
    /// - [`Error::Client`](crate::Error::Client) when no API key is set or it is blank.
    pub fn load(
        path: Option<&Path>,
        flags: &ConfigOverrides,
    ) -> std::result::Result<Self, LoadError> {
        Self::load_resolved(resolve_config_path(path, &SystemEnv), flags, &SystemEnv)
    }
    /// Resolves settings with an isolated test environment.
    ///
    /// # Errors
    /// Returns the errors of [`load`](Self::load).
    #[cfg(any(test, feature = "test-env"))]
    pub fn load_with_env(
        path: Option<&Path>,
        flags: &ConfigOverrides,
        env: &crate::MapEnv,
    ) -> std::result::Result<Self, LoadError> {
        Self::load_resolved(resolve_config_path(path, env), flags, env)
    }
    pub(crate) fn load_resolved(
        path: Option<(PathBuf, ConfigPathSource)>,
        flags: &ConfigOverrides,
        env: &impl Env,
    ) -> std::result::Result<Self, LoadError> {
        let mut warnings = FileWarnings::default();
        Self::read(path, flags, env, &mut warnings).map_err(|error| LoadError {
            error: Box::new(error),
            warnings: warnings.messages,
        })
    }
    fn read(
        path: Option<(PathBuf, ConfigPathSource)>,
        flags: &ConfigOverrides,
        env: &impl Env,
        warnings: &mut FileWarnings,
    ) -> Result<Self> {
        let data = read_resolved_config(path, warnings)?;
        let file = match &data {
            Some((file_path, text)) => Document::parse(file_path, text)?,
            None => Document::default(),
        };
        Self::resolve(flags, env, &file, warnings)
    }
    /// Resolved tracing log level selected from flags, environment, file or default.
    pub const fn log_level(&self) -> LevelFilter {
        self.log.0
    }
    /// Startup warnings from configuration resolution: a second default configuration
    /// file, file permissions, then any invalid log-level fallback.
    pub fn warnings(&self) -> impl Iterator<Item = &str> {
        self.file_warnings
            .iter()
            .chain(self.log.1.as_ref())
            .map(String::as_str)
    }
    /// Effective MCP method-class ceiling derived from [`Self::read_only`].
    pub const fn mcp_access(&self) -> MethodClass {
        if self.read_only {
            MethodClass::Read
        } else {
            MethodClass::Destructive
        }
    }
    /// Converts resolved frontend settings into a [`truenas_core::Config`].
    pub fn client_config(&self) -> truenas_core::Config {
        let mut config = truenas_core::Config::new(
            self.base_url.clone(),
            self.username.clone(),
            self.api_key.clone(),
        );
        config.api_version = self.api_version.clone();
        config.trust = self.trust.clone();
        config.connect_timeout = self.connect_secs;
        config.call_timeout = self.call_secs;
        config
    }
    /// Configures a client using the validated settings.
    pub fn builder(&self) -> ClientBuilder {
        Client::from_config(&self.client_config())
    }
}

#[cfg(test)]
mod env_tests {
    use super::*;
    use crate::MapEnv;
    fn env_parse<T: std::str::FromStr + Clone>(
        env: &impl Env,
        key: &'static str,
    ) -> Result<Option<T>>
    where
        T::Err: std::fmt::Display,
    {
        let setting = Setting {
            row: Row {
                key: "port",
                mode: EnvMode::Trimmed,
                redaction: Redaction::Never,
                possible_values: None,
                env: key,
                kind: Kind::Integer,
                expected: "an integer",
            },
            parse: |s| {
                s.parse::<T>()
                    .map_err(|e| ParseError::invalid(e.to_string()))
            },
            native: None,
        };
        let selected = setting.select(None, env, &Document::default())?;
        Ok(selected.map(|(_, v)| v))
    }
    #[test]
    fn unset_and_blank_values_are_none() {
        let env = MapEnv::new().with("EMPTY", "").with("BLANK", " \t ");
        for key in ["UNSET", "EMPTY", "BLANK"] {
            assert_eq!(env_parse::<u64>(&env, key).unwrap(), None, "{key}");
        }
    }

    #[test]
    fn parse_trims_and_reports_the_untrimmed_raw_value() {
        let env = MapEnv::new().with("PORT", " 8080\n").with("BAD", " 1.5 ");
        assert_eq!(env_parse::<u16>(&env, "PORT").unwrap(), Some(8080));
        let err = env_parse::<u64>(&env, "BAD").unwrap_err();
        assert!(
            err.to_string().contains(r#"invalid BAD value " 1.5 ""#),
            "{err}"
        );
    }

    #[test]
    fn parse_rejects_out_of_range_values() {
        let env = MapEnv::new().with("PORT", "70000");
        let err = env_parse::<u16>(&env, "PORT").unwrap_err();
        assert!(
            err.to_string()
                .contains(r#"invalid PORT value "70000": number too large"#),
            "{err}"
        );
    }
    #[test]
    fn environment_parser_example() {
        let env = MapEnv::new()
            .with("TIMEOUT", " 30 ")
            .with("BLANK", "  ")
            .with("INVALID", "soon");
        assert_eq!(env_parse::<u64>(&env, "TIMEOUT").unwrap(), Some(30));
        for key in ["BLANK", "UNSET"] {
            assert_eq!(env_parse::<u64>(&env, key).unwrap(), None);
        }
        assert!(
            env_parse::<u64>(&env, "INVALID")
                .unwrap_err()
                .to_string()
                .contains(r#"invalid INVALID value "soon""#)
        );
    }
}
