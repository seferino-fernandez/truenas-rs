# truenas-rs

[![crates.io](https://img.shields.io/crates/v/truenas-cli.svg)](https://crates.io/crates/truenas-cli)
[![docs.rs](https://img.shields.io/docsrs/truenas-core)](https://docs.rs/truenas-core)
[![CI](https://github.com/seferino-fernandez/truenas-rs/actions/workflows/pull-request-validation.yml/badge.svg?branch=main)](https://github.com/seferino-fernandez/truenas-rs/actions/workflows/pull-request-validation.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A command-line tool and MCP server for people who run
[TrueNAS](https://www.truenas.com). Manage pools, datasets, snapshots, shares,
services, apps and jobs from the terminal, with table, JSON or CSV output you
can pipe into scripts, or let an LLM client such as Claude work with your NAS
through an MCP server that can be locked to read-only and asks for confirmation
before destructive tools when the client supports it. Use it where you would
otherwise click through the web interface or write WebSocket calls by hand.
Underneath is `truenas-core`, a typed async Rust client you can use on its own.

![truenas showing system status, listing pools and datasets, then creating and deleting a dataset](assets/demo.gif)

**Scope.** Speaks the TrueNAS JSON-RPC API over WebSocket and TLS, with a
username and API key. TrueNAS 25.10.8 is the supported floor and 27.0.0-RC.1 is
tested, both at the pinned API version `v25.10.5`
([release table](COMPATIBILITY.md#truenas-releases-and-the-pinned-api-version)).
Older releases are not supported. The typed commands and tools cover a curated
set of operations, and `truenas call` reaches the other methods. The MCP server
speaks stdio only.

truenas-rs is an unofficial project, not affiliated with or endorsed by
iXsystems, Inc. TrueNAS is a registered mark of iXsystems, Inc.

> **Safety:** a full-admin key can destroy data. Start with a `READONLY_ADMIN`
> key and `--read-only`, and read the [safety model](#safety-model).

## Installation

Install prebuilt binaries with Homebrew (macOS and Linux):

```shell
brew install seferino-fernandez/tools/truenas
brew install seferino-fernandez/tools/truenas-mcp
```

Or with [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall):

```shell
cargo binstall truenas-cli truenas-mcp
```

Or build from [crates.io](https://crates.io):

```shell
cargo install truenas-cli truenas-mcp
```

The `truenas-cli` crate installs the `truenas` binary. Binaries for Linux,
macOS and Windows are also attached to each
[GitHub release](https://github.com/seferino-fernandez/truenas-rs/releases).
The Linux binaries need glibc 2.34 or newer, as in Debian 12, Ubuntu 22.04 and RHEL 9.
To use the library, run `cargo add truenas-core`.

## Quick start

1. In the TrueNAS web interface, make an API key for the user the client will
   log in as. TrueNAS refuses API key login for a user without an
   administrative role. Save the key to a file only you can read.
2. Point the CLI at your system and check that it answers:

   ```shell
   export TRUENAS_BASE_URL=https://nas.example
   export TRUENAS_USERNAME=truenas_admin
   export TRUENAS_API_KEY_FILE=/path/to/truenas-api-key
   truenas status
   ```

3. TrueNAS's default certificate is self-signed, so the first run usually stops
   with an `untrusted certificate` error that prints the certificate's SHA-256
   and SHA-1 fingerprints. Check that it is your server's certificate, then
   trust it by its SHA-256 and run the command again:

   ```shell
   export TRUENAS_TLS_FINGERPRINT=the-sha-256-from-the-error
   truenas status
   truenas pool list
   ```

   With a certificate from your own CA, set `TRUENAS_TLS_CA_FILE` to its PEM
   file instead. With one from a public CA, set neither.

To give Claude Code access to the same system, register `truenas-mcp` with the
same settings, read-only to start with:

```shell
claude mcp add truenas \
  -e TRUENAS_BASE_URL=https://nas.example \
  -e TRUENAS_USERNAME=truenas_admin \
  -e TRUENAS_API_KEY_FILE=/path/to/truenas-api-key \
  -e TRUENAS_TLS_FINGERPRINT=the-sha-256-from-the-error \
  -e TRUENAS_MCP_READ_ONLY=true \
  -- truenas-mcp
```

Drop `TRUENAS_MCP_READ_ONLY` to allow changes. The
[MCP server README](crates/truenas-mcp/README.md#quick-start) covers other
clients. To keep the settings in a file, see [Configuration](#configuration).

**Minimal containers.** With no CA certificates installed and neither
`tls.fingerprint` nor `tls.ca_file` set, connecting fails with "the system trust
store contains no usable root certificates". Install your distribution's
`ca-certificates` package or set `SSL_CERT_FILE` to a PEM file holding the CA.

## Crates

| Crate | Description |
| --- | --- |
| [`truenas-core`](crates/truenas-core/README.md) | Async API client library |
| [`truenas-frontend`](crates/truenas-frontend/README.md) | Internal shared settings, arguments and typed changes for `truenas-cli` and `truenas-mcp` |
| [`truenas-cli`](crates/truenas-cli/README.md) | Terminal CLI (`truenas`) |
| [`truenas-mcp`](crates/truenas-mcp/README.md) | MCP server (`truenas-mcp`) for LLM clients |

## Safety model

- The key's TrueNAS role is the boundary against a determined caller. Run an
  inspection-only agent with `--read-only` and a `READONLY_ADMIN` key.
- In `truenas-mcp`, `--read-only` (or `TRUENAS_MCP_READ_ONLY=true`) is fixed at
  startup, outside the agent's control, hiding and refusing all write and
  destructive tools.
- Confirmation helps catch a slip or a wrong target. In `truenas`, destructive
  commands prompt `[y/N]` at a terminal and require `--yes` non-interactively
  (or `--dry-run` to preview). In `truenas-mcp`, destructive tools ask for
  confirmation when the client supports MCP form elicitation. By default they
  run directly in a client that does not. Set `mcp.confirm_destructive` to
  `"require"` to refuse them there instead.

An abort cannot undo work already done. A running MCP server retains its
authority after you revoke or delete its key, until the connection drops.
Restart the server to end that connection. TrueNAS still lets a
`READONLY_ADMIN` key create, change and delete API keys and file support
tickets. `--read-only` blocks those calls only through `truenas-mcp`.

## Configuration

Both binaries require `base_url`, `username` and `api_key` or `api_key_file`.
Use the browser address with `https://` or `wss://` and no path. TrueNAS would
revoke the key over plain HTTP, including on loopback.

A `config.toml` needs three lines. The binaries look for
`truenas/config.toml` in the system's configuration folder first, then in
`~/.config`:

| System | Configuration folder |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME`, or `~/.config` when that is unset |
| macOS | `~/Library/Application Support` |
| Windows | `%APPDATA%` |

Only the first file found is read. If both exist, a startup warning names the one
that is ignored.

```toml
base_url = "https://nas.example"
username = "truenas_admin"
api_key_file = "/run/secrets/truenas-api-key"
```

The system trust store decides which server certificates are accepted. Set
`tls.ca_file` to a CA PEM file to replace it, or `tls.fingerprint` to the
SHA-256 fingerprint of one certificate. The two are mutually exclusive.

Configuration is layered, highest precedence first:
CLI flag, then `TRUENAS_*` env, then `TRUENAS_*_FILE` env, then `config.toml`, then
built-in defaults. See [`config.toml.example`](config.toml.example) for every setting.
Only the winning layer of a secret is read, so a `*_FILE` behind a higher layer
is never opened. On Unix, either binary warns if the config file or the API key file has group or other permissions.
Mistakes fail at startup: an env value that
does not parse, or is not UTF-8 where the setting is not a path, is an error naming
the variable, a config file named by
`--config` or `TRUENAS_CONFIG` must exist, and a TOML error reports the line and
column without echoing the line.

## Output formats

`truenas` renders records as aligned tables by default (`-o, --output table|json|csv`).
`truenas call` prints raw JSON results and `truenas subscribe` streams NDJSON
(one JSON object per line). Errors are written as plain text to stderr. Color is
controlled by standard environment variables (`NO_COLOR`, `CLICOLOR`,
`CLICOLOR_FORCE`, `TERM=dumb`) and TTY detection.

The [CLI README](crates/truenas-cli/README.md) lists every command, its
confirmation behaviour and the exit codes.

## MCP server

`truenas-mcp` implements MCP **2026-07-28** (`rmcp 3.x`) and exposes 35
`truenas_*` tools to local MCP clients such as Claude Desktop over stdio.
Launch `truenas-mcp` with the connection settings above. It validates them at
startup (exiting `1` on config errors) and logs to stderr. Listing tools works
offline. The first tool call that needs TrueNAS opens the shared connection.

The default response budget is 64 KiB (`65536` bytes) per response payload,
with a 1 KiB minimum; oversized responses fail with `response_too_large` and
narrowing hints rather than truncating data. When the client
supports MCP form elicitation (MCP 2026-07-28 MRTR or the legacy 2025-06-18
form), destructive tools show a preview and ask before sending. The
`mcp.confirm_destructive` setting defaults to `"auto"`, accepts `"require"` to
refuse clients without form elicitation, and accepts `"off"` to send directly.
Results, events, previews and job results retain the values TrueNAS sent. This
client's API key is scrubbed before any error is built.
See the [MCP server README](crates/truenas-mcp/README.md) for tool details.

## Logging and verbosity flag

Both binaries take `-v`/`--verbose` and `-q`/`--quiet` flags, which count from the
built-in default:

| Binary | Default | More | Less |
| --- | --- | --- | --- |
| `truenas` | `error` | `-v` warn, `-vv` info, `-vvv` debug, `-vvvv` trace | `-q` silent |
| `truenas-mcp` | `info` | `-v` debug, `-vv` trace | `-q` warn, `-qq` error, `-qqq` silent |

Level precedence, highest first:

`RUST_LOG`, then `-v`/`-q` (when passed), then `TRUENAS_LOG_LEVEL` / `[log] level`, then the built-in default

An invalid configured level prints a warning and falls back to the built-in
default. An invalid `RUST_LOG`, such as a misspelled level, prints a warning and
is ignored. `RUST_LOG` can set a target-specific level, such as
`RUST_LOG=truenas_core=debug`. Naming another library needs a level too, such as
`RUST_LOG=rustls=debug`.

## Shell completions

The `truenas` CLI supports static completions for bash, elvish, fish, nushell,
powershell, and zsh, plus dynamic completions for every shell except nushell.

**Static** - generate a script once and install it where your shell looks for it:

```shell
truenas completions zsh     > ~/.zsh/completions/_truenas
```

```shell
truenas completions bash    | sudo tee /usr/share/bash-completion/completions/truenas
```

```shell
truenas completions fish    > ~/.config/fish/completions/truenas.fish
```

```shell
truenas completions nushell > ~/.config/nushell/completions/truenas.nu
```

**Dynamic** - let the binary drive completions at runtime via the `COMPLETE`
environment variable. Add one line to your shell startup file:

```shell
echo 'source <(COMPLETE=zsh truenas)'  >> ~/.zshrc
```

```shell
echo 'source <(COMPLETE=bash truenas)' >> ~/.bashrc
```

```shell
echo 'COMPLETE=fish truenas | source'  >> ~/.config/fish/completions/truenas.fish
```

## Man pages

The `truenas` CLI generates ROFF man pages for itself and every subcommand into a
directory (created if missing):

```bash
truenas man ~/.local/share/man/man1
```

## Contributing and security

[CONTRIBUTING.md](CONTRIBUTING.md) covers the toolchain, the `just verify` gate
and the live tests. Report a vulnerability privately as described in
[SECURITY.md](SECURITY.md), not in a public issue.
[COMPATIBILITY.md](COMPATIBILITY.md) says what each release promises.

## License

[MIT](LICENSE)
