use super::{MemoryTerminal, assert_text_failure, run_tls_command, subscription_peer};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use truenas_fake::{Fake, Leaf, Received, jobs::SCRUB_25};

const METHOD: &str = "pool.scrub.scrub";

#[tokio::test]
async fn pool_scrub_previews_actions_and_prints_the_id_or_completed_result() {
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25).unwrap();
    for (flags, action, expected) in [
        (vec![], "START", "Scrub start finished on pool tank.\n"),
        (
            vec!["--action", "pause", "--no-wait", "-o", "json"],
            "PAUSE",
            "854\n",
        ),
        (
            vec!["--action", "stop", "--yes", "-o", "json"],
            "STOP",
            "\"SUCCESS\"\n",
        ),
    ] {
        let fake = subscription_peer();
        if flags.contains(&"--no-wait") {
            fake.answer(METHOD, frames[0]["params"]["id"].clone());
        } else {
            truenas_fake::jobs::accept(&fake, frames.clone()).unwrap();
        }
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec!["scrub", "tank"];
        args.extend(flags);
        let mut preview = args.clone();
        if !preview.contains(&"json") {
            preview.extend(["-o", "json"]);
        }
        preview.push("--dry-run");
        let params = json!(["tank", action]);
        super::assert_write_preview(&listener, "pool", &preview, METHOD, &params)
            .await
            .unwrap();
        assert_eq!(fake.received(), [] as [Received; 0]);
        let result = run_tls_command(&listener, "pool", &args, "", |_| {})
            .await
            .unwrap();
        assert!(result.success(), "{result:?}");
        assert_eq!(result.stdout, expected.as_bytes());
        assert!(
            result
                .stderr
                .starts_with(b"job 854 started: pool.scrub.scrub\n")
        );
        assert!(fake.received().iter().any(
            |r| matches!(r, Received::Text(v) if v["method"] == METHOD && v["params"] == params)
        ));
    }
}

#[tokio::test]
async fn missing_job_exits_one_and_reports_the_numeric_id() {
    let fake = Fake::default();
    fake.answer("core.get_jobs", json!([]));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let output = run_tls_command(
        &listener,
        "job",
        &["show", "4106", "-o", "json"],
        "",
        |_| {},
    )
    .await
    .unwrap();
    assert_text_failure(&output, 1, "job 4106 not found").unwrap();
    super::assert_normal_close(&fake);
}

#[tokio::test]
async fn job_follow_deadline_includes_a_stalled_lookup() {
    for login_delay in [Duration::ZERO, Duration::from_millis(1500)] {
        let fake = subscription_peer();
        fake.delay_login_reply(login_delay);
        fake.stall("core.get_jobs");
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let start = Instant::now();
        let output = run_tls_command(
            &listener,
            "job",
            &["follow", "124", "--wait-timeout", "1", "-o", "json"],
            "",
            |spec| {
                spec.args(&["--call-timeout", "15"]);
            },
        )
        .await
        .unwrap();
        let exited_at = Instant::now();
        assert_text_failure(
            &output,
            4,
            "The wait deadline passed before TrueNAS answered about job 124.",
        )
        .unwrap();
        let (_, lookup_at) = fake
            .received_at()
            .into_iter()
            .find(|(frame, _)| {
                matches!(frame, Received::Text(request) if request["method"] == "core.get_jobs")
            })
            .unwrap_or_else(|| panic!("no job lookup with login delay {login_delay:?}"));
        let elapsed = exited_at.duration_since(lookup_at);
        assert!(
            (Duration::from_millis(800)..Duration::from_millis(1600)).contains(&elapsed),
            "{elapsed:?} from lookup receipt to exit with login delay {login_delay:?}"
        );
        assert!(exited_at.duration_since(start) >= Duration::from_secs(1));
        assert_no_abort(&fake);
    }
}

#[tokio::test]
async fn scrub_wait_flags_conflict_and_expiry_leaves_the_job_running() {
    let fake = subscription_peer();
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25).unwrap();
    truenas_fake::jobs::accept(&fake, vec![frames[0].clone()]).unwrap();
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let args = ["scrub", "tank", "--wait-timeout", "0"];
    let json_args = [args.as_slice(), &["-o", "json", "-q"]].concat();
    let mut conflict = json_args.clone();
    conflict.push("--no-wait");
    let invalid = run_tls_command(&listener, "pool", &conflict, "", |_| {})
        .await
        .unwrap();
    assert_eq!(invalid.code, 2);
    assert_eq!(fake.received(), [] as [Received; 0]);
    let expired = run_tls_command(&listener, "pool", &json_args, "", |_| {})
        .await
        .unwrap();
    assert_text_failure(
        &expired,
        4,
        "Job 854 is still running. The wait deadline passed.",
    )
    .unwrap();
    truenas_fake::jobs::accept(&fake, frames.into_iter().take(1).collect()).unwrap();
    let text_listener = fake.listen(Leaf::Loopback).await.unwrap();
    let text = run_tls_command(&text_listener, "pool", &args, "", |_| {})
        .await
        .unwrap();
    assert_eq!(text.code, 4);
    let stderr = String::from_utf8(text.stderr).unwrap();
    let hint_line = "  hint: Only a full-admin key can follow this job in a later run. Use truenas job follow 854.";
    assert!(stderr.lines().any(|line| line == hint_line), "{stderr}");
    assert_no_abort(&fake);
}

#[tokio::test]
async fn pool_scrub_wait_timeout_uses_the_supplied_bound() -> anyhow::Result<()> {
    assert_scrub_wait_timeout("1", 800..1600).await
}

#[tokio::test]
async fn pool_scrub_wait_timeout_uses_the_supplied_bound_at_three_seconds() -> anyhow::Result<()> {
    assert_scrub_wait_timeout("3", 2800..3600).await
}

async fn assert_scrub_wait_timeout(
    seconds: &str,
    window_ms: std::ops::Range<u64>,
) -> anyhow::Result<()> {
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25)?;
    let fake = subscription_peer();
    truenas_fake::jobs::accept(&fake, frames.into_iter().take(1).collect())?;
    let listener = fake.listen(Leaf::Loopback).await?;
    let output = run_tls_command(
        &listener,
        "pool",
        &[
            "scrub",
            "tank",
            "--wait-timeout",
            seconds,
            "-o",
            "json",
            "-q",
        ],
        "",
        |_| {},
    )
    .await?;
    let exited_at = Instant::now();
    assert_text_failure(
        &output,
        4,
        "Job 854 is still running. The wait deadline passed.",
    )?;
    let (_, scrub_at) = fake
        .received_at()
        .into_iter()
        .find(|(frame, _)| matches!(frame, Received::Text(request) if request["method"] == METHOD))
        .ok_or_else(|| anyhow::anyhow!("no scrub request with --wait-timeout {seconds}"))?;
    let elapsed = exited_at.duration_since(scrub_at);
    let window = Duration::from_millis(window_ms.start)..Duration::from_millis(window_ms.end);
    assert!(
        window.contains(&elapsed),
        "--wait-timeout {seconds} took {elapsed:?} from scrub receipt to exit, expected {window:?}"
    );
    assert_no_abort(&fake);
    Ok(())
}

#[tokio::test]
async fn job_start_waits_for_result_or_prints_only_the_id_on_request() {
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25).unwrap();
    for no_wait in [false, true] {
        let fake = subscription_peer();
        fake.answer(METHOD, json!(854));
        if !no_wait {
            fake.before_reply(METHOD, frames.clone());
        }
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec![METHOD, r#"["tank","START"]"#, "--job", "-o", "json"];
        if no_wait {
            args.push("--no-wait");
        }
        let output = run_tls_command(&listener, "call", &args, "", |_| {})
            .await
            .unwrap();
        assert!(output.success(), "{output:?}");
        assert_eq!(
            output.stdout,
            if no_wait {
                b"854\n".as_slice()
            } else {
                b"null\n".as_slice()
            }
        );
        assert_eq!(
            output.stderr,
            b"job 854 started: pool.scrub.scrub\nOnly a full-admin key can follow this job in a later run. Use truenas job follow 854.\n"
        );
        assert_no_abort(&fake);
    }
}

#[tokio::test]
async fn failed_first_lookup_prints_the_accepted_id_and_follow_hint() {
    let fake = subscription_peer();
    fake.answer(METHOD, json!(854));
    for (noun, args) in [
        ("call", vec![METHOD, r#"["tank","START"]"#, "--job"]),
        ("pool", vec!["scrub", "tank"]),
    ] {
        for json_output in [false, true] {
            let listener = fake.listen(Leaf::Loopback).await.unwrap();
            let mut flags = args.clone();
            if json_output {
                flags.extend(["-o", "json"]);
            }
            let output = run_tls_command(&listener, noun, &flags, "", |_| {})
                .await
                .unwrap();
            let message = "job 854 was started and is still running";
            let hint = "Only a full-admin key can follow this job in a later run. Use truenas job follow 854.";
            let stderr = assert_text_failure(&output, 1, message).unwrap();
            assert!(
                stderr.lines().any(|line| line == format!("  hint: {hint}")),
                "{stderr}"
            );
        }
    }
}

fn assert_no_abort(fake: &Fake) {
    assert!(!fake.received().iter().any(
        |frame| matches!(frame, Received::Text(request) if request["method"] == "core.job_abort")
    ));
}

#[tokio::test]
async fn job_deadline_leaves_the_job_running_for_both_commands() {
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25).unwrap();
    for (noun, mut args) in [
        ("job", vec!["follow", "854"]),
        ("call", vec![METHOD, r#"["tank","START"]"#, "--job"]),
    ] {
        let fake = subscription_peer();
        fake.answer("core.get_jobs", json!([frames[2]["params"]["fields"]]));
        fake.answer(METHOD, json!(854));
        args.extend(["--wait-timeout", "1", "-o", "json", "-q"]);
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let output = run_tls_command(&listener, noun, &args, "", |_| {})
            .await
            .unwrap();
        let stderr = assert_text_failure(
            &output,
            4,
            "Job 854 is still running. The wait deadline passed.",
        )
        .unwrap();
        let hint =
            "Only a full-admin key can follow this job in a later run. Use truenas job follow 854.";
        assert!(stderr.contains(hint), "{stderr}");
        assert_no_abort(&fake);
    }
}

#[tokio::test]
async fn ended_job_feed_names_the_follow_command() {
    for json_output in [false, true] {
        let fake = subscription_peer();
        fake.before_reply(
            "core.get_jobs",
            vec![json!({"jsonrpc":"2.0","method":"notify_unsubscribed","params":{"collection":"core.get_jobs","error":null}})],
        );
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let mut args = vec!["follow", "124"];
        if json_output {
            args.extend(["-o", "json"]);
        }
        let output = run_tls_command(&listener, "job", &args, "", |_| {})
            .await
            .unwrap();
        let hint =
            "Only a full-admin key can follow this job in a later run. Use truenas job follow 124.";
        let stderr = assert_text_failure(&output, 1, "ended the subscription").unwrap();
        assert!(stderr.contains(hint), "{stderr}");
        assert_no_abort(&fake);
    }
}

#[tokio::test]
async fn in_process_ansi_terminal_draws_progress_unless_quiet_or_non_ansi() -> anyhow::Result<()> {
    let frames: Vec<Value> = serde_json::from_str(SCRUB_25)?;
    for (ansi, extra, expect_progress) in [
        (true, &[][..], true),
        (false, &[][..], false),
        (true, &["-q"][..], false),
    ] {
        let fake = subscription_peer();
        truenas_fake::jobs::accept(&fake, frames.clone())?;
        let listener = fake.listen(Leaf::Loopback).await?;
        let output = run_tls_command(
            &listener,
            "pool",
            &["scrub", "tank", "-o", "json"],
            "",
            |spec| {
                spec.args(extra);
                spec.terminal(MemoryTerminal::new().with_ansi(ansi));
            },
        )
        .await?;
        anyhow::ensure!(output.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr)?;
        anyhow::ensure!(
            stderr.contains("\r\x1b[2K") == expect_progress,
            "ansi {ansi}, extra {extra:?}, expect_progress {expect_progress}, stderr {stderr:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn job_reads_print_progress_times_and_results_as_sent() {
    let mut record = truenas_fake::jobs::job_with_sensitive_result(super::KEY).unwrap();
    record["result"]["password"] = json!("hunter2");
    record["result"]["url"] = json!("https://u:pw@nas");
    record["result"]["Authorization"] = json!("Bearer abc");
    let expected = json!({
        "id":854, "method":"pool.scrub.scrub", "state":"RUNNING", "percent":76,
        "description":"[recorded text]", "time_started":"2026-11-24T01:16:52Z",
        "time_finished":null, "abortable":false, "error":null,
        "result":record["result"]
    });
    for (verb, json_mode) in [
        ("list", true),
        ("show", true),
        ("list", false),
        ("show", false),
    ] {
        let (mut args, expected_params) = if verb == "show" {
            (vec![verb, "854"], json!([[["id", "=", 854]]]))
        } else {
            (
                vec![
                    verb,
                    "--filter",
                    "percent>42",
                    "--sort",
                    "-time_started",
                    "--limit",
                    "5",
                ],
                json!([[["progress.percent","!=",null],["progress.percent",">",42]],{"limit":6,"offset":0,"order_by":["-time_started"],"select":truenas_core::Job::SELECT}]),
            )
        };
        if json_mode {
            args.extend(["-o", "json"]);
        }
        let (stdout, stderr, params) =
            super::typed_read("job", "core.get_jobs", json!([record]), &args)
                .await
                .unwrap();
        assert_eq!(params, expected_params);
        assert_eq!(stderr, "");
        if json_mode {
            let value: Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(
                value,
                if verb == "show" {
                    expected.clone()
                } else {
                    json!({"items":[expected],"more":false})
                }
            );
        } else {
            let mut lines = stdout.lines();
            let headers = lines.next().unwrap();
            let row = lines.next().unwrap();
            assert_job_table(headers, row, verb == "show", &record["result"].to_string());
            assert!(lines.next().is_none());
        }
    }
}

fn assert_job_table(headers: &str, row: &str, show: bool, result: &str) {
    let mut columns = vec![
        ("ID", "854"),
        ("METHOD", "pool.scrub.scrub"),
        ("STATE", "RUNNING"),
        ("PERCENT", "76"),
        ("DESCRIPTION", "[recorded text]"),
        ("TIME_STARTED", "2026-11-24T01:16Z"),
    ];
    if show {
        columns.extend([
            ("TIME_FINISHED", "-"),
            ("ABORTABLE", "false"),
            ("ERROR", "-"),
            ("RESULT", result),
        ]);
    }
    let headers: Vec<_> = headers.split_whitespace().collect();
    let cells: Vec<_> = row
        .split("  ")
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect();
    let (expected_headers, expected_cells): (Vec<_>, Vec<_>) = columns.into_iter().unzip();
    assert_eq!(headers, expected_headers);
    assert_eq!(cells, expected_cells);
}

#[tokio::test]
async fn job_abort_checks_confirmation_and_reports_a_request() {
    let id = "854";
    for (args, status) in [
        (vec!["abort", id, "-o", "json"], 2),
        (vec!["abort", id, "--yes"], 0),
        (vec!["abort", id, "--yes", "-o", "json"], 0),
    ] {
        let fake = Fake::default();
        fake.answer(
            "core.job_abort",
            truenas_fake::recorded::result("25.10.8", "core.job_abort").unwrap(),
        );
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let output = run_tls_command(&listener, "job", &args, "", |_| {})
            .await
            .unwrap();
        assert_eq!(output.code, status);
        if status != 0 {
            assert_text_failure(&output, status, "requires confirmation").unwrap();
            assert_eq!(fake.received(), [] as [Received; 0]);
        } else {
            assert_eq!(
                super::assert_one_write(&fake.received(), "core.job_abort", &json!([854])),
                [] as [&Value; 0]
            );
            if args.contains(&"json") {
                assert_eq!(
                    serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                    json!({"id":854,"abort_requested":true})
                );
            } else {
                assert_eq!(
                    output.stdout,
                    b"Asked TrueNAS to abort job 854. That does not mean the work stopped\n"
                );
            }
        }
    }
}

#[tokio::test]
async fn follow_missing_job_reports_plain_text_error() -> anyhow::Result<()> {
    let fake = subscription_peer();
    fake.answer("core.get_jobs", json!([]));
    let listener = fake.listen(Leaf::Loopback).await?;
    let out = run_tls_command(&listener, "job", &["follow", "4106"], "", |_| {}).await?;
    assert_text_failure(&out, 1, "job 4106 not found")?;
    Ok(())
}

#[tokio::test]
async fn failed_job_show_waits_to_report_until_close_reply() -> anyhow::Result<()> {
    let fake = Fake::default();
    fake.answer("core.get_jobs", json!([]));
    let (release, gate) = tokio::sync::oneshot::channel();
    fake.delay_close_reply(gate);
    let listener = fake.listen(Leaf::Loopback).await?;
    let terminal = MemoryTerminal::new();
    let run = run_tls_command(&listener, "job", &["show", "4106"], "", |spec| {
        spec.terminal(terminal.clone());
    });
    tokio::pin!(run);
    let wait_close = async {
        while !matches!(fake.received().last(), Some(Received::Close(_))) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        received = tokio::time::timeout(Duration::from_secs(3), wait_close) => received?,
        output = &mut run => anyhow::bail!("command finished before close frame: {output:?}"),
    }
    super::assert_normal_close(&fake);
    anyhow::ensure!(
        tokio::time::timeout(Duration::from_millis(100), &mut run)
            .await
            .is_err(),
        "command finished before close reply"
    );
    anyhow::ensure!(
        terminal.stderr().is_empty(),
        "stderr produced output before the close reply: {:?}",
        String::from_utf8_lossy(&terminal.stderr())
    );
    release
        .send(())
        .map_err(|()| anyhow::anyhow!("close gate dropped"))?;
    let output = tokio::time::timeout(Duration::from_secs(1), &mut run).await??;
    anyhow::ensure!(output.code == 1);
    anyhow::ensure!(String::from_utf8(output.stderr)? == "truenas: job 4106 not found\n");
    Ok(())
}
