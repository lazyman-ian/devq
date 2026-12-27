# devq 中文入门

devq 让同一台 Mac 上同一用户的多个项目、终端和编程助手共享构建与测试队列。
只有通过 devq 启动的任务参与调度。无需常驻服务，安装后即可使用默认配置。

## 从 1.x 升级

**先暂停提交新任务，等所有运行中和排队中的 1.x 任务自然结束，再统一升级。**
两个版本使用不同的名额锁，混用可能超出设备预算。保留现有锁文件。
使用 Homebrew 时运行 `brew update` 和 `brew upgrade lazyman-ian/goku/devq`。
用 `devq --version` 确认终端和编程助手都切换到了 2.x。

- 普通命令去掉 `--light` 和 `--heavy`。需要单个工作进程时用 `--single`，需要独占机器锁时用 `--exclusive`。
- 默认配置为 `{}`。若旧配置中有 `workers: 3`，删除该项才能让单任务按设备负载自动扩展。
- 状态脚本改读 `pool.busy` 和 `pool.reserved_cores`。沙箱按需允许新版名额锁，详见[升级指南](upgrading.md)。

## 安装和试跑

```sh
brew install lazyman-ian/goku/devq
devq --version
devq status
devq -- /usr/bin/printf 'hello from devq\n'
```

如果 Homebrew 提示来源未受信任，请先查看[安装公式](https://github.com/lazyman-ian/homebrew-goku/blob/master/Formula/devq.rb)。
确认后执行 `brew trust --formula lazyman-ian/goku/devq`，再重新安装。
这条命令只信任 devq，其他公式的设置保持不变。

进入项目目录，先用 `why` 查看调度原因，再运行项目原有的检查。下面以 Rust 项目为例。

```sh
devq why -- cargo test
devq -- cargo test
```

在另一个终端运行 `devq status --watch`，每两秒查看一次占用情况。按 Ctrl-C
退出监控。其他项目也可直接运行 `devq -- swift test` 或 `devq -- pnpm test`。
长期运行的开发服务器会一直占用名额，建议单独启动。

## 看懂队列

所有任务共享一个 CPU 和内存池。默认按在线逻辑核心数的 85% 向下取整，至少保留一个工作名额。
单个任务可以使用整个池中可分配的资源。`workers` 是可选的单任务上限。
devq 会根据当前 CPU 占用、剩余内存、温度和已运行任务的预留量，决定新任务何时启动、分配多少个工作进程。
例如 18 核、128 GiB 的 Mac 有 15 核预算。扣除预留后剩 40 GiB 时，按剩余内存占比最多分到 4 个工作进程。
已启动任务保留原有工作进程上限和互斥锁。部分脚本可能自行启动更多进程。

启动时可复用最近两秒的 CPU 计数。需要新采样时，8 核及以上设备的最短采样窗口为 50 毫秒，其他设备为 100 毫秒。
devq 在等待子进程退出时顺便采样，首次约在启动后 150 毫秒，随后通常间隔 1 至 4 秒。
三个完整区间后可释放多余预留。CPU 占用上升时及时增加预留，下降时保留上一区间的读数作为下限，按 2 秒半衰期平滑下降，向上取整到 0.25 核的倍数，最低 0.25 核。汇总后再为新任务分配整数个工作进程。
系统可用内存已反映当前驻留量，因此额外预留近期峰值与当前驻留量的差额，再加峰值的 25%，按 128 MiB 向上取整，最低 128 MiB。
若驻留量增长至少 128 MiB 且达到上次读数的八分之一，额外预留未来一秒的预计增长量，上限为当前驻留量，并在 500 毫秒后复查。
稳定后第一次漏采会额外保留 0.25 核和 128 MiB。持续漏采至少恢复初始预留。扫描每 8 个进程检查一次 5 毫秒软预算，达到时间或容量上限后等 4 秒再采。
任务退出或单次归还至少 1 核或 512 MiB 时唤醒等待者，另有 1.75 秒超时复查。并发突增仍可能产生短时竞争。
沙箱读不到内存压力时，若能读取虚拟内存计数，调度器会参考可用内存和换页量，状态显示 `vm-swap`。

默认参考同一目录下相同命令最近 30 天内最多 12 次成功运行的记录。内存估算取最近峰值和第 90 百分位数中的较大值，再加 25%。
精确记录不足时，可参考同目录、同工具、同操作的相似命令，保留精确记录中的高峰。可识别的复合命令保留目录、操作和命令顺序，无法确认的脚本按完整参数区分。
CPU 估算取退出统计和进程树累计采样中的较大值。脱离进程树前未被采到的消耗仍可能漏记。
同一命令最近一次完整运行至少 1 秒且实际占用比 worker 数多至少 0.5 核时，成功任务按连续两个区间都达到的用量提高 CPU 预留。普通失败仅在 15 分钟内为重试提供平均 CPU 参考，不计入成功样本。
日志的 `claim_stats` 记录实际预留的时间加权平均值、增减次数和推迟更新次数。`scan_stats` 记录扫描耗时和漏采原因。用[离线回放](scheduling.md#evaluate-policy-changes)比较预留过量和不足。
任务结束时，日志的 `usage_trace` 最多保存 32 段有效采样，每段依次记录距启动的毫秒数、CPU 峰值（千分之一核）和驻留内存峰值（MiB）。
关闭 `adaptive.history.enabled` 后仍动态调整预留，不保存采样曲线。
如果历史运行已用满当时分到的并发额度，后续运行仍可随资源增加而扩容。
等待时不占用 CPU 或内存配额。若可用内存一直不足，首个任务也可能一直等待。
可对照 `devq --explain -- cargo test` 的 `request_mib` 和 `devq status --json` 的 `room_mib`。

用 `devq --show-policy` 查看生效的策略和日志路径。按需在 `~/.config/devq/config.json` 中[覆盖默认值](../examples/history.json)。
`--single` 将支持的工具限制为一个工作进程，`--exclusive` 申请整机共享资源的独占锁。无需该锁的任务仍可并行。
已确认端口和浏览器环境独立的 Playwright 测试可跨工作区并行。同一工作区保持互斥，详见[浏览器锁](plugins.md#browser-locks)。

## 模拟器与真机调试

沿用原来的设备参数。下面前三条查询设备，后三条只预览调度。将示例中的应用标识和设备参数换成项目实际值，去掉 `why` 即可运行。

```sh
devq -- xcrun simctl list devices available
devq -- xcrun devicectl list devices
devq -- adb devices -l
devq why -- xcrun simctl launch --wait-for-debugger booted com.example.app
devq why -- xcrun devicectl device process launch --device "$UDID" --start-stopped com.example.app
devq why -- adb -s "$SERIAL" shell am start -D -n com.example/.MainActivity
```

- 设备列表和 `adb logcat -d` 进入同一个资源池，不申请独占锁。
- 安装、普通启动、截图和指定目标的设备测试按组排队。iOS 模拟器、Apple 真机、Android 各一组，同组串行。Android 模拟器和真机共用一组。不同组在名额和其他锁允许时可以并行。沙箱拒绝访问分组锁时，devq 会提示并回退到整机独占。用 `devq status --json` 查看 `mobile_locks`。
- 等待调试器的启动命令退出后即释放锁，再用 LLDB 等工具连接。带 `--console` 的启动、交互式 LLDB、`adb shell` 和持续输出的 `adb logcat` 默认直接运行，不占名额，也不保护设备。若整个会话都需要整机独占，可显式加 `--exclusive`。
- Hook 会提示把能识别的有限操作放进队列。建议把日志流和构建命令分开执行，外层脚本持有的名额不会因内部启动调试器而释放。详见[调度规则](scheduling.md#mobile-development)。

## 接入编程助手

将 [Hook 示例](../examples/agent-hook.json)中的规则合并到原有配置，保留其他规则。
它会提示助手通过 devq 重试识别到的构建或测试命令。Claude Code 和启用了兼容插件的
DSH Desktop 可共用配置。修改后重启 DSH Desktop。Codex 需要在 `/hooks`
中核对并信任新增或变更的命令。

可选的[移动项目规则](../examples/plugins/mobile.json)将 `swift test` 的并发上限
设为 2，并让 Hook 识别 `check-app verify`。安装规则后，用 `devq plugins`
查看加载情况。详见[助手与 Git 接入](agents.md)和[调度原理](scheduling.md)。

项目采用 [MIT 许可证](../LICENSE)。
