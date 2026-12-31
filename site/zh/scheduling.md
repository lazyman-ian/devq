# 调度原理

运行 `devq why -- cargo test` 查看并发上限和互斥资源。通过队列启动的服务器和文件监听程序会一直占用名额，直到退出。用 `devq status` 查看队列不占名额。

在另一个交互式终端运行 `devq status`，每两秒查看一次队列和主机压力，按 `q` 或 Ctrl-C 退出。2.5.0 版请用 `devq status --watch`，按 Ctrl-C 退出。

## 资源申请

```sh
devq --lock tcp:8080 -- ./integration
devq --share data -- ./read
devq --lock data -- ./write
devq --directory out -- ./generate
devq profile switch --pool browser=3
devq --quota browser=1 --budget 1:2:2048 -- ./browser-check
```

多个读取者使用同名共享锁，写入者使用同名独占锁。目录按文件系统身份匹配，子目录需指定同一保护目录。标准版首次使用自动初始化，也可以提前运行 `profile init --pool browser=3`。切换时必须排空队列，命令会替换整份配额池列表。

预算依次指定最少和最多工作进程数、预留内存（MiB）。固定预算仍受主机压力与配置上限约束。无法识别的命令只申请锁或配额时可以不占计算预算，计算密集型任务请同时申请预算。锁只约束经过同一队列的任务。

### 比较整机占用与队列预留

`devq status --json` 的 `pool.jobs` 按获准顺序列出运行中的任务。`slot` 是提交时分配的任务编号。任务可能先提交、后获准，因此编号可能不连续，也不一定递增。每行还包含命令摘要 `command`、worker 上限 `workers`、获准后经过的毫秒数 `elapsed_ms`、预留核数 `reserved_cores` 和预留内存 `reserved_mib`。一项任务可以启动多个 worker。运行中并发上限保持不变，预留量会随负载调整。降低预留后，任务每四秒刷新一次读数。若十二秒未更新，调度器会重新按至少初始预留量计算占用。

`waiting.jobs` 按到达顺序显示已登记的等待任务及原因。等待时显示提交的操作，启动后显示程序、识别出的子命令或脚本文件名，以及调整后的并发参数。两张表都省略进程号。摘要保存在本机队列表中，省略目录、环境变量赋值、内联代码和其余参数。计时日志不记录摘要。分享面板前请检查脚本名和任务名是否会透露项目名称。

| 读数 | CPU | 内存 |
| --- | --- | --- |
| 整机占用，包含运行中的任务 | `cpu_pct` 和 `used_cores` | `ram_pct` 和 `used_mib` |
| 队列当前预留 | `pool.reserved_cores` | `reserved_mib` |
| 估算可分给新任务的余量 | `room_cores` | `room_mib` |

CPU 占用按采样期间在线核心的繁忙比例计算。内存占用按物理内存减去调度器估算的可用内存计算。内存预留用于应对任务后续增长。余量已经考虑策略限制和预留，资源锁与系统压力仍可能使任务等待。
缺失读数显示为 `?` 或 JSON 的 `null`。单次报告会短暂采样 CPU。持续输出 JSON 时，CPU 占用和换出速率需要两次读数。

## 限制排队时间 {#limit-queue-time}

从 2.2 起，可用 `why` 预览等待时限，也可以在提交任务时直接设置。

```sh
devq why --max-wait 30s -- cargo test
devq --max-wait 30s -- cargo test
```

默认不限时。使用正整数并带单位，如 `250ms`、`30s` 或 `2m`。选项写在命令之前，可以放在 `--single` 或 `--exclusive` 的任意一侧。预览以毫秒显示上限。直接执行或继承上级名额的命令无需重新排队。

从制定资源计划到启动前的最后检查共用一个截止时间。等待者监听队列变动和进程退出，无法监听时按定时器重试。标准错误流会提示等待原因和时长。可用 Ctrl-C 中断等待。到期未获得名额时，devq 提示 `queue timeout, command not started`，返回 124，此后也不会启动该命令。计时记录含 `queue_timeout: true`，`run_ms` 为空。子进程自身也可能返回 124，重试前先确认提示和计时记录。

## 查看等待统计 {#read-wait-totals}

从 2.6 起，实时面板对比最近 1 小时和过去 24 小时。两个时段都以最近一次刷新为终点，按结束时间统计资源池任务，分别列出已启动和启动前离队的任务数。等待时间 P95 和最大值只统计已启动任务。24 小时图从左到右由早到晚，每柱 1 小时，柱高表示该小时内结束的已启动任务数。

两组统计约每 10 秒刷新一次。24 小时统计每份计时日志最多读取末尾 8 MiB，覆盖可能不完整时标记 `* partial`。这组滚动统计仅在实时面板中显示。`devq status --once` 和 `devq status --json` 仍可查看等待明细、锁冲突和带日期的最新日报（如有）。

`recent_hour` 和日报的 `last_24h` 都按任务结束时间统计。新记录使用实际结束时间 `finished_at`，这样跨越休眠的任务也会落在正确的窗口。旧记录用入队时间加上等待和运行时长推算。`recent_hour` 统计最近 1 小时完成的资源池任务，每份日志最多读取末尾 256 KiB。日报还兼容旧版 light 和 heavy 记录。

- `waits.started` 和 `waits.unstarted` 分别统计资源锁、准入锁、采样、压力、内存、公平调度和未细分时间。`memory_ms` 已经包含换页等待 `swap_ms`，无需重复相加。
- `unstarted_reasons` 区分预检失败、中断、超时和其他未启动原因。创建子进程失败归入其他未启动原因。即使退出码相同，已运行但失败的任务仍计入已启动。实时窗口保留 `unstarted` 数量，另用 `unstarted_wait` 提供等待分位数。
- `limited` 提示日志损坏或尾部记录覆盖不足。分组的 `partial` 表示归因不完整，例如存在早于 `wait_version: 1` 的旧记录。已有日报在下次按日刷新时加入新字段。

用 `devq status --json` 查看两组等待中的 `pressure_by_reason`。各项以毫秒计，合计为 `pressure_ms`。`busy` 表示 CPU 达到繁忙阈值或温度达到危急级别，`cpu-wait` 表示 CPU 余量不足，`pressure` 表示温度严重偏高或缺少 CPU、温度读数，`slots` 表示没有可用名额或尚未轮到该任务。旧记录和无法确认的时间归入 `unknown`。单条计时记录中，`blocked` 统计各原因的拒绝次数，`blocked_ms` 累计每次拒绝后的实际等待时间，`blocked_sample` 保留每种原因最后一次被拒绝时的 CPU、温度和资源余量。

两个时间窗口的 `lock_contention.top` 最多列出 8 对重叠时间最长的锁冲突。用 `holder_id` 和 `waiter_id` 查找本机计时记录里的 `lock_trace.id`，即可对照完整持锁时长 `held_ms` 和阻塞期间的重叠时长 `overlap_ms`。多个共享持锁者可能同时阻塞同一个独占请求，不能将重叠时长相加估算能节省的时间。

只有双方都已结束、记录都在窗口内时才能匹配。持锁者仍在运行或记录缺失时，等待区间可能找不到对应记录（`unknown_spans`），也可能只有部分时间能解释（`partial_spans`）。每个任务最多保留最长的 16 个区间，记录资源标识和锁模式，不写入路径或进程号。`truncated_traces` 统计丢弃过区间的任务数，`untraced_wait_jobs` 统计有等锁耗时却未保留等待区间的任务数。

## 并发上限 {#worker-limits}

直接运行 Cargo 构建和测试时，devq 会收紧 `-j`、`--jobs` 指定的正整数，保留特殊值和 `--` 后的参数。上级进程已提供 jobserver 时不再设置 `CARGO_BUILD_JOBS` 默认值。对于 Gradle、pytest-xdist、Make、Ninja、CMake 构建和 CTest，只收紧显式正整数，保留自动值和项目默认设置。脚本内部仍可能覆盖环境提示。

Playwright 命令行参数优先于项目的 JavaScript 或 TypeScript 配置。存在配置或工作目录不确定时，devq 默认使用一个 worker，避免提前执行项目代码或破坏串行测试。需要并行时可以运行 `devq -- npx playwright test --workers=4`。显式的 `-j` 和 `--workers` 仍受分配额度限制。没有项目配置和显式参数时，并发数也不会超过默认的半数 CPU。

## 整机独占的触发原因

用 `devq why --json -- <命令>` 查看计划申请整机独占时的 `machine_lock_rule`。本机计时记录还会写入运行时的降级原因。小时报告和日报的 `lock_contention.top` 会在对应的整机冲突里列出 `holder_rule` 和 `waiter_rule`。共享读锁和旧记录可能没有标签。

| 规则 | 可检查的项目 |
| --- | --- |
| `explicit` | 调用方指定了 `--exclusive`，确认需要保护的资源。 |
| `git-push`、`nested-suite`、`shared-service` | 检查不同工作树的端口和输出目录是否相互独立。 |
| `browser` | 检查浏览器配置目录、端口和远程连接地址。 |
| `device`、`compound-device` | 检查命令能否明确指定单个设备组。 |
| `mobile-fallback` | 运行时无法访问设备组锁，检查队列目录的访问权限。 |

整机冲突双方的轨迹能确认持有或请求不同工作树锁时，会标出 `different_worktrees: true`。缺少证据时省略该字段。标签只记录触发规则，不保存原始参数和路径。缩小锁范围前，需确认端口、配置目录等资源相互独立。

如果只有一个步骤需要独占，可以让独立的准备工作单独排队。例如，构建只写入私有目录，检查时才需要独占共享预览服务。

```sh
devq -- ./build-private.sh && devq --exclusive -- ./check-preview.sh
```

两次调用分别申请名额，其他任务可能在中间运行。如果前一步留下运行中的服务、修改共享状态，或必须持续独占直到清理结束，请在外层一次性加锁。嵌套调用继承外层预算，无法改变外层的锁。

## 共享资源

CPU、可用内存、温度和历史峰值共同影响启动决策。任务启动后，devq 按进程树的用量调整预留，保留原有工作进程上限。在等待配额或预留量时，被后到任务超过三次的请求可以阻止同类任务继续超越。队列最多登记 256 个运行或等待任务。多个缺少历史数据的任务同时启动时，在前一任务尚未下调初始预留前，为各自的估计量预留一倍增长空间。单独启动时维持正常估计。

### 短任务 CPU 准入试验

在配置文件中把 `adaptive.history.short_cpu_trial` 设为 `true` 可开启试验。默认关闭，依赖历史学习。符合历史条件的任务会在 `devq why --json -- <命令>` 中显示 `short_cpu_trial`。原有的 `required_cores` 和 `settled_cores` 仍表示常规门槛。

同一目录和命令至少需要 6 次完整成功记录。如果配置的最低样本数更高，则按较高值计算。试验要求在计时日志尾部仍能找到窗口内的全部样本。日报不保留运行失败记录，单靠日报不能触发试验。

历史窗口里每次运行 1 至 10 秒，最长不超过最短的两倍。至少 80% 的记录及最近两次的平均和持续 CPU 用量都要符合较低门槛。窗口内发现运行失败、检测到原生并行、需额外 CPU、已按 worker 数缩减需求的任务，以及压力测试和申请资源锁的任务均不参与。

仅累计因 CPU 余量不足而等待的时间。满 10 秒后，原需求至少 3 核且实时余量只差 1 核时，任务才可能提前启动。资源池必须能保留原核数，CPU 使用率低于 `reduce_at`，温度为正常或轻度升高，内存压力正常。名额、换页、内存和排队优先级检查继续生效，试验不能借用更早任务的预留。

例如原需求 7 核的任务可以在实时余量为 6 核时启动，仍预留 7 核。此时计时记录的 `decision` 为 `short-cpu-trial`，`required_cores` 为 6，`request_cores` 为 7，`short_cpu_trial` 保留原始门槛。评估时应同时比较排队时间、执行时长和同批其他任务的进度。

## 移动设备调试 {#mobile-development}

模拟器、iOS 真机和 Android 设备分别协调。安装、启动和设备测试在同一组内串行。交互式调试器和持续输出的日志直接运行。参阅[设备示例](guide.md#模拟器与真机调试)。

在匹配 [`isolated_ports` 规则](plugins.md#browser-locks)的工作树里，直接执行 `devq -- xcrun simctl spawn booted launchctl list` 只申请工作树锁和模拟器组锁。另一工作树里已隔离的无界面 Playwright 测试可以同时运行，其他模拟器操作仍需等待。运行 `devq why --json --rules -- xcrun simctl spawn booted launchctl list` 可预览锁范围，不会连接模拟器。

命令须以 `xcrun` 或 `/usr/bin/xcrun` 开头，设备选择器须为 `booted` 或单个模拟器的 UUID。用 Shell 包装这条查询、添加额外参数、设置 `DEVELOPER_DIR` 或 `TOOLCHAINS`、指定 `--single` 或 `--exclusive` 时，仍然独占整机。

## 配置与诊断 {#configure-and-diagnose}

执行 `devq --show-policy` 查看配置和日志路径。先检查 `~/.config/devq/config.json` 中的 `workers`，旧值可能限制并发。[配置示例](../examples/history.json)。

将 `adaptive.history.enabled` 设为 `false` 会关闭历史学习和 CPU、内存用量轨迹存储。实时调整和计时记录仍然可用，包括锁区间和等待原因。

## 离线回放 {#evaluate-policy-changes}

在源码仓库根目录运行以下命令，将路径换成本机 JSONL 记录。比较同一批任务的预留过量与不足，避免公开原始日志。

```sh
cargo run --locked --example replay < "$HOME/.local/state/dev-limit/timings.jsonl"
```

[查看详细阈值和采样规则](/scheduling.md)。
