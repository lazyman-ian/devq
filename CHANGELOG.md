# Changelog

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
