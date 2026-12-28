# Contributing to devq

Branch from current `main`. Submit every change through a pull request,
including documentation, automation and release preparation. Push only
the topic branch. Keep it up to date, resolve review threads and wait for
the required checks on the final commit. Maintainers can enable auto-merge
on individual PRs once they have reviewed the change. Use a descriptive PR
title since it becomes the squash commit title. Use `Closes #123` only when
merging will fully resolve the linked issue.

For a small fix, open a pull request directly. For a new scheduling rule or
a change to a default, describe the workload in an issue first so others can
check how the change would affect their projects.

## Automated PR review

For a non-draft PR to main from a human with write access on a branch in
this repository, each push triggers a review of the current PR diff. The
required `PR review / P0-P1` status belongs to that head commit. Forks,
bots and authors without write access receive an explicit exemption.

- P0 (critical) and P1 (serious) findings request changes with inline
  comments and fail the status. Push a fix for a fresh review. Resolving
  a thread alone does not pass the check.
- A clean review dismisses earlier change requests from this workflow and
  resolves its unanswered threads. Finish discussions with replies manually.
  P2 and P3 suggestions appear in the summary and do not block merging.
- If only `cleanup` failed, open that PR review run and choose **Re-run
  failed jobs** (`gh run rerun <run-id> --failed`). This reuses the successful
  review without calling the model. The PR head, base and latest review run
  must still match. Re-running all jobs calls the model again.
- For a model timeout, quota error or incomplete response, use Actions → PR review
  → Run workflow from main with the PR number after the problem clears.
  An unavailable review blocks eligible PRs. The workflow sends text patches
  to the OpenAI Responses API, up to six batches of 64,000 bytes. Split
  changes that exceed the limit or have missing text patches.

Run `node --test .github/test_review.mjs` on Node.js 24 for offline tests.
Only the trusted workflow and scripts on main run with credentials.

## Documentation

Use Node.js 24. In `site/`, run `npm ci --ignore-scripts` followed by
`npm run build` and `npm run preview`. Check both languages under `/devq/`.
Edit README.md, CHANGELOG.md, docs/ or site/zh/ at the source. The build
regenerates site/content/. Only main deploys to GitHub Pages.

Register paired pages in `site/pages.mjs`. Preserve the guide markers in
README.md and the shared verification example in docs/releasing.md. Keep
the version headings in both changelogs aligned. In site/, install the
browser with `./node_modules/.bin/playwright install chromium --only-shell`
and run `npm run test:browser` after building.

The Documentation run summary lists changed source pairs and links a
seven-day preview. For a trusted PR, unzip it and run
`npx --yes http-server@14.1.1 -a 127.0.0.1 -p 8080` from the extracted directory.
Visit `http://127.0.0.1:8080/devq/` for the site and `/review.html` for
the translation worksheet. Review the English diff, edit the Chinese
Markdown, save it to the indicated source path and commit it through the PR.
Explain any translation that can stay unchanged. The worksheet stays out
of the published website. On browsers with the Translator API, the optional
local translation button translates added lines for reference. It may
download a language pack and never overwrites the Chinese source.

## macOS checks

PR and main checks try Apple Silicon on macOS 27 (`xcode-27`) first. If that
job cannot start or fails, macOS 26 runs the same suite. The required
`macOS / aarch64-apple-darwin` check accepts either complete native run,
including packaging, clean installation and artifact upload. A fallback
pass leaves a warning. Inspect the primary log for macOS 27 regressions.
Intel remains a separate required check on macOS 15. Tagged releases keep
both architectures on macOS 15. The manual macOS 26 trial stays separate.

To restart the Apple Silicon pair, re-run **Apple Silicon (primary)** on
the latest commit. GitHub also re-runs its dependent jobs. Re-running only
the result job checks the existing evidence. The job summaries report the
image, runner wait and build timings.

For main and in-repository PRs to main, CI retries once if every failed
architecture missed all its runners. The retry workflow runs from main,
checks the current head and GitHub's assignment diagnostics, and starts
any Apple retry at 27. A failed architecture with a real test failure
stops automatic retries for the run.
Run `node --test .github/test_retry_macos.mjs` to check the retry rules offline.

## Set up a checkout

Use macOS with the Xcode Command Line Tools and stable Rust with Cargo,
rustfmt and Clippy. The full process tests use Node.js 24 built-ins and
the system `/usr/bin/lockf` utility. They require no npm packages.
The native CLI and agent hook run without a script interpreter.
Fork the repository, clone your fork,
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
