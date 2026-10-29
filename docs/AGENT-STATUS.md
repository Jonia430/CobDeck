# Agent 状态检测（Herdr 对齐）

更新于 2026-10-29。实现位置：`crates/cob-agent/src/detect.rs`、`crates/cob-agent/src/status.rs`、`crates/cob-session/src/actor.rs`。待办汇总见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P7。

参考实现：Herdr v0.9.5（Apache-2.0）的 `src/detect/manifest.rs`、`src/detect/mod.rs`、`src/pane/agent_detection.rs`、`src/detect/manifests/*.toml`。本项目的规则是按这些清单重写的子集，不是原样复制；语义（大小写、门结构、优先级、回退）已按源码对齐。

## 已确认的产品取舍

- **不做 token 消耗、工具调用历史**。
- **终端就是 Agent 交互区**：不做专用 composer/chat pane。
- **状态只在终端 pane 上展示**，不新增独立 Agent 状态面板。
- 文件路径拖拽的落点就是终端 pane（P7 已完成）。

## 数据流

```text
Terminal (actor 线程，唯一 VT)
  ├── OSC 7501 / OSC 133 ──┐
  ├── visible_lines() 100ms │（仅对带屏幕清单的 agent）
  └── 标题 ────────────────┤
                           ▼
                 StatusTracker（cob-agent，纯逻辑）
                           ▼
              SessionMeta → SessionEvent → UI
```

- 屏幕采样：actor 每 `SCREEN_POLL = 100ms` 读取一次可见屏幕；`tracks_screen()` 为 false 的会话（普通 shell、无清单 agent）不读屏。
- 不复制网格、不解析 ANSI 重放；`visible_lines` 只读**当前可见**的行，忽略 scrollback 视口偏移。
- 屏幕清单是 UI 语义检测，不改变终端字节流，也不影响 resize/DEC 2026 契约。

## 判定顺序

1. **集成上报（OSC 7501）**：8 秒内有效，作为权威状态。
2. **可见审批覆盖**：屏幕清单匹配到 `visible_blocker` 的 blocked UI 时，覆盖非 blocked 的集成上报；集成已经报 blocked 则保持。
3. **屏幕清单**：按优先级取最高匹配规则；同优先级先定义者胜。规则支持 `contains`（大小写不敏感、全部命中）、`regex`（全部命中）、`line_regex`（每个模式至少命中一行）、`any`/`all`/`not` 门，以及 `visible_idle`/`visible_blocker`/`visible_working`。
4. **无匹配**：带清单的已知 agent 回退 `Idle`；启动 3 秒内保持 `Starting`，避免刚启动时闪 idle。
5. **Working → 普通 idle 防抖**：没有可见 idle chrome 时，需要 3 次观察（上限 700ms）才发布 Idle；显式 prompt 或 blocker 立即发布。
6. **无清单 agent / 普通 shell**：沿用输出节奏 + 等待关键词的启发式。

状态映射：Herdr 的 `working/blocked/idle/unknown` → CobDeck 的 `Working/Blocked/Idle`；`skip_state_update` 规则（transcript viewer、model picker）不改变当前状态。CobDeck 额外的 `Waiting/Thinking` 仍可由 OSC 7501 或通用启发式产生。

## 覆盖矩阵

| Agent | 清单 | working | blocked | idle | 备注 |
| --- | --- | --- | --- | --- | --- |
| Claude Code | ✅ | ✅ | ✅ | ✅ | 含 MCP elicitation、dynamic workflow、/btw overlay |
| Codex | ✅ | ✅ | ✅ | ✅ | 含 trust directory、startup update、弱 blocker |
| Gemini | ✅ | ✅ | ✅ | 回退 | 规则来自 Herdr v0.9.5 |
| OpenCode | ✅ | ✅ | ✅ | 回退 | 含进度条 working |
| Cursor Agent | ✅ | ✅ | ✅ | 回退 | 含 write/command approval、spinner |
| Amp | ✅ | ✅ | ✅ | ✅ | 标题规则 + approval footer |
| aider / crush / goose 等 | ❌ | 启发式 | 启发式 | 启发式 | 后续补清单 |

## 已知缺口（按优先级）

1. **前台进程识别**：Herdr 用前台进程组识别 agent（`identify_agent_in_job`，处理 `node`/`bun`/python 包装器、`argv0`）。CobDeck 目前只在用户输入启动命令时识别；恢复会话、脚本包装、改名的启动方式会缺少归属。**这是下一步的主任务。**
2. **真实 UI 验证**：规则从 Herdr 清单重写，尚未在 CobDeck 里逐个跑真实 Claude Code / Codex / Gemini / OpenCode / Cursor / Amp 并核对误报。需要采集真实屏幕（含审批框、transcript viewer、窄窗口换行）后调整。
3. **诊断入口**：没有 Herdr `agent explain` 等价物；匹配到哪条规则、visible 标志、是否回退都不可见。建议在 `SessionMeta` 增加只读诊断字段或命令面板入口。
4. **缺失区域**：`osc_progress`（OSC 9;4）、`prompt_box_body`、`after_last_prompt_marker` / `before_current_prompt_marker`、`last_non_empty_above_prompt_box` 未实现；相关规则目前用 `whole_recent` / `bottom_non_empty_lines` 近似。
5. **清单加载**：规则内置在 Rust 中，没有 Herdr 的本地覆盖 / 远程清单更新 / `min_engine_version` 校验。需要时再实现 TOML 加载。
6. **SSH 远端进程识别**：Herdr 是本地多路复用器；CobDeck 的 Agent 在远端 Linux 上，进程探测需要通过 SSH 控制通道查询远端 TTY/进程组，成本更高。

## 下一步计划

### P1 本地 ConPTY 前台进程识别

- 从 `portable-pty` 取得 shell 子进程 PID；参考 Herdr `src/platform/windows.rs` 的 foreground job/process 实现，枚举前台进程组。
- 把进程名 + argv 归一化成 `AgentRef`：直接匹配、`node`/`bun`/python 包装脚本、`argv0`；与现有 `recognize_command` 形成“进程优先、命令兜底”。
- 验收：`claude`、`codex`、`npm exec claude`、`node .../agent.js` 在 `AgentRef` 上得到同一 id；普通 shell 不误判。
- 纯逻辑（进程名归一化）放 `cob-agent`，平台枚举放 `cob-session`/平台层，保持现有分层。

### P2 SSH 远端归属

- 方案 A：通过 `SshControl::exec` 查询远端 `ps -o pid,tpgid,args`，按 TTY/进程组匹配；需要考虑 `ps` 不可用（BusyBox）和权限。
- 方案 B：远端没有可靠进程信息时，用屏幕标题/特征做归属回退（例如 Claude 的 `✳` / 旋转标题）。
- 先做本地 P1，再决定 A/B；README 明确远端限制。

### P3 诊断与真实 UI 验证

- 在 `SessionMeta` 增加 `screen_rule: Option<String>`、`visible_*`、`fallback_reason`（只读、不持久化），或在命令面板加 “Explain agent state”。
- 用真实 agent 逐条核对规则；优先验证审批框、transcript viewer、窄窗口换行、`/btw` 等边界。
- 把误报/漏报固化为合成屏幕测试（`detect.rs` 已有测试模式）。

### P4 清单扩展

- 继续移植 Herdr 的 Gemini/OpenCode/Cursor/Amp 之外的清单前，先验证真实 UI；为 aider/crush/goose 采集屏幕后新增规则。
- 实现缺失区域（`prompt_box_body`、prompt marker、`osc_progress`），减少近似区域带来的误判。
- 需要用户自定义/远程更新时，再做 TOML 清单加载；优先级低于 P1–P3。

## 非目标

- 不采集 token、工具调用明细、Agent 对话历史。
- 不新增独立 Agent 输入 pane/聊天面板。
- 不在服务端再维护第二份 VT；状态检测只读本地 `Terminal` 的可见行。
