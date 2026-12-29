# 插件开发

插件是保存在 `~/.config/devq/plugins.d/` 的 JSON 文件，每次调用重新读取。新规则只对新任务生效。

## 查看命中规则

安装下方示例后，运行 `devq why --json --rules -- check-app verify` 可以预览决策，目标程序不会启动。

版本 1 的 `rule_trace.sources` 按匹配顺序列出插件名称、从 1 开始的规则序号和作用字段。即使其他规则给出了更低的并发上限，这里也会保留原来的匹配项。

`resources` 说明每项资源判断的依据。例如 `{"rule":"shared-service","result":"worktree"}` 表示工作树锁已覆盖这项检查。完整的锁范围见 `locks`。直通命令在 `route` 中给出理由，两个列表为空。实际运行中才发生的锁降级无法提前预测。

`--rules` 只在 `why --json` 中使用一次，放在 `--` 之前。分隔符后的参数属于目标程序。普通 JSON、`--explain` 和计时记录均不含追踪信息。

## 限制工作进程

将以下内容保存为 `app.json`，然后执行 `devq plugins --json` 和 `devq why -- check-app verify`。

```json
{
  "version": 1,
  "name": "app",
  "rules": [{
    "command": "check-app",
    "args_prefix": ["verify"],
    "max_workers": 2,
    "worker_env": ["APP_TEST_WORKERS"],
    "hook": true
  }]
}
```

命令名和参数前缀需同时匹配。多条规则取最小上限。工具需要自行读取环境变量。每个插件名称必须唯一，文件上限为 64 KiB。插件无法执行脚本或授予权限。

## 浏览器锁 {#browser-locks}

只在各工作区有独立端口、浏览器配置和输出目录时使用 `isolated_ports`。查看[端口示例](../examples/plugins/ports.json)和[完整匹配规则](/plugins.md#browser-locks)。
