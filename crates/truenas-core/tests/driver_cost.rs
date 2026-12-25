//! Opt-in measurements against the public Client over loopback TLS.

use std::assert_matches;
use std::collections::HashMap;
use std::fmt::Arguments;
use std::hint::black_box;
use std::pin::pin;
use std::time::{Duration, Instant};

use futures_util::poll;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use truenas_core::{Call, Client, Dataset, Trust};
use truenas_fake::{Fake, Leaf, Listener, Received, jobs, recorded};

const PING: &str = "core.ping";
const DATASET_QUERY: &str = "pool.dataset.query";
const SCRUB: &str = "pool.scrub.scrub";
const ITERATIONS: usize = 101;
const LARGE_ROWS: usize = 1_000;
/// Rows whose encoded size stays just under the 64 KiB request limit.
const ARGUMENT_ROWS: usize = 80;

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

async fn timed_call<T: DeserializeOwned>(call: Call<T>) -> truenas_core::Result<(Duration, T)> {
    let start = Instant::now();
    let result = call.send().await;
    Ok((start.elapsed(), result?))
}

fn assert_ping(result: &str) {
    assert_eq!(result, "pong");
}

fn assert_dataset_rows(datasets: &[Dataset], expected_rows: usize) {
    assert_eq!(datasets.len(), expected_rows);
}

fn dataset_call(client: &Client) -> Call<Vec<Dataset>> {
    client.call(DATASET_QUERY, ()).decode()
}

fn ping_call(client: &Client) -> Call<String> {
    client.call(PING, ()).decode()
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

async fn measure_call<T: DeserializeOwned>(
    fake: &Fake,
    label: &str,
    build: impl Fn() -> Call<T>,
    check: impl Fn(&T),
) -> MeasurementResult {
    // Warm up and reuse the actual request fields and reply result for the standalone timings.
    let reply = build().raw().send().await?;
    let call = build();
    let method = call.method();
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
        let (elapsed, result) = timed_call(build()).await?;
        check(&result);
        *sample = elapsed;
    }

    let mut encodes = [Duration::ZERO; ITERATIONS];
    for sample in &mut encodes {
        // Mirrors how `Driver::enqueue` builds and serializes a request.
        let start = Instant::now();
        let name = Value::from(method);
        let encoded = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":{name},"params":{params}}}"#);
        *sample = start.elapsed();
        drop(black_box(encoded));
    }

    let mut scans = [Duration::ZERO; ITERATIONS];
    let mut decodes = [Duration::ZERO; ITERATIONS];
    for (scan, decode) in scans.iter_mut().zip(&mut decodes) {
        // Mirrors how `dispatch` splits a frame and copies out the result for its caller.
        let start = Instant::now();
        let members = serde_json::from_str::<HashMap<String, &RawValue>>(black_box(&reply))?;
        let result = members
            .get("result")
            .copied()
            .map(RawValue::to_owned)
            .ok_or("expected a reply result")?;
        *scan = start.elapsed();

        // Mirrors how `Call::send` decodes that result.
        let decode_start = Instant::now();
        let decoded = serde_json::from_str::<T>(black_box(&result).get());
        *decode = decode_start.elapsed();
        check(&black_box(decoded?));
    }

    print_line(format_args!("{label} ({} reply bytes)", reply.len()));
    print_header();
    print_sample("Public round trip", &mut round_trips);
    print_sample("Standalone call encode", &mut encodes);
    print_sample("Standalone frame scan", &mut scans);
    print_sample("Standalone result decode", &mut decodes);
    Ok(())
}

#[tokio::test]
#[ignore = "measurement; run with just bench-driver"]
async fn encode_parse_and_round_trip() -> MeasurementResult {
    let rows = recorded_datasets()?;
    let large = large_datasets(&rows);
    let (fake, client, peer) = connect().await?;

    measure_call(&fake, PING, || ping_call(&client), |pong| assert_ping(pong)).await?;
    for (label, reply, expected_rows) in [
        ("pool.dataset.query, 3 rows", Value::Array(rows), 3),
        ("pool.dataset.query, 1,000 rows", large, LARGE_ROWS),
    ] {
        fake.answer(DATASET_QUERY, reply);
        measure_call(
            &fake,
            label,
            || dataset_call(&client),
            |datasets| assert_dataset_rows(datasets, expected_rows),
        )
        .await?;
    }
    client.close().await;
    peer.await??;
    Ok(())
}

#[tokio::test]
#[ignore = "measurement; run with just bench-driver"]
async fn round_trip_with_large_arguments() -> MeasurementResult {
    let rows = recorded_datasets()?;
    let arguments: Vec<_> = rows.iter().cycle().take(ARGUMENT_ROWS).collect();
    let (fake, client, peer) = connect().await?;
    measure_call(
        &fake,
        &format!(
            "core.ping, {} bytes of arguments",
            serde_json::to_string(&arguments)?.len()
        ),
        || client.call(PING, &arguments).decode::<String>(),
        |pong| assert_ping(pong),
    )
    .await?;
    client.close().await;
    peer.await??;
    Ok(())
}

/// Two recorded scrub events, the last carrying a large result.
fn finished_job(result: Value) -> MeasurementResult<Vec<Value>> {
    let mut frames: Vec<Value> = serde_json::from_str(jobs::SCRUB_25)?;
    frames.drain(1..frames.len().saturating_sub(1));
    *frames
        .last_mut()
        .and_then(|last| last.pointer_mut("/params/fields/result"))
        .ok_or("the scrub recording must end with a result")? = result;
    Ok(frames)
}

#[tokio::test]
#[ignore = "measurement; run with just bench-driver"]
async fn job_with_a_large_result() -> MeasurementResult {
    let frames = finished_job(large_datasets(&recorded_datasets()?))?;
    let (fake, client, peer) = connect().await?;
    fake.answer("core.subscribe", json!("subscription"));
    fake.answer("core.unsubscribe", Value::Null);

    let mut samples = [Duration::ZERO; ITERATIONS];
    for sample in &mut samples {
        jobs::accept(&fake, frames.clone())?;
        let start = Instant::now();
        let mut job = client
            .job(SCRUB, ())
            .decode::<Vec<Dataset>>()
            .start()
            .await?;
        let datasets = job.wait().await;
        *sample = start.elapsed();
        assert_dataset_rows(&datasets?, LARGE_ROWS);
    }
    client.close().await;
    peer.await??;

    print_line(format_args!("job with a {LARGE_ROWS}-row result"));
    print_header();
    print_sample("Start and wait", &mut samples);
    Ok(())
}

async fn paired_ping(client: &Client) -> truenas_core::Result<Duration> {
    // On this current-thread runtime the first polls submit both calls before the driver runs.
    // Queue the dataset request first so the fake sends its reply before the ping reply.
    let mut query = pin!(dataset_call(client).send());
    assert!(poll!(&mut query).is_pending());
    // Leave the datasets undecoded until the ping returns, as if another thread decoded them.
    let (elapsed, pong) = timed_call(ping_call(client)).await?;
    assert_ping(&pong);
    assert_dataset_rows(&query.await?, LARGE_ROWS);
    Ok(elapsed)
}

fn assert_paired_requests(requests: &[Received]) {
    assert_eq!(requests.len(), (ITERATIONS + 1) * 2);
    for pair in requests.as_chunks::<2>().0 {
        assert_matches!(pair, [Received::Text(query), Received::Text(ping)]
            if query["method"] == DATASET_QUERY && ping["method"] == PING);
    }
}

#[tokio::test]
#[ignore = "measurement; run with just bench-driver"]
async fn ping_with_large_reply_in_flight() -> MeasurementResult {
    let (fake, client, peer) = connect().await?;
    fake.answer(DATASET_QUERY, large_datasets(&recorded_datasets()?));

    assert_ping(&ping_call(&client).send().await?);
    let mut alone = [Duration::ZERO; ITERATIONS];
    for sample in &mut alone {
        let (elapsed, pong) = timed_call(ping_call(&client)).await?;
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
