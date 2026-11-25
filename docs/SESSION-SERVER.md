# 持久会话与 Session Server（方案记录）

> 状态：**只记录方向与设计约束，尚未实现**（2026-11-26）。
> 目标读者：后续实现 session 生命周期、远程持久化和 agent pane 的开发者。
> 一句话：用 session 成为 PTY/VT 的唯一权威，client 只负责显示与输入，从而同时支持
> detach/attach、断线恢复和稳定尺寸；不能只把原始 ANSI 从 server 转发给一个仍会动态
> resize/reflow 的 client 终端。

## 1. 结论先行

`client ↔ session ↔ server` 是可行的长期架构，也适合承载 Herdr 式的会话保存、
断线后继续运行和多客户端附着。但必须满足以下条件：

1. 一个 session 只有一个 PTY、一个 agent 进程树和一个权威终端状态机。
2. agent 的逻辑终端尺寸在一次运行期间稳定；client 窗口变化不等于 PTY resize。
3. client 的 pane 只渲染 session 提供的屏幕/语义状态，不再维护第二份会 reflow 的
   原始 ANSI 网格。
4. 重连使用权威快照加后续 sequence 增量，不把完整历史字节和实时字节并行重放。

只做到“server 端不 resize，然后把 PTY 原始字节直接转发给 CobDeck”并不能单独保证
正确：如果 client 仍按实际 pane 宽度 reflow，agent 的绝对光标、擦行、滚动区和状态栏
仍会与 client 网格错位。

## 2. 要解决的问题边界

当前 CobDeck 已经保证：

- 一个会话只有一个 `Terminal`，由 session actor 独占；
- UI 只画完整 `Frame`，不解析 ANSI，也不重放快照；
- SSH 每段 `Data`/`ExtendedData` 只进入一次 `Feed::Bytes`；
- 已到达的输出先按旧尺寸解析，再应用 coalesce 后的 resize；
- 帧可以丢，字节不能丢。

这些约束排除了 CobDeck 自身重复消费字节和“双终端快照重放”，详见
[ARCHITECTURE.md](ARCHITECTURE.md) 与 [RESIZE.md](RESIZE.md)。

但 agent 自己仍是终端客户端。Claude Code classic renderer 等 inline TUI 收到
`SIGWINCH` 后可能重放历史 transcript；CobDeck 收到的重放字节是合法的 Agent 输出，
通用终端不能按文本去重，否则会误伤正常重复输出。因此 server/session 方案的目标不是
在字节层面做去重，而是**不产生触发 agent replay 的 resize**，并避免 client 自己的
第二份 grid 把固定宽度内容解释错。

## 3. 目标架构

```text
Desktop client
  ├─ window / theme / font / split pixel ratios
  ├─ keyboard / IME / clipboard / pointer
  └─ TerminalSurface or AgentTranscript
             │
             │ attach(session_id, last_acked_seq)
             │ input / scroll / explicit resize_session
             ▼
Session authority
  ├─ session identity, lease and lifecycle
  ├─ one PTY and one agent process
  ├─ authoritative VT / screen / transcript
  ├─ output buffer and sequence numbers
  ├─ agent status and pending interactions
  └─ snapshot / delta protocol
             │
             ▼
Server process / agent
```

“session”和“server”是**逻辑角色**，不要求一定是两个独立进程。第一版可以把 session
authority 与执行 server 放在同一个 daemon 中；本地会话也可以在进程内复用同一组接口。
真正必须分离的是：

- agent 生命周期和 PTY 归 session/server；
- client 的窗口生命周期不拥有终端正确性状态；
- client 重新附着不能重建 agent，也不能创造第二份 PTY。

## 4. 必须保持的不变量

1. **单写者**：一个 session 的 PTY 输出只由一个 session actor 消费。
2. **单 VT**：terminal projection 模式下只有一个权威 VT，不能在 client 再维护第二份
   用于解释同一段 ANSI 的网格。
3. **稳定几何**：agent 运行期间的 `cols × rows` 是 session 属性，不由 client viewport
   自动修改。
4. **显式 resize**：只有协议中的 `resize_session` 可以改变逻辑尺寸；普通窗口/pane
   resize 只改变显示变换。
5. **有界背压**：输出队列有界；client 变慢时反压到 session/server，不能无限缓存。
6. **可恢复字节**：session 在 client detach 期间继续保存必要输出；重连按 sequence
   续传，不能重复发送已确认内容。
7. **快照替代重放**：重连先发权威屏幕快照，再发快照之后的增量。
8. **展示状态不污染语义状态**：主题、字体、像素宽度和鼠标 hover 属于 client；PTY、
   screen、transcript、agent 状态和输入队列属于 session。
9. **可诊断**：`window_change`、attach、snapshot、delta、resize_session 都必须可记录，
   能回答一次重复输出是否伴随 agent 尺寸变化。

## 5. Client pane 的两种工作模式

| 模式 | session 发送 | client pane | 适用对象 | 代价 |
| --- | --- | --- | --- | --- |
| Terminal projection | 权威屏幕帧或 cell 增量 | 可交互终端表面，缩放/裁切/平移 | shell、tmux、vim、未知 TUI | 窄 pane 可能裁切或需要缩小字体 |
| Structured agent | transcript、工具调用、审批、状态等语义事件 | Markdown/原生组件，可自由重排 | 支持结构化协议的 Agent | 需要逐 agent adapter，不能覆盖任意 CLI |

建议支持混合模式：已知且支持协议的 agent 使用 structured agent；普通 shell、未知
agent 和需要完整终端语义的界面回退到 terminal projection。

### 5.1 Terminal projection

session 维护唯一 VT。client 收到的是不可变屏幕或经过验证的增量，不直接解释原始
PTY 字节。实际 pane 变化只影响：

- 字体/cell 缩放；
- 水平或垂直裁切；
- 滚轮映射；
- 鼠标坐标从 client viewport 到虚拟 grid 的转换；
- 可视区域大小。

推荐先实现完整 `ScreenSnapshot`，稳定后再优化为 cell diff。帧是 latest-wins；snapshot
带 `generation`，增量带严格递增 `seq`。

### 5.2 Structured agent

session 把 agent 的语义消息转成稳定事件，例如：

```text
MessageStarted
MessageDelta
ToolStarted
ToolFinished
ApprovalRequested
TurnFinished
StatusChanged
```

client 可以用自己的字体和窗口宽度排版 transcript，resize 时只重新布局 UI，不改变
agent 的 PTY。这个模式最适合长文本阅读，但必须保留 terminal projection 作为完整交互
和未知 agent 的 fallback。

### 5.3 禁止作为正确性模式的方案

以下组合仍可能出现输出错位，不能作为产品契约：

```text
session 固定 PTY 宽度
  + server 原样转发 ANSI
  + client 维护可变宽度 Terminal 并 reflow
```

若短期必须原样转发 ANSI，client 的逻辑 grid 也必须等于 session 固定几何尺寸；实际
pane 只能做显示层缩放或裁切。

## 6. 状态归属

| 状态 | 权威位置 | 说明 |
| --- | --- | --- |
| agent PID / 进程树 | session/server | client 断开后仍继续运行 |
| PTY 的 `cols × rows` | session | 一次 agent 运行内默认不变 |
| terminal screen / scrollback | session | terminal projection 的唯一来源 |
| transcript / 工具调用 | session | structured agent 的持久化主体 |
| output sequence / ack | session + client lease | 重连去重和续传 |
| input queue | session | 多 client 时必须串行化 |
| window bounds / font / theme | client | 纯展示状态 |
| IME preedit / hover / drag | client | 不持久化为会话语义 |
| semantic tab/split tree | session | client 可按不同窗口呈现 |
| pixel split ratio | client | 同一语义布局可有不同显示比例 |

共享的 draft/input 是否放 session 需要单独决策：多客户端协作时放 session 更合理；
单客户端模式下也可保留为 client 的临时 UI 状态。

## 7. Session 生命周期与持久化等级

建议区分三种持久化承诺，避免“会话保存”含义不清：

1. **Detach/attach**：client 关闭后 daemon 和 agent 继续运行，重新连接时 attach 原
   session。这是 Herdr 式持续会话的核心。
2. **Daemon restart**：session 的 screen/transcript/layout 可从磁盘恢复，但原 agent
   进程通常已经结束；只能恢复历史并重新启动 agent。
3. **Machine reboot recovery**：要在重启后恢复同一个运行中的进程，需要操作系统级
   checkpoint/restore，不能只保存 JSON 或 ANSI 快照。第一版不应承诺这一层。

最低限度应支持：

- client 窗口关闭/崩溃后 session 仍存活；
- SSH transport 断开后 client 自动重连并 attach；
- session 被显式删除或空闲过期后才结束 agent；
- daemon 重启后能列出历史 session，明确区分“可 attach”和“进程已丢失”。

## 8. 协议草案

协议是逻辑草案，最终 transport 可以是 SSH 上的 stdio、Unix socket 转发或独立
daemon 连接。SSH 本身只负责传输和认证，不提供持久化语义。

```text
Hello       { protocol_version, client_id }
Attach      { session_id, last_acked_seq, lease_mode }
Snapshot    { session_generation, geometry, screen_or_transcript, meta }
Delta       { seq, events_or_cells }
Input       { seq, bytes_or_action }
Ack         { seq }
ResizeSession { request_id, cols, rows, reason }
Detach      { reason }
Error       { code, detail }
```

关键规则：

- `Snapshot` 带 session generation；client 丢弃属于旧 generation 的 delta。
- `seq` 单调递增；client 只在画面应用后 ack。
- 断线期间 session 保留未 ack 增量，但要设置内存上限。
- 超过保留上限时，session 丢弃旧 delta，下一次 attach 直接发新 snapshot；不能假装
  还能续传。
- detach 不 kill PTY；显式 close session 才结束 agent。
- 普通 client viewport resize 不产生 protocol resize。
- `resize_session` 必须幂等并可诊断；可先限制为 agent idle 时或用户确认后执行。

### 8.1 重连时序

```text
client                         session
  │ Attach(last_acked_seq = 41)   │
  ├──────────────────────────────▶│
  │                               │ validation
  │ Snapshot(gen = 7, seq = 55)   │
  │◀──────────────────────────────┤
  │ render snapshot, ack 55       │
  ├──────────────────────────────▶│
  │ Delta(seq = 56, 57, ...)      │
  │◀──────────────────────────────┤
```

禁止的时序：

```text
replay all historical ANSI bytes
  while also receiving live ANSI bytes
```

后者会让同一段内容由快照和实时流各出现一次，正是旧 Web-first 架构的失败模式。

### 8.2 Resize 语义

默认策略：

```text
client pane 40 列  → 显示 110 列 session 的裁切/缩放视图
client pane 180 列 → 居中显示 110 列 session，或只增加留白
```

若产品希望宽 pane 使用更多列，可以增加两种显式能力：

- terminal projection：`resize_session`，接受 TUI 重排代价；
- structured agent：client 自由排版 transcript，不改 agent PTY。

对当前已知的 inline renderer，`resize_session` 仍可能触发 transcript replay。可以在
agent idle 时执行、要求用户确认，或等 agent 提供 resize 协调协议；不能把普通窗口
变化自动映射成该操作并承诺“不重复”。

## 9. 多客户端与输入所有权

多 client attach 时至少定义：

- 一个 input owner，其他 client 只读；
- owner 断开后如何转让；
- 两个窗口同时输入时如何排序；
- approval/confirm 只能被一个 lease 消费一次；
- mark seen、focus 和 scroll 是 per-client 还是 session 状态；
- 同一 session 是否允许不同 geometry。

第一版建议：

- 只允许一个 `Controller` lease，其余为 `Observer`；
- Controller 断开后短暂保留 lease，再允许显式接管；
- screen/transcript 和 input 由 session 串行化；
- scroll、selection、font/theme 留在各 client；
- 不允许多个 controller 并发写 PTY。

## 10. 从当前实现迁移

当前 [SSH-CONNECTION-REUSE.md](SSH-CONNECTION-REUSE.md) 解决的是“一个远程窗口复用
一条可重连 transport”，并明确不保存远端进程。本方案在其上增加持久 session 层，
两者不冲突，但不能用连接复用替代 session 持久化。

建议阶段：

### 阶段 0：协议和边界（本文）

- 固化 session authority、固定 geometry、snapshot + delta、输入 lease；
- 不修改当前终端路径。

### 阶段 1：本地可测试的 session abstraction

- 抽出 session attach/detach/input/snapshot/delta 接口；
- 先用进程内或本地 loopback 实现；
- 用编号 token 验证 client viewport 变化不改变逻辑 grid；
- 验证 snapshot 后 delta 不重复、不丢失。

### 阶段 2：远程 session daemon

- 通过 SSH 启动 daemon，优先使用用户私有 Unix socket；
- daemon 持有 PTY、agent process 和权威 VT；
- client detach 后 session 继续输出；
- 重连 attach 原 session，agent PID 保持不变。

### 阶段 3：client terminal projection

- pane 改为消费 session 屏幕/增量；
- 普通 pane resize 只更新显示变换；
- 保留显式 `resize_session`；
- 删除 client 对同一 session 原始 ANSI 的第二份解释路径。

### 阶段 4：结构化 agent 与多客户端

- 为支持协议的 agent 提供语义 transcript adapter；
- 增加 Controller/Observer lease；
- 完善历史保留、session 清理和 daemon 升级。

## 11. 验收条件

### 输出正确性

- client 连续改变 pane 宽度 100 次，session 的 `window_change` 次数为 0；屏幕中每个
  编号 token 恰好出现一次。
- detach 后 agent 继续输出；attach 后通过 snapshot + delta 得到最终屏幕，每个 token
  恰好一次。
- 断线时不重放全部历史 ANSI 后再接实时流；旧 generation 的 delta 被丢弃。
- agent 运行期间普通窗口最小化、最大化、分屏和 dock 开关不改变 PTY geometry。
- 显式 `resize_session` 只发送一次最终尺寸，并有日志证明它是有意操作。

### 生命周期

- 关闭 client 窗口不结束 session；显式 close 才结束 agent。
- 重新 attach 后 agent PID、PTY 和 transcript 连续。
- daemon 重启后 UI 明确区分可恢复历史和已丢进程，不伪装成原进程仍在运行。

### 并发与背压

- 多 client stream 同时读取时，字节只被消费一次。
- 慢 client 不会阻塞 session 全局；超过保留上限后触发 snapshot 重新同步。
- Ctrl+C、approval、Ctrl+D 等输入只进入一个有序 PTY 写队列。

## 12. 风险与非目标

风险：

- daemon、协议、升级和清理显著增加运维复杂度；
- 权威 VT 放远端会增加首帧延迟和带宽压力；
- 窄 client 显示固定宽网格会裁切或缩小字体；
- structured agent adapter 会随 agent UI/协议版本变化；
- 多 client 输入、审批和 mark-seen 的语义容易产生歧义；
- 远端 daemon 权限、socket 安全、资源限制和孤儿清理必须从一开始设计。

非目标：

- 不承诺消除 agent 因自身其他缺陷主动输出的重复内容；
- 不承诺机器重启后恢复同一个运行中进程；
- 不把文本级去重放进终端内核；
- 不允许快捷地构造“server 固定宽度 + client 可变宽度并 reflow 同一 ANSI”的第二份
  VT；
- 不要求本地 shell 也必须使用独立 daemon，但本地和远程应复用同一 session 协议抽象。

## 13. 待决策

1. session 固定 geometry 默认取多少，是否按 agent/终端类型配置。
2. 第一阶段是否只做 terminal projection，还是同步设计 structured agent。
3. session daemon 与执行 server 是否在同一个进程。
4. 远端 daemon 的部署方式：随 SSH 上传、系统包、`~/.local/bin` 常驻或用户服务。
5. 未 ack 输出的保留上限和丢弃策略。
6. 多 client 的 controller lease 转让规则。
7. history/transcript 的磁盘格式、保留时间和隐私边界。
8. `resize_session` 是否只允许 agent idle，还是需要 agent adapter 明确支持。

## 14. 相关文档

- [ARCHITECTURE.md](ARCHITECTURE.md)：当前唯一 Terminal、Frame 和 resize 顺序契约。
- [RESIZE.md](RESIZE.md)：inline agent 在宽度变化后重放 transcript 的已知行为。
- [SSH-CONNECTION-REUSE.md](SSH-CONNECTION-REUSE.md)：连接复用与重连方案，不含远端
  进程持久化。
- [AGENT-STATUS.md](AGENT-STATUS.md)：当前 agent 归属、状态和可见屏幕证据模型。
