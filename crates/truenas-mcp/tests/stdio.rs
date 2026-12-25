//! Exercise the binary through the pipes used by real MCP clients.

#![cfg(test)]

use std::assert_matches;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use truenas_fake::{Fake, Leaf, Received};

async fn exchange(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    request: Value,
) -> Value {
    send(stdin, &request).await;
    receive(stdout).await
}

async fn send(stdin: &mut ChildStdin, request: &Value) {
    stdin
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
}

async fn receive(stdout: &mut BufReader<ChildStdout>) -> Value {
    let mut line = String::new();
    stdout.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

fn result_text(response: &Value) -> &str {
    response["result"]["content"][0]["text"].as_str().unwrap()
}

fn result_json(response: &Value) -> Value {
    serde_json::from_str(result_text(response)).unwrap()
}

#[tokio::test]
async fn stdio_protocol_exchange_and_eof_exit() {
    // Close the socket so a connect is refused at once: macOS times a connect
    // to a bound, non-listening port out instead.
    let closed = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap();
    exercise_stdio(&format!("https://{closed}"), None).await;
}

#[tokio::test]
async fn whoami_caps_tungstenite_trace_during_login() {
    let listener = Fake::default().listen(Leaf::Loopback).await.unwrap();
    exercise_stdio(&listener.base_url, Some(&listener.ca_pem)).await;
}

#[tokio::test]
async fn logs_leave_out_arguments_results_and_what_the_client_sends_back() {
    let fake = Fake::default();
    let method = "api_key.create";
    fake.answer(method, json!({"id":9,"key":"secret-in-result"}));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let (_dir, child, mut stdin, mut stdout) =
            launch(&listener.base_url, Some(&listener.ca_pem), false, |_| {});
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"truenas_call",
            "arguments":{"method":method,"params":[{"name":"secret-in-arguments"}]},
            "_meta":modern_meta(&json!({}))
        }});
        let reply = exchange(&mut stdin, &mut stdout, request).await;
        assert_eq!(result_json(&reply)["result"]["key"], "secret-in-result");
        // A client that cannot read a reply may quote it in an error, which has no id.
        let error = json!({"jsonrpc":"2.0","error":{
            "code":-32700,"message":"secret-in-error","data":{"key":"secret-in-error-data"}
        }});
        let malformed = r#"{"jsonrpc":"2.0","id":2,"params":"secret-in-malformed-line""#;
        stdin
            .write_all(format!("{error}\n{malformed}\n").as_bytes())
            .await
            .unwrap();
        drop(stdin);
        let stderr = finish_stdio(child, stdout).await;
        assert!(stderr.contains("received request"), "{stderr}");
        assert!(!stderr.contains("secret-in-"), "{stderr}");
    })
    .await
    .expect("stdio exchange and EOF shutdown must finish within the deadline");
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_loose_config_warning_goes_to_stderr_only() {
    use std::os::unix::fs::PermissionsExt;

    tokio::time::timeout(Duration::from_secs(10), async {
        let (directory, child, mut stdin, mut stdout) =
            launch("https://nas.example", None, true, |config| {
                std::fs::set_permissions(config, std::fs::Permissions::from_mode(0o644)).unwrap();
            });
        initialize_and_list(&mut stdin, &mut stdout, "2025-11-25", &json!({}), true).await;
        drop(stdin);
        let stderr = finish_stdio(child, stdout).await;
        assert_eq!(
            stderr
                .lines()
                .filter(|line| line.starts_with("truenas-mcp: warning:"))
                .collect::<Vec<_>>(),
            [format!(
                "truenas-mcp: warning: config file {} has group or other permissions (mode 0644); chmod 600 it",
                directory.path().join("config.toml").display()
            )]
        );
    })
    .await
    .expect("stdio exchange and EOF shutdown must finish within the deadline");
}

fn launch(
    base_url: &str,
    ca: Option<&[u8]>,
    read_only: bool,
    configure: impl FnOnce(&std::path::Path),
) -> (tempfile::TempDir, Child, ChildStdin, BufReader<ChildStdout>) {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.toml");
    std::fs::write(&config, "").unwrap();
    configure(&config);
    let mut command = Command::new(assert_cmd::cargo::cargo_bin("truenas-mcp"));
    command
        .env_clear()
        // Windows cannot open a socket without this one.
        .envs(std::env::vars_os().filter(|(name, _)| name.eq_ignore_ascii_case("SystemRoot")))
        .env("TRUENAS_BASE_URL", base_url)
        .env("TRUENAS_USERNAME", "offline")
        .env("TRUENAS_API_KEY", "stdio-test-key")
        .env(
            "RUST_LOG",
            "truenas_mcp=info,rmcp=trace,tungstenite=trace,tungstenite::protocol::frame=trace",
        );
    if let Some(pem) = ca {
        let path = directory.path().join("ca.pem");
        std::fs::write(&path, pem).unwrap();
        command.arg("--tls-ca-file").arg(path);
    }
    if read_only {
        command.arg("--read-only");
    }
    let mut child = command
        .arg("--config")
        .arg(config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (directory, child, stdin, stdout)
}

async fn exercise_stdio(base_url: &str, ca: Option<&[u8]>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (_dir, child, mut stdin, mut stdout) = launch(base_url, ca, true, |_| {});
        initialize_and_list(&mut stdin, &mut stdout, "2025-11-25", &json!({}), true).await;
        check_calls(&mut stdin, &mut stdout, ca.is_some()).await;
        drop(stdin);
        let stderr = finish_stdio(child, stdout).await;
        assert!(stderr.contains("truenas-mcp starting"));
        assert!(
            !stderr
                .lines()
                .any(|line| line.contains("TRACE") && line.contains("tungstenite")),
            "{stderr}"
        );
    })
    .await
    .expect("stdio exchange and EOF shutdown must finish within the deadline");
}

async fn finish_stdio(child: Child, mut stdout: BufReader<ChildStdout>) -> String {
    let mut remaining = String::new();
    stdout.read_to_string(&mut remaining).await.unwrap();
    assert!(remaining.is_empty(), "unexpected stdout: {remaining}");
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stderr).unwrap()
}

async fn initialize_and_list(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    revision: &str,
    capabilities: &Value,
    read_only: bool,
) {
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": revision, "capabilities": capabilities,
            "clientInfo": {"name": "stdio-test", "version": "0"}
        }
    });
    let initialize_response = exchange(stdin, stdout, initialize).await;
    assert_eq!(initialize_response["id"], 1);
    assert_eq!(initialize_response["result"]["protocolVersion"], revision);
    assert!(initialize_response["result"]["capabilities"]["tools"].is_object());
    assert!(
        initialize_response["result"]["serverInfo"]["description"]
            .as_str()
            .unwrap()
            .contains("Unofficial")
    );

    let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    send(stdin, &initialized).await;
    let list_response = exchange(stdin, stdout, list).await;
    assert_eq!(list_response["id"], 2);
    let tools = list_response["result"]["tools"].as_array().unwrap();
    let mut expected = vec![
        "truenas_call",
        "truenas_describe_method",
        "truenas_follow_job",
        "truenas_get_job",
        "truenas_get_system_info",
        "truenas_get_update_status",
        "truenas_list_alerts",
        "truenas_list_apps",
        "truenas_list_datasets",
        "truenas_list_disks",
        "truenas_list_jobs",
        "truenas_list_nfs_shares",
        "truenas_list_pools",
        "truenas_list_services",
        "truenas_list_smb_shares",
        "truenas_list_snapshots",
        "truenas_whoami",
    ];
    if !read_only {
        expected.extend([
            "truenas_abort_job",
            "truenas_create_dataset",
            "truenas_create_nfs_share",
            "truenas_create_smb_share",
            "truenas_create_snapshot",
            "truenas_delete_dataset",
            "truenas_delete_nfs_share",
            "truenas_delete_smb_share",
            "truenas_delete_snapshot",
            "truenas_restart_service",
            "truenas_rollback_snapshot",
            "truenas_scrub_pool",
            "truenas_start_service",
            "truenas_stop_service",
            "truenas_update_dataset",
            "truenas_update_nfs_share",
            "truenas_update_service",
            "truenas_update_smb_share",
        ]);
        expected.sort_unstable();
    }
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        expected
    );
}

async fn check_calls(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>, reachable: bool) {
    let response = exchange(
        stdin,
        stdout,
        json!({
            "jsonrpc":"2.0", "id":3, "method":"tools/call", "params":{"name":"truenas_whoami"}
        }),
    )
    .await;
    let result = &response["result"];
    assert_eq!(result["isError"], !reachable, "{response}");
    if reachable {
        assert_eq!(result_json(&response)["username"], "rs-admin");
    } else {
        assert!(result_text(&response).starts_with("cannot_connect:"));
    }
    for (params, code) in [
        (json!({"name":"no_such_tool"}), -32602),
        (json!({"name":"truenas_whoami", "arguments":[]}), -32602),
    ] {
        let reply = exchange(
            stdin,
            stdout,
            json!({
                "jsonrpc":"2.0", "id":4, "method":"tools/call", "params":params
            }),
        )
        .await;
        assert_eq!(reply["error"]["code"], code, "{reply}");
        assert!(reply.get("result").is_none());
    }
    let malformed = exchange(stdin, stdout, json!({"jsonrpc":"2.0"})).await;
    assert_eq!(malformed["error"]["code"], -32600);
}

#[tokio::test]
async fn stdio_confirmation_on_each_protocol_revision() {
    for revision in [
        "2024-11-05",
        "2025-03-26",
        "2025-06-18",
        "2025-11-25",
        "2026-07-28",
    ] {
        for form in [false, true] {
            tokio::time::timeout(Duration::from_secs(10), confirm_over_stdio(revision, form))
                .await
                .expect("confirmation exchange timed out");
        }
    }
}

/// The request metadata that replaces `initialize` from revision 2026-07-28.
fn modern_meta(capabilities: &Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name":"stdio-test","version":"0"},
        "io.modelcontextprotocol/clientCapabilities": capabilities
    })
}

async fn confirm_over_stdio(revision: &str, form: bool) {
    let fake = Fake::default();
    let method = "core.job_abort";
    fake.answer(method, Value::Null);
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let (_dir, mut child, mut stdin, mut stdout) =
        launch(&listener.base_url, Some(&listener.ca_pem), false, |_| {});
    let capabilities = if form {
        json!({"elicitation":{"form":{}}})
    } else {
        json!({})
    };
    let args = json!({"method":method,"params":[7]});
    let mut request = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"truenas_call","arguments":args}});
    let modern = revision == "2026-07-28";
    if modern {
        request["params"]["_meta"] = modern_meta(&capabilities);
    } else {
        initialize_and_list(&mut stdin, &mut stdout, revision, &capabilities, false).await;
    }
    let first = exchange(&mut stdin, &mut stdout, request.clone()).await;
    if form {
        assert_eq!(fake.received(), [] as [Received; 0]);
        request["id"] = json!(4);
        let preview = json!({"method":method,"params":[7],"class":"destructive","at_stake":[]});
        answer_form(&mut request, &first, modern, &preview);
        let done = exchange(&mut stdin, &mut stdout, request).await;
        assert_completed(&fake, &done, if modern { 4 } else { 3 }, &args);
    } else {
        // Under default confirm_destructive = "auto", a client without form
        // elicitation executes directly.
        assert_completed(&fake, &first, 3, &args);
    }
    drop(stdin);
    assert!(child.wait().await.unwrap().success());
}

fn answer_form(request: &mut Value, first: &Value, modern: bool, preview: &Value) {
    let accept = json!({"action":"accept","content":{"confirm":true}});
    let question = if modern {
        let result = &first["result"];
        assert_eq!(result["resultType"], "input_required", "{first}");
        request["params"]["requestState"] = json!(result["requestState"].as_str().unwrap());
        request["params"]["inputResponses"] = json!({"confirm":accept});
        &result["inputRequests"]["confirm"]
    } else {
        *request = json!({"jsonrpc":"2.0","id":first["id"],"result":accept});
        first
    };
    assert_eq!(question["method"], "elicitation/create");
    let message = question["params"]["message"].as_str().unwrap();
    let (_, shown) = message.split_once('\n').unwrap();
    assert_eq!(serde_json::from_str::<Value>(shown).unwrap(), *preview);
}

fn assert_completed(fake: &Fake, done: &Value, request_id: u32, args: &Value) {
    assert_eq!(done["id"], request_id);
    assert_eq!(
        result_json(done),
        json!({"status":"done","result":null,"notes":[]}),
        "{done}"
    );
    assert_matches!(fake.received().as_slice(), [Received::Upgrade { .. }, Received::Text(login), Received::Text(sent)]
        if login["method"] == "auth.login_ex" && sent["method"] == args["method"] && sent["params"] == args["params"]);
}

fn follow_request(id: u32, token: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"truenas_follow_job","arguments":{"id":854,"wait_secs":30},
        "_meta":{"progressToken":token}}})
}

fn check_progress(note: &Value, token: &str, percent: f64, message: &str) {
    assert_eq!(note["method"], "notifications/progress", "{note}");
    assert_eq!(note["params"]["progressToken"], token);
    assert_eq!(note["params"]["progress"].as_f64(), Some(percent));
    assert_eq!(note["params"]["total"].as_f64(), Some(100.0));
    assert_eq!(note["params"]["message"], message);
}

#[tokio::test]
async fn stdio_follow_reports_increasing_progress_and_cancels_without_aborting() {
    tokio::time::timeout(Duration::from_secs(10), job_exchange())
        .await
        .unwrap();
}

async fn job_exchange() {
    let frames: Vec<Value> = serde_json::from_str(truenas_fake::jobs::SCRUB_25).unwrap();
    let fake = Fake::default();
    fake.answer(
        "core.subscribe",
        json!("7fff6516-cf2e-4010-a97a-8425b38365b7"),
    );
    fake.answer("core.get_jobs", json!([frames[2]["params"]["fields"]]));
    fake.answer("core.ping", json!("pong"));
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let (_directory, child, mut stdin, mut stdout) =
        launch(&listener.base_url, Some(&listener.ca_pem), true, |_| {});
    initialize_and_list(&mut stdin, &mut stdout, "2025-11-25", &json!({}), true).await;
    let initial = exchange(&mut stdin, &mut stdout, follow_request(7, "stop")).await;
    check_progress(&initial, "stop", 76.0, "[recorded text]");
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}),
    )
    .await;

    let note = exchange(&mut stdin, &mut stdout, follow_request(8, "finish")).await;
    check_progress(&note, "finish", 76.0, "[recorded text]");
    finish_with_progress(&fake, &frames, &mut stdin, &mut stdout).await;
    drop(stdin);
    let mut tail = String::new();
    stdout.read_to_string(&mut tail).await.unwrap();
    assert!(tail.is_empty(), "{tail}");
    assert!(child.wait_with_output().await.unwrap().status.success());
    assert!(
        !fake.received().iter().any(
            |frame| matches!(frame, Received::Text(call) if call["method"] == "core.job_abort")
        )
    );
}

async fn finish_with_progress(
    fake: &Fake,
    frames: &[Value],
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
) {
    let ping = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"truenas_call","arguments":{"method":"core.ping"}}});
    for percent in [json!(76), json!(20), Value::Null] {
        let mut frame = frames[2].clone();
        frame["params"]["fields"]["progress"]["percent"] = percent;
        fake.before_reply("core.ping", vec![frame]);
        let reply = exchange(stdin, stdout, ping.clone()).await;
        assert_eq!(result_json(&reply)["result"], "pong", "{reply}");
    }

    fake.before_reply("core.ping", vec![frames[4].clone()]);
    send(stdin, &ping).await;
    let mut messages = Vec::new();
    for _ in 0..3 {
        messages.push(receive(stdout).await);
    }
    let note = messages
        .iter()
        .find(|message| message["method"] == "notifications/progress")
        .unwrap();
    check_progress(note, "finish", 100.0, "[recorded text]");
    let done = messages.iter().find(|message| message["id"] == 8).unwrap();
    assert_eq!(
        result_json(done),
        json!({"id":854,"state":"SUCCESS","percent":100,"description":"[recorded text]","result":null})
    );
    assert!(messages.iter().any(|reply| reply["id"] == 9));
}
