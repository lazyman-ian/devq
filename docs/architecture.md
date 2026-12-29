# How devq decides when to start a job

Each invocation owns its foreground child. The processes coordinate through
per-user file locks. Three questions have different answers and lifetimes.

| Question | Owner | Lifetime |
| --- | --- | --- |
| What will this command need? | [Command classification](../src/commands.rs), [plugins](../src/plugins.rs) and [history](../src/history.rs) produce a worker ceiling, lock scopes and forecast. | One invocation |
| What fits now? | [Admission](../src/scheduler/admission.rs) evaluates that plan against one sample, the current capacity and the [queue turn](../src/scheduler/waiters.rs). | One attempt |
| Who owns capacity? | [Pool](../src/scheduler/pool.rs) publishes the claim while holding the admission gate and the slot lock. [Feedback](../src/scheduler/controller.rs) can revise the claim. | From publication until the owner closes the slot |

The [resource request](../src/commands/requirements.rs) keeps the original
shared-service match alongside the resulting lock plan. A worktree can cover
the port requirement while the launch still needs the original restriction
on history-based worker tuning. [Rule tracing](plugins.md#explain-a-match)
explains these decisions before admission. Only the scheduler acquires locks.

The [plugin loader](../src/plugins/loader.rs) validates a whole directory
before exposing its rules. Only the installed set participates in matching.
[`devq plugins check`](plugins.md#check-a-proposed-set) uses the same parser
and returns a description without loading the user's current plugins.

```mermaid
flowchart TD
    A[Classify and forecast] --> B[Acquire resource locks]
    A --> X[Explain forecast and stop]
    B --> C[Under the admission gate, sample host and scan slots]
    C --> D[Determine turn and evaluate plan]
    D -->|Wait| E[Refresh waiter and release gate and resources]
    E -->|Wake or timeout| B
    D -->|Grant| F[Lock slot and publish claim]
    F --> G[Account for backfill and release gate]
    G --> H[Run child and update claim]
    H --> I[Close locks, record outcome and notify]
```

Direct and nested routes leave before pool admission. A nested command
inherits its enclosing budget. See [scheduling](scheduling.md) for the
resource rules and [agent integration](agents.md) for the hook boundary.

## Where a new integration belongs

| Change | Start here | Contract to preserve |
| --- | --- | --- |
| A new assistant or editor | [Client protocols](../src/clients.rs) | Decode the command and absolute working directory. Ask the [shell classifier](../src/commands/hook.rs) once and encode the result in the client's protocol. |
| A new wrapper or worker flag | [Launcher resolution](../src/commands/limits/launcher.rs) and [tool limits](../src/commands/limits.rs) | Keep the wrapper and executable intact. Apply the allocated ceiling to the tool's own arguments, honoring smaller limits and argument separators. |
| A new operating system | [Platform selection](../src/platform.rs) and the [macOS implementation](../src/platform/macos.rs) | Provide the per-user queue directory, shared clock, host readings, child resource usage, and release notifications. Keep the queue format stable. |

Clients that use the same PreToolUse payload share an adapter. A hook can
decline an unwrapped finite job or return no decision. It never grants
permission or launches the job. The foreground CLI owns execution. For
example, with `pnpm exec -- vitest run`, launcher resolution identifies
`vitest` and the worker adapter changes only the arguments after it.
For project markers and environment limits, check the [plugin rules](plugins.md)
before adding a native adapter.

macOS is the only supported platform. The build selects its backend at
compile time. [Host sampling](../src/host.rs) owns retries and test readings.
The backend keeps Mach, Foundation and kqueue calls out of admission.
Missing readings remain unknown. The queue still uses Unix file locks,
file descriptors and signal handling. A non-Unix port must also provide
equivalent ownership, cancellation and argument handling.

## Why these boundaries matter

**Keep foreground ownership local.** A central scheduler could maintain
one complete queue and choose the next job directly. It would also need
to survive restarts and reconcile children owned by other processes.
devq keeps signal forwarding, exit status and slot lifetime in the parent
that launched the command. The trade-off is a serialized sampling step and
an incomplete view of waiters. Keep history reads and command inspection
outside the admission gate.

**Reproduce a decision without a live Mac sample.** The [rust-analyzer
architecture](https://rust-analyzer.github.io/book/contributing/architecture.html)
keeps analysis inputs in memory and keeps I/O outside analysis. In devq,
the outer loop supplies age, sensor readings, usage and queue order.
`Plan::decide` returns either a grant with a slot number, workers and
initial CPU claim, or a typed wait reason. Diagnostics render the result.
Changing a log label cannot change whether a job waits.

**Commit only a successful start reservation.** The [Kubernetes Scheduling
Framework](https://kubernetes.io/docs/concepts/scheduling-eviction/scheduling-framework/)
separates scheduling, reservation and cleanup, and uses events to trigger
reconsideration. Here a release event prompts a fresh attempt. The gate
covers the scan, decision and publication so two processes cannot both
spend the same headroom. A failed slot write drops the file handles before
any backfill is charged. Cancellation tries to withdraw a waiter without
blocking. A stale waiter expires, while slot ownership follows the kernel
lock. Advisory queue records can be missing on a read-only gate.

**Keep priority when filling a gap.** [Slurm
backfill](https://slurm.schedmd.com/sched_config.html#backfill) uses job
time limits to protect expected starts. Local commands rarely have reliable
time limits. devq protects a slot and resource amounts, and spaces out
exceptions. For example, if the head needs four cores and only one is free
after six seconds, the earliest registered one-core job can take the
opportunity even if that job arrived less than two seconds ago. The policy
cannot guarantee a start time.

## Check a change

- For prediction changes compare `--explain` with admission at the same
  age. Both use `Forecast`. A pressure test always forecasts the entire pool.
  With a smaller pool than the historical demand, the initial reservation
  stays within the current budget. Live usage may later exceed it.
- For policy changes replay the inputs in the [admission tests](../src/scheduler/admission.rs).
  Vary age, spare cores, memory pressure, swap and slot availability independently.
  Exercise ordering with explicit arrival times and process IDs in the
  [waiter tests](../src/scheduler/waiters.rs).
- For changes to ownership, signals or wakeups run the
  [compatibility](../tests/queue_compat.mjs) and [contention](../tests/contention.mjs)
  suites through [the check script](../scripts/check.sh). These use isolated
  fixture locks and real competing processes. Keep the tick cache, waiter
  extension and whole-core slot prefix readable across versions.
