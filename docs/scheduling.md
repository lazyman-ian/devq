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

## Mobile development

Run each tool directly under devq. The optional agent hook asks to wrap
recognized finite actions. It leaves queries and interactive sessions alone.
Classification uses command arguments only. `why` neither connects to devices
nor starts a simulator. devq leaves device selection and debugger attachment
to the original tools.

| Example after `devq --` | Default behavior |
| --- | --- |
| `xcrun simctl list devices`, `xcrun devicectl list devices`, `adb devices -l`, `emulator -list-avds` | Light query without an exclusive lock |
| `xcrun simctl install booted App.app`, `xcrun simctl launch -w booted com.example.app` | Heavy, `ios-simulator` |
| `xcrun devicectl device install app --device "$UDID" App.app` | Heavy, `ios-device` |
| `adb -s "$SERIAL" install -r app.apk`, `./gradlew :app:connectedDebugAndroidTest` | Heavy, `android-device` |
| `adb logcat -d` | Light log dump |
| `adb logcat`, `adb shell`, `emulator -avd Demo`, `xcrun lldb`, `xcrun simctl spawn booted log stream` | Direct interactive or streaming session |

Each group serializes its queued actions across projects, even when two
commands use different IDs. Android emulators and phones share one group.
Different groups may overlap subject to worktree locks, slots and pressure.
They share the machine lock in read mode, so an exclusive machine job
(including `--heavy` or an older runner holding that lock) still blocks them.
If the sandbox denies access to a group lock, devq reports the fallback on
stderr and takes the exclusive machine lock. Use `devq status --json` to
inspect `mobile_locks`. A group can be busy while its owner waits for a slot.
Waiting for a lock consumes no slot.

`xcodebuild test` and `test-without-building` use the group matching
an explicit `-destination` platform. Mixed simulator and hardware destinations
or a destination with only an ID take the machine lock. Build-only actions
and tests without a destination keep their existing behavior. Xcode worker
caps still apply. For opaque scripts that need exclusive access, use
`devq --heavy -- ./run-device-tests.sh`.

For a debugger to attach later, launch with `simctl launch --wait-for-debugger`
or `devicectl device process launch --start-stopped`. The lock ends when the
launcher exits. Adding `--console` (also `--console-pty` for simctl) makes the
session direct. Direct sessions use no slots, locks or timing rows and can
overlap queued actions on the same device. Use `--heavy` if you need to hold
exclusive access for the whole session. A matching plugin hook or worker
rule can also keep a session queued. A nested invocation cannot release
its parent's resources. Keep live logs separate from compound build scripts.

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
