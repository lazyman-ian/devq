# 插件开发

devq 3.1.0 只接受 **v4 JSON 插件**。任一文件的版本不符，整组加载就会失败，已停用的文件也一样。标准版每次调用重新读取 `~/.config/devq/plugins.d/`。新规则只对新任务生效。

## 安装前检查

将准备保留的插件一起复制到单独的目录。将顶层 `version` 改为数字 `4`，把每条规则的条件放进 `when`，约束放进 `require`。旧的平铺写法会被拒绝。程序不会自动转换旧文件。替换现用插件前，用目标程序运行 `devq plugins check ./draft --json` 可以一起检查重名、文件大小和规则有效性。命令只读取指定目录。即使现用插件损坏，仍可检查修复稿。

检查沿用正式加载时的文件名顺序和规则，停用的文件也必须有效。指定目录不存在、目录本身或插件文件是符号链接，或任一插件无效时，程序向标准错误输出原因并返回 64。成功时和 `devq plugins --json` 一样列出名称、格式版本、启用状态和规则数量。空目录返回 `[]`。

每次扫描时，程序都通过已打开的目录句柄读取插件文件，再比对两次扫描得到的文件名和内容。两次结果不一致时，请等编辑结束后重试。通过后又修改了文件，也需要重新检查。

检查不会安装插件，也不核实项目标记是否存在或实际端口是否独立。安装后在目标工作树运行 `devq why --json --rules` 查看命中结果。已排队的任务保留原来的锁请求，请等相关任务结束后再改隔离规则。

## 查看命中规则

安装下方示例后，运行 `devq why --json --rules -- check-app verify` 可以预览决策，目标程序不会启动。

版本 1 的 `rule_trace.sources` 按匹配顺序列出插件名称、从 1 开始的规则序号和作用字段。引用模板时还会列出 `template` 名称。即使其他规则给出了更低的并发上限，这里也会保留原来的匹配项。

`resources` 说明每项资源判断的依据。例如 `{"rule":"shared-service","result":"worktree"}` 表示工作树锁已覆盖这项检查。合并后的锁、配额与预算见 `plan.locks`、`plan.quotas` 和 `plan.budget`。直通命令在 `route` 中给出理由，两个列表为空。实际运行中才发生的锁降级无法提前预测。

`--rules` 只在 `why --json` 中使用一次，放在 `--` 之前。分隔符后的参数属于目标程序。普通 JSON、`--explain` 和计时记录均不含追踪信息。

## 限制工作进程

将以下内容保存为 `app.json`，然后执行 `devq plugins --json` 和 `devq why -- check-app verify`。

```json
{
  "version": 4,
  "name": "app",
  "rules": [{
    "when": {"command": "check-app", "args_prefix": ["verify"]},
    "require": {"max_workers": 2, "worker_env": ["APP_TEST_WORKERS"], "hook": true}
  }]
}
```

命令名和参数前缀需同时匹配。多条规则取最小上限。工具需要自行读取环境变量。每个插件名称必须唯一，文件上限为 64 KiB。插件无法执行脚本或授予权限。

## 组合插件能力

`rules` 是非空决策表，每一行至少包含一个条件和一个约束。`require` 可以直接写约束对象，也可以写本文件 `templates` 中的模板名。模板名与插件名遵守同样的命名规则。模板只能包含约束，不能引用其他模板。程序也会检查未使用的模板。多条规则同时命中时会合并约束。

运行 `devq plugins capabilities --json`，查看当前程序支持的字段、类型和提供者。已安装的文件损坏时也可以查看。下面的规则同时申请端口锁、已有配额池的一个名额，以及工作进程和内存预算。

```json
{
  "version": 4,
  "name": "integration",
  "templates": {
    "browser-check": {
      "locks": [{"key": "tcp:4800", "access": "exclusive"}],
      "quotas": [{"pool": "browser", "purpose": "suite", "count": 1}],
      "budget": {"min": 1, "max": 2, "mib": 512}
    }
  },
  "rules": [
    {
      "when": {"command": "check-app", "arg_before_separator": "--browser"},
      "require": "browser-check"
    },
    {"when": {"command": "browser-smoke"}, "require": "browser-check"}
  ]
}
```

已有 `browser` 配额池时，运行 `devq why --json --rules -- check-app verify --browser` 预览结果。`arg_before_separator` 只查找工具参数中第一个独立的 `--` 之前的完整参数，所以 `check-app verify -- --browser` 不命中。端口锁协调参加排队的任务，程序不会占用实际端口。

同一把锁的独占请求优先于共享请求。同一池、同一用途的配额取最大值，不同用途相加。工作进程范围取交集，内存预留取最大值，单位为 MiB。单独加锁仍保留原有的自动预算。目录检查逐条验证规则，生成计划时再核对池容量、命中规则和命令行参数之间的冲突。直通 Git 的命令会跳过计划生成，受管的 Git 钩子会单独提交检查。

## 扩展发行包

受信任的 Rust [插件](../src/foreground/plan.rs)可以通过 `capabilities()` 返回静态能力列表。[负责编译条件的函数](../src/plugins/capabilities.rs)用 `Capability::condition` 注册，根据程序名和参数判断是否匹配。钩子和调度器共用这项判断。`Capability::effect` 把字段转换为一个或多个 `Effect` 声明。不同插件的字段可以组合，重名或未知的字段会被拒绝。改变行为时同步更新插件修订号。

例如，以下注册项让一个字段同时限制工作进程数量并向子进程写入环境变量。

```rust
Capability::effect("suite_workers", |raw| {
    let limit = serde_json::from_str(raw.get())?;
    Ok(vec![Effect::MaxWorkers(limit), Effect::WorkerEnv("SUITE_WORKERS".into())])
})
```

把插件加入传给 `devq::run` 的列表。自定义发行包可以在启动时读取只读策略包，通过 `Plugin::documents()` 提供 JSON 文档，用 `revision()` 绑定策略包摘要。初始化或切换队列配置时会校验整组声明。队列排空后可切换到新版本。修改规则和模板无需编译，增加原生能力需要重新构建。Rust 插件与宿主同权，资源仍由调度器统一分配和释放。

## 浏览器锁 {#browser-locks}

只在各工作区有独立端口、浏览器配置和输出目录时使用 `isolated_ports`。查看[端口示例](../examples/plugins/ports.json)和[完整匹配规则](/plugins.md#browser-locks)。
