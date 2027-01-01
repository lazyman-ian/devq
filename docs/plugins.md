# Plugins

devq 3.1.0 accepts **only version 4** of the JSON plugin format. A single
unsupported file invalidates the whole set, even when disabled. The stock
binary reads regular `*.json` files in
`~/.config/devq/plugins.d/` once per invocation, in filename order. Edit a
file or set `"enabled": false` for the next invocation. Running and waiting
jobs keep their original limits. A missing directory means no plugins.

## Start with an example

From the checkout or an extracted archive, run the commands below. Choose a
different filename if you already use `mobile.json`.

```sh
devq plugins capabilities --json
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

Copy **all** the files you intend to keep into a separate directory.
Set `version` to the number `4`. Move each flat rule's conditions into
`when` and its effects into `require`. Older versions and flat rules are
rejected even when disabled. Use the target binary to run
`devq plugins check ./draft --json` before replacing installed files.
The command reads only that directory, so it works even if a broken
installed file prevents `devq plugins` from listing your rules.

Use an existing directory. Neither the directory itself nor a plugin file
may be a symlink. A missing directory, a disallowed symlink or an invalid
plugin causes exit code 64 and a diagnostic on stderr. The check uses
the same filename order, size limit, duplicate-name check and rule
validation as normal loading, including disabled files. Success prints the
same list as `devq plugins --json`, with `name`, `version`, `enabled` and
`rules` (the rule count) for each file. An empty directory yields `[]`.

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
order, including a cap that another rule lowers further. A reference adds
its `template` name to that source.

Trace version 1 also lists resource decisions in `resources`. For example,
`{"rule":"shared-service","result":"worktree"}` means the worktree lock
covers that check. See `plan.locks`, `plan.quotas` and `plan.budget` for the merged requests.
A direct route supplies its reason in `route` and leaves both lists empty.
Runtime fallback decisions can only be observed when the job runs.

Use `--rules` once before `--` with `why --json`. Ordinary JSON, `--explain`
and timing records omit the trace. Arguments following `--` belong to the
target command.

## Version 4

Set `version` to 4. Use a unique `name` of 1–64 letters, digits, dots,
underscores or hyphens, starting with a letter or digit. `enabled` defaults
to true. Each row in the nonempty `rules` array has two fields.

- `when` lists one or more conditions. They must all match.
- `require` contains one or more effects or names a template in the same file.

Define reusable effect objects in the optional `templates` map. Template names
follow the plugin naming rules. Each template is checked even if unused.
Templates cannot reference other templates. Multiple matching rows combine
their effects, so a separate row can add a limit to a shared template.

| Condition | Match |
| --- | --- |
| `command` | Exact executable basename, case sensitive |
| `args_prefix` | Exact sequence of arguments immediately after the executable |
| `arg_before_separator` | One exact argument anywhere before the first standalone `--` in the tool arguments |
| `marker` | Regular file relative to the Git worktree root. Symlinks and traversal are rejected |

| Effect | Behavior |
| --- | --- |
| `max_workers` | Positive integer that can lower the worker ceiling |
| `worker_env` | Array of worker-count environment names to set on the child |
| `hook` | When true, include this command in PreToolUse checks. Requires `command` |
| `isolated_ports` | When true, permit separate locks for worktree-specific port checks. Requires `marker` |
| `locks` | Array of named locks with `shared` or `exclusive` access |
| `quotas` | Array of positive counts for a pool and purpose |
| `budget` | Positive minimum and maximum workers and a minimum memory reservation in MiB |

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

## Combine capabilities

Run `devq plugins capabilities --json` to see each field, its kind and its
provider, even with a broken installed file. This example requests a port,
a slot in an existing pool and a worker budget together.

```json
{
  "version": 4,
  "name": "integration",
  "templates": {
    "browser-check": {
      "locks": [{"key": "tcp:4800", "access": "exclusive"}],
      "quotas": [{"pool": "browser", "purpose": "suite", "count": 1}],
      "budget": {"min": 1, "max": 2, "mib": 512}
    }
  },
  "rules": [
    {
      "when": {"command": "check-app", "arg_before_separator": "--browser"},
      "require": "browser-check"
    },
    {"when": {"command": "browser-smoke"}, "require": "browser-check"}
  ]
}
```

With a configured `browser` pool, preview `devq why --json --rules -- check-app
verify --browser`. The rule skips `check-app verify -- --browser`. A match
requests a lock on the port among participating jobs. It does not bind a socket.

Exclusive access wins over shared access. For each pool the largest request
for each purpose counts once. Different purposes add up. Worker ranges must
overlap and the largest memory floor applies. A lock alone preserves automatic
budgeting. The directory check validates each rule, including disabled files.
The planner checks the actual pool, its capacity and conflicts between matching
rules and command-line flags. Git operations that route directly to Git skip
planning. A managed Git hook submits its own check.

## Extend a distribution

A trusted Rust [`Plugin`](../src/foreground/plan.rs) can return a static slice
from `capabilities()`. Use [`Capability::condition`](../src/plugins/capabilities.rs)
to compile a field into a deterministic test of the executable basename and
arguments. The hook and planner use the same test. Use `Capability::effect`
to compile a field into one or more `Effect` values. A rule can combine
fields from different providers. Duplicate field registrations and unknown
fields fail validation. Update the provider revision when changing its behavior.

For example, this entry adds a worker ceiling and a child environment variable
under one field. It can appear in a plugin's static capability slice.

```rust
Capability::effect("suite_workers", |raw| {
    let limit = serde_json::from_str(raw.get())?;
    Ok(vec![Effect::MaxWorkers(limit), Effect::WorkerEnv("SUITE_WORKERS".into())])
})
```

Register the plugin in the slice passed to `devq::run`. A distribution can
load a read-only policy snapshot at startup and supply its JSON documents
through `Plugin::documents()`. Bind `revision()` to the snapshot digest.
Profile initialization and switching validate the documents. Drain the queue
before selecting a different revision. Existing fields and templates can
change independently of the binary. New native capabilities require a build.
Rust code runs with the host's privileges. The host allocates and releases
resources.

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
