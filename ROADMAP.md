# devq roadmap

[中文路线图](ROADMAP.zh-CN.md) · [Milestones](https://github.com/lazyman-ian/devq/milestones) · [Open pull requests](https://github.com/lazyman-ian/devq/pulls)

devq helps terminals and coding agents share one Mac across projects. Keep
commands in the foreground, preserve their streams, signals and exit status,
and coordinate without a daemon. The versions below are planning targets.
See the [changelog](CHANGELOG.md) for shipped features.

## Next · 2.2 · Explain and bound queue waits

A pre-push check can look stuck while another terminal builds an app.
The submitting terminal should tell you whether your command has started
and what it is waiting for.

- Show the relevant lock or the CPU and memory needed versus available.
  Report unknown readings explicitly. Keep diagnostics on stderr.
- Reconcile [live and daily summaries](docs/scheduling.md). Include memory
  and swap waits, distinguish failed preflight checks from interrupted waits,
  and flag incomplete coverage.
- Offer an optional deadline for starting a job. Include resource locks and
  pool admission. If the deadline expires before admission, the command must
  never start later. Leave running jobs and the default unlimited wait alone.

Check cancellation, deadline races and old timing records with isolated
fixtures. After an interrupted wait, the next eligible job must still start.

## Then · 2.3 · Verify setup and worker limits

- Add a read-only setup check for conflicting installations, policy sources,
  plugins and the Jest helper. Distinguish a working [hook](docs/agents.md)
  from evidence that the client actually invoked it.
- Keep tool lookups such as `command -v pytest` out of the queue. Still
  recognize the test in `command -v pytest && pytest`.
- Extend `devq why` to explain how a tool receives a limit. Show native flags,
  environment hints, explicit overrides and inherited jobservers without
  printing the full command or environment. For example, make it clear
  when Cargo's explicit `-j` takes precedence over an environment hint.
- Preserve lower limits set by the project. For example, when devq grants
  two workers, a Playwright suite configured with `workers: 1` should
  still run serially. Check both the project setting and `--workers=1`
  by measuring whether test bodies overlap.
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

- Which commands need native worker limits beyond the existing
  [plugin rules](docs/plugins.md)? Compare Gradle, pytest-xdist and CMake.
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
