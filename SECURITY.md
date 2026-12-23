# Security policy

## Supported versions

Only the latest release of `truenas-core`, `truenas-frontend`, `truenas-cli`
and `truenas-mcp` gets security fixes. Upgrade before reporting if you can.

## Reporting a vulnerability

Report it privately through GitHub:
[open a private security advisory](https://github.com/seferino-fernandez/truenas-rs/security/advisories/new).
Please don't open a public issue, discussion or pull request for it.

Include:

- the affected crate and version, and the TrueNAS version if it matters;
- what an attacker can do, and the steps or input that show it;
- any fix you have in mind.

Remove API keys, hostnames and serial numbers from anything you paste. The fix
and its disclosure are worked out in the advisory. Reporters are credited in the
published advisory unless they ask not to be.

## In scope

- A TrueNAS API key or other configured secret shown in logs, error messages or
  MCP tool results.
- A write or destructive call that `--read-only`, a confirmation prompt or
  `--dry-run` should have stopped.
- A connection that accepts a certificate it should refuse, or that sends the key
  over plain HTTP or to a server other than the configured one.
- A method classed as less dangerous than it is.

The [safety model](README.md#safety-model) lists the limits that are known and
intended.

Vulnerabilities in TrueNAS itself belong to
[iXsystems](https://security.truenas.com).
