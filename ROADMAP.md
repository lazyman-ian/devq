# devq roadmap

[中文路线图](ROADMAP.zh-CN.md) · [Releases](https://github.com/lazyman-ian/devq/releases) · [Open pull requests](https://github.com/lazyman-ian/devq/pulls)

Keep one Mac responsive while several coding agents build and test across
projects. **Find jobs that could safely run in parallel.**
Extra CPU capacity cannot unblock a test waiting for exclusive browser access.

## Released features and changes on main

| Available in | What to use |
| --- | --- |
| [2.3](https://github.com/lazyman-ian/devq/pull/15) | Preview registration with `devq init --dry-run`. Use [`devq doctor`](docs/agents.md#connect-an-agent) to check settings, plugins and the hook handler. Verify trust and actual invocation in the client. |
| [2.4](https://github.com/lazyman-ian/devq/pull/22) | Inspect [lock conflicts and pressure waits](docs/scheduling.md#read-wait-totals) with `devq status --json`. [Agent output](https://github.com/lazyman-ian/devq/pull/21) uses the same reports. |
| [2.5](https://github.com/lazyman-ian/devq/pull/24) | Preview matching rules and lock requests with `devq why --json --rules -- swift test`. Check `machine_lock_rule` for the reason behind exclusive access. |
| [2.6](https://github.com/lazyman-ian/devq/pull/26) | Interactive `devq status` follows the queue with [incremental redraws](https://github.com/lazyman-ian/devq/pull/28) and compares the [last hour with the past 24 hours](https://github.com/lazyman-ian/devq/pull/29). Use `--once` for details. |
| [2.6](https://github.com/lazyman-ian/devq/pull/27) | Run `devq plugins check ./draft --json` to [validate a complete set of v1 plugins](docs/plugins.md#check-a-proposed-set) before installation. |

See the [changelog](CHANGELOG.md) for release history.

## First · Find avoidable lock waits

Start with two headless Playwright runs in separate worktrees.

1. Compare completed jobs across several time windows. Use `lock_contention.top`,
   `holder_rule` and `waiter_rule` to pick a recurring conflict. Keep
   incomplete matches visible. Overlapping waits can count the same time twice.
2. Reproduce it in an isolated queue with real browsers. Check whether the existing
   [browser rules](docs/plugins.md#browser-locks) already allow overlap
   with separate ports, profiles and output directories. Measure queue wait
   and time to finish both suites. If configuration alone solves the problem,
   publish the example and keep the scheduler unchanged.
3. Narrow a rule only if independent runs still block each other. Show that
   they can overlap while runs in the same worktree, shared resources and
   explicit `--exclusive` stay protected. Test both launch orders with old
   and new clients. A cancelled or timed-out waiter must never start.

## Next · Explain the worker limit a tool receives

Extend [`devq why`](docs/plugins.md#explain-a-match) to explain how the
tool would receive a limit. For example, if the scheduler grants three
workers, `cargo test -j8` becomes `cargo test -j3` and `-j2` stays at two.
A preview can show a ceiling. The actual grant depends on load at admission.

Compare the explanation with what a test child actually receives. Cover
native flags, environment hints, an inherited jobserver and the optional
Jest helper. Mark opaque scripts as unknown. Omit full commands and
environment values. Preserve [serial Playwright configurations](docs/scheduling.md#worker-limits)
and lower user limits without evaluating project code. Leave automatic
counts in Gradle, pytest-xdist and CMake alone unless a reproducible case
shows why the default should change.

## Before changing scheduling defaults

In the [three-build comparison](README.md#three-simultaneous-cargo-builds-with-and-without-devq)
on one Mac, devq reduced peak memory but the batch took longer. Measure the trade-off
with real competing processes in two separate experiments.

- **Cold starts and recovery.** Compare simultaneous and staggered starts
  across 1, 2, 4 and 8 sessions. Mix unfamiliar builds, short checks and
  load outside the queue. Include a Mac with less RAM. Cancel the oldest waiter,
  interrupt a running job and verify that eligible work resumes.
- **Repeated short checks.** Compare the [CPU trial](docs/scheduling.md#optional-short-job-cpu-trial)
  off and on with identical qualifying history. Count candidates separately
  from actual `short-cpu-trial` starts. After 10 seconds of CPU waiting,
  the trial can accept one fewer live core while reserving the full forecast.
  Keep it off by default.

Match workloads and cache state. Report run counts, P95 latency of a small
foreground task, time under memory pressure and swap-outs. Compare waits
and runtime by workload, the longest wait, unstarted jobs, failures and
batch time. Change a default only for a repeatable improvement
in responsiveness or pressure without worsening the other, starving older
jobs or materially slowing the batch. [Replay](examples/replay.rs) alone
cannot measure admission or foreground latency.

## Deferred until the workload justifies it

| Proposal | What would justify revisiting it |
| --- | --- |
| Container accounting and long-lived helpers | A local driver can measure work beyond the launcher and confirm when it stops. A quiet client can hide a busy VM. Keep unknown usage visible. |
| Desktop automation | A driver can handle cancellation, cleanup and human takeover across tool calls while respecting native locks. A shell hook cannot hold the desktop between calls. |
| Per-device locks | Different selectors for the same device resolve reliably to one identity. Keep [group locks](docs/scheduling.md#mobile-development) when identity is uncertain. |
| Editor or menu bar apps | A workflow needs more than the terminal dashboard and JSON snapshots or streams provide. |
| Additional plugin effects | Independent projects need the same capability beyond [v4 rules](docs/plugins.md). New effects must preserve required locks. |
| Linux | A [platform implementation](docs/architecture.md#where-a-new-integration-belongs) can preserve queue ownership, sampling and cancellation. Running a container on macOS is a separate problem. |

Keep the foreground process responsible for streams, signals, exit status
and lock lifetime. Nested commands share its budget. No scheduling daemon
or changes to agent permissions.

[Propose a workload](https://github.com/lazyman-ian/devq/issues/new?template=feature.yml)
with a synthetic command, session count, expected overlap and what stays
alive after cancellation. Omit private logs, paths and screenshots.
