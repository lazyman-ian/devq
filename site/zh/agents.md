# 接入编程助手

只要给命令加上 `devq --`，它就能加入队列。需要提醒助手自动重试时，再接入 PreToolUse。钩子只返回判断，命令仍由调用方执行，原有审批继续生效。

从 1.x 或 2.x 切换前，请先阅读[升级指南](upgrading.md)。

## 让编程助手读取队列

用 `devq status --json` 读取一次快照，或用 `devq status --watch --json` 在每次刷新时读取一行 JSON。
先看运行数 `pool.busy` 和等待数 `waiting.count`。有任务等待时，`waiting.jobs[0]` 会列出队首任务的等待原因和资源需求。读数为 `null` 表示暂时未知。

从 devq 2.4 起，可在编程助手的环境里设置 `DEVQ_OUTPUT=agent`，让报告默认输出 JSON。
运行命令时，devq 会省略常规的排队和获准启动提示。请保留标准错误流，以便读取等待原因和错误。钩子的行为不受该设置影响。

## Claude Code 和 Codex

从 devq 2.3 起，可以先预览，再注册并检查钩子。较早版本请按下文手动配置。

```sh
devq init --dry-run
devq init
devq doctor
```

两条命令默认查找已有的 Codex 和 Claude Code 配置目录。可以加 `--codex` 或 `--claude` 指定客户端，也可以同时指定两者。
显式指定客户端时，`init` 可以创建缺失的目录，例如 `devq init --codex`。如需覆盖默认目录，请将 `CODEX_HOME` 或 `CLAUDE_CONFIG_DIR` 设为绝对路径。
两条命令都支持 `--json`。

`init --dry-run` 只预览命令、匹配器和目标文件。请使用 PATH 中安装好的 `devq`。新钩子记录入口的绝对路径，升级时可以继续使用同一符号链接。
重复运行 `init` 会保留已匹配的注册项，包括指向同一程序的 `dev-limit` 旧入口。所有选中的客户端通过检查后，才逐个原子替换需要更新的文件。遇到无效配置或钩子冲突时，请先核对再重试。
如果 Codex 的 `config.toml` 存在，两条命令都会读取它。发现已在其中注册的 devq `PreToolUse` 命令时，会提示冲突，避免重复调用。只有 `init` 会写入设置，且只修改 JSON 文件。

运行 `init` 前请先保存客户端设置。更新已有文件时，devq 会加上建议锁，并在替换前再次检查内容。若文件被占用或内容已变更，请核对后重试。其他编辑器可能忽略建议锁，运行期间请避免同时保存同一文件。

若两个客户端通过符号链接共用同一份 JSON，只需运行一次 `devq init --claude`，其匹配器同时覆盖 `Bash` 和 `bash`。再运行 `devq doctor` 检查两个客户端。安装多个版本时，已注册的命令要指向正在执行检查的程序。

`doctor` 只读检查用户级 JSON 注册项、devq 配置和内置钩子处理器，不执行外部命令。信任状态和钩子是否实际触发，仍需在客户端中确认。
若要运行同名外部程序，请用 `devq -- init` 或 `devq -- doctor`。
两条命令成功时退出码为 0，需要处理报告中的问题时为 1，选项错误时为 64。JSON 输出可查看 `ok`、`clients` 和 `errors`。

### 手动配置

把 [示例配置](../examples/agent-hook.json) 中的 PreToolUse 组并入现有文件，保留其他设置。找不到 devq 时，用 `command -v devq` 查询完整路径。

- Claude Code 使用 `$CLAUDE_CONFIG_DIR/settings.json`，默认是 `~/.claude/settings.json`。匹配器 `^[Bb]ash$` 同时支持 Bash 和 bash。
  已有的 `"command": "devq"` 搭配 `"args": ["--hook"]` 也能识别。请关闭 `async` 和 `asyncRewake`，让客户端等待钩子返回判断。
- Codex 使用 `$CODEX_HOME/hooks.json`，默认是 `~/.codex/hooks.json`。将示例的匹配器改为 `^Bash$`。无论自动还是手动配置，都要在 `/hooks` 核对并信任新增或变更的命令。
- DSH Desktop 可通过 Claude Code hooks 插件复用同一份配置。`init` 不改 DSH 设置。修改匹配器后重启 DSH Desktop。

## 验证

```sh
printf '%s\n' '{"tool_name":"Bash","tool_input":{"command":"cargo test"}}' | devq --hook
printf '%s\n' '{"tool_name":"bash","tool_input":{"command":"devq -- cargo test"}}' | devq --hook
```

第一条应提示通过队列重试，第二条返回 `{}`。[Rust 处理器](../src/clients.rs)也支持 `exec_command` 事件中的 `tool_input.cmd`。
这只验证处理器，还要在客户端中确认钩子实际触发。Git 提交和发布步骤单独运行。

`command -v pytest`、`command -V make` 等路径查询直接通过。钩子仍会检查 `command -v pytest && pytest` 里实际执行的测试。单独查询或停止 Gradle 守护进程、查看 Xcode 构建设置时也会放行。同一条命令中另行执行的构建仍需排队。

如需接入 Git 钩子，参阅[完整示例](/agents.md#queue-a-git-hook)。
