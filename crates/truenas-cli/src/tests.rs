mod alerts_and_apps;
mod call;
mod dataset;
mod disks_and_updates;
mod job;
mod list_and_id;
mod nfs_share;
mod pool;
mod service;
mod share;
mod smb_share;
mod snapshot;

use super::*;
use crate::ui::MemoryTerminal;
use anyhow::Context as _;
use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
use serde_json::{Value, json};
use std::assert_matches;
use std::io::ErrorKind;
use std::time::Duration;
use truenas_core::{ApiVersion, Error, LoginFailure, MethodClass};
use truenas_fake::{Fake, Leaf, Listener, NOT_ALLOWED, Received};
use truenas_frontend::{Config, MapEnv};

const KEY: &str = "cli-configured-key-41d";
const LOGIN_HINT: &str =
    "Check the configured username and API key, and verify the user has an administrative role.";
const INVALID_LOG_CONFIG: &str = "[log]\nlevel = \"loud\"\n";
const SUBSCRIBE: &str = "core.subscribe";
const EVENT_NAME: &str = "api_key.query";

#[derive(Debug)]
struct RunOutput {
    code: u8,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl RunOutput {
    fn success(&self) -> bool {
        self.code == 0
    }
}

struct RunSpec {
    api_key: Option<String>,
    include_ca_file: bool,
    extra_env: Vec<(String, String)>,
    extra_args: Vec<String>,
    terminal: MemoryTerminal,
}

impl RunSpec {
    fn new() -> Self {
        Self {
            api_key: Some(KEY.to_owned()),
            include_ca_file: true,
            extra_env: Vec::new(),
            extra_args: Vec::new(),
            terminal: MemoryTerminal::new(),
        }
    }

    fn without_api_key(&mut self) -> &mut Self {
        self.api_key = None;
        self
    }

    fn api_key(&mut self, key: impl Into<String>) -> &mut Self {
        self.api_key = Some(key.into());
        self
    }

    fn args(&mut self, args: &[&str]) -> &mut Self {
        self.extra_args.extend(args.iter().map(|&s| s.to_owned()));
        self
    }

    fn stdin(&mut self, bytes: impl Into<Vec<u8>>) -> &mut Self {
        self.terminal =
            std::mem::replace(&mut self.terminal, MemoryTerminal::new()).with_stdin(bytes);
        self
    }

    fn interactive(&mut self, interactive: bool) -> &mut Self {
        self.terminal = std::mem::replace(&mut self.terminal, MemoryTerminal::new())
            .with_interactive(interactive);
        self
    }

    fn terminal(&mut self, terminal: MemoryTerminal) -> &mut Self {
        self.terminal = terminal;
        self
    }
}

fn exit_code_u8(code: ExitCode) -> u8 {
    let rendered = format!("{code:?}");
    (0..=u8::MAX)
        .find(|&n| format!("{:?}", ExitCode::from(n)) == rendered)
        .expect("ExitCode always corresponds to a u8")
}

async fn run_raw(args: &[&str], env: MapEnv, terminal: MemoryTerminal) -> RunOutput {
    let argv = std::iter::once("truenas").chain(args.iter().copied());
    let code = run_cli(
        argv,
        move |path, overrides| Config::load_with_env(path, overrides, &env),
        Box::new(terminal.clone()),
    )
    .await;
    RunOutput {
        code: exit_code_u8(code),
        stdout: terminal.stdout(),
        stderr: terminal.stderr(),
    }
}

async fn run_tls_command(
    listener: &Listener,
    subcommand: &str,
    args: &[&str],
    config_contents: &str,
    configure: impl FnOnce(&mut RunSpec),
) -> anyhow::Result<RunOutput> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("config.toml");
    let ca = dir.path().join("ca.pem");
    let mut options = std::fs::File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(&config)?, config_contents.as_bytes())?;
    std::fs::write(&ca, &listener.ca_pem)?;

    let mut spec = RunSpec::new();
    if args.contains(&"--tls-fingerprint") {
        spec.include_ca_file = false;
    }
    configure(&mut spec);

    let mut env = MapEnv::new();
    if spec.include_ca_file {
        let ca_str = ca.to_str().context("CA path is not UTF-8")?;
        env = env.with("TRUENAS_TLS_CA_FILE", ca_str);
    }
    if let Some(key) = spec.api_key {
        env = env.with("TRUENAS_API_KEY", key);
    }
    for (k, v) in spec.extra_env {
        env = env.with(k, v);
    }

    let config_str = config.to_str().context("config path is not UTF-8")?;
    let mut argv = vec![
        "truenas".to_owned(),
        subcommand.to_owned(),
        "--config".to_owned(),
        config_str.to_owned(),
        "--base-url".to_owned(),
        listener.base_url.clone(),
        "--username".to_owned(),
        "configured-login".to_owned(),
        "--connect-timeout".to_owned(),
        "2".to_owned(),
        "--call-timeout".to_owned(),
        "2".to_owned(),
    ];
    argv.extend(args.iter().map(|&s| s.to_owned()));
    argv.extend(spec.extra_args);

    let terminal = spec.terminal;
    let code = run_cli(
        argv,
        move |path, overrides| Config::load_with_env(path, overrides, &env),
        Box::new(terminal.clone()),
    )
    .await;
    Ok(RunOutput {
        code: exit_code_u8(code),
        stdout: terminal.stdout(),
        stderr: terminal.stderr(),
    })
}

async fn run_whoami(listener: &Listener, args: &[&str]) -> anyhow::Result<RunOutput> {
    run_whoami_with_config(listener, args, "").await
}

async fn run_whoami_with_config(
    listener: &Listener,
    args: &[&str],
    config_contents: &str,
) -> anyhow::Result<RunOutput> {
    run_tls_command(listener, "whoami", args, config_contents, |_| {}).await
}

async fn assert_write_preview(
    listener: &Listener,
    noun: &str,
    args: &[&str],
    method: &str,
    params: &Value,
) -> anyhow::Result<()> {
    let dry = run_tls_command(listener, noun, args, "", |_| {}).await?;
    assert!(dry.success(), "{dry:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&dry.stdout)?,
        json!({"method":method,"params":params,"class":"write","at_stake":[]})
    );
    Ok(())
}

fn assert_one_write<'a>(frames: &'a [Received], method: &str, params: &Value) -> Vec<&'a Value> {
    let mut requests = frames.iter().filter_map(|frame| {
        if let Received::Text(request) = frame {
            Some(request)
        } else {
            None
        }
    });
    assert_eq!(
        requests.next().map(|r| &r["method"]),
        Some(&json!("auth.login_ex"))
    );
    let (reads, writes): (Vec<_>, Vec<_>) = requests.partition(|r| {
        r["method"]
            .as_str()
            .is_some_and(|name| MethodClass::of(name) == MethodClass::Read)
    });
    assert_eq!(
        writes
            .iter()
            .map(|r| (&r["method"], &r["params"]))
            .collect::<Vec<_>>(),
        [(&json!(method), params)]
    );
    reads
}

fn request_pairs(fake: &Fake) -> anyhow::Result<Vec<(Value, Value)>> {
    fake.received()
        .into_iter()
        .filter_map(|frame| match frame {
            Received::Text(r) => Some(r),
            Received::Upgrade { .. }
            | Received::Get { .. }
            | Received::Close(_)
            | Received::Other(..) => None,
        })
        .map(|r| {
            Ok((
                r.get("method").context("missing method")?.clone(),
                r.get("params").context("missing params")?.clone(),
            ))
        })
        .collect()
}

async fn typed_read(
    noun: &str,
    method: &str,
    rows: Value,
    args: &[&str],
) -> anyhow::Result<(String, String, Value)> {
    let fake = Fake::default();
    fake.answer(method, rows);
    let listener = fake.listen(Leaf::Loopback).await?;
    let output = run_tls_command(&listener, noun, args, "", |_| {}).await?;
    assert!(output.success(), "{output:?}");
    listener.task.await??;
    let requests: Vec<_> = fake
        .received()
        .into_iter()
        .filter_map(|frame| {
            if let Received::Text(r) = frame
                && r.get("method").and_then(Value::as_str) == Some(method)
            {
                r.get("params").cloned()
            } else {
                None
            }
        })
        .collect();
    let [params] = requests.try_into().map_err(|frames: Vec<Value>| {
        anyhow::anyhow!("expected one {method} call, saw {}", frames.len())
    })?;
    Ok((
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?,
        params,
    ))
}

fn assert_normal_close(fake: &Fake) {
    assert_eq!(
        fake.received().last(),
        Some(&Received::Close(Some((1000, String::new()))))
    );
}

fn assert_readback_failure(stderr: &str, hint: &str) {
    assert!(
        stderr.contains("unexpected response from TrueNAS"),
        "{stderr}"
    );
    assert!(stderr.contains(hint), "{stderr}");
}

fn assert_confirmation(output: &RunOutput, method: &str) -> anyhow::Result<()> {
    let stderr = assert_text_failure(output, 2, &format!("{method} requires confirmation."))?;
    anyhow::ensure!(
        stderr.contains("Pass --yes to send. Use --dry-run to preview it."),
        "{stderr}"
    );
    Ok(())
}

fn assert_text_failure(output: &RunOutput, code: u8, expected: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        output.code == code && output.stdout.is_empty(),
        "expected exit {code} and empty stdout: {output:?}"
    );
    let stderr = String::from_utf8(output.stderr.clone())?;
    anyhow::ensure!(
        stderr.contains(expected),
        "expected stderr to contain {expected:?}, got: {stderr:?}"
    );
    Ok(stderr)
}

fn admin_identity(base_url: &str, api_version: &str) -> anyhow::Result<Value> {
    let user: Value = serde_json::from_str(include_str!("../../truenas-fake/fixtures/admin.json"))?;
    let mut roles = user
        .pointer("/privilege/roles/$set")
        .and_then(Value::as_array)
        .context("fake login fixture must have a role set")?
        .clone();
    roles.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(json!({
        "username": user.get("pw_name").context("fake login fixture must have a username")?,
        "roles": roles,
        "full_admin": true,
        "base_url": base_url,
        "api_version": api_version,
    }))
}

fn subscription_peer() -> Fake {
    let fake = Fake::default();
    fake.answer(SUBSCRIBE, json!("7fff6516-cf2e-4010-a97a-8425b38365b7"));
    fake.answer("core.unsubscribe", Value::Null);
    fake
}

fn event_frame(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "method": "collection_update", "params": {
        "msg": "changed", "collection": EVENT_NAME, "id": id,
        "fields": {"api_key": "event-key"}, "extra": {"id": id, "detail": format!("line one\n{KEY}")}
    }})
}

fn expected_event(id: u64) -> Value {
    json!({"kind": "changed", "collection": EVENT_NAME, "id": id,
        "fields": {"api_key": "event-key"}, "extra": {"id": id, "detail": format!("line one\n{KEY}")}})
}

fn assert_subscribed_as(fake: &Fake, name: &str) {
    let requests = fake
        .received()
        .into_iter()
        .filter_map(|frame| {
            let Received::Text(request) = frame else {
                return None;
            };
            (request.get("method").and_then(Value::as_str) == Some(SUBSCRIBE)).then_some(request)
        })
        .collect::<Vec<_>>();
    assert_matches!(requests.as_slice(), [request] if request["params"] == json!([name]));
}

fn write_temp_config(dir: &std::path::Path, contents: &str) -> PathBuf {
    let path = dir.join("config.toml");
    let mut options = std::fs::File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(&path).unwrap(), contents.as_bytes()).unwrap();
    path
}

#[test]
fn help_examples_parse() {
    fn check(command: &clap::Command, parents: &[&str]) {
        let name = command.get_name();
        let mut path = parents.to_vec();
        path.push(name);
        let help = Cli::parse_args(path.iter().copied().chain(["--help"]))
            .err()
            .unwrap()
            .to_string();
        let examples = help.split_once("Examples:\n").map(|(_, examples)| examples);
        if command.get_positionals().next().is_some() {
            assert!(
                examples.is_some_and(|text| !text.trim().is_empty()),
                "{} is missing examples",
                path.join(" ")
            );
        }
        if name == "subscribe" {
            assert_eq!(examples.unwrap().trim().lines().count(), 2);
        }
        for example in examples.into_iter().flat_map(str::lines) {
            let words = example
                .split_whitespace()
                .map(|word| word.trim_matches('\''))
                .collect::<Vec<_>>();
            assert!(words.starts_with(&path), "{example}");
            assert!(Cli::parse_args(words).is_ok(), "{example}");
        }
        for sub in command.get_subcommands() {
            check(sub, &path);
        }
    }
    for command in Cli::tagged_command().get_subcommands() {
        check(command, &["truenas"]);
    }
}

#[test]
fn executable_leaves_declare_the_method_used_for_help() {
    fn check(command: &clap::Command) {
        use help::Methods;
        let name = command.get_name();
        let declaration = command.get::<Methods>();
        if let Some(Methods::Area(entries)) = declaration {
            for (leaf, method) in *entries {
                let child = command.find_subcommand(leaf).unwrap();
                assert_eq!(child.get::<Methods>(), Some(&Methods::Fixed(method)));
            }
        }
        if command.has_subcommands() {
            command.get_subcommands().for_each(check);
            return;
        }
        let about = command.get_about().unwrap().to_string();
        let class = match (name, declaration) {
            ("call", None) => {
                assert!(about.contains("method class decides"));
                MethodClass::Read
            }
            ("completions" | "man", None) | ("whoami", Some(Methods::Session)) => MethodClass::Read,
            ("whoami", _) => panic!("whoami must declare the session"),
            (_, Some(Methods::Fixed(method))) => MethodClass::of(method),
            _ => panic!("missing or invalid declaration for {name}"),
        };
        assert_eq!(
            about.ends_with(" (write)"),
            class == MethodClass::Write,
            "{about}"
        );
        assert_eq!(
            about.ends_with(" (destructive)"),
            class == MethodClass::Destructive,
            "{about}"
        );
    }
    Cli::tagged_command().get_subcommands().for_each(check);
}

#[test]
fn cli_connection_flags_reach_config() {
    let example = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config.toml.example"
    ));
    let cli = Cli::parse_args([
        "truenas",
        "whoami",
        "--username",
        "rs-admin",
        "--api-version",
        "current",
        "--tls-ca-file",
        connection_test::CA_PATH,
        "--connect-timeout",
        "20",
        "--call-timeout",
        "90",
    ])
    .unwrap();
    let config = Config::load_with_env(
        Some(example),
        &cli.overrides(),
        &MapEnv::new().with("TRUENAS_API_KEY", "test-key"),
    )
    .unwrap();
    connection_test::assert_flags(&config, "rs-admin");
}

#[tokio::test]
async fn connection_flags_appear_only_in_long_help() {
    let long = String::from_utf8(
        run_raw(&["--help"], MapEnv::new(), MemoryTerminal::new())
            .await
            .stdout,
    )
    .unwrap();
    let short = String::from_utf8(
        run_raw(&["-h"], MapEnv::new(), MemoryTerminal::new())
            .await
            .stdout,
    )
    .unwrap();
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
    assert!(!long.contains("--access"));
    assert!(!long.contains("--no-color"));
    assert!(!long.contains("--api-key-file"));
    assert!(long.contains("process listings"));
}

#[tokio::test]
async fn no_args_prints_full_short_help_to_stderr_and_exits_2() {
    let out = run_raw(&[], MapEnv::new(), MemoryTerminal::new()).await;
    assert_eq!(out.code, 2);
    assert_eq!(out.stdout, [] as [u8; 0]);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("Usage: truenas"), "{stderr}");
    assert!(stderr.contains("Commands:"), "{stderr}");
    assert!(!stderr.contains("a command is required"), "{stderr}");
}

#[tokio::test]
async fn help_lists_subcommands() {
    let out = run_raw(&["--help"], MapEnv::new(), MemoryTerminal::new()).await;
    assert!(out.success());
    let help = String::from_utf8(out.stdout).unwrap();
    for present in [
        "status",
        "whoami",
        "call",
        "subscribe",
        "completions",
        "man",
    ] {
        assert!(help.contains(present), "missing {present}");
    }
    assert!(!help.contains("item "));
}

#[tokio::test]
async fn help_lists_verbosity_flags() {
    let out = run_raw(&["--help"], MapEnv::new(), MemoryTerminal::new()).await;
    assert!(out.success());
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("--verbose") && help.contains("--quiet"));
}

#[tokio::test]
async fn help_and_version_write_through_terminal_and_honor_broken_pipe() {
    for flag in ["--help", "--version"] {
        let out = run_raw(&[flag], MapEnv::new(), MemoryTerminal::new()).await;
        assert!(out.success());
        assert_ne!(out.stdout, [] as [u8; 0]);
        assert_eq!(out.stderr, [] as [u8; 0]);

        let broken = run_raw(
            &[flag],
            MapEnv::new(),
            MemoryTerminal::new().with_stdout_write_error(ErrorKind::BrokenPipe),
        )
        .await;
        assert_eq!(broken.code, 0);
        assert_eq!(broken.stderr, [] as [u8; 0]);
    }
}

#[tokio::test]
async fn completions_generates_static_script() {
    let bash = run_raw(
        &["completions", "bash"],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    assert!(bash.success());
    assert!(String::from_utf8(bash.stdout).unwrap().contains("truenas"));
}

#[tokio::test]
async fn completions_generates_nushell_script() {
    let nu = run_raw(
        &["completions", "nushell"],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    assert!(nu.success());
    assert!(
        String::from_utf8(nu.stdout)
            .unwrap()
            .contains("export extern truenas")
    );
}

#[tokio::test]
async fn verbosity_flag_parses() {
    let verbose = run_raw(
        &["-v", "completions", "bash"],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    assert!(verbose.success());
}

#[tokio::test]
async fn man_generates_pages() {
    let dir = tempfile::tempdir().unwrap();
    let out = run_raw(
        &["man", dir.path().to_str().unwrap()],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    assert!(out.success());
    assert!(dir.path().join("truenas.1").exists());
}

#[tokio::test]
async fn man_failure_names_the_destination() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let dir = file.path().join("man");
    let out = run_raw(
        &["-o", "json", "man", dir.to_str().unwrap()],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    let stderr = assert_text_failure(&out, 1, dir.to_str().unwrap()).unwrap();
    assert!(stderr.contains("writable"), "{stderr}");
}

#[tokio::test]
async fn missing_api_key_errors_clearly() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_temp_config(
        dir.path(),
        "base_url = \"https://nas.example\"\nusername = \"rs-admin\"",
    );
    let out = run_raw(
        &["whoami"],
        MapEnv::new().with("TRUENAS_CONFIG", config.to_str().unwrap()),
        MemoryTerminal::new(),
    )
    .await;
    assert_text_failure(&out, 1, "no API key configured").unwrap();
}

#[tokio::test]
async fn unreadable_key_file_exits_one() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let config = write_temp_config(dir.path(), "");
    let missing = dir.path().join("missing.key");
    let env = MapEnv::new()
        .with("TRUENAS_CONFIG", config.to_str().context("utf8")?)
        .with("TRUENAS_BASE_URL", "https://nas.example")
        .with("TRUENAS_USERNAME", "rs-admin")
        .with("TRUENAS_API_KEY_FILE", missing.to_str().context("utf8")?);
    let out = run_raw(&["whoami", "-o", "json"], env, MemoryTerminal::new()).await;
    let reason = std::fs::read(&missing).unwrap_err();
    assert_text_failure(
        &out,
        1,
        &format!("I/O error: cannot read the API key file (api_key_file): {reason}"),
    )?;
    Ok(())
}

#[tokio::test]
async fn whitespace_api_keys_exit_with_missing_api_key() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("config.toml");
    let secret = directory.path().join("api-key");
    std::fs::write(&secret, "\n")?;
    let secret_path = secret.to_str().context("API key file path is not UTF-8")?;
    let file_setting = format!("api_key_file = {secret_path:?}\n");
    let no_args: &[&str] = &[];
    for (source, toml, extra_env, extra_args) in [
        ("api_key", "api_key = \" \"\n", None, no_args),
        ("api_key_file", file_setting.as_str(), None, no_args),
        (
            "TRUENAS_API_KEY",
            "",
            Some(("TRUENAS_API_KEY", " ")),
            no_args,
        ),
        (
            "TRUENAS_API_KEY_FILE",
            "",
            Some(("TRUENAS_API_KEY_FILE", secret_path)),
            no_args,
        ),
        ("--api-key", "", None, &["--api-key", " "]),
    ] {
        write_temp_config(directory.path(), toml);
        let mut env = MapEnv::new()
            .with("TRUENAS_CONFIG", config.to_str().context("utf8")?)
            .with("TRUENAS_BASE_URL", "https://nas.example")
            .with("TRUENAS_USERNAME", "rs-admin");
        if let Some((k, v)) = extra_env {
            env = env.with(k, v);
        }
        let mut args = vec!["whoami", "-o", "json"];
        args.extend_from_slice(extra_args);
        let out = run_raw(&args, env, MemoryTerminal::new()).await;
        assert_text_failure(&out, 1, "no API key configured").context(source)?;
    }
    Ok(())
}

#[tokio::test]
async fn connection_settings_fail_before_dialing() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_temp_config(dir.path(), "");
    for (flags, code, message) in [
        (vec!["--username", "rs-admin"], 1, "base_url is required"),
        (
            vec!["--base-url", "https://nas.example"],
            1,
            "username is required",
        ),
        (
            vec!["--base-url", "http://127.0.0.1", "--username", "rs-admin"],
            2,
            "TrueNAS would revoke",
        ),
        (
            vec!["--base-url", "ws://nas.example", "--username", "rs-admin"],
            2,
            "TrueNAS would revoke",
        ),
    ] {
        let env = MapEnv::new()
            .with("TRUENAS_CONFIG", config.to_str().unwrap())
            .with("TRUENAS_API_KEY", KEY);
        let mut args = vec!["whoami", "-o", "json"];
        args.extend(flags);
        let out = run_raw(&args, env, MemoryTerminal::new()).await;
        assert_text_failure(&out, code, message).unwrap();
    }
}

#[tokio::test]
async fn missing_explicit_config_file_errors_naming_the_path() {
    let out = run_raw(
        &["--config", "/nonexistent/truenas/config.toml", "whoami"],
        MapEnv::new(),
        MemoryTerminal::new(),
    )
    .await;
    assert_text_failure(
        &out,
        1,
        "config file /nonexistent/truenas/config.toml does not exist",
    )
    .unwrap();
}

#[tokio::test]
async fn missing_env_config_file_errors_naming_the_variable() {
    let out = run_raw(
        &["whoami"],
        MapEnv::new().with("TRUENAS_CONFIG", "/nonexistent/truenas/config.toml"),
        MemoryTerminal::new(),
    )
    .await;
    assert_text_failure(
        &out,
        1,
        "config file /nonexistent/truenas/config.toml set by TRUENAS_CONFIG does not exist",
    )
    .unwrap();
}

#[tokio::test]
async fn invalid_env_value_errors_naming_the_variable() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_temp_config(dir.path(), "");
    let env = MapEnv::new()
        .with("TRUENAS_CONFIG", config.to_str().unwrap())
        .with("TRUENAS_USERNAME", "rs-admin")
        .with("TRUENAS_BASE_URL", "https://nas.example")
        .with("TRUENAS_API_KEY", KEY)
        .with("TRUENAS_TIMEOUTS_CALL_SECS", "soon");
    let out = run_raw(&["whoami"], env, MemoryTerminal::new()).await;
    assert_text_failure(
        &out,
        1,
        r#"invalid TRUENAS_TIMEOUTS_CALL_SECS value "soon""#,
    )
    .unwrap();
}

#[tokio::test]
async fn toml_error_does_not_echo_a_secret() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_temp_config(dir.path(), "api_key = \"SENTINEL-SECRET\" junk\n");
    let out = run_raw(
        &["whoami"],
        MapEnv::new().with("TRUENAS_CONFIG", config.to_str().unwrap()),
        MemoryTerminal::new(),
    )
    .await;
    assert_eq!(out.code, 1);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("line 1, column") && !stderr.contains("SENTINEL"));
}

#[tokio::test]
async fn invalid_log_level_warns_and_falls_back_to_errors_only() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_temp_config(dir.path(), INVALID_LOG_CONFIG);
    let env = MapEnv::new()
        .with("TRUENAS_CONFIG", config.to_str().unwrap())
        .with("TRUENAS_USERNAME", "rs-admin")
        .with("TRUENAS_BASE_URL", "https://nas.example")
        .with("TRUENAS_API_KEY", KEY);
    let out = run_raw(&["call", "core.ping", "{}"], env, MemoryTerminal::new()).await;
    assert_eq!(out.code, 2);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("truenas: warning: ignoring invalid log level \"loud\""));
    assert!(stderr.contains("using error"));
    assert!(stderr.contains("call arguments must be one JSON array"));
}

#[test]
fn verbosity_flags_count_from_the_default_level() {
    for (flags, expected) in [
        (&[][..], LevelFilter::ERROR),
        (&["-v"], LevelFilter::WARN),
        (&["-vv"], LevelFilter::INFO),
        (&["-vvv"], LevelFilter::DEBUG),
        (&["-vvvv"], LevelFilter::TRACE),
        (&["-q"], LevelFilter::OFF),
    ] {
        let cli = Cli::parse_args([&["truenas", "whoami"], flags].concat()).unwrap();
        assert_eq!(cli.verbosity.tracing_level_filter(), expected, "{flags:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn loose_config_warning_respects_quiet_and_stays_off_stdout() {
    use std::os::unix::fs::PermissionsExt;

    let config = tempfile::NamedTempFile::new().unwrap();
    config
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .unwrap();
    let warning = format!(
        "truenas: warning: config file {} has group or other permissions (mode 0644); chmod 600 it\n",
        config.path().display()
    );
    for (flags, stderr) in [(&[][..], warning.as_str()), (&["-q"][..], "")] {
        let env = MapEnv::new()
            .with("TRUENAS_CONFIG", config.path().to_str().unwrap())
            .with("TRUENAS_USERNAME", "rs-admin")
            .with("TRUENAS_BASE_URL", "https://nas.example")
            .with("TRUENAS_API_KEY", KEY);
        let mut args = flags.to_vec();
        args.extend(["-o", "json", "call", "core.ping", "--dry-run"]);
        let out = run_raw(&args, env, MemoryTerminal::new()).await;
        assert!(out.success(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            json!({"method":"core.ping","params":[],"class":"read","at_stake":[]})
        );
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            stderr,
            "flags: {flags:?}"
        );

        // A warning can explain why loading fails, so it is printed then too.
        let failed = run_raw(
            &[flags, &["whoami"]].concat(),
            MapEnv::new().with("TRUENAS_CONFIG", config.path()),
            MemoryTerminal::new(),
        )
        .await;
        assert_eq!(failed.code, 1, "{failed:?}");
        assert_eq!(
            String::from_utf8(failed.stderr).unwrap(),
            format!("{stderr}truenas: configuration error: base_url is required\n"),
            "flags: {flags:?}"
        );
    }
}

#[tokio::test]
async fn whoami_waits_for_the_peers_close_reply() {
    let fake = Fake::default();
    let (release, gate) = tokio::sync::oneshot::channel();
    fake.delay_close_reply(gate);
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let run = run_whoami(&listener, &[]);
    tokio::pin!(run);
    let receive_close = async {
        loop {
            if let Some(Received::Close(frame)) = fake.received().last() {
                assert_matches!(frame, Some((1000, _)), "{frame:?}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        received = tokio::time::timeout(Duration::from_secs(3), receive_close) => received.unwrap(),
        output = &mut run => panic!(
            "whoami exited before the fake received a close frame: {:?}",
            output.map(|output| output.code)
        ),
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut run)
            .await
            .is_err(),
        "whoami exited before the fake sent its close reply"
    );
    release.send(()).unwrap();
    let output = tokio::time::timeout(Duration::from_secs(1), &mut run)
        .await
        .unwrap()
        .unwrap();
    assert!(output.success(), "{output:?}");
}

#[tokio::test]
async fn whoami_table_and_csv_render_all_fields_and_use_pinned_version() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &[]).await.unwrap();
    assert!(output.success(), "{output:?}");
    let shown = String::from_utf8(output.stdout).unwrap();
    let (headers, row) = shown.trim_end().split_once('\n').unwrap();
    let expected = admin_identity(&listener.base_url, ApiVersion::PINNED).unwrap();
    let roles = expected["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|role| role.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        headers.split_whitespace().collect::<Vec<_>>(),
        ["USERNAME", "ROLES", "FULL_ADMIN", "BASE_URL", "API_VERSION"]
    );
    for (header, cell) in [
        ("USERNAME", expected["username"].as_str().unwrap()),
        ("ROLES", &roles),
        ("FULL_ADMIN", "true"),
        ("BASE_URL", &listener.base_url),
        ("API_VERSION", ApiVersion::PINNED),
    ] {
        let start = headers.find(header).unwrap();
        assert!(
            row.get(start..).unwrap().starts_with(cell),
            "{header}: {row}"
        );
    }
    assert!(!row.contains('\n'));
    listener.task.await.unwrap().unwrap();

    let csv_fake = Fake::default();
    let csv_listener = csv_fake.listen(Leaf::Loopback).await.unwrap();
    let csv_out = run_whoami(&csv_listener, &["-o", "csv"]).await.unwrap();
    assert!(csv_out.success(), "{csv_out:?}");
    let csv = String::from_utf8(csv_out.stdout).unwrap();
    let mut csv_lines = csv.lines();
    assert_eq!(
        csv_lines.next(),
        Some("USERNAME,ROLES,FULL_ADMIN,BASE_URL,API_VERSION")
    );
    let data_line = csv_lines.next().unwrap();
    assert!(data_line.contains(expected["username"].as_str().unwrap()));
    assert!(data_line.contains(&csv_listener.base_url));
    csv_listener.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn whoami_table_aligns_double_width_username() {
    let username = "管理者帳號";
    let mut user: Value =
        serde_json::from_str(include_str!("../../truenas-fake/fixtures/admin.json")).unwrap();
    user["pw_name"] = json!(username);
    let fake = Fake::default();
    fake.answer(
        "auth.login_ex",
        json!({"response_type": "SUCCESS", "authenticator": "LEVEL_1", "user_info": user}),
    );
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &[]).await.unwrap();
    assert!(output.success(), "{output:?}");
    let shown = String::from_utf8(output.stdout).unwrap();
    let (headers, row) = shown.trim_end().split_once('\n').unwrap();
    let after_username = row.strip_prefix(username).unwrap();
    let roles_padding = after_username.len() - after_username.trim_start_matches(' ').len();
    assert_eq!(
        headers.find("ROLES").unwrap(),
        2 * username.chars().count() + roles_padding
    );
    listener.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn whoami_failure_at_default_log_level_prints_plain_text_error() {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "AUTH_ERR"}));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &["-o", "json"]).await.unwrap();
    let stderr = assert_text_failure(
        &output,
        1,
        &Error::LoginFailed(LoginFailure::Rejected).report().message,
    )
    .unwrap();
    assert!(stderr.contains(LOGIN_HINT), "{stderr}");
}

async fn assert_whoami_login_rejected(
    verbosity: &[&str],
    config_contents: &str,
) -> anyhow::Result<Vec<String>> {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "AUTH_ERR"}));
    let listener = fake.listen(Leaf::Loopback).await?;
    let mut args = vec!["-o", "json"];
    args.extend_from_slice(verbosity);
    let output = run_whoami_with_config(&listener, &args, config_contents).await?;
    let stderr = assert_text_failure(
        &output,
        1,
        &Error::LoginFailed(LoginFailure::Rejected).report().message,
    )?;
    assert!(stderr.contains(LOGIN_HINT), "{stderr}");
    Ok(stderr
        .lines()
        .filter(|line| line.contains("warning:"))
        .map(str::to_owned)
        .collect())
}

#[tokio::test]
async fn whoami_failure_puts_invalid_log_warning_before_error() {
    let lines = assert_whoami_login_rejected(&[], INVALID_LOG_CONFIG)
        .await
        .unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let warning = lines.first().unwrap();
    assert!(
        warning.starts_with("truenas: warning: ignoring invalid log level \"loud\"")
            && warning.ends_with("using error"),
        "{warning}"
    );
}

#[tokio::test]
async fn whoami_quiet_failure_suppresses_invalid_log_warning() {
    let lines = assert_whoami_login_rejected(&["-q"], INVALID_LOG_CONFIG)
        .await
        .unwrap();
    assert!(lines.is_empty(), "{lines:?}");
}

#[tokio::test]
async fn whoami_upgrade_redirect_is_not_followed() {
    let fake = Fake::default();
    fake.redirect_upgrade();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &[]).await.unwrap();
    assert_text_failure(&output, 1, "redirect (HTTP 307)").unwrap();
    assert_matches!(fake.received().as_slice(), [Received::Upgrade { .. }]);
}

#[tokio::test]
async fn whoami_close_before_login_exits_1_with_the_reason_and_allowlist_hint() {
    let refusing = |code, reason| async move {
        let fake = Fake::default();
        fake.close_instead_of_answering("auth.login_ex", code, reason);
        fake.listen(Leaf::Loopback).await.unwrap()
    };
    let human = run_whoami(&refusing(1008, NOT_ALLOWED).await, &[])
        .await
        .unwrap();
    assert_eq!(human.code, 1);
    assert_eq!(human.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8(human.stderr).unwrap(),
        format!(
            "truenas: login did not complete, so nothing was sent: TrueNAS closed the connection with code 1008: {NOT_ALLOWED}\n  hint: {}\n",
            truenas_frontend::CLOSED_BEFORE_LOGIN
        )
    );

    for (code, reason, ending) in [
        (1008, NOT_ALLOWED, NOT_ALLOWED),
        (1000, "", "with code 1000 and no reason"),
    ] {
        let out = run_whoami(&refusing(code, reason).await, &["-o", "json"])
            .await
            .unwrap();
        let stderr = assert_text_failure(&out, 1, ending).unwrap();
        assert!(
            stderr.contains(truenas_frontend::CLOSED_BEFORE_LOGIN),
            "{stderr}"
        );
    }
}

#[tokio::test]
async fn a_close_after_login_exits_1_with_state_hint() {
    let fake = Fake::default();
    fake.close_instead_of_answering("system.info", 1008, NOT_ALLOWED);
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_tls_command(&listener, "system", &["info", "-o", "json"], "", |_| {})
        .await
        .unwrap();
    let stderr = assert_text_failure(&output, 1, "connection lost").unwrap();
    assert!(stderr.contains("Check the state on TrueNAS"), "{stderr}");
}

#[tokio::test]
async fn whoami_method_unavailable_names_the_method() {
    let fake = Fake::default();
    fake.answer_error(
        "auth.login_ex",
        json!({"code": -32601, "message": "Method not found"}),
    );
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &["-o", "json"]).await.unwrap();
    let stderr = assert_text_failure(&output, 1, "auth.login_ex").unwrap();
    assert!(stderr.contains("-32601"), "{stderr}");
}

#[tokio::test]
async fn whoami_rejects_invalid_output_flag_before_connecting() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &["-o", "bogus"]).await.unwrap();
    assert_text_failure(&output, 2, "invalid value 'bogus'").unwrap();
    assert_eq!(fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn whoami_untrusted_certificate_reports_names_fingerprints_and_trust_settings() {
    let listener = Fake::default().listen(Leaf::OtherHost).await.unwrap();
    let output = run_whoami(&listener, &["-o", "json"]).await.unwrap();
    let stderr = assert_text_failure(&output, 1, "other.invalid").unwrap();
    assert!(stderr.contains("tls.ca_file"), "{stderr}");
    let [sha256, sha1] = [&SHA256, &SHA1_FOR_LEGACY_USE_ONLY].map(|algorithm| {
        digest(algorithm, &listener.leaf_der)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .concat()
    });
    for (prefix, expected) in [("SHA-256: ", &sha256), ("SHA-1: ", &sha1)] {
        let (_, tail) = stderr.split_once(prefix).unwrap();
        let (hex, _) = tail.split_once('.').unwrap();
        assert_eq!(hex, expected, "{prefix}fingerprint of the presented leaf");
    }
    assert!(stderr.contains(&format!("tls.fingerprint = \"{sha256}\"")));
}

#[tokio::test]
async fn whoami_rate_limit_and_ended_session_report_next_steps() {
    for (errno, errname, expected_msg, expected_hint) in [
        (16, "EBUSY", "retry after 60s", "60 seconds"),
        (207, "ENOTAUTHENTICATED", "session ended", "Check the state"),
    ] {
        let fake = Fake::default();
        fake.answer_error(
            "auth.login_ex",
            json!({"code": -32001, "data": {
                "error": errno, "errname": errname, "extra": null
            }}),
        );
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let output = run_whoami(&listener, &["-o", "json"]).await.unwrap();
        let stderr = assert_text_failure(&output, 1, expected_msg).unwrap();
        assert!(stderr.contains(expected_hint), "{stderr}");
    }
}

#[tokio::test]
async fn clap_errors_render_plain_text_and_exit_2() {
    for args in [
        &["-o", "json", "nosuchcommand"][..],
        &["-o", "json", "whoami", "--bogus"][..],
        &["whoami", "--bogus"][..],
    ] {
        let out = run_raw(args, MapEnv::new(), MemoryTerminal::new()).await;
        assert_eq!(out.code, 2, "{args:?}");
        assert_eq!(out.stdout, [] as [u8; 0]);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("error:"), "{stderr}");
        assert!(serde_json::from_str::<Value>(&stderr).is_err(), "{stderr}");
    }
}

#[tokio::test]
async fn help_explains_compact_exit_codes_and_output_formats() {
    let out = run_raw(&["--help"], MapEnv::new(), MemoryTerminal::new()).await;
    let help = String::from_utf8(out.stdout).unwrap();
    let (output_rules, codes) = help.split_once("Exit codes:\n").unwrap();
    assert_eq!(
        codes
            .trim()
            .lines()
            .map(|line| {
                let (code, meaning) = line.trim_start().split_once(' ').unwrap();
                (code, meaning.trim_start())
            })
            .collect::<Vec<_>>(),
        [
            ("0", "Done. A closed stdout pipe is also 0."),
            (
                "1",
                "Runtime, configuration, or aborted (declined confirmation) error.",
            ),
            (
                "2",
                "Usage error or non-interactive confirmation refusal (use --yes or --dry-run).",
            ),
            ("3", "Check failed."),
            ("4", "Queued or still running (wait timeout passed)."),
            (
                "130",
                "Interrupted (SIGINT). A job already started carries on."
            ),
        ]
    );
    assert!(output_rules.contains("-o table|json|csv"));
    assert!(output_rules.contains("NDJSON"));
}

#[tokio::test]
async fn subscribe_prints_gap_and_counts_only_events() {
    for (name, extra) in [(EVENT_NAME, &[][..]), ("*", &["-o", "json"][..])] {
        let fake = subscription_peer();
        fake.before_reply(SUBSCRIBE, (0..67).map(event_frame).collect());
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec![name, "--count", "2", "--for", "3"];
        args.extend_from_slice(extra);
        let output = run_tls_command(&listener, "subscribe", &args, "", |_| {})
            .await
            .unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(output.stderr, [] as [u8; 0]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.ends_with('\n'));
        let lines = stdout
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<Vec<Value>, _>>()
            .unwrap();
        assert_eq!(
            lines,
            [json!({"missed": 3}), expected_event(3), expected_event(4)]
        );
        listener.task.await.unwrap().unwrap();
        assert_subscribed_as(&fake, name);
    }
}

#[tokio::test]
async fn subscribe_time_limit_waits_for_acknowledgement() {
    let name = r#"reporting.realtime:{"interval":2}"#;
    for acknowledged in [true, false] {
        let fake = subscription_peer();
        if !acknowledged {
            fake.stall(SUBSCRIBE);
        }
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let start = std::time::Instant::now();
        let output = run_tls_command(
            &listener,
            "subscribe",
            &[name, "--for", "1", "-o", "json"],
            "",
            |_| {},
        )
        .await
        .unwrap();
        if acknowledged {
            assert!(output.success(), "{output:?}");
            assert_eq!(output.stdout, [] as [u8; 0]);
            assert_eq!(output.stderr, [] as [u8; 0]);
            assert!(start.elapsed() >= Duration::from_secs(1));
        } else {
            assert_text_failure(&output, 1, "call timed out").unwrap();
        }
        listener.task.await.unwrap().unwrap();
        assert_subscribed_as(&fake, name);
    }
}

#[tokio::test]
async fn subscribe_reports_server_end_and_refusal() {
    for (ended, expected) in [(true, "ended the subscription"), (false, "not authorised")] {
        let fake = subscription_peer();
        if ended {
            fake.before_reply(
                SUBSCRIBE,
                vec![json!({
                    "jsonrpc": "2.0", "method": "notify_unsubscribed",
                    "params": {"collection": EVENT_NAME, "error": null}
                })],
            );
        } else {
            fake.answer_error(
                SUBSCRIBE,
                json!({
                    "code": -32001, "message": "Method call error",
                    "data": {"error": 13, "errname": "EACCES", "reason": "[EACCES] This event name is outside the key's subscription permissions",
                        "extra": null, "trace": {"class": "CallError"}}
                }),
            );
        }
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let output = run_tls_command(
            &listener,
            "subscribe",
            &[EVENT_NAME, "-o", "json", "--for", "2"],
            "",
            |_| {},
        )
        .await
        .unwrap();
        assert_text_failure(&output, 1, expected).unwrap();
        assert_subscribed_as(&fake, EVENT_NAME);
    }
}

#[tokio::test]
async fn subscribe_rejects_zero_limits() {
    for flag in ["--count", "--for"] {
        let out = run_raw(
            &["subscribe", EVENT_NAME, flag, "0", "-o", "json"],
            MapEnv::new(),
            MemoryTerminal::new(),
        )
        .await;
        assert_text_failure(&out, 2, flag).unwrap();
    }
}

#[tokio::test]
async fn subscribe_login_failure_reports_plain_text_error() -> anyhow::Result<()> {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "AUTH_ERR"}));
    let listener = fake.listen(Leaf::Loopback).await?;
    let out = run_tls_command(&listener, "subscribe", &[EVENT_NAME], "", |_| {}).await?;
    assert_text_failure(&out, 1, "login failed")?;
    Ok(())
}

#[tokio::test]
async fn system_info_and_status_shortcut_render_table_json_and_csv() {
    let raw = truenas_fake::recorded::result("25.10.8", "system.info").unwrap();
    for (subcommand, base_args) in [("system", &["info"][..]), ("status", &[][..])] {
        for format in ["table", "json", "csv"] {
            let fake = Fake::default();
            fake.answer("system.info", raw.clone());
            let listener = fake.listen(Leaf::Loopback).await.unwrap();
            let mut args = base_args.to_vec();
            args.extend(["-o", format]);
            let output = run_tls_command(&listener, subcommand, &args, "", |_| {})
                .await
                .unwrap();
            assert!(output.success(), "{output:?}");
            assert_eq!(output.stderr, [] as [u8; 0]);
            if format == "json" {
                assert_eq!(
                    serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                    json!({
                        "version": raw["version"],
                        "hostname": raw["hostname"],
                        "uptime_seconds": raw["uptime_seconds"],
                        "datetime": "2026-11-23T19:40:35Z",
                        "timezone": raw["timezone"],
                        "physmem": 4_112_023_552_u64,
                        "cores": raw["cores"],
                        "loadavg": raw["loadavg"],
                    })
                );
            } else if format == "csv" {
                let text = String::from_utf8(output.stdout).unwrap();
                let mut lines = text.lines();
                assert_eq!(
                    lines.next(),
                    Some("VERSION,HOSTNAME,UPTIME_SECONDS,DATETIME,TIMEZONE,PHYSMEM,CORES,LOADAVG")
                );
                let row = lines.next().unwrap();
                assert!(row.contains(raw["hostname"].as_str().unwrap()), "{row}");
                assert!(row.contains("3.82 GiB"), "{row}");
            } else {
                let text = String::from_utf8(output.stdout).unwrap();
                assert_system_info_table(&text, raw["hostname"].as_str().unwrap());
            }
            listener.task.await.unwrap().unwrap();
        }
    }
}

fn assert_system_info_table(text: &str, hostname: &str) {
    let lines: Vec<_> = text.lines().collect();
    let [header, row] = lines.as_slice() else {
        panic!("expected a header and one system")
    };
    assert_eq!(
        header.split_whitespace().collect::<Vec<_>>(),
        [
            "VERSION",
            "HOSTNAME",
            "UPTIME_SECONDS",
            "DATETIME",
            "TIMEZONE",
            "PHYSMEM",
            "CORES",
            "LOADAVG"
        ]
    );
    for (column, next, expected) in [
        ("HOSTNAME", "UPTIME_SECONDS", hostname),
        ("DATETIME", "TIMEZONE", "2026-11-23T19:40Z"),
        ("PHYSMEM", "CORES", "3.82 GiB"),
    ] {
        let start = header.find(column).unwrap();
        let end = header.find(next).unwrap();
        assert_eq!(
            row.get(start..end).unwrap().trim_end(),
            expected,
            "{column}"
        );
    }
}
