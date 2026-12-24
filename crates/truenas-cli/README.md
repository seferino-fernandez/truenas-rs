# truenas-cli

Unofficial terminal CLI for the `TrueNAS` API, built on [truenas-core](https://docs.rs/truenas-core).

The [release table](https://github.com/seferino-fernandez/truenas-rs/blob/main/COMPATIBILITY.md#truenas-releases-and-the-pinned-api-version)
lists `TrueNAS` 25.10.8 as the supported floor and 27.0.0-RC.1 as tested, both
at the pinned API version `v25.10.5`.

## Install

```shell
brew install seferino-fernandez/tools/truenas
# or
cargo binstall truenas-cli
# or
cargo install truenas-cli
```

The crate installs the `truenas` binary. The
[project README](https://github.com/seferino-fernandez/truenas-rs#quick-start)
covers the API key, certificate trust and first run.

## Commands

Every write and destructive command accepts `-n` or `--dry-run` to print its
preview without sending a call. A destructive command shows the preview and
prompts `[y/N]` on stderr when both stdin and stderr are terminals. If either
is not a terminal and `-y` / `--yes` is absent, it refuses to send the call and
exits with code `2` before reading any preview data. Declining the interactive
prompt exits with code `1`. At a terminal, `--yes` prints the destructive
preview and sends the call without asking.

| Command | Method class | Confirmation | `--yes` |
| --- | --- | --- | --- |
| `status` | `read` | Never | Unavailable |
| `whoami` | `read` | Never | Unavailable |
| `system info` | `read` | Never | Unavailable |
| `dataset list` | `read` | Never | Unavailable |
| `dataset create` | `write` | Never | No effect |
| `dataset update` | `destructive` | At a terminal | Skips the prompt |
| `dataset delete` | `destructive` | At a terminal | Skips the prompt |
| `nfs-share list` | `read` | Never | Unavailable |
| `nfs-share create` | `write` | Never | No effect |
| `nfs-share update` | `destructive` | At a terminal | Skips the prompt |
| `nfs-share delete` | `destructive` | At a terminal | Skips the prompt |
| `smb-share list` | `read` | Never | Unavailable |
| `smb-share create` | `write` | Never | No effect |
| `smb-share update` | `destructive` | At a terminal | Skips the prompt |
| `smb-share delete` | `destructive` | At a terminal | Skips the prompt |
| `snapshot list` | `read` | Never | Unavailable |
| `snapshot create` | `write` | Never | No effect |
| `snapshot delete` | `destructive` | At a terminal | Skips the prompt |
| `snapshot rollback` | `destructive` | At a terminal | Skips the prompt |
| `alert list` | `read` | Never | Unavailable |
| `app list` | `read` | Never | Unavailable |
| `disk list` | `read` | Never | Unavailable |
| `update status` | `read` | Never | Unavailable |
| `pool list` | `read` | Never | Unavailable |
| `pool scrub` (with `-o json`, `--no-wait` prints the job id and a successful wait prints `"SUCCESS"`, the final state of the job started by the requested action, including `stop`) | `write` | Never | No effect |
| `service list` | `read` | Never | Unavailable |
| `service start` | `write` | Never | No effect |
| `service stop` | `destructive` | At a terminal | Skips the prompt |
| `service restart` | `destructive` | At a terminal | Skips the prompt |
| `service update` | `write` | Never | No effect |
| `job list` | `read` | Never | Unavailable |
| `job show` | `read` | Never | Unavailable |
| `job abort` | `destructive` | At a terminal | Skips the prompt |
| `job follow` | `read` | Never | Unavailable |
| `call` | Depends on the method | Destructive at a terminal | Skips the destructive prompt |
| `subscribe` | `read` | Never | Unavailable |
| `completions` | Local | Never | Unavailable |
| `man` | Local | Never | Unavailable |

## Output formats and events

`truenas whoami` shows the identity reported at login and connection settings.
`truenas status` is a top-level shortcut for `truenas system info`.

```shell
truenas status
truenas whoami
truenas whoami -o json
truenas pool list -o csv
```

Records render as aligned tables by default (`-o table|json|csv`). Color is
controlled by standard environment variables (`NO_COLOR`, `CLICOLOR`,
`CLICOLOR_FORCE`, `TERM=dumb`) and TTY detection.

`truenas subscribe <event>` streams events with their original fields as NDJSON
(one JSON object per line). A `{"missed": N}` line marks a gap. Press Ctrl-C to
stop, use `--count <n>` to stop after that many events, or use `--for <secs>`
to stop that many seconds after the server acknowledges the subscription. A
mistyped name gives a full-admin key silence. Other keys get a not authorised
error.

## Raw calls

Use `truenas call <METHOD> [ARRAY]` to send a method by name and print the
result as JSON. Pass the positional arguments as one JSON array, omit the
array to use `[]`, or pass `-` to read the array from stdin. Use `--job` for a
method that starts a job. Use `--dry-run` to show the preview without sending
the call.

The method class decides confirmation. The CLI treats an unclassified method as
destructive. For a destructive raw call, `--yes` skips the prompt.

## Exit codes

Errors are written as plain human-readable text to stderr. Events already
streamed by `subscribe` stay on stdout. Running `truenas` with no subcommand
prints short help to stderr and exits with code `2`.

| Code | Meaning |
| --- | --- |
| 0 | Completed successfully, including a closed stdout pipe. |
| 1 | Runtime, configuration, or aborted (declined confirmation) error. |
| 2 | Usage error or non-interactive confirmation refusal (use `--yes` or `--dry-run`). |
| 3 | Check failed. |
| 4 | Queued or still running (wait timeout passed). |
| 130 | Interrupted (`SIGINT`). A job that already started keeps running. |

Code `1` does not say whether a change took effect. When the outcome is unknown,
for example after a timeout or a lost connection, a `hint:` line says to check
the state on `TrueNAS` before trying again.

## Limits

- Confirmation can catch a wrong target or a slip by a person or an agent.
  A prompt response or `--yes` cannot prove a person approved the call.
- `truenas job abort` asks `TrueNAS` to abort the job. Work already done
  stays done, and the job may carry on.
- After the CLI run that started a job exits, only a full-admin key can see,
  follow or abort that job. The same applies whenever the starting connection
  drops. `truenas job follow` requires a job that sends events.
- The `TrueNAS` login limit caps the CLI at about 20 runs per minute from
  one address.
- On release 27 at the pinned API version, even `truenas call` cannot
  reach the 106 methods absent from 25.10.8. Override `api_version`, for
  example with `--api-version`, to reach them.
- A raw call to `pool.export` gets the same single yes-or-no prompt as
  `truenas snapshot delete` at a terminal. The key's role limits what can be sent
  successfully.
- A CLI preview shows the state at the time it was taken. Sending proceeds
  without another check of that state.

## Configuration

Config file default location: `truenas/config.toml` in the system's configuration
folder, then in `~/.config` (override with `--config <PATH>` or `TRUENAS_CONFIG`).
The [main README](https://github.com/seferino-fernandez/truenas-rs#configuration) lists
the folder for each system.

Resolution precedence (highest first): CLI flag, then `TRUENAS_*` env, then `TRUENAS_*_FILE` env, then `config.toml`, then built-in defaults.

| Flag / Env | Description |
| --- | --- |
| `--base-url` / `TRUENAS_BASE_URL` | Required `TrueNAS` browser address (`https://` or `wss://`, without a path). |
| `--username` / `TRUENAS_USERNAME` | Required login username. |
| `--api-version` / `TRUENAS_API_VERSION` | Exact version or `current`. Defaults to the pinned API version. |
| `--tls-ca-file` / `TRUENAS_TLS_CA_FILE` | CA file. Mutually exclusive with `tls.fingerprint`. |
| `--tls-fingerprint` / `TRUENAS_TLS_FINGERPRINT` | Trusted SHA-256 certificate fingerprint. |
| `--connect-timeout` / `TRUENAS_TIMEOUTS_CONNECT_SECS` | Connection timeout in seconds. Minimum 1. Defaults to 10. |
| `--call-timeout` / `TRUENAS_TIMEOUTS_CALL_SECS` | Call timeout in seconds. Minimum 1. Defaults to 60. |
| `--api-key` / `TRUENAS_API_KEY` | Required WebSocket login key, unless supplied by file. Visible in process listings; prefer env or file. |
| `TRUENAS_API_KEY_FILE` | Path to a file containing the API key. |
| `--config` / `TRUENAS_CONFIG` | Path to `config.toml`. |
| `TRUENAS_LOG_LEVEL` | Log level: `trace`, `debug`, `info`, `warn`, `error`, `off` (default: `error`). |

Prefer `TRUENAS_API_KEY`, `TRUENAS_API_KEY_FILE`, or `config.toml` over `--api-key`
to avoid exposing the key in process listings (e.g. `ps`).

Unknown keys stop startup. File diagnostics give the location and expected setting without quoting its value. The CA file is read during settings resolution.

See [config.toml.example](https://github.com/seferino-fernandez/truenas-rs/blob/main/config.toml.example) for all fields and defaults.
