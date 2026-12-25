//! Wire contracts for the typed slice, exercised through its public area methods.

use std::assert_matches;
use std::collections::BTreeSet;

use super::{Client, Fake, MethodClass, Result, builder, memory, requests};
use crate::method_class::METHOD_CLASSES;
use serde_json::json;
use truenas_fake::recorded;

#[cfg(feature = "schema")]
mod contract;

fn request_params(fake: &Fake, method: &str) -> Vec<serde_json::Value> {
    requests(fake, method)
        .into_iter()
        .map(|r| r["params"].clone())
        .collect()
}

async fn check<T>(method: &str, class: MethodClass, invoke: impl AsyncFn(&Client) -> Result<T>) {
    let (fake, client) = super::setup().await;
    let response = recorded::result("25.10.8", method).unwrap();
    if method == "pool.scrub.scrub" {
        truenas_fake::jobs::accept(&fake, serde_json::from_value(response).unwrap()).unwrap();
    } else {
        fake.answer(method, response);
    }
    invoke(&client).await.unwrap();
    let sent_methods: Vec<_> = request_log(&fake)
        .into_iter()
        .filter_map(|request| {
            let sent = request["method"].as_str()?.to_owned();
            (!matches!(
                sent.as_str(),
                "auth.login_ex" | "core.subscribe" | "core.unsubscribe"
            ))
            .then_some(sent)
        })
        .collect();
    assert_eq!(sent_methods, [method]);
    assert_eq!(MethodClass::of(method), class);
    client.close().await;
}

// One row per typed function: positional argument types and the concrete result
// are mandatory. A reshaped result also declares its original wire type.
macro_rules! methods {
    ($client:ident; $(($method:literal, $class:ident, [$($name:literal => $arg:ty),*], $result:ty $(as $wire:ty)?, $operation:expr)),+ $(,)?) => {
        const TESTED_METHODS: &[&str] = &[$($method),+];

        #[tokio::test(start_paused = true)]
        async fn typed_methods_send_the_declared_method_and_class() {
            $(check::<$result>($method, MethodClass::$class, async |$client| $operation).await;)+
        }

        #[cfg(feature = "schema")]
        #[test]
        fn typed_methods_match_schema_snapshot() {
            $(contract::check_method::<methods!(@wire $result $(as $wire)?)>($method, &[$(($name, contract::argument::<$arg>())),*]);)+
        }
    };
    (@wire $result:ty as $wire:ty) => { $wire };
    (@wire $result:ty) => { $result };
}

mod alerts_and_apps;
mod datasets;
mod disks_and_updates;
mod nfs_shares;
mod services;
mod smb_shares;
mod snapshots;

methods!(client;
    ("sharing.nfs.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::NfsShare>, client.nfs_shares().query().all().await),
    ("sharing.nfs.create", Write, ["data" => crate::NewNfsShare], crate::NfsShare, client.nfs_shares().create(crate::NewNfsShare::new("/mnt/tank/media")).send().await),
    ("sharing.nfs.update", Destructive, ["id" => crate::NfsShareId, "data" => crate::UpdateNfsShare], crate::NfsShare, client.nfs_shares().update(crate::UpdateNfsShare::new(crate::NfsShareId::from(7)).ro(true)).send().await),
    ("sharing.nfs.delete", Destructive, ["id" => crate::NfsShareId], () as bool, client.nfs_shares().delete(crate::NfsShareId::from(7)).send().await),
    ("sharing.smb.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::SmbShare>, client.smb_shares().query().all().await),
    ("sharing.smb.create", Write, ["data" => crate::NewSmbShare], crate::SmbShare, client.smb_shares().create(crate::NewSmbShare::new("media","/mnt/tank/media")).send().await),
    ("sharing.smb.update", Destructive, ["id" => crate::SmbShareId, "data" => crate::UpdateSmbShare], crate::SmbShare, client.smb_shares().update(crate::UpdateSmbShare::new(crate::SmbShareId::from(7)).readonly(true)).send().await),
    ("sharing.smb.delete", Destructive, ["id" => crate::SmbShareId], () as bool, client.smb_shares().delete(crate::SmbShareId::from(7)).send().await),
    ("alert.list", Read, [], Vec<crate::Alert>, client.alerts().list().await),
    ("app.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::App>, client.apps().query().all().await),
    ("pool.scrub.scrub", Write, ["name" => String, "action" => Option<crate::ScrubAction>], (), client.pools().scrub("tank", crate::ScrubAction::Start).run().await),
    ("pool.snapshot.create", Write, ["data" => crate::NewSnapshot], crate::Snapshot, client.snapshots().create(crate::NewSnapshot::new("tank/rs-test-snapshots","early")).send().await),
    ("pool.snapshot.delete", Destructive, ["id" => String], () as bool, client.snapshots().delete("tank/rs-test-snapshots@late").send().await),
    ("pool.snapshot.rollback", Destructive, ["id" => String], (), client.snapshots().rollback("tank/rs-test-snapshots@early").send().await),
    ("pool.snapshot.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::Snapshot>, client.snapshots().query().all().await),
    ("pool.dataset.update", Destructive, ["id" => String, "data" => crate::UpdateDataset], crate::Dataset, client.datasets().update(crate::UpdateDataset::new("tank/rs-test-change").comments("change-check")).send().await),
    ("pool.dataset.delete", Destructive, ["id" => String, "options" => Option<crate::DeleteDataset>], (), client.datasets().delete(crate::DeleteDataset::new("tank/rs-test-change").recursive(true)).send().await),
    ("pool.dataset.create", Write, ["data" => crate::NewDataset], crate::Dataset, client.datasets().create(crate::NewDataset::new("tank/rs-test-created")).send().await),
    ("pool.dataset.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::Dataset>, client.datasets().query().all().await),
    ("core.get_jobs", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::Job>, client.jobs().query().all().await),
    ("core.job_abort", Destructive, ["id" => crate::JobId], (), client.jobs().abort(crate::JobId::from(854)).send().await),
    ("disk.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::Disk>, client.disks().query().all().await),
    ("update.status", Read, [], crate::UpdateStatus, client.updates().status().await),
    ("pool.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::Pool>, client.pools().query().all().await),
    ("service.query", Read, ["filters" => Option<Vec<serde_json::Value>>, "options" => Option<crate::query::Options>], Vec<crate::Service>, client.services().query().all().await),
    ("service.start", Write, ["service" => String], bool, client.services().start("ftp").send().await),
    ("service.stop", Destructive, ["service" => String], bool, client.services().stop("ftp").send().await),
    ("service.restart", Destructive, ["service" => String], bool, client.services().restart("ftp").send().await),
    ("service.update", Write, ["id_or_name" => String, "service_update" => crate::UpdateService], u64, client.services().update(crate::UpdateService::new("ftp", true)).send().await),
    ("system.info", Read, [], crate::SystemInfo, client.system().info().await),
);

#[test]
fn typed_method_table_covers_classified_methods() {
    let mut expected: BTreeSet<_> = METHOD_CLASSES.iter().map(|&(method, _)| method).collect();
    for method in [
        "auth.me",          // Whoami uses the login result exposed by session().
        "core.get_methods", // MCP method_describe uses raw runtime discovery.
        "core.ping",        // Raw call used by connection tests to check liveness.
        "core.subscribe",   // The connection sends this to open an event stream.
        "core.unsubscribe", // The connection sends this to close an event stream.
        "system.version",   // The schema snapshot tool reads the release via a raw call.
    ] {
        assert!(expected.remove(method), "unclassified exception: {method}");
    }
    assert_eq!(
        TESTED_METHODS.iter().copied().collect::<BTreeSet<_>>(),
        expected
    );
}

#[tokio::test(start_paused = true)]
async fn scrub_preview_matches_every_action_sent_on_both_releases() {
    use crate::ScrubAction::{Pause, Start, Stop};
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let (fake, client) = super::setup().await;
        let frames = recorded::result(release, "pool.scrub.scrub").unwrap();
        for (action, wire) in [(Start, "START"), (Pause, "PAUSE"), (Stop, "STOP")] {
            let job = client.pools().scrub("tank", action);
            assert_eq!(job.method(), "pool.scrub.scrub");
            assert_eq!(job.class(), MethodClass::Write);
            let params = json!(["tank", wire]);
            assert_eq!(job.params().unwrap(), &params);
            let preview = job.preview().await.unwrap();
            assert_eq!(
                serde_json::to_value(&preview).unwrap(),
                json!({
                    "method":"pool.scrub.scrub", "class":"write", "params":params, "at_stake":[]
                })
            );
            truenas_fake::jobs::accept(&fake, serde_json::from_value(frames.clone()).unwrap())
                .unwrap();
            job.start().await.unwrap().wait().await.unwrap();
            assert_eq!(
                request_params(&fake, "pool.scrub.scrub").last(),
                Some(&preview.params)
            );
        }
    }
}

#[test]
fn system_info_decodes_both_recordings_with_unknown_fields() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let mut response = recorded::result(release, "system.info").unwrap();
        let decoded = || serde_json::from_value::<crate::SystemInfo>(response.clone()).unwrap();
        let output = json!(decoded());
        assert_eq!(output.as_object().unwrap().len(), 8);
        assert_eq!(output["version"], release);
        for field in [
            "version",
            "hostname",
            "uptime_seconds",
            "timezone",
            "physmem",
            "cores",
            "loadavg",
        ] {
            assert_eq!(output[field], response[field]);
        }
        assert_eq!(json!(decoded().datetime), response["datetime"]);
        response["future_field"] = json!({"nested":true});
        assert_eq!(
            json!(serde_json::from_value::<crate::SystemInfo>(response).unwrap()),
            output
        );
    }
}

#[tokio::test(start_paused = true)]
async fn query_windows_first_and_count_use_server_options() {
    let fake = Fake::default();
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let pools = client.pools();
    let method = "pool.query";
    let rows = recorded::result("25.10.8", method).unwrap();
    fake.answer(method, rows);
    let first = pools
        .query()
        .offset(2)
        .limit(7)
        .first()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.name.as_deref(), Some("tank"));
    fake.answer(method, json!([]));
    assert!(pools.query().first().await.unwrap().is_none());
    assert!(
        pools
            .query()
            .offset(4)
            .limit(2)
            .all()
            .await
            .unwrap()
            .is_empty()
    );
    fake.answer(method, json!(8));
    assert_eq!(pools.query().offset(4).limit(2).count().await.unwrap(), 8);
    assert_eq!(
        requests(&fake, method)
            .iter()
            .map(|r| &r["params"])
            .collect::<Vec<_>>(),
        [
            &json!([[],{"select":crate::Pool::SELECT,"limit":1,"offset":2}]),
            &json!([[],{"select":crate::Pool::SELECT,"limit":1}]),
            &json!([[],{"select":crate::Pool::SELECT,"limit":2,"offset":4}]),
            &json!([[],{"count":true}])
        ]
    );
    client.close().await;
}

/// Ties a record's `SELECT` to what it decodes: every decoded key comes from a
/// selected wire key, and the selected replies decode as the unselected ones do.
/// `containers` names the wire key a decoded key is read from where the names differ.
fn assert_selected_records<T: serde::de::DeserializeOwned + serde::Serialize>(
    method: &str,
    select: &[&str],
    containers: &[(&str, &str)],
) {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let decode = |fixture: &str| {
            let wire = recorded::result(release, fixture).unwrap();
            let records = serde_json::from_value::<Vec<T>>(wire).unwrap();
            let mut rows: Vec<_> = records.iter().map(|row| json!(row)).collect();
            rows.sort_by_cached_key(|row| row["id"].to_string());
            rows
        };
        let full = decode(&format!("{method}.unselected"));
        assert_ne!(full, [] as [serde_json::Value; 0]);
        for row in &full {
            let keys: BTreeSet<_> = row
                .as_object()
                .unwrap()
                .keys()
                .map(|key| {
                    containers
                        .iter()
                        .find(|(decoded, _)| decoded == key)
                        .map_or(key.as_str(), |(_, container)| container)
                })
                .collect();
            assert_eq!(keys.len(), select.len(), "{release} {method}");
            assert_eq!(keys, select.iter().copied().collect(), "{release} {method}");
        }
        assert_eq!(decode(method), full, "{release} {method}");
    }
}

#[test]
fn pool_select_matches_decoder_on_both_releases() {
    assert_selected_records::<crate::Pool>("pool.query", crate::Pool::SELECT, &[]);
}

#[test]
fn job_select_matches_decoder_on_both_releases() {
    assert_selected_records::<crate::Job>(
        "core.get_jobs",
        crate::Job::SELECT,
        &[("percent", "progress"), ("description", "progress")],
    );
}

#[test]
fn pools_decode_each_release_and_preserve_unknown_values() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let raw = recorded::result(release, "pool.query").unwrap();
        let rows: Vec<crate::Pool> = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name.as_deref(), Some("tank"));
        let mut extended = raw;
        extended[0]["future_field"] = json!({"nested":true});
        if extended[0]["scan"].is_object() {
            extended[0]["scan"]["another_field"] = json!(false);
        }
        let decoded: Vec<crate::Pool> = serde_json::from_value(extended.clone()).unwrap();
        assert_eq!(json!(decoded), json!(rows));
        extended[0]["scan"]["function"] = json!("FUTURE_FUNCTION");
        extended[0]["scan"]["state"] = json!("FUTURE_STATE");
        extended[0]["status"] = json!("FUTURE_STATUS");
        let unknown: Vec<crate::Pool> = serde_json::from_value(extended).unwrap();
        let printed = json!(unknown);
        assert_eq!(printed[0]["status"], "FUTURE_STATUS");
        assert_eq!(printed[0]["scan"]["function"], "FUTURE_FUNCTION");
        assert_eq!(printed[0]["scan"]["state"], "FUTURE_STATE");
    }
}

#[tokio::test(start_paused = true)]
async fn query_sends_unchecked_terms_and_sort_keys_in_order() {
    use crate::query::Filter;

    let fake = Fake::default();
    let method = "pool.query";
    fake.answer(method, recorded::result("25.10.8", method).unwrap());
    let client = memory(builder("https://nas"), &fake).await.unwrap();
    let pools = client.pools();
    let term = Filter::any([
        Filter::eq("properties.unknown", 1),
        Filter::one_of("id", [2, 3]),
    ]);
    let rows = pools.query().filter(term).all().await.unwrap();
    assert_eq!(rows[0].name.as_deref(), Some("tank"));
    pools
        .query()
        .order_by("name")
        .order_by_desc("id")
        .all()
        .await
        .unwrap();
    fake.answer(method, json!(1));
    pools
        .query()
        .filter(Filter::op("id", ">=", 1))
        .offset(4)
        .limit(3)
        .count()
        .await
        .unwrap();
    assert_eq!(
        request_params(&fake, method),
        [
            json!([[["OR", [["properties.unknown", "=", 1], ["id", "in", [2, 3]]]]], {"select":crate::Pool::SELECT}]),
            json!([[],{"select":crate::Pool::SELECT,"order_by":["name","-id"]}]),
            json!([[["id",">=",1]],{"count":true}])
        ]
    );
    client.close().await;
}

#[test]
fn services_decode_both_releases_and_ignore_extra_row_fields() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let mut rows = recorded::result(release, "service.query").unwrap();
        let decode = |value| serde_json::from_value::<Vec<crate::Service>>(value).unwrap();
        let original = json!(decode(rows.clone()));
        assert!(
            original
                .as_array()
                .unwrap()
                .contains(&json!({"service":"ftp","id":6,"enable":false,"state":"STOPPED"}))
        );
        for row in rows.as_array_mut().unwrap() {
            row["future_field"] = json!(["unknown"]);
        }
        assert_eq!(json!(decode(rows)), original);
        for method in ["service.start", "service.stop", "service.restart"] {
            let success: bool =
                serde_json::from_value(recorded::result(release, method).unwrap()).unwrap();
            assert!(success, "{release} {method}");
        }
        let update: u64 =
            serde_json::from_value(recorded::result(release, "service.update").unwrap()).unwrap();
        assert_eq!(update, 6);
    }
}

async fn check_write<T: serde::de::DeserializeOwned>(
    method: &str,
    params: serde_json::Value,
    build: impl FnOnce(&Client) -> crate::Call<T>,
) {
    let fake = Fake::default();
    let client = super::lazy_memory(builder("https://nas"), &fake).unwrap();
    fake.answer(method, recorded::result("25.10.8", method).unwrap());
    let call = build(&client);
    let preview = call.preview().await.unwrap();
    assert_eq!(preview.method, method);
    assert_eq!(preview.class, MethodClass::Write);
    assert_eq!(preview.params, params);
    assert_eq!(preview.at_stake, [] as [String; 0]);
    assert_eq!(fake.received(), [] as [truenas_fake::Received; 0]);
    call.send().await.unwrap();
    let sent = request_log(&fake);
    assert_eq!(sent[0]["method"], "auth.login_ex");
    assert_eq!(sent.len(), 2);
    assert_change(&sent, method, &preview.params);
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn service_write_previews_are_lazy_and_match_the_sent_call() {
    check_write("service.start", json!(["ftp"]), |client| {
        client.services().start("ftp")
    })
    .await;
    check_write(
        "service.update",
        json!(["ftp", {"enable":false}]),
        |client| {
            client
                .services()
                .update(crate::UpdateService::new("ftp", false))
        },
    )
    .await;
}

/// Source: each release's `vm::job_list_show` recording of its completed bulk ping.
#[test]
fn job_records_decode_both_releases_and_ignore_unknown_fields() {
    for release in ["25.10.8", "27.0.0-RC.1"] {
        let response = recorded::result(release, "core.get_jobs").unwrap();
        let mut row = response[0].clone();
        let expected_result = json!([{"job_id":null,"error":null,"result":"pong"}]);
        let decoded = serde_json::from_value::<crate::Job>(row.clone()).unwrap();
        assert_eq!(json!(decoded.id), row["id"]);
        assert_eq!(decoded.method.as_deref(), Some("core.bulk"));
        assert_eq!(decoded.state, Some(crate::JobState::Success));
        assert_eq!(decoded.abortable, Some(false));
        assert_eq!(decoded.result, Some(expected_result));
        assert_eq!(json!(decoded.time_started), row["time_started"]);
        assert_eq!(json!(decoded.time_finished), row["time_finished"]);
        let printed = json!(decoded);
        assert_eq!(printed["percent"], 100);
        assert_eq!(printed["description"], "[recorded text]");
        row["future_field"] = json!([true]);
        assert_eq!(
            json!(serde_json::from_value::<crate::Job>(row).unwrap()),
            printed
        );
    }
}

#[test]
fn job_fields_translate_progress_and_use_the_zone_less_time_filter() {
    use crate::{Job, query::Queryable};
    for (field, operand, filters, sort) in [
        (
            "percent",
            json!(25),
            json!([
                ["progress.percent", "!=", null],
                ["progress.percent", ">", 25]
            ]),
            "-progress.percent",
        ),
        (
            "description",
            json!("phase"),
            json!([
                ["progress.description", "!=", null],
                ["progress.description", ">", "phase"]
            ]),
            "-progress.description",
        ),
        (
            "time_started",
            json!("2026-11-21T19:19:08Z"),
            json!([["time_started.$date", ">", "2026-11-21T19:19:08"]]),
            "-time_started",
        ),
    ] {
        assert_eq!(
            json!(Job::FIELDS.filter(field, ">", operand).unwrap()),
            filters
        );
        assert_eq!(Job::FIELDS.sort(&format!("-{field}")).unwrap(), sort);
    }
}

#[tokio::test(start_paused = true)]
async fn queryable_binds_all_nine_typed_records_to_methods_and_default_queries() {
    use crate::query::Queryable;

    async fn run_default<T: Queryable>(fake: &Fake, client: &Client) -> serde_json::Value {
        fake.answer(T::METHOD, json!([]));
        let rows = T::query(client).all().await.unwrap();
        assert!(rows.is_empty());
        request_params(fake, T::METHOD).pop().unwrap()
    }

    let fake = Fake::default();
    let client = memory(builder("https://nas"), &fake).await.unwrap();

    assert_eq!(crate::App::METHOD, "app.query");
    assert_eq!(run_default::<crate::App>(&fake, &client).await, json!([]));

    assert_eq!(crate::Dataset::METHOD, "pool.dataset.query");
    assert_eq!(
        run_default::<crate::Dataset>(&fake, &client).await,
        json!([[], {"select": crate::Dataset::SELECT}])
    );

    assert_eq!(crate::Disk::METHOD, "disk.query");
    assert_eq!(
        run_default::<crate::Disk>(&fake, &client).await,
        json!([[], {"extra": {"pools": true}}])
    );

    assert_eq!(crate::Job::METHOD, "core.get_jobs");
    assert_eq!(
        run_default::<crate::Job>(&fake, &client).await,
        json!([[], {"select": crate::Job::SELECT}])
    );

    assert_eq!(crate::NfsShare::METHOD, "sharing.nfs.query");
    assert_eq!(
        run_default::<crate::NfsShare>(&fake, &client).await,
        json!([[], {"select": crate::NfsShare::SELECT}])
    );

    assert_eq!(crate::Pool::METHOD, "pool.query");
    assert_eq!(
        run_default::<crate::Pool>(&fake, &client).await,
        json!([[], {"select": crate::Pool::SELECT}])
    );

    assert_eq!(crate::Service::METHOD, "service.query");
    assert_eq!(
        run_default::<crate::Service>(&fake, &client).await,
        json!([[], {"select": crate::Service::SELECT}])
    );

    assert_eq!(crate::SmbShare::METHOD, "sharing.smb.query");
    assert_eq!(
        run_default::<crate::SmbShare>(&fake, &client).await,
        json!([[], {"select": crate::SmbShare::SELECT}])
    );

    assert_eq!(crate::Snapshot::METHOD, "pool.snapshot.query");
    assert_eq!(
        run_default::<crate::Snapshot>(&fake, &client).await,
        json!([
            [["pool", "!=", "boot-pool"]],
            {"extra": {"properties": ["creation", "used"]}, "select": crate::Snapshot::SELECT}
        ])
    );

    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn checked_query_helpers_translate_filters_sorts_window_and_snapshot_dataset() {
    use crate::query::{QueryError, Queryable};
    let fake = Fake::default();
    let client = memory(builder("https://nas"), &fake).await.unwrap();

    fake.answer(crate::Dataset::METHOD, json!([]));
    let rows = crate::Dataset::query(&client)
        .try_filter("quota", "<", json!(1024))
        .unwrap()
        .try_sort("-mountpoint")
        .unwrap()
        .window(10, 5)
        .all()
        .await
        .unwrap();
    assert!(rows.is_empty());
    assert_eq!(
        request_params(&fake, crate::Dataset::METHOD),
        [json!([
            [["quota.parsed", "!=", null], ["quota.parsed", "<", 1024]],
            {
                "limit": 10,
                "offset": 5,
                "order_by": ["nulls_last:-mountpoint"],
                "select": crate::Dataset::SELECT,
            }
        ])]
    );

    assert_matches!(crate::Dataset::query(&client).try_filter("bogus", "=", json!("x")).map(drop),
        Err(QueryError::UnsupportedFilterField { field, .. }) if field == "bogus"
    );
    assert_matches!(crate::Dataset::query(&client).try_sort("quota").map(drop),
        Err(QueryError::InvalidSort { field, reason: "quota is nullable", .. }) if field == "quota"
    );

    fake.answer(crate::Snapshot::METHOD, json!([]));
    let snapshots = crate::Snapshot::query(&client)
        .for_dataset("tank/media")
        .window(0, 2)
        .all()
        .await
        .unwrap();
    assert!(snapshots.is_empty());
    assert_eq!(
        request_params(&fake, crate::Snapshot::METHOD),
        [json!([
            [["pool", "!=", "boot-pool"], ["dataset", "=", "tank/media"]],
            {
                "extra": {"properties": ["creation", "used"]},
                "offset": 2,
                "select": crate::Snapshot::SELECT,
            }
        ])]
    );

    client.close().await;
}

fn request_log(fake: &Fake) -> Vec<serde_json::Value> {
    fake.received()
        .into_iter()
        .filter_map(|frame| match frame {
            truenas_fake::Received::Text(request) => Some(request),
            truenas_fake::Received::Close(_)
            | truenas_fake::Received::Other(..)
            | truenas_fake::Received::Get { .. }
            | truenas_fake::Received::Upgrade { .. } => None,
        })
        .collect::<Vec<_>>()
}

async fn verify_preview<T: serde::de::DeserializeOwned>(
    fake: &Fake,
    call: crate::Call<T>,
    (method, params): (&str, serde_json::Value),
    reads: &[(&str, serde_json::Value)],
    effects: &[&str],
) -> T {
    use crate::MethodClass;
    let login = request_log(fake);
    assert_eq!(login.len(), 1);
    assert_eq!(login[0]["method"], "auth.login_ex");
    let preview = call.preview().await.unwrap();
    assert_eq!(
        (preview.method.as_str(), preview.class, &preview.params),
        (method, MethodClass::Destructive, &params)
    );
    assert_eq!(preview.at_stake, effects);
    let before = request_log(fake);
    assert_eq!(before[1..].len(), reads.len());
    for (request, (name, args)) in before[1..].iter().zip(reads) {
        assert_eq!(request["method"], *name);
        assert_eq!(request["params"], *args);
    }
    let result = call.send().await.unwrap();
    let all = request_log(fake);
    assert_eq!(all[before.len()..].len(), 1);
    assert_change(&all, method, &preview.params);
    result
}

fn assert_change(all: &[serde_json::Value], method: &str, params: &serde_json::Value) {
    let changes: Vec<_> = all[1..]
        .iter()
        .filter(|r| MethodClass::of(r["method"].as_str().unwrap()) != MethodClass::Read)
        .collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["method"], method);
    assert_eq!(&changes[0]["params"], params);
}
