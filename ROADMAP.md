# devq roadmap

[中文路线图](ROADMAP.zh-CN.md) · [Milestones](https://github.com/lazyman-ian/devq/milestones) · [Open pull requests](https://github.com/lazyman-ian/devq/pulls)

Keep one Mac responsive when several coding agents work across projects.
Let them read and plan in parallel. Coordinate the expensive steps they
start, including work in another process or VM. Keep foreground commands,
streams, signals and exit status intact without a scheduling daemon.
Future versions are planning targets. See the [changelog](CHANGELOG.md)
for shipped features.

## Released · 2.2 · Explain and bound queue waits

A pre-push check can look stuck while another terminal builds an app.
The submitting terminal now reports the lock or the CPU and memory
needed versus available. Missing readings appear as `?` on stderr.

- Use `devq --max-wait 30s -- cargo test` to bound the wait for resource
  locks and pool admission. Expiry before admission returns 124 and the
  command never starts. Running jobs and unlimited waits keep their defaults.
- [Live and daily summaries](docs/scheduling.md) show memory time including
  swap waits. They distinguish failed preflight checks, interruptions and
  timeouts and flag incomplete coverage.
- The hook lets `command -v pytest` through and still recognizes the test
  in `command -v pytest && pytest`. Explicit worker counts such as Cargo's
  `-j8` are capped at the allocation. Configured Playwright runs default to
  one worker. Pass `--workers=2` to request up to two.

Keep isolated regression tests for cancellation, deadline races and old
timing records. After an interrupted wait the next eligible job must start.

## Next · 2.3 · Verify setup and worker limits

- Add a read-only setup check for conflicting installations, policy sources,
  plugins and the Jest helper. Distinguish a working [hook](docs/agents.md)
  from evidence that the client actually invoked it.
- Extend `devq why` to explain how a tool receives a limit. Show native flags,
  environment hints, explicit overrides and inherited jobservers without
  printing the full command or environment. For example, show both the
  requested and effective Cargo worker count.
- Explore preserving parallel Playwright settings without overriding
  serial projects or evaluating project code during a preview. Measure
  overlapping test bodies with configuration and CLI overrides.
- Test the two-terminal walkthrough on smaller Macs and with multiple agents.
  A new user should be able to spot a mismatched binary and confirm which
  checks join the queue without changing client trust settings.

## Candidate · 2.4 · Keep the Mac responsive under concurrent agents

A single agent can launch eight test workers. Eight more agents might
only read files. A [report about parallel transcription and video jobs](https://github.com/anthropics/claude-code/issues/99267)
illustrates why a session count alone misses the load.

1. **Show what the queue can see.** In `why` and `status`, distinguish
   launch control, worker limits and measured usage. Flag incomplete
   process trees, a busy host with an empty pool and work that may outlive
   its launcher. Unknown usage must stay visible. Avoid guessing which
   agent caused host pressure.
2. **Test bursts across sessions.** Submit eight unfamiliar heavy jobs to
   an idle Mac before the first usage sample. Compare today's
   [admission policy](docs/architecture.md) with staggered starts. Test
   delaying new heavy work as memory pressure, swap activity or process
   counts rise, then restoring concurrency as the host recovers. Where a
   client can reliably group jobs, test whether limiting one caller's burst
   helps others use spare capacity. Nested commands share the outer budget.
3. **Test recovery.** Mix one, two, four and eight agents with a long build,
   short checks, competing locks and unqueued load. Cancel the oldest
   waiter, interrupt a running job and retry after pressure subsides.
   A queue timeout must start nothing. Check separately for
   [children surviving a tool timeout](https://github.com/anthropics/claude-code/issues/68647).

Compare identical batches and cache states. Record time under memory
pressure, swap-outs, peak process count and the P95 latency of a small
foreground probe. Also compare wait percentiles by workload, oldest wait,
unstarted jobs, failures and batch time. Require less time under pressure
or faster interactive responses without worsening the other, starving
older jobs or materially slowing the batch. Use real competing processes.
[Reservation replay](examples/replay.rs) covers running jobs only.

## Proposed pilots · Work outside the foreground process tree

These pilots depend on the measurements above. Both start with an explicit
opt-in. Neither changes agent permissions or stops unrelated processes.

### First · Local containers

Today `devq -- docker run --rm test-image make test` can queue the Docker
client. The [Docker Desktop VM](https://docs.docker.com/desktop/settings-and-maintenance/settings/)
can be busy while that client is quiet. The current wrapper cannot infer
container usage or enforce a container quota from the client's process tree.

- Start with a finite, attached [Docker run](https://docs.docker.com/engine/containers/run/)
  on a confirmed local engine. Hold a conservative reservation when guest
  usage is unknown. Never learn a cheap profile from an idle client or
  count the VM and its containers twice. Preserve stricter user limits.
- Run two such jobs alongside a native build. Test a cancelled wait, lost
  client connection and missing metrics. If exit cannot be verified,
  report it as unknown and recheck host pressure before admitting more
  work. `--rm` alone cannot establish that the container stopped.
- Evaluate [Compose dependencies](https://docs.docker.com/reference/cli/docker/compose/run/),
  `exec` in a shared container and [Buildx builders](https://docs.docker.com/build/builders/)
  separately. Detached services, remote builders and unknown targets need
  explicit coverage labels. A local CLI exit does not prove the work stopped.
  Compare OrbStack, Podman and Apple container before reusing this model.

### Second · Computer Use and browser automation

The [shell hook](docs/agents.md) cannot hold a desktop lock across tool
calls. Start with a browser or [Computer Use driver](https://developers.openai.com/api/docs/guides/tools-computer-use/)
that controls execution and cleanup.

- Budget browser launches and resident memory separately from access to
  shared input. Serialize a short observe–act–verify sequence on the same
  desktop. Respect the [persistent profile lock](https://playwright.dev/docs/api/class-browsertype#browser-type-launch-persistent-context)
  for the browser's lifetime. Isolated browsers may overlap within budget.
- Test two agents and a human takeover. A cancelled wait sends no input.
  Yield control while waiting for approval, then read the screen again
  before acting. Never log screenshots, keystrokes or tool payloads.
- Verify each client's [hook coverage](https://developers.openai.com/codex/hooks/)
  and native locks first. [Claude Code CLI](https://code.claude.com/docs/en/computer-use#one-session-at-a-time)
  holds its own Computer Use lock from the first action until session exit.
  Report unsupported paths and leave those locks intact.

## Other workloads to test

Reports below suggest test cases. They do not establish prevalence or
imply a bug persists in current releases.

| Workload | Experiment |
| --- | --- |
| [MCP servers](https://github.com/openai/codex/issues/21984) and [language servers](https://github.com/anthropics/claude-code/issues/64536) | Stagger cold starts and indexing. Measure idle memory separately. Keep session state private and release startup slots when ready. |
| [Browser helpers](https://github.com/microsoft/playwright/pull/40709) and [desktop helpers](https://github.com/openai/codex/issues/38760) | Reproduce simultaneous launches, retries and disconnects. Track peak processes and leftovers. The browser race has an upstream fix. |
| [Worktree setup](https://github.com/anthropics/claude-code/issues/92078), package installs and [build caches](https://github.com/rust-lang/cargo/issues/16804) | Compare simultaneous and staggered writes on one volume. Check free space and foreground latency. Leave user files intact. |
| Test databases, simulators and local servers | Budget startup bursts. Test port, device and database conflicts independently of CPU. Avoid holding a worker for the lifetime of a server. |
| [Local models](https://docs.ollama.com/faq), transcription and media encoding | Measure model residency, concurrent requests and unified memory pressure. Count local work separately from remote inference. |

## Open questions

- Where should devq set a native limit when a command supplies no count?
  Compare Gradle, pytest-xdist and CMake with the [plugin rules](docs/plugins.md).
  Distinguish hook recognition from worker control, preserve lower limits
  and test interactive or watch modes separately.
- Can a user set up a VS Code or Zed task without installing an extension?
  Which agents need a different hook format? Check cancellation, exit status
  and client permissions in each application.
- Can a terminal, editor or menu bar show the same queue state without
  exposing command arguments or mistaking a missing reading for an idle Mac?
- Can two devices be scheduled independently when different selectors may
  refer to the same device? Keep group locks when identity is uncertain.
- Running devq inside Linux is a separate question from queuing a container
  on macOS. How should cgroup limits, user isolation and an existing host
  reservation interact? macOS remains the supported platform.

## Completed · Project launch

English and Chinese guides, search, the scheduling demo, checked pull requests
on Apple Silicon and Intel, release protection and independent Homebrew
verification are in place.

## Proposals

Share a workload in [Discussions](https://github.com/lazyman-ian/devq/discussions)
or [open a feature request](https://github.com/lazyman-ian/devq/issues/new?template=feature.yml).
Include the platform, number of sessions, a synthetic example, where the
work runs and what stays alive after cancellation. Compare one run with
concurrent runs and describe which work should still proceed under pressure.
Omit private logs, paths and screenshots.
