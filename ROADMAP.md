# devq roadmap

[中文路线图](ROADMAP.zh-CN.md) · [Milestones](https://github.com/lazyman-ian/devq/milestones) · [Open pull requests](https://github.com/lazyman-ian/devq/pulls)

devq helps terminals and coding agents share one Mac across projects. Keep
commands in the foreground, preserve their streams, signals and exit status,
and coordinate without a daemon. The versions below are planning targets.
See the [changelog](CHANGELOG.md) for shipped features.

## Implemented · 2.2 · Explain and bound queue waits (unreleased)

A pre-push check can look stuck while another terminal builds an app.
The submitting terminal now reports the lock or the CPU and memory
needed versus available. Missing readings appear as `?` on stderr.

- Use `devq --max-wait 30s -- cargo test` to bound the wait for resource
  locks and pool admission. Expiry before admission returns 124 and the
  command never starts. Running jobs and unlimited waits keep their defaults.
- [Live and daily summaries](docs/scheduling.md) show memory time including
  swap waits. They distinguish failed preflight checks, interruptions and
  timeouts and flag incomplete coverage.
- The hook lets `command -v pytest` through and still recognizes the test
  in `command -v pytest && pytest`. Explicit worker counts such as Cargo's
  `-j8` are capped at the allocation. Configured Playwright runs default to
  one worker. Pass `--workers=2` to request up to two.

Keep isolated regression tests for cancellation, deadline races and old
timing records. After an interrupted wait the next eligible job must start.

## Next · 2.3 · Verify setup and worker limits

- Add a read-only setup check for conflicting installations, policy sources,
  plugins and the Jest helper. Distinguish a working [hook](docs/agents.md)
  from evidence that the client actually invoked it.
- Extend `devq why` to explain how a tool receives a limit. Show native flags,
  environment hints, explicit overrides and inherited jobservers without
  printing the full command or environment. For example, show both the
  requested and effective Cargo worker count.
- Explore preserving parallel Playwright settings without overriding
  serial projects or evaluating project code during a preview. Measure
  overlapping test bodies with configuration and CLI overrides.
- Test the two-terminal walkthrough on smaller Macs and with multiple agents.
  A new user should be able to spot a mismatched binary and confirm which
  checks join the queue without changing client trust settings.

## Candidate · 2.4 · Shorten waits under contention

Build repeatable workloads around the [admission decision](docs/architecture.md)
and check them with real competing processes. Include short checks arriving
during a long build, a busy host with an empty pool, memory pressure, shared
locks and cancellation at the head of the queue.

Compare wait percentiles by workload, oldest wait, jobs that never started,
time to finish the whole batch and pressure events. The existing
[reservation replay](examples/replay.rs) measures running jobs only.
Change defaults only if short checks benefit without starving older jobs,
weakening resource protection or materially slowing the batch.

## Open questions

- Where should devq set a native limit when a command supplies no count?
  Compare Gradle, pytest-xdist and CMake with the [plugin rules](docs/plugins.md).
  Distinguish hook recognition from worker control, preserve lower limits
  and test interactive or watch modes separately.
- Can a user set up a VS Code or Zed task without installing an extension?
  Which agents need a different hook format? Check cancellation, exit status
  and client permissions in each application.
- Can a terminal, editor or menu bar show the same queue state without
  exposing command arguments or mistaking a missing reading for an idle Mac?
- Can two devices be scheduled independently when different selectors may
  refer to the same device? Keep group locks when identity is uncertain.
- What workloads would benefit from Linux support? First establish how to
  measure available CPU and memory inside a container and how to isolate
  queues across users. macOS remains the supported platform.

## Completed · Project launch

English and Chinese guides, search, the scheduling demo, checked pull requests
on Apple Silicon and Intel, release protection and independent Homebrew
verification are in place.

## Proposals

Share a workload in [Discussions](https://github.com/lazyman-ian/devq/discussions)
or [open a feature request](https://github.com/lazyman-ian/devq/issues/new?template=feature.yml).
Include the platform, example commands, expected behavior under contention
and trade-offs. Use synthetic paths and omit private logs.
