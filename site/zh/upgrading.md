# 升级到 3.x

停止提交新任务。确认所有终端、编程助手和 Git 钩子的运行及等待任务都已结束。1.x、2.x 与 3.x 使用不同队列协议，混用可能导致超额启动。保留原有锁文件，统一更新入口。

使用 Homebrew 时运行 `brew update` 和 `brew upgrade lazyman-ian/goku/devq`。保留与程序同目录的 Jest 辅助文件。标准版初次使用会创建默认配置。通过 `devq --show-policy` 核对 `scheduler` 为 `foreground`，用 `devq doctor` 检查钩子。自定义发行包需在队列空闲时切换配置。

## 更新命令

管理集成和队列请使用 `devq init`、`devq doctor` 和 `devq profile switch`。`dev-limit` 将首个程序名当作外部命令。例如 `dev-limit profile switch` 等同于 `devq -- profile switch`。该入口支持 `--status` 等显式选项，不接受空参数。

- 默认使用 `devq -- command`，移除旧的 `--light` 和 `--heavy`。
- 限制单个工作进程时使用 `devq --single -- command`。
- 需要取得机器互斥锁时使用 `devq --exclusive -- command`。

移除不再需要的 `workers` 上限。监控脚本改读 `pool`。用 `devq --version` 和 `devq status --json` 核实版本与资源池。回退前同样要等当前队列清空。

## 升级插件文件

devq 3.0.0 读取 v1 JSON 插件。3.1.0 只接受 v4。切换前保留原目录以便回退，把插件一起复制到草稿目录。把顶层 `version` 改成数字 `4`。将每条规则的条件（如 `command`）移入 `when`，约束（如 `max_workers`）移入 `require`。用新程序运行 `devq plugins check ./draft --json`。通过后替换现用插件，执行 `devq plugins --json` 核对版本，再恢复提交。回退到 3.0.0 时一并恢复配套的插件文件。详见[安装前检查](plugins.md#安装前检查)。

## 沙箱和监控

沙箱须允许在 `lock_file` 所在目录创建和原子替换文件、监听通知。保留调度锁和 `state.json`。状态中的 `slot` 表示任务编号。简版 `status --brief --json` 省略命令和传感器读数。

[查看沙箱和监控迁移细节](/upgrading.md#check-sandboxes-and-monitoring)。
