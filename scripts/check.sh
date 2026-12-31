#!/bin/bash
# One local and CI entry point. Never distribute the fixture executable.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
target="${CARGO_TARGET_DIR:-target}"
cargo build --locked --profile cli-test --features isolated-cli
cp assets/dev_limit_jest.cjs "$target/cli-test/"
cli="$target/cli-test/devq"
cargo build --locked --release
cp assets/dev_limit_jest.cjs "$target/release/"
node tests/cli.mjs "$cli"
node tests/plugins.mjs "$cli"
cargo build --locked --features fixtures
cargo build --locked --features fixtures --example queue_reference
cp "$target/debug/examples/queue_reference" "$target/debug/examples/devq"
cp assets/dev_limit_jest.cjs "$target/debug/examples/"
node tests/queue_compat.mjs "$target/debug/examples/devq"
node tests/contention.mjs "$target/debug/examples/devq"
node tests/foreground.mjs "$target/debug/devq"
node tests/panel.mjs "$target/debug/devq"
