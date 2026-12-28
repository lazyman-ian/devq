#!/bin/bash
# One local and CI entry point. Never distribute the fixture executable.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
target="${CARGO_TARGET_DIR:-target}"
cp assets/dev_limit_jest.cjs "$target/release/"
node tests/cli.mjs "$target/release/devq"
node tests/plugins.mjs "$target/release/devq"
cargo build --locked --features fixtures
node tests/queue_compat.mjs "$target/debug/devq"
node tests/contention.mjs "$target/debug/devq"
