default:
    @just --list

# Full gate: everything CI checks except the PR-only duplicate check and the macOS and Windows tests
verify:
    just hygiene
    cargo fmt --all --check
    cargo check --locked --workspace
    cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
    just test
    just doc
    just compatibility
    cargo deny check
    cargo shear

# Run the release comparison, API listing comparison and dependency allow-list
compatibility: semver-check _check-public-api
    cargo test --locked -p truenas-core --test public_api

# Compare the library with the most recent reachable release
semver-check:
    @shallow=$(git rev-parse --is-shallow-repository) && if [ "$shallow" = true ]; then \
        echo "Shallow clone: fetch history and tags with git fetch --unshallow --tags." >&2; exit 1; \
    fi
    @if tag=$(git describe --tags --abbrev=0 --match 'v*' --exclude '*-*' 2>/dev/null); then \
        if git log --format=%s "$tag..HEAD" | grep -Eq '^[a-z]+(\([^)]*\))?!:'; then \
            echo "A commit since $tag is marked as breaking, so the next release may break the API."; \
            set -- --release-type major; \
        fi; \
        cargo semver-checks check-release -p truenas-core --baseline-rev "$tag" --only-explicit-features --features schema "$@"; \
    else \
        echo "No release tag in this complete clone. Skipping cargo semver-checks."; \
    fi

api_listing := "crates/truenas-core/public-api.txt"
generated_listing := "target/doc/truenas-core-public-api.txt"

# Regenerate the checked-in listing after changing the library API
public-api: _render-public-api
    cp {{generated_listing}} {{api_listing}}

_check-public-api: _render-public-api
    diff -u {{api_listing}} {{generated_listing}}

_render-public-api:
    toolchain=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml) && \
    RUSTC_BOOTSTRAP=1 cargo "+${toolchain:?missing toolchain channel}" rustdoc --locked -p truenas-core --lib --features schema --target-dir target -- -Z unstable-options --output-format json && \
    cargo "+$toolchain" public-api --rustdoc-json target/doc/truenas_core.json -ss --color never > {{generated_listing}}

# Spelling, TOML formatting and lint, and ast-grep rules
hygiene:
    typos
    tombi format --check
    tombi lint --error-on-warnings
    ast-grep scan . .github
    ast-grep test

# Run all tests: all features, truenas-core with default features, and doctests
test:
    cargo nextest run --all-targets --all-features
    cargo nextest run -p truenas-core
    cargo test --doc --all-features

# Measure call costs and ping latency against a loopback TrueNAS fake
bench-driver:
    cargo test --locked --release -p truenas-core --test driver_cost -- --ignored --nocapture --test-threads=1

# Build API docs, failing on rustdoc warnings
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features

# Generate and open the project's API documentation in a browser
docs-open:
    cargo doc --open

live_tests := "cargo test --locked -p truenas-core --test live -- --ignored"

# Run the live client suite against a local VM from ~/vms/truenas-rs (tn2510 or tn27)
live $LIVE_VM:
    {{live_tests}} --test-threads=8

# Record real typed results from a local VM in ~/vms/truenas-rs, optionally selecting a test
record $LIVE_VM $LIVE_RECORD="":
    @if [ -n "$LIVE_RECORD" ]; then \
        {{live_tests}} --list -- "$LIVE_RECORD" | grep -q ': test$' || \
            { echo "No live test matches $LIVE_RECORD" >&2; exit 1; }; \
    fi
    {{live_tests}} --test-threads=1 -- "$LIVE_RECORD"

# Capture the pinned API structure from the local floor VM in ~/vms/truenas-rs (tn2510)
snapshot $SNAPSHOT_VM:
    cargo run --quiet --locked -p truenas-schema-snapshot -- "$SNAPSHOT_VM"

# Lint the code with Clippy, failing on any warning
lint:
    cargo clippy --locked --workspace --all-targets --all-features -- -D warnings

# Format code with rustfmt and apply Clippy's auto-fixable suggestions
fmt:
    cargo fmt --all
    cargo clippy --all-targets --all-features --fix --allow-dirty --allow-staged

# Build the project in debug mode
build:
    cargo build

# Print a static CLI completion script (bash|elvish|fish|nushell|powershell|zsh); redirect to install
completions shell="zsh":
    cargo run --quiet -p truenas-cli -- completions {{shell}}

# Print a static MCP-server completion script (bash|elvish|fish|nushell|powershell|zsh); redirect to install
completions-mcp shell="zsh":
    cargo run --quiet -p truenas-mcp -- completions {{shell}}

# Generate man pages for the CLI into <dir> (created if missing; default ./man)
man dir="man":
    cargo run --quiet -p truenas-cli -- man {{dir}}

# Generate man pages for the MCP server into <dir> (created if missing; default ./man)
man-mcp dir="man":
    cargo run --quiet -p truenas-mcp -- man {{dir}}

# Install both the CLI and MCP server in parallel
[parallel]
install: install-cli install-mcp

# Install the truenas CLI tool
install-cli:
    cargo install --path crates/truenas-cli

# Install the truenas MCP server
install-mcp:
    cargo install --path crates/truenas-mcp

# Launch the MCP Inspector against the local truenas-mcp server
inspect:
    npx --yes @modelcontextprotocol/inspector cargo run -p truenas-mcp

# Print instructions for cutting a release via release-plz
release:
    @echo "Releases are automated by release-plz (.github/workflows/release-plz.yml):"
    @echo "  1. Merge conventional commits into main; release-plz opens or updates the Release PR."
    @echo "  2. Review and merge the Release PR."
    @echo "  3. release-plz publishes crates to crates.io (Trusted Publishing), tags v<version>, and creates the GitHub Release."
    @echo "  4. release-binaries.yml uploads prebuilt binaries and updates seferino-fernandez/homebrew-tools."

# Build with cargo-audit (dependency metadata embedded), then scan the binaries for known vulnerabilities
audit:
    cargo auditable build --release
    cargo audit bin target/release/truenas
    cargo audit bin target/release/truenas-mcp

# Remove the target directory and all build artifacts
clean:
    cargo clean

# Generate an HTML coverage report from nextest runs and open it in a browser
coverage:
    cargo llvm-cov nextest --open --html
