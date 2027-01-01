# How devq decides when to start a job

Each invocation owns its foreground child. A short per-user file lock protects
one [resource table](../src/foreground/state.rs). Processes do their own
planning, host sampling, child supervision and cleanup. No service runs between jobs.

```mermaid
flowchart TD
    A[Resolve command, plugins and forecast] --> X[Explain and stop]
    A --> B[Sample host if a budget is needed]
    B --> C[Check the full request under the gate]
    C -->|Wait| D[Record waiter and release gate]
    D -->|Wake| B
    C -->|Grant| E[Publish all claims and release gate]
    E --> F[Run child and update claim]
    F --> G[Release, notify and record outcome]
```

The [planner](../src/foreground/plan.rs) combines named locks, quotas and a
worker and memory budget. [Adapters](../src/foreground/adapters.rs) add
constraints. A host can compile a trusted Rust extension into a separate
executable. It runs with the caller's permissions. The stock CLI loads
[declarative plugins](plugins.md) from the user directory. Each decision
table pairs `when` conditions with inline or shared `require` constraints.
A distribution can supply an independently versioned snapshot. Its provider
revision participates in the queue profile and appears in
`devq --show-policy` under `policy_revisions`.

The [admission loop](../src/foreground/admit.rs) rechecks the profile and
available quantities under the gate. It replaces the table atomically, then
unlocks before starting the command. A notification prompts another check.
It never grants ownership. The [controller](../src/foreground/phase.rs)
can revise reservations while the worker ceiling stays fixed.

## Where a new integration belongs

| Change | Start here | Contract to preserve |
| --- | --- | --- |
| A new rule condition or effect | [Capability registry](../src/plugins/capabilities.rs) and [plugin guide](plugins.md) | Register a field on a compiled plugin. Reuse typed resource requests and leave admission to the host. |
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

An owner is identified by process ID and start time. A dead parent can leave a
live child. Other submissions can reclaim a bound entry after both identities
are gone. During launch the child records its PID in a temporary file and
checks that its parent is still present before executing the command. If the
parent dies before it can bind the child, the next submission checks that
file. It reclaims an abandoned launch and protects a live child. If the
evidence is inconclusive, the reservation stays in place.
Check `devq status --brief --json` and independently verify that the work has
stopped before using `devq profile resolve ID --confirmed-stopped`. Resolution
refuses a live owner, a live recorded child or a changed snapshot.

Profile changes require an empty queue. The stock executable shares a versioned
profile across package upgrades. A compiled distribution also binds the image
and extension revisions. Direct routes skip admission. Nested work can reuse
a verified ancestor's grant within its limits.

## Check a change

Run [the check script](../scripts/check.sh) on macOS. The [foreground tests](../tests/foreground.mjs)
exercise competing claims, cancellation, timeouts, recovery, host readings
and profile transitions. The [panel test](../tests/panel.mjs) uses the same
isolated queue for the dashboard and child. A separate fixture runs the
historical protocol tests as a reference. It is never installed.
