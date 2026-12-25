# Compatibility

## TrueNAS releases and the pinned API version

| TrueNAS release | Status | Pinned API version |
| --- | --- | --- |
| 25.10.8 | Supported (the floor) | `v25.10.5` |
| 27.0.0-RC.1 | Tested | `v25.10.5` |

A supported release is a stable release the project is tested against and promises to work with. A tested release is one the live tests are run against. Release candidates and nightlies are never supported. Earlier 25.10 releases are unsupported. Support for 27.0.0 requires the stable release to ship and the live tests to pass on it.

The pinned API version is the newest the floor serves. It stays at `v25.10.5` while 25.10 is supported, including after 27 is added, and can move only when the floor moves. The project supports every release train with a release that upstream's Software Status page currently recommends and drops a train only after upstream stops recommending it. Moving the floor requires a breaking release and a changelog entry.

The client builds `/api/v25.10.5` by default. Set `api_version` to an exact version such as `v27.0.0` or to `current` to use `/api/v27.0.0` or `/api/current`, respectively. There is no ceiling. The client connects to any release that serves the requested API version and makes no release check after a successful handshake. If the handshake returns `404`, the client makes one unauthenticated `GET /api/versions` over the same TLS connector and trust. It returns an "API version not served" error naming the requested version and, when the lookup succeeds, the versions TrueNAS serves. If the lookup fails, the error says the address may not be a TrueNAS API and leaves out the list of served versions.

TrueNAS adapts call arguments and results to the requested API version. Events, job results and the inner results of `core.bulk` arrive in the release's own shape. Where bad job arguments fail can also vary by release. One library error reports "method unavailable" for both `-32001` with `ENOMETHOD` (a method newer than the requested API version) and bare `-32601` (a deleted or unknown method). The error retains the original code.

## Known differences on tested releases

1. On 27, `docker.update` fails at the pinned API version. Choose the apps pool in the web interface or use `truenas call docker.update … --api-version v27.0.0`.
2. On 27, a dataset created without a comment reports `INHERIT` as its comment. The client shows what TrueNAS reports. Revisit this difference when 27.0.0 ships.

## The version number

The project follows Cargo's rules for `0.x`. For example, `0.1.3` to `0.2.0` is a breaking release and `0.1.3` to `0.1.4` is a compatible release. The promise takes effect with the first `v0.1.0` tag, whether published or unpublished.

`truenas-core`, `truenas-frontend`, `truenas-cli` and `truenas-mcp` share one version and release together. Each binary depends on the shared crates at exactly its own version. A break in a public interface requires a breaking release of all four. The shared front-end crate makes no compatibility promise of its own. Fixes go only to the newest release. Before 1.0 there is no deprecation period.

## What the promise covers

The promise applies to supported releases at the pinned API version. With an `api_version` override or on an unsupported release, raw calls are available and typed calls run without a compatibility promise. For events and job results, the sole promise is that unknown keys are ignored.

### Library Rust API

Cargo's ordinary semantic versioning rules apply to the public Rust API of `truenas-core`, including feature names and the major versions of public dependencies. Every public enum, and every public struct with public fields, is `#[non_exhaustive]`. No enum variant is. Adding a variant to a public enum, a field to a public struct or a setter is compatible, as is naming a value that previously arrived as `Other(String)`. Adding, removing or changing a field of an existing enum variant, whether a struct or a tuple variant, is a breaking change.

Library callers cannot construct the public structs with struct literals. Use a wildcard arm on every match and avoid matching on the contents of `Other`. Patterns may destructure a variant's fields. Ending such a pattern with `..`, as in `Error::ConnectionLost { job, .. }` or `Error::Connection(context, ..)`, keeps it compiling when a breaking release adds a field.

Job, NFS share and SMB share ids are separate types, so one cannot be passed where another is expected. They read and print as plain numbers.

Every typed result and event ignores keys it does not model. No result type denies unknown fields. A field that any supported release omits is an `Option`. An enum that mirrors TrueNAS values has an `Other(String)` variant.

### Five behaviours

1. A call is never replayed after a lost connection.
2. The call previewed is the call sent.
3. The library never refuses a call based on its method class.
4. This client's API key is removed before an error is built.
5. Subscriptions and followed jobs end with the connection and are never restarted.

### CLI

The promise covers command and flag names, the shape of `-o json` output, the meanings of existing exit codes, `--filter` and `--sort` names, configuration keys and environment variable names. Errors are plain text on stderr. Scripts should test the exit code, not the text.

### MCP server

The promise covers tool names, argument names, the `status` envelope and its two values (`done` and `preview`), the keys of JSON results, which may gain fields, and in errors the leading `kind` value and the `change_sent: true` and `outcome_unknown: true` lines, which are kept when a long error is shortened. Annotations follow the method class.

### Outside the promise

Wording in every crate is outside the promise. This includes error text, preview sentences, messages, hints, table layout, column choice, progress output, help text, man pages, instructions, tool titles, descriptions and `notes`. TrueNAS provides the output of `method_describe`, which is also outside the promise.

## What kind of release a change needs

- Additions are compatible. These include a new key in a record, a new `kind` or exit code, and a new command, flag, tool or optional argument. In scripts, ignore unknown keys and treat an unknown `kind` or non-zero exit code as a plain failure.
- Moving the pinned API version always requires a breaking release of all four crates, even when the Rust signatures stay the same. Moving the floor also requires a breaking release.
- Changing a typed field's type requires a breaking release, including changing it to an `Option`.
- Adding, removing or changing a field of an existing enum variant requires a breaking release. This applies to struct variants such as `Error::ConnectionLost` and to tuple variants such as `LoginFailure::Other`.
- Adding a supported release is compatible when the existing types fit it. If the existing types do not fit, adding it requires a breaking release.
- A typed method that TrueNAS removes stays in the typed slice while any supported release still has it. Calls return "method unavailable" where it is gone. Removing the typed method requires a breaking release.
- A method class or safety default may tighten in any release and can loosen only in a breaking release. Assigning a class to a previously unknown method counts as loosening. The safety defaults are `read_only`, `confirm_destructive` and TLS trust. The changelog records changes in either direction.
- Tuning defaults may change in any release with a changelog entry. This applies to `limit`, `max_response_bytes`, `wait_secs`, the `[timeouts]` defaults, the 20 calls in flight and the ping interval.
- Safety tightening is the sole exception that can break a caller in a compatible release. A typed field whose type proves wrong against a real TrueNAS system or a security fix that needs a signature change requires an immediate breaking release. A fix that brings behaviour into line with the documentation is compatible.

## Minimum Rust version

The minimum Rust version is the pinned toolchain, currently Rust 1.100. `rust-version` in `Cargo.toml` and the channel in `rust-toolchain.toml` stay equal and rise only in a breaking release.

## Compatibility checks in `just verify`

`just compatibility` runs locally inside `just verify` and in the full-history CI job. It runs `cargo semver-checks` on `truenas-core` against the newest release tag, with `--only-explicit-features --features schema`. It selects the tag with `git describe --tags --abbrev=0 --match 'v*' --exclude '*-*'`. When a commit since that tag is marked as breaking with `!`, the next release may break the API, so the comparison allows breaks. In a complete clone with no such tag, it skips the check with a message. In a shallow clone, it fails and says to fetch history.

The gate also requires regenerating and comparing the checked-in listing at `crates/truenas-core/public-api.txt`. Regenerate it with `just public-api` after an API change. The listing covers the `schema` feature. It produces the listing on the pinned stable toolchain in two steps:

```sh
RUSTC_BOOTSTRAP=1 cargo +<pinned> rustdoc --lib --features schema -- -Z unstable-options --output-format json
cargo public-api --rustdoc-json <file> -ss
```

The `-ss` option leaves out blanket and auto-trait implementations. If the stable route fails or a later toolchain refuses the override, the two commands move to one pinned nightly named in the `justfile` and used only for these commands.

An allow-list test fails if any line of the listing names a crate outside `std`, `core`, `alloc`, `serde`, `serde_core`, `serde_json`, `futures_core`, `schemars`, `secrecy` and `zeroize`. The rest of the promise is checked by reviewing diffs of the checked-in golden files, the lists of derived and reviewed reads and the schema snapshot.
