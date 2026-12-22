# Agent 屏幕清单、版本匹配与热重载

## 目标

Agent 状态规则不再写死在 Rust 代码里。规则是版本化 TOML 数据，保存后约 1 秒内热重载，不需要重启 CobDeck。

同一 Agent 可以同时存在多份 manifest：

- 不写客户端版本条件：通用规则；
- 写精确客户端版本：只用于这些版本；
- 写 semver 范围：只用于范围内的客户端；
- 版本不匹配时，不套用该版本专用规则；
- 有通用规则时降级到通用规则，并显示警告；
- 没有通用规则时进入 `unknown / 未适配`，不能伪装成 `idle`。

## 相关“版本”概念

不要混用：

| 字段 | 含义 |
| --- | --- |
| `schema_version` | manifest 文件格式版本 |
| `min_engine_version` | CobDeck 检测引擎最低版本 |
| `version` | 这份规则自身的 revision |
| `agent_versions` / `applies_to` | 适用的 Agent 客户端版本 |

## 文件位置

默认位置与 `settings.json` 同级：

```text
<CobDeck state dir>/agent-detection/
```

同一 Agent 有多版本规则时，推荐按目录组织：

```text
agent-detection/
  claude/
    2.1.toml
    2.2.toml
    generic.toml
```

也可以使用扁平文件名：

```text
agent-detection/claude-2.1.toml
agent-detection/claude-2.2.toml
agent-detection/claude-generic.toml
```

文件名只用于管理；实际归属由 `id`、`manifest_id` 和 `aliases` 决定。扫描支持子目录。

自动化环境可以覆盖整个目录：

```text
COBDECK_AGENT_DETECTION_DIR=D:\cobdeck-agent-manifests
```

## 通用 Manifest

不写 `agent_versions` 或 `applies_to` 时，规则适用于所有客户端版本：

```toml
schema_version = 1
id = "codex"
manifest_id = "codex-generic"
version = 2026112201
min_engine_version = 1

[[rules]]
id = "workspace_trust"
state = "blocked"
priority = 950
region = "top(20)"
visible_blocker = true
regex = ['(?is)do\s+you\s+trust\s+the\s+contents\s+of\s+this\s+directory\?']
```

为保持旧文件兼容，旧格式不写 `manifest_id` 时会默认使用 Agent `id`。例如旧 `codex.toml` 的 manifest id 是 `codex`。

## 精确版本 Manifest

```toml
schema_version = 1
id = "claude"
manifest_id = "claude-2.1.316"
version = 2026112202
min_engine_version = 1
agent_versions = ["2.1.316", "2.1.317"]
aliases = ["claude-code"]
```

`agent_versions` 中的值必须是完整 semver，例如 `2.1.316`。精确列表优先级最高。

## 版本范围 Manifest

```toml
schema_version = 1
id = "claude"
manifest_id = "claude-2.2"
version = 2026112203
min_engine_version = 1
applies_to = ">=2.2.0,<3.0.0"
```

`applies_to` 使用 Rust `semver::VersionReq` 语法。

版本专用 manifest 必须提供唯一 `manifest_id`，且不能与 Agent `id` 相同。多个版本文件可以共享同一个 `id`。

## 选择顺序

1. 找出所有适用于当前 Agent 的候选 manifest；
2. 精确版本列表匹配优先；
3. 其次 semver 范围匹配；
4. 其次无版本条件的通用 manifest；
5. 同一层使用较大的 `selection_priority`；
6. 再使用较大的规则 `version` revision；
7. 仍完全相同时判定为冲突，不随机选择一个。

重要边界：

- 客户端版本已知但没有任何专用规则时，只允许通用规则；
- 客户端版本未知时，只允许通用规则；
- 没有通用规则且没有匹配的版本规则时，状态是 `unknown`；
- 不会因为版本不匹配就默认使用“最新 manifest”；
- OSC 7501 等结构化权威上报仍可覆盖 `unknown`。

## 客户端版本来源

CobDeck 尽力从实际运行对象获取版本：

- 本地 Agent：对运行中命令执行 `--version`，从输出中提取 semver；
- 结果按 Agent id、pid 和命令缓存，进程重启后会重新探测；
- SSH Agent：通过远端 `sh -c '<binary> --version'` 探测；
- 探测失败、无 `--version`、超时或输出中没有 semver 时视为版本未知；
- 版本未知不影响进程归属，只限制版本专用规则的使用。

## 热重载

1. 每秒最多递归扫描一次 override 目录；
2. 文件内容没有变化时不重新解析；
3. 变化文件会完整校验、编译正则，再替换内存候选集；
4. 新文件可新增版本候选，删除文件会移除对应候选；
5. 相同 `manifest_id` 的后加载 override 覆盖内置或先前候选；
6. 规则变化会强制重新评估当前屏幕，即使终端没有重绘；
7. 非法文件被忽略并回退到仍有效的通用或内置规则。

## Schema 与匹配

`state`：

- `working`
- `blocked`
- `idle`
- `skip`：保持上一个状态，用于已知 overlay/viewer

`region`：

- `whole`
- `title`
- `bottom(n)`
- `top(n)`
- `after_last_rule`
- `prompt_box_body`：输入框上下两条水平分隔线之间的内容（与 Herdr 同名区域语义一致），用于识别空闲输入框，避免对话框中的 `❯` 选项行被误判为 idle

匹配条件：

- `contains`：大小写不敏感，全部命中；
- `regex`：全部命中；
- `line_regex`：每个模式至少命中一行；
- `all`、`any`、`not`：组合门。

`visible_idle`、`visible_blocker`、`visible_working` 表示规则来自当前可见的真实 UI 证据。`skip` 规则不能声明这些字段。

## 安全边界

- 单个 manifest 最大 256 KiB；
- 最多 128 条规则、512 个条件节点；
- 扫描子目录深度最多 8；
- 条件嵌套深度最多 16；
- 每个匹配串最多 4096 字符；
- 非法语义版本、非法正则、未知字段、重复规则 id 和过高 `min_engine_version` 会被拒绝；
- 规则文件不能执行代码，也不会改变终端字节流。

## 诊断

**Explain agent state** 显示：

- 探测到的客户端版本；
- 选中的 manifest id、来源、revision；
- 匹配类型：`exact_version`、`version_range` 或 `generic`；
- 版本不匹配时的通用规则警告；
- 没有适用规则时的 `no_applicable_manifest` 原因；
- 命中的屏幕规则和 `visible_*` 证据；
- 非法 override 的 fallback 警告。

## 兼容与回滚

- 旧 manifest 不写 `manifest_id` 和版本条件时继续加载；
- 版本条件是可选的，不是硬性字段；
- 删除版本专用文件即可回滚到通用或内置规则；
- 不匹配的版本规则不会在第一次加载时造成持久化迁移；
- 后续远端规则目录应复用同一选择器和版本条件，不另建分叉规则格式。
