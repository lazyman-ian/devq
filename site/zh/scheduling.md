# 调度原理

运行 `devq why -- cargo test` 查看并发上限和互斥资源。用 `devq status --watch` 观察正在运行和等待的任务。

## 限制排队时间 {#limit-queue-time}

从 2.2 起，可用 `why` 预览等待时限，也可以在提交任务时直接设置。

```sh
devq why --max-wait 30s -- cargo test
devq --max-wait 30s -- cargo test
```

默认不限时。使用正整数并带单位，如 `250ms`、`30s` 或 `2m`。选项写在命令之前，可以放在 `--single` 或 `--exclusive` 的任意一侧。预览以毫秒显示上限。直接执行或继承上级名额的命令无需重新排队。

命令分类结束后，从入队开始计时。预检、资源锁、准入锁、采样和资源池重试共用一个截止时间，Mac 休眠期间不计时。只有在截止前通过准入锁内的最后检查才可执行。获准后运行时间不限，保留子进程退出码。初始化和结果输出也可能占用额外时间。

标准错误流会提示锁的范围或等待原因、已等时长、CPU 与内存需求及余量。`?` 表示缺少读数。可用 Ctrl-C 中断等待。到期未获得名额时，devq 提示 `queue timeout, command not started`，返回 124，此后也不会启动该命令。计时记录含 `queue_timeout: true`，`run_ms` 为空。子进程自身也可能返回 124，重试前先确认提示和计时记录。

## 查看等待统计 {#read-wait-totals}

`recent_hour` 和日报的 `last_24h` 都按任务结束时间统计。新记录使用实际结束时间 `finished_at`，这样跨越休眠的任务也会落在正确的窗口。旧记录用入队时间加上等待和运行时长推算。实时窗口覆盖资源池任务，每份日志最多读取末尾 256 KiB。日报还兼容旧版 light 和 heavy 记录。

- `waits.started` 和 `waits.unstarted` 分别统计资源锁、准入锁、采样、压力、内存、公平调度和未细分时间。`memory_ms` 已经包含换页等待 `swap_ms`，无需重复相加。
- `unstarted_reasons` 区分预检失败、中断、超时和其他未启动原因。创建子进程失败归入其他未启动原因。即使退出码相同，已运行但失败的任务仍计入已启动。实时窗口保留 `unstarted` 数量，另用 `unstarted_wait` 提供等待分位数。
- `limited` 提示日志损坏或尾部记录覆盖不足。分组的 `partial` 表示归因不完整，例如存在早于 `wait_version: 1` 的旧记录。已有日报在下次按日刷新时加入新字段。

用 `devq status --json` 查看两组等待中的 `pressure_by_reason`。各项以毫秒计，合计为 `pressure_ms`。`busy` 表示 CPU 达到繁忙阈值或温度达到危急级别，`cpu-wait` 表示 CPU 余量不足，`pressure` 表示温度严重偏高或缺少 CPU、温度读数，`slots` 表示没有可用名额或尚未轮到该任务。旧记录和无法确认的时间归入 `unknown`。单条计时记录中，`blocked` 统计各原因的拒绝次数，`blocked_ms` 累计每次拒绝后的实际等待时间，`blocked_sample` 保留每种原因最后一次被拒绝时的 CPU、温度和资源余量。

两个时间窗口的 `lock_contention.top` 最多列出 8 对重叠时间最长的锁冲突。用 `holder_id` 和 `waiter_id` 查找本机计时记录里的 `lock_trace.id`，即可对照完整持锁时长 `held_ms` 和阻塞期间的重叠时长 `overlap_ms`。多个共享持锁者可能同时阻塞同一个独占请求，不能将重叠时长相加估算能节省的时间。

只有双方都已结束、记录都在窗口内时才能匹配。持锁者仍在运行或记录缺失时，等待区间可能找不到对应记录（`unknown_spans`），也可能只有部分时间能解释（`partial_spans`）。每个任务最多保留最长的 16 个区间，记录资源标识和锁模式，不写入路径或进程号。`truncated_traces` 统计丢弃过区间的任务数，`untraced_wait_jobs` 统计有等锁耗时却未保留等待区间的任务数。

## 并发上限 {#worker-limits}

直接运行 Cargo 构建和测试时，devq 会收紧 `-j`、`--jobs` 指定的正整数，保留特殊值和 `--` 后的参数。上级进程已提供 jobserver 时不再设置 `CARGO_BUILD_JOBS` 默认值。对于 Gradle、pytest-xdist、Make、Ninja、CMake 构建和 CTest，只收紧显式正整数，保留自动值和项目默认设置。脚本内部仍可能覆盖环境提示。

Playwright 命令行参数优先于项目的 JavaScript 或 TypeScript 配置。存在配置或工作目录不确定时，devq 默认使用一个 worker，避免提前执行项目代码或破坏串行测试。需要并行时可以运行 `devq -- npx playwright test --workers=4`。显式的 `-j` 和 `--workers` 仍受分配额度限制。没有项目配置和显式参数时，并发数也不会超过默认的半数 CPU。

## 共享资源

CPU、可用内存、温度和历史峰值共同影响启动决策。任务启动后，devq 按进程树的用量调整预留，保留原有工作进程上限。较早的等待者会逐步获得优先权，满足条件的小任务可以利用短暂空余。

## 移动设备调试 {#mobile-development}

模拟器、iOS 真机和 Android 设备分别协调。安装、启动和设备测试在同一组内串行。交互式调试器和持续输出的日志直接运行。参阅[设备示例](guide.md#模拟器与真机调试)。

## 配置与诊断 {#configure-and-diagnose}

执行 `devq --show-policy` 查看配置和日志路径。先检查 `~/.config/devq/config.json` 中的 `workers`，旧值可能限制并发。[配置示例](../examples/history.json)。

将 `adaptive.history.enabled` 设为 `false` 会关闭历史学习和 CPU、内存用量轨迹存储。实时调整和计时记录仍然可用，包括锁区间和等待原因。

## 离线回放 {#evaluate-policy-changes}

在源码仓库根目录运行以下命令，将路径换成本机 JSONL 记录。比较同一批任务的预留过量与不足，避免公开原始日志。

```sh
cargo run --locked --example replay < "$HOME/.local/state/dev-limit/timings.jsonl"
```

[查看详细阈值和采样规则](/scheduling.md)。
