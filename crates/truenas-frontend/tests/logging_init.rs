//! Integration test verifying `logging::init` installs the global subscriber
//! with the `tungstenite` trace suppression guard active.

use truenas_frontend::logging::{self, LevelFilter};

#[test]
fn init_installs_one_global_subscriber_with_tungstenite_trace_suppressed() {
    let warning = logging::init(LevelFilter::TRACE, &["truenas_core"], false).unwrap();
    assert_eq!(warning, None);
    assert!(tracing::dispatcher::has_been_set());
    if std::env::var_os("RUST_LOG").is_none() {
        assert!(tracing::enabled!(
            target: "truenas_core",
            tracing::Level::TRACE
        ));
    }
    assert!(!tracing::enabled!(
        target: "tungstenite::protocol::frame",
        tracing::Level::TRACE
    ));

    let again = logging::init(LevelFilter::ERROR, &["truenas_core"], false).unwrap_err();
    let error = truenas_frontend::Error::from(again);
    assert!(error.to_string().starts_with("could not start logging: "));
    if std::env::var_os("RUST_LOG").is_none() {
        assert!(tracing::enabled!(
            target: "truenas_core",
            tracing::Level::TRACE
        ));
    }
}
