# 更新日志

## 3.1.0

- **插件格式不再兼容旧版。** 每个 JSON 插件都要求 `"version": 4`，包括已停用的文件。条件放进 `when`，约束放进 `require`，同一文件可用 `templates` 复用约束。先复制目录，在副本中更新每个文件，再用新程序运行 `devq plugins check ./draft --json`。插件列表会显示各文件的格式版本。
- 运行 `devq plugins capabilities` 查看已注册的条件和效果。[插件规则](plugins.md)可以匹配 `--` 前的参数，同时申请锁、配额和预算。编译进发行包的扩展可以注册更多字段。
- **自定义发行包的 Rust 接口有变更。** 将 `Plugin::documents()` 的返回类型改为 `&[String]`，每个字符串是一份 v4 JSON 文档。用 `revision()` 绑定策略包摘要，移除对 `foreground::validate_documents` 的调用。`profile init` 和 `profile switch` 都会使用已注册的能力校验整组文档。切换策略版本前先排空队列。后续更新规则和模板无需重新编译。

## 3.0.0

**本次升级会更换队列协议。** 暂停提交，等 1.x 或 2.x 运行中和排队中的任务全部结束，统一更新脚本、钩子和终端。用 `devq --version` 和 `devq status --json` 验证后再恢复提交。详见[升级指南](upgrading.md)。

- 前台进程一次申请锁、配额、CPU 和内存。等待者不占用资源，无需常驻服务。
- 支持共享锁、独占锁、目录锁、配额池、固定预算和简版队列快照。独立发行包可以编译受信任的扩展，标准版继续支持 v1 JSON 插件。
- 启动时结合历史预测与实时采样，为同时启动的无历史任务预留增长空间。压力测试独占资源池，包管理器启动的 Jest 也受并发上限约束。
- 状态中的 `slot` 代表任务编号。简版 JSON 按运行和等待分组，省略命令摘要。

## 2.6.1

- [使用 `--max-wait` 等待整机锁](scheduling.md#limit-queue-time)时，收到 macOS 的解锁通知即可重试，减少连续执行短任务时的交接延迟。任务仍须在截止前取得锁。如果无法监听通知，或被唤醒八次后仍未取得锁，任务会继续按原定时器重试。
- 每次发布都会提供 Apple Silicon 和 Intel Mac 的[性能对比](releasing.md#发布性能检查)和原始测量数据。

不限时任务的等待方式和锁范围保持不变。现有 2.x 队列和 v1 插件保持兼容。

## 2.6.0

- 在前台交互式终端运行 `devq` 或 `devq status`，可实时查看队列和主机压力，对比[最近 1 小时和过去 24 小时](scheduling.md#read-wait-totals)的排队情况。按 `q` 退出，用 `devq status --once` 查看一次报告。管道和 JSON 输出仍默认只报告一次。单次报告和 JSON 保留最近 1 小时统计和最新日报（如有），仅实时面板显示滚动 24 小时统计。
- 运行 `devq plugins check ./draft --json` 可在安装前[检查整组 v1 插件](plugins.md#安装前检查)。即使已安装的插件损坏，仍能检查候选目录。钩子只在匹配规则需要标记文件时才查找工作树。
- 使用 `--max-wait` 等待资源锁满 500 毫秒后，重试间隔可从 20 毫秒延长到 60 毫秒，减少唤醒次数，发现锁已释放的时间也可能推迟。临近截止时恢复快速重试。未设置时限的等待保持原样。

现有 2.x 队列和 v1 插件保持兼容。

## 2.5.0

- 运行 `devq why --json --rules -- swift test`，预览命中的[插件规则](plugins.md)和命令将申请的资源锁。预览不会启动命令，规则明细也不会写入计时记录。
- 用 `machine_lock_rule` 查看命令需要独占整机的原因。`devq status --json` 的锁冲突记录可显示持锁和等待双方命中的规则，并标出双方处于不同工作树的情况。
- 用 `adaptive.history.short_cpu_trial` 开启[短任务 CPU 准入试验](scheduling.md)。历史表现稳定的短任务累计等待 CPU 达到 10 秒后，可在实时可用核心数比预测少 1 核时启动。资源池仍按完整预测值预留 CPU。

试验默认关闭。现有 2.x 队列和 v1 插件配置保持兼容。

## 2.4.0

- 用 `devq status` 查看任务等锁期间有哪些已结束的任务持有同一资源锁。小时和日报会标出未匹配或仅部分匹配的等待区间。持锁任务写入计时记录后才能参与匹配。
- 用 `devq status --json` 查看 `lock_contention` 和 `pressure_by_reason`。压力等待按主机繁忙、CPU 余量不足、温度或传感器限制、名额限制及未知原因分别计时。关闭历史学习后，本机计时记录仍保留等待诊断信息。
- 宽终端用条形图显示 CPU 和内存预留量。用 `devq why --json -- cargo test` 预览调度决策，或设置 `DEVQ_OUTPUT=agent` 让报告默认输出 JSON 并减少常规提示。

2.x 的队列和锁格式保持兼容，默认调度策略不变。如何解读重叠的等待时间，详见[调度指南](scheduling.md#read-wait-totals)。

## 2.3.0

- 用 `devq init --dry-run` 预览 Codex 和 Claude Code 的钩子，再用 `devq init` 补齐注册。已有的匹配项保持不变。新增 Codex 钩子后请在 `/hooks` 核对命令。
- 用 `devq doctor` 只读检查用户设置、插件和内置处理器。两条命令均支持 `--codex`、`--claude` 和 `--json`。详见[接入编程助手](agents.md)。
- 旧脚本若运行名为 `init` 或 `doctor` 的外部程序，请改用 `devq -- init` 或 `devq -- doctor`。2.x 的队列和锁格式保持兼容。
- 分离 macOS 资源采集、助手协议和命令启动逻辑。CLI 和钩子仍使用原生程序，开发验证和发布工具改用 Node.js 24 内置模块，移除 Python 依赖。

## 2.2.0

- 用 `devq --max-wait 30s -- cargo test` 限制资源锁和资源池准入的总等待时间。超时会提示 `command not started` 并返回 124。默认仍可一直等待。已启动的命令保留自身退出码，也可能返回 124。
- 等待时显示锁的范围，或 CPU 和内存的需求与余量。缺失读数标为 `?`。
- 实时和每日汇总都列出内存、换页等等待时间，区分中断、排队超时和启动前检查失败。
- Cargo、Gradle、pytest-xdist、Make、Ninja、CMake 构建和 CTest 的显式并发数受分配额度约束。有配置的 Playwright 项目默认串行，可用 `--workers=4` 在额度内请求最多四个工作进程。
- 编程助手钩子放过路径查询、单独的 Gradle 守护进程控制和 Xcode 设置查询。同一行的其他命令仍会检查。

等待时限和并发设置见[调度指南](scheduling.md)。从 1.x 升级时，请先等待所有运行中和排队中的 1.x 任务结束，再按[迁移指南](upgrading.md)操作。

## 2.1.0

等待资源时释放已取得的锁，让较早的请求优先使用空余容量。冷启动估算可以参考相关操作和关联工作区。状态命令新增等待原因和最近一小时的任务摘要。

## 2.0.1

构建与测试共用 CPU 和内存预算，动态调整预留量。模拟器、真机和 Android 操作分别协调。升级前请先阅读[迁移指南](upgrading.md)。

## 1.0.0

首个公开版本，支持 Apple Silicon 和 Intel，提供 Homebrew 安装、命令预览、插件和编程助手钩子。

[完整更新日志](/changelog.md) · [下载发布包](https://github.com/lazyman-ian/devq/releases)
