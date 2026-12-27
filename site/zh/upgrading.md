# 从 1.x 升级

停止提交新任务。确认所有终端、编程助手和 Git 钩子的运行及等待任务都已结束。两个版本的名额锁不同，混用可能导致超额启动。保留原有锁文件，统一更新入口。

## 更新命令

- 默认使用 `devq -- command`，移除旧的 `--light` 和 `--heavy`。
- 限制单个工作进程时使用 `devq --single -- command`。
- 需要取得机器互斥锁时使用 `devq --exclusive -- command`。

移除不再需要的 `workers` 上限。监控脚本改读 `pool`。用 `devq --version` 和 `devq status --json` 核实版本与资源池。回退前同样要等当前队列清空。

[查看沙箱和监控迁移细节](/upgrading.md#check-sandboxes-and-monitoring)。
