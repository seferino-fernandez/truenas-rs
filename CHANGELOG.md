# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0](https://github.com/seferino-fernandez/truenas-rs/compare/v0.1.0...v0.2.0) - 2026-12-25

### Added

- let query errors convert into the crate error
- [**breaking**] name the method and field in an unexpected response
- [**breaking**] give job and share ids their own types
- publish the default timeouts as constants

### Fixed

- *(cli)* explain -v and -q in the help
- put disks of unknown size last and sort by model
- make error messages say what happened
- report unreadable settings, ignored config files and a bad RUST_LOG
- refuse methods that write or send data out in read-only mode
- warn about an unused decision or subscription
- [**breaking**] stop reading scrub actions and share types from JSON
- keep secrets out of the logs and decode each reply once ([#2](https://github.com/seferino-fernandez/truenas-rs/pull/2))
- warn against sending a change again when its reply cannot be read

### Other

- let the tests run on Windows
- share helpers instead of repeating them
- describe what read-only mode allows, and drop exit code 3
- close gaps in the change and cleanup tests
- print the value when a match assertion fails
- remove small leftovers
- cover every place that masks the API key
- record log events that another thread reaches first
- send call arguments without copying them first
