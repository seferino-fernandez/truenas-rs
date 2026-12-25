//! Focused subprocess smoke tests for real OS behavior:
//! `SIGINT` interruption, PTYs, broken stdout pipes and `/dev/full`,
//! `SSL_CERT_FILE` system-store TLS, `COMPLETE` dynamic completions,
//! process-level `NO_COLOR`/`TERM`/`RUST_LOG` tracing, help snapshots,
//! and real process exit codes.

use std::assert_matches;
use std::time::Duration;

use anyhow::Context as _;
use assert_cmd::Command;
use predicates::str::contains;
use serde_json::{Value, json};
use truenas_core::{ApiVersion, Error, LoginFailure};
use truenas_fake::{Fake, Leaf, Listener, Received, jobs::SCRUB_25};

const KEY: &str = "cli-configured-key-41d";
const LOGIN_HINT: &str =
    "Check the configured username and API key, and verify the user has an administrative role.";
const SUBSCRIBE: &str = "core.subscribe";
const EVENT_NAME: &str = "api_key.query";

#[test]
fn dynamic_completion_registration() {
    // With COMPLETE set and no completion args, the binary prints its registration script.
    Command::cargo_bin("truenas")
        .unwrap()
        .env("COMPLETE", "bash")
        .assert()
        .success()
        .stdout(contains("COMPLETE"));
}

#[test]
fn dynamic_completion_unknown_shell_reports_usage_error() {
    let unknown_shell = Command::cargo_bin("truenas")
        .unwrap()
        .env("COMPLETE", "unknown")
        .output()
        .unwrap();
    assert_text_failure(&unknown_shell, 2, "unknown completion shell").unwrap();
}

async fn run_whoami(
    listener: &Listener,
    args: &[&str],
    rust_log: Option<&str>,
) -> anyhow::Result<std::process::Output> {
    run_whoami_with_config(listener, args, rust_log, "").await
}

async fn run_whoami_with_config(
    listener: &Listener,
    args: &[&str],
    rust_log: Option<&str>,
    config_contents: &str,
) -> anyhow::Result<std::process::Output> {
    run_tls_command(listener, "whoami", args, config_contents, |cmd| {
        if let Some(level) = rust_log {
            cmd.env("RUST_LOG", level);
        }
    })
    .await
}

async fn run_tls_command(
    listener: &Listener,
    subcommand: &str,
    args: &[&str],
    config_contents: &str,
    configure: impl FnOnce(&mut Command),
) -> anyhow::Result<std::process::Output> {
    let dir = tempfile::tempdir()?;
    let cmd = tls_command(dir.path(), listener, subcommand, args, config_contents)?;
    let mut command = Command::from_std(cmd);
    command.timeout(Duration::from_secs(10));
    configure(&mut command);
    Ok(tokio::task::spawn_blocking(move || command.output()).await??)
}

#[cfg(target_os = "linux")]
fn whoami_command(
    dir: &std::path::Path,
    listener: &Listener,
    args: &[&str],
    config_contents: &str,
) -> anyhow::Result<std::process::Command> {
    tls_command(dir, listener, "whoami", args, config_contents)
}

fn tls_command(
    dir: &std::path::Path,
    listener: &Listener,
    subcommand: &str,
    args: &[&str],
    config_contents: &str,
) -> anyhow::Result<std::process::Command> {
    let config = dir.join("config.toml");
    let ca = dir.join("ca.pem");
    let mut options = std::fs::File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(&config)?, config_contents.as_bytes())?;
    std::fs::write(&ca, &listener.ca_pem)?;

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_truenas"));
    command
        .env_clear()
        .env("SSL_CERT_FILE", ca)
        .env("TRUENAS_API_KEY", KEY)
        .arg(subcommand)
        .arg("--config")
        .arg(config)
        .args([
            "--base-url",
            &listener.base_url,
            "--username",
            "configured-login",
            "--connect-timeout",
            "2",
            "--call-timeout",
            "2",
        ])
        .args(args);
    Ok(command)
}

#[cfg(unix)]
async fn run_on_stderr_pty(
    mut command: std::process::Command,
) -> anyhow::Result<std::process::Output> {
    use std::fs::File;
    use std::io::{BufRead as _, BufReader, Write as _};

    tokio::task::spawn_blocking(move || {
        let pty = rustix_openpty::openpty(None, None)?;
        let mut user = File::from(pty.user);
        let mut controller = BufReader::new(File::from(pty.controller));
        let mut output = command.stderr(user.try_clone()?).output()?;
        // Keep the slave open and delimit the captured bytes on every Unix PTY.
        let end = b"end of stderr capture\r\n";
        writeln!(user, "end of stderr capture")?;
        let mut line = Vec::new();
        while controller.read_until(b'\n', &mut line)? != 0 {
            if line == end {
                return Ok(output);
            }
            output.stderr.extend_from_slice(&line);
            line.clear();
        }
        anyhow::bail!("PTY closed before the end of stderr capture");
    })
    .await?
}

#[cfg(unix)]
fn spawn_at_terminal(
    cmd: &mut std::process::Command,
) -> anyhow::Result<(
    std::fs::File,
    std::io::BufReader<std::fs::File>,
    std::process::Child,
)> {
    use std::fs::File;
    use std::io::BufReader;
    let pty = rustix_openpty::openpty(None, None)?;
    let user = File::from(pty.user);
    let controller = BufReader::new(File::from(pty.controller));
    let child = cmd
        .stdin(user.try_clone()?)
        .stderr(user.try_clone()?)
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    Ok((user, controller, child))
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

#[tokio::test]
async fn whoami_json_uses_system_store_and_sends_only_login_and_close() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &["-o", "json", "--api-version", "current"], None)
        .await
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, [] as [u8; 0]);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result,
        admin_identity(&listener.base_url, "current").unwrap()
    );

    listener.task.await.unwrap().unwrap();
    let log = fake.received();
    assert_matches!(
        log.as_slice(),
        [Received::Upgrade { path, .. }, Received::Text(login), Received::Close(Some((1000, _)))]
            if path == "/api/current" && login["method"] == "auth.login_ex"
                && login["params"][0]["username"] == "configured-login"
                && login["params"][0]["api_key"] == KEY,
        "{log:?}"
    );
}

#[tokio::test]
async fn whoami_json_verbose_logs_connection_on_stderr() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &["-o", "json", "-vv"], None)
        .await
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result,
        admin_identity(&listener.base_url, ApiVersion::PINNED).unwrap()
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr
            .lines()
            .any(|line| line.contains("INFO") && line.contains("connecting to TrueNAS")),
        "{stderr}"
    );
    listener.task.await.unwrap().unwrap();
}

#[cfg(unix)]
async fn assert_terminal_log_ansi(no_color: Option<&str>, expected: bool) -> anyhow::Result<()> {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await?;
    let dir = tempfile::tempdir()?;
    let mut command = tls_command(dir.path(), &listener, "whoami", &["-vv"], "")?;
    command.env("TERM", "xterm").env_remove("NO_COLOR");
    if let Some(value) = no_color {
        command.env("NO_COLOR", value);
    }
    let output = run_on_stderr_pty(command).await?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr)?;
    anyhow::ensure!(stderr.contains("connecting to TrueNAS"), "{stderr:?}");
    anyhow::ensure!(
        stderr.contains("\x1b[") == expected,
        "expected ANSI escapes: {expected}, stderr: {stderr:?}"
    );
    listener.task.await??;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_logs_disable_ansi_with_nonempty_no_color() -> anyhow::Result<()> {
    assert_terminal_log_ansi(Some("1"), false).await
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_logs_keep_ansi_with_empty_no_color() -> anyhow::Result<()> {
    assert_terminal_log_ansi(Some(""), true).await
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_logs_show_ansi_without_no_color() -> anyhow::Result<()> {
    assert_terminal_log_ansi(None, true).await
}

#[tokio::test]
async fn whoami_caps_transport_trace_even_with_specific_rust_log_directives() {
    assert_transport_trace_capped(&["-vvvv"]).await.unwrap();
}

#[tokio::test]
async fn whoami_json_caps_transport_trace_even_with_specific_rust_log_directives() {
    assert_transport_trace_capped(&["-o", "json", "-vvvv"])
        .await
        .unwrap();
}

async fn assert_transport_trace_capped(args: &[&str]) -> anyhow::Result<()> {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await?;
    let output = run_whoami(
        &listener,
        args,
        Some("trace,tungstenite::protocol::frame=trace"),
    )
    .await?;
    assert!(output.status.success(), "{output:?}");
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(shown.contains("connecting to TrueNAS"));
    assert!(!shown.contains(KEY));
    assert!(!shown.contains("writing frame"));
    assert!(!shown.contains("received frame"));
    listener.task.await??;
    Ok(())
}

#[tokio::test]
async fn whoami_login_rejection_uses_report_message() {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "AUTH_ERR"}));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &[], None).await.unwrap();
    let error = Error::LoginFailed(LoginFailure::Rejected);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "truenas: {}\n  hint: {LOGIN_HINT}\n",
            error.report().message
        )
    );
}

#[tokio::test]
async fn whoami_info_failure_puts_connection_logs_before_error() {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "AUTH_ERR"}));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami_with_config(&listener, &["-o", "json", "-vv"], None, "")
        .await
        .unwrap();
    let stderr = assert_text_failure(&output, 1, LOGIN_HINT).unwrap();
    assert!(
        stderr
            .lines()
            .any(|line| line.contains("INFO") && line.contains("connecting to TrueNAS")),
        "{stderr}"
    );
    assert!(
        stderr.lines().any(|line| {
            line.contains("WARN") && line.contains("TrueNAS connection attempt failed")
        }),
        "{stderr}"
    );
}

#[tokio::test]
async fn whoami_verbose_failure_keeps_plain_text_error() {
    let fake = Fake::default();
    fake.answer("auth.login_ex", json!({"response_type": "AUTH_ERR"}));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_whoami(&listener, &["-o", "json", "-vvvv"], Some("trace"))
        .await
        .unwrap();
    let stderr = assert_text_failure(&output, 1, LOGIN_HINT).unwrap();
    assert!(stderr.contains("connecting to TrueNAS"), "{stderr}");
}

fn help_text(args: &[&str]) -> anyhow::Result<String> {
    let output = Command::cargo_bin("truenas")?
        .env_clear()
        .args(args)
        .output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

/// Every command repeats the global options. Only the root snapshot shows them. The
/// others say where they belong, so a change to one option changes one snapshot.
#[test]
fn root_and_command_help_snapshots() {
    let root = help_text(&["--help"]).unwrap();
    let (_, options) = root.split_once("\nOptions:\n").unwrap();
    let (global_options, _) = options.split_once("  -h, --help").unwrap();
    insta::assert_snapshot!("root_help", root);
    insta::assert_snapshot!("help_help", help_text(&["help", "help"]).unwrap());

    for (snapshot, args) in [
        ("whoami_help", vec!["whoami", "--help"]),
        ("subscribe_help", vec!["subscribe", "--help"]),
        ("snapshot_help", vec!["snapshot", "--help"]),
        ("snapshot_delete_help", vec!["snapshot", "delete", "--help"]),
        (
            "snapshot_rollback_help",
            vec!["snapshot", "rollback", "--help"],
        ),
        ("snapshot_create_help", vec!["snapshot", "create", "--help"]),
        ("snapshot_list_help", vec!["snapshot", "list", "--help"]),
        ("dataset_help", vec!["dataset", "--help"]),
        ("dataset_update_help", vec!["dataset", "update", "--help"]),
        ("dataset_delete_help", vec!["dataset", "delete", "--help"]),
        ("dataset_create_help", vec!["dataset", "create", "--help"]),
        ("dataset_list_help", vec!["dataset", "list", "--help"]),
        ("alert_help", vec!["alert", "--help"]),
        ("alert_list_help", vec!["alert", "list", "--help"]),
        ("app_help", vec!["app", "--help"]),
        ("app_list_help", vec!["app", "list", "--help"]),
        ("disk_help", vec!["disk", "--help"]),
        ("disk_list_help", vec!["disk", "list", "--help"]),
        ("update_help", vec!["update", "--help"]),
        ("update_status_help", vec!["update", "status", "--help"]),
        ("pool_help", vec!["pool", "--help"]),
        ("pool_list_help", vec!["pool", "list", "--help"]),
        ("pool_scrub_help", vec!["pool", "scrub", "--help"]),
        ("service_help", vec!["service", "--help"]),
        ("service_list_help", vec!["service", "list", "--help"]),
        ("service_start_help", vec!["service", "start", "--help"]),
        ("service_stop_help", vec!["service", "stop", "--help"]),
        ("service_restart_help", vec!["service", "restart", "--help"]),
        ("service_update_help", vec!["service", "update", "--help"]),
        ("system_help", vec!["system", "--help"]),
        ("system_info_help", vec!["system", "info", "--help"]),
        ("job_help", vec!["job", "--help"]),
        ("job_list_help", vec!["job", "list", "--help"]),
        ("job_show_help", vec!["job", "show", "--help"]),
        ("job_abort_help", vec!["job", "abort", "--help"]),
        ("job_follow_help", vec!["job", "follow", "--help"]),
        ("call_help", vec!["call", "--help"]),
        ("completions_help", vec!["completions", "--help"]),
        ("man_help", vec!["man", "--help"]),
    ]
    .into_iter()
    .chain(share_help_cases())
    {
        let help = help_text(&args).unwrap();
        assert_eq!(help.matches(global_options).count(), 1, "{help}");
        insta::assert_snapshot!(
            snapshot,
            help.replace(global_options, "  [global options, see root_help]\n\n")
        );
    }
}

fn share_help_cases() -> [(&'static str, Vec<&'static str>); 10] {
    [
        ("nfs_share_help", vec!["nfs-share", "--help"]),
        ("nfs_share_list_help", vec!["nfs-share", "list", "--help"]),
        (
            "nfs_share_create_help",
            vec!["nfs-share", "create", "--help"],
        ),
        (
            "nfs_share_update_help",
            vec!["nfs-share", "update", "--help"],
        ),
        (
            "nfs_share_delete_help",
            vec!["nfs-share", "delete", "--help"],
        ),
        ("smb_share_help", vec!["smb-share", "--help"]),
        ("smb_share_list_help", vec!["smb-share", "list", "--help"]),
        (
            "smb_share_create_help",
            vec!["smb-share", "create", "--help"],
        ),
        (
            "smb_share_update_help",
            vec!["smb-share", "update", "--help"],
        ),
        (
            "smb_share_delete_help",
            vec!["smb-share", "delete", "--help"],
        ),
    ]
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

#[tokio::test]
async fn subscribe_flushes_events_before_disconnect_or_interrupt() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let cases = [
        1,
        #[cfg(unix)]
        130,
    ];
    for code in cases {
        let fake = subscription_peer();
        fake.before_reply(SUBSCRIBE, vec![event_frame(18)]);
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut child = tls_command(
            dir.path(),
            &listener,
            "subscribe",
            &[EVENT_NAME, "-o", "json", "--for", "3"],
            "",
        )
        .unwrap()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
        let stdout = child.stdout.take().unwrap();
        let line = tokio::task::spawn_blocking(move || BufReader::new(stdout).lines().next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            expected_event(18)
        );
        if code == 1 {
            listener.task.abort();
        }
        #[cfg(unix)]
        if code == 130 {
            interrupt_process(child.id()).unwrap();
        }
        let output = tokio::task::spawn_blocking(move || child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        if code == 1 {
            assert_text_failure(&output, 1, "connection lost").unwrap();
        } else {
            assert_eq!(output.status.code(), Some(130));
            assert_eq!(output.stderr, [] as [u8; 0]);
        }
        assert_subscribed_as(&fake, EVENT_NAME);
    }
}

#[cfg(unix)]
fn interrupt_process(pid: u32) -> anyhow::Result<()> {
    let signal = std::process::Command::new("kill")
        .args(["-s", "INT", &pid.to_string()])
        .status()?;
    anyhow::ensure!(signal.success(), "kill -s INT failed with {signal}");
    Ok(())
}

fn assert_text_failure(
    output: &std::process::Output,
    code: i32,
    expected: &str,
) -> anyhow::Result<String> {
    anyhow::ensure!(
        output.status.code() == Some(code) && output.stdout.is_empty(),
        "expected exit {code} and empty stdout: {output:?}"
    );
    let stderr = String::from_utf8(output.stderr.clone())?;
    anyhow::ensure!(
        stderr.contains(expected),
        "expected stderr to contain {expected:?}, got: {stderr:?}"
    );
    Ok(stderr)
}

#[test]
fn closed_stdout_pipe_exits_successfully() {
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_truenas"))
        .args(["-o", "json", "completions", "bash"])
        .stdout(write)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, [] as [u8; 0]);
}

#[cfg(target_os = "linux")]
#[test]
fn stdout_write_failures_exit_one() {
    for (args, complete) in [
        (vec!["-o", "json", "completions", "nushell"], "0"),
        (vec!["-o", "json", "--help"], "0"),
        (vec!["-o", "json"], "bash"),
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_truenas"))
            .args(args)
            .env("COMPLETE", complete)
            .stdout(full_device().unwrap())
            .output()
            .unwrap();
        assert_text_failure(&output, 1, "stdout").unwrap();
    }
}

#[cfg(target_os = "linux")]
fn full_device() -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).open("/dev/full")
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn whoami_reports_local_failure_if_its_result_cannot_be_written() {
    for flags in [&["-o", "json"][..], &[]] {
        let listener = Fake::default().listen(Leaf::Loopback).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut command = whoami_command(dir.path(), &listener, flags, "").unwrap();
        command.stdout(full_device().unwrap());
        let output = tokio::task::spawn_blocking(move || command.output())
            .await
            .unwrap()
            .unwrap();
        assert_text_failure(&output, 1, "could not write stdout:").unwrap();
        listener.task.await.unwrap().unwrap();
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_previews_the_call_and_sends_only_on_y_or_yes() {
    use std::io::{BufRead as _, Write as _};

    let method = "core.job_abort";
    for answer in [Some("n"), Some("y"), None] {
        let fake = Fake::default();
        fake.answer(method, Value::Null);
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = tls_command(
            dir.path(),
            &listener,
            "call",
            &[method, "[4894]", "-o", "json"],
            "",
        )
        .unwrap();
        if answer.is_none() {
            cmd.arg("--yes");
        }
        let (mut user, mut controller, child) = spawn_at_terminal(&mut cmd).unwrap();
        let completed = std::thread::spawn(move || {
            let output = child.wait_with_output()?;
            writeln!(user, "END")?;
            Ok::<_, std::io::Error>(output)
        });
        let mut lines = (&mut controller).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "core.job_abort (destructive)"
        );
        let params: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(params, json!([4894]));
        if let Some(reply) = answer {
            assert_eq!(lines.next().unwrap().unwrap(), "Send this call? [y/N]");
            assert_eq!(fake.received(), [] as [Received; 0]);
            writeln!(controller.get_mut(), "{reply}").unwrap();
        }
        let rest: Vec<_> = controller
            .lines()
            .map(Result::unwrap)
            .take_while(|line| line != "END")
            .collect();
        let output = completed.join().unwrap().unwrap();
        if answer == Some("n") {
            assert_eq!(fake.received(), [] as [Received; 0]);
            assert_eq!(output.status.code(), Some(1));
            let joined = rest.join("\n");
            assert!(
                joined.contains(method) && joined.contains("not confirmed"),
                "{joined}"
            );
        } else {
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                Value::Null
            );
            if answer.is_none() {
                assert!(rest.is_empty(), "{rest:?}");
            }
            listener.task.await.unwrap().unwrap();
            let log = fake.received();
            assert_matches!(log.as_slice(), [Received::Upgrade { .. }, Received::Text(login), Received::Text(call), Received::Close(_)]
                if login["method"] == "auth.login_ex" && call["method"] == method && call["params"] == params, "{log:?}");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_follow_with_dumb_term_prints_only_the_result() -> anyhow::Result<()> {
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25)?;
    let final_row = frames
        .last()
        .and_then(|frame| frame.pointer("/params/fields"))
        .ok_or_else(|| anyhow::anyhow!("scrub recording is missing its final row"))?;
    let result = final_row
        .get("result")
        .ok_or_else(|| anyhow::anyhow!("scrub recording is missing its final result"))?;
    let fake = subscription_peer();
    fake.answer("core.get_jobs", json!([final_row]));
    let listener = fake.listen(Leaf::Loopback).await?;
    let dir = tempfile::tempdir()?;
    let mut command = tls_command(dir.path(), &listener, "job", &["follow", "854"], "")?;
    command.env("TERM", "dumb").env_remove("NO_COLOR");

    let output = run_on_stderr_pty(command).await?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    let stdout: Value = serde_json::from_slice(&output.stdout)?;
    anyhow::ensure!(
        stdout == *result,
        "expected job result {result}, got {stdout}"
    );
    anyhow::ensure!(output.stderr.is_empty(), "unexpected progress: {output:?}");
    listener.task.await??;
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_follow_draws_progress_and_exits_on_interrupt_or_connection_loss() {
    use std::fs::File;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::process::Stdio;

    let frames: Vec<Value> = serde_json::from_str(SCRUB_25).unwrap();
    for interrupt in [false, true] {
        let fake = subscription_peer();
        fake.answer("core.get_jobs", json!([frames[2]["params"]["fields"]]));
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut command = tls_command(
            dir.path(),
            &listener,
            "job",
            &["follow", "854", "-o", "json"],
            "",
        )
        .unwrap();
        command.env("TERM", "xterm-256color");
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let mut user = File::from(pty.user);
        let mut controller = BufReader::new(File::from(pty.controller));
        let child = command
            .stdout(Stdio::piped())
            .stderr(user.try_clone().unwrap())
            .spawn()
            .unwrap();
        let expected = b"\r\x1b[2K76% [recorded text]";
        let mut drawn = vec![0; expected.len()];
        controller.read_exact(&mut drawn).unwrap();
        assert_eq!(drawn, expected);
        if interrupt {
            interrupt_process(child.id()).unwrap();
        } else {
            listener.task.abort();
        }
        let output = child.wait_with_output().unwrap();
        writeln!(user, "END").unwrap();
        let lines: Vec<_> = controller
            .lines()
            .map(Result::unwrap)
            .take_while(|line| line != "END")
            .collect();
        let joined = lines.join("\n");
        if interrupt {
            assert_eq!(output.status.code(), Some(130));
            assert!(
                joined.contains("Only a full-admin key can follow this job in a later run. Use truenas job follow 854."),
                "{joined}"
            );
        } else {
            assert_eq!(output.status.code(), Some(1));
            assert!(joined.contains("connection lost"), "{joined}");
        }
        assert!(!fake.received().iter().any(
            |frame| matches!(frame, Received::Text(request) if request["method"] == "core.job_abort")
        ));
    }
}
