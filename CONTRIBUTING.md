# Contributing

Bug reports, fixes and new operations are welcome. For anything larger than a
small fix, open an issue first so the approach can be agreed before you write
it.

## Setup

The toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it on the
first build. The checks also need:

- [`just`](https://github.com/casey/just) to run the recipes in `justfile`;
- [`cargo-nextest`](https://nexte.st), [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny)
  and [`cargo-shear`](https://github.com/Boshen/cargo-shear);
- [`cargo-public-api`](https://github.com/cargo-public-api/cargo-public-api) and
  [`cargo-semver-checks`](https://github.com/obi1kenobi/cargo-semver-checks);
- [`typos`](https://github.com/crate-ci/typos), [`tombi`](https://tombi-toml.github.io/tombi/)
  and [`ast-grep`](https://ast-grep.github.io);
- optionally [`prek`](https://github.com/j178/prek) (`prek install`) to run the
  fast checks from `.pre-commit-config.yaml` on every commit.

Run `just` to list the recipes.

## Before you open a pull request

`just verify` runs the checks CI runs, apart from the duplicate-code check on
pull requests: spelling, TOML and ast-grep rules, formatting, Clippy with
warnings denied, every test with all features, the `truenas-core` tests with
default features, rustdoc, API compatibility, `cargo deny` and `cargo shear`.
Run it locally and make it pass. `just fmt` fixes most formatting and Clippy
findings. CI also runs the tests on macOS and Windows.

Tests run against a fake TrueNAS in `crates/truenas-fake`, so no server is
needed. CLI and tool output is covered by `insta` snapshots: review changed
snapshots with `cargo insta review` and commit them with the change. After a
change to the public API of `truenas-core`, run `just public-api` and commit the
new listing. [COMPATIBILITY.md](COMPATIBILITY.md) says which changes are breaking.

## Adding an operation

`truenas call` and the `truenas_call` tool already reach every method, so add a
typed operation when its output or arguments deserve better than raw JSON. The
NFS share code is a good example to follow.

1. In `crates/truenas-core/src`, add the typed method and its model. Check that
   the method's class in `method_class.rs` is right: `Read`, `Write` or
   `Destructive`. If in doubt, choose the more dangerous one.
2. For a change, declare its arguments once in
   `crates/truenas-frontend/src/changes`. Both binaries use that declaration.
3. Add the command in `crates/truenas-cli/src/commands` and the tool in
   `crates/truenas-mcp/src/tools`.
4. Test the method and both front ends, and add the command and tool to the
   tables in the crate READMEs.

## Live tests

`just live` runs the client against a real TrueNAS system, and `just record`
updates the recorded results. They create and delete datasets, snapshots, shares,
API keys and more, so they only connect to two disposable VMs on fixed loopback
ports. The tooling for those VMs is not in this repository, so
you are not expected to run them. Say in the pull request if your change needs a
live check and a maintainer will run it.

If you try a change on a TrueNAS system of your own, use one whose data you can
afford to lose.

## Commits and releases

Write commit messages and pull request titles as
[Conventional Commits](https://www.conventionalcommits.org) (`feat:`, `fix:`,
`docs:`, `chore:`). release-plz builds the changelog from them and opens the
release pull request, so you don't need to bump versions.

## Security

Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md), not
in an issue.
