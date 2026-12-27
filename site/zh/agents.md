# 接入编程助手

只要给命令加上 `devq --`，它就能加入队列。需要提醒助手自动重试时，再接入 PreToolUse。钩子只返回判断，命令仍由调用方执行，原有审批继续生效。

## Claude Code 和 Codex

把 [示例配置](../examples/agent-hook.json) 中的 PreToolUse 组并入现有文件，保留其他设置。找不到 devq 时，用 `command -v devq` 查询完整路径。

- Claude Code 使用 `~/.claude/settings.json`。匹配器 `^[Bb]ash$` 同时支持 Bash 和 bash。
- Codex 默认使用 `~/.codex/hooks.json`。在 `/hooks` 核对命令后信任该钩子。
- DSH Desktop 可通过 Claude Code hooks 插件复用配置，修改后重启客户端。

## 验证

```sh
printf '%s\n' '{"tool_name":"Bash","tool_input":{"command":"cargo test"}}' | devq --hook
printf '%s\n' '{"tool_name":"bash","tool_input":{"command":"devq -- cargo test"}}' | devq --hook
```

第一条应提示通过队列重试，第二条返回 `{}`。这只验证处理器，还要在客户端中确认钩子实际触发。Git 提交和发布步骤单独运行。

`command -v pytest`、`command -V make` 等路径查询直接通过。钩子仍会检查 `command -v pytest && pytest` 里实际执行的测试。单独查询或停止 Gradle 守护进程、查看 Xcode 构建设置时也会放行。同一条命令中另行执行的构建仍需排队。

如需接入 Git 钩子，参阅[完整示例](/agents.md#queue-a-git-hook)。
