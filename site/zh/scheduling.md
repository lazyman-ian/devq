# 调度原理

运行 `devq why -- cargo test` 查看并发上限和互斥资源。用 `devq status --watch` 观察正在运行和等待的任务。

## 并发上限 {#worker-limits}

直接运行 Cargo 构建和测试时，devq 会收紧 `-j`、`--jobs` 指定的正整数，保留特殊值和 `--` 后的参数。上级进程已提供 jobserver 时不再设置 `CARGO_BUILD_JOBS` 默认值。对于 Gradle、pytest-xdist、Make、Ninja、CMake 构建和 CTest，只收紧显式正整数，保留自动值和项目默认设置。脚本内部仍可能覆盖环境提示。

Playwright 命令行参数优先于项目的 JavaScript 或 TypeScript 配置。存在配置或工作目录不确定时，devq 默认使用一个 worker，避免提前执行项目代码或破坏串行测试。需要并行时可以运行 `devq -- npx playwright test --workers=4`。显式的 `-j` 和 `--workers` 仍受分配额度限制。没有项目配置和显式参数时，并发数也不会超过默认的半数 CPU。

## 共享资源

CPU、可用内存、温度和历史峰值共同影响启动决策。任务启动后，devq 按进程树的用量调整预留，保留原有工作进程上限。较早的等待者会逐步获得优先权，满足条件的小任务可以利用短暂空余。

## 移动设备调试 {#mobile-development}

模拟器、iOS 真机和 Android 设备分别协调。安装、启动和设备测试在同一组内串行。交互式调试器和持续输出的日志直接运行。参阅[设备示例](guide.md#模拟器与真机调试)。

## 配置与诊断 {#configure-and-diagnose}

执行 `devq --show-policy` 查看配置和日志路径。先检查 `~/.config/devq/config.json` 中的 `workers`，旧值可能限制并发。[配置示例](../examples/history.json)。

## 离线回放 {#evaluate-policy-changes}

在源码仓库根目录运行以下命令，将路径换成本机 JSONL 记录。比较同一批任务的预留过量与不足，避免公开原始日志。

```sh
cargo run --locked --example replay < "$HOME/.local/state/dev-limit/timings.jsonl"
```

[查看详细阈值和采样规则](/scheduling.md)。
