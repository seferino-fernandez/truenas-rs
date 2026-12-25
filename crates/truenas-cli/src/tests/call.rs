use super::{
    KEY, MapEnv, MemoryTerminal, RunOutput, assert_text_failure, run_raw, run_tls_command,
};
use serde_json::{Value, json};
use std::assert_matches;
use truenas_core::MethodClass;
use truenas_fake::{Fake, Leaf, Listener, Received, jobs::SCRUB_25};

const UNKNOWN: &str = truenas_frontend::UNKNOWN_CLASS;

async fn run(listener: &Listener, args: &[&str], input: Option<&str>) -> anyhow::Result<RunOutput> {
    run_tls_command(listener, "call", args, "", |spec| {
        if let Some(input) = input {
            spec.stdin(input.as_bytes());
        }
    })
    .await
}

fn assert_one_call(fake: &Fake, method: &str, params: &Value) {
    let log = fake.received();
    assert_matches!(log.as_slice(), [Received::Upgrade { .. }, Received::Text(login), Received::Text(call), Received::Close(_)]
        if login["method"] == "auth.login_ex" && call["method"] == method && &call["params"] == params, "{log:?}");
}

#[tokio::test]
async fn interactive_terminal_previews_and_sends_only_on_y_or_yes() {
    let method = "core.job_abort";
    for answer in [Some("n\n"), Some("y\n"), None] {
        let fake = Fake::default();
        fake.answer(method, Value::Null);
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec![method, "[4894]", "-o", "json"];
        if answer.is_none() {
            args.push("--yes");
        }
        let output = run_tls_command(&listener, "call", &args, "", |spec| {
            spec.interactive(true);
            if let Some(reply) = answer {
                spec.stdin(reply.as_bytes());
            }
        })
        .await
        .unwrap();
        let stderr = String::from_utf8(output.stderr.clone()).unwrap();
        let mut lines = stderr.lines();
        assert_eq!(lines.next(), Some("core.job_abort (destructive)"));
        let params: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(params, json!([4894]));
        if answer == Some("n\n") {
            assert_eq!(lines.next(), Some("Send this call? [y/N]"));
            assert_eq!(fake.received(), [] as [Received; 0]);
            assert_eq!(output.code, 1);
            let error_line = lines.next().unwrap();
            assert!(error_line.contains(method), "{error_line}");
            assert!(error_line.contains("not confirmed"), "{error_line}");
        } else {
            if answer == Some("y\n") {
                assert_eq!(lines.next(), Some("Send this call? [y/N]"));
            }
            assert_eq!(lines.next(), None);
            assert!(output.success(), "{output:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                Value::Null
            );
            listener.task.await.unwrap().unwrap();
            assert_one_call(&fake, method, &params);
        }
    }
}

#[tokio::test]
async fn raw_call_sends_once_and_prints_the_json_result() {
    let recording: Value = serde_json::from_str(SCRUB_25).unwrap();
    let job = &recording[0]["params"]["fields"];
    for (method, args, input, params, result, note) in [
        ("core.ping", vec![], None, json!([]), json!("pong"), ""),
        (
            "pool.scrub.scrub",
            vec!["-"],
            Some("[\"tank\", \"START\"]\n"),
            job["arguments"].clone(),
            job["id"].clone(),
            "",
        ),
        (
            "core.job_abort",
            vec!["[4894]", "--yes", "-o", "json"],
            None,
            json!([4894]),
            Value::Null,
            "",
        ),
        (
            "core.bulk",
            vec![r#"["system.general.config",[[]]]"#, "-y"],
            None,
            json!(["system.general.config", [[]]]),
            json!(5062),
            UNKNOWN,
        ),
    ] {
        let fake = Fake::default();
        fake.answer(method, result.clone());
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut command = vec![method];
        command.extend(args);
        let output = run(&listener, &command, input).await.unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            result
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim_end(), note);
        listener.task.await.unwrap().unwrap();
        assert_one_call(&fake, method, &params);
    }
}

#[tokio::test]
async fn raw_call_returns_credentials_as_sent() {
    let recording: Value = serde_json::from_str(SCRUB_25).unwrap();
    let mut job = recording[0]["params"]["fields"].clone();
    job["result"] =
        json!({"password":"hunter2", "url":"https://u:pw@nas", "Authorization":"Bearer abc"});
    job["description"] = json!(format!("job {KEY}"));
    let fake = Fake::default();
    fake.answer("core.get_jobs", json!([job]));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run(&listener, &["core.get_jobs", "-o", "json"], None)
        .await
        .unwrap();
    assert!(output.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([job])
    );
    assert_one_call(&fake, "core.get_jobs", &json!([]));
}

#[tokio::test]
async fn confirmation_refusals_precede_connection() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    for method in ["service.stop", "core.bulk"] {
        let output = run(&listener, &[method, "-o", "json"], None).await.unwrap();
        let stderr =
            assert_text_failure(&output, 2, &format!("{method} requires confirmation.")).unwrap();
        assert!(
            stderr.contains("Pass --yes to send. Use --dry-run to preview it."),
            "{stderr}"
        );
        if method == "core.bulk" {
            assert!(stderr.contains(UNKNOWN), "{stderr}");
        }
    }
    assert_eq!(fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn dry_run_prints_the_preview_and_quiet_drops_the_unknown_note() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    for (flag, quiet) in [("--dry-run", false), ("-n", true)] {
        let args = r#"["core.ping",[[]]]"#;
        let mut command = vec!["core.bulk", args, flag];
        if quiet {
            command.extend(["-q", "-o", "json"]);
        }
        let output = run(&listener, &command, None).await.unwrap();
        assert!(output.success(), "{output:?}");
        if quiet {
            assert_eq!(output.stderr, b"");
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                json!({"method":"core.bulk","class":"destructive","params":["core.ping",[[]]],"at_stake":[]})
            );
        } else {
            assert_eq!(
                String::from_utf8(output.stderr).unwrap(),
                format!("{UNKNOWN}\n")
            );
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("core.bulk (destructive)\n{args}\n")
            );
        }
    }
    assert_eq!(fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn arguments_must_be_one_array() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    for (arg, input) in [
        ("{}", None),
        ("null", None),
        ("[] []", None),
        ("-", Some("")),
        ("-", Some("[broken]")),
    ] {
        let output = run(
            &listener,
            &["service.stop", arg, "--yes", "-o", "json"],
            input,
        )
        .await
        .unwrap();
        assert_text_failure(&output, 2, "call arguments must be one JSON array").unwrap();
    }
    let params = r#"[{"********":"before********after"},null]"#;
    let output = run(
        &listener,
        &["service.stop", params, "-n", "-o", "json"],
        None,
    )
    .await
    .unwrap();
    assert!(output.success(), "{output:?}");
    let preview: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        preview["params"],
        serde_json::from_str::<Value>(params).unwrap()
    );
    assert_eq!(fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn raw_call_sends_literal_asterisks() {
    for (arg, input) in [
        (r#"["********"]"#, None),
        ("-", Some(r#"[{"nested":[{"key":"********"}]}]"#)),
    ] {
        let fake = Fake::default();
        fake.answer("disk.query", json!([]));
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let output = run(&listener, &["disk.query", arg, "-o", "json"], input)
            .await
            .unwrap();
        assert!(output.success(), "{output:?}");
        assert_one_call(
            &fake,
            "disk.query",
            &serde_json::from_str(input.unwrap_or(arg)).unwrap(),
        );
    }
}

#[tokio::test]
async fn stderr_preserves_reason_except_for_api_key_forms() {
    let fake = Fake::default();
    let key = r#"a"b&c"#;
    fake.answer_error(
        "disk.query",
        json!({"code":-32001,"data":{
            "reason":r#"password=hunter2 a"b&c a\"b&c a%22b%26c end"#
        }}),
    );
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_tls_command(
        &listener,
        "call",
        &["disk.query", "-o", "json"],
        "",
        |spec| {
            spec.api_key(key);
        },
    )
    .await
    .unwrap();
    assert_text_failure(
        &output,
        1,
        "disk.query: password=hunter2 ******** ******** ******** end",
    )
    .unwrap();
}

pub(super) async fn decline_preview(
    listener: &Listener,
    noun: &str,
    args: &[&str],
    expected: &[&str],
) -> anyhow::Result<()> {
    let output = run_tls_command(listener, noun, args, "", |spec| {
        spec.interactive(true).stdin("n\n");
    })
    .await?;
    anyhow::ensure!(output.code == 1, "decline exited with {}", output.code);
    let stderr = String::from_utf8(output.stderr)?;
    let mut lines = stderr.lines();
    for &line in expected {
        let actual = lines.next();
        anyhow::ensure!(
            actual == Some(line),
            "expected {line:?}, received {actual:?}"
        );
    }
    Ok(())
}

const TYPED_CHANGES: &[(&str, &str, &[&str])] = &[
    ("pool", "pool.scrub.scrub", &["scrub", "tank", "--no-wait"]),
    ("job", "core.job_abort", &["abort", "89"]),
    ("dataset", "pool.dataset.create", &["create", "tank/media"]),
    (
        "dataset",
        "pool.dataset.delete",
        &["delete", "tank/rs-test-change"],
    ),
    (
        "dataset",
        "pool.dataset.update",
        &["update", "tank/rs-test-change", "--quota", "none"],
    ),
    (
        "snapshot",
        "pool.snapshot.create",
        &["create", "tank/media", "nightly"],
    ),
    (
        "snapshot",
        "pool.snapshot.delete",
        &["delete", "tank/rs-test-snapshots@early"],
    ),
    (
        "snapshot",
        "pool.snapshot.rollback",
        &["rollback", "tank/rs-test-snapshots@late"],
    ),
    ("service", "service.start", &["start", "ftp"]),
    ("service", "service.stop", &["stop", "ftp"]),
    ("service", "service.restart", &["restart", "ftp"]),
    (
        "service",
        "service.update",
        &["update", "ftp", "--enable", "false"],
    ),
    (
        "nfs-share",
        "sharing.nfs.create",
        &["create", "/mnt/tank/media"],
    ),
    ("nfs-share", "sharing.nfs.delete", &["delete", "1"]),
    (
        "nfs-share",
        "sharing.nfs.update",
        &["update", "1", "--ro", "true"],
    ),
    (
        "smb-share",
        "sharing.smb.create",
        &["create", "media", "--path", "/mnt/tank/media"],
    ),
    ("smb-share", "sharing.smb.delete", &["delete", "1"]),
    (
        "smb-share",
        "sharing.smb.update",
        &["update", "1", "--readonly", "true"],
    ),
];

#[test]
fn typed_changes_list_every_command_that_changes_something() {
    use crate::help::Methods;
    let mut declared = std::collections::BTreeSet::new();
    for command in crate::Cli::tagged_command().get_subcommands() {
        for leaf in std::iter::once(command).chain(command.get_subcommands()) {
            if let Some(Methods::Fixed(method)) = leaf.get::<Methods>()
                && MethodClass::of(method) != MethodClass::Read
            {
                declared.insert(*method);
            }
        }
    }
    let listed = TYPED_CHANGES.iter().map(|&(_, method, _)| method);
    assert_eq!(listed.collect::<std::collections::BTreeSet<_>>(), declared);
}

fn serve_preview_reads(fake: &Fake, noun: &str) -> anyhow::Result<()> {
    use truenas_fake::recorded;
    let release = "25.10.8";
    match noun {
        "dataset" => recorded::dataset_changes(fake, release)?,
        "snapshot" => recorded::snapshot_changes(fake, release)?,
        "service" => recorded::ftp_change(fake, "service.start")?,
        "job" => fake.answer(
            "core.get_jobs",
            recorded::result(release, "core.get_jobs.unselected")?,
        ),
        "smb-share" => recorded::smb_shares(fake, release)?,
        "nfs-share" => recorded::nfs_shares(fake, release)?,
        "pool" => {}
        _ => anyhow::bail!("missing preview setup for {noun}"),
    }
    Ok(())
}

#[tokio::test]
async fn every_typed_change_obeys_the_confirmation_decision() {
    use truenas_core::{
        Client,
        access::{Confirmation, Decision, Policy},
    };
    let policy_client = Client::builder("https://localhost", "admin", "unused")
        .connect_lazy()
        .unwrap();
    for &(noun, method, args) in TYPED_CHANGES {
        for dry_run in [true, false] {
            let fake = Fake::default();
            let listener = fake.listen(Leaf::Loopback).await.unwrap();
            let expected = Policy::new(MethodClass::Destructive, Confirmation::Require)
                .dry_run(dry_run)
                .decide(policy_client.call(method, ()))
                .await;
            let mut args = args.to_vec();
            if dry_run {
                serve_preview_reads(&fake, noun).unwrap();
                args.push("--dry-run");
            }
            args.extend(["-o", "json"]);
            let output = run_tls_command(&listener, noun, &args, "", |_| {})
                .await
                .unwrap();
            match expected {
                Err(_) => {
                    assert_text_failure(&output, 2, &format!("{method} requires confirmation."))
                        .unwrap();
                    assert!(fake.received().is_empty(), "{method}");
                }
                Ok(Decision::PreviewOnly {
                    preview: expected, ..
                }) => {
                    let sent = fake.received();
                    assert!(
                        !sent
                            .iter()
                            .any(|r| matches!(r, Received::Text(msg) if msg["method"] == method)),
                        "dry run sent {method}"
                    );
                    assert!(output.success(), "{method}: {output:?}");
                    let preview: Value = serde_json::from_slice(&output.stdout).unwrap();
                    assert_eq!(preview["method"], expected.method);
                    assert_eq!(preview["class"], json!(expected.class));
                }
                Ok(Decision::Send { .. }) => assert!(
                    fake.received()
                        .iter()
                        .any(|r| matches!(r, Received::Text(msg) if msg["method"] == method)),
                    "{method}: {output:?}"
                ),
                _ => panic!("unexpected non-interactive decision for {method}"),
            }
        }
    }
}

#[tokio::test]
async fn tightened_typed_changes_require_confirmation_before_connecting() {
    let fake = Fake::default();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    for &(noun, method, args) in TYPED_CHANGES {
        let mut args = args.to_vec();
        args.extend(["-o", "json"]);
        let output = MethodClass::with_test_class(
            method,
            MethodClass::Destructive,
            run_tls_command(&listener, noun, &args, "", |_| {}),
        )
        .await
        .unwrap();
        assert_text_failure(&output, 2, &format!("{method} requires confirmation.")).unwrap();
        assert!(fake.received().is_empty(), "{method}");
    }
}

#[tokio::test]
async fn call_array_error_reports_plain_text() -> anyhow::Result<()> {
    let listener = Fake::default().listen(Leaf::Loopback).await?;
    let out = run(&listener, &["core.ping", "{}"], None).await?;
    assert_text_failure(&out, 2, "call arguments must be one JSON array")?;
    Ok(())
}

#[tokio::test]
async fn call_missing_method_reports_clap_usage_on_stderr() -> anyhow::Result<()> {
    let out = run_raw(&["call"], MapEnv::new(), MemoryTerminal::new()).await;
    anyhow::ensure!(out.code == 2);
    anyhow::ensure!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr)?;
    anyhow::ensure!(stderr.contains("Usage: truenas call"), "{stderr}");
    Ok(())
}

#[tokio::test]
async fn call_validates_array_between_ca_read_and_client_build() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let ca = dir.path().join("ca.pem");
    let missing = dir.path().join("absent.pem");
    std::fs::write(&ca, "invalid PEM")?;
    let listener = Fake::default().listen(Leaf::Loopback).await?;
    for (path, array, code, expected) in [
        (&ca, "{}", 2, "call arguments must be one JSON array"),
        (&ca, "[]", 1, "invalid connection setting"),
        (&missing, "{}", 1, "I/O error"),
    ] {
        let out = run(
            &listener,
            &[
                "core.ping",
                array,
                "-o",
                "json",
                "--tls-ca-file",
                path.to_str().unwrap(),
            ],
            None,
        )
        .await?;
        assert_text_failure(&out, code, expected)?;
    }
    Ok(())
}
