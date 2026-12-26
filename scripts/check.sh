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
python3 -B tests/cli.py "$target/release/devq"
python3 -B tests/plugins.py "$target/release/devq"
cargo build --locked --features fixtures
python3 -B tests/queue_compat.py "$target/debug/devq"
python3 -B tests/contention.py "$target/debug/devq"
