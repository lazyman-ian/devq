# devq 路线图

[English](ROADMAP.md) · [里程碑](https://github.com/lazyman-ian/devq/milestones) · [进行中的 PR](https://github.com/lazyman-ian/devq/pulls)

多个编程助手（Agent）跨项目同时工作时，让 Mac 仍能及时响应。阅读和规划可以并行，消耗大量资源的步骤需要协调，包括在其他进程和虚拟机里执行的工作。命令继续在前台运行，保留标准流、信号和退出状态，无需常驻调度服务。未来版本号是规划目标，已发布的功能见[更新日志](CHANGELOG.md)。

## 已发布 · 2.2 · 解释等待原因，允许限制排队时间

一个终端在构建应用时，另一个终端的推送前检查可能看起来像卡住了。发起检查的终端现在会在标准错误流显示正在等待的锁，或 CPU、内存的需求和余量。缺失读数标为 `?`。

- 用 `devq --max-wait 30s -- cargo test` 限制资源锁和资源池准入的总等待时间。准入前到期会返回 124，命令此后也不会启动。已启动的任务照常执行，默认仍可一直等待。
- [实时统计和日报](docs/scheduling.md)显示内存等待时长，其中包含换页等待。两者都区分启动前检查失败、排队中断和超时，并标明覆盖不完整的情况。
- Hook 放行 `command -v pytest`，仍能识别 `command -v pytest && pytest` 中实际执行的测试。Cargo 的 `-j8` 等显式并发数受分配额度约束。有配置文件的 Playwright 项目默认串行，可用 `--workers=2` 请求最多两个工作进程。

保留隔离回归测试，覆盖取消、到期与准入竞争、旧版计时记录兼容。等待中断后，下一个符合条件的任务仍应能启动。

## 下一步 · 2.3 · 确认接入和并发限制是否生效

- 提供只读诊断，检查多份安装是否冲突、策略来源、插件和 Jest 辅助文件。分别说明 [Hook](docs/agents.md) 自测结果，以及是否有证据表明客户端实际调用过它。
- 扩展 `devq why`，说明工具通过原生参数、环境变量或上级进程的 jobserver 接收并发限制，指出显式设置的影响。例如，同时显示 Cargo 请求和实际生效的并发数。避免输出完整命令和环境。
- 探索如何保留 Playwright 项目的并行设置，同时保护串行项目，预览时不执行项目代码。分别使用项目配置和命令行参数，检查测试体的执行时间是否重叠。
- 在较小内存的 Mac 和多个编程助手上验证双终端入门流程。新用户应能发现入口版本不一致，并在保持客户端信任设置不变的情况下确认哪些检查会进入队列。

## 候选方向 · 2.4 · 多个 Agent 并发时保持 Mac 响应流畅

一个 Agent 就能启动八个测试进程，另八个 Agent 可能只在读文件。[并行转写和视频处理的用户反馈](https://github.com/anthropics/claude-code/issues/99267)说明了只看会话数会漏掉哪些负载。

1. **说明队列能看到什么。** 在 `why` 和 `status` 中区分启动准入、工具并发上限和实际用量。标明进程树采样不全、资源池为空但主机繁忙、启动程序退出后任务可能仍在运行等情况。保留未知读数，避免把整机压力归因给某个 Agent。
2. **验证跨会话的启动高峰。** 在空闲的 Mac 上，赶在首次用量采样前同时提交八个没有历史记录的重任务，对比[现行准入策略](docs/architecture.md)和错峰启动的效果。测试内存压力、换页活动或进程数快速上升时延后新重任务，压力缓解后恢复并发。客户端能可靠标识任务分组时，验证限制单个调用方的突发并发量能否让其他任务用上空余资源。嵌套命令仍共享外层预算。
3. **验证压力过后的恢复。** 分别用 1、2、4、8 个 Agent 混跑长构建和短检查，加入锁竞争和队列外负载。取消队首、打断运行中的任务，等压力缓解后重试。排队超时的命令不得启动。另测[工具超时后子进程仍在运行](https://github.com/anthropics/claude-code/issues/68647)的情况。

保持任务批次和缓存状态一致，记录内存受压时长、换出量、进程数峰值和前台轻量操作的 P95 延迟。同时按负载比较排队时间分位数、最久等待、未启动数、失败数和整批完工时间。调整默认策略前，要求受压时间缩短或交互响应变快，另一项不能恶化，老任务仍有机会运行，整批任务也不能明显变慢。用实际竞争的进程验证，[资源预留回放](examples/replay.rs)只能评估运行中的任务。

## 拟议试点 · 前台进程树之外的工作

以下两个试点都依赖上述测量，初期由用户显式启用。保留 Agent 原有权限，不停止无关进程。

### 第一项 · 本地容器

现在就可以用 `devq -- docker run --rm test-image make test` 让 Docker 客户端排队。客户端空闲时，[Docker Desktop 虚拟机](https://docs.docker.com/desktop/settings-and-maintenance/settings/)仍可能满载。仅凭客户端进程树无法推算容器用量，也无法强制执行容器配额。

- 先支持确认在本地引擎上执行、前台运行且会结束的 [Docker run](https://docs.docker.com/engine/containers/run/) 任务。读不到容器用量时保留保守预算，避免从空闲客户端学出过低的估算，也避免把虚拟机和容器用量重复相加。保留用户已有的更低上限。
- 同时提交两个容器任务和一次原生构建，覆盖排队取消、客户端断连和指标缺失。无法确认容器已退出时标为未知，放行后续任务前重新检查主机压力。单凭 `--rm` 无法判断容器是否已停。
- 分别验证 [Compose 联动启动的依赖](https://docs.docker.com/reference/cli/docker/compose/run/)、共享容器里的 `exec` 和 [Buildx 构建器](https://docs.docker.com/build/builders/)。对后台服务、远程构建器和目标不明的任务，明确标注能调度的范围。本地客户端退出后，这些工作仍可能继续。比较 OrbStack、Podman 和 Apple container 的行为后再决定哪些机制可以复用。

### 第二项 · Computer Use 和浏览器自动化

现有 [Shell Hook](docs/agents.md) 无法跨多次工具调用持有桌面锁。先从能控制执行和清理的浏览器驱动或 [Computer Use 驱动](https://developers.openai.com/api/docs/guides/tools-computer-use/)入手。

- 分开处理浏览器启动开销、常驻内存和共享输入设备的使用权。在同一桌面上，依次执行各自的“观察、操作、复核”短流程。浏览器存活期间遵守[持久用户目录锁](https://playwright.dev/docs/api/class-browsertype#browser-type-launch-persistent-context)，环境隔离且预算充足时允许并行。
- 测试两个 Agent 竞争和人工接管。排队取消后不得发送任何输入。等待用户批准时让出控制权，恢复后重新读取界面再操作。不记录截图、按键或工具调用内容。
- 逐个验证客户端的 [Hook 覆盖范围](https://developers.openai.com/codex/hooks/)和原生锁。[Claude Code CLI](https://code.claude.com/docs/en/computer-use#one-session-at-a-time) 在首次操作时取得原生 Computer Use 锁，直到会话退出才释放。标明未覆盖的入口，保留客户端原有锁。

## 其他值得验证的负载

以下反馈用来设计测试，无法据此判断发生频率或断言当前版本仍有同样的问题。

| 负载 | 验证方法 |
| --- | --- |
| [MCP 服务](https://github.com/openai/codex/issues/21984)与[语言服务器](https://github.com/anthropics/claude-code/issues/64536) | 错开冷启动和索引，单独测量空闲时的内存占用。保持会话状态隔离，服务就绪后释放启动名额。 |
| [浏览器辅助进程](https://github.com/microsoft/playwright/pull/40709)与[桌面辅助进程](https://github.com/openai/codex/issues/38760) | 重现同时启动、重试和断连，记录进程峰值和残留。浏览器启动竞态已有上游修复。 |
| [工作树初始化](https://github.com/anthropics/claude-code/issues/92078)、依赖安装和[构建缓存](https://github.com/rust-lang/cargo/issues/16804) | 对比同一磁盘卷并行写入和错峰写入，检查剩余空间与前台延迟。保留用户文件。 |
| 测试数据库、模拟器和本地服务 | 为启动高峰预留资源，单独验证端口、设备和数据库冲突。避免让常驻服务一直占用工作进程名额。 |
| [本地模型](https://docs.ollama.com/faq)、转写和媒体编码 | 测量模型常驻开销、并发请求和统一内存压力，分开统计本地工作与远端推理。 |

## 待验证的问题

- 当命令没有显式指定并发数时，哪些工具需要主动设置原生上限？先对照[插件规则](docs/plugins.md)比较 Gradle、pytest-xdist 和 CMake，区分 Hook 识别与并发控制，保留已有的较低上限，单独验证交互和监听模式。
- 用户能否直接配置 VS Code 或 Zed 任务而无需安装扩展？哪些编程助手需要不同的 Hook 格式？在各个应用中验证取消、退出状态和客户端权限。
- 终端、编辑器和菜单栏能否显示一致的队列状态，同时避免泄露命令参数或将缺失的读数误判为机器空闲？
- 不同选择器可能指向同一台设备，什么情况下可以让两台设备独立调度？身份不确定时继续使用分组锁。
- 在 Linux 内运行 devq 与在 macOS 上调度容器是两个问题。如何协调 cgroup 限额、用户隔离和宿主机已经做出的资源预留？当前支持的平台仍为 macOS。

## 已完成 · 项目发布

已上线中英文指南、搜索和调度演示，启用 Apple Silicon 和 Intel 双架构 PR 检查、发布保护及独立的 Homebrew 验证。

## 提议

欢迎在[讨论区](https://github.com/lazyman-ian/devq/discussions)分享负载，或[提交功能请求](https://github.com/lazyman-ian/devq/issues/new?template=feature.yml)。请说明平台、会话数、虚构的命令示例、实际执行位置和取消后仍在运行的工作。对比单次和并发运行，说明资源紧张时希望哪些工作继续执行。请勿附上私有日志、路径或截图。
