# 更新日志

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
