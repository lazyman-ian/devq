# Agent and Git hooks

Wrapping a command with `devq --` is enough to join the shared queue.
Hooks are optional. An agent hook asks the caller to retry a recognized
unwrapped check through devq. It never executes the submitted command,
grants permission, or rewrites the input. Keep normal approvals in place.

If your agent already runs devq 1.x, check the [upgrade guide](upgrading.md)
before changing the executable. The hook command and event format are unchanged.

## Connect an agent

Merge the `PreToolUse` group in [agent-hook.json](../examples/agent-hook.json)
into your existing hooks. Keep other groups and settings intact. If the
client cannot find `devq` on its PATH, use the absolute executable path from
`command -v devq` in the hook command.

- **Claude Code** uses `~/.claude/settings.json`. The matcher `^[Bb]ash$`
  covers Claude Code's `Bash` and the lowercase `bash` used by DSH.
  See the [Claude Code hook reference](https://code.claude.com/docs/en/hooks).
- **DSH Desktop** can reuse that file when its Claude Code hooks plugin
  points to it. Restart Desktop after editing the matcher so the plugin reads
  the new configuration. Other profiles need their own bridge configuration.
- **Codex** reads `$CODEX_HOME/hooks.json`, normally `~/.codex/hooks.json`.
  Review the exact command in `/hooks` and trust it if it matches your
  intended setup. New or changed user hooks are skipped until reviewed.
  See [Codex hook trust](https://developers.openai.com/codex/hooks).

Test the Rust handler without running a build.

```sh
printf '%s\n' '{"tool_name":"Bash","tool_input":{"command":"cargo test"}}' | devq --hook
printf '%s\n' '{"tool_name":"bash","tool_input":{"command":"devq -- cargo test"}}' | devq --hook
```

Expect a denial with retry instructions, then `{}` for no decision.
The [handler](../src/commands/hook.rs) also accepts `exec_command` with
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
