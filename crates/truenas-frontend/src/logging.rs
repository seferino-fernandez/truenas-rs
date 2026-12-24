//! Shared tracing subscriber initialization that keeps message contents out of the logs.

use std::{ffi::OsStr, io};

pub use tracing::level_filters::LevelFilter;
use tracing_subscriber::{
    EnvFilter,
    filter::filter_fn,
    fmt::MakeWriter,
    layer::SubscriberExt as _,
    util::{SubscriberInitExt as _, TryInitError},
};

/// Installs the global stderr tracing subscriber for a binary.
///
/// Uses `RUST_LOG` when set; otherwise builds a default filter applying `level`
/// to each entry in `targets`. An invalid `RUST_LOG`, such as a misspelled level, also
/// gets that default, and the returned warning says so. Always suppresses the
/// `tungstenite` and `rmcp` events that dump whole messages, which can hold API keys and
/// passwords.
///
/// # Errors
///
/// Returns [`TryInitError`] if the process already has a global subscriber or logger,
/// and leaves that one in place.
pub fn init(
    level: LevelFilter,
    targets: &[&str],
    ansi: bool,
) -> Result<Option<String>, TryInitError> {
    let rust_log = std::env::var_os(EnvFilter::DEFAULT_ENV);
    let (filter, warning) = select_filter(rust_log.as_deref(), level, targets);
    build_subscriber(filter, ansi, io::stderr).try_init()?;
    Ok(warning)
}

fn select_filter(
    rust_log: Option<&OsStr>,
    level: LevelFilter,
    targets: &[&str],
) -> (EnvFilter, Option<String>) {
    // An empty variable counts as unset, as it does for the settings. So does a list of
    // empty entries.
    let has_entries = |raw: &&OsStr| raw.as_encoded_bytes().iter().any(|&byte| byte != b',');
    let Some(raw) = rust_log.filter(has_entries) else {
        return (default_filter(level, targets), None);
    };
    let directives = raw.to_str();
    let misspelled = directives.and_then(|directives| misspelled_level(directives, targets));
    if misspelled.is_none()
        && let Some(filter) = directives.and_then(|text| EnvFilter::try_new(text).ok())
    {
        return (filter, None);
    }
    let raw = raw.to_string_lossy();
    let reason = misspelled.map_or_else(String::new, |word| format!(" ({word:?} is not a level)"));
    let warning = format!("ignoring invalid RUST_LOG {raw:?}{reason}; using {level}");
    (default_filter(level, targets), Some(warning))
}

/// Finds a lone word that is neither a level nor one of `targets`.
///
/// [`EnvFilter`] takes such a word for the name of a target, so a misspelled level would
/// turn the binary's own logs off without a word.
fn misspelled_level<'a>(directives: &'a str, targets: &[&str]) -> Option<&'a str> {
    directives.split(',').find(|word| {
        !word.is_empty()
            && !word.contains(['=', '['])
            && word.parse::<LevelFilter>().is_err()
            && !targets.iter().any(|target| {
                target.starts_with(word)
                    || word
                        .strip_prefix(target)
                        .is_some_and(|rest| rest.starts_with("::"))
            })
    })
}

fn default_filter(level: LevelFilter, targets: &[&str]) -> EnvFilter {
    let directives = targets
        .iter()
        .map(|target| format!("{target}={level}"))
        .collect::<Vec<_>>()
        .join(",");
    EnvFilter::new(directives)
}

/// The most verbose level allowed for library targets that print whole messages above it.
const MESSAGE_DUMP_LIMITS: [(&str, LevelFilter); 5] = [
    // TRACE prints frames, including the login key as hex.
    ("tungstenite", LevelFilter::DEBUG),
    // DEBUG prints close reasons, which `truenas-core` logs with the login key removed.
    ("tungstenite::protocol", LevelFilter::INFO),
    // TRACE prints call arguments and results.
    ("rmcp", LevelFilter::DEBUG),
    // DEBUG prints lines that do not parse.
    ("rmcp::transport", LevelFilter::INFO),
    // DEBUG prints notifications sent before the first request.
    ("rmcp::service::server", LevelFilter::INFO),
];

fn allow_event(metadata: &tracing::Metadata<'_>) -> bool {
    MESSAGE_DUMP_LIMITS
        .iter()
        .filter(|(target, _)| metadata.target().starts_with(target))
        .all(|(_, most_verbose)| *metadata.level() <= *most_verbose)
        && !is_client_error(metadata)
}

/// Matches the DEBUG event that prints an error sent by the MCP client, which can quote a
/// result. Its target also logs request ids and method names, so only its field tells it apart.
fn is_client_error(metadata: &tracing::Metadata<'_>) -> bool {
    *metadata.level() == tracing::Level::DEBUG
        && metadata.target().starts_with("rmcp")
        && metadata.fields().field("error").is_some()
}

fn build_subscriber<W>(filter: EnvFilter, ansi: bool, writer: W) -> impl tracing::Subscriber
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(filter)
        .with(filter_fn(allow_event))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(ansi)
                .with_writer(writer),
        )
}

#[cfg(test)]
mod tests {
    use super::{LevelFilter, build_subscriber, default_filter, select_filter};
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex, PoisonError};
    use tracing_subscriber::EnvFilter;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    struct CaptureGuard(Arc<Mutex<Vec<u8>>>);

    impl Write for CaptureGuard {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = CaptureGuard;

        fn make_writer(&'a self) -> Self::Writer {
            CaptureGuard(Arc::clone(&self.0))
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8(
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            )
            .unwrap()
        }
    }

    #[test]
    fn valid_rust_log_replaces_the_default_filter() {
        for (raw, expected) in [
            ("truenas_core=debug", "truenas_core=debug"),
            ("DEBUG", "debug"),
            ("truenas_core", "truenas_core=trace"),
            ("truenas_core::jobs", "truenas_core::jobs=trace"),
            ("rustls=info,warn", "rustls=info,warn"),
        ] {
            let (filter, warning) =
                select_filter(Some(raw.as_ref()), LevelFilter::ERROR, &["truenas_core"]);
            assert_eq!(filter.to_string(), expected, "{raw}");
            assert_eq!(warning, None, "{raw}");
        }
    }

    #[test]
    fn empty_rust_log_counts_as_unset() {
        for raw in ["", ","] {
            let (filter, warning) =
                select_filter(Some(raw.as_ref()), LevelFilter::ERROR, &["truenas_core"]);
            assert_eq!(filter.to_string(), "truenas_core=error", "{raw:?}");
            assert_eq!(warning, None, "{raw:?}");
        }
    }

    #[test]
    fn invalid_rust_log_keeps_the_default_filter_and_warns() {
        for (raw, reason) in [
            ("truenas_core=loud", ""),
            ("verbose", " (\"verbose\" is not a level)"),
            ("info,rustls", " (\"rustls\" is not a level)"),
            (
                "truenas_core:debug",
                " (\"truenas_core:debug\" is not a level)",
            ),
            ("truenas_core ", " (\"truenas_core \" is not a level)"),
        ] {
            let (filter, warning) =
                select_filter(Some(raw.as_ref()), LevelFilter::ERROR, &["truenas_core"]);
            assert_eq!(filter.to_string(), "truenas_core=error", "{raw}");
            assert_eq!(
                warning.as_deref(),
                Some(format!("ignoring invalid RUST_LOG {raw:?}{reason}; using error").as_str())
            );
        }
    }

    #[test]
    fn default_filter_applies_level_to_listed_targets_only() {
        let cli = Capture::default();
        tracing::subscriber::with_default(
            build_subscriber(
                default_filter(LevelFilter::INFO, &["truenas_core"]),
                false,
                cli.clone(),
            ),
            || {
                tracing::info!(target: "truenas_core", "client-info");
                tracing::debug!(target: "truenas_core", "client-debug");
                tracing::info!(target: "truenas_mcp", "mcp-info");
            },
        );
        let cli_output = cli.text();
        assert!(cli_output.contains("client-info"), "{cli_output}");
        assert!(!cli_output.contains("client-debug"), "{cli_output}");
        assert!(!cli_output.contains("mcp-info"), "{cli_output}");

        let mcp = Capture::default();
        tracing::subscriber::with_default(
            build_subscriber(
                default_filter(LevelFilter::DEBUG, &["truenas_core", "truenas_mcp", "rmcp"]),
                false,
                mcp.clone(),
            ),
            || {
                tracing::debug!(target: "truenas_core", "client-debug");
                tracing::debug!(target: "truenas_mcp", "mcp-debug");
                tracing::debug!(target: "rmcp", "rmcp-debug");
                tracing::debug!(target: "other", "other-debug");
            },
        );
        let mcp_output = mcp.text();
        for expected in ["client-debug", "mcp-debug", "rmcp-debug"] {
            assert!(mcp_output.contains(expected), "{mcp_output}");
        }
        assert!(!mcp_output.contains("other-debug"), "{mcp_output}");
    }

    #[test]
    fn message_dumps_are_suppressed_even_when_filter_enables_them() {
        let capture = Capture::default();
        let filter = EnvFilter::new("trace,tungstenite::protocol::frame=trace,rmcp::service=trace");
        tracing::subscriber::with_default(build_subscriber(filter, false, capture.clone()), || {
            tracing::trace!(target: "tungstenite", "frame-secret");
            tracing::trace!(target: "tungstenite::protocol::frame", "nested-frame-secret");
            tracing::trace!(target: "rmcp::service", "payload-secret");
            tracing::debug!(target: "rmcp::service::server", "early-notification-secret");
            tracing::debug!(target: "rmcp::transport::async_rw", "malformed-line-secret");
            tracing::debug!(target: "rmcp::service", error = "peer-error-secret");
            tracing::debug!(target: "tungstenite::protocol", "close-reason-secret");
            tracing::debug!(target: "tungstenite", "tungstenite-debug-ok");
            tracing::debug!(target: "rmcp::service", "rmcp-debug-ok");
            tracing::info!(target: "rmcp::transport::async_rw", "rmcp-transport-info-ok");
            tracing::trace!(target: "truenas_core", "client-trace-ok");
        });
        let output = capture.text();
        assert!(!output.contains("secret"), "{output}");
        for expected in [
            "tungstenite-debug-ok",
            "rmcp-debug-ok",
            "rmcp-transport-info-ok",
            "client-trace-ok",
        ] {
            assert!(output.contains(expected), "{output}");
        }
    }

    #[test]
    fn ansi_flag_controls_escape_sequences() {
        for ansi in [false, true] {
            let capture = Capture::default();
            tracing::subscriber::with_default(
                build_subscriber(
                    default_filter(LevelFilter::INFO, &["truenas_core"]),
                    ansi,
                    capture.clone(),
                ),
                || {
                    tracing::info!(target: "truenas_core", "hello");
                },
            );
            let output = capture.text();
            assert!(output.contains("hello"), "{output}");
            assert_eq!(output.contains("\x1b["), ansi, "ansi={ansi}: {output:?}");
        }
    }
}
