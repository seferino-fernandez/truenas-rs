# truenas-frontend

Internal shared frontend crate for `truenas-cli` and `truenas-mcp`.

It resolves configuration (config file, environment variables, CLI flags),
declares each typed write method's arguments, and owns shared typed-change
execution, post-send read-backs, notes and outcomes. It is published solely to
support `truenas-cli` and `truenas-mcp` in lockstep and makes no standalone
compatibility promise of its own.
