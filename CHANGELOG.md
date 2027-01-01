# Changelog

## 3.1.0

- **Breaking change.** JSON plugins require `"version": 4`, including disabled
  files. Put conditions under `when` and effects under `require`. Reuse effects
  with file-local `templates`. Migrate a copy of the directory and run
  `devq plugins check ./draft --json` with the new binary before switching.
  The plugin list reports each file's format version.
- Discover registered conditions and effects with `devq plugins capabilities`.
  Rules can match an argument before `--` and request named
  locks, quotas and budgets together. Compiled plugins can register more fields.
- **Rust API change for custom distributions.** Update `Plugin::documents()`
  to return `&[String]` containing the v4 JSON documents. Bind `revision()`
  to the policy snapshot digest. Remove calls to `foreground::validate_documents`.
  Both `profile init` and `profile switch` now validate the full snapshot with
  the registered capabilities. Drain the queue before switching revisions.
  Later rule and template updates do not require a new executable.

## 3.0.0

**Breaking change.** Pause submissions and drain every running and waiting 1.x or 2.x
job before upgrading. Update all wrappers, hooks and terminals together. The old
queue cannot coordinate with version 3. Check `devq --version` and `devq status --json`
before resuming. [Upgrade guide](https://github.com/lazyman-ian/devq/blob/v3.0.0/docs/upgrading.md).

- Foreground processes claim locks, quota and a CPU and memory budget in one
  transaction. Waiting jobs hold no resources. No background service is required.
- Add shared and exclusive named locks, directory identity, quota pools, fixed
  budgets and a compact queue snapshot. A host can compile trusted extensions
  into a separate distribution. The stock command still accepts v1 JSON plugins.
- Use historical forecasts, live process measurements and additional memory
  headroom when several new workloads start together. Keep pressure tests
  exclusive to the pool and enforce Jest limits through package scripts.
- Status reports use job IDs in the slot field. The brief JSON format lists
  active and waiting jobs without their command summaries.

## 2.6.1 — 2026-12-30

- Jobs [waiting for the machine lock with `--max-wait`](https://github.com/lazyman-ian/devq/blob/v2.6.1/docs/scheduling.md#limit-queue-time)
  can now retry as soon as macOS reports an unlock. This reduces the delay
  between short jobs. Each job still has to acquire the lock before its
  deadline. If notifications are unavailable or eight wakeups leave the
  job waiting, it continues on the existing retry timer.
- Each release now includes [performance comparisons](https://github.com/lazyman-ian/devq/blob/v2.6.1/docs/releasing.md#release-performance)
  and raw measurements for Apple Silicon and Intel Macs.

Untimed waits and lock scopes are unchanged. Existing 2.x queues and v1
plugins remain compatible.

## 2.6.0 — 2026-12-29

- In an interactive foreground terminal, `devq` and `devq status` now follow the queue
  and host pressure. Compare the [last hour with the rolling 24 hours](https://github.com/lazyman-ian/devq/blob/v2.6.0/docs/scheduling.md#read-wait-totals)
  to see whether waits have grown. Press `q` to exit or use `devq status --once`
  for a single report. Piped output and JSON still default to one report.
  Single reports and JSON keep the recent hour and the latest available
  daily review. Only the dashboard shows the rolling 24-hour view.
- Run `devq plugins check ./draft --json` to [validate a complete v1 plugin set](https://github.com/lazyman-ian/devq/blob/v2.6.0/docs/plugins.md#check-a-proposed-set)
  before installing it, even if an installed plugin is broken. Hook checks
  now look up the worktree only when a matching rule needs a marker.
- With `--max-wait`, devq wakes less often during long resource lock waits.
  After 500 ms, the retry interval can grow from 20 to 60 ms, so devq may
  notice a release later. Retries speed up again near the deadline.
  Untimed waits are unchanged.

Existing 2.x queues and v1 plugins remain compatible.

## 2.5.0 — 2026-12-29

- Run `devq why --json --rules -- swift test` to see which
  [plugin rules](https://github.com/lazyman-ian/devq/blob/v2.5.0/docs/plugins.md#explain-a-match)
  matched and which resource locks the command would request. The preview
  does not run the command or write the trace to timing records.
- Use `machine_lock_rule` to see why a command needs exclusive machine
  access. In `devq status --json`, lock conflicts can identify the rules
  for both jobs and show when they ran in different worktrees.
- Try the [short-job CPU experiment](https://github.com/lazyman-ian/devq/blob/v2.5.0/docs/scheduling.md#optional-short-job-cpu-trial)
  with `adaptive.history.short_cpu_trial`. After 10 seconds of CPU waiting,
  a short check with consistent history may start with one fewer live
  core. The pool still reserves the full forecast.

The experiment is off by default. Existing 2.x queues and version 1 plugin
files remain compatible.

## 2.4.0 — 2026-12-29

- Use `devq status` to see which completed jobs held a resource lock while
  another job waited. The hourly and daily summaries flag missing or partial
  matches. A holder can appear only after its timing record is available.
- Check `devq status --json` for `lock_contention` and `pressure_by_reason`.
  Pressure time is split by host load, CPU headroom, thermal or sensor
  limits, slot availability and unknown causes. Local timing records keep
  wait diagnostics even when history learning is off.
- Wide terminals show CPU and memory reservations as bars. Use
  `devq why --json -- cargo test` to preview a decision or set
  `DEVQ_OUTPUT=agent` for JSON reports and fewer routine messages.

The 2.x queue and lock formats stay compatible. Scheduling defaults are
unchanged. See the [scheduling guide](https://github.com/lazyman-ian/devq/blob/v2.4.0/docs/scheduling.md#read-wait-totals)
for how to interpret overlapping waits.

## 2.3.0 — 2026-12-28

- Preview Codex and Claude Code hooks with `devq init --dry-run`. Run
  `devq init` to add missing registrations. Existing matching hooks stay
  unchanged. Review new Codex commands in `/hooks`.
- Run `devq doctor` to check user settings, plugins and the built-in handler
  without writing files. Both commands accept `--codex`, `--claude` and
  `--json`. See the [agent guide](https://github.com/lazyman-ian/devq/blob/v2.3.0/docs/agents.md).
- Use `devq -- init` or `devq -- doctor` if a script previously ran an
  external program with either name. The 2.x queue and lock formats remain
  compatible.
- Separate macOS resource sampling, assistant protocols and command launchers.
  The CLI and hook stay native. Contributor tests and release tooling use
  Node.js 24 built-ins instead of Python.

## 2.2.0 — 2026-12-28

- Use `devq --max-wait 30s -- cargo test` to limit the total wait for
  resource locks and pool admission. On timeout devq reports “command
  not started” and exits 124. The default wait stays unlimited. Running
  commands keep their own exit status, which can also be 124.
- See the lock or the requested and available CPU and memory while
  waiting. Missing readings appear as `?`.
- Compare memory, swap and other waits across live and daily summaries.
  Distinguish interrupted waits, queue timeouts and failed preflight checks.
- Cap explicit worker counts for Cargo, Gradle, pytest-xdist, Make, Ninja,
  CMake builds and CTest. Configured Playwright runs default to one worker
  to preserve serial suites. Pass `--workers=4` to request up to four
  workers within the allocation.
- Skip tool lookups, Gradle daemon controls and Xcode settings queries in
  the agent hook while still checking other commands on the same line.

See the [scheduling guide](https://github.com/lazyman-ian/devq/blob/v2.2.0/docs/scheduling.md)
for wait limits and worker settings. If upgrading from 1.x, let all
running and queued 1.x jobs finish first and follow the
[migration guide](https://github.com/lazyman-ian/devq/blob/v2.2.0/docs/upgrading.md).

## 2.1.0 — 2026-12-27

### Scheduling and resource estimates

- Release partial lock sets when another resource is busy. Jobs also
  release their resource locks while waiting for CPU or memory. Once
  started, jobs retain their locks and worker settings until exit.
- Share available workers across runnable waiters. Reserve capacity for
  older requests and limit how often other jobs can borrow that capacity.
- Estimate cold starts from related operations, linked Git worktrees and
  tool history. Track native CPU demand independently of worker counts.
  Reuse proven worker settings when memory headroom permits.
- Return part of a quiet job's reservation earlier. Retry transient
  process-tree reads within a bounded sampling budget.

### Hooks and diagnostics

- Recognize common checks and CPU stress loops in small shell scripts.
  Recognized pressure tests wait for an empty pool and retain its CPU
  budget until exit. Preview the classification with `devq why`.
- Use `devq status` for current waiters and a last-hour summary of completed
  work. Timing records distinguish resource lock waits, host pressure,
  fairness delays and extended periods of low activity.

The 2.0 pool lock paths are unchanged. If upgrading from 1.x, let all
running and queued 1.x jobs finish first. Follow the
[migration guide](https://github.com/lazyman-ian/devq/blob/v2.1.0/docs/upgrading.md).
See the [scheduling guide](https://github.com/lazyman-ian/devq/blob/v2.1.0/docs/scheduling.md)
for prediction thresholds and sampling limits.

## 2.0.1 — 2026-12-27

### Upgrading from 1.x

**Let all running and waiting 1.x jobs finish before upgrading.** The two
versions use different slot locks. Upgrade all entry points together and
leave existing lock files in place. See the
[migration guide](https://github.com/lazyman-ian/devq/blob/v2.0.1/docs/upgrading.md).

- Remove `--light` and `--heavy` from ordinary commands. Use `--single` to
  limit supported tools to one worker, or `--exclusive` to request the
  machine lock.
- Replace per-lane settings with one CPU and memory budget. Remove an old
  `workers` setting to let devq size jobs automatically. Status and daily
  summaries now report `pool`.
- Local resource history is enabled by default. To opt out of learning and
  trace storage, set `adaptive.history.enabled` to `false`.

### Scheduling

- Size new jobs from CPU headroom, available RAM, thermal pressure and
  observed demand. Track CPU reservations separately from worker counts.
- Return unused reservations while jobs run and wake waiters when capacity
  becomes available. Running jobs keep their workers and resource locks.
- Limit process-tree scanning, report time-weighted reservations and
  provide an offline replay example for comparing CPU estimates.
- Allow isolated Playwright worktrees to run concurrently. Coordinate
  simulator, iOS device and Android operations independently. Recognized
  interactive debuggers and live log streams run directly.

## 1.0.0

First public release of devq for macOS.

- Shared light and heavy slots, adaptive worker budgets and worktree locks.
- Command previews, live status, optional history and local queue summaries.
- Declarative plugins for project markers, worker caps and custom agent commands.
- Native PreToolUse handler for Bash, bash and exec_command events.
- Apple Silicon and Intel archives, Homebrew distribution and build provenance.
