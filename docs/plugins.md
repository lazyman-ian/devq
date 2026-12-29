# Plugins

A plugin is a versioned JSON document. devq reads regular `*.json` files in
`~/.config/devq/plugins.d/` once per invocation, in filename order. Edit a
file or set `"enabled": false` for the next invocation. Running and waiting
jobs keep their original limits. A missing directory means no plugins.

## Start with an example

From the checkout or an extracted archive, run the commands below. Choose a
different filename if you already use `mobile.json`.

```sh
devq plugins check examples/plugins
mkdir -p ~/.config/devq/plugins.d
cp -n examples/plugins/mobile.json ~/.config/devq/plugins.d/
devq plugins --json
devq why -- swift test
devq --explain -- check-app verify
```

[mobile.json](../examples/plugins/mobile.json) limits Swift tests and registers
a custom verification tool. [ports.json](../examples/plugins/ports.json)
opts specific worktrees into independent port locks. Only use the latter when
the project already allocates distinct ports for each worktree.

## Check a proposed set

Put **all** the v1 files you intend to keep in a separate directory, including
unchanged plugins. Run `devq plugins check ./draft --json` to validate them
together. The command reads only that directory, so it works even if a broken
installed file prevents `devq plugins` from listing your rules.

Use an existing directory. Neither the directory itself nor a plugin file
may be a symlink. A missing directory, a disallowed symlink or an invalid
plugin causes exit code 64 and a diagnostic on stderr. The check uses
the same filename order, size limit, duplicate-name check and rule
validation as normal loading, including disabled files. Success prints the
same list format as `devq plugins --json`. An empty directory yields `[]`.

Each scan reads files relative to an open directory handle. The check
compares filenames and contents across two scans. If they differ, finish
editing and retry. Run the check again after any later edit.

The check leaves the installed set untouched. It validates declarations
without checking whether a marker exists or an application uses independent
ports. After installation, use `devq why --json --rules` in the target worktree
to check actual matches. Let affected jobs finish before changing isolation
rules, since queued jobs retain their original lock requests.

## Explain a match

Run `devq why --json --rules -- swift test` to preview the command without
starting it. With the mobile example installed, `rule_trace.sources` includes
`{"plugin":"mobile","rule":1,"effects":["max_workers"]}`. The rule number
starts at 1 within each plugin. Every matching rule appears in evaluation
order, including a cap that another rule lowers further.

Trace version 1 also lists resource decisions in `resources`. For example,
`{"rule":"shared-service","result":"worktree"}` means the worktree lock
covers that check. Look at `locks` for the complete set of requested scopes.
A direct route supplies its reason in `route` and leaves both lists empty.
Runtime fallback decisions can only be observed when the job runs.

Use `--rules` once before `--` with `why --json`. Ordinary JSON, `--explain`
and timing records omit the trace. Arguments following `--` belong to the
target command.

## Version 1

Set `version` to 1. Use a unique `name` of 1–64 letters, digits, dots,
underscores or hyphens, starting with a letter or digit. `enabled` defaults
to true. Each item in the nonempty `rules` array needs at least one condition
and one effect. Conditions in a rule must all match.

| Condition | Match |
| --- | --- |
| `command` | Exact executable basename, case sensitive |
| `args_prefix` | Exact sequence of arguments immediately after the executable |
| `marker` | Regular file relative to the Git worktree root. Symlinks and traversal are rejected |

| Effect | Behavior |
| --- | --- |
| `max_workers` | Positive integer that can lower the worker ceiling |
| `worker_env` | Array of worker-count environment names to set on the child |
| `hook` | When true, include this command in PreToolUse checks. Requires `command` |
| `isolated_ports` | When true, permit separate locks for worktree-specific port checks. Requires `marker` |

All matching rules contribute. The smallest cap wins, including limits from
the scheduler and nested parent. Environment names are combined and existing
smaller positive counts are preserved. Use uppercase names ending in
`WORKERS`, `WORKERS_OVERRIDE`, `WORKER_COUNT`, `MAX_THREADS`, `MAX_FORKS`,
`CONCURRENCY` or `BUILD_JOBS`, with optional underscore-separated prefixes.
Names starting with `DEV_LIMIT_` or `DEVQ_` are reserved. A custom tool must
read the variable for it to have any effect.

The runner matches its argument vector. Hook inspection can also see individual
shell segments. For predictable matching, wrap the tool directly. Marker lookup
supports straightforward `-C` paths and literal directory changes. Ambiguous
targets keep the machine lock. Device operations still require shared access.

Each plugin is limited to 64 KiB. Unknown fields, duplicate names, invalid rules
and symlinked plugin files fail validation. Use `devq plugins` for a diagnostic.
Move a broken file outside the directory or give it a non-JSON extension.
Plugins are data only. A repository cannot install one by supplying a marker.
They cannot run scripts, grant agent permissions or replace the original command.

## Browser locks

With an `isolated_ports` rule, a headless Playwright test can take the
worktree lock plus a shared machine lock in either of these cases.

- The command runs `node <allocator.mjs> -- playwright test` and the
  allocator resolves to the exact marker configured in the port rule.
- The worktree also contains a regular `.devq/isolated-browser` file
  declaring that direct `playwright test` runs use independent ports,
  profiles and output directories. Only add it where this is guaranteed.

Check for `worktree` and `browser-shared` with `devq why`. Shared browser
jobs in different worktrees may overlap. The same worktree stays serialized.
Explicit exclusivity, UI or debug mode, custom configuration or output
arguments, port overrides and recognized remote endpoints keep machine
exclusion. The scheduler never launches the allocator to inspect a command.
