# How devq schedules work

Every queued foreground invocation competes for the same macOS user's slots across
terminals, projects, and agents. File locks coordinate the processes without a
daemon. A nested invocation inherits the active budget. Long-running servers
and watch commands hold a slot until they exit.

## Follow one job

```sh
devq why -- swift test
devq -- swift test
```

Run the first command in the intended working directory. It reports the execution route,
worker ceiling, and any exclusive locks without starting the tests. The second
command waits for admission and runs the tests. In another terminal, use
`devq status --watch` to see occupancy and pressure every two seconds.
`devq --explain -- swift test` and `devq status --json` give machine-readable
snapshots. Actual admission can change as other jobs finish.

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

Memory must fit after subtracting the protected amount and running reservations
from available memory. The fraction of physical RAM remaining also limits
the share of the CPU budget a new job can use. For example, on an 18-core
Mac with 128 GiB RAM, the pool has 15 cores. With 40 GiB left after reserves,
a job can get up to four workers. Less CPU headroom can lower that further.
Critical memory pressure or a burst of swap-outs pauses
admission. A waiting job holds no CPU or memory reservation. A slot release or a reduction
of at least one core or 512 MiB wakes waiters. They also retry after 1.75
seconds so a recent tick baseline can still be used. Jobs that fit can start before earlier waiters.
If the memory pressure sensor is unavailable, `memory_source` shows
`vm-swap` when VM counters are available. With less than one eighth of RAM
left after reserves, that fallback allows at most one worker per new job.
Without VM counters, only an empty pool can admit one worker.
The admission gate caches raw CPU ticks for up to two seconds. A job that
runs for at least a second can refresh the cache as it exits. With no usable
baseline, the minimum sample window is 50 ms on hosts with eight or more
logical cores and 100 ms on smaller hosts. Each launch checks current load,
temperature and memory.

### While a job runs

Worker limits, child processes and resource locks stay in place. The waiting
parent samples its process tree after 150 ms, then normally every one to
four seconds. A rise can increase the reservation at the next sample.
After three complete intervals, devq can return spare capacity to the pool.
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
has a soft five-millisecond budget checked every eight processes, with a
limit of 512 processes. A deadline or capacity hit slows the next scan to
four seconds. A system call can overrun the deadline.
Updates skip a busy admission lock and retry at a later sample. Short peaks
can fall between samples, and jobs can become busy together after capacity
has been reused. devq adjusts future admissions without suspending jobs.

### Estimating demand

By default devq examines up to 12 successful measurements of a command in
the same working directory over 30 days. For each metric it takes the larger
of the latest value and the 90th percentile. It adds 25% to peak memory.
After three complete samples the memory floor falls to 128 MiB. A lower
worker ceiling requires at least three complete runs with more workers
than estimated CPU demand, rounded up. If a run reached that demand while
using its full allocation, the next job can grow with available capacity.
When exact history is sparse, devq can borrow measurements for the same
directory, tool and operation, such as `go build` with different targets.
Exact peaks still set a floor during this fallback. Recognized literal shell
chains can share target lists while retaining their command order, operators
and directory changes in the digest. Opaque scripts keep their full argument
identity. Queue time never contributes to demand.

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
An ordinary failure (exit 1–125) can raise only the CPU reservation for
15 minutes based on its average. A subsequent exact success supersedes
the failure. This signal never contributes a successful sample, reduces
a worker limit or sets a memory estimate. When it raises the estimate,
`prediction.demand_cores` shows the additional floor.

Use `--single` to cap supported tools at one worker. Use `--exclusive` to
take the machine lock. Jobs without a conflicting lock can still run.
[Tool flags and environment variables](../src/commands/limits.rs) apply
cooperatively. Opaque wrappers can start more processes. See the
[admission code](../src/scheduler/pool.rs).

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
inspect `mobile_locks`. A group can be busy while its owner waits for a slot.
Waiting for a lock consumes no slot.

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
Set `adaptive.history.enabled` to false to disable learning and trace storage.
Live adjustments and timing records remain available.
Use `devq --queue-review` to update the daily
summary and `devq --queue-status` to read it.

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
