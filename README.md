# devq

[Website](https://lazyman-ian.github.io/devq/) · [中文网站](https://lazyman-ian.github.io/devq/zh/) · [Discussions](https://github.com/lazyman-ian/devq/discussions) · [Roadmap](ROADMAP.md)

[![CI](https://github.com/lazyman-ian/devq/actions/workflows/ci.yml/badge.svg)](https://github.com/lazyman-ian/devq/actions/workflows/ci.yml)
[![Code quality](https://github.com/lazyman-ian/devq/actions/workflows/quality.yml/badge.svg)](https://github.com/lazyman-ian/devq/actions/workflows/quality.yml)
[![Release](https://img.shields.io/github/v/release/lazyman-ian/devq)](https://github.com/lazyman-ian/devq/releases/latest)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

<!-- devq-guide:start -->
**One build and test queue for all your macOS projects.** Run a Swift build,
a Rust test suite and a coding agent in different terminals. Each devq process
checks the same per-user budget before it starts work. New jobs share available CPU
and memory according to current pressure and past measurements.

```sh
brew install lazyman-ian/goku/devq
devq -- cargo test
devq why -- swift build
devq status --watch
```

No daemon, account or initial configuration. Available for Apple Silicon and
Intel Macs. The scheduler and agent hook run in Rust.

If Homebrew reports an untrusted tap, review the [formula](https://github.com/lazyman-ian/homebrew-goku/blob/master/Formula/devq.rb)
first. On Homebrew versions with [explicit trust](https://docs.brew.sh/Homebrew-Package-Policies),
you can grant access to just devq and retry the install.

```sh
brew trust --formula lazyman-ian/goku/devq
brew install lazyman-ian/goku/devq
```

[中文指南](docs/zh-CN.md) · [Plugins](docs/plugins.md) · [Scheduling](docs/scheduling.md) · [Architecture](docs/architecture.md) · [Agent setup](docs/agents.md) · [Releases](docs/releasing.md)

## Upgrading from 1.x

**Wait for all 1.x jobs, including queued jobs, to finish before upgrading.**
Version 2 uses a single resource pool with different slot locks. Update
wrappers that pass `--light` or `--heavy` and check for an old `workers` cap.
The [migration guide](docs/upgrading.md) covers configuration, agent
sandboxes and status consumers.

## Try it in two terminals

In a Rust checkout, run `devq -- cargo test`. While it is running, switch
to another project and use the commands below. Only the last one starts a job.

```sh
devq status
devq why -- pnpm test
devq -- pnpm test
```

devq keeps the working directory, terminal streams and child exit code.
Diagnostics go to stderr. Ctrl-C interrupts a waiting job or signals its child.
Use it for finite work. Leave servers, interactive shells, watch mode and
publishing outside the queue. Commands started without devq use no slots.

| Command | What it does |
| --- | --- |
| `devq` or `devq status --json` | Inspect active slots, waiters, resource pressure and last-hour wait times |
| `devq status --watch` | Refresh queue occupancy and host pressure every two seconds |
| `devq --explain -- cargo test` | Get a machine-readable decision without running the command |
| `devq --exclusive -- ./reset-simulator.sh` | Request exclusive access to the machine-wide shared resource |
| `devq --single -- ./quick-check` | Request one worker for a short independent helper |
| `devq --max-wait 30s -- cargo test` | Allow up to 30 seconds for admission. The test can run longer |
| `devq plugins` | List enabled and disabled local plugins |
| `devq --show-policy` | Show active settings, sensors and local paths |
| `devq --hook` | Evaluate a PreToolUse JSON event from stdin |

Check `devq --help` for `--max-wait` before using it. The 2.1.0 release
predates this option. Waiting messages on stderr identify the lock or compare requested and
available resources. A [queue timeout](docs/scheduling.md#limit-queue-time)
returns 124 with “command not started”. A child can also return 124, so
check the diagnostic before retrying. By default the queue has no deadline.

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

Save this as `~/.config/devq/plugins.d/app.json`. Create the directory first.
The next invocation picks up the change.

```json
{
  "version": 1,
  "name": "app",
  "rules": [
    {
      "command": "check-app",
      "args_prefix": ["verify"],
      "max_workers": 2,
      "worker_env": ["APP_TEST_WORKERS"],
      "hook": true
    }
  ]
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

## How the budget works

- A single pool tracks CPU and memory across jobs. Defaults scale with online
  cores and physical RAM. devq sets worker limits at launch, then adjusts
  reservations as each running process tree uses more or less CPU and memory.
- Supported tools receive flags or environment defaults. These include Swift,
  Xcode, Go, Cargo, Jest, Vitest, Playwright and Node test runners. Programs can
  ignore environment hints. devq does not impose kernel-level limits.
- [Resource estimates](docs/scheduling.md) use recent successful runs by default. Local timing records stay on the Mac.
- Add the [optional hook](docs/agents.md) to ask coding agents to retry recognized
  build and test commands through devq. No agent settings are changed on install.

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

<!-- devq-guide:end -->

## Project

[Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md) · [MIT license](LICENSE)
