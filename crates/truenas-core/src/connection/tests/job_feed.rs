use super::*;
use crate::{Client, JobHandle, call::decode_result, jobs::Tracking};
use std::assert_matches;

const SUB_ID: &str = "7fff6516-cf2e-4010-a97a-8425b38365b7";

fn scrub() -> Vec<Value> {
    serde_json::from_str(truenas_fake::jobs::SCRUB_25).unwrap()
}

fn reply(id: u64, result: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn handle(tracking: Tracking, interest: JobInterest) -> JobHandle<Value> {
    let client = Client::builder("https://nas", "rs-admin", "test-key")
        .connect_lazy()
        .unwrap();
    JobHandle::new(client, tracking, interest, decode_result)
}

fn stage(driver: &mut Driver) -> Value {
    serde_json::from_str(driver.next_frame().unwrap().to_text().unwrap()).unwrap()
}

fn dispatch_frame(driver: &mut Driver, frame: &Value) {
    assert_matches!(
        dispatch(
            &frame.to_string(),
            driver,
            &SecretScrubber::from("test-key"),
            &watch::channel(Status::Open).0
        ),
        ReplyAction::Continue
    );
}

fn join_feed(driver: &mut Driver) -> oneshot::Receiver<Result<()>> {
    let (tx, ready) = oneshot::channel();
    assert!(driver.subscribe(COLLECTION.into(), Listener::new(ListenerKind::Internal, tx)));
    ready
}

fn enqueue_lookup(driver: &mut Driver, id: u64) -> oneshot::Receiver<Result<Tracking>> {
    let (tx, rx) = oneshot::channel();
    assert!(driver.enqueue(
        Submission::Job(JobRequest::follow(crate::JobId::from(id)), tx),
        &crate::jobs::filter(crate::JobId::from(id)),
        None
    ));
    rx
}

fn ended_feed() -> Driver {
    let mut driver = Driver::default();
    let mut ready = join_feed(&mut driver);
    let request = stage(&mut driver);
    dispatch_frame(
        &mut driver,
        &reply(request["id"].as_u64().unwrap(), &json!(SUB_ID)),
    );
    ready.try_recv().unwrap().unwrap();
    // Test fault: the server ends the job collection.
    dispatch_frame(
        &mut driver,
        &json!({"jsonrpc":"2.0","method":"notify_unsubscribed","params":{"collection":COLLECTION,"error":null}}),
    );
    driver
}

#[test]
fn acknowledged_request_enqueued_after_feed_end_sends_no_frame() {
    let mut driver = ended_feed();
    let id = scrub()[0]["params"]["id"].as_u64().unwrap();
    let mut rx = enqueue_lookup(&mut driver, id);
    assert!(driver.next_frame().is_none());
    let lookup = rx.try_recv().unwrap().map(drop);
    assert_matches!(lookup, Err(Error::SubscriptionEnded { name }) if name == COLLECTION);
}

#[tokio::test]
async fn queued_lookup_observes_events_while_the_feed_is_being_replaced() {
    let mut driver = ended_feed();
    // Fill every slot, with the replacement subscribe in the last one.
    let mut pings = Vec::new();
    for _ in 1..MAX_IN_FLIGHT {
        let (tx, rx) = oneshot::channel();
        assert!(driver.enqueue(
            Submission::Rpc(Rpc::Call("core.ping".into(), tx)),
            &json!([]),
            None
        ));
        stage(&mut driver);
        pings.push(rx);
    }
    let mut ready = join_feed(&mut driver);
    let subscribe = stage(&mut driver);
    let frames = scrub();
    let terminal = frames.last().unwrap();
    let fields = &terminal["params"]["fields"];
    // This caller already received the old acknowledgement.
    let mut rx = enqueue_lookup(&mut driver, fields["id"].as_u64().unwrap());
    assert!(driver.next_frame().is_none());
    dispatch_frame(&mut driver, terminal);
    dispatch_frame(
        &mut driver,
        &reply(subscribe["id"].as_u64().unwrap(), &json!(SUB_ID)),
    );
    ready.try_recv().unwrap().unwrap();
    let query = stage(&mut driver);
    assert_eq!(query["method"], COLLECTION);
    dispatch_frame(
        &mut driver,
        &reply(
            query["id"].as_u64().unwrap(),
            &json!([frames[1]["params"]["fields"]]),
        ),
    );
    let mut job = handle(
        rx.try_recv().unwrap().unwrap(),
        JobInterest(mpsc::unbounded_channel().0),
    );
    assert_eq!(job.latest().state, crate::JobState::Success);
    assert_eq!(job.wait().await.unwrap(), fields["result"]);
}
