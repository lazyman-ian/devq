<h1 align="center">
  <a id="devq" href="https://lazyman-ian.github.io/devq/">
    <picture>
      <source media="(prefers-reduced-motion: reduce)" srcset="https://lazyman-ian.github.io/devq/banner.png">
      <img src="https://lazyman-ian.github.io/devq/banner.gif" width="100%" alt="devq — Three terminals sharing a build and test queue for macOS">
    </picture>
  </a>
</h1>

<p align="center">
  <a href="https://github.com/lazyman-ian/devq/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/lazyman-ian/devq?labelColor=212331&amp;color=E84D19"></a>
  <a href="https://github.com/lazyman-ian/devq/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/lazyman-ian/devq/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/lazyman-ian/devq/actions/workflows/quality.yml"><img alt="Code quality" src="https://github.com/lazyman-ian/devq/actions/workflows/quality.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-212331"></a>
</p>

<p align="center">
  <a href="https://lazyman-ian.github.io/devq/"><strong>Website</strong></a> &nbsp;·&nbsp;
  <a href="https://lazyman-ian.github.io/devq/zh/">中文网站</a> &nbsp;·&nbsp;
  <a href="https://lazyman-ian.github.io/devq/#demo">Interactive demo</a> &nbsp;·&nbsp;
  <a href="https://lazyman-ian.github.io/devq/#comparison">Real build comparison</a> &nbsp;·&nbsp;
  <a href="ROADMAP.md">Roadmap</a> &nbsp;·&nbsp;
  <a href="https://github.com/lazyman-ian/devq/discussions">Discussions</a>
</p>

<!-- devq-guide:start -->
**devq shares your Mac’s CPU and memory across builds, tests and coding agents.**
Put `devq --` before a command in any terminal. Jobs under the same macOS user
share a queue, even across projects. devq uses current load and past runs to
decide when each job can start and how many workers it gets.

The scheduler and agent hook run in Rust on Apple Silicon and Intel Macs.
No daemon, account or initial configuration required.

## Install and run

Already on 1.x or 2.x? Let all running and queued jobs finish, then follow the
[migration guide](docs/upgrading.md) before switching versions.

```sh
brew install lazyman-ian/goku/devq
devq --version
devq -- /usr/bin/printf 'hello from devq\n'
```

The last line runs a job through the queue from any directory.

<details>
<summary>Homebrew reports an untrusted tap</summary>

Review the [formula](https://github.com/lazyman-ian/homebrew-goku/blob/master/Formula/devq.rb)
first. On Homebrew versions with [explicit trust](https://docs.brew.sh/Homebrew-Package-Policies),
you can grant access to just devq and retry the install.

```sh
brew trust --formula lazyman-ian/goku/devq
brew install lazyman-ian/goku/devq
```

</details>

## Try it in two terminals

**Terminal 1** · In a Rust project, preview the scheduling decision and start the tests.

```sh
devq why -- cargo test
devq -- cargo test
```

**Terminal 2** · While the tests run, open a project that uses pnpm.
Inspect the queue, preview the scheduling decision, then submit the second job.
Starting in 2.6, use `--once` for a single report. On 2.5.0, omit `--once`.

```sh
devq status --once
devq why -- pnpm test
devq -- pnpm test
```

To follow the queue, run `devq status` in a foreground terminal and press `q`
or Ctrl-C to quit. On 2.5.0, use `devq status --watch` and Ctrl-C.
For a Swift project, try `devq why -- swift build` to preview a build without starting it.

devq keeps the working directory, terminal streams and child exit code.
Diagnostics go to stderr. Ctrl-C interrupts a waiting job or signals its child.
Use it for finite work. Leave servers, interactive shells, watch mode and
publishing outside the queue. Commands started without devq use no slots.

## Can a third job start before the first two finish?

Try the same exercise with one extra terminal. While Cargo runs, open a
Swift package there and run `devq -- swift build`. Then submit `devq -- pnpm test`
in the second terminal. The [interactive demo](https://lazyman-ian.github.io/devq/#demo)
shows one possible run with an eight-core budget.

1. Cargo starts with five cores reserved. Swift takes the remaining three.
   When pnpm arrives, it waits.
2. As Cargo gets quieter, devq lowers its reservation to three cores.
   Two cores are now free. This pnpm run needs four to start, so it waits.
3. With two cores reserved for each running job, pnpm starts with four.
   All three run together until Cargo finishes, followed by Swift and then pnpm.

On your Mac, use `devq status --watch` to follow queue occupancy and resource
pressure. While pnpm waits, run `devq status --json` and look in `waiting.jobs`
for the reason. Timing and reservations vary with load, available memory and
past runs. Worker limits stay fixed once a job starts.

## Three simultaneous Cargo builds, with and without devq

In both rounds, devq lowered peak memory use and ran fewer compiler processes
at once. **The full batch took longer.** All 12 builds succeeded.

[Watch the first round with terminal output and memory charts](https://lazyman-ian.github.io/devq/#comparison) · [Download all four runs (JSON)](https://lazyman-ian.github.io/devq/builds.json)

| Round | Launch | Batch time | Longest queue wait | Peak RSS | Peak `rustc` count |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Direct | 6.141 s | — | 5,641 MiB | 54 |
| 1 | devq | 20.404 s | 2.213 s | 1,885 MiB | 11 |
| 2 | devq | 9.975 s | 2.212 s | 2,159 MiB | 12 |
| 2 | Direct | 6.103 s | — | 5,838 MiB | 54 |

The third build waited about 2.2 seconds in both devq runs. It started
with one worker in round one and three in round two. These results apply
to this workload on one Mac.

Each batch launched `cargo build --locked --offline` in three copies of
[the same revision](https://github.com/lazyman-ian/devq/tree/1f63bade8b943ffc8ef8101255ecad8b663d3c48827c886acad9c85006500513),
with or without the `devq --` prefix. Each copy started with an empty
`target` and shared the cached crates. The launch order reversed in round two.

The same 18-core Apple silicon Mac ran macOS 27.3.1 and Cargo 1.100.1.
A devq 2.2.0 debug build used `--features fixtures` to isolate queue locks.
Each batch had a fresh home directory and no timing history. Sensors read
actual host load. We sampled the summed RSS of the three process trees about
every 200 ms. Shared pages can count more than once.

## Command reference

| Command | What it does |
| --- | --- |
| `devq` or `devq status` | Follow the queue in an interactive terminal |
| `devq status --once` | Print one detailed report, including lock waits and the latest daily review when available |
| `devq status --watch` | Refresh every two seconds, even in a pipe. Add `--json` for one JSON object per line |
| `devq why -- cargo test` | Preview the scheduling decision without running the command |
| `devq status --brief --json` | List active and waiting job IDs without command summaries |
| `devq --lock tcp:8080 -- ./serve-test` | Hold a named lock exclusively |
| `devq --share dataset -- ./read` | Allow concurrent readers of the same key |
| `devq --directory out -- ./generate` | Protect an existing output directory |
| `devq profile switch --pool browser=3` | Replace the quota pool list on an idle, initialized queue |
| `devq --quota browser=1 -- ./check` | Consume one unit from the configured pool |
| `devq --budget 1:3:2048 -- ./build` | Request one to three workers and reserve 2048 MiB |
| `devq --exclusive -- ./reset-simulator.sh` | Request exclusive access to the machine-wide shared resource |
| `devq --single -- ./quick-check` | Request one worker for a short independent helper |
| `devq --max-wait 30s -- cargo test` | Allow up to 30 seconds for admission. The test can run longer |
| `devq plugins` | List local plugins with their format version and enabled state |
| `devq plugins check DIR [--json]` | Validate a complete set of v4 plugins before installing it |
| `devq --show-policy` | Show active settings, sensors and local paths |
| `devq --hook` | Evaluate a PreToolUse JSON event from stdin |
| `devq init --dry-run` | Preview the files and commands for Codex and Claude Code |
| `devq init` | Add missing user hooks for the detected clients |
| `devq doctor` | Check hook registrations, policy and plugins without writing files |

Starting in 2.3, use `--codex` or `--claude` to select a client. Review new
Codex hooks in `/hooks`. See [agent setup](docs/agents.md) for trust and
verification. To run an external program named `init` or `doctor`, put
`--` before its name, for example `devq -- init`.

### Terminal and agent output

`devq status` refreshes every two seconds in a foreground terminal. Each
occupied slot shows the running command summary, worker cap and elapsed time.
For example, `go test -p=2` shows the limit passed to Go. The cap sets an
upper bound on parallelism. CPU and RAM reservations can change as the job
runs. Waiting jobs show the operation, wait time and reason. Use
`devq status --once` to see every recorded job when space is tight.

Compare **Host usage** with **Reserved by devq** on the same scale.
Host usage includes all applications, including queued work that has started.
The bars overlap in what they measure, so do not add them together.
**Pool room** estimates how much capacity remains for new work.
CPU and RAM trends start when you open the dashboard. Press Ctrl-L to
redraw the whole screen on the next sample.

Compare the last hour with the past 24 hours to see whether waits have grown.
Each row counts pool jobs that ran and those that left the queue before
starting. The P95 and maximum queue waits cover only jobs that ran. The
24-hour chart groups those jobs by **finish time**, one hour per bar,
oldest on the left.
These [rolling summaries](docs/scheduling.md#read-wait-totals) refresh about
every ten seconds. `* partial` means the logs may not cover the whole window.

Redirecting input or output, setting `TERM=dumb` or requesting JSON gives
one report unless you add `--watch`. The flags `--once` and `--watch` are mutually exclusive.
Piped output and `TERM=dumb` use plain text by default. Terminal colors follow
your ANSI palette. Set `NO_COLOR=1` or `CLICOLOR=0` to disable color.
If your terminal displays line or block characters at double width, run
`DEVQ_ASCII=1 devq status` for single-column ASCII charts.

Scripts can read the queue with `devq status --json` and preview a decision
with `devq --explain -- cargo test`. Version 2.4 also accepts
`devq why --json -- cargo test`.
Set `DEVQ_OUTPUT=agent` in the agent’s environment to make JSON the default
for `devq`, `status`, `why`, `plugins`, `doctor` and `init`. For example,
`DEVQ_OUTPUT=agent devq status --watch` emits one line of JSON per refresh.

When running `devq -- cargo test`, agent mode skips routine queue and slot
messages. Wait reasons, timeouts and errors still go to stderr as plain
text. The child’s streams and exit code stay intact. `--hook` is unchanged.

### Queue deadlines

Starting in 2.2, `--max-wait` limits time in the queue. Waiting
messages on stderr identify the lock or compare requested and
available resources. A [queue timeout](docs/scheduling.md#limit-queue-time)
returns 124 with “command not started”. A child can also return 124, so
check the diagnostic before retrying. By default the queue has no deadline.

## How the budget works

| Stage | How devq handles your job |
| --- | --- |
| Forecast | [Resource estimates](docs/scheduling.md) use recent successful runs by default. Timing records stay on your Mac. |
| Start | The shared budget scales with online cores and physical RAM. devq sets worker limits at launch. |
| Run | As each process tree uses more or less CPU and memory, devq adjusts its reservation. The worker limit stays fixed. |

Swift, Xcode, Go, Cargo, Jest, Vitest, Playwright and Node test runners receive
flags or environment defaults. Tools can ignore environment hints. devq
does not impose kernel-level limits.

An [optional agent hook](docs/agents.md) asks coding agents to retry recognized
build and test commands through devq. Installing devq leaves agent settings untouched.

## Debug mobile apps

Use your existing tools and device selectors. Preview a launch with `why`
before running it.

```sh
devq -- xcrun simctl list devices available
devq -- xcrun devicectl list devices
devq -- adb devices -l
devq why -- xcrun simctl launch --wait-for-debugger booted com.example.app
devq why -- xcrun devicectl device process launch --device "$UDID" --start-stopped com.example.app
devq why -- adb -s "$SERIAL" shell am start -D -n com.example/.MainActivity
```

Queued queries share the pool without a device lock. Recognized installs, launches, screenshots
and device tests run one at a time within each of three groups. An iOS
simulator and an iPhone can run side by side when capacity permits. Live
console sessions, interactive LLDB and streaming logcat run directly.
See [mobile scheduling](docs/scheduling.md#mobile-development) for details.

## Teach devq about your project

devq 3.1.0 requires **v4 JSON plugins**. Version 3.0.0 reads v1.
[Check the full set](docs/plugins.md#check-a-proposed-set) with the target
binary before replacing installed files. For a new installation, create
`~/.config/devq/plugins.d/` and save this example as `app.json`.

```json
{
  "version": 4,
  "name": "app",
  "rules": [{
    "when": {"command": "check-app", "args_prefix": ["verify"]},
    "require": {"max_workers": 2, "worker_env": ["APP_TEST_WORKERS"], "hook": true}
  }]
}
```

Run `devq why -- check-app verify` to see the matched plugin. The executable
does not have to exist for this preview. Remove the file to disable the rule.
[See matching, precedence and more examples](docs/plugins.md).

Homebrew also installs [sample plugins](examples/plugins) locally. Inspect
them before copying the ones you need into the user directory.

```sh
ls "$(brew --prefix lazyman-ian/goku/devq)/share/devq/examples/plugins"
```

## Upgrading to 3.x

**Drain running and waiting jobs before upgrading every entry point.**
Older releases use independent queues. See the [upgrade guide](docs/upgrading.md)
for the cutover, sandbox access and monitoring changes.

## Install without Homebrew

Choose the archive matching your Mac from [Releases](https://github.com/lazyman-ian/devq/releases).
[Verify the archive](docs/releasing.md#verify-a-download) before extracting it.
Keep `devq` and `dev_limit_jest.cjs` together for nested Jest support. Visit
[the Tap](https://github.com/lazyman-ian/homebrew-goku) for Homebrew updates.

To build from source, install the Xcode Command Line Tools and stable Rust, then
run these commands from the repository root.

```sh
cargo build --locked --release
cp assets/dev_limit_jest.cjs target/release/
./target/release/devq --version
```

## Further reading

[中文指南](docs/zh-CN.md) · [Scheduling](docs/scheduling.md) · [Architecture](docs/architecture.md) · [Agent setup](docs/agents.md) · [Plugins](docs/plugins.md) · [Releases](docs/releasing.md)

<!-- devq-guide:end -->

## Project

[Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [MIT license](LICENSE)
