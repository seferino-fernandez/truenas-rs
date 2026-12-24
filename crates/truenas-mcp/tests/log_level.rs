//! MCP server default log level tests via `assert_cmd`.

#![expect(clippy::unwrap_used, reason = "unwrap is fine in test helpers")]

use assert_cmd::Command;
use predicates::Predicate;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

const STARTUP_LINE: &str = "truenas-mcp starting";

/// Runs the stdio server against a config file holding `toml` and returns its
/// stderr. Empty stdin ends the stdio session without opening a connection.
fn startup_stderr(toml: &str, configure: impl FnOnce(&mut Command)) -> String {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.toml");
    std::fs::write(&config, toml).unwrap();
    let mut command = Command::cargo_bin("truenas-mcp").unwrap();
    command
        .env_clear()
        .env("NO_COLOR", "1")
        .env("TRUENAS_BASE_URL", "https://nas.example")
        .env("TRUENAS_USERNAME", "rs-admin")
        .env("TRUENAS_API_KEY", "test-key")
        .arg("--config")
        .arg(&config)
        .write_stdin("");
    configure(&mut command);
    let output = command.output().unwrap();
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn unset_log_level_defaults_to_info() {
    let stderr = startup_stderr("", |_| {});
    assert!(contains(STARTUP_LINE).eval(&stderr), "stderr: {stderr}");
}

#[test]
fn piped_logs_have_no_color_codes() {
    let stderr = startup_stderr("", |command| {
        command.env_remove("NO_COLOR");
    });
    assert!(contains(STARTUP_LINE).eval(&stderr), "stderr: {stderr}");
    assert!(!stderr.contains('\x1b'), "stderr: {stderr:?}");
}

#[test]
fn quiet_flag_silences_startup_line() {
    let stderr = startup_stderr("", |command| {
        command.arg("-q");
    });
    assert!(
        contains(STARTUP_LINE).not().eval(&stderr),
        "stderr: {stderr}"
    );
}

#[test]
fn log_level_env_warn_hides_startup_line() {
    let stderr = startup_stderr("", |command| {
        command.env("TRUENAS_LOG_LEVEL", "warn");
    });
    assert!(
        contains(STARTUP_LINE).not().eval(&stderr),
        "stderr: {stderr}"
    );
}

#[test]
fn toml_log_level_warn_hides_startup_line() {
    let stderr = startup_stderr("[log]\nlevel = \"warn\"\n", |_| {});
    assert!(
        contains(STARTUP_LINE).not().eval(&stderr),
        "stderr: {stderr}"
    );
}

#[test]
fn verbosity_flag_beats_configured_level() {
    // `-v` is debug, which shows the startup line the configured `warn` hides.
    let stderr = startup_stderr("[log]\nlevel = \"warn\"\n", |command| {
        command.arg("-v");
    });
    assert!(contains(STARTUP_LINE).eval(&stderr), "stderr: {stderr}");
}

#[test]
fn invalid_log_level_warns_and_falls_back_to_info() {
    let stderr = startup_stderr("", |command| {
        command.env("TRUENAS_LOG_LEVEL", "loud");
    });
    assert!(
        contains("truenas-mcp: warning: ignoring invalid log level \"loud\"")
            .and(contains("using info"))
            .eval(&stderr),
        "stderr: {stderr}"
    );
    assert!(contains(STARTUP_LINE).eval(&stderr), "stderr: {stderr}");
}

#[test]
fn invalid_rust_log_warns_and_falls_back_to_the_configured_level() {
    let stderr = startup_stderr("", |command| {
        command.env("RUST_LOG", "truenas_mcp=loud");
    });
    assert!(
        contains(
            "truenas-mcp: warning: ignoring invalid RUST_LOG \"truenas_mcp=loud\"; using info"
        )
        .eval(&stderr),
        "stderr: {stderr}"
    );
    assert!(contains(STARTUP_LINE).eval(&stderr), "stderr: {stderr}");
}
