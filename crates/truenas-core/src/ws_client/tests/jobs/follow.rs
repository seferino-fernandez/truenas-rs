use super::*;

const ABORT: &str = "core.job_abort";
const METHOD: &str = "core.job_test";
const ID: u64 = 4108;

/// Hand-written query and event fields for one job.
fn fields(state: &str, percent: i64, result: Option<bool>) -> Value {
    json!({"id":ID, "method":METHOD, "time_started":{"$date":1_795_218_354_000_i64},
        "state":state, "progress":{"percent":percent,"description":""}, "result":result})
}

fn running() -> Value {
    fields("RUNNING", 25, None)
}

fn success() -> Value {
    fields("SUCCESS", 100, Some(true))
}

/// Test fault: a final event overtakes a query reply carrying older job state.
/// The final event is preserved, so a stale query cannot return the job to a running state.
#[tokio::test(start_paused = true)]
async fn follow_keeps_a_final_event_that_overtakes_the_query() {
    let (fake, client) = setup().await;
    fake.answer(JOBS, json!([running()]));
    fake.before_reply(JOBS, vec![event("changed", &success())]);
    let mut job = client.jobs().follow(JobId::from(ID)).await.unwrap();
    assert_eq!(job.id(), JobId::from(ID));
    assert_eq!(job.method(), METHOD);
    assert_eq!(
        job.time_started(),
        UNIX_EPOCH + Duration::from_secs(1_795_218_354)
    );
    assert_eq!(job.wait().await.unwrap(), true);
    assert_eq!(
        job.progress().await.unwrap().unwrap().state,
        JobState::Success
    );
    assert!(job.progress().await.is_none());
    let subscribe = &requests(&fake, SUBSCRIBE)[0];
    let query = &requests(&fake, JOBS)[0];
    assert!(subscribe["id"].as_u64().unwrap() < query["id"].as_u64().unwrap());
    assert_eq!(subscribe["params"], json!([JOBS]));
    assert_eq!(query["params"], json!([[["id", "=", ID]]]));
}

/// For `export_key`, the job event carries the key and the query masks it.
#[tokio::test(start_paused = true)]
async fn finished_follow_reads_masked_result_even_with_a_live_handle() {
    let (fake, client) = setup().await;
    let mut row = scrub(SCRUB_27).pop().unwrap()["params"]["fields"].take();
    row["id"] = json!(4017);
    row["method"] = json!("pool.dataset.export_key");
    row["result"] = json!("********");
    let mut final_row = row.clone();
    final_row["result"] = json!("ab".repeat(32));
    let mut active_row = row.clone();
    active_row["state"] = json!("RUNNING");
    active_row["result"] = Value::Null;
    fake.answer(JOBS, json!([active_row]));
    let mut live = client.jobs().follow(JobId::from(4017)).await.unwrap();
    fake.answer(JOBS, json!([row]));
    fake.before_reply(JOBS, vec![event("changed", &final_row)]);
    let mut racing = client.jobs().follow(JobId::from(4017)).await.unwrap();
    let mut finished = client.jobs().follow(JobId::from(4017)).await.unwrap();
    assert_eq!(live.wait().await.unwrap(), final_row["result"]);
    assert_eq!(racing.wait().await.unwrap(), final_row["result"]);
    assert_eq!(finished.wait().await.unwrap(), "********");
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 1);
}

/// A transient job leaves no row. An id the key cannot see gives the same empty query result.
#[tokio::test(start_paused = true)]
async fn empty_query_distinguishes_an_accepted_start_from_a_missing_job() {
    let (fake, client) = setup().await;
    fake.answer("ipmi.sel.info", json!(4106));
    fake.answer(JOBS, json!([]));
    assert!(matches!(
        client.job("ipmi.sel.info", ()).start().await,
        Err(Error::JobCannotBeFollowed)
    ));
    assert!(matches!(
        client.jobs().follow(JobId::from(4106)).await,
        Err(Error::NotFound { resource: crate::Resource::Job, id: crate::ResourceId::Number(missing) }) if missing == 4106
    ));
    assert!(matches!(
        client.jobs().abort(JobId::from(4106)).preview().await,
        Err(Error::NotFound { resource: crate::Resource::Job, id: crate::ResourceId::Number(missing) }) if missing == 4106
    ));
    let queries = requests(&fake, JOBS);
    assert_eq!(queries.len(), 3);
    assert!(
        queries
            .iter()
            .all(|query| query["params"] == json!([[["id", "=", 4106]]]))
    );
    assert_eq!(requests(&fake, ABORT), [] as [Value; 0]);
}

#[tokio::test(start_paused = true)]
async fn first_lookup_timeout_keeps_the_accepted_id_and_cause() {
    let (fake, client) = setup().await;
    fake.answer(METHOD, json!(ID));
    fake.stall(JOBS);
    let client = client.with_call_timeout(Duration::from_secs(2));
    let started = Instant::now();
    let error = client
        .job(METHOD, ())
        .start()
        .await
        .err()
        .expect("stalled lookup");
    assert!(matches!(&error, Error::JobFollowFailed { job, source }
            if *job == JobId::from(ID) && matches!(**source, Error::CallTimedOut)));
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert_eq!(
        std::error::Error::source(&error).unwrap().to_string(),
        "call timed out: the operation may still complete"
    );
    assert!(!error.is_retryable());
    assert!(error.outcome_unknown());
    assert_eq!(
        requests(&fake, JOBS)[0]["params"],
        json!([[["id", "=", 4108]]])
    );
}

#[tokio::test(start_paused = true)]
async fn first_lookup_refusal_keeps_the_accepted_id_and_server_error() {
    let (fake, client) = setup().await;
    fake.answer(METHOD, json!(ID));
    // Unregistered methods receive the fake's method-unavailable reply.
    let Err(Error::JobFollowFailed { job, source }) = client.job(METHOD, ()).start().await else {
        panic!("expected the accepted job's lookup to be refused")
    };
    assert_eq!(job, JobId::from(ID));
    assert!(matches!(*source, Error::MethodUnavailable { code: -32601, method } if method == JOBS));
}

#[tokio::test(start_paused = true)]
async fn connection_lost_during_first_lookup_keeps_the_accepted_id() {
    let (fake, client) = setup().await;
    fake.answer(METHOD, json!(ID));
    fake.stall(JOBS);
    fake.silence_on_ping();
    let client = client.with_call_timeout(Duration::from_secs(60));
    assert!(matches!(
        client.job(METHOD, ()).start().await,
        Err(Error::ConnectionLost { job: Some(job) }) if job == JobId::from(ID)
    ));
}

/// Live test `notify_unsubscribed_frame` checks the end frame for `reporting.realtime`.
/// This test uses that frame with `core.get_jobs` as the collection to end the subscription
/// with an error.
/// Test fault: the job starts without its early event but still has a query row.
/// The query row gives a running handle for a job the server has already accepted.
#[tokio::test(start_paused = true)]
async fn silent_start_finds_a_row_and_follow_ends_with_its_subscription() {
    let (fake, client) = setup().await;
    fake.answer(METHOD, json!(ID));
    fake.answer(JOBS, json!([running()]));
    let mut started = client
        .job(METHOD, json!([{"sleep":5}]))
        .start()
        .await
        .unwrap();
    let mut followed = client.jobs().follow(JobId::from(ID)).await.unwrap();
    assert_eq!(started.latest().state, JobState::Running);
    deliver(&client, &fake, vec![jobs_ended()]).await;
    for job in [&mut started, &mut followed] {
        assert!(matches!(job.wait().await, Err(Error::SubscriptionEnded { name }) if name == JOBS));
    }
}

#[tokio::test(start_paused = true)]
async fn typed_abort_previews_fresh_progress_and_an_ignored_abort_can_succeed() {
    let (fake, client) = setup().await;
    fake.answer(JOBS, json!([running()]));
    let mut job = client.jobs().follow(JobId::from(ID)).await.unwrap();
    let raw = client.call(ABORT, (ID,)).preview().await.unwrap();
    assert_eq!(raw.at_stake, [] as [String; 0]);
    assert_eq!(requests(&fake, JOBS).len(), 1);
    for (index, (call, release)) in [
        (job.abort(), "25.10.8"),
        (client.jobs().abort(JobId::from(ID)), "27.0.0-RC.1"),
    ]
    .into_iter()
    .enumerate()
    {
        fake.answer(
            ABORT,
            truenas_fake::recorded::result(release, ABORT).unwrap(),
        );
        fake.answer(JOBS, json!([fields("RUNNING", 37, None)]));
        let preview = call.preview().await.unwrap();
        assert_eq!(preview.class, MethodClass::Destructive);
        assert_eq!(
            preview.at_stake,
            [
                "Job 4108 (core.job_test) is RUNNING at 37%.",
                "The work may carry on or be left partly done."
            ]
        );
        assert_eq!(requests(&fake, ABORT).len(), index);
        call.send().await.unwrap();
        assert_eq!(requests(&fake, ABORT)[index]["params"], preview.params);
        assert_eq!(requests(&fake, JOBS).len(), index + 2);
    }
    assert_eq!(job.latest().state, JobState::Running);
    deliver(&client, &fake, vec![event("changed", &success())]).await;
    assert_eq!(job.wait().await.unwrap(), true);
}

/// An unknown id and another user's job. Both reasons are project-authored.
#[tokio::test(start_paused = true)]
async fn abort_translates_missing_job_only_for_typed_calls() {
    let (fake, client) = setup().await;
    let missing = "No visible Job matches 999999999";
    fake.answer_error(
        ABORT,
        json!({"code":-32602,"message":"Invalid params","data":{
        "errname":"EINVAL","error":22,"reason":format!("[ENOENT] None: {missing}"),
        "extra":[[null,missing,2]]}}),
    );
    assert!(matches!(
        client.jobs().abort(JobId::from(999_999_999)).send().await,
        Err(Error::NotFound {
            resource: crate::Resource::Job,
            id: crate::ResourceId::Number(999_999_999)
        })
    ));
    assert!(matches!(
        client.call(ABORT, [999_999_999]).send().await,
        Err(Error::InvalidArguments(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn abort_translates_permission_refusal_only_for_typed_calls() {
    let (fake, client) = setup().await;
    fake.answer_error(ABORT, json!({"code":-32001,"message":"Method call error","data":{
        "errname":"EPERM","error":1,"reason":"[EPERM] Another session owns this Job","extra":null}}));
    assert!(
        matches!(client.jobs().abort(JobId::from(4004)).send().await, Err(Error::NotAuthorized { method }) if method == ABORT)
    );
    assert!(matches!(
        client.call(ABORT, [4004]).send().await,
        Err(Error::Api(_))
    ));
    fake.stall(ABORT);
    assert!(matches!(
        client.jobs().abort(JobId::from(ID)).send().await,
        Err(Error::CallTimedOut)
    ));
}

#[tokio::test(start_paused = true)]
async fn follow_lookup_waits_for_subscription_acknowledgement() {
    let (fake, client) = setup().await;
    let frames = scrub(SCRUB_25);
    let id = frames[0]["params"]["id"].as_u64().unwrap();
    fake.stall(SUBSCRIBE);
    fake.answer(JOBS, json!([frames[0]["params"]["fields"]]));

    let jobs = client.jobs();
    let follow = jobs.follow(JobId::from(id));
    tokio::pin!(follow);
    assert!(poll!(&mut follow).is_pending());
    deliver(&client, &fake, vec![]).await;
    let subscriptions = requests(&fake, SUBSCRIBE);
    assert_eq!(subscriptions.len(), 1);
    assert_eq!(subscriptions[0]["params"], json!([JOBS]));
    assert_eq!(requests(&fake, JOBS), [] as [Value; 0]);
    assert!(poll!(&mut follow).is_pending());

    deliver(
        &client,
        &fake,
        vec![json!({"jsonrpc":"2.0","id":subscriptions[0]["id"],"result":SERVER_ID})],
    )
    .await;
    let job = follow.await.unwrap();
    assert_eq!(job.id(), JobId::from(id));
    assert_eq!(requests(&fake, JOBS).len(), 1);
    assert_eq!(
        requests(&fake, JOBS)[0]["params"],
        json!([[["id", "=", id]]])
    );
}

#[tokio::test(start_paused = true)]
async fn final_event_overtakes_queued_lookup_while_all_slots_are_full() {
    let (fake, client) = setup().await;
    subscribe_job_feed(&fake, &client).await;

    fake.stall("pool.query");
    let occupied =
        futures_util::future::join_all((0..20).map(|_| client.call("pool.query", ()).send()));
    tokio::pin!(occupied);
    assert!(poll!(&mut occupied).is_pending());
    let sent_queries = wait_for_requests(&fake, "pool.query", 20).await;

    let frames = scrub(SCRUB_25);
    let terminal = frames.last().unwrap().clone();
    let terminal_fields = &terminal["params"]["fields"];
    let id = terminal_fields["id"].as_u64().unwrap();
    fake.answer(JOBS, json!([frames[1]["params"]["fields"]]));

    let queries_before = requests(&fake, JOBS).len();
    let jobs = client.jobs();
    let follow = jobs.follow(JobId::from(id));
    tokio::pin!(follow);
    enqueue_after_feed_ack(follow.as_mut()).await;
    // Lookup is queued behind the 20 full in-flight slots and has not been sent yet.
    assert_eq!(requests(&fake, JOBS).len(), queries_before);

    fake.push(&[
        terminal.clone(),
        json!({"jsonrpc":"2.0","id":sent_queries[0]["id"],"result":[]}),
    ]);
    let mut job = follow.await.unwrap();
    assert_eq!(
        poll!(std::pin::pin!(job.wait())).map(Result::unwrap),
        std::task::Poll::Ready(terminal_fields["result"].clone())
    );
    assert_eq!(
        job.progress().await.unwrap().unwrap().state,
        JobState::Success
    );
    assert!(job.progress().await.is_none());
}

#[test]
fn missing_msg_reaches_the_job_and_warns_without_external_delivery() {
    use crate::connection::test_support::assert_connection_events;
    use tracing::Level;

    assert_connection_events(
        async {
            let (fake, client) = setup().await;
            let mut reader = client.subscribe(JOBS).await.unwrap();
            let frames = scrub(SCRUB_25);
            let id = frames[1]["params"]["id"].as_u64().unwrap();
            fake.answer(JOBS, json!([frames[1]["params"]["fields"]]));
            let mut job = client.jobs().follow(JobId::from(id)).await.unwrap();
            let mut terminal = frames.last().unwrap().clone();
            // Test fault: remove the event kind from an otherwise recorded terminal update.
            terminal["params"].as_object_mut().unwrap().remove("msg");
            deliver(&client, &fake, vec![terminal.clone()]).await;
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), job.wait())
                    .await
                    .unwrap()
                    .unwrap(),
                terminal["params"]["fields"]["result"]
            );
            assert!(poll!(std::pin::pin!(reader.next())).is_pending());
        },
        &[
            (Level::INFO, "connecting to TrueNAS"),
            (Level::WARN, "ignoring malformed collection_update"),
        ],
    );
}

#[tokio::test(start_paused = true)]
async fn last_job_handle_and_named_reader_leave_the_feed_subscribed() {
    let (fake, client) = setup().await;
    let reader = client.subscribe(JOBS).await.unwrap();
    let frames = scrub(SCRUB_25);
    let id = frames[1]["params"]["id"].as_u64().unwrap();
    fake.answer(JOBS, json!([frames[1]["params"]["fields"]]));
    let job = client.jobs().follow(JobId::from(id)).await.unwrap();
    drop(job);
    drop(reader);
    deliver(&client, &fake, vec![]).await;
    assert_eq!(requests(&fake, UNSUBSCRIBE), [] as [Value; 0]);

    let _again = client.jobs().follow(JobId::from(id)).await.unwrap();
    assert_eq!(requests(&fake, SUBSCRIBE).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn abort_preview_formats_description_and_missing_percent_and_rejects_incomplete_rows() {
    let (fake, client) = setup().await;

    let mut described = fields("RUNNING", 37, None);
    described["progress"]["description"] = json!("Verifying blocks");
    fake.answer(JOBS, json!([described]));
    let preview = client
        .jobs()
        .abort(JobId::from(ID))
        .preview()
        .await
        .unwrap();
    assert_eq!(
        preview.at_stake,
        [
            "Job 4108 (core.job_test) is RUNNING at 37%: Verifying blocks.",
            "The work may carry on or be left partly done."
        ]
    );

    let no_percent = json!({
        "id": ID,
        "method": METHOD,
        "state": "WAITING",
        "progress": {"percent": null, "description": null}
    });
    fake.answer(JOBS, json!([no_percent]));
    let no_percent_preview = client
        .jobs()
        .abort(JobId::from(ID))
        .preview()
        .await
        .unwrap();
    assert_eq!(
        no_percent_preview.at_stake,
        [
            "Job 4108 (core.job_test) is WAITING with no percentage reported.",
            "The work may carry on or be left partly done."
        ]
    );

    for missing_field in ["method", "state", "progress"] {
        let mut incomplete = fields("RUNNING", 37, None);
        incomplete.as_object_mut().unwrap().remove(missing_field);
        fake.answer(JOBS, json!([incomplete]));
        assert!(
            matches!(
                client.jobs().abort(JobId::from(ID)).preview().await,
                Err(Error::UnexpectedResponse { field: Some(field), .. }) if field == missing_field
            ),
            "expected UnexpectedResponse when {missing_field} is absent"
        );
    }
}
