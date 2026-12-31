# How devq schedules work

Every queued foreground invocation competes for the same macOS user's slots across
terminals, projects, and agents. File locks coordinate the processes without a
daemon. A nested invocation inherits the active budget. Servers and file
watchers launched as queued jobs hold a slot until they exit. Inspecting
the queue with `devq status` takes no slot.

## Follow one job

```sh
devq why -- swift test
devq -- swift test
```

Run the first command in the intended working directory. It reports the execution route,
worker ceiling, and any exclusive locks without starting the tests. The second
command waits for admission and runs the tests. In another interactive
terminal, run `devq status` to follow the queue and host
pressure every two seconds. Press `q` or Ctrl-C to quit. On 2.5.0, use
`devq status --watch` and Ctrl-C.
`devq --explain -- swift test` and `devq status --json` give machine-readable
snapshots. Actual admission can change as other jobs finish.

### Compare current use with reservations

In `status --json`, `pool.jobs` lists occupied slots. Each row includes
`slot`, `command`, `workers`, `elapsed_ms`, `reserved_cores` and `reserved_mib`.
Elapsed time starts at admission. One row represents one job, which can
launch multiple workers. The worker cap stays fixed while reservations adapt.

Command summaries contain the program, recognized operation or script
filename, and supported parallelism options after adjustment. The queue
stores the summaries in local lock files. It omits directories, environment
assignments, inline code and other arguments. Timing logs omit the summaries.
Script and task names can identify a project. Review them before sharing.

| Reading | CPU | Memory |
| --- | --- | --- |
| Whole Mac, including running jobs | `cpu_pct` and `used_cores` | `ram_pct` and `used_mib` |
| Current pool reservations | `pool.reserved_cores` | `reserved_mib` |
| Estimated room for new work | `room_cores` | `room_mib` |

CPU usage is the busy fraction of online cores over the sampling interval.
Memory usage is physical RAM minus the queue's estimate of available memory.
Memory reservations cover additional headroom as jobs grow. Room accounts
for policy limits and reservations. Locks and pressure can still delay a job.
Unknowns appear as `?` or JSON `null`. A single report takes a short CPU sample.
Streaming JSON needs two readings for CPU usage and the swap-out rate.

## Limit queue time

Starting in 2.2, preview a queue deadline with `why` or apply it to a job.

```sh
devq why --max-wait 30s -- cargo test
devq --max-wait 30s -- cargo test
```

Use a positive whole duration in milliseconds, seconds or minutes, such as
`250ms`, `30s` or `2m`. Place it before the command, on either side of
`--single` or `--exclusive`. The default wait is unlimited. The preview
shows the requested limit in milliseconds. Direct and nested invocations
do not wait for a new slot.

One monotonic deadline covers preflight, resource locks, the admission
gate, sampling and all pool retries. The deadline starts when the job
joins the queue, after classification. Time asleep on macOS does not
count against this limit. A grant succeeds only if the final
check under the gate precedes that deadline. Once granted, the job keeps
its full runtime and exit status. The deadline does not limit startup
overhead or the time it takes to report the outcome.

With `--max-wait`, a job waiting for the machine lock can retry as soon
as macOS reports an unlock. Another reader may still hold the lock, so
the job must acquire it before proceeding. This also works with older
devq releases that close the same lock file.

If notifications are unavailable or eight notifications leave the job
blocked, it continues on the regular retry timer. Timed resource waits
use a 20 ms timer for the first 500 ms, then up to 60 ms between retries.
The final 100 ms use the shorter interval. Without a deadline, devq blocks
on the lock.

The submitting terminal reports lock scope or the reason for waiting,
elapsed milliseconds and CPU and memory needs versus room on stderr.
`?` indicates a missing reading. Ctrl-C still interrupts a wait.
On expiry, devq prints `queue timeout, command not started`, exits 124
and leaves no command scheduled for later execution. The timing record
has `queue_timeout: true` and a null `run_ms`. A child can itself exit 124.
Use the diagnostic and timing record before deciding to retry.

## Read wait totals

Starting in 2.6, the dashboard compares the last hour with
the rolling 24 hours ending at the latest refresh. Both windows count pool
jobs by finish time, separating jobs that started from those that left
before starting. P95 and maximum waits cover only jobs that started.
The 24-hour chart counts jobs that ran, one hour per bar, oldest on the
left. The summaries refresh about every ten seconds. The 24-hour view reads
up to 8 MiB from the end of each timing log. The `* partial` label warns
that coverage may be incomplete.

The rolling 24-hour view is exclusive to the dashboard. `devq status --once`
and `devq status --json` still show the detailed wait breakdown, lock
conflicts and latest dated daily review when available.

The `recent_hour` summary covers jobs that finished in the last hour. It
reports wait percentiles for starts, exits before admission, lock and pressure
time, fairness delays, backfills and jobs blocked by host load in an empty
pool. It uses up to 256 KiB from the end of each timing log and refreshes
about every ten seconds while watching. Check `limited` for incomplete coverage.

Both `recent_hour` and the daily `last_24h` group completed records by
finish time. New records use `finished_at` so a job that spans system
sleep appears when it finishes. Older records use the enqueue time plus
wait and run durations. The live view covers pool jobs. Daily reports also include
old light and heavy jobs. Each window has the following fields.

- `waits.started` and `waits.unstarted` split queue time into resource locks
  (`lock_ms`), admission gates (`gate_ms`), sampling (`sample_ms`),
  pressure, memory, fairness and `unattributed_ms`. **Swap wait
  (`swap_ms`) is included in `memory_ms`.** Count it only once.
- `unstarted_reasons` counts preflight failures, interruptions, timeouts
  and other exits. A failed spawn counts as other. A child that ran and
  failed counts as started, even with the same exit code. The live
  `unstarted` count is unchanged. See `unstarted_wait` for live percentiles.
- `limited` flags incomplete coverage such as damaged records or a short
  log tail. A group's `partial` flag indicates incomplete attribution,
  including records predating `wait_version: 1`. Existing daily snapshots
  gain the extra fields on the next daily refresh.

Use `devq status --json` to inspect `pressure_by_reason` inside each wait
group. Its values partition `pressure_ms` in milliseconds. `busy` means
CPU reached the busy threshold or thermal state was critical. `cpu-wait`
means insufficient CPU headroom. `pressure` covers serious heat or missing
CPU or thermal readings. `slots` means no slot or eligible turn was
available. Older rows and ambiguous time contribute to `unknown`.
In a timing row, `blocked` counts rejected checks, `blocked_ms` measures
the time spent waiting after each reason, and `blocked_sample` keeps the
last rejected CPU, thermal and capacity readings for each reason.

Each window's `lock_contention.top` lists up to eight of the longest
overlaps between a resource lock request and an incompatible holder.
Use `holder_id` and `waiter_id` to find the corresponding `lock_trace.id`
in local timing rows. Compare the holder's full `held_ms` with the
shared interval `overlap_ms`. Several readers can block the same writer
at once, so adding overlaps overstates the time a change could save.

Matching needs both completed rows in the window. A running holder
or missing record can leave a wait unmatched (`unknown_spans`) or only
partly explained (`partial_spans`). Each job keeps its 16 longest lock
intervals, using a resource key and lock mode without a path or PID.
`truncated_traces` counts jobs that dropped intervals. `untraced_wait_jobs`
counts jobs with lock wait time but no retained wait interval.

### Why a job takes the machine lock

`devq why --json -- <command>` includes `machine_lock_rule` for planned
exclusive machine access. Timing records capture the rule at execution,
including a fallback if a device group lock cannot be opened. Look at
`holder_rule` and `waiter_rule` on the corresponding machine overlaps in
`lock_contention.top`. Shared readers and older records may lack a label.

| Rule | What to check |
| --- | --- |
| `explicit` | The caller requested `--exclusive`. Check which resource it protects. |
| `git-push`, `nested-suite`, `shared-service` | Check whether the projects have [independent ports](plugins.md) and separate output directories. |
| `browser` | Check [browser isolation](plugins.md#browser-locks), including profiles and endpoint overrides. |
| `device`, `compound-device` | Check whether the invocation identifies one supported device group. |
| `mobile-fallback` | A device group lock was inaccessible at runtime. Check access to the shared queue directory. |

Look for `different_worktrees: true` to find machine conflicts where both
traces identify distinct worktree locks. Missing or ambiguous keys leave
the field absent. Labels record a matching rule without storing arguments
or paths. Confirm that ports, profiles and other resources are independent
before narrowing a lock.

If only one step needs exclusive access, run independent preparation
in its own queue slot. For example, a build that writes only to a private
directory can finish before a check takes over a shared preview server.

```sh
devq -- ./build-private.sh && devq --exclusive -- ./check-preview.sh
```

Each invocation waits for admission separately. Another job can run
between them. Keep one outer lock if a step leaves a server running,
changes shared state or needs uninterrupted access through cleanup.
Nested calls inherit the outer budget and cannot change its locks.

## Worker limits

For direct Cargo builds and tests, devq caps positive `-j` and `--jobs` values.
It leaves special values and arguments after `--` alone. A parent jobserver
suppresses the `CARGO_BUILD_JOBS` default. For Gradle, pytest-xdist, Make,
Ninja, CMake builds and CTest, devq only lowers explicit positive numeric
worker counts. It leaves automatic counts and project defaults alone.
Opaque scripts may override environment hints.

Playwright CLI flags override the project's JavaScript or TypeScript config.
With a config or an uncertain working directory, devq uses one worker unless
you request a count, for example `devq -- npx playwright test --workers=4`.
This keeps serial suites serial without evaluating project code during setup.
An explicit `-j` or `--workers` is capped at the allocation. Without a config
or an explicit count, the default half-CPU limit also applies.

## One resource pool

The [default policy](../examples/default.json) lets a single job draw from
the entire pool. By default the CPU budget is 85% of online logical cores,
rounded down with a minimum of one. The optional `workers` setting can lower
the per-job ceiling. The protected memory is one eighth of physical RAM
(512–8192 MiB). A new command requests one sixteenth (512–4096 MiB).

At admission devq checks both live CPU headroom below 85% and the remaining
core budget after active reservations. Starts in the last two seconds also
count against live headroom while the sample catches up. At 70% CPU or fair
thermal pressure, new jobs get at most two workers. Serious heat allows one
worker only when the pool is empty. At 85% CPU or critical heat, new jobs wait.

### Optional short-job CPU trial

Set `adaptive.history.short_cpu_trial` to `true` in the configuration file
to try this rule. It defaults to `false` and requires history. Use
`devq why --json -- <command>` to see `short_cpu_trial` for a candidate.
The regular thresholds stay visible in `required_cores` and `settled_cores`.

The trial needs at least six complete successful runs of the exact command
in the same directory, or the configured sample minimum if higher. All
samples must still appear in the timing log tails. The daily snapshot
alone omits failed attempts and cannot qualify a job. In the
history window, durations must be 1–10 seconds and the longest at most twice
the shortest. At least 80% of the runs, including the latest two, must fit
the lower threshold for both average and sustained CPU. A visible failure
since the first sample, detected native parallelism, extra CPU demand, worker scaling, pressure tests
and resource locks exclude the trial.

After 10 seconds of cumulative `cpu-wait`, a job requiring at least three
cores may start with one fewer live core if the full reservation still
fits the pool. CPU must be below `reduce_at`, thermal state nominal or fair,
and memory pressure normal. Slot, swap, memory and queue priority checks
still apply. No trial grant uses backfill or an older job's reservation.
For a 7-core forecast, a trial start can use 6 live cores and still reserve
7. Its timing record shows `decision: "short-cpu-trial"`, `required_cores: 6`,
`request_cores: 7` and the original thresholds under `short_cpu_trial`.
Compare queue time, runtime and competing jobs before enabling it more widely.

### Memory headroom

Memory must fit after subtracting the protected amount and running reservations
from available memory. The fraction of physical RAM remaining also limits
the share of the CPU budget a new job can use. For example, on an 18-core
Mac with 128 GiB RAM, the pool has 15 cores. With 40 GiB left after reserves,
the proportional limit is four workers. Less CPU headroom can lower it.
For supported tools, at least two complete exact runs with consistent
peaks can restore a previously demonstrated worker count when room covers
three requests. CPU limits, pressure checks and explicit ceilings still
apply. Repeated sustained CPU above the worker count is accounted for
separately, including when the latest run was quiet.
Critical memory pressure or a burst of swap-outs pauses
admission. A waiting job holds no pool slot. A slot release or a reduction
of at least one core or 512 MiB wakes waiters. They also retry after 1.75
seconds so a recent tick baseline can still be used.
If the memory pressure sensor is unavailable, `memory_source` shows
`vm-swap` when VM counters are available. With less than one eighth of RAM
left after reserves, that fallback allows at most one worker per new job.
Without VM counters, only an empty pool can admit one worker.
The admission gate caches raw CPU ticks for up to two seconds. A job that
runs for at least a second can refresh the cache as it exits. With no usable
baseline, the minimum sample window is 50 ms on hosts with eight or more
logical cores and 100 ms on smaller hosts. Each launch checks current load,
temperature and memory.

### Recognized pressure tests

The hook checks literal shell script paths for finite test commands and
deliberate CPU load such as background `yes > /dev/null` loops. It reads
only regular `.sh`, `.bash` and `.zsh` files up to 32 KiB, without executing
them. Run a recognized pressure test through an outer `devq --` invocation.
It waits for an empty pool and retains the full CPU budget until exit.
For these jobs both `required_cores` and `settled_cores` in `--explain`
show the full budget, even if the worker ceiling is lower.
It does not stop existing work or rewrite the script. Use `devq why` to
check detection. Dynamic shell code, detached children and external
processes can escape cooperative scheduling.

### Who starts next

Runnable registered peers share spare workers. An older waiter that fits
has priority over a conflicting lock request even in the first two seconds.
After two seconds, the oldest eligible waiter gets priority for one slot,
its CPU threshold and its memory request. Other jobs can use the surplus.
If the oldest still cannot fit after six seconds, one smaller job may start
using the reserved capacity. The earliest registered waiter that fits
gets that opportunity even during its first two seconds. Each such start
increases the time before the next opportunity to 12, 18, then 24 seconds.
Host pressure and resource locks still apply.

The [waiting list](../src/scheduler/waiters.rs) uses the existing admission
lock after the tick cache. It tracks up to 128 pool waiters. Existing retries
refresh entries, so a crashed client's entry expires after six seconds.
Cancellation attempts immediate removal. Older clients, clients with a
read-only gate and jobs still acquiring resource locks may be absent.
Priority is advisory and never suspends a running process.

`devq status` shows the oldest pool wait. In `devq status --json`,
`waiting.jobs` lists each recorded wait in arrival order with its reason,
elapsed time, sample age and CPU and memory needs versus available room
at the last check. A busy gate can make `waiting` temporarily unknown.
The command summary identifies the submitted operation. Worker flags appear
once the scheduler has prepared the running command. Both lists omit process IDs.

### While a job runs

Worker limits, child processes and resource locks stay in place. The waiting
parent samples its process tree after 150 ms, then normally every one to
four seconds. A rise can increase the reservation at the next sample.
After a quiet second below a quarter core, with peak RSS at most 128 MiB
and growth below 32 MiB, devq can return part of the reservation early.
Regular reclamation begins after three complete intervals.
After the initial baseline, CPU increases take effect at the next reading.
For decreases, the [controller](../src/scheduler/controller.rs) retains
the preceding interval's rate and smooths the drop toward the current rate
with a two-second half-life. The largest of these rates is rounded up to
a quarter core with a minimum of 0.25. The pool adds these fractions before rounding up to whole cores
for new workers. Each job still needs its own slot.
Available memory already reflects resident pages. The extra reservation
covers the gap from current RSS to the recent peak plus 25% of that peak,
rounded up to 128 MiB increments with a minimum of 128 MiB.
If RSS grows by at least 128 MiB and at least one eighth of the previous
reading, devq also allows for another second of growth, capped at current
RSS, and checks again after 500 ms.

After warmup, one missed sample adds a quarter core and 128 MiB to the
previous target. Further misses restore at least the initial reservation.
A fresh baseline is required before computing another rate. Each tree scan
has a soft five-millisecond budget checked every eight processes. The next
scan gets eight milliseconds if the last saw at least 64 processes. The
limit is 512 processes. A disappearing child or falling CPU counter can
trigger one retry within the same budget. A deadline or capacity hit slows the next scan to
four seconds. A system call can overrun the deadline.
Updates skip a busy admission lock and retry at a later sample. Short peaks
can fall between samples, and jobs can become busy together after capacity
has been reused. devq adjusts future admissions without suspending jobs.

### Estimating demand

By default devq examines up to 12 successful measurements of a command in
the same working directory over 30 days. For each metric it takes the larger
of the latest value and the 90th percentile. It adds 25% to peak memory.
After three complete samples the memory floor falls to 128 MiB. A lower
worker ceiling normally requires three complete runs with more workers
than estimated CPU demand, rounded up. If a run reached that demand while
using its full allocation, the next job can grow with available capacity.

Short jobs may finish before live adjustments begin. With the default
threshold, two complete successes lasting at most four seconds each can
reduce the cold memory floor if their peaks differ by at most a factor of
two and their CPU averages differ by at most half a core. Both must have
worker counts. Start with a quarter of the cold request for exact matches
and half for related jobs. Raise this to at least 128 MiB and twice the
observed peak, capped at the original cold request. Padded peak memory
always applies. Two exact runs
with spare workers and no sustained overload can also qualify for a lower
worker ceiling one observation early.

When exact history is sparse, devq can borrow measurements for the same
directory, tool and operation, such as `go build` with different targets.
Exact peaks still set a floor during this fallback. Recognized literal shell
chains can share target lists while retaining their command order, operators
and directory changes in the digest. Opaque scripts keep their full argument
identity. Queue time never contributes to demand.

For an unseen target without usable exact or family history, devq can
adjust the cold memory request from the same directory, tool and operation.
This requires at least three complete successes across at least two targets
and respects a higher configured sample minimum. If peaks are within a
factor of three and at most half the cold request, keep at least a quarter
of the request, 128 MiB and twice the largest peak, capped at the request.
If P90 exceeds the cold request, raise it up to twice the default.
These observations never supply a worker limit. Older rows without the
operation key cannot contribute at this level.

When that evidence is unavailable, matching operations in the same relative
directory of linked Git worktrees can inform the request. With default settings
this needs three successes spanning two profiles. The wider tool and operation
fallback needs five across three profiles. Both use complete successful runs.
The repository estimate stays between half and twice the cold budget. The tool
estimate stays between 75% and 150%. Neither sets a worker ceiling. Check
`prediction.prior_source` and `prior_samples` in the explanation.

Three complete exact successes of at least a second across different
worker counts can establish a lower setting. If CPU usage exceeds the
lower setting and barely changes along with runtime, devq can cap workers
while accounting for the measured CPU demand. For supported tools that
scale with workers, after two seconds of contention devq can use a smaller
previously observed allocation.

The timing row records CPU seconds from child exit accounting and the
highest cumulative process-tree sample as `cpu_seconds_exit` and
`cpu_seconds_tree`. The larger value determines `cpu_cores`. This preserves
observed work if a parent exits without reaping descendants. CPU activity
between the last observation and detachment can still be missed. For earlier
rows, only complete, unmerged traces can raise the historical estimate.

Some tools use more CPU than their worker setting suggests. For the latest
exact, complete run of at least a second, devq checks for an excess of at
least half a core over the worker count. A success supplies the highest
rate sustained across two consecutive intervals after the baseline.
For a successful burst above estimated average CPU, the initial threshold
adds one quarter of the difference. This margin fades linearly over four
seconds of waiting. Both thresholds round up to whole cores. For example,
a 4.3-core estimate and a 14-core burst initially need seven cores, then
five. `--explain` exposes `required_cores` and `settled_cores`. The initial
claim covers the burst up to available room. An oversized job that starts
alone can reserve at most the current CPU pool, even when its historical
worker settings came from a larger pool. Below burst capacity, devq
scales the previous worker count by the fraction of burst capacity available,
rounded up, while respecting all other limits.

For compound commands a complete exact trace can protect CPU during a
previously busy phase. Merged intervals require cumulative CPU counters
(`trace_cpu_ms`) to recover their mean. Each sample looks ahead two seconds.
This protection never exceeds the initial claim and ends with the phase.
Live demand can still raise the claim. devq runs the original command once.

An ordinary failure (exit 1–125) can raise only the CPU reservation for
15 minutes based on its average. A subsequent exact success supersedes
the failure. This signal never contributes a successful sample, reduces
a worker limit or sets a memory estimate. When it raises the estimate,
`prediction.demand_cores` shows the elevated estimate. Retry demand stays in the minimum.

Use `--single` to cap supported tools at one worker. Use `--exclusive` to
take the machine lock. Jobs without a conflicting lock can still run.
[Tool flags and environment variables](../src/commands/limits.rs) apply
cooperatively. Opaque wrappers can start more processes. See the
[admission rules](../src/scheduler/admission.rs) and the
[architecture overview](architecture.md).

For independently isolated Playwright worktrees, see
[browser locks](plugins.md#browser-locks). A shared machine lock still
blocks an exclusive job. Use `devq why` to check the scope.

## Mobile development

Run each tool directly under devq. The optional agent hook asks to wrap
recognized finite actions. It leaves queries and interactive sessions alone.
Classification uses command arguments only. `why` neither connects to devices
nor starts a simulator. devq leaves device selection and debugger attachment
to the original tools.

| Example after `devq --` | Default behavior |
| --- | --- |
| `xcrun simctl list devices`, `xcrun devicectl list devices`, `adb devices -l`, `emulator -list-avds` | Query without an exclusive lock |
| `xcrun simctl install booted App.app`, `xcrun simctl launch -w booted com.example.app` | Pool, `ios-simulator` |
| `xcrun devicectl device install app --device "$UDID" App.app` | Pool, `ios-device` |
| `adb -s "$SERIAL" install -r app.apk`, `./gradlew :app:connectedDebugAndroidTest` | Pool, `android-device` |
| `adb logcat -d` | Log dump without a device lock |
| `adb logcat`, `adb shell`, `emulator -avd Demo`, `xcrun lldb`, `xcrun simctl spawn booted log stream` | Direct interactive or streaming session |

Each group serializes its queued actions across projects, even when two
commands use different IDs. Android emulators and phones share one group.
Different groups may overlap subject to worktree locks, slots and pressure.
They share the machine lock in read mode, so an exclusive machine job
(including `--exclusive`) still blocks them.
If the sandbox denies access to a group lock, devq reports the fallback on
stderr and takes the exclusive machine lock. Use `devq status --json` to
inspect `mobile_locks`. A waiter releases partial lock sets before waiting
on a busy lock and releases its locks before sleeping for pool capacity.
Waiting for a lock consumes no slot. Once admitted, the job keeps its locks
through execution.

In a worktree with an [`isolated_ports` rule](plugins.md#browser-locks),
`devq -- xcrun simctl spawn booted launchctl list` takes the worktree and
`ios-simulator` locks. This lets an isolated headless Playwright test in
another worktree run alongside the service listing. Other simulator jobs
still wait. Use `devq why --json --rules -- xcrun simctl spawn booted launchctl list`
to check the locks without contacting the simulator.

The command must start with `xcrun` or `/usr/bin/xcrun` and select `booted`
or one simulator UUID. Shell wrappers, extra arguments, `DEVELOPER_DIR`
or `TOOLCHAINS` overrides, `--single` and `--exclusive` keep machine
exclusion for this listing.

`xcodebuild test` and `test-without-building` use the group matching
an explicit `-destination` platform. Mixed simulator and hardware destinations
or a destination with only an ID take the machine lock. Build-only actions
and tests without a destination keep their existing behavior. Xcode worker
caps still apply. For opaque scripts that need exclusive access, use
`devq --exclusive -- ./run-device-tests.sh`.

For a debugger to attach later, launch with `simctl launch --wait-for-debugger`
or `devicectl device process launch --start-stopped`. The lock ends when the
launcher exits. Adding `--console` (also `--console-pty` for simctl) makes the
session direct. Direct sessions use no slots, locks or timing rows and can
overlap queued actions on the same device. Use `--exclusive` if you need to hold
exclusive access for the whole session. A matching plugin hook or worker
rule can also keep a session queued. A nested invocation cannot release
its parent's resources. Keep live logs separate from compound build scripts.

## Configure and diagnose

Run `devq --show-policy` to inspect settings and local paths. New invocations
load the first available policy from `~/.config/devq/config.json`,
`~/.agents/config/local-workloads.json`, or the built-in default. Files do
not merge. See the [example overrides](../examples/history.json).
With learning enabled, a completed job that reached a valid sample writes
at most 32 `usage_trace` entries in its timing row. Each holds the interval
end in milliseconds since launch, peak CPU in millicores and peak RSS in MiB.
Adjacent intervals merge in memory. The daily profile omits the trace.
Set `adaptive.history.enabled` to false to disable learning and CPU/RSS trace
storage. Live adjustments and timing records, including lock intervals and
wait diagnostics, remain available.
Use `devq --queue-review` to update the daily
summary and `devq --queue-status` to read it. Existing reports gain the new
fields on the next daily refresh. Alongside `last_24h.pool`,
`started` and `unstarted` separate jobs that reached execution from those
that left the queue before starting. Each group includes `total_ms` and
wait percentiles. A cancelled wait can dominate the total while launched
jobs still have low P95.

For started jobs, `last_24h.started_after_locks` subtracts lock waits.
`started_lock_ms`, `started_fairness_ms` and `started_backfills` report
lock time, fairness delays and starts using reserved capacity. Individual
timing rows include wait by lock scope, admission checks and forecast errors.
Positive errors mean actual usage exceeded the estimate.
The longest observed quiet period of at least 30 seconds appears as
`quiet_ms` when CPU stays at or below 0.05 core and RSS changes by less
than 32 MiB per sample. This is diagnostic only. Waiting for I/O can be
intentional.

If the memory request exceeds available room, **even the first job can
wait indefinitely**. Compare `request_mib` from `--explain` with `room_mib`
from `status --json`. Check the reserve, cold estimate and recent swap
activity. Restart a waiting job to pick up policy changes.

## Evaluate policy changes

The wait loop supplies measurements, the controller proposes a reservation
and the [pool](../src/scheduler/pool.rs) publishes it under the admission
lock. The timing row includes `claim_stats` with time-weighted published
cores and extra MiB, release and increase counts, and skipped updates.
`scan_stats` reports total elapsed microseconds spent scanning, the largest
process count and reasons for incomplete observations. These counters are
written once at exit when learning is enabled.

From the project root, feed JSONL timing records to the [offline replay](../examples/replay.rs).

```sh
cargo run --locked --example replay < "$HOME/.local/state/dev-limit/timings.jsonl"
```

The example prints aggregate statistics. It skips incomplete or merged traces
and scores the reservation **before** each observation. Compare excess and
shortfall in core-seconds against a three-interval peak, and extra memory
in MiB-seconds against holding the initial request. Both runs use recorded
sample times and the same starting claim. Unobserved tails, admission delays,
missed updates and changes in sampling cadence are outside this comparison.
Use `claim_stats` for actual published reservations.

Design references include [Bazel resource accounting](https://github.com/bazelbuild/bazel/blob/master/src/main/java/com/google/devtools/build/lib/actions/ResourceManager.java),
[Linux UTIL_EST](https://docs.kernel.org/scheduler/schedutil.html#util-est)
and [Kubernetes queueing hints](https://kubernetes.io/blog/2024/12/12/scheduler-queueinghint/).
The local implementation keeps process-owned locks and never preempts jobs.
