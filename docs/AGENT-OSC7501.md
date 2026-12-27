# OSC 7501：对齐 Program Status Protocol rev 0.4

2026-12-27 核对结果见 [Server 计划 §65](COBDECK-SERVER-PLAN.md#65-m4-与-v1v4-验收2026-12-27)。[记录解析](../crates/cob-agent/src/program_status.rs)、[状态归属与已读](../crates/cob-agent/src/status.rs) 和 [PTY 查询应答](../crates/cob-session/src/actor.rs) 已接入。真实 Claude Code 有上报，Codex 本次只观察到进程归属。P2 采样频率保持现状。

以下为 2026-11-25 形成的设计和当时的实现对比。

本文来自一次与 ELYTerminal（<https://github.com/ELY-Open-Source/ELYTerminal>，同机也可参考 `elyterminal` 仓库）的 Agent 状态方案对比。结论先行：

- ELYTerminal 用的是 **OSC 7501 Program Status Protocol revision 0.4 规范原文**，事件驱动、按记录 id 分层、含 blocked 类型/进度/clear/query。
- CobDeck 目前把 OSC 7501 解析成 **JSON 方言**（`{"state":"working","task":"..."}`），与规范不兼容；真实生态里的 Claude Code 2.1.295+、Codex 0.163+、OpenCode 2 发的是 `state=working:id=...:kind=...:progress=...:app=...:title=<base64>:msg=<base64>`。我们现在读不懂，状态实际只靠进程归属 + 屏幕清单。
- 目标不是照搬 ELYTerminal，而是**保留 CobDeck 的覆盖与防伪造，换掉 7501 的协议层**：规范 7501 作为权威状态源，进程树继续做身份/版本/防伪造，屏幕清单只留给不报 7501 的 Agent（Gemini/Cursor/Amp）和可见审批 UI。

## 1. 设计时的现状（代码锚点）

| 位置 | 现在做什么 |
| --- | --- |
| `crates/cob-agent/src/status.rs` `parse_osc` | `7501` 分支用 `serde_json` 解析；失败则把整段当 task 文本，`state: None` |
| `crates/cob-agent/src/status.rs` `map_state` | `done` 被映射成 `Idle`；没有 `kind`、`progress`、`id`、`app`、`title`、`msg` |
| `crates/cob-agent/src/status.rs` `StatusTracker::feed` | 返回 `MetaChange`，不返回需要写回 PTY 的应答 |
| `crates/cob-session/src/actor.rs`（`terminal.feed(bytes)` 之后） | `tracker.feed(bytes, now)`；没有任何 7501 查询应答 |
| `apps/desktop/src/bin/cobdeck-demo.rs` | 演示程序按 JSON 方言发 7501（实现后仍要兼容） |
| `docs/AGENT-STATUS.md` | "OSC 7501 8 秒内有效，作为权威状态" 只对 JSON 成立 |

现有状态机保留：`SessionStatus { Starting, Unknown, Working, Thinking, Waiting, Blocked, Idle, Exited, Error }`、8 秒集成 TTL、可见 blocker 覆盖、清单选择、`finished_unread` 锁存、`Explain agent state`。

## 2. 规范要点（rev 0.4）

来源见文末。实现时以规范原文为准，以下是实现需要的摘要：

- 形式：`OSC 7501 ; key=value:key=value... ST`（或 BEL 结尾）。
- 值只允许 `[A-Za-z0-9_.,+/=-]`；`title`/`msg` 是 **base64** 的 UTF-8，单行、无控制字符。
- 键：`state`（必填）、`id`、`kind`、`progress`、`app`、`title`、`msg`。
- `state`：`idle` / `working` / `done` / `blocked` / `error` / `clear`（`clear` 表示删除记录）。
- `kind` 只在 `blocked` 下有效：`permission` / `question` / `auth`。
- `progress` 只在 `working` / `blocked` 下有效：0–100。
- `id` 用 `/` 分层（子任务/subagent），每段非空；`clear` 无 id 表示清空全部，有 id 表示删掉它及它下面的记录。
- `OSC 7501 ; ?` 是能力查询；终端应回答自己支持的 states 和 kinds。ELYTerminal 的回答：
  `states=idle,working,done,blocked,error:kinds=permission,question,auth`。
- 生命周期：新的 shell prompt（OSC 133 `A`）丢弃 working/blocked/idle 记录，保留 done/error；done/error 持续到"被看见"；进程退出/全 reset 清除。
- 上限（实现按规范）：整个序列 4096 字节、key 16、app 32、id 128 字节/8 层/每段 32、title 解码后 192、msg 解码后 2048、每终端记录 256 条。

> 公开资料称 Claude Code 2.1.295+、Codex 0.163+、OpenCode 2 已发这个格式；Gemini CLI 尚未。本机 Claude Code 2.1.316 的原始字节**还需要实测**（见 §7）。

## 3. 与 ELYTerminal 的差异（为什么改）

| 维度 | ELYTerminal | CobDeck 现在 |
| --- | --- | --- |
| 协议 | rev 0.4 规范、查询应答、记录树 | JSON 方言，等价于忽略真实上报 |
| 粒度 | 每 id 一条记录，blocked 类型、进度、app/title/msg | 每 pane 一个状态，只有 task 文本 |
| 来源 | 只信程序自报（+ herdr 专用通道） | 进程树 + 屏幕清单 + 启发式 |
| 覆盖 | 不发 7501 的 Agent 是盲区；无 SSH | 6 个 Agent、SSH、版本化清单、诊断 |
| 成本 | OSC 扫描 + herdr 500ms 探测 | 750ms 进程、100ms 读屏、2s SSH 探测 |
| 防伪造 | 任何程序都能 echo 出状态 | 没有真实 Agent 进程就没有徽标 |

取舍：**协议层、状态粒度、空闲成本是 ELYTerminal 更好；覆盖率、身份归属、远端与防伪造是 CobDeck 更好。** 所以不选边，目标是"CobDeck 的归属/覆盖外壳 + ELYTerminal 的 7501 协议内核"。只有协议层照搬，归属与清单体系保留。

## 4. 目标架构

```text
Terminal（actor，唯一 VT）
  ├─ OSC 7501 rev0.4 ──► ProgramStatus 解析器（cob-agent，纯逻辑）
  │                         ├─ Report(id, Record) / Clear(id) / Query
  │                         ├─ Records（按 id、上限 256、生命周期）
  │                         └─ Query ──► actor 写回应答
  ├─ OSC 9;4 ──────────► root record 兜底（收到 7501 后停用）
  ├─ OSC 133 ──────────► prompt/command/exit（已有）
  └─ 进程归属 ─────────► agent 身份 / 版本 / 防伪造门槛
                           ▼
                    StatusTracker::evaluate
                    1. 已归属 Agent 的 live 7501 记录（权威）
                    2. 可见审批 UI（screen blocker）覆盖非 blocked
                    3. 适用屏幕清单
                    4. 通用启发式
```

关键决定：

- **7501 只对"已归属的 Agent"生效**（进程树/SSH 探测确认过）。没有 Agent 进程时仍可记录，但不产生徽标、通知或 finished 锁存，避免终端输出伪造 Agent。
- **保留 JSON 方言作为兼容分支**：先尝试规范解析，失败再尝试 JSON（或按首字符 `{` 分流）；`cobdeck-demo` 不坏。
- **进程与清单都不删**：7501 负责"程序愿意说的真话"，清单负责不发 7501 的 Agent 和可见审批 UI；进程负责"这真的是一个 Agent"。

## 5. 实施阶段

### P0 — 解析器与记录存储（纯逻辑，不动 UI）

1. 新文件 `crates/cob-agent/src/program_status.rs`：
   - `pub enum Status { Report(String, Record), Clear(Option<String>), Query }`
   - `pub struct Record { state: ProgramState, kind: Option<Kind>, progress: Option<u8>, app, title, msg }`
   - `pub enum ProgramState { Idle, Working, Done, Blocked, Error }`。
   - `pub fn read(body: &[u8], length: usize) -> Option<Status>`：完整校验，任何超限/坏 base64/非 UTF-8/控制字符/未知 state 整条丢弃并 `log::warn`。
   - `pub const REPLY: &str = "...states=...:kinds=..."`。
   - 记录存储 `Records`：按 id 保存，`report/clear/prompt/seen/reset`，上限 256（淘汰最久未更新），`shown()` 按 `blocked > error > working > done > idle`、同状态取最后更新；`app(id)` 向上继承。
   - 参考实现对照 ELYTerminal（<https://github.com/ELY-Open-Source/ELYTerminal>）的 `src/term/status.rs`（MIT，测试在它的 `status/tests`；若同机有 `elyterminal` 仓库也可直接对照）。
2. `crates/cob-agent/Cargo.toml` 加 `base64 = "0.22"`（已在 `Cargo.lock`，不引入新版本）。
3. `status.rs`：
   - `OscEvent` 增加 `ProgramStatus(program_status::Status)`；
   - `parse_osc` 的 `7501` 分支改为：规范解析成功走新分支，否则回退现有 JSON 解析；
   - `StatusTracker` 持有 `Records`；`feed` 消费记录；新增 `pub fn reply(&mut self) -> Option<Vec<u8>>`（或让 `feed` 返回应答）供 actor 写回；
   - P0 **不碰 `SessionMeta` 和 UI**：记录先留在 `StatusTracker` 内，用纯逻辑测试驱动；暴露给 UI 留到 P2。
4. 查询应答：`crates/cob-session/src/actor.rs` 在 feed 后若有应答，经现有有序写路径写回 PTY（注意与同批输出中随后到达的 DA1 的顺序，参考 ELYTerminal 的做法：查询应答先于 parser 对后到来序列的应答）。
5. 单元测试（`program_status.rs` + `status.rs`）：
   - 规范示例逐条：state/kind/progress/app/title(msg base64)/id 层级；
   - 非法：超 4096、坏 base64、控制字符、未知 state、kind 与 state 不配、progress 越界、id 超限；
   - clear 级联、无 id 全清、prompt 保留 done/error、seen、reset、256 淘汰、shown 优先级；
   - 双格式：JSON demo 仍然被识别。

### P1 — 生命周期、优先级与 OSC 9;4

1. 生命周期按规范：working/blocked 在 prompt/进程退出时结束；done/error 持续到 seen；`ESC c`/全 reset 全清。**不要**继续用 8 秒 TTL 去砍规范报告；8 秒 TTL 只保留给旧 JSON 方言。
2. `evaluate` 优先级改为：已归属 Agent 的 live 规范记录 > 可见 blocker 覆盖 > 清单 > 启发式。**可见审批 UI 仍可覆盖非 blocked 的规范报告**（清单的 `visible_blocker`）。
3. OSC 9;4 作为 root 记录兜底（set/pause → working+progress；indeterminate → working；error → error；remove → 清除），直到出现规范 7501 报告，`ESC c` 后恢复可用。
4. `done` 与现有 `finished_unread` 对齐：收到 `done` 视为完成未读；`MarkSeen` 清除；不要简单映射成 `Idle`。
5. 诊断：`AgentDiagnostics` 增补 `program_status_state/age`（或记录源），Explain 里能看出是规范上报还是清单。

### P2 — UI 与成本

1. UI（可选，单独确认再动）：hover/Explain 列出记录（id、state、kind、progress、app/title/msg，最多 10 条 + "N more"），会话行仍只有一个主状态点；是否换 3×3 orb 另行决定。
2. 成本：当某 pane 有 **live 规范 7501 报告**且 Agent 版本已知支持时，跳过/降低该 pane 的 100ms 屏幕采样（保留可见 blocker 能力可先只降频）；测量前后 `COBDECK_FRAME_BUDGET` 与 CPU。
3. 文档：更新 `docs/AGENT-STATUS.md` 的判定顺序与缺口、`docs/AGENT-MANIFESTS.md` 的"7501 仍可覆盖 unknown"表述、`CLAUDE.md` 的 Agent status 段。

## 6. 测试与验收清单

- `cargo test -p cob-agent`：全部解析/记录/生命周期用例通过；旧 JSON 用例不回归。
- `cargo test -p cob-session`：真实 PTY 中合成一个规范 7501 生产者，`SessionMeta` 状态按优先级更新；查询应答在原字节流中排在被查询之后、DA1 之前（与 ELYTerminal 相同）。
- `cargo test -p cobdeck`：Explain/UI 不回归（若 P2 改动 UI）。
- 手工/自动验证：用本机 Claude Code 2.1.316 开一个会话，日志打印原始 `OSC 7501` body；确认是规范格式、我们收到并显示 blocked/working/done；Codex/OpenCode 同理（若已安装）。
- 防伪造：`printf '\033]7501;state=working\033\\'` 在没有 Agent 进程的 pane 里不得产生 Agent 徽标/通知。
- 性能：有 Agent 工作时 P95 帧预算不升；屏幕采样降频后 CPU 不升。

## 7. 待验证与开放问题

1. **真实 Claude Code 是否发规范 7501**：公开资料称 2.1.295+ 已发；本机 2.1.316 需抓原始字节确认。若它先发 `OSC 7501;?` 等应答再上报，那么"不回答查询"本身就足以让我们收不到——查询应答必须优先做。
2. **规范的生命周期 vs CobDeck 的 8 秒 TTL**：规范的 working/blocked 不设 TTL；若 Agent 崩溃没有清记录，需要进程退出兜底（已有）。
3. **done/error 与 `finished_unread`**：是让 `done` 直接驱动锁存，还是保留现有"从 Working 回到 Idle"的定义，需要产品确认。
4. **UI 粒度**：只把记录放进 Explain，还是同时在会话行 hover 展示（ELYTerminal 的做法），另行决定。
5. **安全边界**：规范报告是否允许在没有进程归属时进入"记录但不可见"的状态，用于诊断？建议是。

## 8. 参考

- 规范/实现说明：
  - [Contour — Program status (OSC 7501)](https://github.com/contour-terminal/contour/blob/787eeed6db4ce7a3e3d013dcc68187831208b0c0/docs/vt-extensions/program-status.md)
  - [psmux — Program status (OSC 7501)](https://github.com/psmux/psmux/blob/9f6387762e8478b96e5b65179f292925891d4dcc/docs/program-status.md)
  - [Microsoft Intelligent Terminal — OSC 7501](https://github.com/microsoft/intelligent-terminal/blob/0fe42594d656bc1419d3742fcad1d43b59115015/doc/program-status.md)
  - [osc7501-rs](https://crates.io/crates/osc7501-rs)、[osc7501-store](https://crates.io/crates/osc7501-store)
- ELYTerminal 参考实现（MIT，<https://github.com/ELY-Open-Source/ELYTerminal>）：
  - `src/term/status.rs`（解析 + Records + 生命周期）
  - `src/term/tap.rs`（OSC 扫描、133/7501/9;4/99 分发）
  - `src/term/herdr.rs`（herdr socket 的状态来源）
  - `src/sessions.rs`（shown 优先级、hover）
  - `src/sessions/orb.rs`（80ms 步进的状态点阵）
