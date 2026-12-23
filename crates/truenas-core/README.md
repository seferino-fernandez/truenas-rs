# truenas-core

Unofficial async Rust client for the `TrueNAS` JSON-RPC API over WebSocket.
The CLI and MCP server share its typed methods, raw calls and errors.

`TrueNAS` 25.10.8 is the supported floor in the
[release table](https://github.com/seferino-fernandez/truenas-rs/blob/main/COMPATIBILITY.md#truenas-releases-and-the-pinned-api-version).
The pinned API version is `v25.10.5` on the floor and on the tested release,
27.0.0-RC.1.

## Quick start

Pass the browser address, the username and the user's API key (or build from a
[`Config`](https://docs.rs/truenas-core/latest/truenas_core/struct.Config.html)
via `Client::from_config`). Connecting opens a TLS connection and logs in.

```rust,no_run
use truenas_core::Client;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("TRUENAS_API_KEY")?;
    let client = Client::builder("https://nas.example", "admin", key)
        .connect()
        .await?;
    let info = client.system().info().await?;
    println!("{}", info.version);
    client.close().await;
    Ok(())
}
```

Use an address with `https://` or `wss://` and no path. Select trust and timeouts with the builder. For a failed call, `Error::public_message()` and `Error::report()` return user-safe, redacted diagnostics. The server's reason is bounded to 8 KiB, with the client's API key and the traceback removed.

## Reads and changes

Await a read directly or end a query with `all()`, `first()` or `count()`.
A change produces a `Call` or `JobCall`. For example, use
`client.datasets().create(NewDataset::new("tank/scratch"))` to build a `Call`,
inspect its class with `class()` and its preview with `preview().await?`,
then consume that same call with `send().await?` to send it.

Build an `access::Policy` from the highest permitted `MethodClass`,
`Confirmation` policy (`Auto`, `Require`, or `Off`), `.dry_run(...)` and
`.can_prompt(...)`, then call `policy.decide(call).await?`. It consumes the
call, drops it on `Decision::PreviewOnly`, and returns the call (plus any
preview) on `Decision::Prompt` or `Decision::Send`.
For jobs, `start_only().await?` returns the accepted id immediately.

## Raw calls

Use `Client::call` for any other method and `Client::job` for a job method.
Pass positional arguments that serialize as a JSON array, or `()` for no
arguments. For example, `client.call("system.version", ())` builds a raw call.
Use `Call::decode` to decode into your own type or `Call::raw` to keep the
whole JSON result of a typed call.

## Typed areas

| Area | Client method |
| --- | --- |
| System | `system()` |
| Alerts | `alerts()` |
| Disks | `disks()` |
| Apps | `apps()` |
| Updates | `updates()` |
| Pools | `pools()` |
| Services | `services()` |
| Datasets | `datasets()` |
| Snapshots | `snapshots()` |
| SMB shares | `smb_shares()` |
| NFS shares | `nfs_shares()` |
| Jobs | `jobs()` |

In the Rust documentation, search for a method by its `TrueNAS` name, such as
`pool.dataset.delete`.

## Jobs

`JobCall::start` returns a `JobHandle` when the job can be followed.
`JobCall::run` starts the job and waits for its result. Read the latest report
with `JobHandle::progress` or the outcome with `JobHandle::wait`. A timeout on
`wait()` stops the wait and leaves the job running. Use `Jobs::follow` to
attach by job ID.

## Events

`Client::subscribe` sends the event name as written. A mistyped name delivers
nothing with a full-admin key and is refused with other keys. Subscribe
before reading the state and read it again after `Delivery::Missed`. A lost
connection ends subscriptions and job follows. Reconnect and subscribe or
follow again explicitly.

## What you need

- A Tokio runtime. Public signatures use no Tokio types.
- A TLS connection, an API key and the key's username.
- Cargo features are off by default. Enable `schema` for
  `schemars::JsonSchema` on public models.

## Logging

Keep the `tungstenite` log target below `TRACE`. At `TRACE` it logs frames
in hex, including the login frame with the API key, directly from the transport.

## Limits

- Sending the call built by `JobHandle::abort` asks `TrueNAS` to abort.
  It cannot undo work already done, and work may continue.
- When a job's starting connection is gone, only a full-admin key can
  see, follow or abort it through `Client::jobs`.
- Following a job requires it to emit events.
- On release 27 at the pinned API version, even `Client::call` cannot reach
  the 106 methods absent from 25.10.8. To call them, override `api_version`
  in the configuration or choose another version with `ApiVersion`.
- A preview reflects the state when it was taken. Sending the call does not
  recheck that state.

## Results and error text

Results, events and job results retain the values sent by TrueNAS. Previews
show the arguments that will be sent, including literal `********` values.

This client's API key is removed before an error is built. Raw, JSON-escaped and form-encoded
occurrences become `********`, including in redirect targets and error details.
TrueNAS supplies the rest of the reason. The client drops the traceback and
keeps `extra` available through its accessor.

## License

[MIT](https://github.com/seferino-fernandez/truenas-rs/blob/main/LICENSE)
