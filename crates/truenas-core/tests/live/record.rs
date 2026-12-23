//! Capture policy for recorded results, applied before any bytes reach disk.

use std::{io::Write as _, path::Path};

use serde_json::Value;
use truenas_core::{ExposeSecret as _, SecretString};

use super::{RecordingProxy, Suite, TestResult, require};

const PROSE: &str = "[recorded text]";
const LOGIN_ID: &str = "00000000-0000-4000-8000-000000000001";

impl Suite {
    /// Capture the selected and unselected list in the same VM test.
    /// `unselected` repeats the query's filters and options without `select`.
    pub(super) async fn list<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        query: truenas_core::query::Query<T>,
        unselected: impl serde::Serialize,
    ) -> TestResult<Vec<T>> {
        let selected = self.typed(query.all()).await?;
        if self.proxy.is_some() {
            let raw = self.admin.call(method, unselected).send().await?;
            write_recording(
                &self.fixture_directory(),
                method,
                ".unselected",
                &raw,
                [&self.admin_key, &self.read_only_key],
            )?;
        }
        Ok(selected)
    }

    fn fixture_directory(&self) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../truenas-fake/fixtures")
            .join(self.target.release())
    }

    /// Observe only this typed operation through the recording proxy.
    pub(super) async fn typed<T>(
        &self,
        operation: impl Future<Output = truenas_core::Result<T>>,
    ) -> TestResult<T> {
        let Some(proxy) = &self.proxy else {
            return Ok(operation.await?);
        };
        record_typed(
            proxy,
            operation,
            &self.fixture_directory(),
            [&self.admin_key, &self.read_only_key],
        )
        .await
    }
}

async fn record_typed<T>(
    proxy: &RecordingProxy,
    operation: impl Future<Output = truenas_core::Result<T>>,
    directory: &Path,
    keys: [&SecretString; 2],
) -> TestResult<T> {
    let (result, replies) = proxy.capture(operation).await?;
    let result = result?;
    let (method, raw, suffix) = match replies.as_slice() {
        [(method, raw)] => (method, raw, ""),
        [(target, row), (count, _)]
            if target == "pool.dataset.query" && count == "pool.snapshot.query" =>
        {
            (target, row, ".delete-preview")
        }
        _ => return Err("unexpected sequence of typed method results to record".into()),
    };
    if method == "pool.scrub.scrub" {
        let frames = raw.as_array().ok_or("expected scrub job frames")?;
        require(
            frames.first().and_then(|f| f.pointer("/params/msg"))
                == Some(&serde_json::json!("added"))
                && frames
                    .last()
                    .and_then(|f| f.pointer("/params/fields/state"))
                    == Some(&serde_json::json!("SUCCESS")),
            "expected scrub frames from the added event through SUCCESS",
        )?;
    }
    if matches!(method.as_str(), "alert.list" | "app.query") {
        require(
            raw.as_array().is_some_and(|rows| !rows.is_empty()),
            "revert to `alerts-and-apps` first",
        )?;
    }
    write_recording(directory, method, suffix, raw, keys)?;
    Ok(result)
}

fn write_recording(
    directory: &Path,
    method: &str,
    suffix: &str,
    raw: &Value,
    keys: [&SecretString; 2],
) -> TestResult {
    let safe = recording(method, raw, keys)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(&mut file, &safe)?;
    writeln!(file)?;
    file.persist(directory.join(format!("{method}{suffix}.json")))?;
    Ok(())
}

fn recording(method: &str, raw: &Value, keys: [&SecretString; 2]) -> TestResult<Value> {
    require(
        method
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')),
        "invalid recorded method name",
    )?;
    let mut value = raw.clone();
    scrub(method, &mut value, &[]);
    let mut document = serde_json::to_string(&value)?;
    for key in keys {
        let quoted = serde_json::to_string(key.expose_secret())?;
        let raw_in_json = quoted
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .ok_or("expected a JSON string")?;
        require(!raw_in_json.is_empty(), "empty recording key")?;
        document = document.replace(raw_in_json, "********");
    }
    // VM keys are a numeric id, a dash and 64 alphanumeric characters. Scan
    // the entire document (including object keys) before opening the file.
    require(!document.as_bytes().windows(66).any(|window| matches!(window,
        [digit, b'-', token @ ..] if digit.is_ascii_digit() && token.iter().all(u8::is_ascii_alphanumeric))),
        "recording contains an API key")?;
    let safe: Value = serde_json::from_str(&document)?;
    check_recording(&safe, keys)?;
    Ok(safe)
}

fn check_recording(value: &Value, keys: [&SecretString; 2]) -> TestResult {
    let mut forbidden = Vec::new();
    for key in keys {
        let raw = key.expose_secret();
        let escaped = serde_json::to_string(raw)?;
        forbidden.push(raw.to_owned());
        forbidden.push(
            escaped
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or("expected a JSON string")?
                .to_owned(),
        );
    }
    scan(value, &forbidden, keys)
}

// Credential field names seen in API responses. api_key can also be a
// public metadata object in a job, or a string already scrubbed by path.
const CREDENTIAL_FIELDS: &[&str] = &[
    "password",
    "password_confirmation",
    "private_key",
    "access_token",
    "refresh_token",
];

fn scan(value: &Value, forbidden: &[String], keys: [&SecretString; 2]) -> TestResult {
    let check_text = |text: &str| {
        let encoded_key = url::form_urlencoded::parse(text.as_bytes()).any(|(name, field)| {
            keys.iter().any(|key| {
                name.contains(key.expose_secret()) || field.contains(key.expose_secret())
            })
        });
        require(
            !text.contains("PRIVATE KEY-----")
                && !forbidden.iter().any(|key| text.contains(key))
                && !encoded_key,
            "credential in recorded text",
        )
    };
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                check_text(key)?;
                require(
                    !CREDENTIAL_FIELDS
                        .iter()
                        .any(|name| key.eq_ignore_ascii_case(name)),
                    "credential in a recorded field",
                )?;
                scan(child, forbidden, keys)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                scan(item, forbidden, keys)?;
            }
        }
        Value::String(text) => check_text(text)?,
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
    Ok(())
}

// Array indices do not affect field policy. Document paths distinguish
// e.g. an app's own name from prose in its catalogue metadata.
fn scrub(method: &str, value: &mut Value, path: &[&str]) {
    match value {
        Value::Array(items) => {
            for item in items {
                scrub(method, item, path);
            }
        }
        Value::Object(object) => {
            for (key, child) in object {
                let mut next = path.to_vec();
                next.push(key);
                scrub(method, child, &next);
            }
        }
        Value::String(string) => {
            if let Some(replacement) = replacement(method, path) {
                *string = replacement.into();
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The placeholder for a value that must not be stored: a login identifier, a key, or
/// prose a `TrueNAS` system wrote. Only structure from `TrueNAS` enters the repository.
fn replacement(method: &str, path: &[&str]) -> Option<&'static str> {
    match (method, path) {
        ("auth.login_ex" | "auth.sessions", ["id"]) | (_, [.., "session_id" | "login_id"]) => {
            Some(LOGIN_ID)
        }
        ("api_key.create" | "api_key.update", ["key"]) | (_, [.., "api_key"]) => Some("********"),
        ("alert.list", ["text" | "formatted"] | ["args", .., "message"])
        | (
            "app.query",
            ["notes"]
            | [
                "metadata",
                ..,
                "description" | "title" | "name" | "user_name" | "group_name",
            ]
            | ["metadata", "maintainers", "email"],
        )
        | (
            "update.status",
            ["status", "new_version", "release_notes"]
            | ["update_download_progress", "description"],
        )
        | ("core.get_methods", [.., "description" | "cli_description"])
        | ("core.get_jobs", ["description"] | ["progress", "description"])
        | (
            _,
            [.., "fields", "description"]
            | [.., "fields", "progress", "description"]
            | [.., "reason"],
        ) => Some(PROSE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use super::*;
    use crate::proxy::{Upstream, tls_connector};
    use rustls::{
        RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject as _},
    };
    use serde_json::json;
    use truenas_core::{ApiVersion, Client, DeleteDataset, ScrubAction, Trust};
    use truenas_fake::{Fake, Leaf, Listener, Received, recorded};

    async fn start_proxy(fake: &Fake) -> (Listener, RecordingProxy, Client) {
        let listener = fake.listen(Leaf::Loopback).await.unwrap();
        let address: SocketAddr = listener
            .base_url
            .strip_prefix("https://")
            .unwrap()
            .parse()
            .unwrap();
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(&listener.ca_pem) {
            roots.add(cert.unwrap()).unwrap();
        }
        let upstream = Upstream::new(
            address,
            ServerName::IpAddress(Ipv4Addr::LOCALHOST.into()),
            tls_connector(roots).unwrap(),
        );
        let proxy = RecordingProxy::start(upstream).await.unwrap();
        let client = Client::builder(proxy.base_url(), "rs-admin", "test-key")
            .trust(Trust::CaPem(proxy.ca_pem().to_vec()))
            .connect()
            .await
            .unwrap();
        (listener, proxy, client)
    }

    fn read_json(directory: &Path, filename: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(directory.join(filename)).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn proxy_captures_single_typed_call_and_preserves_upgrade_path() {
        let fake = Fake::default();
        let expected = recorded::result("25.10.8", "system.info").unwrap();
        fake.answer("system.info", expected.clone());
        let (listener, proxy, client) = start_proxy(&fake).await;
        let directory = tempfile::tempdir().unwrap();
        let key = SecretString::from("test-key");
        let other = SecretString::from("other-key");

        let info = record_typed(
            &proxy,
            client.system().info(),
            directory.path(),
            [&key, &other],
        )
        .await
        .unwrap();
        assert_eq!(info.version, "25.10.8");
        assert_eq!(read_json(directory.path(), "system.info.json"), expected);
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);
        assert!(fake.received().iter().any(|item| matches!(
            item,
            Received::Upgrade { path, .. } if path == &format!("/api/{}", ApiVersion::PINNED)
        )));

        // Non-job numeric replies (like service.update returning a service ID) stay numeric.
        fake.answer("service.update", json!(6));
        let updated = record_typed(
            &proxy,
            client
                .services()
                .update(truenas_core::UpdateService::new("ftp", true))
                .send(),
            directory.path(),
            [&key, &other],
        )
        .await
        .unwrap();
        assert_eq!(updated, 6);
        assert_eq!(read_json(directory.path(), "service.update.json"), json!(6));

        client.close().await;
        listener.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn proxy_captures_multi_call_dataset_delete_preview() {
        let fake = Fake::default();
        let expected = recorded::result("25.10.8", "pool.dataset.query.delete-preview").unwrap();
        fake.answer("pool.dataset.query", expected.clone());
        fake.answer("pool.snapshot.query", json!(2));
        let (listener, proxy, client) = start_proxy(&fake).await;
        let directory = tempfile::tempdir().unwrap();
        let key = SecretString::from("test-key");
        let other = SecretString::from("other-key");

        let preview = record_typed(
            &proxy,
            client
                .datasets()
                .delete(DeleteDataset::new("tank/rs-test-change").recursive(true))
                .preview(),
            directory.path(),
            [&key, &other],
        )
        .await
        .unwrap();
        assert_eq!(preview.method, "pool.dataset.delete");
        assert_eq!(preview.at_stake.len(), 2);
        assert_eq!(
            read_json(directory.path(), "pool.dataset.query.delete-preview.json"),
            expected
        );
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);

        client.close().await;
        listener.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn proxy_captures_job_events_excluding_interleaved_frames_for_another_job() {
        let fake = Fake::default();
        fake.answer("core.subscribe", json!("sub-1"));
        fake.answer("core.unsubscribe", Value::Null);
        let expected = recorded::result("25.10.8", "pool.scrub.scrub").unwrap();
        let mut frames: Vec<_> = serde_json::from_value(expected.clone()).unwrap();
        let other_scrub = recorded::result("27.0.0-RC.1", "pool.scrub.scrub").unwrap();
        // Interleave both another scrub job (different ID) and another method with the same ID.
        frames.insert(1, other_scrub[0].clone());
        let mut different_method = frames[0].clone();
        different_method["params"]["fields"]["method"] = json!("core.bulk");
        frames.insert(2, different_method);
        truenas_fake::jobs::accept(&fake, frames).unwrap();

        let (listener, proxy, client) = start_proxy(&fake).await;
        let directory = tempfile::tempdir().unwrap();
        let key = SecretString::from("test-key");
        let other = SecretString::from("other-key");

        record_typed(
            &proxy,
            client.pools().scrub("tank", ScrubAction::Start).run(),
            directory.path(),
            [&key, &other],
        )
        .await
        .unwrap();
        assert_eq!(
            read_json(directory.path(), "pool.scrub.scrub.json"),
            expected
        );
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);

        client.close().await;
        listener.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn proxy_ignores_login_and_accepts_subsequent_connections() {
        let fake = Fake::default();
        let expected = recorded::result("25.10.8", "system.info").unwrap();
        fake.answer("system.info", expected.clone());
        let (listener, proxy, first_client) = start_proxy(&fake).await;
        let directory = tempfile::tempdir().unwrap();
        let key = SecretString::from("test-key");
        let other = SecretString::from("other-key");

        // Connect a second client lazily inside the capture window so auth.login_ex
        // travels through the proxy during recording and must not be captured.
        let second_client = Client::builder(proxy.base_url(), "rs-admin", "test-key")
            .trust(Trust::CaPem(proxy.ca_pem().to_vec()))
            .connect_lazy()
            .unwrap();
        record_typed(
            &proxy,
            second_client.system().info(),
            directory.path(),
            [&key, &other],
        )
        .await
        .unwrap();
        assert_eq!(read_json(directory.path(), "system.info.json"), expected);
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);

        second_client.close().await;
        first_client.close().await;
        listener.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn recording_fails_without_a_captured_result() {
        let fake = Fake::default();
        let (listener, proxy, client) = start_proxy(&fake).await;
        let directory = tempfile::tempdir().unwrap();
        let key = SecretString::from("unused");
        let error = record_typed(&proxy, async { Ok(()) }, directory.path(), [&key, &key])
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "unexpected sequence of typed method results to record"
        );
        assert_eq!(directory.path().read_dir().unwrap().count(), 0);

        client.close().await;
        listener.task.await.unwrap().unwrap();
    }

    #[test]
    fn capture_masks_keys_and_rejects_unrecognized_secrets() {
        let keys = [
            SecretString::from("known-admin-key"),
            SecretString::from("known-reader-key"),
        ];
        let record = |value: Value| recording("core.get_jobs", &value, [&keys[0], &keys[1]]);
        let metadata = json!({"id":1,"name":"truenas-rs-rs-admin"});
        let safe = record(
            json!({"credentials":{"data":{"api_key":metadata,"login_id":"session"}},
            "embedded":"known-admin-key and known-reader-key"}),
        )
        .unwrap();
        assert_eq!(
            safe["credentials"]["data"],
            json!({"api_key":metadata,"login_id":LOGIN_ID})
        );
        assert_eq!(safe["embedded"], "******** and ********");
        assert_eq!(
            record(json!({"unexpected":format!("123-{}", "a".repeat(64))}))
                .unwrap_err()
                .to_string(),
            "recording contains an API key"
        );
        assert_eq!(
            record(json!({"password":"credential"}))
                .unwrap_err()
                .to_string(),
            "credential in a recorded field"
        );
    }

    #[test]
    fn recording_check_rejects_vm_key_forms_private_keys_and_credential_fields() {
        let key = SecretString::from(r#"a"b&c"#);
        let other = SecretString::from("reader-key");
        for text in [
            key.expose_secret(),
            r#"a\"b&c"#,
            "a%22b%26c",
            "-----BEGIN PRIVATE KEY-----",
            "reader-key",
        ] {
            for value in [json!({"rows":[text]}), json!({(text): 7})] {
                assert!(check_recording(&value, [&key, &other]).is_err(), "{value}");
            }
        }
        for field in CREDENTIAL_FIELDS {
            assert!(check_recording(&json!([ { (*field): null } ]), [&key, &other]).is_err());
        }
        check_recording(&json!({"description":"job", "result":null}), [&key, &other]).unwrap();
    }

    #[test]
    fn recording_policy_preserves_structure_and_object_names() {
        for (method, raw, expected) in [
            (
                "alert.list",
                json!([{"args":{"name":"tank","message":"detail"},"text":"a","formatted":"b"}]),
                json!([{"args":{"name":"tank","message":PROSE},"text":PROSE,"formatted":PROSE}]),
            ),
            (
                "app.query",
                json!({"name":"app","notes":"a","metadata":{"title":"b","maintainers":[{"name":"c"}]}}),
                json!({"name":"app","notes":PROSE,"metadata":{"title":PROSE,"maintainers":[{"name":PROSE}]}}),
            ),
            (
                "core.get_jobs",
                json!([{"id":2,"description":"a","progress":{"description":"b"},"error":{"reason":"c"}}]),
                json!([{"id":2,"description":PROSE,"progress":{"description":PROSE},"error":{"reason":PROSE}}]),
            ),
            (
                "core.get_methods",
                json!({"alert.list_categories":{"cli_description":"c","description":"d","accepts":[{"properties":{"field":{"description":"nested","type":"boolean"}}}]}}),
                json!({"alert.list_categories":{"cli_description":PROSE,"description":PROSE,"accepts":[{"properties":{"field":{"description":PROSE,"type":"boolean"}}}]}}),
            ),
            (
                "update.status",
                json!({"status":{"new_version":{"version":"v","release_notes":"a"}},"update_download_progress":{"description":"b","percent":10}}),
                json!({"status":{"new_version":{"version":"v","release_notes":PROSE}},"update_download_progress":{"description":PROSE,"percent":10}}),
            ),
            (
                "auth.sessions",
                json!([{"id":"abc","username":"rs-admin"}]),
                json!([{"id":LOGIN_ID,"username":"rs-admin"}]),
            ),
        ] {
            let mut value = raw;
            scrub(method, &mut value, &[]);
            assert_eq!(value, expected);
        }
    }
}

#[test]
fn recorded_alert_and_app_prose_is_replaced_at_every_listed_path() {
    // Check the stored values independently of the recorder's path matcher.
    fn check_nested(value: &Value, names: &[&str]) {
        match value {
            Value::Object(fields) => {
                for (key, child) in fields {
                    if names.contains(&key.as_str()) && child.is_string() {
                        assert_eq!(child, "[recorded text]", "{key}");
                    }
                    check_nested(child, names);
                }
            }
            Value::Array(items) => {
                for item in items {
                    check_nested(item, names);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    for release in ["25.10.8", "27.0.0-RC.1"] {
        for capture in [
            "alert.list",
            "alert.list.scrub-running",
            "app.query",
            "app.query.running",
            "app.query.deploying",
            "app.query.stopped",
        ] {
            let raw = truenas_fake::recorded::result(release, capture).unwrap();
            let rows = raw.as_array().unwrap();
            assert_ne!(rows.as_slice(), [] as [Value; 0]);
            for row in rows {
                if capture.starts_with("alert.") {
                    assert_eq!(row["text"], "[recorded text]");
                    assert!(row["formatted"].is_null() || row["formatted"] == "[recorded text]");
                    check_nested(&row["args"], &["message"]);
                } else {
                    assert!(row["notes"].is_null() || row["notes"] == "[recorded text]");
                    check_nested(
                        &row["metadata"],
                        &["name", "title", "description", "user_name", "group_name"],
                    );
                    check_nested(&row["metadata"]["maintainers"], &["email"]);
                }
            }
        }
    }
}
