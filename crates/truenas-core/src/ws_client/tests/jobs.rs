use super::*;
use crate::{JobId, JobState};
use futures_util::poll;
use std::assert_matches;
use std::time::UNIX_EPOCH;
use truenas_fake::jobs::{SCRUB_25, SCRUB_27, accept, event};

const SCRUB: &str = "pool.scrub.scrub";
const SERVICE: &str = "service.control";
const JOBS: &str = "core.get_jobs";

/// Test fault: the server ends the job feed.
fn jobs_ended() -> Value {
    json!({"jsonrpc":"2.0","method":"notify_unsubscribed","params":{"collection":JOBS,"error":null}})
}

fn scrub(recording: &str) -> Vec<Value> {
    serde_json::from_str(recording).unwrap()
}

async fn wait_for_requests(fake: &Fake, method: &str, expected: usize) -> Vec<Value> {
    for _ in 0..256 {
        let seen = requests(fake, method);
        if seen.len() >= expected {
            return seen;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "timed out waiting for {expected} {method} requests; saw {}",
        requests(fake, method).len()
    );
}

async fn subscribe_job_feed(fake: &Fake, client: &Client) {
    let frames = scrub(SCRUB_25);
    let id = frames[1]["params"]["id"].as_u64().unwrap();
    fake.answer(JOBS, json!([frames[1]["params"]["fields"]]));
    let handle = client.jobs().follow(JobId::from(id)).await.unwrap();
    drop(handle);
    deliver(client, fake, vec![]).await;
}

async fn enqueue_after_feed_ack(mut future: std::pin::Pin<&mut impl Future>) {
    // First poll sends Command::Subscribe; yield lets the driver acknowledge the active feed.
    assert!(poll!(future.as_mut()).is_pending());
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    // Second poll sends Command::Request; yield lets the driver register and queue the call.
    assert!(poll!(future.as_mut()).is_pending());
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn start_waits_for_ack_and_preserves_early_progress_on_both_releases() {
    for (recording, id, millis, running_percent) in [
        (SCRUB_25, 854, 1_795_483_012_000, 76),
        (SCRUB_27, 843, 1_795_483_018_000, 2),
    ] {
        let (fake, client) = setup().await;
        let mut frames = scrub(recording);
        let final_frames = frames.split_off(3);
        let running_frames = frames.split_off(1);
        accept(&fake, frames).unwrap();
        fake.stall(SUBSCRIBE);
        let start = client.job(SCRUB, ("tank", "START")).decode::<()>().start();
        tokio::pin!(start);
        assert!(poll!(&mut start).is_pending());
        deliver(&client, &fake, vec![]).await;
        assert_eq!(requests(&fake, SCRUB), [] as [Value; 0]);
        let subscription = requests(&fake, SUBSCRIBE);
        assert_eq!(subscription.len(), 1);
        assert_eq!(subscription[0]["params"], json!(["core.get_jobs"]));
        deliver(
            &client,
            &fake,
            vec![json!({"jsonrpc":"2.0","id":subscription[0]["id"],"result":SERVER_ID})],
        )
        .await;
        let mut job = start.await.unwrap();
        assert_eq!(job.id(), JobId::from(id));
        assert_eq!(job.method(), SCRUB);
        assert_eq!(
            job.time_started(),
            UNIX_EPOCH + Duration::from_millis(millis)
        );
        assert_eq!(
            job.progress().await.unwrap().unwrap().state,
            JobState::Waiting
        );
        tokio::time::timeout(Duration::from_secs(65), job.wait())
            .await
            .unwrap_err();
        deliver(&client, &fake, running_frames).await;
        assert_eq!(job.latest().description.as_deref(), Some("[recorded text]"));
        assert_eq!(job.latest().percent, Some(running_percent));
        deliver(&client, &fake, final_frames).await;
        job.wait().await.unwrap();
        let final_report = job.progress().await.unwrap().unwrap();
        assert_eq!(job.latest(), final_report);
        assert_eq!(final_report.state, JobState::Success);
        assert_eq!(final_report.percent, Some(100));
        assert_eq!(final_report.description.as_deref(), Some("[recorded text]"));
        assert!(job.progress().await.is_none());
        assert_eq!(
            client.call(SCRUB, ("tank", "START")).send().await.unwrap(),
            id
        );
        drop(job);
        deliver(&client, &fake, vec![]).await;
        assert_eq!(requests(&fake, "core.job_abort"), [] as [Value; 0]);
        assert_eq!(requests(&fake, "core.set_options"), [] as [Value; 0]);
    }
}

#[tokio::test(start_paused = true)]
async fn job_start_timeout_expires_while_waiting_for_ack() {
    let (fake, client) = setup().await;
    fake.stall(SUBSCRIBE);
    let client = client.with_call_timeout(Duration::from_secs(2));
    let started = Instant::now();
    assert_matches!(
        client.job(SCRUB, ("tank", "START")).start().await.map(drop),
        Err(Error::CallTimedOut)
    );
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert_eq!(requests(&fake, SCRUB), [] as [Value; 0]);
}

#[tokio::test(start_paused = true)]
async fn lost_jobs_keep_their_ids_and_are_never_replayed() {
    let (fake, client) = setup().await;
    let mut jobs = Vec::new();
    for recording in [SCRUB_25, SCRUB_27] {
        accept(&fake, vec![scrub(recording).remove(0)]).unwrap();
        jobs.push(client.job(SCRUB, ("tank", "START")).start().await.unwrap());
    }
    fake.silence_on_ping();
    for mut job in jobs {
        let error = job.wait().await.unwrap_err();
        assert_matches!(error, Error::ConnectionLost { job: Some(id) } if id == job.id());
        let message = error.report().message;
        assert!(message.contains(&job.id().to_string()));
        assert!(message.contains("still running") && message.contains("full-admin"));
    }
    assert_eq!(client.call(PING, ()).send().await.unwrap(), "pong");
    assert_eq!(requests(&fake, SCRUB).len(), 2);
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 1);
    accept(&fake, scrub(SCRUB_25)).unwrap();
    assert_eq!(
        client.job(SCRUB, ("tank", "START")).run().await.unwrap(),
        Value::Null
    );
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn connection_loss_ends_unfinished_job_progress_with_its_id_once() {
    let (fake, client) = setup().await;
    let start = || client.job(SCRUB, ("tank", "START")).start();
    accept(&fake, scrub(SCRUB_25)).unwrap();
    let mut finished = start().await.unwrap();
    assert_eq!(
        finished.progress().await.unwrap().unwrap().state,
        JobState::Success
    );

    accept(&fake, vec![scrub(SCRUB_27).remove(0)]).unwrap();
    let mut running = start().await.unwrap();
    assert_eq!(
        running.progress().await.unwrap().unwrap().state,
        JobState::Waiting
    );

    fake.silence_on_ping();
    assert_matches!(
        running.progress().await,
        Some(Err(Error::ConnectionLost { job: Some(id) })) if id == running.id()
    );
    assert!(running.progress().await.is_none());
    assert!(finished.progress().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn ended_job_subscription_terminates_following_and_next_start_waits_for_fresh_ack() {
    let (fake, client) = setup().await;
    let start = || client.job(SCRUB, ("tank", "START")).start();
    accept(&fake, vec![scrub(SCRUB_25).remove(0)]).unwrap();
    let mut first = start().await.unwrap();
    assert_eq!(
        first.progress().await.unwrap().unwrap().state,
        JobState::Waiting
    );

    deliver(&client, &fake, vec![jobs_ended()]).await;
    assert_matches!(
        tokio::time::timeout(Duration::from_secs(1), first.wait()).await.unwrap(),
        Err(Error::SubscriptionEnded { name }) if name == JOBS
    );
    assert_matches!(
        tokio::time::timeout(Duration::from_secs(1), first.progress()).await.unwrap(),
        Some(Err(Error::SubscriptionEnded { name })) if name == JOBS
    );
    assert!(first.progress().await.is_none());
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 1);

    let mut frames = scrub(SCRUB_27);
    let rest = frames.split_off(1);
    accept(&fake, frames).unwrap();
    fake.stall(SUBSCRIBE);
    let replacement = start();
    tokio::pin!(replacement);
    assert!(poll!(&mut replacement).is_pending());
    deliver(&client, &fake, vec![]).await;
    let subscriptions = requests(&fake, SUBSCRIBE);
    assert_eq!(subscriptions.len(), 2);
    assert_eq!(subscriptions[1]["params"], json!([JOBS]));
    assert_eq!(requests(&fake, SCRUB).len(), 1);
    assert!(poll!(&mut replacement).is_pending());
    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","id":subscriptions[1]["id"],"result":SERVER_ID})],
    )
    .await;
    let mut second = replacement.await.unwrap();
    assert_eq!(second.id(), JobId::from(843));
    assert_eq!(requests(&fake, SCRUB).len(), 2);
    assert_eq!(requests(&fake, "auth.login_ex").len(), 1);
    deliver(&client, &fake, rest).await;
    assert_eq!(second.wait().await.unwrap(), Value::Null);
    assert_eq!(
        second.progress().await.unwrap().unwrap().state,
        JobState::Success
    );
}

#[tokio::test(start_paused = true)]
async fn ended_job_subscription_fails_a_start_waiting_for_its_id() {
    let (fake, client) = setup().await;
    fake.stall(SCRUB);
    let start = client.job(SCRUB, ("tank", "START")).start();
    tokio::pin!(start);
    assert!(poll!(&mut start).is_pending());
    deliver(&client, &fake, vec![]).await;
    assert!(poll!(&mut start).is_pending());
    deliver(&client, &fake, vec![]).await;
    let calls = requests(&fake, SCRUB);
    assert_eq!(calls.len(), 1);

    deliver(
        &client,
        &fake,
        vec![scrub(SCRUB_25).remove(0), jobs_ended()],
    )
    .await;
    let error = tokio::time::timeout(Duration::from_secs(1), &mut start)
        .await
        .unwrap()
        .err()
        .unwrap();
    assert_matches!(
        error,
        Error::CallInterrupted {
            reason: crate::Interruption::JobSubscriptionEnded
        }
    );
    assert!(error.outcome_unknown());
    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","id":calls[0]["id"],"result":854})],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn close_interrupts_a_sent_start_but_not_a_lookup() {
    let (fake, client) = setup().await;
    fake.stall(SCRUB);
    fake.stall(JOBS);
    let start = client.job(SCRUB, ("tank", "START")).start();
    let jobs = client.jobs();
    let follow = jobs.follow(JobId::from(843));
    tokio::pin!(start, follow);
    assert!(poll!(&mut start).is_pending());
    assert!(poll!(&mut follow).is_pending());
    deliver(&client, &fake, vec![]).await;
    assert!(poll!(&mut start).is_pending());
    assert!(poll!(&mut follow).is_pending());
    deliver(&client, &fake, vec![]).await;
    assert_eq!(requests(&fake, SCRUB).len(), 1);
    assert_eq!(requests(&fake, JOBS).len(), 1);

    client.close().await;
    assert_matches!(
        start.await.map(drop),
        Err(Error::CallInterrupted {
            reason: crate::Interruption::ClientClosed
        })
    );
    assert_matches!(follow.await.map(drop), Err(Error::ClientClosed));
}

/// A FAILED job event, with a call error or a validation error.
fn service_failure(validation: bool) -> Value {
    let (id, reason, info) = if validation {
        let message = "Choose a supported service action.";
        (
            5511,
            format!("[EINVAL] verb: {message}\n"),
            json!({"type":"VALIDATION","errno":null,"extra":[["verb",message,22]]}),
        )
    } else {
        (
            5510,
            "rs18-nosuch".to_owned(),
            json!({"type":"MatchNotFound","errno":null,"extra":null}),
        )
    };
    event(
        "changed",
        &json!({"id":id,"method":SERVICE,"time_started":{"$date":1_795_227_587_000_i64},
        "state":"FAILED","progress":{"percent":0,"description":""},"error":reason,"exc_info":info}),
    )
}

#[tokio::test(start_paused = true)]
async fn validation_keeps_only_the_fields_supplied_by_each_release() {
    let (fake, client) = setup().await;
    let failed = service_failure(true);
    let fields = &failed["params"]["fields"];
    fake.answer_error(SERVICE, json!({"code":-32602,"message":"Invalid params","data":{
        "errname":"EINVAL","error":22,"reason":fields["error"],"extra":fields["exc_info"]["extra"]}}));
    let Err(Error::InvalidArguments(rpc)) = client.job(SERVICE, ("RS18", "ftp")).start().await
    else {
        panic!("expected the immediate validation error")
    };
    accept(&fake, vec![failed]).unwrap();
    let mut job = client.job(SERVICE, ("RS18", "ftp")).start().await.unwrap();
    let Err(Error::InvalidArguments(event)) = job.wait().await else {
        panic!("expected the job validation error")
    };
    assert_eq!(event.reason(), rpc.reason());
    assert_eq!(event.extra(), rpc.extra());
    assert_eq!(
        (rpc.code(), rpc.errname(), rpc.errno()),
        (Some(-32602), Some("EINVAL"), Some(22))
    );
    assert_eq!(
        (event.code(), event.errname(), event.errno()),
        (None, None, None)
    );
    assert_eq!(event.fields()[0].0.as_deref(), Some("verb"));
    assert_eq!(event.fields()[0].2, 22);
}

#[tokio::test(start_paused = true)]
async fn job_failure_redacts_the_key_and_discards_tracebacks() {
    let (fake, client) = setup().await;
    let mut failed = service_failure(false);
    let fields = &mut failed["params"]["fields"];
    // Exercise the redactor with this connection's test key as the unknown service name.
    fields["error"] = json!("test-key");
    fields["exception"] = json!("private traceback");
    accept(&fake, vec![failed]).unwrap();
    let error = client
        .job(SERVICE, ("START", "test-key"))
        .run()
        .await
        .unwrap_err();
    let Error::JobFailed(api) = &error else {
        panic!("expected job failure")
    };
    assert_eq!(api.code(), None);
    assert!(!error.report().message.contains("test-key"));
    assert!(!format!("{error:?}").contains("private traceback"));
    assert_eq!(api.method(), SERVICE);
}

/// An aborted job can report progress after its first `ABORTED` event.
#[tokio::test(start_paused = true)]
async fn first_abort_is_final_even_if_more_progress_arrives() {
    let (fake, client) = setup().await;
    let first = scrub(SCRUB_25).remove(0);
    let fields = &first["params"]["fields"];
    let aborted = |percent| {
        event(
            "changed",
            &json!({
                "id":fields["id"], "method":fields["method"], "time_started":fields["time_started"],
                "state":"ABORTED", "progress":{"percent":percent, "description":""}
            }),
        )
    };
    let terminal = aborted(25);
    let late = aborted(37);
    accept(&fake, vec![first, terminal, late]).unwrap();
    let mut job = client.job(SCRUB, ("tank", "START")).start().await.unwrap();
    assert_matches!(job.wait().await, Err(Error::JobAborted));
    assert_eq!(job.progress().await.unwrap().unwrap().percent, Some(25));
    assert!(job.progress().await.is_none());
}

/// A `SUCCESS` row can carry result fields this client does not name.
#[tokio::test(start_paused = true)]
async fn typed_results_tolerate_extra_fields_and_raw_results_survive_intact() {
    #[derive(serde::Deserialize)]
    struct Config {
        enable_image_updates: bool,
    }

    let (fake, client) = setup().await;
    let result = json!({"id":1,"pool":null,"dataset":null,"enable_image_updates":true,"nvidia":false,
        "address_pools":[{"base":"172.17.0.0/12","size":24},{"base":"fdd0::/48","size":64}],
        "cidr_v6":"fdd0::/64","registry_mirrors":[]});
    let frame = event(
        "changed",
        &json!({"id":5130,"method":"docker.update","state":"SUCCESS",
        "time_started":{"$date":1_795_246_644_000_i64},"result":result,
        "progress":{"percent":100,"description":"Fixture configuration unchanged"}}),
    );
    let job = || client.job("docker.update", json!([{}]));
    accept(&fake, vec![frame.clone()]).unwrap();
    assert_eq!(job().run().await.unwrap(), result);
    accept(&fake, vec![frame]).unwrap();
    assert!(
        job()
            .decode::<Config>()
            .run()
            .await
            .unwrap()
            .enable_image_updates
    );
}

#[tokio::test(start_paused = true)]
async fn running_job_leaves_all_call_slots_available_and_drop_sends_no_abort() {
    let (fake, client) = setup().await;
    accept(&fake, vec![scrub(SCRUB_25).remove(0)]).unwrap();
    let job = client.job(SCRUB, ("tank", "START")).start().await.unwrap();
    fake.stall("pool.query");
    let occupied =
        futures_util::future::join_all((0..19).map(|_| client.call("pool.query", ()).send()));
    tokio::pin!(occupied);
    assert!(poll!(&mut occupied).is_pending());
    deliver(
        &client.with_call_timeout(Duration::from_secs(1)),
        &fake,
        vec![],
    )
    .await;
    assert_eq!(requests(&fake, "pool.query").len(), 19);
    assert_eq!(job.latest().state, JobState::Waiting);
    drop(job);
    deliver(&client, &fake, vec![]).await;
    assert_eq!(requests(&fake, "core.job_abort"), [] as [Value; 0]);
}

#[tokio::test(start_paused = true)]
async fn concurrent_starts_match_early_reports_by_the_returned_ids() {
    let (fake, client) = setup().await;
    fake.stall(SCRUB);
    let start = || client.job(SCRUB, ("tank", "START")).start();
    let (first, second) = (start(), start());
    tokio::pin!(first, second);
    poll_pending_pair(&client, &fake, first.as_mut(), second.as_mut()).await;
    poll_pending_pair(&client, &fake, first.as_mut(), second.as_mut()).await;
    let sent = requests(&fake, SCRUB);
    assert_eq!(sent.len(), 2);
    let a = scrub(SCRUB_25);
    let b = scrub(SCRUB_27);
    deliver(
        &client,
        &fake,
        vec![
            b[0].clone(),
            a[0].clone(),
            a[2].clone(),
            json!({"jsonrpc":"2.0","id":sent[1]["id"],"result":843}),
            json!({"jsonrpc":"2.0","id":sent[0]["id"],"result":854}),
        ],
    )
    .await;
    let first_job = first.await.unwrap();
    let second_job = second.await.unwrap();
    assert_eq!(first_job.id(), JobId::from(854));
    assert_eq!(
        first_job.latest().description.as_deref(),
        Some("[recorded text]")
    );
    assert_eq!(first_job.latest().percent, Some(76));
    assert_eq!(second_job.id(), JobId::from(843));
    assert_eq!(second_job.latest().state, JobState::Waiting);
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 1);
}

mod follow;

#[tokio::test(start_paused = true)]
async fn start_only_returns_recorded_id_without_subscription_or_lookup() {
    let (fake, client) = setup().await;
    let frames = scrub(SCRUB_25);
    let id = frames[0]["params"]["id"].as_u64().unwrap();
    fake.answer(SCRUB, json!(id));
    fake.answer(JOBS, json!([frames[0]["params"]["fields"]]));
    let job = client.pools().scrub("tank", crate::ScrubAction::Start);
    assert_eq!(job.start_only().await.unwrap(), JobId::from(id));
    assert_eq!(requests(&fake, SCRUB).len(), 1);
    assert_eq!(requests(&fake, JOBS), [] as [Value; 0]);
    assert_eq!(requests(&fake, SUBSCRIBE), [] as [Value; 0]);
}

#[tokio::test(start_paused = true)]
async fn early_report_survives_pruning_while_start_is_in_flight() {
    let (fake, client) = setup().await;
    let frames = scrub(SCRUB_25);
    let other_frames = scrub(SCRUB_27);
    let other_id = other_frames[1]["params"]["id"].as_u64().unwrap();
    fake.answer(JOBS, json!([other_frames[1]["params"]["fields"]]));
    let other = client.jobs().follow(JobId::from(other_id)).await.unwrap();

    fake.stall(SCRUB);
    let start = client.job(SCRUB, ("tank", "START")).start();
    tokio::pin!(start);
    enqueue_after_feed_ack(start.as_mut()).await;
    deliver(&client, &fake, vec![]).await;
    let sent = requests(&fake, SCRUB);
    assert_eq!(sent.len(), 1);

    deliver(&client, &fake, vec![frames[0].clone()]).await;
    // Dropping another handle triggers Command::PruneJobs while the start reply is still pending.
    drop(other);
    deliver(&client, &fake, vec![]).await;

    fake.answer(JOBS, json!([]));
    let id = frames[0]["params"]["id"].as_u64().unwrap();
    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","id":sent[0]["id"],"result":id})],
    )
    .await;
    let mut job = start.await.unwrap();
    assert_eq!(job.id(), JobId::from(id));
    assert_eq!(
        job.progress().await.unwrap().unwrap().state,
        JobState::Waiting
    );
    assert_eq!(requests(&fake, JOBS).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_malformed_first_report_names_its_field() {
    let (fake, client) = setup().await;
    let mut report = scrub(SCRUB_25).remove(0);
    report["params"]["fields"]["state"] = json!(42);
    accept(&fake, vec![report]).unwrap();
    let start = client.job(SCRUB, ("tank", "START")).start().await;
    assert_eq!(
        start.map(drop).unwrap_err().to_string(),
        "unexpected response from TrueNAS to core.get_jobs: state is missing or has an unexpected form"
    );
}

#[tokio::test(start_paused = true)]
async fn queued_and_cancelled_starts_do_not_keep_early_reports() {
    let frames = scrub(SCRUB_25);
    let id = frames[0]["params"]["id"].as_u64().unwrap();

    // A queued start (all 20 slots occupied) does not retain early reports.
    {
        let (fake, client) = setup().await;
        subscribe_job_feed(&fake, &client).await;
        fake.stall("pool.query");
        let occupied =
            futures_util::future::join_all((0..20).map(|_| client.call("pool.query", ()).send()));
        tokio::pin!(occupied);
        assert!(poll!(&mut occupied).is_pending());
        let sent_queries = wait_for_requests(&fake, "pool.query", 20).await;

        fake.answer(SCRUB, json!(id));
        fake.answer(JOBS, json!([]));
        let queued = client.job(SCRUB, ("tank", "START")).start();
        tokio::pin!(queued);
        enqueue_after_feed_ack(queued.as_mut()).await;
        assert_eq!(requests(&fake, SCRUB), [] as [Value; 0]);

        fake.push(&[
            frames[0].clone(),
            json!({"jsonrpc":"2.0","id":sent_queries[0]["id"],"result":[]}),
        ]);
        assert_matches!(queued.await.map(drop), Err(Error::JobCannotBeFollowed));
        assert_eq!(
            requests(&fake, JOBS).last().unwrap()["params"],
            json!([[["id", "=", id]]])
        );
    }

    // A cancelled in-flight start does not retain early reports.
    {
        let (fake, client) = setup().await;
        subscribe_job_feed(&fake, &client).await;
        fake.stall(SCRUB);
        let mut cancelled = Box::pin(client.job(SCRUB, ("tank", "START")).start());
        enqueue_after_feed_ack(cancelled.as_mut()).await;
        deliver(&client, &fake, vec![]).await;
        assert_eq!(requests(&fake, SCRUB).len(), 1);
        drop(cancelled);

        deliver(&client, &fake, vec![frames[0].clone()]).await;
        fake.answer(SCRUB, json!(id));
        fake.answer(JOBS, json!([]));
        assert_matches!(
            client.job(SCRUB, ("tank", "START")).start().await.map(drop),
            Err(Error::JobCannotBeFollowed)
        );
        assert_eq!(
            requests(&fake, JOBS).last().unwrap()["params"],
            json!([[["id", "=", id]]])
        );
    }
}

#[tokio::test(start_paused = true)]
async fn pruning_releases_the_entry_after_the_last_handle_drops() {
    let (fake, client) = setup().await;
    let frames = scrub(SCRUB_25);
    let fields = &frames[1]["params"]["fields"];
    let id = fields["id"].as_u64().unwrap();
    fake.answer(JOBS, json!([fields]));
    let first = client.jobs().follow(JobId::from(id)).await.unwrap();

    fake.answer(SCRUB, json!(id));
    fake.answer(JOBS, json!([]));
    let second = client.job(SCRUB, ("tank", "START")).start().await.unwrap();
    assert_eq!(second.id(), JobId::from(id));
    drop(second);
    deliver(&client, &fake, vec![]).await;

    // `first` is still alive, so pruning keeps the entry and avoids a fallback lookup.
    let third = client.job(SCRUB, ("tank", "START")).start().await.unwrap();
    assert_eq!(third.id(), JobId::from(id));
    assert_eq!(requests(&fake, JOBS).len(), 1);

    drop(first);
    drop(third);
    deliver(&client, &fake, vec![]).await;

    // With all handles dropped, pruning removes the entry and the next start must look it up.
    assert_matches!(
        client.job(SCRUB, ("tank", "START")).start().await.map(drop),
        Err(Error::JobCannotBeFollowed)
    );
    assert_eq!(requests(&fake, JOBS).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn custom_job_decoder_runs_without_deserialize_owned() {
    #[derive(Debug, PartialEq, Eq)]
    struct CustomOutcome(&'static str);

    let (fake, client) = setup().await;
    let make_call = || {
        crate::JobCall(client.call(SCRUB, ("tank", "START")).decode_with(|result| {
            crate::call::decode_result::<()>(result).map(|()| CustomOutcome("null-result"))
        }))
    };

    accept(&fake, scrub(SCRUB_25)).unwrap();
    let mut handle = make_call().start().await.unwrap();
    assert_eq!(handle.wait().await.unwrap(), CustomOutcome("null-result"));
    drop(handle);
    deliver(&client, &fake, vec![]).await;

    accept(&fake, scrub(SCRUB_25)).unwrap();
    assert_eq!(
        make_call().run().await.unwrap(),
        CustomOutcome("null-result")
    );
    deliver(&client, &fake, vec![]).await;

    let mut wrong_result = scrub(SCRUB_25).pop().unwrap();
    wrong_result["params"]["fields"]["result"] = json!(42);
    accept(&fake, vec![wrong_result]).unwrap();
    assert_matches!(
        make_call().run().await,
        Err(Error::UnexpectedResponse { method: Some(method), field: None }) if method == SCRUB
    );

    let mut no_result = scrub(SCRUB_25).pop().unwrap();
    no_result["params"]["fields"]
        .as_object_mut()
        .unwrap()
        .remove("result");
    accept(&fake, vec![no_result]).unwrap();
    assert_matches!(
        make_call().run().await,
        Err(Error::UnexpectedResponse { method: Some(method), field: Some(field) })
            if method == JOBS && field == "result"
    );
}

fn translate_start_error(error: Error) -> Error {
    if matches!(error, Error::Api(_) | Error::InvalidArguments(_)) {
        crate::Resource::Dataset.missing("tank".to_owned())
    } else {
        error
    }
}

fn missing_pool_api_error() -> Value {
    json!({
        "code": -32001, "message": "Method call error",
        "data": {"error": 2, "errname": "ENOENT", "reason": "missing pool", "extra": null}
    })
}

#[tokio::test(start_paused = true)]
async fn job_start_translates_synchronous_start_rpc_errors() {
    let invalid_args_error = json!({
        "code": -32602, "message": "Invalid params",
        "data": {"error": 22, "errname": "EINVAL", "reason": "bad arg", "extra": [["pool", "bad", 22]]}
    });
    let (fake, client) = setup().await;
    for rpc_error in [missing_pool_api_error(), invalid_args_error] {
        fake.answer_error(SCRUB, rpc_error);
        let translated = crate::JobCall(
            client
                .call(SCRUB, ("tank", "START"))
                .with_error_translation(translate_start_error),
        )
        .start()
        .await;
        assert_matches!(translated.map(drop),
            Err(Error::NotFound {
                resource: crate::Resource::Dataset,
                id: crate::ResourceId::Name(ref name),
            }) if name == "tank"
        );
        let translated_start_only = crate::JobCall(
            client
                .call(SCRUB, ("tank", "START"))
                .with_error_translation(translate_start_error),
        )
        .start_only()
        .await;
        assert_matches!(
            translated_start_only,
            Err(Error::NotFound {
                resource: crate::Resource::Dataset,
                id: crate::ResourceId::Name(ref name),
            }) if name == "tank"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn job_start_does_not_translate_subscribe_lookup_or_event_errors() {
    // `core.subscribe` errors are not translated by the start hook.
    {
        let (fake, client) = setup().await;
        fake.answer_error(SUBSCRIBE, missing_pool_api_error());
        let result = crate::JobCall(
            client
                .call(SCRUB, ("tank", "START"))
                .with_error_translation(translate_start_error),
        )
        .start()
        .await;
        assert_matches!(result.map(drop), Err(Error::Api(ref api)) if api.method() == SUBSCRIBE);
    }

    // Fallback core.get_jobs lookup errors are not translated by the start hook.
    {
        let (fake, client) = setup().await;
        fake.answer(SCRUB, json!(854));
        fake.answer_error(JOBS, missing_pool_api_error());
        let result = crate::JobCall(
            client
                .call(SCRUB, ("tank", "START"))
                .with_error_translation(translate_start_error),
        )
        .start()
        .await;
        assert_matches!(result.map(drop),
            Err(Error::JobFollowFailed { job, ref source })
                if job == JobId::from(854)
                    && matches!(source.as_ref(), Error::Api(api) if api.method() == JOBS)
        );
    }

    // Asynchronous terminal job-event errors are not translated by the start hook.
    {
        let (fake, client) = setup().await;
        for validation in [false, true] {
            let mut failed = service_failure(validation);
            failed["params"]["fields"]["method"] = json!(SCRUB);
            accept(&fake, vec![failed]).unwrap();
            let mut handle = crate::JobCall(
                client
                    .call(SCRUB, ("tank", "START"))
                    .with_error_translation(translate_start_error),
            )
            .start()
            .await
            .unwrap();
            let err = handle.wait().await.unwrap_err();
            if validation {
                assert_matches!(err, Error::InvalidArguments(_));
            } else {
                assert_matches!(err, Error::JobFailed(_));
            }
        }
    }
}

#[test]
fn job_state_as_str_matches_wire_spelling() {
    for (state, expected) in [
        (JobState::Waiting, "WAITING"),
        (JobState::Running, "RUNNING"),
        (JobState::Success, "SUCCESS"),
        (JobState::Failed, "FAILED"),
        (JobState::Aborted, "ABORTED"),
        (JobState::Other("PAUSED".into()), "PAUSED"),
    ] {
        assert_eq!(state.as_str(), expected);
        assert_eq!(serde_json::to_value(&state).unwrap(), json!(expected));
    }
}
