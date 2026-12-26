# Contributing to devq

For a small fix, open a pull request directly. For a new scheduling rule or
a change to a default, describe the workload in an issue first so others can
check how the change would affect their projects.

## Set up a checkout

Use macOS with the Xcode Command Line Tools, stable Rust with Cargo, rustfmt
and Clippy, and Python 3.11 or newer. Fork the repository, clone your fork,
and run these commands from its root. You can work directly with the binary
Cargo builds without installing devq.

```sh
cargo build --locked
./target/debug/devq why -- cargo test
./scripts/check.sh
```

The `why` command explains the scheduling decision without starting the job.
Use `cargo test --locked` for quick Rust feedback while iterating. Run the full
check script before opening your pull request and note any checks you skipped.

## Test behavior

- For a bug fix, add a regression test that demonstrates the failure on the
  original code. Use temporary directories for configuration and history.
- For a new command rule, test both the matching case and a similar command
  that should remain unchanged. Cover explicit worker limits and arguments
  after `--` when relevant.
- For queue changes, check what happens when another process holds a slot
  and when a waiting job is interrupted. Use the isolated test fixtures in
  [tests](tests/) to keep the tests independent of a developer's live queue.
- For speed claims, compare the same commands, concurrency, and cache state
  on the same machine. Report queue wait, total elapsed time, and failures
  separately. State how many runs you measured.

Keep changes focused. Update the help text and documentation when behavior
changes. Use synthetic examples in issues, tests, and logs. Remove personal
paths, credentials, and private project details before sharing output.

Follow the [code of conduct](CODE_OF_CONDUCT.md) and use the
[private reporting process](SECURITY.md) for suspected vulnerabilities.
