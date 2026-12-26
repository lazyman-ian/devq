# devq 中文入门

devq 让同一台 Mac 上同一用户的多个项目、终端和编程助手共享构建与测试队列。
只有通过 devq 启动的任务参与调度。无需常驻服务，安装后即可使用默认配置。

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

[默认配置](../examples/default.json)提供两个轻任务名额，适合能识别的小范围检查。
重任务通常可以同时运行两个，每个最多使用三个受支持的工作进程。系统繁忙时，
devq 会降低新任务的并发上限。第三方脚本可能自行启动更多进程。

用 `devq --show-policy` 查看生效的策略和日志路径。若要自定义，将完整配置放到
`~/.config/devq/config.json`。修改并发名额前，先等正在运行和排队的任务结束。

默认关闭基于历史记录的调度。[历史策略示例](../examples/history.json)会估算
任务需要的内存，使用前请根据本机情况调整。**预留内存过大时，即使没有其他任务，
首个任务也可能一直排队。** 可对照 `devq --explain -- cargo test` 中的
`request_mib` 和 `devq status --json` 中的 `room_mib`。修改配置后重新提交任务。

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

- 设备列表和 `adb logcat -d` 通常走轻队列，不申请独占锁。
- 安装、普通启动、截图和指定目标的设备测试按组排队。iOS 模拟器、Apple 真机、Android 各一组，同组串行。Android 模拟器和真机共用一组。不同组在名额和其他锁允许时可以并行。沙箱拒绝访问分组锁时，devq 会提示并回退到整机独占。用 `devq status --json` 查看 `mobile_locks`。
- 等待调试器的启动命令退出后即释放锁，再用 LLDB 等工具连接。带 `--console` 的启动、交互式 LLDB、`adb shell` 和持续输出的 `adb logcat` 默认直接运行，不占名额，也不保护设备。若整个会话都需要整机独占，可显式加 `--heavy`。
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
