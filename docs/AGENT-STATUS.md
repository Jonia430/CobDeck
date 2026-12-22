# Agent 状态监控协议

- 协议版本：`1.0`
- 文档状态：当前实现契约；与 Herdr 状态语义对齐
- 实现快照：2026-11-25
- 代码入口：`crates/cob-agent/src/status.rs`、`crates/cob-agent/src/detect.rs`、`crates/cob-agent/src/process.rs`、`crates/cob-session/src/process.rs`、`crates/cob-session/src/actor.rs`
- 相关规范：[Agent 屏幕清单](AGENT-MANIFESTS.md)、[OSC 7501 rev 0.4 实施计划](AGENT-OSC7501.md)

本文定义 CobDeck 如何识别 Agent、合并多路状态证据、发布单一会话状态，以及如何解释和验证该状态。文中“必须”“不得”“应”“可”是规范用语；标注为“计划”的内容不是当前已实现能力。

## 1. 范围

协议覆盖：

- 本地 pane 与 SSH pane 中的 Agent 身份归属；
- 进程、终端控制序列、可见屏幕和版本化清单元数据的合并；
- `Starting / Unknown / Working / Thinking / Waiting / Blocked / Idle / Exited / Error` 状态生命周期；
- 状态证据的新鲜度、失败退化、诊断和验收条件。

协议不覆盖：

- token 消耗、工具调用明细或 Agent 对话历史；
- 独立 composer/chat pane，或第二份 VT；
- 仅凭用户输入的命令判断 Agent；
- 在持久化存储中保留临时状态证据。

规范化后的核心目标：

| 目标 | 约束 |
| --- | --- |
| 身份可信 | 只有真实 Agent 进程能产生 Agent 徽标，用户输入不能伪造归属 |
| 判定确定 | 相同证据必须得到相同状态；来源优先级固定且可解释 |
| 退化安全 | 探测失败不得误报 Idle、泄露别的 pane 的 Agent 或清除可信的临时身份 |
| 状态及时 | 工作、阻塞、完成能够及时反映，同时抑制短暂 UI 重绘造成的状态抖动 |
| 可诊断 | 每个状态都能回答“来自哪一层、命中了什么证据、为何没有更高优先级来源” |

## 2. 术语与不变量

| 术语 | 定义 |
| --- | --- |
| Agent 身份 | `AgentRef`，由已注册 Agent 定义匹配真实进程得到 |
| Agent 归属 | 将 `AgentRef` 绑定到 pane 当前会话；当前唯一合法来源是进程探测 |
| 状态证据 | 足以影响一次状态判定的输入，例如在线上报、屏幕规则命中或输出节奏 |
| 权威来源 | 当前优先级最高的新鲜证据 |
| 新鲜 | 证据仍在自身 TTL 或生命周期内 |
| 明确无 Agent | 进程探测器读到完整快照，并确认 pane 子树中没有 Agent |
| 探测不可用 | 超时、缺依赖、快照截断或布局不受支持；不等于“没有 Agent” |
| 呈现状态 | `SessionMeta.status`，每个 pane 同时只有一个 |
| 完成未读 | `SessionMeta.finished_unread`，表示一轮工作结束后用户尚未看到结果 |

以下不变量是协议的一部分：

1. 一个 pane 最多归属一个 Agent；不能把另一个 pane 或另一个 SSH 会话的进程算到当前 pane。
2. Agent 归属只认进程。终端输入、`OSC 7501`、标题和屏幕文本都不能写入 `agent` 或 `agent_source`。
3. 结构化上报只能改变状态、任务或诊断证据，不能独自创建 Agent 徽标。
4. 每个 pane 的状态由 `StatusTracker` 统一持有；输入、生命周期和探测只更新 tracker，UI 不得自行推断状态。
5. 明确无 Agent 时必须清除归属；探测不可用时应保留已知归属，等待下一次成功探测。
6. 没有适用清单不能伪装成 `Idle`，必须是 `Unknown`；已有新鲜结构化上报时可由该上报覆盖 `Unknown`。
7. 状态证据必须记录采集原因；诊断字段不得反过来改变状态。
8. 状态协议只读终端当前可见屏幕，不复制网格、不重放 ANSI，也不改变 PTY 字节流或 resize 契约。
9. 完成未读只存在于内存；新一轮工作、Agent 变化或 pane 退出必须清除它。
10. 所有时间和 TTL 使用同一单调时钟基准，保证纯逻辑可测试。

## 3. 数据流

```text
PTY bytes
  ├─ OSC 7501 / OSC 133 / title ──┐
  ├─ output activity ─────────────┤
  └─ visible screen (按需采样) ───┤
                                  ▼
                         StatusTracker
                                  ▲
local process watcher 750ms ──────┤
  └─ shell descendants → identify_agent → set_agent
SSH exec probe 2s ────────────────┤
  └─ pane anchor → identify_agent_for_anchor_from_ps → set_agent
versioned manifest / hot reload ─┘
                                  ▼
                    SessionMeta / SessionEvent
                                  ▼
                         pane tabs and workspace UI
```

`Terminal actor` 是唯一 VT 所有者。屏幕采样只读取当前可见行；`tracks_screen()` 为 false 的普通 shell 或无清单 Agent 不执行读屏。

## 4. 数据模型

`SessionMeta` 是状态协议的对外快照：

| 字段 | 语义 |
| --- | --- |
| `agent` / `agent_source` | 进程匹配出的 Agent 与归属来源；当前只应为 `process` |
| `status` / `status_since_ms` | 当前展示状态及进入该状态的时间 |
| `task` | 可选任务摘要；不能作为身份或状态权威 |
| `last_output_ms` / `last_input_ms` | 最近输出、输入时间，用于无清单 Agent 的退化判定 |
| `finished_unread` | 工作结束后尚未被 UI 看到的完成标记 |
| `diagnostics` | 当前判定的只读证据快照，不持久化 |

`AgentDiagnostics` 用于命令面板 **Explain agent state**：

| 字段 | 语义 |
| --- | --- |
| `has_manifest` | 当前 Agent 是否选中了可执行屏幕清单 |
| `manifest` | 选中的 manifest id、来源、revision、匹配方式 |
| `manifest_issue` | 没有版本兼容清单时的原因 |
| `screen_rule` | 最近一次屏幕检测命中的规则 id |
| `visible_idle` / `visible_blocker` / `visible_working` | 命中规则是否代表当前可见的真实 UI |
| `integration` / `integration_age_ms` | 当前 TTL 内在线上报的状态与年龄；当前为 JSON 方言 |
| `reason` | 最终状态由哪一层产生 |

诊断比较不包含会持续增长的 `integration_age_ms`，避免年龄变化无意义地唤醒 UI。

## 5. 状态字典

`SessionStatus` 是会话层状态；只有 `agent != None` 时，UI 才把它作为 Agent 状态徽标展示。

| 状态 | 语义 | 典型来源 |
| --- | --- | --- |
| `Starting` | 尚无足够输出或 UI 证据；启动宽限期不超过 2.5 秒 | 会话启动、没有清单规则 |
| `Unknown` | 已归属 Agent，但没有版本兼容清单且没有更高优先级上报 | manifest 选择失败 |
| `Working` | Agent 正在生成、执行、接收输入或显示进度 | 在线上报、屏幕 working、通用节奏 |
| `Thinking` | 无清单场景中 Agent 仍活跃，但暂时没有输出 | 通用启发式 |
| `Waiting` | 检测到等待提示，但尚未达到阻塞阈值 | 等待关键词、在线上报 |
| `Blocked` | 需要用户处理，例如审批、信任目录、认证或问题 | 可见 blocker、在线上报 |
| `Idle` | Agent 已就绪，或一轮工作已经结束 | 明确 idle UI、清单回退、在线上报 |
| `Exited` | pane 正常结束或被终止 | PTY 生命周期 |
| `Error` | pane 以异常退出码结束 | PTY 生命周期 |

`Skip` 不是 `SessionStatus`，而是清单规则的内部控制值：已知 overlay/viewer 不改变当前状态。例如 transcript viewer、model picker 和 `/btw` 覆盖层。

状态色语义必须保持一致：

- 黄色表示 `Working` 或 `Thinking`，其中只有 `Working` 闪烁；软件渲染下（无 GPU 的 Windows 虚拟机）`Working` 仍闪烁，只是采样步进放慢；“减少动画”与帧预算降级仍会让它保持常亮；
- 红色表示需要处理或异常：`Waiting`、`Blocked`、`Error`；
- 绿色只表示存在尚未查看的完成结果，不表示普通的 `Idle`；
- `Starting`、`Unknown`、普通 `Idle` 和 `Exited` 使用中性色。

## 6. 判定算法

一次判定必须按以下顺序执行：

1. **终态锁定**：pane 已结束则保持 `Exited`/`Error`，后续输入不再改变状态。
2. **新鲜在线上报**：若存在当前 TTL 内的 `OSC 7501` 状态，将其作为权威状态。
3. **可见审批覆盖**：上报不是 `Blocked`，但屏幕清单命中了 `visible_blocker` 时，发布 `Blocked`，原因为 `visible_blocker`。
4. **清单不可用**：已归属 Agent、但没有适用清单且没有新鲜上报时，发布 `Unknown`，不得回退为 `Idle`。
5. **启动宽限**：会话尚无输出且启动不足 2.5 秒时，发布 `Starting`。
6. **屏幕清单**：将 `Working / Blocked / Idle` 直接映射；`Skip` 保持上一个状态。
7. **空闲防抖**：`Working →` 无显式 idle chrome 的普通空闲时，需要连续 3 次观察或最多 700ms；显式 prompt/blocker 可立即发布。
8. **无清单回退**：已归属且适用清单没有规则命中时，启动 3 秒后回退 `Idle`，原因为 `idle_fallback`。
9. **通用启发式**：无清单 Agent 或普通 shell 使用输出节奏和等待关键词；该启发式永远不能创建 Agent 身份。

等价伪代码：

```text
if ended:
    Exited / Error
else if live_integration:
    visible_blocker and integration != Blocked ? Blocked : integration
else if no_applicable_manifest:
    Unknown
else if no_output and session_age < 2500ms:
    Starting
else if has_manifest:
    map screen rule; unresolved plain idle is debounced; otherwise Idle fallback
else:
    heuristic from output, wait pattern and elapsed time
```

优先级规则：

| 优先级 | 来源 | 约束 |
| --- | --- | --- |
| P0 | pane 生命周期 | 终态不可被其他来源覆盖 |
| P1 | `OSC 7501` | 必须新鲜；只改变状态/任务，不改变 Agent 身份 |
| P2 | `visible_blocker` | 只覆盖非 blocked 的在线上报，或作为清单规则证据 |
| P3 | 版本化屏幕清单 | 必须有适用 manifest；冲突不得随机选择 |
| P4 | 清单无命中回退 | 有清单无命中才回退 `Idle` |
| P5 | 通用启发式 | 仅用于无清单场景，不能制造归属 |

## 7. 来源契约

### 7.1 Agent 归属

本地 pane：

- 每 750ms 枚举 pane shell 的后代进程；
- 匹配顺序为：可执行文件本身是已注册 Agent → `node`/`bun`/`python` 脚本宿主的包路径或脚本名 → `sh -c`/`cmd /c`/`powershell -Command` 包装命令；
- 最接近当前运行实体的最深匹配胜出；同深度取创建顺序更晚者；
- 整个进程表按 1 秒 TTL 在 pane 间共享，命令行按 2 秒 TTL 缓存；
- 新 pane 必须立即让共享快照失效，避免刚创建的 shell 被旧表判定为不存在。

SSH pane：

- `open_shell` 直接打开普通交互 shell；pane watcher 的首个 `ps` 快照异步把该 shell 的 PID + 进程启动时间 + SID/TTY 提升为 pane 私有 anchor。每条 transport 固定只有一个 shell，快照只接受该连接 `sshd` 根下的唯一交互终端分支（0.1 方式），多分支返回不可用；探针通过独立 exec channel 执行带 `lstart` 的 `ps`，在同一份快照中匹配 anchor 行后只枚举该 PID 的子树；
- 解析进程表后复用本地 Agent 匹配规则；PID 必须仍存在、同一行的启动时间与 SID/TTY 必须一致且进程仍是 shell，否则返回 `Unavailable`；
- 返回 `Snapshot(Some)`、`Snapshot(None)` 或 `Unavailable`；
- `Snapshot(None)` 明确清除归属；`Unavailable` 保留已有归属，并等待下一次成功探测；
- 共享连接上不得回退到 sshd 兄弟启发式，也不得把其他 pane 或 SSH 会话的 Agent 串到当前 pane。

平台边界：

- Windows 使用 Toolhelp 与完整命令行探测；
- Linux 读取 `/proc/<pid>/stat` 和 `cmdline`；
- macOS 当前不枚举本地进程，本地 pane 无 Agent 归属；SSH pane 不受影响。

### 7.2 `OSC 7501` 在线上报

当前实现只支持 CobDeck JSON 方言：

```text
OSC 7501 ; {"state":"working","task":"..."} ST
OSC 7501 ; {"status":"blocked","label":"..."} BEL
```

当前字段和映射：

| 输入 | 行为 |
| --- | --- |
| `state` 或 `status` | 接受 `working/running/busy`、`thinking`、`waiting`、`blocked`、`idle/done`、`unknown`、`error` |
| `task` 或 `label` | 更新可选任务摘要 |
| 非 JSON 文本 | 仅作为任务文本，不改变状态 |
| 超过 8 秒 | 证据过期，退回清单或启发式 |

`OSC 133` 作为 shell 生命周期提示使用：`A` 清除等待提示，`C` 标记命令开始，`D` 标记命令结束。它随后仍要经过统一判定，不是最终权威状态。

兼容性声明：

- 当前实现**不符合** Program Status Protocol revision 0.4；
- rev 0.4 的 `key=value`、记录树、`clear/query`、blocked 类型、progress、OSC 9;4 兜底和查询应答尚未实现；
- 真实生态的规范格式上报当前收不到，实际状态由进程归属、屏幕清单和启发式承担；
- 规范化实施必须保留 JSON 方言兼容，避免 `cobdeck-demo` 和已有集成回归；
- 目标、阶段和测试见 [AGENT-OSC7501.md](AGENT-OSC7501.md)。

### 7.3 版本化屏幕清单

清单规则是数据而不是代码，支持通用、精确版本和 semver 范围三种适用条件。

选择顺序：

1. 精确 `agent_versions`；
2. `applies_to` 版本范围；
3. 无版本条件的通用清单；
4. 同层按 `selection_priority`，再按规则 revision；
5. 完全相同的候选视为冲突，不得随机选择。

状态映射：

| 清单状态 | 发布状态 |
| --- | --- |
| `working` | `Working` |
| `blocked` | `Blocked` |
| `idle` | `Idle` |
| `skip` | 保持当前状态 |

无匹配规则时：

- 有适用清单：回退 `Idle`；
- 没有适用清单：`Unknown`；
- 客户端版本未知：只能使用通用清单；
- 版本专用清单不匹配：不得套用“最新版本”或猜测结果。

`visible_idle`、`visible_blocker`、`visible_working` 必须只来自当前屏幕证据；`skip` 规则不得声明这些字段。

### 7.4 通用启发式

无清单场景使用以下保守规则：

- 最近 2.2 秒内有输出：`Working`；
- 5 分钟内出现等待关键词：45 秒内 `Waiting`，之后 `Blocked`；
- 近 45 秒内无输出：`Thinking`；
- 超过 45 秒无输出：`Idle`；
- 用户输入可作为活动信号，但永远不能产生 Agent 归属。

启发式只用于“没有更权威来源”的情况。若后续获得清单、在线上报或可见 blocker，必须立即重新判定。

## 8. 证据新鲜度与失败处理

| 事件 | 必须行为 |
| --- | --- |
| 本地快照明确无 Agent | 清除 Agent 归属和相关完成标记 |
| 本地快照枚举失败 | 不当作无 Agent；短暂失败继续监听，连续约 30 秒失败后停止 watcher |
| SSH `Snapshot(None)` | 清除该 pane 的 Agent |
| SSH `Unavailable` | 保留上次可信归属；不得回退到输入命令 |
| `OSC 7501` 超过 8 秒 | 丢弃该证据并重新走低优先级判定 |
| 在线上报格式非法 | 不得改变状态；应产生可观察的诊断告警（当前尚未单列告警） |
| manifest 文件非法 | 忽略该文件并回退到仍有效的通用或内置清单 |
| manifest 热重载 | 约 1 秒内生效，并强制重新评估当前可见屏幕 |
| pane 退出 | 清除屏幕证据、集成证据和完成未读；终态不再改变 |

“明确没有 Agent”和“无法探测”必须是不同结果。把二者混为同一结果会造成启动后永不归属，或短暂枚举错误后永久丢失徽标。

## 9. 状态迁移与完成未读

主要迁移：

| 事件 | 结果 |
| --- | --- |
| 新会话 | `Starting` |
| 收到输入或明确 working 证据 | `Working` |
| 清单或上报给出 blocked | `Blocked` |
| 工作后出现明确 idle | `Idle`，并可能置位 `finished_unread` |
| Agent 变化或消失 | 清除归属、完成未读和旧屏幕证据 |
| PTY 正常退出或被终止 | `Exited` |
| PTY 异常退出码 | `Error` |

`finished_unread` 的规范：

- 只有已归属 Agent 从 `Working / Thinking / Waiting / Blocked` 进入 `Idle` 时才置位；
- **该活动段必须是真实的一轮工作**：由用户输入、OSC 7501、屏幕清单或可见审批开始；Agent 启动时打印 splash 触发的通用输出启发式 `Working` 不算（否则启动后停在空闲提示符也会显示绿色）；
- `Starting → Idle` 不算完成；
- 新一轮活动、Agent 变化、pane 退出和 `MarkSeen` 清除；
- UI 在 pane 可见或访问其 workspace 时调用 `MarkSeen`；
- 不得持久化，也不得因进程 watcher 重复报告同一 Agent 而闪烁。

## 10. 诊断协议

`reason` 必须使用固定枚举：

| `reason` | 含义 |
| --- | --- |
| `starting` | 启动宽限期 |
| `integration` | 新鲜 `OSC 7501` 上报 |
| `no_applicable_manifest` | 已归属但没有适用清单 |
| `visible_blocker` | 可见审批 UI 覆盖在线上报 |
| `screen_manifest` | 屏幕清单规则命中 |
| `idle_fallback` | 有清单但无规则命中 |
| `pending_idle` | 工作到普通空闲的防抖等待 |
| `heuristic` | 无清单的输出/等待启发式 |
| `exited` | pane 已结束 |

诊断必须满足：

- `Explain agent state` 只读，不改变终端、编辑器或会话状态；
- 同一 Agent 被重复上报时，不清空仍然有效的屏幕规则和可见证据；
- Agent 变化或 pane 退出时，清除已失效的规则、可见证据和在线上报；
- 诊断只暴露解释所需证据，不公开完整规则表、token 或对话内容。

## 11. 安全与隐私

- Agent 身份与状态分离：任何程序都可以发控制序列，但只有真实进程归属才能出现 Agent 徽标。
- 用户输入只作为会话活动，不参与身份推断，防止拼写错误、命令回显或脚本输出伪造 Agent。
- 屏幕检测只读取当前可见行，不读取 scrollback，也不复制终端网格。
- 不采集 token、工具调用明细或对话历史。
- manifest 是受限数据：只做声明式匹配，不执行代码；非法、超限或重复规则被拒绝。
- 诊断和日志不得记录凭据、完整终端输出或不必要的文件内容。

## 12. 性能约束

当前实现预算：

| 项目 | 约束 |
| --- | --- |
| 本地进程轮询 | 750ms；共享快照 1s；命令行缓存 2s |
| 屏幕采样 | 100–250ms，只在 Agent 有适用清单时执行 |
| manifest 热重载检查 | 最多每秒一次 |
| SSH Agent 探测 | 桌面端通常每 2 秒一次；软渲染和长时间无 Agent 时允许退避 |
| 状态纯逻辑 | 不阻塞 actor、不影响 PTY 输出或 resize |

性能优化不得改变状态来源优先级或失败语义。降低读屏频率时，显式 blocker 的发现延迟必须纳入 UI 验收。

## 13. 覆盖矩阵

| Agent | 屏幕清单 | working | blocked | idle | 备注 |
| --- | --- | --- | --- | --- | --- |
| Claude Code | 是 | 是 | 是 | 是 | 2.1.316 已做真实 UI 采集；2.1.355 已校准 AskUserQuestion 对话框 |
| Codex | 是 | 是 | 是 | 是 | 含 trust directory、startup update |
| Gemini | 是 | 是 | 是 | 回退 | 规则来自 Herdr v0.9.5 |
| OpenCode | 是 | 是 | 是 | 回退 | 含进度条 working |
| Cursor Agent | 是 | 是 | 是 | 回退 | 含 write/command approval、spinner |
| Amp | 是 | 是 | 是 | 是 | 标题规则与 approval footer |
| Pi | 否 | 启发式 | 启发式 | 启发式 | npm 包路径可归属；待真实 UI 规则 |
| aider / crush / goose 等 | 否 | 启发式 | 启发式 | 启发式 | 继续使用通用启发式 |

Agent 屏幕清单范围冻结在 Herdr 内置的 6 个；其他 Agent 仍可由进程识别并使用通用启发式。

## 14. 当前一致性矩阵

| 能力 | 当前状态 | 说明 |
| --- | --- | --- |
| 本地进程归属 | 已实现 | Windows/Linux；macOS 本地暂不支持 |
| SSH 远端归属 | 已实现 | 区分快照与不可用，失败不误清徽标 |
| 版本化 manifest | 已实现 | 精确/范围/通用选择、热重载、无匹配 `Unknown` |
| 可见 blocker 覆盖 | 已实现 | 覆盖非 blocked 的新鲜在线上报 |
| 通用启发式 | 已实现 | 不参与 Agent 身份 |
| `finished_unread` | 已实现 | 内存锁存，pane 可见时清除 |
| JSON `OSC 7501` 方言 | 已实现 | 8 秒 TTL |
| Program Status Protocol rev 0.4 | 未实现 | 计划见 [AGENT-OSC7501.md](AGENT-OSC7501.md) |
| `OSC 7501` 查询应答 | 未实现 | 目标协议的一部分 |
| 记录树、progress、blocked kind | 未实现 | 当前只有 pane 级单状态 |
| OSC 9;4 兜底 | 未实现 | 目标协议的一部分 |
| 非法在线上报诊断 | 未实现 | 当前只保证不改变状态，不单独上报解析错误 |
| 远端策略分发与在线更新 | 计划（0.3） | 引擎与策略分层、签名更新、回滚与通道见 §16「0.3 待办」；当前仍使用本地/内置清单 |

任何改变状态枚举、来源优先级、TTL 或失败退化的修改，都必须同步更新本矩阵和验收用例。

## 15. 验收与测试

协议最低验收条件：

- 在普通 shell 输入 `claude` 不产生 Agent；真实启动 Agent 进程后产生归属，进程退出后清除。
- 同一 Agent 每次进程轮询重复上报时，不闪烁、不清空屏幕证据。
- 新鲜 `OSC 7501` 覆盖清单；可见 blocker 覆盖非 blocked 上报；上报本身不能创建 Agent。
- 上报过期或格式非法后，状态回退到下一层，而不是永久停留。
- 没有适用 manifest 时为 `Unknown`，有清单但无规则命中时才为 `Idle`。
- `Skip` 规则保持上一状态，不把 `/btw`、transcript viewer 等覆盖层钉死或提前清空。
- `Working → Idle` 的普通屏幕需要 3 次观察/最多 700ms；显式 blocker 立即发布。
- `finished_unread` 只由已归属 Agent 的**真实工作段**（用户输入或可信来源开始）结束后置位；启动 splash 的启发式 `Working` 不算，`MarkSeen` 和下一轮工作清除。
- SSH `Unavailable` 不清除归属；`Snapshot(None)` 清除归属；不得跨会话命中 Agent。
- Explain 面板能显示归属、状态、判定层、manifest、命中的屏幕规则和在线上报年龄。

必须运行的相关测试：

```text
cargo test -p cob-agent
cargo test -p cob-session
cargo test -p cobdeck
```

真实 UI 采集：

```text
COBDECK_AGENT_UI_CAPTURE=1 cargo test -p cob-session --test agent_ui_capture -- --ignored --nocapture
```

采集产物写入 `crates/cob-session/target/agent-ui/<stamp>/`，不进入版本库。

## 16. 实现映射与验证记录

| 位置 | 职责 |
| --- | --- |
| `crates/cob-agent/src/status.rs` | 状态机、OSC 解析、TTL、启发式、诊断和完成锁存 |
| `crates/cob-agent/src/detect.rs` | 屏幕规则执行、manifest 选择与匹配 |
| `crates/cob-agent/src/process.rs` | 本地/远端进程快照匹配 |
| `crates/cob-session/src/process.rs` | 本地平台枚举、共享快照和 watcher |
| `crates/cob-session/src/actor.rs` | 终端字节输入、屏幕采样、状态评估 |
| `crates/cob-ssh/src/lib.rs` | SSH exec 探测与远程进程快照 |
| `apps/desktop/src/app/ssh.rs` | SSH 探测循环与远端客户端版本探测 |
| `apps/desktop/src/app.rs` | 状态快照消费、完成标记和命令面板 |
| `apps/desktop/src/app/shell.rs` | 工作区、tab 与 session 状态指示器 |

已完成的真实验证：

- Claude Code 2.1.316（Windows 11、ConPTY）核对了 workspace trust、permission prompt、生成中、transcript viewer、`/btw`、窄屏换行和 `/exit`；
- Claude Code 2.1.355 核对了 AskUserQuestion 单选、多选与“Type something else”自由输入对话框：均命中 `blocked_form`，不置位完成未读；
- 真实 SSH 主机（Alibaba Cloud Linux 8、OpenSSH、procps-ng）验证了 `Snapshot(None)` 和直接 Agent 归属；
- 合成快照覆盖 fish、BusyBox、容器内 `sshd -D`、PID 命名空间边界和跨会话隔离。

尚未完成：

- Codex、Gemini、OpenCode、Cursor、Amp 的真实 UI 采集；
- 真实 BusyBox、容器主机和 fish 登录环境的运行验证；
- Program Status Protocol rev 0.4、查询应答、记录树、progress 和 OSC 9;4；
- 远端 manifest 分发、稳定/预览通道和远端规则回滚（见下方 0.3 待办）；
- macOS 本地进程枚举。

### 0.3 待办：检测引擎与策略分层（策略可在线更新）

目标：Agent 状态策略与客户端版本解耦——常见屏幕/文案/安装形态变化只需在线更新策略，不必重新发版。参考 Herdr 的“内置 manifest + 远端更新 + 本地 override”模式；CobDeck 已有版本化 TOML manifest、本地热重载与 Explain 诊断，0.3 补齐以下能力：

- [ ] **分层边界固化**：`cob-agent` 拆为纯检测引擎（稳定、版本化、无 I/O：屏幕文本提取（保留空格/跳过宽字符 spacer）、区域语义 `whole/title/top/bottom/after_last_rule/prompt_box_body`、匹配原语与资源上限、状态机/仲裁/防抖/`finished_unread`/诊断）与策略层（Agent 规则数据）。引擎变更随客户端发版，策略变更走数据更新。
- [ ] **策略包内容数据化**：每个 Agent 的屏幕规则、OSC title/progress 映射、客户端版本约束，以及进程识别目录（可执行名、别名、wrapper argv、包路径；目前部分写死在 `definition.rs`/`discover.rs`）统一进策略包。
- [ ] **远端分发与在线更新**：HTTPS manifest index + 策略包下载；Ed25519 签名校验；复用现有 schema/大小/正则校验；原子写缓存并保留上一版用于回滚；启动与周期拉取（带抖动，可关闭/固定版本/镜像）；离线回退本地缓存 → 内置清单；不上传屏幕内容或对话。
- [ ] **版本协商与通道**：`schema_version` + `min_engine_version` 协商，远端只下发当前引擎兼容策略；`stable` / `preview` 通道与灰度；诊断中显示来源（bundled / remote cache / local override）、revision、通道与更新时间。
- [ ] **兼容与回归基础设施**：真实 UI 抓屏 fixture 语料库；策略发布前用固定引擎跑校验/回归；支持快速回滚；覆盖新旧 Agent 客户端版本。
- [ ] **不变量保持**：进程是唯一 Agent 归属来源；状态仲裁优先级、防抖/TTL、安全边界与“屏幕文本只读、不重放 ANSI、不复制第二份网格”等不变量留在引擎，不允许远端策略改变；需要新采集能力或新区域语义时仍随客户端发版。

## 17. 演进规则

1. 先扩展证据，再改变优先级；新增来源必须在本文定义 TTL、失败语义和 `reason`。
2. 外部协议升级必须保持旧方言兼容，并在一致性矩阵中明确“已实现/计划/未实现”。
3. 任何误报或漏报都应先固化为合成测试，再用真实 UI 采集验证。
4. 状态诊断中新增字段必须遵循“只读、可解释、不持久化”的边界。
5. UI 仍只显示一个 pane 级主状态；多记录或进度展示只能在 Explain/悬浮证据层扩展，除非产品另行决定。
