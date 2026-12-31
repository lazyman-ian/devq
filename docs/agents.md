# Agent and Git hooks

Wrapping a command with `devq --` is enough to join the shared queue.
Hooks are optional. An agent hook asks the caller to retry a recognized
unwrapped check through devq. It never executes the submitted command,
grants permission, or rewrites the input. Keep normal approvals in place.

If your agent already runs devq 1.x or 2.x, check the [upgrade guide](upgrading.md)
before changing the executable. The hook command and event format are unchanged.

## Read queue data from an agent

Use `devq status --json` for a snapshot or `devq status --watch --json`
for one JSON object per refresh. Check `pool.busy` and `waiting.count` first.
If a job is waiting, `waiting.jobs[0]` gives the oldest job’s reason and
the resources it needs. Treat a null reading as unknown.

With devq 2.4 or later, set `DEVQ_OUTPUT=agent` in the agent’s environment
to select JSON reports by default. This also silences routine queue and
admission messages when running a command. Keep stderr for wait diagnostics
and errors. The hook works independently of this setting.

## Connect an agent

With devq 2.3 or later, preview the registration before adding it.
Earlier versions can use the manual steps below.

```sh
devq init --dry-run
devq init
devq doctor
```

By default, both commands look for existing Codex and Claude Code configuration
directories. Add `--codex`, `--claude` or both to select clients explicitly.
For example, `devq init --codex` can create a missing Codex directory.
Use absolute paths for `CODEX_HOME` and `CLAUDE_CONFIG_DIR` if you override
the defaults. Add `--json` to either command for machine-readable output.

`init --dry-run` shows the proposed command, matcher and destination without
writing files. Run the installed `devq` on your PATH. New hooks use its
absolute path and keep the symlink stable across upgrades. Repeating `init`
leaves matching registrations untouched, including a `dev-limit` alias
pointing to the same executable. If a file is invalid or a hook conflicts,
review it before retrying. Each file is replaced atomically after all selected
clients pass preflight. Both commands read Codex's `config.toml` when present.
They report a conflicting inline devq `PreToolUse` command before adding
a duplicate. Only `init` writes settings, and it edits JSON files only.

Finish saving client settings before running `init`. When updating a file,
devq takes an advisory lock and checks the contents again before replacing it.
If the file is busy or changed, review it and retry. Other editors may ignore
advisory locks, so avoid saving the same file while `init` runs.

If both clients link to the same JSON file, run `devq init --claude` once.
Its matcher covers both `Bash` and `bash`. Then run `devq doctor` to verify
both clients. When multiple versions are installed, the registered executable
must resolve to the one running the check.

`doctor` checks user-level JSON registrations, devq configuration and the
built-in hook handler without running external commands. Confirm trust and
actual hook execution in each client separately. Use `devq -- init` or
`devq -- doctor` to run an external program with either name.
Both commands exit with 0 on success, 1 when the report needs attention
and 64 for invalid options. In JSON output, check `ok`, `clients` and `errors`.

### Manual setup

Merge the `PreToolUse` group in [agent-hook.json](../examples/agent-hook.json)
into your existing hooks. Keep other groups and settings intact. If the
client cannot find `devq` on its PATH, use the absolute executable path from
`command -v devq` in the hook command.

- **Claude Code** uses `$CLAUDE_CONFIG_DIR/settings.json`, normally
  `~/.claude/settings.json`. The matcher `^[Bb]ash$`
  covers Claude Code's `Bash` and the lowercase `bash` used by DSH.
  An existing `command` of `devq` with `args: ["--hook"]` also works.
  Leave `async` and `asyncRewake` off so the client waits for the decision.
  See the [Claude Code hook reference](https://code.claude.com/docs/en/hooks).
- **DSH Desktop** can reuse that file when its Claude Code hooks plugin
  points to it. `init` leaves DSH settings untouched. Restart Desktop after
  editing the matcher so the plugin reads the new configuration. Other profiles
  need their own bridge configuration.
- **Codex** reads `$CODEX_HOME/hooks.json`, normally `~/.codex/hooks.json`.
  Set the example's matcher to `^Bash$`.
  After either setup method, review the exact command in `/hooks` and trust
  it if it matches your intended setup. Codex skips new or changed user hooks
  until reviewed.
  See [Codex hook trust](https://developers.openai.com/codex/hooks).

### Verify the hook

Test the Rust handler without running a build.

```sh
printf '%s\n' '{"tool_name":"Bash","tool_input":{"command":"cargo test"}}' | devq --hook
printf '%s\n' '{"tool_name":"bash","tool_input":{"command":"devq -- cargo test"}}' | devq --hook
```

Expect a denial with retry instructions, then `{}` for no decision.
The [handler](../src/clients.rs) also accepts `exec_command` with
`tool_input.cmd`. Test the client separately to confirm it invokes the hook.
For compound checks, keep the shell expression together, for example
`devq -- bash -lc 'cargo check && cargo test'`. Run Git and publishing steps
separately.

Tool lookups such as `command -v pytest` and `command -V make` pass through.
The hook still checks the test in `command -v pytest && pytest`. Standalone
Gradle daemon status and stop requests and Xcode build settings queries also
pass through. A separate build in the same shell command still needs devq.

## Add a local rule

Review [mobile.json](../examples/plugins/mobile.json) and save it under
`~/.config/devq/plugins.d/` with a `.json` extension. Run `devq plugins`,
`devq why -- swift test`, and `devq --explain -- check-app verify`.
The example caps `swift test` at two workers and extends hook recognition
to `check-app verify`. Lower limits still apply. These are
[declarative rules](../src/plugins.rs) loaded from your user directory.

## Queue a Git hook

Keep the original executable under a separate path with the basename
`pre-commit` or `pre-push`. For example, a Git `pre-push` wrapper in a
non-bare repository can delegate to an existing `scripts/hooks/pre-push`.

```sh
#!/bin/sh
exec devq --git-hook -- ./scripts/hooks/pre-push "$@"
```

The wrapper must point to a different executable to avoid recursion. Leave
stdin untouched so Git's ref updates reach the original script. The hook's
exit status decides whether Git continues. Keep the wrapper and original
script executable, and confirm Git's environment can find devq.
