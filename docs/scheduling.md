# How devq schedules work

Every foreground invocation competes for the same macOS user's slots across
terminals, projects, and agents. File locks coordinate the processes without a
daemon. A nested invocation inherits the active budget. Long-running servers
and watch commands hold a slot until they exit.

## Follow one job

```sh
devq why -- swift test
devq -- swift test
```

Run the first command in the intended working directory. It reports the lane,
worker ceiling, and any exclusive locks without starting the tests. The second
command waits for admission and runs the tests. In another terminal, use
`devq status --watch` to see occupancy and pressure every two seconds.
`devq --explain -- swift test` and `devq status --json` give machine-readable
snapshots. Actual admission can change as other jobs finish.

## Defaults

The [built-in policy](../examples/default.json) has two light slots for
recognized small checks, each with one worker. Larger and unknown commands
normally share two heavy slots with up to three workers per job.

| Heavy admission example | Target jobs | Workers per new job |
| --- | ---: | ---: |
| Memory warning, serious thermal pressure, or CPU at least 85% | 1 | 1 |
| Fair thermal state or CPU at least 70% | 2 | 2 |
| Both normal slots busy, CPU below 55% and healthy readings for 12 seconds | 3 | 2 |

Pressure takes priority. A cooldown delays expansion, and missing readings
prevent the extra slot. Running jobs retain their budgets. Worker caps rely on
[supported flags and environment variables](../src/commands/limits.rs).
Opaque wrappers and tools that ignore these hints can start more processes.

Use `--light` for a short independent helper. It cannot force a recognized
heavy suite into a light slot. Use `--heavy` for work that needs the shared
machine lock. This lock serializes jobs that request it. Other jobs may still
run. See [classification](../src/commands.rs) and
[admission rules](../src/scheduler/resources.rs).

## Configure and diagnose

Run `devq --show-policy` to inspect settings and local paths. New invocations
load the first available policy from `~/.config/devq/config.json`, the legacy
`~/.agents/config/local-workloads.json`, or the built-in default. Files do
not merge. An invalid policy produces an error. Drain active and queued work
before changing slot counts.

Timing records are local even when history-based scheduling is off, as it is
by default. Use `devq --queue-review` to update the summary and
`devq --queue-status` to read it. Compare waiting time separately from runtime.

The [history example](../examples/history.json) adds resource estimates,
memory reservations, and opportunities for eligible short jobs to use spare
capacity. Tune the example to your Mac before using it. If available memory
minus `reserve_mib` and active reservations never covers the job's request,
**even the first job can wait indefinitely**. Compare `request_mib` from
`--explain` with `room_mib` from `status --json`. Check the cold-start
estimates and recent swap activity. Cancel the waiter, adjust the policy,
and launch it again to pick up the change.
