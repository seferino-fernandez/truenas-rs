//! Shared settings, arguments, diagnostics and typed changes for the two `TrueNAS` binaries.
pub mod changes;
pub mod cli;
mod config;
mod diagnostic;
mod env;
mod error;
mod files;
mod identity;
pub mod logging;
mod settings;

pub use changes::deserialize_some;
pub use config::{ConfirmDestructive, DEFAULT_MAX_RESPONSE_BYTES, LogConfig, MIN_RESPONSE_BYTES};
pub use diagnostic::{CLOSED_BEFORE_LOGIN, Diagnostic, UNKNOWN_CLASS};
#[cfg(any(test, feature = "test-env"))]
pub use env::MapEnv;
pub use error::{ConfigError, unexpected_response};
pub use identity::SessionIdentity;
pub use settings::{Config, ConfigOverrides};

/// A failure while starting a binary, before it contacts `TrueNAS`.
///
/// Each message includes its cause, so [`std::error::Error::source`] does not repeat it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A setting or its source is invalid.
    #[error("configuration error: {0}")]
    Config(ConfigError),
    /// A required file could not be read.
    #[error("I/O error: {0}")]
    Io(std::io::Error),
    /// A required API credential is absent.
    #[error(transparent)]
    Client(#[from] truenas_core::Error),
    /// The process already has a log subscriber.
    #[error("could not start logging: {0}")]
    Logging(tracing_subscriber::util::TryInitError),
}

impl From<ConfigError> for Error {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<tracing_subscriber::util::TryInitError> for Error {
    fn from(error: tracing_subscriber::util::TryInitError) -> Self {
        Self::Logging(error)
    }
}

/// Result of resolving the binary's settings.
pub type Result<T> = std::result::Result<T, Error>;

/// A failure to load the settings, with the configuration file warnings found before it.
///
/// Print the warnings first. One of them can explain the failure, such as a second
/// configuration file that is not read.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct LoadError {
    /// Why loading failed.
    pub error: Box<Error>,
    /// The warnings about configuration files. [`Config::warnings`] would have returned
    /// them too.
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests;

/// Machine-readable kind of a configuration diagnostic.
pub const CONFIG_ERROR_KIND: &str = "config";
impl Error {
    /// The established diagnostic kind for this input failure.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Config(_) => CONFIG_ERROR_KIND,
            Self::Io(_) => truenas_core::ErrorKind::Io.as_str(),
            Self::Client(core) => core.kind().as_str(),
            Self::Logging(_) => "logging",
        }
    }
}
