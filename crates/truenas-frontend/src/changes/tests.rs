use super::*;
use serde_json::{Value, json};
use std::assert_matches;
use std::collections::BTreeSet;
use truenas_core::{Client, Error as ClientError, Trust};
use truenas_fake::{Fake, Leaf, recorded};

async fn fake_client(fake: Fake) -> (Fake, Client, truenas_fake::Listener) {
    let listener = fake.listen(Leaf::Loopback).await.unwrap();
    let client = Client::builder(&listener.base_url, "rs-admin", "test-key")
        .trust(Trust::CaPem(listener.ca_pem.clone()))
        .connect()
        .await
        .unwrap();
    (fake, client, listener)
}

fn check_help_and_schema<T: Args + JsonSchema>() {
    let command = T::augment_args(clap::Command::new("t"));
    let schema = schemars::schema_for!(T);
    let properties = schema.get("properties").unwrap().as_object().unwrap();
    let ids: BTreeSet<_> = command
        .get_arguments()
        .map(|arg| arg.get_id().as_str())
        .collect();
    assert_eq!(ids, properties.keys().map(String::as_str).collect());
    for arg in command.get_arguments() {
        let description = properties[arg.get_id().as_str()]["description"]
            .as_str()
            .unwrap();
        assert_eq!(
            arg.get_help().unwrap().to_string(),
            description.strip_suffix('.').unwrap(),
            "{}",
            arg.get_id()
        );
    }
}

fn check_change<C: TypedChange + Args + JsonSchema>() -> &'static str {
    check_help_and_schema::<C>();
    assert!(!C::USAGE.is_empty(), "{}", C::METHOD);
    C::METHOD
}

fn check_job<J: TypedJob + Args + JsonSchema>() -> &'static str {
    check_help_and_schema::<J>();
    assert!(!J::USAGE.is_empty(), "{}", J::METHOD);
    J::METHOD
}

#[test]
fn typed_write_help_matches_schema() {
    let mut methods = vec![
        check_change::<AbortJob>(),
        check_job::<ScrubPool>(),
        check_change::<StartService>(),
        check_change::<StopService>(),
        check_change::<RestartService>(),
        check_change::<UpdateService>(),
        check_change::<NewSnapshot>(),
        check_change::<DeleteSnapshot>(),
        check_change::<RollbackSnapshot>(),
        check_change::<DeleteNfsShare>(),
        check_change::<DeleteSmbShare>(),
        check_change::<NewDataset>(),
        check_change::<NewSmbShare>(),
        check_change::<NewNfsShare>(),
        check_change::<UpdateDataset>(),
        check_change::<UpdateSmbShare>(),
        check_change::<UpdateNfsShare>(),
        check_change::<DeleteDataset>(),
    ];
    methods.sort_unstable();
    assert_eq!(
        methods,
        [
            "core.job_abort",
            "pool.dataset.create",
            "pool.dataset.delete",
            "pool.dataset.update",
            "pool.scrub.scrub",
            "pool.snapshot.create",
            "pool.snapshot.delete",
            "pool.snapshot.rollback",
            "service.restart",
            "service.start",
            "service.stop",
            "service.update",
            "sharing.nfs.create",
            "sharing.nfs.delete",
            "sharing.nfs.update",
            "sharing.smb.create",
            "sharing.smb.delete",
            "sharing.smb.update",
        ]
    );
}

#[test]
fn update_schemas_carry_any_of_directly_and_when_flattened() {
    #[derive(Deserialize, JsonSchema)]
    struct Flattened<T> {
        #[serde(flatten)]
        _data: T,
        #[serde(default)]
        _dry_run: bool,
    }

    fn assert_any_of<T: JsonSchema>(expected: &Value) {
        let direct = serde_json::to_value(schemars::schema_for!(T)).unwrap();
        assert_eq!(&direct["anyOf"], expected, "direct schema missing anyOf");
        let flattened = serde_json::to_value(schemars::schema_for!(Flattened<T>)).unwrap();
        assert_eq!(
            &flattened["anyOf"], expected,
            "flattened schema missing anyOf: {flattened}"
        );
    }

    assert_any_of::<UpdateDataset>(
        &json!([{"required":["comments"]},{"required":["quota"]},{"required":["readonly"]}]),
    );
    assert_any_of::<UpdateNfsShare>(
        &json!([{"required":["enabled"]},{"required":["ro"]},{"required":["comment"]}]),
    );
    assert_any_of::<UpdateSmbShare>(
        &json!([{"required":["enabled"]},{"required":["readonly"]},{"required":["comment"]}]),
    );
}

#[test]
fn snapshot_id_validates_at_parse_time_in_clap_and_serde() {
    use clap::Parser;

    #[derive(Parser)]
    struct DeleteCli {
        #[command(flatten)]
        args: DeleteSnapshot,
    }

    #[derive(Parser)]
    struct RollbackCli {
        #[command(flatten)]
        args: RollbackSnapshot,
    }

    let valid = "tank/media@nightly";
    assert_eq!(
        DeleteCli::try_parse_from(["t", valid])
            .unwrap()
            .args
            .id()
            .as_str(),
        valid
    );
    assert_eq!(
        RollbackCli::try_parse_from(["t", valid])
            .unwrap()
            .args
            .id()
            .as_str(),
        valid
    );
    assert_eq!(
        serde_json::from_value::<DeleteSnapshot>(json!({"id": valid}))
            .unwrap()
            .id()
            .as_str(),
        valid
    );
    assert_eq!(
        serde_json::from_value::<RollbackSnapshot>(json!({"id": valid}))
            .unwrap()
            .id()
            .as_str(),
        valid
    );

    for invalid in ["", "tank/media", "tank/media@", "@nightly", "a@b@c"] {
        assert!(
            DeleteCli::try_parse_from(["t", invalid]).is_err(),
            "{invalid}"
        );
        assert!(
            RollbackCli::try_parse_from(["t", invalid]).is_err(),
            "{invalid}"
        );
        assert!(
            serde_json::from_value::<DeleteSnapshot>(json!({"id": invalid})).is_err(),
            "{invalid}"
        );
        assert!(
            serde_json::from_value::<RollbackSnapshot>(json!({"id": invalid})).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn change_note_renders_in_front_end_voice() {
    let note = ChangeNote::ShareServiceNotRunning {
        protocol: ShareProtocol::Nfs,
    };
    assert_eq!(
        note.render(|svc| format!("truenas service start {svc}")),
        "The NFS service (`nfs`) is not running, so this share cannot be reached yet. Start it with `truenas service start nfs`."
    );
    assert_eq!(
        note.render(|_| "service_start".into()),
        "The NFS service (`nfs`) is not running, so this share cannot be reached yet. Start it with `service_start`."
    );
    assert_eq!(
        ChangeNote::ShareServiceStateUnknown {
            protocol: ShareProtocol::Smb,
        }
        .render(|_| String::new()),
        "The share was created. The SMB service state could not be determined."
    );
    assert_eq!(
        ChangeNote::Message("created tank/media".into()).render(|_| String::new()),
        "created tank/media"
    );
}

/// Checks that the change was answered and that the reply to `read` is blamed.
fn assert_read_back_failed(error: ChangeError, read: &str, expected: &str) {
    assert_matches!(
        error,
        ChangeError::AfterChange { cause, context }
            if context == expected
                && matches!(
                    &*cause,
                    ClientError::UnexpectedResponse { method: Some(method), .. } if method == read
                )
    );
}

#[tokio::test]
async fn service_changes_read_back_record_and_wrap_post_send_failures() {
    let fake = Fake::default();
    recorded::ftp_change(&fake, "service.start").unwrap();
    let (fake, client, _listener) = fake_client(fake).await;

    let start: StartService = serde_json::from_value(json!({"service": "ftp"})).unwrap();
    let prepared = start.prepare(&client);
    assert_eq!(prepared.call().method(), StartService::METHOD);
    let outcome = prepared.send().await.unwrap();
    assert_eq!(outcome.output.service.as_deref(), Some("ftp"));
    assert_eq!(outcome.output.state.as_deref(), Some("RUNNING"));
    assert_eq!(
        outcome.notes,
        [ChangeNote::Message(
            "Sent the service start request.".into()
        )]
    );

    fake.answer("service.query", json!([]));
    let update: UpdateService =
        serde_json::from_value(json!({"service": "ftp", "enable": true})).unwrap();
    fake.answer("service.update", json!(6));
    let err = update.prepare(&client).send().await.unwrap_err();
    assert_read_back_failed(
        err,
        "service.query",
        "The change was sent and completed. Reading the service record failed.",
    );
    client.close().await;
}

/// Sends one change that `TrueNAS` answers with `reply` and returns its error.
async fn change_error<C: TypedChange + DeserializeOwned>(args: Value, reply: Value) -> ChangeError {
    let fake = Fake::default();
    fake.answer(C::METHOD, reply);
    let (_fake, client, _listener) = fake_client(fake).await;
    let change: C = serde_json::from_value(args).unwrap();
    let error = change.prepare(&client).send().await.map(drop).unwrap_err();
    client.close().await;
    error
}

#[tokio::test]
async fn an_unreadable_reply_warns_against_sending_the_change_again() {
    let share = || json!({"id": 1});
    for (error, method, field) in [
        (
            change_error::<NewDataset>(json!({"name": "tank/media"}), json!({})).await,
            "pool.dataset.create",
            "id",
        ),
        (
            change_error::<UpdateNfsShare>(json!({"id": 1, "enabled": true}), share()).await,
            "sharing.nfs.update",
            "path",
        ),
        (
            change_error::<NewSmbShare>(json!({"name": "a", "path": "/mnt/tank/a"}), share()).await,
            "sharing.smb.create",
            "name",
        ),
    ] {
        assert!(
            error
                .to_string()
                .contains(&format!("{method}: {field} is missing")),
            "{error}"
        );
        assert_read_back_failed(
            error,
            method,
            "TrueNAS answered the change, but the reply could not be read. Check whether the change was made before sending it again.",
        );
    }
}

#[tokio::test]
async fn snapshot_create_reads_back_record_and_wraps_missing_readback() {
    let fake = Fake::default();
    recorded::snapshot_created(&fake, "27.0.0-RC.1").unwrap();
    let (fake, client, _listener) = fake_client(fake).await;

    let create: NewSnapshot =
        serde_json::from_value(json!({"dataset": "tank/rs-test-snapshots", "name": "early"}))
            .unwrap();
    let outcome = create.clone().prepare(&client).send().await.unwrap();
    assert_eq!(
        outcome.output.id.as_deref(),
        Some("tank/rs-test-snapshots@early")
    );
    assert_eq!(outcome.output.used, Some(81_920));
    assert_eq!(
        outcome.notes,
        [ChangeNote::Message(
            "created tank/rs-test-snapshots@early".into()
        )]
    );

    fake.answer("pool.snapshot.query", json!([]));
    let err = create.prepare(&client).send().await.unwrap_err();
    assert_read_back_failed(
        err,
        "pool.snapshot.query",
        "The snapshot was created. Reading its record failed.",
    );
    client.close().await;
}

#[tokio::test]
async fn share_create_emits_semantic_service_notes_and_wraps_readback_failure() {
    for (row, expected_service_note) in [
        (json!([{"service":"nfs","state":"RUNNING"}]), None),
        (
            json!([{"service":"nfs","state":"STOPPED"}]),
            Some(ChangeNote::ShareServiceNotRunning {
                protocol: ShareProtocol::Nfs,
            }),
        ),
        (
            json!([{"service":"nfs"}]),
            Some(ChangeNote::ShareServiceStateUnknown {
                protocol: ShareProtocol::Nfs,
            }),
        ),
    ] {
        let fake = Fake::default();
        recorded::nfs_shares(&fake, "25.10.8").unwrap();
        fake.answer("service.query", row);
        let (_fake, client, _listener) = fake_client(fake).await;

        let create: NewNfsShare =
            serde_json::from_value(json!({"path": "/mnt/tank/rs-test-nfs-share"})).unwrap();
        let outcome = create.prepare(&client).send().await.unwrap();
        let mut expected = vec![ChangeNote::Message(
            "created /mnt/tank/rs-test-nfs-share".into(),
        )];
        expected.extend(expected_service_note);
        assert_eq!(outcome.notes, expected);
        client.close().await;
    }

    let fake = Fake::default();
    recorded::smb_shares(&fake, "25.10.8").unwrap();
    fake.answer("service.query", json!([]));
    let (_fake, client, _listener) = fake_client(fake).await;
    let create: NewSmbShare = serde_json::from_value(
        json!({"name": "rs-test-smb-share", "path": "/mnt/tank/rs-test-smb-share"}),
    )
    .unwrap();
    let err = create.prepare(&client).send().await.unwrap_err();
    assert_read_back_failed(
        err,
        "service.query",
        "The share was created. Reading the SMB service failed.",
    );
    client.close().await;
}

#[tokio::test]
async fn void_outcomes_empty_updates_and_scrub_job_keep_their_contracts() {
    let fake = Fake::default();
    fake.answer("pool.dataset.delete", json!(true));
    fake.answer("sharing.nfs.delete", json!(true));
    fake.answer("pool.snapshot.rollback", json!(null));
    fake.answer("core.job_abort", json!(null));
    let (_fake, client, _listener) = fake_client(fake).await;

    let del_ds: DeleteDataset = serde_json::from_value(json!({"id": "tank/media"})).unwrap();
    assert_eq!(
        del_ds.prepare(&client).send().await.unwrap().output,
        Deleted::new("tank/media".to_owned())
    );

    let del_nfs: DeleteNfsShare = serde_json::from_value(json!({"id": 7})).unwrap();
    assert_eq!(
        del_nfs.prepare(&client).send().await.unwrap().output,
        Deleted::new(truenas_core::NfsShareId::from(7))
    );

    let rollback: RollbackSnapshot =
        serde_json::from_value(json!({"id": "tank/media@nightly"})).unwrap();
    assert_eq!(
        rollback.prepare(&client).send().await.unwrap().output,
        RolledBack {
            id: "tank/media@nightly".into(),
            rolled_back: true
        }
    );

    let abort: AbortJob = serde_json::from_value(json!({"id": 42})).unwrap();
    assert_eq!(
        abort.prepare(&client).send().await.unwrap().output,
        AbortRequested {
            id: JobId::from(42),
            abort_requested: true
        }
    );

    // Empty updates still report Error::NoChanges (not generic usage).
    let empty_ds: UpdateDataset = serde_json::from_value(json!({"id": "tank/media"})).unwrap();
    assert_matches!(
        empty_ds.prepare(&client).send().await,
        Err(ChangeError::Send(cause)) if matches!(*cause, ClientError::NoChanges { .. })
    );

    let scrub: ScrubPool = serde_json::from_value(json!({"name": "tank"})).unwrap();
    assert_eq!(scrub.prepare(&client).method(), ScrubPool::METHOD);

    client.close().await;
}
