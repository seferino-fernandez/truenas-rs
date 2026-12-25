use crate::env::MapEnv;
use crate::files::ConfigPathSource;
use crate::{Config, ConfigError, ConfigOverrides, Error, LogConfig};
use clap::Parser as _;
use std::assert_matches;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::level_filters::LevelFilter;
use truenas_core::{ApiVersion, ExposeSecret as _, SecretString, Trust};

#[derive(clap::Parser, Debug)]
struct Flags {
    #[command(flatten)]
    connection: crate::cli::ConnectionArgs<false>,
}

fn bad_flag(flag: &str, value: &str) -> String {
    let error = Flags::try_parse_from(["truenas", flag, value]).unwrap_err();
    assert_eq!(error.exit_code(), 2);
    error.to_string()
}

#[test]
fn overflowing_connect_timeout_flag_quotes_the_value() {
    let value = "999999999999999999999999";
    let error = bad_flag("--connect-timeout", value);
    let expected = format!(
        "error: invalid value '{value}' for '--connect-timeout <SECONDS>': number too large to fit in target type"
    );
    assert_eq!(error.lines().next(), Some(expected.as_str()), "{error}");
}

#[cfg(unix)]
#[test]
fn invalid_utf8_api_key_flag_keeps_the_value_secret() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let key = OsStr::from_bytes(b"key-sentinel-\xff");
    let error =
        Flags::try_parse_from([OsStr::new("truenas"), OsStr::new("--api-key"), key]).unwrap_err();
    assert_eq!(error.exit_code(), 2);
    let error = error.to_string();
    assert!(
        error.contains("invalid --api-key: expected UTF-8"),
        "{error}"
    );
    assert!(!error.contains("key-sentinel"), "{error}");
}

#[cfg(unix)]
#[test]
fn ca_flag_preserves_native_path_bytes() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let path = OsStr::from_bytes(b"ca-\xff.pem");
    let flags =
        Flags::try_parse_from([OsStr::new("truenas"), OsStr::new("--tls-ca-file"), path]).unwrap();
    assert_eq!(
        flags.connection.tls_ca_file.as_deref(),
        Some(Path::new(path))
    );
}

/// Writes `contents` as `config.toml` in a new temp directory, returning
/// both so the directory outlives the test body.
fn config_file(contents: &str) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, contents).unwrap();
    (directory, path)
}

fn load(path: &Path, overrides: &ConfigOverrides, env: &MapEnv) -> Result<Config> {
    Config::load_with_env(Some(path), overrides, env).map_err(|failed| *failed.error)
}

/// Loads `path` with one more environment variable set and returns the error.
fn rejected_env(path: &Path, key: &str, raw: impl Into<std::ffi::OsString>) -> String {
    let env = connection_env().with(key, raw);
    let error = load(path, &ConfigOverrides::default(), &env).unwrap_err();
    error.to_string()
}

fn assert_loaded_key(path: &Path, overrides: &ConfigOverrides, env: &MapEnv, expected: &str) {
    let config = load(path, overrides, env).unwrap();
    assert_eq!(config.api_key.expose_secret(), expected);
}

fn address_and_user() -> MapEnv {
    MapEnv::new()
        .with("TRUENAS_BASE_URL", "https://nas.example")
        .with("TRUENAS_USERNAME", "rs-admin")
}

fn connection_env() -> MapEnv {
    address_and_user().with("TRUENAS_API_KEY", "test-key")
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn config_file_warns_for_group_or_other_permissions() {
    let (_directory, path) = config_file("api_key = \"inline-secret\"\n");
    for mode in [0o600, 0o640, 0o604, 0o644, 0o610] {
        set_mode(&path, mode);
        let config = load(&path, &ConfigOverrides::default(), &address_and_user()).unwrap();
        let expected = format!(
            "config file {} has group or other permissions (mode {mode:04o}); chmod 600 it",
            path.display()
        );
        let expected: Vec<&str> = if mode == 0o600 {
            Vec::new()
        } else {
            vec![expected.as_str()]
        };
        assert_eq!(
            config.warnings().collect::<Vec<_>>(),
            expected,
            "mode {mode:04o}"
        );
        assert_eq!(config.api_key.expose_secret(), "inline-secret");
    }
}

#[cfg(unix)]
#[test]
fn config_and_api_key_file_each_warn_once() {
    let (directory, path) = config_file("");
    let key = directory.path().join("secret");
    std::fs::write(&key, "file-secret\n").unwrap();
    std::fs::write(
        &path,
        format!("api_key_file = {:?}\n", key.to_str().unwrap()),
    )
    .unwrap();

    for env in [
        address_and_user(),
        address_and_user().with("TRUENAS_API_KEY_FILE", &key),
    ] {
        set_mode(&path, 0o600);
        set_mode(&key, 0o600);
        assert_eq!(
            load(&path, &ConfigOverrides::default(), &env)
                .unwrap()
                .warnings()
                .collect::<Vec<_>>(),
            [] as [&str; 0]
        );

        set_mode(&path, 0o640);
        set_mode(&key, 0o604);
        let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
        assert_eq!(
            config.warnings().collect::<Vec<_>>(),
            [
                format!(
                    "config file {} has group or other permissions (mode 0640); chmod 600 it",
                    path.display()
                ),
                format!(
                    "API key file {} has group or other permissions (mode 0604); chmod 600 it",
                    key.display()
                ),
            ]
        );
        assert_eq!(config.api_key.expose_secret(), "file-secret");
    }
}

#[cfg(unix)]
#[test]
fn config_warns_once_when_the_key_file_is_an_alias() {
    let (directory, path) = config_file("# secret\n");
    let alias = directory.path().join("key");
    std::fs::hard_link(&path, &alias).unwrap();
    set_mode(&path, 0o644);
    let env = address_and_user().with("TRUENAS_API_KEY_FILE", &alias);
    let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
    let expected = format!(
        "config file {} has group or other permissions (mode 0644); chmod 600 it",
        path.display()
    );
    assert_eq!(config.warnings().collect::<Vec<_>>(), [expected]);
}

fn missing_secret(directory: &tempfile::TempDir) -> String {
    directory
        .path()
        .join("missing-secret")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn env_api_key_beats_file_value() {
    let (_dir, path) = config_file("api_key = \"from-toml\"");
    assert_loaded_key(
        &path,
        &ConfigOverrides::default(),
        &address_and_user().with("TRUENAS_API_KEY", "from-env"),
        "from-env",
    );
}

#[test]
fn toml_value_and_file_conflict_errors() {
    let (_dir, path) = config_file("api_key = \"a\"\napi_key_file = \"/tmp/x\"");
    let error = load(&path, &ConfigOverrides::default(), &address_and_user()).unwrap_err();
    assert_matches!(error, Error::Config(ConfigError::ApiKeySourceConflict));
}

fn assert_missing_key(path: &Path, env: &MapEnv) {
    let err = load(path, &ConfigOverrides::default(), env).unwrap_err();
    assert_matches!(
        err,
        Error::Client(truenas_core::Error::MissingApiKey),
        "{err:?}"
    );
}

#[test]
fn missing_api_key_is_rejected() {
    let (_directory, path) = config_file("");
    let err = load(&path, &ConfigOverrides::default(), &address_and_user()).unwrap_err();
    assert_matches!(err, Error::Client(truenas_core::Error::MissingApiKey));
}

#[test]
fn empty_env_api_key_wins_and_is_rejected() {
    let (_directory, path) = config_file("api_key = \"toml-key\"\n");
    let env = address_and_user().with("TRUENAS_API_KEY", "");
    assert_missing_key(&path, &env);
}

#[test]
fn base_url_env_overrides_default() {
    let (_directory, path) = config_file("");
    let env = connection_env().with("TRUENAS_BASE_URL", "https://api.example.test");
    let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
    assert_eq!(config.base_url.as_str(), "https://api.example.test");
}

#[test]
fn api_key_file_is_read_and_trimmed() {
    use std::io::Write;

    let mut file = tempfile::NamedTempFile::new().unwrap();
    write!(file, "  secret-key\n\n").unwrap();
    let secret_path = file.path().to_str().unwrap().to_string();

    let env = address_and_user().with("TRUENAS_API_KEY_FILE", secret_path);
    let (_dir, path) = config_file("");
    assert_loaded_key(&path, &ConfigOverrides::default(), &env, "secret-key");
}

#[test]
fn toml_layer_applies_when_nothing_overrides_it() {
    let (_directory, path) = config_file(
        "username = \"rs-admin\"\nbase_url = \"https://toml.example.test\"\napi_key = \"toml-key\"\n\
             [log]\nlevel = \"warn\"\n[timeouts]\ncall_secs = 45\n",
    );
    let config = load(&path, &ConfigOverrides::default(), &MapEnv::new()).unwrap();
    assert_eq!(config.base_url.as_str(), "https://toml.example.test");
    assert_eq!(config.api_key.expose_secret(), "toml-key");
    assert_eq!(config.log, (LevelFilter::WARN, None));
    assert_eq!(config.log_level(), LevelFilter::WARN);
    assert_eq!(config.call_secs.as_secs(), 45);
}

#[test]
fn env_api_key_file_beats_toml_api_key() {
    let (directory, path) = config_file("api_key = \"toml-key\"\n");
    let secret = directory.path().join("api-key");
    std::fs::write(&secret, "file-key\n").unwrap();
    let env = address_and_user().with("TRUENAS_API_KEY_FILE", &secret);
    assert_loaded_key(&path, &ConfigOverrides::default(), &env, "file-key");
}

#[test]
fn env_api_key_beats_env_api_key_file_without_reading_it() {
    let (directory, path) = config_file("");
    let env = address_and_user()
        .with("TRUENAS_API_KEY", "env-key")
        .with("TRUENAS_API_KEY_FILE", missing_secret(&directory));
    assert_loaded_key(&path, &ConfigOverrides::default(), &env, "env-key");
}

#[test]
fn env_api_key_beats_toml_api_key_file_without_reading_it() {
    let directory = tempfile::tempdir().unwrap();
    let toml = format!("api_key_file = {:?}\n", missing_secret(&directory));
    let (_config_directory, path) = config_file(&toml);
    let env = address_and_user().with("TRUENAS_API_KEY", "env-key");
    assert_loaded_key(&path, &ConfigOverrides::default(), &env, "env-key");
}

#[test]
fn api_key_override_wins_without_reading_env_api_key_file() {
    let (directory, path) = config_file("api_key = \"toml-key\"\n");
    let env = address_and_user()
        .with("TRUENAS_API_KEY", "env-key")
        .with("TRUENAS_API_KEY_FILE", missing_secret(&directory));
    let overrides = ConfigOverrides {
        api_key: Some(SecretString::from("cli-key")),
        ..ConfigOverrides::default()
    };
    assert_loaded_key(&path, &overrides, &env, "cli-key");
}

#[test]
fn empty_api_key_override_wins_and_is_rejected() {
    // The empty override still wins: no lower layer is read, not even the
    // missing TRUENAS_API_KEY_FILE, and the blank key is then refused rather
    // than replaced by the env or TOML key.
    let (directory, path) = config_file("api_key = \"from-toml\"\n");
    let env = address_and_user()
        .with("TRUENAS_API_KEY", "from-env")
        .with("TRUENAS_API_KEY_FILE", missing_secret(&directory));
    for blank in ["", " ", "\t\n"] {
        let overrides = ConfigOverrides {
            api_key: Some(SecretString::from(blank)),
            ..ConfigOverrides::default()
        };
        let err = load(&path, &overrides, &env).unwrap_err();
        assert_matches!(
            err,
            Error::Client(truenas_core::Error::MissingApiKey),
            "{blank:?}: {err:?}"
        );
    }
}

#[test]
fn whitespace_api_key_from_env_toml_or_file_is_rejected_naming_the_sources() {
    let (directory, secret_path) = config_file(" \n");
    for (toml, env) in [
        (
            String::new(),
            address_and_user().with("TRUENAS_API_KEY", "  "),
        ),
        ("api_key = \" \"\n".to_string(), address_and_user()),
        (
            format!("api_key_file = {:?}\n", secret_path.display().to_string()),
            address_and_user(),
        ),
    ] {
        let path = directory.path().join("main.toml");
        std::fs::write(&path, &toml).unwrap();
        let err = load(&path, &ConfigOverrides::default(), &env).unwrap_err();
        let message = err.to_string();
        assert_matches!(
            err,
            Error::Client(truenas_core::Error::MissingApiKey),
            "{toml}: {err:?}"
        );
        for source in [
            "TRUENAS_API_KEY",
            "TRUENAS_API_KEY_FILE",
            "--api-key",
            "api_key",
        ] {
            assert!(message.contains(source), "{message}");
        }
    }
}

#[test]
fn newline_only_api_key_file_is_rejected() {
    let (directory, path) = config_file("api_key = \"toml-key\"\n");
    let secret = directory.path().join("api-key");
    std::fs::write(&secret, "\n").unwrap();
    let env = address_and_user().with("TRUENAS_API_KEY_FILE", &secret);
    assert_missing_key(&path, &env);
}

#[test]
fn base_url_override_beats_env_and_toml() {
    let (_directory, path) = config_file("base_url = \"https://toml.example.test\"\n");
    let env = connection_env().with("TRUENAS_BASE_URL", "https://env.example.test");
    let overrides = ConfigOverrides {
        base_url: Some("https://cli.example.test".parse().unwrap()),
        ..ConfigOverrides::default()
    };
    let config = load(&path, &overrides, &env).unwrap();
    assert_eq!(config.base_url.as_str(), "https://cli.example.test");
}

#[test]
fn env_beats_toml_for_log_level_and_timeouts() {
    let (_directory, path) =
        config_file("[log]\nlevel = \"warn\"\n[timeouts]\ncall_secs = 45\nconnect_secs = 5\n");
    let env = connection_env()
        .with("TRUENAS_LOG_LEVEL", "debug")
        .with("TRUENAS_TIMEOUTS_CALL_SECS", "60")
        .with("TRUENAS_TIMEOUTS_CONNECT_SECS", " 3\n");
    let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
    assert_eq!(config.log, (LevelFilter::DEBUG, None));
    assert_eq!(config.call_secs.as_secs(), 60);
    assert_eq!(config.connect_secs.as_secs(), 3);
}

#[test]
fn blank_timeout_env_keeps_toml_value() {
    let (_directory, path) = config_file("[timeouts]\ncall_secs = 45\n");
    for blank in ["", " \t "] {
        let env = connection_env().with("TRUENAS_TIMEOUTS_CALL_SECS", blank);
        let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
        assert_eq!(config.call_secs.as_secs(), 45, "{blank:?}");
    }
}

#[test]
fn invalid_timeout_env_fails_naming_variable_and_value() {
    let (_directory, path) = config_file("");
    for var in [
        "TRUENAS_TIMEOUTS_CALL_SECS",
        "TRUENAS_TIMEOUTS_CONNECT_SECS",
    ] {
        for raw in ["xyz", "-1", "1.5"] {
            let env = connection_env().with(var, raw);
            let err = load(&path, &ConfigOverrides::default(), &env).unwrap_err();
            assert_matches!(
                err,
                Error::Config(ConfigError::InvalidEnvValue { .. }),
                "{var}={raw}: {err:?}"
            );
            let message = err.to_string();
            assert!(
                message.contains(&format!("invalid {var} value {raw:?}")),
                "{var}={raw}: {message}"
            );
        }
    }
}

#[test]
fn invalid_environment_settings_quote_the_rejected_values() {
    let (_directory, path) = config_file("");
    for (key, raw, expected) in [
        (
            "TRUENAS_TIMEOUTS_CONNECT_SECS",
            " 999999999999999999999999 ",
            r#"configuration error: invalid TRUENAS_TIMEOUTS_CONNECT_SECS value " 999999999999999999999999 ": number too large to fit in target type"#,
        ),
        (
            "TRUENAS_BASE_URL",
            " https://nas.example/ui ",
            r#"configuration error: invalid TRUENAS_BASE_URL value " https://nas.example/ui ": expected an https:// or wss:// address without credentials, path, query or fragment"#,
        ),
        (
            "TRUENAS_USERNAME",
            "   ",
            r#"configuration error: invalid TRUENAS_USERNAME value "   ": username is required"#,
        ),
        (
            "TRUENAS_MCP_CONFIRM_DESTRUCTIVE",
            " sometimes ",
            r#"configuration error: invalid TRUENAS_MCP_CONFIRM_DESTRUCTIVE value " sometimes ": expected auto, require or off"#,
        ),
        (
            "TRUENAS_MCP_MAX_RESPONSE_BYTES",
            " 1000 ",
            "configuration error: TRUENAS_MCP_MAX_RESPONSE_BYTES value 1000 is below the minimum of 1024 bytes (1 KiB). The default is 64 KiB.",
        ),
        (
            "TRUENAS_MCP_MAX_RESPONSE_BYTES",
            " huge ",
            r#"configuration error: invalid TRUENAS_MCP_MAX_RESPONSE_BYTES value " huge ": invalid digit found in string"#,
        ),
    ] {
        assert_eq!(rejected_env(&path, key, raw), expected, "{key}");
    }
}

fn assert_invalid_connection_timeout(
    path: &Path,
    overrides: &ConfigOverrides,
    env: &MapEnv,
    expected: &str,
) {
    let err = load(path, overrides, env).unwrap_err();
    assert_matches!(
        err,
        Error::Config(ConfigError::Parse { ref message, line: 2, column, .. })
            if message.contains(expected) && column > 0,
        "{expected}: {err}"
    );
}

#[test]
fn zero_timeout_flags_name_the_setting() {
    for flag in ["--connect-timeout", "--call-timeout"] {
        let error = bad_flag(flag, "0");
        assert!(
            error.contains(flag) && error.contains("at least 1 second"),
            "{error}"
        );
    }
}

#[test]
fn zero_timeout_env_names_the_variable() {
    let (_directory, path) = config_file("");
    for var in [
        "TRUENAS_TIMEOUTS_CONNECT_SECS",
        "TRUENAS_TIMEOUTS_CALL_SECS",
    ] {
        let env = connection_env().with(var, " 0 ");
        let err = load(&path, &ConfigOverrides::default(), &env).unwrap_err();
        assert_matches!(
            &err,
            Error::Config(ConfigError::InvalidEnvValue { key, raw, .. })
                if key == var && raw == " 0 ",
            "{var}: {err}"
        );
    }
}

#[test]
fn zero_timeout_file_values_name_the_setting() {
    let env = connection_env();
    for (field, expected) in [
        ("connect_secs", "timeouts.connect_secs"),
        ("call_secs", "timeouts.call_secs"),
    ] {
        let (_directory, path) = config_file(&format!("[timeouts]\n{field} = 0\n"));
        assert_invalid_connection_timeout(&path, &ConfigOverrides::default(), &env, expected);
    }
}

#[test]
fn one_second_timeouts_are_accepted_even_when_overriding_zeros() {
    let (_one_second_dir, one_second) =
        config_file("[timeouts]\nconnect_secs = 1\ncall_secs = 1\n");
    let (_zeros_dir, zeros) = config_file("[timeouts]\nconnect_secs = 0\ncall_secs = 0\n");
    let defaults = ConfigOverrides::default();
    let flags = ConfigOverrides {
        connect_secs: Some(Duration::from_secs(1)),
        call_secs: Some(Duration::from_secs(1)),
        ..ConfigOverrides::default()
    };
    let env = connection_env();
    let env_ones = connection_env()
        .with("TRUENAS_TIMEOUTS_CONNECT_SECS", "1")
        .with("TRUENAS_TIMEOUTS_CALL_SECS", "1");
    let env_zeros = connection_env()
        .with("TRUENAS_TIMEOUTS_CONNECT_SECS", "0")
        .with("TRUENAS_TIMEOUTS_CALL_SECS", "0");
    for (path, overrides, source) in [
        (&one_second, &defaults, &env),
        (&zeros, &defaults, &env_ones),
        (&zeros, &flags, &env_zeros),
    ] {
        let timeouts = load(path, overrides, source).unwrap();
        assert_eq!(timeouts.connect_secs.as_secs(), 1);
        assert_eq!(timeouts.call_secs.as_secs(), 1);
    }
}

// SHA-256 fingerprint of the ISRG Root X1 certificate.
const ROOT_FINGERPRINT: &str = "96:BC:EC:06:26:49:76:F3:74:60:77:9A:CF:28:C5:A7:CF:E8:A3:C0:AA:E1:1A:8F:FC:EE:05:C0:BD:DF:08:C6";

#[test]
fn connection_settings_use_flag_environment_file_and_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("both.pem");
    std::fs::write(
        &bundle,
        concat!(
            include_str!("../tests/certs/ISRG_Root_X1.pem"),
            include_str!("../tests/certs/ISRG_Root_X2.pem")
        ),
    )
    .unwrap();
    let x1 = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/certs/ISRG_Root_X1.pem");
    let x2 = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/certs/ISRG_Root_X2.pem");
    let (_directory, path) = config_file(&format!(
        "base_url = \"https://nas.example\"\napi_key = \"test-key\"\nusername = \"truenas_admin\"\napi_version = \"v25.10.5\"\n[tls]\nca_file = {x1:?}\n[timeouts]\nconnect_secs = 5\ncall_secs = 30\n[mcp]\nread_only = true\n"
    ));
    let env = MapEnv::new()
        .with("TRUENAS_USERNAME", "root")
        .with("TRUENAS_API_VERSION", "current")
        .with("TRUENAS_MCP_READ_ONLY", "false")
        .with("TRUENAS_TLS_CA_FILE", x2)
        .with("TRUENAS_TIMEOUTS_CONNECT_SECS", "15")
        .with("TRUENAS_TIMEOUTS_CALL_SECS", "90");
    let flags = ConfigOverrides {
        username: Some("admin".into()),
        api_version: Some("v27.0.0".parse().unwrap()),
        read_only: Some(true),
        tls_ca_file: Some(bundle.clone()),
        connect_secs: Some(Duration::from_secs(20)),
        call_secs: Some(Duration::from_secs(120)),
        ..ConfigOverrides::default()
    };

    for (config, username, api, read_only, ca, connect, call) in [
        (
            load(&path, &flags, &env).unwrap(),
            "admin",
            ApiVersion::exact("v27.0.0").unwrap(),
            true,
            bundle.to_str().unwrap(),
            20,
            120,
        ),
        (
            load(&path, &ConfigOverrides::default(), &env).unwrap(),
            "root",
            ApiVersion::current(),
            false,
            x2,
            15,
            90,
        ),
        (
            load(&path, &ConfigOverrides::default(), &MapEnv::new()).unwrap(),
            "truenas_admin",
            ApiVersion::exact("v25.10.5").unwrap(),
            true,
            x1,
            5,
            30,
        ),
    ] {
        assert_eq!(config.username, username);
        assert_eq!(config.api_version, api);
        assert_eq!(config.read_only, read_only);
        assert_matches!(config.trust, Trust::CaPem(ref pem) if *pem == std::fs::read(ca).unwrap());
        assert_eq!(config.connect_secs.as_secs(), connect);
        assert_eq!(config.call_secs.as_secs(), call);
    }
}

#[test]
fn default_connection_settings_are_typed() {
    let (_empty_dir, empty_path) = config_file("");
    let config = load(&empty_path, &ConfigOverrides::default(), &connection_env()).unwrap();
    assert_eq!(config.username, "rs-admin");
    assert_eq!(config.api_version, ApiVersion::pinned());
    assert!(!config.read_only);
    assert_matches!(config.trust, Trust::SystemStore);
    assert_eq!(config.connect_secs.as_secs(), 10);
    assert_eq!(config.call_secs.as_secs(), 60);
}

#[test]
fn typed_connection_settings_validate_the_winning_value() {
    let (_directory, path) =
        config_file("api_version = \"latest\"\n[mcp]\nconfirm_destructive = \"maybe\"");
    let env = connection_env()
        .with("TRUENAS_API_VERSION", "v27.0.0-RC.1")
        .with("TRUENAS_MCP_CONFIRM_DESTRUCTIVE", "ALWAYS")
        .with("TRUENAS_TIMEOUTS_CONNECT_SECS", "-1");
    let mut flags = ConfigOverrides {
        api_version: Some("current".parse().unwrap()),
        confirm_destructive: Some(crate::ConfirmDestructive::Require),
        connect_secs: Some(Duration::from_secs(10)),
        ..ConfigOverrides::default()
    };
    let config = load(&path, &flags, &env).unwrap();
    assert_eq!(config.api_version, ApiVersion::current());
    assert_eq!(
        config.confirm_destructive,
        crate::ConfirmDestructive::Require
    );
    assert_eq!(config.connect_secs.as_secs(), 10);

    flags.confirm_destructive = None;
    let env_confirm_error = load(&path, &flags, &env).unwrap_err();
    assert!(
        env_confirm_error
            .to_string()
            .contains(r#"invalid TRUENAS_MCP_CONFIRM_DESTRUCTIVE value "ALWAYS""#)
    );
    assert_matches!(
        env_confirm_error,
        Error::Config(ConfigError::InvalidEnvValue { key, .. }) if key == "TRUENAS_MCP_CONFIRM_DESTRUCTIVE"
    );
    let file_confirm_error = load(&path, &flags, &connection_env()).unwrap_err();
    assert_file_parse_error(file_confirm_error, "mcp.confirm_destructive:");

    flags.api_version = None;
    let env_version_error = load(&path, &flags, &env).unwrap_err();
    assert_matches!(
        env_version_error,
        Error::Config(ConfigError::InvalidEnvValue { key, .. }) if key == "TRUENAS_API_VERSION"
    );
    let file_version_error = load(&path, &flags, &connection_env()).unwrap_err();
    assert_file_parse_error(file_version_error, "api_version:");
}

#[test]
fn fingerprint_precedence_normalization_and_tls_conflict() {
    let (_directory, path) = config_file("[tls]\nfingerprint = \"invalid\"");
    let env = connection_env().with("TRUENAS_TLS_FINGERPRINT", ROOT_FINGERPRINT);
    let from_env = load(&path, &ConfigOverrides::default(), &env).unwrap();
    let unseparated = ROOT_FINGERPRINT.replace(':', "");
    let normalized = unseparated.to_ascii_lowercase();
    assert_matches!(from_env.trust, Trust::Fingerprint(pin) if pin.to_string() == normalized);

    let flags = ConfigOverrides {
        tls_fingerprint: Some(unseparated.parse().unwrap()),
        ..ConfigOverrides::default()
    };
    let invalid_env = connection_env().with("TRUENAS_TLS_FINGERPRINT", "invalid");
    let from_flag = load(&path, &flags, &invalid_env).unwrap();
    assert_matches!(from_flag.trust, Trust::Fingerprint(pin) if pin.to_string() == normalized);

    let (_valid_directory, valid_path) =
        config_file(&format!("[tls]\nfingerprint = {ROOT_FINGERPRINT:?}\n"));
    let from_file = load(&valid_path, &ConfigOverrides::default(), &connection_env()).unwrap();
    assert_matches!(from_file.trust, Trust::Fingerprint(pin) if pin.to_string() == normalized);

    let ca_env = connection_env().with("TRUENAS_TLS_CA_FILE", "/etc/ssl/certs/ISRG_Root_X1.pem");
    let conflict = load(&valid_path, &ConfigOverrides::default(), &ca_env).unwrap_err();
    assert_matches!(conflict, Error::Config(ConfigError::TlsTrustSourceConflict));

    let error = bad_flag("--tls-fingerprint", &"F".repeat(63));
    assert!(
        error.contains("--tls-fingerprint") && error.contains("64 hexadecimal"),
        "{error}"
    );
}

#[test]
fn base_url_normalizes_wss_and_rejects_paths() {
    let (_directory, path) = config_file("");
    let flags = ConfigOverrides {
        base_url: Some("wss://[::1]:8443".parse().unwrap()),
        ..ConfigOverrides::default()
    };
    let config = load(&path, &flags, &connection_env()).unwrap();
    assert_eq!(config.base_url.as_str(), "https://[::1]:8443");

    for invalid in ["https://nas.example/ui", "https://nas.example/ui/.."] {
        let error = bad_flag("--base-url", invalid);
        assert!(
            error.contains("--base-url")
                && error.contains("without credentials, path, query or fragment"),
            "{error}"
        );
    }
}

#[test]
fn base_url_rejects_userinfo_from_flag_and_file() {
    for address in ["https://u:p@h", "https://u@h", "wss://u:p@h"] {
        let (_dir, path) = config_file(&format!("base_url = {address:?}"));
        let env = connection_env().with("TRUENAS_BASE_URL", " ");
        for error in [
            bad_flag("--base-url", address),
            load(&path, &ConfigOverrides::default(), &env)
                .unwrap_err()
                .to_string(),
        ] {
            assert!(
                error.contains("without credentials, path, query or fragment"),
                "{error}"
            );
            assert!(!error.contains(address), "{error}");
        }
    }
}

#[test]
fn base_url_env_rejects_userinfo_without_echoing_value() {
    let (_directory, path) = config_file("");
    let flags = ConfigOverrides::default();
    for address in [
        "https://u:s3cret-pw@h",
        "https://u:p@h",
        "https://u@h",
        "wss://u:p@h",
    ] {
        let env = connection_env().with("TRUENAS_BASE_URL", address);
        let message = load(&path, &flags, &env).unwrap_err().to_string();
        assert!(message.contains("TRUENAS_BASE_URL"), "{message}");
        assert!(
            message.contains("without credentials, path, query or fragment"),
            "{message}"
        );
        assert!(!message.contains("s3cret-pw"));
        assert!(!message.contains(address));
    }

    let config = load(&path, &flags, &connection_env()).unwrap();
    assert_eq!(config.base_url.as_str(), "https://nas.example");
}

#[test]
fn only_the_winning_address_must_be_secure() {
    let (_directory, path) =
        config_file("base_url = \"http://nas.example\"\nusername = \"rs-admin\"");
    let env = MapEnv::new().with("TRUENAS_API_KEY", "key with\na newline");
    let overrides = ConfigOverrides::default();
    let error = load(&path, &overrides, &env).unwrap_err();
    assert_matches!(error, Error::Config(_));
    assert!(error.to_string().contains("TrueNAS would revoke"));

    let secured = env.with("TRUENAS_BASE_URL", "wss://nas.example:8443");
    let config = load(&path, &overrides, &secured).unwrap();
    assert_eq!(config.base_url.as_str(), "https://nas.example:8443");
    assert_eq!(config.api_key.expose_secret(), "key with\na newline");
}

#[test]
fn unset_log_level_is_none() {
    let (_dir, path) = config_file("");
    for default in [LevelFilter::WARN, LevelFilter::ERROR] {
        let flags = ConfigOverrides::default().with_logging(None, default);
        let config = load(&path, &flags, &connection_env()).unwrap();
        assert_eq!(config.log, (default, None));
    }
}

fn missing_message(err: Error) -> String {
    let Error::Config(config @ ConfigError::FileNotFound { .. }) = err else {
        panic!("expected ConfigError::FileNotFound, got {err:?}");
    };
    config.to_string()
}

#[test]
fn missing_explicit_config_file_errors_with_path() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("typo.toml");
    let err = load(&missing, &ConfigOverrides::default(), &MapEnv::new()).unwrap_err();
    let message = missing_message(err);
    assert_eq!(
        message,
        format!("config file {} does not exist", missing.display())
    );
}

#[test]
fn missing_env_config_file_errors_with_path_and_variable() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("typo.toml");
    let env = MapEnv::new().with("TRUENAS_CONFIG", &missing);
    let failed = Config::load_with_env(None, &ConfigOverrides::default(), &env).unwrap_err();
    let message = missing_message(*failed.error);
    assert_eq!(
        message,
        format!(
            "config file {} set by TRUENAS_CONFIG does not exist",
            missing.display()
        )
    );
}

#[test]
fn explicit_config_path_under_a_regular_file_errors_with_path() {
    let (_directory, path) = config_file("");
    let missing = path.join("x.toml");
    let err = load(&missing, &ConfigOverrides::default(), &MapEnv::new()).unwrap_err();
    let message = missing_message(err);
    assert!(
        message.contains(&missing.display().to_string()),
        "{message}"
    );
}

#[test]
fn missing_default_config_file_loads_defaults() {
    // The default location is injected so the test never reads the real home config.
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("config.toml");
    let config = Config::load_resolved(
        Some((missing, ConfigPathSource::Default)),
        &ConfigOverrides::default(),
        &connection_env(),
    )
    .unwrap();
    assert_eq!(config.base_url.as_str(), "https://nas.example");
    assert_eq!(config.api_key.expose_secret(), "test-key");
    assert_eq!(config.call_secs.as_secs(), 60);
}

#[test]
fn unreadable_explicit_config_file_keeps_io_error() {
    let directory = tempfile::tempdir().unwrap();
    let err = load(
        directory.path(),
        &ConfigOverrides::default(),
        &MapEnv::new(),
    )
    .unwrap_err();
    assert_matches!(err, Error::Io(_), "got {err:?}");
}

#[test]
fn toml_syntax_error_reports_position_without_the_source_line() {
    let (_directory, path) =
        config_file("base_url = \"https://x.test\"\napi_key = \"SENTINEL-SECRET\" junk\n");
    let err = load(&path, &ConfigOverrides::default(), &MapEnv::new()).unwrap_err();
    let message = err.to_string();
    assert!(!message.contains("SENTINEL"), "{message}");
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(message.contains("line 2, column "), "{message}");
}

#[test]
fn toml_type_error_masks_the_offending_value() {
    let (_directory, path) = config_file("api_key = 123456789\n");
    let err = load(&path, &ConfigOverrides::default(), &MapEnv::new()).unwrap_err();
    let message = err.to_string();
    assert!(!message.contains("123456789"), "{message}");
    assert!(message.contains("line 1, column 11"), "{message}");
    assert!(message.contains("api_key: expected a string"), "{message}");
}

#[test]
fn describe_toml_error_without_a_span_is_the_message_alone() {
    let error = ConfigError::Parse {
        path: "config.toml".into(),
        line: 0,
        column: 0,
        message: "invalid TOML syntax".into(),
    };
    assert_eq!(
        error.to_string(),
        "invalid config file config.toml: invalid TOML syntax"
    );
}

// Use the real setting schema and parser for every adversarial string.
fn invalid_file_value(setting: &str, value: &str, expected: &str) {
    let (table, key) = setting.split_once('.').unwrap_or(("", setting));
    let header = if table.is_empty() {
        String::new()
    } else {
        format!("[{table}]\n")
    };
    let (_dir, path) = config_file(&format!("{header}{key} = {value:?}"));
    let error = load(&path, &ConfigOverrides::default(), &connection_env())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(setting) && error.contains(expected),
        "{error}"
    );
    assert!(
        error.contains(&path.display().to_string()) && error.contains("column "),
        "{error}"
    );
    assert!(!error.contains(value), "{error}");
    for marker in ["SENTINEL", "SECRET"] {
        assert!(!error.contains(marker), "{error}");
    }
}

#[test]
fn mask_quoted_values_masks_both_delimiters_and_an_unterminated_one() {
    for value in ["SENTINEL", "123456", "ab\"cd", "secret, expected"] {
        invalid_file_value("timeouts.call_secs", value, "an integer");
    }
}

#[test]
fn mask_quoted_values_keeps_the_expected_tail() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "SENTINEL, expected one of token, oauth, none",
        "auto, require or off",
    );
}

#[test]
fn mask_quoted_values_masks_a_marker_inside_a_double_quoted_value() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "a, expected SENTINEL",
        "auto, require or off",
    );
}

#[test]
fn mask_quoted_values_masks_a_backtick_injected_marker() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "x`, expected SECRET",
        "auto, require or off",
    );
}

#[test]
fn mask_quoted_values_without_a_marker_masks_from_the_first_delimiter() {
    for value in ["a`b", "missing field api_key"] {
        invalid_file_value("mcp.confirm_destructive", value, "auto, require or off");
    }
}

#[test]
fn mask_quoted_values_masks_a_marker_followed_by_a_non_schema_tail() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "x, expected S",
        "auto, require or off",
    );
}

#[test]
fn mask_quoted_values_masks_a_tail_holding_a_quote_outside_a_list() {
    for value in ["a, expected u16\", SECRET", "a, expected `token` SECRET"] {
        invalid_file_value("mcp.confirm_destructive", value, "auto, require or off");
    }
}

#[test]
fn mask_quoted_values_keeps_each_name_list_form() {
    for value in [
        "SENTINEL, expected one of `token`, `oauth`, `none`",
        "SENTINEL, expected `token` or `oauth`",
        "SENTINEL, expected `token`",
    ] {
        invalid_file_value("mcp.confirm_destructive", value, "auto, require or off");
    }
}

#[test]
fn mask_quoted_values_keeps_a_type_description() {
    for value in ["SENTINEL, expected u16", "SENTINEL, expected a string"] {
        invalid_file_value("timeouts.call_secs", value, "an integer");
    }
}

#[test]
fn unknown_variant_round_trip_keeps_the_expected_text_but_not_the_value() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "SENTINEL",
        "auto, require or off",
    );
}

#[test]
fn wrong_type_round_trip_keeps_the_expected_text_but_not_the_value() {
    invalid_file_value("timeouts.call_secs", "abc", "an integer");
}

#[test]
fn backtick_injected_variant_names_the_valid_variants_but_not_the_value() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "x`, expected SECRET",
        "auto, require or off",
    );
}

#[test]
fn unknown_variant_error_names_the_valid_variants_but_not_the_value() {
    invalid_file_value(
        "mcp.confirm_destructive",
        "SENTINEL-SECRET",
        "auto, require or off",
    );
}

#[test]
fn resolve_level_flag_beats_config_beats_default() {
    let unset = LogConfig::default();
    let configured = crate::config::LOG("debug").unwrap();
    assert_eq!(
        unset.resolve_level(None, LevelFilter::INFO),
        (LevelFilter::INFO, None)
    );
    assert_eq!(
        unset.resolve_level(None, LevelFilter::ERROR),
        (LevelFilter::ERROR, None)
    );
    assert_eq!(
        configured.resolve_level(None, LevelFilter::INFO),
        (LevelFilter::DEBUG, None)
    );
    assert_eq!(
        configured.resolve_level(Some(LevelFilter::WARN), LevelFilter::INFO),
        (LevelFilter::WARN, None)
    );
}

#[test]
fn resolve_level_warns_and_falls_back_on_an_invalid_value() {
    let log = crate::config::LOG("loud").unwrap();
    let (level, warning) = log.resolve_level(None, LevelFilter::INFO);
    assert_eq!(level, LevelFilter::INFO);
    assert_eq!(
        warning.as_deref(),
        Some(
            "ignoring invalid log level \"loud\" (expected trace, debug, info, \
                 warn, error or off); using info"
        )
    );
}

#[test]
fn unknown_mcp_key_lists_the_table_keys() {
    let (_dir, path) = config_file("[mcp]\nmax_response_size = 4096");
    let error = load(&path, &ConfigOverrides::default(), &connection_env())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("line 2, column 1")
            && error.contains("unknown key mcp.max_response_size")
            && error.contains("valid keys: confirm_destructive, max_response_bytes"),
        "{error}"
    );
}
#[test]
fn unknown_core_keys_name_their_table() {
    for (text, key, valid) in [
        ("usernme = 1", "usernme", "username"),
        ("[tls]\nca_path = 1", "tls.ca_path", "ca_file, fingerprint"),
        ("[unknown]\nfoo = 1", "unknown", "timeouts"),
    ] {
        let (_dir, path) = config_file(text);
        let error = load(&path, &ConfigOverrides::default(), &connection_env())
            .unwrap_err()
            .to_string();
        assert!(error.contains(key) && error.contains(valid), "{error}");
    }
}
#[test]
fn missing_key_and_ca_files_name_their_setting_but_not_the_value() {
    let (_dir, path) = config_file("");
    let connection = MapEnv::new()
        .with("TRUENAS_BASE_URL", "https://nas.example")
        .with("TRUENAS_USERNAME", "rs-admin");
    for (env, setting) in [
        (
            connection
                .clone()
                .with("TRUENAS_API_KEY_FILE", "1-pasted-key"),
            "cannot read the API key file (api_key_file): ",
        ),
        (
            connection
                .with("TRUENAS_API_KEY", "test-key")
                .with("TRUENAS_TLS_CA_FILE", "1-pasted-key"),
            "cannot read the CA file (tls.ca_file): ",
        ),
    ] {
        let error = load(&path, &ConfigOverrides::default(), &env)
            .unwrap_err()
            .to_string();
        assert!(error.contains(setting), "{error}");
        assert!(!error.contains("1-pasted-key"), "{error}");
    }
}
#[test]
fn missing_ca_fails_at_resolution() {
    let (dir, path) = config_file("");
    let env = connection_env().with("TRUENAS_TLS_CA_FILE", dir.path().join("missing.pem"));
    assert_matches!(load(&path,&ConfigOverrides::default(),&env),Err(Error::Io(err)) if err.kind()==std::io::ErrorKind::NotFound);
}
#[test]
fn syntax_before_a_key_has_a_location() {
    let (_dir, path) = config_file("= 123456789");
    let error = load(&path, &ConfigOverrides::default(), &connection_env())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("line 1, column 1")
            && error.contains("TOML")
            && !error.contains("123456789"),
        "{error}"
    );
}
use crate::Result;

#[test]
fn config_path_example_preserves_the_selected_source() {
    use crate::files::resolve_config_path;
    let env = MapEnv::new().with("TRUENAS_CONFIG", "/tmp/truenas.toml");
    assert_eq!(
        resolve_config_path(None, &env),
        Some(("/tmp/truenas.toml".into(), ConfigPathSource::Env))
    );
    assert_eq!(
        resolve_config_path(Some(Path::new("explicit.toml")), &env),
        Some(("explicit.toml".into(), ConfigPathSource::Explicit))
    );
}

#[cfg(unix)]
#[test]
fn environment_paths_keep_bytes_that_are_not_utf8() {
    use crate::files::resolve_config_path;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let raw = OsStr::from_bytes(b"/nonexistent/config-\xff.toml");
    assert_eq!(
        resolve_config_path(None, &MapEnv::new().with("TRUENAS_CONFIG", raw)),
        Some((PathBuf::from(raw), ConfigPathSource::Env))
    );

    let (_directory, path) = config_file("");
    for key in ["TRUENAS_API_KEY_FILE", "TRUENAS_TLS_CA_FILE"] {
        let env = address_and_user().with(key, raw);
        let error = load(&path, &ConfigOverrides::default(), &env).unwrap_err();
        assert_matches!(error, Error::Io(_), "{key}: {error}");
    }
}

#[cfg(unix)]
#[test]
fn environment_values_that_are_not_utf8_stop_startup() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let raw = OsStr::from_bytes(b"value-sentinel-\xff");
    let (_directory, path) = config_file("");
    for key in [
        "TRUENAS_BASE_URL",
        "TRUENAS_USERNAME",
        "TRUENAS_LOG_LEVEL",
        "TRUENAS_MCP_READ_ONLY",
        "TRUENAS_TLS_FINGERPRINT",
    ] {
        assert_eq!(
            rejected_env(&path, key, raw),
            format!(
                "configuration error: invalid {key} value \"value-sentinel-\u{fffd}\": expected UTF-8"
            )
        );
    }
}

#[cfg(unix)]
#[test]
fn api_key_that_is_not_utf8_stops_startup_and_stays_secret() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let raw = OsStr::from_bytes(b"key-sentinel-\xff");
    let (_directory, path) = config_file("");
    let env = address_and_user().with("TRUENAS_API_KEY", raw);
    let error = load(&path, &ConfigOverrides::default(), &env).unwrap_err();
    assert_eq!(
        error.to_string(),
        "configuration error: invalid TRUENAS_API_KEY: expected UTF-8"
    );
}

#[test]
fn config_override_example_skips_the_lower_secret_file() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let env = MapEnv::new()
        .with("TRUENAS_CONFIG", file.path())
        .with("TRUENAS_API_KEY_FILE", "/nonexistent/api-key");
    let cli = Flags::try_parse_from([
        "truenas",
        "--base-url",
        "https://truenas.example.test",
        "--username",
        "truenas_admin",
        "--api-key",
        "cli-key",
    ])
    .unwrap();
    let config =
        Config::load_with_env(None, &ConfigOverrides::from_flags(&cli.connection), &env).unwrap();
    assert_eq!(config.base_url.as_str(), "https://truenas.example.test");
    assert_eq!(config.api_key.expose_secret(), "cli-key");
}

#[test]
fn logging_example_selects_the_flag_and_warns_on_fallback() {
    let log = crate::config::LOG("debug").unwrap();
    assert_eq!(
        log.resolve_level(None, LevelFilter::INFO),
        (LevelFilter::DEBUG, None)
    );
    assert_eq!(
        log.resolve_level(Some(LevelFilter::OFF), LevelFilter::INFO),
        (LevelFilter::OFF, None)
    );
    let (level, warning) = crate::config::LOG("loud")
        .unwrap()
        .resolve_level(None, LevelFilter::ERROR);
    assert_eq!(level, LevelFilter::ERROR);
    assert!(warning.unwrap().contains("\"loud\""));
}

fn assert_file_parse_error(err: Error, setting: &str) {
    let Error::Config(ConfigError::Parse { message, .. }) = err else {
        panic!("expected file parse error, got {err}")
    };
    assert!(message.contains(setting), "{message}");
}

#[test]
fn connection_flags_do_not_expose_access_and_username_has_no_possible_values() {
    use clap::CommandFactory as _;

    let cmd = Flags::command();
    assert!(
        cmd.get_arguments()
            .all(|arg| arg.get_long() != Some("access"))
    );

    let username_values = cmd
        .get_arguments()
        .find(|arg| arg.get_long() == Some("username"))
        .unwrap()
        .get_possible_values();
    assert_eq!(username_values, [] as [clap::builder::PossibleValue; 0]);
}

#[test]
fn confirm_destructive_maps_to_client_confirmation() {
    use crate::ConfirmDestructive;
    use truenas_core::access::Confirmation;

    assert_eq!(
        Confirmation::from(ConfirmDestructive::Off),
        Confirmation::Off
    );
    assert_eq!(
        Confirmation::from(ConfirmDestructive::Auto),
        Confirmation::Auto
    );
    assert_eq!(
        Confirmation::from(ConfirmDestructive::Require),
        Confirmation::Require
    );
}

#[cfg(unix)]
#[test]
fn warnings_yields_file_warnings_before_log_level_fallback() {
    let (_directory, path) = config_file("api_key = \"inline-secret\"\n");
    set_mode(&path, 0o644);
    let env = address_and_user().with("TRUENAS_LOG_LEVEL", "loud");
    let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
    assert_eq!(config.log_level(), LevelFilter::INFO);
    let warnings: Vec<&str> = config.warnings().collect();
    assert_eq!(
        warnings,
        [
            format!(
                "config file {} has group or other permissions (mode 0644); chmod 600 it",
                path.display()
            ),
            "ignoring invalid log level \"loud\" (expected trace, debug, info, warn, error or off); using info".to_owned(),
        ]
    );
}

#[test]
fn config_debug_masks_the_api_key() {
    let (_directory, path) = config_file("");
    let mut config = load(&path, &ConfigOverrides::default(), &connection_env()).unwrap();
    config.api_key = SecretString::from("upstream-api-key");
    let debug_output = format!("{config:?}");
    assert!(!debug_output.contains("upstream-api-key"), "{debug_output}");
    assert!(debug_output.contains("REDACTED"), "{debug_output}");
}

#[test]
fn max_response_bytes_defaults_to_64_kib() {
    let (_directory, path) = config_file("");
    let config = load(&path, &ConfigOverrides::default(), &connection_env()).unwrap();
    assert_eq!(config.max_response_bytes, 64 * 1024);
}

#[test]
fn max_response_bytes_env_override_applies() {
    let (_directory, path) = config_file("");
    let env = connection_env().with("TRUENAS_MCP_MAX_RESPONSE_BYTES", "4096");
    let config = load(&path, &ConfigOverrides::default(), &env).unwrap();
    assert_eq!(config.max_response_bytes, 4096);
}

#[test]
fn max_response_bytes_enforces_minimum_in_file_and_environment() {
    const ENV_KEY: &str = "TRUENAS_MCP_MAX_RESPONSE_BYTES";

    for value in [-1, 0, 1023, 1024] {
        let (_file_dir, file_path) = config_file(&format!(
            "api_key = \"test-key\"\n[mcp]\nmax_response_bytes = {value}"
        ));
        let (_empty_dir, empty_path) = config_file("api_key = \"test-key\"\n");
        for (source, path, env) in [
            ("mcp.max_response_bytes", &file_path, address_and_user()),
            (
                ENV_KEY,
                &empty_path,
                address_and_user().with(ENV_KEY, value.to_string()),
            ),
        ] {
            let config = load(path, &ConfigOverrides::default(), &env);
            if value == 1024 {
                assert_eq!(config.unwrap().max_response_bytes, 1024);
                continue;
            }
            let error = config.unwrap_err().to_string();
            if source == ENV_KEY {
                assert!(
                    error.contains(&format!("{source} value {value} is below")),
                    "{error}"
                );
            } else {
                assert!(
                    error.contains("line 3, column 22")
                        && !error.contains(&format!("value {value}")),
                    "{error}"
                );
            }
            for part in [source, "1024 bytes", "64 KiB"] {
                assert!(error.contains(part), "{error}");
            }
        }
    }
}

#[test]
fn confirm_destructive_defaults_to_auto_and_env_overrides_toml() {
    use crate::ConfirmDestructive;
    const ENV_KEY: &str = "TRUENAS_MCP_CONFIRM_DESTRUCTIVE";

    let (_empty_dir, empty_path) = config_file("");
    assert_eq!(
        load(&empty_path, &ConfigOverrides::default(), &connection_env())
            .unwrap()
            .confirm_destructive,
        ConfirmDestructive::Auto
    );
    for (value, policy) in [
        ("auto", ConfirmDestructive::Auto),
        ("require", ConfirmDestructive::Require),
        ("off", ConfirmDestructive::Off),
    ] {
        let (_dir, path) = config_file(&format!("[mcp]\nconfirm_destructive = {value:?}"));
        assert_eq!(
            load(&path, &ConfigOverrides::default(), &connection_env())
                .unwrap()
                .confirm_destructive,
            policy
        );
        let (_other, require_path) = config_file("[mcp]\nconfirm_destructive = \"require\"");
        assert_eq!(
            load(
                &require_path,
                &ConfigOverrides::default(),
                &connection_env().with(ENV_KEY, value),
            )
            .unwrap()
            .confirm_destructive,
            policy
        );
    }
}

#[test]
fn boolean_confirmation_settings_are_rejected() {
    const ENV_KEY: &str = "TRUENAS_MCP_CONFIRM_DESTRUCTIVE";

    for value in ["true", "false"] {
        let (_dir, path) = config_file(&format!("[mcp]\nconfirm_destructive = {value}"));
        load(&path, &ConfigOverrides::default(), &connection_env())
            .expect_err("TOML booleans are invalid");
        let (_empty_dir, empty_path) = config_file("");
        load(
            &empty_path,
            &ConfigOverrides::default(),
            &connection_env().with(ENV_KEY, value),
        )
        .expect_err("boolean environment values are invalid");
    }
}

#[test]
fn config_example_loads_with_every_setting_uncommented() {
    // A backslash in a Windows path would start an escape in the TOML string.
    let ca_path =
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/certs/ISRG_Root_X1.pem").replace('\\', "/");
    let config = include_str!("../../../config.toml.example")
        .lines()
        .map(|line| {
            line.strip_prefix("# ")
                .filter(|setting| setting.split_once('=').is_some())
                .filter(|setting| {
                    !setting.trim_start().starts_with("fingerprint =")
                        && !setting.trim_start().starts_with("api_key_file =")
                })
                .map_or(line, |setting| {
                    // Drop optional inline comments such as `# default: 32 KiB`.
                    setting
                        .split_once("  # ")
                        .map_or(setting, |(value, _)| value)
                })
        })
        .collect::<Vec<_>>()
        .join("\n");
    // `tls.fingerprint` conflicts with `tls.ca_file`; `api_key_file` conflicts with active `api_key`.
    let (_directory, path) =
        config_file(&config.replace("/etc/ssl/certs/truenas-ca.pem", &ca_path));

    load(&path, &ConfigOverrides::default(), &MapEnv::new())
        .expect("example settings should parse through the shared config loader");
}

#[test]
fn read_only_setting_parses_booleans_from_env_and_flag() {
    let (_directory, path) = config_file("");
    for (raw, expected) in [("true", true), ("1", true), ("false", false), ("0", false)] {
        let env = connection_env().with("TRUENAS_MCP_READ_ONLY", raw);
        let from_env = load(&path, &ConfigOverrides::default(), &env).unwrap();
        assert_eq!(from_env.read_only, expected, "env {raw}");
    }
    let overrides = ConfigOverrides::default().with_read_only(true);
    let from_flag = load(
        &path,
        &overrides,
        &connection_env().with("TRUENAS_MCP_READ_ONLY", "false"),
    )
    .unwrap();
    assert!(from_flag.read_only);
}

#[test]
fn deserialize_some_distinguishes_omitted_present_and_null() {
    #[derive(Debug, PartialEq, Eq, serde::Deserialize)]
    struct Input {
        #[serde(default, deserialize_with = "crate::deserialize_some")]
        value: Option<String>,
    }

    assert_eq!(
        serde_json::from_str::<Input>("{}").unwrap(),
        Input { value: None }
    );
    assert_eq!(
        serde_json::from_str::<Input>(r#"{"value":"hello"}"#).unwrap(),
        Input {
            value: Some("hello".into())
        }
    );
    let _err = serde_json::from_str::<Input>(r#"{"value":null}"#).unwrap_err();
}
