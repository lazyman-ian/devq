# Moving to devq 3.x

## Plan the switch

Version 3 replaces the old lock protocol with a single resource table per macOS
user. Running two generations side by side can overcommit the same machine.

1. Pause submissions from terminals, agents, wrappers and Git hooks. Wait for
   all running **and waiting** jobs to finish. Leave existing lock files alone.
2. Update each entry point together. For Homebrew, run `brew update` and
   `brew upgrade lazyman-ian/goku/devq`. Keep the Jest helper beside the binary.
3. Run `devq --version`, `devq --show-policy` and `devq status --json`.
   Expect 3.x, a `foreground` scheduler and an empty `pool`. The stock build
   creates the default profile on first use. Use `devq doctor` to check hooks.
4. Resume submissions. Before reverting, pause and drain the queue again.

Use `devq` for management commands such as `init`, `doctor` and `profile switch`.
The `dev-limit` wrapper treats a leading program name as an external command.
For example, `dev-limit profile switch` is equivalent to `devq -- profile switch`.
The wrapper accepts explicit options such as `--status` and rejects empty input.
   A custom distribution must switch profiles while idle before taking over.

## Update wrappers and settings

| Intent | Command in 3.x |
| --- | --- |
| Let devq choose the available capacity | `devq -- command` |
| Limit a supported tool to one worker | `devq --single -- command` |
| Take the machine lock for a conflicting operation | `devq --exclusive -- command` |

Remove `--light` and `--heavy`. The machine lock only excludes other jobs
that need access to that resource. A single worker can still launch a tool
that uses multiple cores.

Review `~/.config/devq/config.json` and any fallback policy listed in
[configuration](scheduling.md#configure-and-diagnose). The default is `{}`.
Keep custom limits only where you intend them.

- Remove `workers` to let one job use the whole available budget. A value
  of `3` copied from 1.x still caps each job at three workers.
- Drop `light_jobs`, `heavy_jobs` and the old lane expansion, borrowing and
  promotion thresholds. For explicit tuning, start with the
  [current settings](../examples/history.json). `cold_mib` is a single
  initial estimate. Its default scales with RAM.
- Learning is now enabled by default. Set `adaptive.history.enabled` to
  `false` to skip learning and usage traces. Basic timing records and live
  reservation updates continue.

## Upgrade plugin files

devq 3.0.0 reads v1 JSON plugins. Version 3.1.0 requires v4.
Before switching, copy the entire plugin directory to a draft and keep
the originals for rollback. Set `version` to `4` and rewrite each flat rule.
Move conditions such as `command`, `args_prefix` and `marker` into `when`
and effects such as `max_workers` and `hook` into `require`.
Use the new executable to run
`devq plugins check ./draft --json`. Replace the installed set and verify
`devq plugins --json` before resuming submissions. If reverting to 3.0.0,
restore its matching plugin files too. See [plugin checks](plugins.md#check-a-proposed-set).

## Check sandboxes and monitoring

The hook remains `devq --hook`. If a sandbox restricts lock writes, use
`lock_file` from `devq --show-policy` to locate the per-user lock directory.
Allow file creation, atomic replacement and event observation in that
directory. Keep the directory private to the user. The stable gate and
`state.json` must remain together. Do not remove them to clear a wait.

Read `pool.busy`, `pool.jobs` and `waiting.count` in `status --json`. Treat
`slot` as a job ID. A lock-only job can have no worker allocation.
Use `status --brief --json` for a smaller snapshot. It omits command
summaries and sensor data. See [scheduling](scheduling.md) for examples.
