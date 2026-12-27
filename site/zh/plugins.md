# 插件开发

插件是保存在 `~/.config/devq/plugins.d/` 的 JSON 文件，每次调用重新读取。新规则只对新任务生效。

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
