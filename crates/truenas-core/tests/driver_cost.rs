//! Opt-in measurements against the public Client over loopback TLS.

use std::fmt::Arguments;
use std::hint::black_box;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::task::JoinHandle;
use truenas_core::{Call, Client, Trust};
use truenas_fake::{Fake, Leaf, Listener, Received, recorded};

const PING: &str = "core.ping";
const DATASET_QUERY: &str = "pool.dataset.query";
const ITERATIONS: usize = 101;
const LARGE_ROWS: usize = 1_000;

type MeasurementResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn recorded_datasets() -> MeasurementResult<Vec<Value>> {
    let Value::Array(rows) = recorded::result("25.10.8", DATASET_QUERY)? else {
        return Err("the dataset recording must contain an array".into());
    };
    if rows.is_empty() {
        return Err("the dataset recording must contain rows".into());
    }
    Ok(rows)
}

fn large_datasets(rows: &[Value]) -> Value {
    Value::Array(rows.iter().cycle().take(LARGE_ROWS).cloned().collect())
}

async fn connect() -> MeasurementResult<(Fake, Client, JoinHandle<std::io::Result<()>>)> {
    let fake = Fake::default();
    // The live suite's ping helper checks this result on TrueNAS.
    fake.answer(PING, json!("pong"));
    let Listener {
        base_url,
        ca_pem,
        task,
        ..
    } = fake.listen(Leaf::Loopback).await?;
    let client = Client::builder(&base_url, "rs-admin", "test-key")
        .trust(Trust::CaPem(ca_pem))
        .connect()
        .await?;
    Ok((fake, client, task))
}

async fn timed_call(call: Call<Value>) -> truenas_core::Result<(Duration, Value)> {
    let start = Instant::now();
    let result = call.send().await;
    Ok((start.elapsed(), result?))
}

fn assert_ping(result: &Value) {
    assert_eq!(result, "pong");
}

fn assert_dataset_rows(result: &Value, expected_rows: usize) {
    assert_eq!(result.as_array().map(Vec::len), Some(expected_rows));
}

#[expect(
    clippy::print_stdout,
    reason = "the opt-in benchmark reports its timings on stdout"
)]
fn print_line(line: Arguments<'_>) {
    println!("{line}");
}

fn print_sample(label: &str, samples: &mut [Duration; ITERATIONS]) {
    samples.sort_unstable();
    // With 101 samples the median is the middle sample. The p95 uses nearest rank.
    let median = samples[ITERATIONS / 2].as_secs_f64() * 1_000_000.0;
    let p95 = samples[ITERATIONS - ITERATIONS / 20 - 1].as_secs_f64() * 1_000_000.0;
    print_line(format_args!(
        "{label:<25} {ITERATIONS:>10} {median:>12.2} {p95:>12.2}"
    ));
}

fn print_header() {
    print_line(format_args!(
        "{:<25} {:>10} {:>12} {:>12}",
        "Measurement", "Iterations", "Median (µs)", "P95 (µs)"
    ));
}

async fn measure_call(
    fake: &Fake,
    client: &Client,
    label: &str,
    method: &str,
    check: impl Fn(&Value),
) -> MeasurementResult {
    // Warm up and reuse the actual request fields and reply result for the standalone timings.
    let reply = client.call(method, ()).send().await?;
    check(&reply);
    let log = fake.received();
    let Some(Received::Text(request)) = log.last() else {
        return Err("the fake must receive the warm-up call".into());
    };
    assert_eq!(request["method"], method);
    let id = request["id"]
        .as_u64()
        .ok_or("expected a numeric request id")?;
    let params = request.get("params").ok_or("expected request parameters")?;
    let reply = json!({"jsonrpc": "2.0", "id": id, "result": reply}).to_string();

    let mut round_trips = [Duration::ZERO; ITERATIONS];
    for sample in &mut round_trips {
        let (elapsed, result) = timed_call(client.call(method, ())).await?;
        check(&result);
        *sample = elapsed;
    }

    let mut encodes = [Duration::ZERO; ITERATIONS];
    for sample in &mut encodes {
        // Mirrors how `Driver::enqueue` builds and serializes a request.
        let start = Instant::now();
        let encoded = json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        })
        .to_string();
        *sample = start.elapsed();
        drop(black_box(encoded));
    }

    let mut parses = [Duration::ZERO; ITERATIONS];
    for sample in &mut parses {
        // Mirrors the full-frame `Value` parse in `dispatch`.
        let start = Instant::now();
        let parsed = serde_json::from_str::<Value>(black_box(&reply));
        *sample = start.elapsed();
        let parsed = black_box(parsed?);
        check(parsed.get("result").ok_or("expected a reply result")?);
    }

    print_line(format_args!("{label} ({} reply bytes)", reply.len()));
    print_header();
    print_sample("Public round trip", &mut round_trips);
    print_sample("Standalone call encode", &mut encodes);
    print_sample("Standalone reply parse", &mut parses);
    Ok(())
}

#[tokio::test]
#[ignore = "measurement; run with just bench-driver"]
async fn encode_parse_and_round_trip() -> MeasurementResult {
    let rows = recorded_datasets()?;
    let large = large_datasets(&rows);
    let (fake, client, peer) = connect().await?;

    measure_call(&fake, &client, PING, PING, assert_ping).await?;
    for (label, reply, expected_rows) in [
        ("pool.dataset.query, 3 rows", Value::Array(rows), 3),
        ("pool.dataset.query, 1,000 rows", large, LARGE_ROWS),
    ] {
        fake.answer(DATASET_QUERY, reply);
        measure_call(&fake, &client, label, DATASET_QUERY, |result| {
            assert_dataset_rows(result, expected_rows);
        })
        .await?;
    }
    client.close().await;
    peer.await??;
    Ok(())
}

async fn paired_ping(client: &Client) -> truenas_core::Result<Duration> {
    let query = client.call(DATASET_QUERY, ()).send();
    let ping = timed_call(client.call(PING, ()));
    // On this current-thread runtime the first polls submit both calls before the driver runs.
    // Queue the dataset request first so the fake sends its reply before the ping reply.
    let (datasets, pong) = tokio::join!(biased; query, ping);
    assert_dataset_rows(&datasets?, LARGE_ROWS);
    let (elapsed, pong) = pong?;
    assert_ping(&pong);
    Ok(elapsed)
}

fn assert_paired_requests(requests: &[Received]) {
    assert_eq!(requests.len(), (ITERATIONS + 1) * 2);
    for pair in requests.as_chunks::<2>().0 {
        assert!(matches!(pair, [Received::Text(query), Received::Text(ping)]
            if query["method"] == DATASET_QUERY && ping["method"] == PING));
    }
}

#[tokio::test]
#[ignore = "measurement; run with just bench-driver"]
async fn ping_with_large_reply_in_flight() -> MeasurementResult {
    let (fake, client, peer) = connect().await?;
    fake.answer(DATASET_QUERY, large_datasets(&recorded_datasets()?));

    assert_ping(&client.call(PING, ()).send().await?);
    let mut alone = [Duration::ZERO; ITERATIONS];
    for sample in &mut alone {
        let (elapsed, pong) = timed_call(client.call(PING, ())).await?;
        assert_ping(&pong);
        *sample = elapsed;
    }

    let paired_start = fake.received().len();
    let _warm_up = paired_ping(&client).await?;
    let mut paired = [Duration::ZERO; ITERATIONS];
    for sample in &mut paired {
        *sample = paired_ping(&client).await?;
    }
    let log = fake.received();
    let requests = log.get(paired_start..).ok_or("expected paired requests")?;
    assert_paired_requests(requests);
    client.close().await;
    peer.await??;

    print_line(format_args!(
        "core.ping round trip, paired with a {LARGE_ROWS}-row reply"
    ));
    print_header();
    print_sample("Ping alone", &mut alone);
    print_sample("Ping with large reply", &mut paired);
    Ok(())
}
