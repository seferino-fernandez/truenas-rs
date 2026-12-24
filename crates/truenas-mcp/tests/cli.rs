//! MCP server CLI smoke tests via `assert_cmd`.

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

#[test]
fn invalid_connection_settings_stop_the_server_at_startup() {
    let config = tempfile::NamedTempFile::new().unwrap();
    for (address, user, key, message) in [
        (
            "https://nas.example",
            "",
            "test-key",
            "username is required",
        ),
        ("", "rs-admin", "test-key", "base_url is required"),
        (
            "https://nas.example",
            "rs-admin",
            "",
            "no API key configured",
        ),
        (
            "ws://127.0.0.1",
            "rs-admin",
            "test-key",
            "TrueNAS would revoke",
        ),
        (
            "http://nas.example",
            "rs-admin",
            "test-key",
            "TrueNAS would revoke",
        ),
    ] {
        Command::cargo_bin("truenas-mcp")
            .unwrap()
            .env_clear()
            .env("TRUENAS_BASE_URL", address)
            .env("TRUENAS_USERNAME", user)
            .env("TRUENAS_API_KEY", key)
            .arg("--config")
            .arg(config.path())
            .write_stdin("")
            .assert()
            .code(1)
            .stdout("")
            .stderr(contains(message));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_second_default_config_file_is_reported_at_startup() {
    let directory = tempfile::tempdir().unwrap();
    let [platform, home] = ["xdg", "home/.config"].map(|name| {
        let folder = directory.path().join(name).join("truenas");
        std::fs::create_dir_all(&folder).unwrap();
        folder.join("config.toml")
    });
    std::fs::write(&platform, "username = \"platform\"\n").unwrap();
    std::fs::write(&home, "username = \"home\"\n").unwrap();
    for (address, startup) in [
        ("https://nas.example", "truenas-mcp starting"),
        ("", "base_url is required"),
    ] {
        Command::cargo_bin("truenas-mcp")
            .unwrap()
            .env_clear()
            .env("HOME", directory.path().join("home"))
            .env("XDG_CONFIG_HOME", directory.path().join("xdg"))
            .env("TRUENAS_BASE_URL", address)
            .env("TRUENAS_API_KEY", "test-key")
            .write_stdin("")
            .assert()
            .stderr(contains(startup))
            .stderr(contains(format!(
                "truenas-mcp: warning: using config file {}; {} also exists and is not read",
                platform.display(),
                home.display()
            )));
    }
}

#[test]
fn a_ca_file_without_certificates_is_reported_like_other_startup_errors() {
    let config = tempfile::NamedTempFile::new().unwrap();
    let ca = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(ca.path(), "not a certificate").unwrap();
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .env_clear()
        .env("TRUENAS_BASE_URL", "https://nas.example")
        .env("TRUENAS_USERNAME", "rs-admin")
        .env("TRUENAS_API_KEY", "test-key")
        .env("TRUENAS_TLS_CA_FILE", ca.path())
        .arg("--config")
        .arg(config.path())
        .write_stdin("")
        .assert()
        .code(1)
        .stderr(contains("truenas-mcp: invalid connection setting: "));
}

#[test]
fn connection_flags_appear_only_in_long_help() {
    let help = |flag| {
        let output = Command::cargo_bin("truenas-mcp")
            .unwrap()
            .arg(flag)
            .assert()
            .success();
        String::from_utf8(output.get_output().stdout.clone()).unwrap()
    };
    let long = help("--help");
    let short = help("-h");
    for flag in [
        "--base-url",
        "--username",
        "--api-key",
        "--api-version",
        "--tls-ca-file",
        "--tls-fingerprint",
        "--connect-timeout",
        "--call-timeout",
    ] {
        assert!(long.contains(flag), "{flag} missing from long help");
        assert!(!short.contains(flag), "{flag} visible in short help");
    }
    assert!(long.contains("--read-only"));
    assert!(!long.contains("--access"));
    assert!(!long.contains("--api-key-file"));
    assert!(long.contains("process listings"));
}

#[test]
fn help_lists_verbosity_flags() {
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .stdout(
            contains("--verbose")
                .and(contains("--quiet"))
                .and(contains("RUST_LOG overrides them all")),
        );
}

#[test]
fn completions_generates_static_script() {
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(contains("truenas-mcp"));
}

#[test]
fn completions_generates_nushell_script() {
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .args(["completions", "nushell"])
        .assert()
        .success()
        .stdout(contains("export extern truenas-mcp"));
}

#[test]
fn man_generates_pages() {
    let dir = std::env::temp_dir().join(format!("truenas-mcp-man-test-{}", std::process::id()));
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .args(["man", dir.to_str().unwrap()])
        .assert()
        .success();
    assert!(dir.join("truenas-mcp.1").exists());
}

#[test]
fn dynamic_completion_registration() {
    // With COMPLETE set and no completion args, the binary prints its registration script.
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .env("COMPLETE", "bash")
        .assert()
        .success()
        .stdout(contains("COMPLETE"));
}

#[test]
fn missing_explicit_config_file_is_an_error() {
    let missing = std::env::temp_dir().join(format!(
        "truenas-mcp-missing-config-{}/config.toml",
        std::process::id()
    ));
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .env_clear()
        .arg("--config")
        .arg(&missing)
        .write_stdin("")
        .assert()
        .code(1)
        .stderr(contains(format!(
            "config file {} does not exist",
            missing.display()
        )));
}

#[test]
fn missing_env_config_file_is_an_error_naming_the_variable() {
    Command::cargo_bin("truenas-mcp")
        .unwrap()
        .env_clear()
        .env("TRUENAS_CONFIG", "/nonexistent/truenas/config.toml")
        .write_stdin("")
        .assert()
        .code(1)
        .stderr(contains(
            "config file /nonexistent/truenas/config.toml set by TRUENAS_CONFIG does not exist",
        ));
}
