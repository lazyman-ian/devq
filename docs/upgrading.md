# Moving from devq 1.x to 2.x

## Plan the switch

Version 2 replaces the two queues with one CPU and memory pool. Their slot
locks differ. Mixing versions can admit more work than the Mac can handle.

1. Pause new submissions from shells, agents and Git hooks. Let running
   **and waiting** jobs finish. Check the submitting terminals as well as
   `devq status`. A waiting command can be alive without holding a slot.
2. Update wrappers and any monitoring scripts using the tables below.
   Keep existing lock files in place.
3. Upgrade all entry points used by the same macOS user. For Homebrew,
   run `brew update` and `brew upgrade lazyman-ian/goku/devq`. For manual
   installations, keep the matching Jest helper beside the executable.
4. Check the binary selected by each agent and terminal. An absolute path
   in a hook can point to a different copy than the shell uses.

```sh
command -v devq
devq --version
devq --show-policy
devq why -- cargo test
devq status --json
```

Expect version 2.x, a `balanced` scheduler and a `pool` object in status.
If reverting to 1.x, let the entire 2.x queue drain first.

## Update wrappers and settings

| Intent | Command in 2.x |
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
  reservation updates continue. Plugin files still use schema version 1.

## Check sandboxes and monitoring

The hook remains `devq --hook`. If a sandbox restricts lock writes, use
`lock_file` from `devq --show-policy` to locate the per-user lock directory.
Pool slots use `dev-limit-pool-N.lock` for N from 1 through `adaptive.cores`.
Retain access to admission, memory and applicable resource locks. Limit
new permissions to the files required by that client.

| Measurement | Field in 2.x |
| --- | --- |
| Active jobs | `pool.busy` in `status --json` |
| CPU reserved across active jobs | `pool.reserved_cores` in `status --json`, possibly fractional |
| Additional memory reserved and remaining | `reserved_mib` and `room_mib` in `status --json` |
| Recent queue wait distribution | `last_24h.pool` from `--queue-status` after a new `--queue-review` |

Treat a null reading as unknown. A process may be updating a reservation.
See [scheduling](scheduling.md) for the distinction between worker limits,
reserved capacity and measured use.
