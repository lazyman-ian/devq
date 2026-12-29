# devq 路线图

[English](ROADMAP.md) · [发行版本](https://github.com/lazyman-ian/devq/releases) · [进行中的 PR](https://github.com/lazyman-ian/devq/pulls)

让多个编程助手跨项目同时构建和测试时，Mac 仍能及时响应。**先找出可以安全并行、却在互相等待的任务。** 测试如果卡在浏览器独占锁上，多给几个 CPU 核也无济于事。

## 已发布功能和主线进展

| 版本 | 用法 |
| --- | --- |
| [2.3](https://github.com/lazyman-ian/devq/pull/15) | 用 `devq init --dry-run` 预览注册内容，用 [`devq doctor`](docs/agents.md#connect-an-agent) 检查配置、插件和钩子处理器。客户端是否信任并实际调用钩子，需要在客户端里确认。 |
| [2.4](https://github.com/lazyman-ian/devq/pull/22) | 用 `devq status --json` 查看[锁冲突和压力等待](docs/scheduling.md#read-wait-totals)。[编程助手模式](https://github.com/lazyman-ian/devq/pull/21)使用相同的报告。 |
| [2.5](https://github.com/lazyman-ian/devq/pull/24) | 用 `devq why --json --rules -- swift test` 预览命中的规则和要申请的锁。查看 `machine_lock_rule` 可知为什么需要独占整机。 |
| [2.6](https://github.com/lazyman-ian/devq/pull/26) | 在交互式终端运行 `devq status` 可跟踪队列。面板[只重绘有变化的行](https://github.com/lazyman-ian/devq/pull/28)，并对比[最近一小时和过去 24 小时](https://github.com/lazyman-ian/devq/pull/29)。用 `--once` 查看一次详细报告。 |
| [2.6](https://github.com/lazyman-ian/devq/pull/27) | 运行 `devq plugins check ./draft --json` 可在安装前[检查整组 v1 插件](docs/plugins.md#check-a-proposed-set)。 |

历次发布见[更新日志](CHANGELOG.md)。

## 优先找出可以避免的锁等待

先选两个工作树，各运行一组无头 Playwright 测试。

1. 比较多个时间段内已结束的任务。用 `lock_contention.top`、`holder_rule` 和 `waiter_rule` 找出反复出现的冲突。保留匹配不完整的标记。多个任务可能同时等待，重叠时长不能直接相加。
2. 在隔离队列中用真实浏览器复现。端口、浏览器用户目录和输出目录各自独立时，检查[现有浏览器规则](docs/plugins.md#browser-locks)能否让两组测试并行。分别测量排队时间和两组测试全部完成的耗时。若调整配置就能解决问题，补充示例，保持调度器不变。
3. 只有已确认相互独立的任务仍会互相阻塞，才考虑缩小锁范围。验证两组测试可以重叠，同一工作树、共享资源和显式 `--exclusive` 仍受保护。让新旧客户端轮流先启动。排队时已取消或超时的任务不得启动。

## 接着解释工具实际收到的并发上限

扩展 [`devq why`](docs/plugins.md#explain-a-match)，解释并发限制怎样传给工具。例如，调度器若分配三个工作进程，`cargo test -j8` 会变成 `cargo test -j3`，而 `-j2` 仍保留两个。预览可以显示上限，实际分配数量取决于准入时的负载。

用测试子进程实际收到的参数和环境核对解释，覆盖原生参数、环境变量提示、继承的 jobserver 和可选的 Jest 辅助文件。无法判断脚本内部行为时标为未知。报告中不输出完整命令或环境变量值。保留 [Playwright 串行配置](docs/scheduling.md#worker-limits)和用户设置的较低上限，预览时不执行项目代码。Gradle、pytest-xdist 和 CMake 继续保留自动并发设置，有可复现的案例再考虑调整默认行为。

## 调整默认调度策略前的验证

在一台 Mac 上[同时运行三个 Cargo 构建](README.md#three-simultaneous-cargo-builds-with-and-without-devq)时，devq 降低了内存峰值，但整批耗时增加了。接下来用实际竞争的进程分别测两种情况。

- **冷启动和恢复。** 分别用 1、2、4、8 个会话，对比同时启动与错峰启动。混合没有历史记录的构建、短检查和队列外负载，覆盖一台内存较小的 Mac。取消队首任务，打断运行中的任务，确认符合条件的任务能继续启动。
- **重复运行的短检查。** 固定同一份满足条件的历史，分别开启和关闭[短任务 CPU 试验](docs/scheduling.md#optional-short-job-cpu-trial)做对照。分开统计候选任务数和实际以 `short-cpu-trial` 启动的次数。累计等待 CPU 满 10 秒后，试验可在实时余量少一核时放行，资源池仍按完整预测值预留。默认保持关闭。

固定工作负载和缓存状态，记录运行次数、前台轻量操作的 P95 延迟、内存受压时长和换出量。按负载比较排队和运行时间，同时检查最长等待、未启动数、失败数和整批耗时。只有响应速度或内存压力一项持续改善、另一项不恶化，老任务仍有机会运行且整批耗时没有明显增加，才调整默认值。单靠[资源预留回放](examples/replay.rs)无法评估准入或前台延迟。

## 暂缓的方向和重启条件

| 提议 | 何时重启 |
| --- | --- |
| 容器计量和常驻辅助进程 | 本地驱动能测量启动程序之外的工作，并确认何时结束。客户端空闲时虚拟机仍可能满载，未知用量应明确标注。 |
| 桌面自动化 | 驱动能跨工具调用处理取消、清理和人工接管，并遵守客户端原生锁。Shell 钩子无法跨调用持有桌面锁。 |
| 按设备加锁 | 能可靠地把不同选择器识别为同一台设备。身份不确定时保留[分组锁](docs/scheduling.md#mobile-development)。 |
| 编辑器或菜单栏应用 | 具体工作流程需要的功能超出现有终端面板、JSON 快照和持续输出的范围。 |
| 新插件格式 | 多个独立项目需要同一项 [v1 规则](docs/plugins.md)无法表达的能力。旧客户端仍须遵守必要的互斥约束。 |
| Linux | 新的[平台实现](docs/architecture.md#where-a-new-integration-belongs)能保留队列所有权、采样和取消行为。在 macOS 上运行容器是另一个问题。 |

前台进程继续负责标准流、信号、退出状态和锁的生命周期。嵌套命令共享外层预算。保持无常驻调度服务的设计，保留编程助手原有权限。

欢迎[提交负载示例](https://github.com/lazyman-ian/devq/issues/new?template=feature.yml)，说明会话数、虚构的命令、哪些任务应当并行，以及取消后还有哪些工作在运行。请勿附上私有日志、路径或截图。
