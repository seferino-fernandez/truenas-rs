# truenas-mcp

Unofficial MCP server exposing the `TrueNAS` API as tools for LLM clients.

The supported floor is `TrueNAS` 25.10.8, as listed in the
[release table](https://github.com/seferino-fernandez/truenas-rs/blob/main/COMPATIBILITY.md#truenas-releases-and-the-pinned-api-version).
The server uses the pinned API version `v25.10.5` on both the floor and
the tested release, 27.0.0-RC.1.

The server uses [truenas-core](https://docs.rs/truenas-core) and `rmcp` 3.x.
It implements MCP 2026-07-28 and negotiates earlier revisions supported by
`rmcp`.

## Quick start

Install the binary with one of these:

```shell
brew install seferino-fernandez/tools/truenas-mcp
# or
cargo binstall truenas-mcp
# or
cargo install truenas-mcp
```

In a local MCP client such as Claude Desktop, configure the server over stdio.
In this example, replace the address, username and key file path with your own.
If the client does not search your `PATH`, give `command` as an absolute path.

```json
{
  "mcpServers": {
    "truenas-local": {
      "command": "truenas-mcp",
      "args": ["--read-only"],
      "env": {
        "TRUENAS_BASE_URL": "https://nas.example",
        "TRUENAS_USERNAME": "truenas_admin",
        "TRUENAS_API_KEY_FILE": "/run/secrets/truenas-api-key"
      }
    }
  }
}
```

For Claude Code and for certificate trust, see the [quick start in the project README](https://github.com/seferino-fernandez/truenas-rs#quick-start).

## Read-only mode and confirmation

For read-only inspection, pass `--read-only` (or set `TRUENAS_MCP_READ_ONLY=true`
/ `[mcp] read_only = true`) and use a `READONLY_ADMIN` key.

- The key's `TrueNAS` role limits what a determined caller can do.
- Read-only mode is fixed at startup, outside the agent's control. It defaults
  to `false` (all tools advertised). When enabled, the server leaves write and
  destructive tools out of `tools/list` and refuses them if called.
  `truenas_call` is always listed and enforces the method's class.
- Confirmation catches slips and wrong targets before destructive operations.

When the client supports MCP form elicitation (MCP 2026-07-28 MRTR or the legacy
2025-06-18 form), a destructive tool shows a preview and asks before sending. Set `mcp.confirm_destructive` (or
`TRUENAS_MCP_CONFIRM_DESTRUCTIVE`) to one of these values:

- `"auto"` (default): prompts via form elicitation when the client supports it,
  and executes directly otherwise.
- `"require"`: requires form elicitation and returns a `confirmation_required`
  error if the client cannot be prompted.
- `"off"`: sends directly without prompting.

## Logging verbosity

`-v`/`--verbose` and `-q`/`--quiet` count from the default level, `info` (`-v` debug,
`-vv` trace; `-q` warn, `-qq` error, `-qqq` silent). Level precedence, highest first:

`RUST_LOG`, then `-v`/`-q` (when passed), then `TRUENAS_LOG_LEVEL` / config `log.level`, then the default (`info`)

So `truenas-mcp -q` quiets a run without touching config, while
config / `TRUENAS_LOG_LEVEL` still apply when no flag is given. An invalid
configured level prints a warning and falls back to `info`. An invalid `RUST_LOG`,
such as a misspelled level, prints a warning and is ignored. Naming another library
needs a level too, such as `RUST_LOG=rustls=debug`. At every verbosity the server
suppresses the library events that print whole WebSocket frames or MCP
messages, so the login key, call arguments and results stay out of the logs.

## Tools

The server checks connection settings at startup (exiting `1` on config errors).
Listing tools works offline. The first tool call that needs `TrueNAS` opens a
connection and logs in. Later calls reuse the connection.

At startup, the server builds its MCP instructions from the effective
`read_only` mode and `mcp.confirm_destructive` setting.

| Tool | Description | Read-only |
| --- | --- | --- |
| `truenas_abort_job` | Request a job abort. Work may continue or be left partly done | No |
| `truenas_call` | Send a named method with positional JSON arguments, or preview it with `dry_run`. Job methods return an id immediately for `truenas_follow_job` | When read-only |
| `truenas_create_dataset` | Create a filesystem dataset and return its record | No |
| `truenas_create_nfs_share` | Share a directory over NFS and report whether the NFS service is running | No |
| `truenas_create_smb_share` | Share a directory over SMB and report whether the SMB service is running | No |
| `truenas_create_snapshot` | Create a named snapshot and return its properties | No |
| `truenas_delete_dataset` | Destroy a dataset and optionally its descendants and snapshots | No |
| `truenas_delete_nfs_share` | Remove an NFS share and preserve its directory | No |
| `truenas_delete_smb_share` | Remove an SMB share and preserve its directory | No |
| `truenas_delete_snapshot` | Delete a snapshot | No |
| `truenas_describe_method` | Read a method's argument schema, job flag and client-assigned class, with the described and configured API versions | Yes |
| `truenas_follow_job` | Follow a job by id for up to `wait_secs` (default 20, maximum 300) and return its progress and any final result or error | Yes |
| `truenas_get_job` | Read a visible job by id, including its progress and result | Yes |
| `truenas_get_system_info` | Read release, clock, memory and processor load | Yes |
| `truenas_get_update_status` | Read the update check code and available version | Yes |
| `truenas_list_alerts` | List system alerts | Yes |
| `truenas_list_apps` | List installed apps with filters, sorting and pagination | Yes |
| `truenas_list_datasets` | List filesystem and volume space, quotas, encryption and properties with filters, sorting and pagination | Yes |
| `truenas_list_disks` | List disk capacity, identity and pool membership with filters, sorting and pagination | Yes |
| `truenas_list_jobs` | List visible jobs with filters, sorting and pagination. Once the starting connection closes, only a full-admin key can see, follow or abort its jobs | Yes |
| `truenas_list_nfs_shares` | List NFS shares and filter by whole network or host members | Yes |
| `truenas_list_pools` | List pool health, capacity and scan progress. Filter by printed fields, sort by name or id, and page with limit and offset | Yes |
| `truenas_list_services` | List services, their runtime state and boot settings | Yes |
| `truenas_list_smb_shares` | List shared directories and their access settings | Yes |
| `truenas_list_snapshots` | List snapshots, their creation times and space usage, optionally selecting one dataset | Yes |
| `truenas_restart_service` | Restart a service and return its current record | No |
| `truenas_rollback_snapshot` | Roll a dataset back to a snapshot | No |
| `truenas_scrub_pool` | Start, pause or stop a pool scrub and return its job ID for `truenas_follow_job` | No |
| `truenas_start_service` | Start a service and return its current record | No |
| `truenas_stop_service` | Stop a service and return its current record | No |
| `truenas_update_dataset` | Change dataset properties and return its record | No |
| `truenas_update_nfs_share` | Change whether an NFS share is enabled or read-only, or edit its comment | No |
| `truenas_update_service` | Set whether a service starts at boot and return its current record | No |
| `truenas_update_smb_share` | Change SMB share access settings or its comment | No |
| `truenas_whoami` | Show login identity, read-only mode, connection settings and confirmation policy | Yes |

The server checks the method's class against `read_only` before previewing
or sending. Methods with no known class are treated as destructive.
Check the preview before accepting. On MCP 2026-07-28, reply with the same
arguments, the returned request state and the answer. Older clients use legacy
form elicitation (`elicitation/create`). With `require` and no form elicitation,
the server returns a `confirmation_required` error before reading preview data.

A sent call returns JSON text with `status: done`, its result and notes. A dry
run returns `status: preview` and the library's preview. Errors are returned as
redacted plain text (`<kind>: <message>` with `hint:` and context lines). This
client's API key is scrubbed before any error is built.

The response budget (`mcp.max_response_bytes`, default 65,536 bytes / 64 KiB)
caps the serialized response payload. An oversized result returns a
`response_too_large` error with narrowing hints instead of truncating data. If
a write or destructive call completed before its response exceeded the budget,
the error says so and advises not to resend it.

## Comparison with the upstream server

| Server | Tools |
| --- | --- |
| This project | One typed tool per method in the typed slice, sharing the CLI and library's method names, classes and previews. A raw `truenas_call` reaches other methods. Lists backed by a query have filters. Offers `truenas_describe_method`, `--read-only` mode, form-elicitation confirmation, and progress notifications from `truenas_follow_job` when the client supplies a progress token. |
| Upstream | Task-shaped tools for apps, updates, replication, directory services and a health summary, maintained by `TrueNAS`. |

You can run both servers together. They share nothing. Both binaries are named
`truenas-mcp`, so give each its own server name in the MCP client configuration
and its own API key.

## Limits

- A running server keeps its authority after its API key is revoked or deleted
  until its connection drops. Restart the MCP server to end that connection.
- `TrueNAS` still allows a `READONLY_ADMIN` key to create, change and delete
  API keys and file support tickets. `--read-only` blocks these calls only when
  they come through this server.
- `--read-only` stops changes. It does not hide secrets. Through `truenas_call`,
  `system.advanced.sed_global_password` returns the global password for
  self-encrypting drives, `vm.get_display_devices` returns display passwords, and
  `api_key.my_keys` returns key hashes. `TrueNAS` masks these values unless the
  key is a full admin or has the matching write role, so give an inspection-only
  agent a `READONLY_ADMIN` key. `tn_connect.get_registration_uri` returns the
  `TrueNAS` Connect claim token unmasked to any key that may call it.
- Some reads make `TrueNAS` do work of its own. `truenas_get_update_status`,
  `update.available_versions` and `update.profile_choices` ask the update server.
  `app.available`, `app.latest`, `app.similar` and `catalog.apps` may sync the app
  catalogue. `app.image.dockerhub_rate_limit` asks Docker Hub, and
  `virt.instance.image_choices` asks `images.linuxcontainers.org`. `cloud_backup.list_snapshots`
  and `cloud_backup.list_snapshot_directory` read the configured backup
  repository. `user.get_next_uid` and `group.get_next_gid` reserve the id they
  return for an hour. `sharing.smb.getacl` adds an entry to the audit log.
  `fcport.status` may load a kernel module, and some `vm` reads may start the
  virtualization service. A read can also save a value that was never set:
  `update.config` saves the update profile and `systemdataset.config` an id for the
  system dataset. `--read-only` allows all of these.
- `truenas_abort_job` cannot undo work already done. A job may continue or
  leave partial changes.
- Only a full-admin key can see, follow or abort a job after the connection
  that started it closes. `truenas_follow_job` requires the job to emit events.
- With the pinned API version on release 27, methods missing from 25.10.8 stay
  out of reach even through `truenas_call`. Override `api_version` to reach them.
- When the client supports confirmation, a raw call to `pool.export` gets the same single
  yes-or-no decision as `truenas_delete_snapshot`.
- A tool preview describes the state when it was taken. The server sends
  the previewed call without rechecking that state.

## Shell completions

`truenas-mcp` supports static completions for bash, elvish, fish, nushell,
powershell, and zsh, plus dynamic completions for every shell except nushell.

Static: generate a script and install it where your shell looks for it

```shell
truenas-mcp completions zsh > ~/.zsh/completions/_truenas-mcp
```

```shell
truenas-mcp completions nushell > ~/.config/nushell/completions/truenas-mcp.nu
```

Dynamic: let the binary drive completions at runtime (re-source after upgrades)

```shell
echo 'source <(COMPLETE=zsh truenas-mcp)' >> ~/.zshrc
```

Running `truenas-mcp` with no subcommand still starts the server as usual.

## Man pages

Generate ROFF man pages for the server and every subcommand into a directory
(created if missing):

```shell
truenas-mcp man ./man
man -l ./man/truenas-mcp.1
```

## Configuration

Config file default: `truenas/config.toml` in the system's configuration folder, then
in `~/.config` (or `--config` / `TRUENAS_CONFIG`). The
[main README](https://github.com/seferino-fernandez/truenas-rs#configuration) lists the
folder for each system. A file named by `--config` or `TRUENAS_CONFIG` must exist; the default may be
absent.

Each setting comes from the highest layer that sets it: CLI flag, then
`TRUENAS_*` env, then `TRUENAS_*_FILE` env, then `config.toml`. A secret's lower
layers are never read. A value that does not parse fails at startup naming its
source: an env var by name and raw value, a TOML key by file, line and
column (the offending line is never echoed, since it may hold a secret).

| Variable / Flag | Description |
| --- | --- |
| `TRUENAS_BASE_URL` / `--base-url` | Required `TrueNAS` browser address (`https://` or `wss://`, without a path). |
| `TRUENAS_USERNAME` / `--username` | Required login username. |
| `TRUENAS_API_VERSION` / `--api-version` | Exact version or `current`. Defaults to the pinned API version. |
| `TRUENAS_MCP_READ_ONLY` / `--read-only` | Expose only read-only tools and refuse write/destructive calls. Defaults to `false`. |
| `TRUENAS_TLS_CA_FILE` / `--tls-ca-file` | CA file. Mutually exclusive with `tls.fingerprint`. |
| `TRUENAS_TLS_FINGERPRINT` / `--tls-fingerprint` | Trusted SHA-256 certificate fingerprint. |
| `TRUENAS_TIMEOUTS_CONNECT_SECS` / `--connect-timeout` | Connection timeout in seconds. Minimum 1. Defaults to 10. |
| `TRUENAS_TIMEOUTS_CALL_SECS` / `--call-timeout` | Call timeout in seconds. Minimum 1. Defaults to 60. |
| `TRUENAS_API_KEY` / `--api-key` | Required WebSocket login key, unless supplied by file. Visible in process listings; prefer env or file. |
| `TRUENAS_API_KEY_FILE` | Path to the login key file. |
| `TRUENAS_MCP_CONFIRM_DESTRUCTIVE` | `mcp.confirm_destructive` accepts `"auto"` (default), `"require"`, or `"off"`. |
| `TRUENAS_MCP_MAX_RESPONSE_BYTES` | `mcp.max_response_bytes` caps one response payload. Minimum 1 KiB (1,024 bytes), default 64 KiB (65,536 bytes). |

Unknown keys stop startup. File diagnostics give the location and expected setting without quoting its value. The CA file is read during settings resolution.

See [config.toml.example](https://github.com/seferino-fernandez/truenas-rs/blob/main/config.toml.example) for all available fields.
