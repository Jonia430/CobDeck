# 为什么拖动窗口不会重复输出

## 旧版的问题（Web-first）

旧版的关键代码在 `TerminalPane.tsx` 和 `server/sessions.ts`：

```ts
// TerminalPane.tsx
const fitNow = () => {
  fit.fit();                       // 浏览器先改变 xterm 的 cols/rows
  ws.send({ t: 'resize', cols, rows });
};
const ro = new ResizeObserver(() => {
  setTimeout(fitNow, 110);
});
```

```ts
// server/sessions.ts
async snapshot(cols, rows) {
  this.cols = cols;
  this.rows = rows;
  this.term.resize(cols, rows);     // 服务端 headless 也改尺寸
  this.pty.resize(cols, rows);
  const data = this.serialize.serialize({ scrollback: 2000 });
  return { data, cols, rows };      // 把 ANSI 快照发回浏览器
}
```

问题不是“resize 事件太频繁”，而是**同一份会话有两个独立终端**：

1. 浏览器 xterm 和服务端 headless 各自维护网格；
2. 断线/attach 时，客户端 `reset()` 后重放服务端序列化快照；
3. 重放的同时，WebSocket 实时字节仍在到达；
4. 窗口拖动时，本地已经按新宽度折行，服务端还在按旧宽度输出；
5. 服务端 resize 后序列化的快照，又会被客户端按新宽度再折一次。

只要 AI 输出足够快，重放和实时流就会交错，表现为重复行、半行、错位。调大 debounce 只能降低概率，不能消除。

## 新版的约束

新版没有“第二个终端”，也没有“快照重放”：

```text
唯一 Terminal
   ▲
   │ feed(bytes)          ← PTY / SSH（同一队列）
   │ resize(cols, rows)   ← UI（同一队列）
   │
   └── frame() → 不可变 Frame → UI 绘制
```

四个不变量：

1. **一个会话只有一个 Terminal 实例**，只在 actor 线程访问。
2. **UI 不解析、不重放字节**；只画 `Frame`。
3. **resize 与输出在同一有序队列**；resize 前先消化已到达的输出。
4. **帧可以丢，字节不可以丢**；帧是完整快照，latest-wins。

## resize 时序

```text
时间 ─────────────────────────────────────────────────────────►

PTY/SSH:   [字节 A][字节 B][字节 C]        [新尺寸字节 E][F]
UI:                         [resize 40x24]
actor:      feed A,B,C   →   term.resize(40,24) → pty/ssh.resize
                            → reflow → publish frame
```

- A/B/C 是在旧宽度下产生的，先按旧宽度解析；
- `term.resize` 触发 alacritty_terminal 的 reflow（scrollback 也参与）；
- 之后到达的 E/F 才按新宽度解析；
- UI 在 resize 期间收到的是“resize 前最后一帧”或“resize 后第一帧”，不会收到半帧。

如果 resize 命令到达时输出队列里还有大量字节，actor 最多先消化 512 KiB；剩余字节仍然按队列顺序处理。这个上限保证 resize 不会饿死，同时不会丢掉任何字节。

## Split hold / Grid & PTY settled（拖动分割线）

> 2026-11-05 引入 PTY hold，动机：无序拖动分割线时，每个中间宽度都同步给 PTY，Claude 等 TUI 会按中间宽度重排它的对话区；重排产物是硬换行，滚进 scrollback 后任何 reflow 都拼不回来，表现为“历史内容永远很窄”（Ghostty 的 resize 合并只降低频率，同样根治不了，因为它把每个合并 tick 的尺寸都给了 PTY）。
>
> 2026-11-17 补齐 grid hold：只冻结 PTY 时，当前 prompt 仍会按每个拖动宽度 reflow，顶部可见的后缀持续变化；现在拖动开始后 grid 和 PTY 都保持上一稳定尺寸，松手只应用最新尺寸一次。

新契约把网格和 PTY 解耦：

```text
普通窗口 resize：
  网格（grid）：实时跟随 pane 宽度，reflow 可逆，内容始终填满 pane
  PTY/程序：    只在尺寸“稳定”后才同步一次

0.x 分割线拖动：
  UI 每帧:           Resize{cols,rows} → 仅合并进 pending（只留最新值）
  App 拖动开始:      HoldResize(true) + HoldPty(true)
  App 拖动结束:      HoldResize(false) → 应用最新 grid → HoldPty(false) → flush PTY
  actor 2s 无新 resize: 自动解除两种 hold，尺寸不会永久卡住

1.0-v1 分割线拖动（2026-12-03 调整）：
  UI 每帧:           Resize{cols,rows} → actor 每 tick 应用最新 grid
  App 拖动开始:      HoldPty(true)
  App 拖动结束:      HoldPty(false) → flush 最终 PTY 尺寸
  grid 实时 reflow；PTY 不接收中间尺寸
```

- **网格 resize 与输出同队列**的不变量不变：应用时先消化已到达的输出（512 KiB 上限）。
- **PTY 同步是纯尺寸下发**，不改变网格；输出在同步前按网格宽度解析，同步后程序一次重排。普通窗口尺寸变化走同一条 150ms PTY 稳定路径。
- **PTY 最小 20 列**：pane 比 20 列窄时，网格照常跟随（软折行、可回弹），程序保持 20 列可用宽度，避免 TUI 在 2 列下重排出的垃圾进入 scrollback。
- 1.0-v1 拖动期间当前可见 prompt/普通终端内容跟随 pane 宽度实时 reflow，但启动的程序仍按拖动前的 PTY 宽度输出；松手后才让程序按最终尺寸重排。这样 UI 跟手，同时避免 TUI 把每个中间宽度写入 scrollback。
- 每次 `Command::Resize` 都会刷新两种 hold 的计时，所以长拖动不会因为 2 秒无操作而中途失效；只有真的不再收到 resize 时才按超时兜底。
- **程序 repaint 之后的一次性修复**：PTY/SSH resize 成功后 `Terminal::note_pty_resize` 武装一个 one-shot；等程序对 SIGWINCH 的 repaint 安静下来（至少 150ms、且 60ms 无新输出，2s 截止），actor 再调用 `settle_post_resize_repaint` 查看顶部折行。若程序 repaint 把 prompt 前缀推回 scrollback，就再执行一次同一套可见性修复。hold 期间不执行该修复。
- 实现位置：`crates/cob-session/src/actor.rs`（`pending_resize`/`pending_sync`/`PTY_SYNC_SETTLE`/`PTY_MIN_COLS`/`HOLD_TIMEOUT`/`HoldResize`/`HoldPty`）、`crates/cob-term/src/terminal.rs`（`note_pty_resize`/`settle_post_resize_repaint`）与 `apps/desktop/src/app/shell.rs`（`begin_split_drag`/`end_split_drag`）。

## 待办：过渡期窄宽度与 Agent 历史（2026-11-18）

### 现象

在宽 pane 里运行 Claude Code 时，工具调用的历史输出被排成约 10–20 列宽的碎片
（`$settings = Get` / `-Content 'D:\wo` / `-rkspace\cob-dec` …），而同屏的 prompt
是正常宽度；pane 变宽后这段历史仍然保持窄。

### 原因：硬换行不可逆

Agent TUI（Claude Code 的 Ink）在收到 `SIGWINCH` 后按**当前 PTY 宽度**重排对话区，
换行是它自己写进终端的普通字节。终端无法区分“TUI 自己折的行”和“程序真的换了一行”，
因此：

- **软折行**（终端按屏幕宽度自动折出来的行）可以在变宽后 reflow 回来；
- **TUI 写入的硬换行**无法在变宽后重新拼接。

这不是 CobDeck 独有的缺陷：Windows Terminal / WezTerm / Ghostty 同样无法恢复已经
按窄宽度写入的硬换行。Ghostty 的 resize 合并只降低发生频率，不能根治。`PTY_MIN_COLS
= 20` 还会让“pane 比 20 列窄”时程序仍按 20 列排版，从而把 20 列的硬换行写进历史。

### 技术结论

1. **不可能**做到“任意历史内容在任意宽度变化后都完美重排”。终端层没有足够信息
   区分硬换行和软折行，任何终端都做不到。
2. **可以做到**并且能根治“AI 输出变窄混乱”的，是**不让 PTY 收到过渡期的窄或退化
   宽度**：程序只在真实的最终宽度上排版一次；当前可见区域随 `SIGWINCH` 重排，历史
   至少是在某个“真实使用过的宽度”上写下的，而不是 2/20 列垃圾。
3. 变宽后，旧历史行仍保持旧宽度，这是所有终端的正常语义；本待办不承诺重排它。

### 已评估并否决：固定 PTY 宽度

一个自然的想法是：PTY 永远固定为最大宽度（例如 120/200 列），程序总按这个宽度
输出；pane 变窄时终端软折行，变宽时右侧留空，这样历史就不会被写窄。

- 对**纯文本 / 日志输出**成立：普通程序不查询终端宽度，长行由终端按网格软折，
  回到宽 pane 时可以 reflow。
- 对 **TUI 不成立**：TUI 把 PTY 的 `cols`/`rows` 当作坐标系统，使用绝对光标定位、
  全屏布局、输入框和状态栏。PTY 说 120 列、网格只有 100 列时，第 100 列后的字符
  会被终端折到下一行，但 TUI 仍按 120 列发 `CSI r;c H` 定位光标，输入框、状态栏
  和框线都会错位；pane 比 PTY 宽时右侧留空，又违背“自适应 pane 宽度”。
  `rows` 同理：固定行数会让底部 UI 被裁切或留空。
- 结论：固定 PTY 只能用于非交互输出，不能作为通用策略。终端无法在不破坏 TUI
  坐标语义的前提下“自行决定是否换行”。

正确策略仍是：**PTY 始终等于稳定后的 pane 尺寸，绝不下发中间或退化尺寸**。

### 待办

- 审计所有会改变 pane 宽度的过渡：启动首帧、恢复布局、zoom/unzoom、split、编辑器 /
  dock / 侧栏开关、工作区 / tab 切换、窗口 restore、**窗口最小化 / 隐藏 / 尺寸为 0**。
  记录每次 `Command::Resize`（grid）与 `backend.resize`（PTY）的 cols，找出除最终
  稳定尺寸外仍有中间值到达 PTY 的路径。
- 把 `HoldResize` / `HoldPty` 从“仅拖动分割线”推广到这些过渡：新 pane / 恢复的 pane
  在**连续两次测量一致**前不同步 PTY；退化首帧（`grid_size` 最小 2 列）与 0 尺寸
  窗口永不下发。
- 复用现有 `pending_resize` / `PTY_SYNC_SETTLE` / hold 超时逻辑，不新增第二条 resize
  路径。
- 评估是否对 agent pane 提高 `PTY_MIN_COLS`（例如 40/60）。代价：真正很窄的 pane
  会让程序按更宽宽度排版，出现水平裁切；这是产品取舍，不是纯 bug 修复。
- 回归测试：上述过渡期间 PTY 只收到最终稳定尺寸；`cob-term` 的 reflow/flood 用例
  保持绿色。
- 验收：pane 任意尺寸变化后，Agent 新输出按当前宽度排版；历史不再出现 10–20 列碎片。
- **2026-11-20 已完成一项**：退化测量（0 或不足一个 cell，含最小化 / 隐藏 / 未布局
  首帧）在视图层直接丢弃（`ui::terminal::pane_is_measurable`），不再进入 reflow，也
  不会同步给 PTY/SSH；其余过渡审计仍待做。

### 代码位置

- `apps/desktop/src/ui/terminal.rs`：`grid_size`（空尺寸返回 `(2,1)`）与
  `pane_is_measurable`（拒绝退化测量）。
- `apps/desktop/src/ui/terminal_view.rs`：`apply_bounds` 每次测量都发 `session.resize`，
  先经过 `pane_is_measurable`。
- `crates/cob-session/src/actor.rs`：`PTY_MIN_COLS = 20`，PTY 在 150ms 稳定后同步；
  agent pane 的宽度变化写 info 日志。
- `apps/desktop/src/app/panes.rs`：本地会话初始 100×28。
- 安装版 `cobdeck.exe` 若早于 2026-11-17 的 grid hold，复现概率更高。

## 已知上游行为：Claude Code 在宽度变化后重复输出（2026-11-20）

### 现象

宽 pane 里运行 `claude`，拖动窗口或分割线改变列数后，同一段回复在 scrollback 里出现
两份，两份的折行宽度不同（例如一份按 50 列、一份按 80 列），中间还可能夹着别的段落被
漏擦的残行。

### 先排除 CobDeck 自身

- SSH 的 `ChannelMsg::Data` / `ExtendedData` 各转发一次（`crates/cob-ssh/src/lib.rs` 的
  `run_channel`），actor 的唯一入口是 `absorb` → `Terminal::feed`，UI 只画 `Frame`；
  不存在第二条字节通路，也没有快照重放；
- 示例里两份内容的折行宽度不同，说明是程序在**两个宽度上各打印了一次**；同一个网格
  不会把一段文字按两种宽度各排一遍；
- `cob-term` 的 flood/resize 测试（本文件“测试证据”一节）断言每个 token 恰好出现一次。

### 根因

Claude Code 的 classic（内联）渲染器收到 `SIGWINCH` 后，按自己记录的光标坐标清屏，并从
`nativeHistory` 重放整段对话。终端在 resize 时已经按新宽度 reflow 了 scrollback，清屏
坐标与实际内容错位，重放内容被**追加**而不是替换，于是 scrollback 里留下两份。宽度变化
改变已输出内容占用的行数，所以主要是宽度触发的。Windows Terminal / xterm.js 同样复现，
与 CobDeck 的实现无关。

上游 issue：[#84247](https://github.com/anthropics/claude-code/issues/84247)（重复已输出
行）、[#98411](https://github.com/anthropics/claude-code/issues/98411)（Windows Terminal
的根因分析：`handleResize()` 从 `nativeHistory` 0 重放，擦除序列坐标已失效）、
[#46834](https://github.com/anthropics/claude-code/issues/46834)（每次 relayout 多一份）。

### 规避

- 在 Claude Code 里执行 `/tui fullscreen`：fullscreen 渲染器跑在 alternate screen 上，
  没有 scrollback，resize 后整屏按当前宽度重绘，不会重放 transcript；`/tui default`
  切回；也可以用 `CLAUDE_CODE_NO_FLICKER=1 claude` 启动。官方说明：
  <https://code.claude.com/docs/en/fullscreen>。
- 会话期间尽量不改 pane 列数。CobDeck 已把 PTY 增量合并为“稳定后一次”（见上文 Split
  hold 一节），但用户主动改宽仍会触发一次重放。
- “锁定 PTY 宽度、pane 显示时软折行”只适用于纯文本输出：TUI 按 PTY 列数排版并做光标
  相对定位，网格按更窄的 pane 软折行后，它的擦行/定位会永久错位（见“已评估并否决：
  固定 PTY 宽度”）。

### CobDeck 侧已做的加固

- 视图层用 `pane_is_measurable` 拒绝 0/退化测量（最小化、隐藏、未布局首帧），不再把
  网格 reflow 到 `grid_size` 的 2×1 兜底，也不会把退化尺寸同步给 PTY/SSH；
- agent pane 的 PTY 宽度变化会写一行 `info` 日志（带 agent 名），便于把一份重复输出
  报告与触发它的那次 resize 对上。

更长期的持久会话方案会把 agent PTY 与权威 VT 移入 session/server，使 client viewport
resize 只改变显示层而不改变 agent 的逻辑尺寸。该方案能消除 resize 触发的 replay，
但要求 client 不再维护第二份会 reflow 原始 ANSI 的终端；边界、协议和验收条件见
[SESSION-SERVER.md](SESSION-SERVER.md)。

## 测试证据

`crates/cob-term/src/terminal.rs`：

```rust
#[test]
fn interleaved_resize_during_flood_never_duplicates() {
    let mut term = Terminal::new(90, 26, 5000);
    let widths = [47u16, 120, 33, 100, 61, 140, 72, 90];
    for (i, width) in widths.iter().enumerate() {
        for line in 0..80 {
            let id = i * 80 + line;
            term.feed(format!("#{id:04}#\r\n").as_bytes());
        }
        assert!(term.resize(*width, 26));
    }
    let dump = term.dump();
    for i in 0..(widths.len() * 80) {
        let needle = format!("#{i:04}#");
        assert_eq!(dump.matches(&needle).count(), 1);
    }
}
```

结果：640 个编号，每个恰好出现一次。另一个测试在 300 行内容上连续做 80→31→120→72 列 resize，同样每个编号恰好一次。

## 仍然存在的物理限制

- resize 与程序收到 `SIGWINCH`/ConPTY resize 之间总有毫秒级窗口；程序在这段时间内输出的字节按旧宽度解析，属于终端语义的正常行为，不是重复。
- DEC 2026 synchronized output 由依赖的 `vte 0.15` 实现：`CSI ? 2026 h` 之后的字节进入同步缓冲，`CSI ? 2026 l` 时一次性写入网格，所以 UI 不会看到半帧。`vte` 只记录 150ms 超时，不负责触发；alacritty 的 event loop 会调用 `stop_sync`，CobDeck 没有 event loop，因此由 session actor 的 8ms tick 调用 `Terminal::flush_sync_if_expired` 执行同一策略，程序卡在同步块里也不会永远冻结输出。见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P8 与 [PRODUCT.md](PRODUCT.md) 第 3.1 节。
- 极端情况下（单行超长、宽字符跨边界），reflow 的折行位置由 VT 内核决定；测试保证的是“内容不重复/不丢失”，不是“每一行视觉上完全不变”。向 Ghostty 看齐时，soft-wrap reflow 与 ConPTY「不从 scrollback 回拉」也走 P8，而不是第二份远端 VT。

### soft-wrap reflow 与 ConPTY

- 列宽 reflow 由 `alacritty_terminal` 完成。`soft_wrapped_content_survives_continuous_column_changes` 用 16 条 70 字符长行穿过 9 组宽度（8–90 列），每步断言把网格按行拼接后与原始内容完全一致：内容不丢、不重复。
- 已修正 vendored `alacritty_terminal 0.26` 的顶部锚定（`vendor/alacritty_terminal/PATCHES.md`）：缩窄列时，如果当前逻辑行会跨入 scrollback，而屏幕底部存在可回收的空白行，就把可见窗口向前移动相应行数，并把窗口长度同步缩短——被揭示的历史行进入视口，底部空白行被消费；不会把空白行旋进最旧的 scrollback，也没有旧内容被丢弃。如果这样会把光标挤到另一行（光标正停在底部空白行），则放弃本次修复，避免后续输入覆盖正文。这样 prompt 的逻辑行开头仍在实时视口，普通 scrollback 的内容顺序不变。`shrinking_keeps_the_current_prompt_start_visible` 覆盖连续 `40 → 20 → 12 → 9 → 12 → 20` 列变化，每一步都断言 prompt 开头可见、光标跟随内容、`display_offset == 0` 且内容恰好一次；`reveal_does_not_insert_blank_scrollback_lines` 与 `reveal_refuses_to_clamp_the_cursor_onto_text` 固定上述两个边界。注意 `reveal_wrapped_top_line` 修的是“跨视口顶部的逻辑行”，不额外判断它是否属于光标行。
- 高度增加时 `alacritty_terminal 0.26` 的 `Grid::grow_lines` 总是 `from_history = min(history_size, lines_added)`，即从 scrollback 回拉；`Config` 没有 `resize_pull_scrollback` 开关。本次 vendor 的补丁只修顶部锚定，不改变 no-pull；因此本地 ConPTY 与 SSH 仍共用回拉行为。`stream_resize_keeps_output_ordered_and_updates_dimensions` 固定了 actor 侧 resize 与输出同队列、尺寸和内容正确的契约。
- `vt-ghostty` 后端没有 `reveal_wrapped_top_line` 的等价物：libghostty-vt 1.0.1 只暴露 `RESIZE_PULL_SCROLLBACK`（管“增长/列 reflow 是否回拉”）与视图滚动，没有改写网格边界的接口。所以 pane 窄于 `PTY_MIN_COLS`（20 列）时，ConPTY 的 20 列重绘把提示符开头推进 scrollback，Ghostty 后端不会把它拉回视口；`conpty_resize_updates_dimensions_and_keeps_the_prompt` 在 `vt-ghostty` 下改为断言“开头在 scrollback 中、向上滚动可见、拉宽后完整”，内容不丢失的契约不变。本地 ConPTY 的 no-pull 在 Ghostty 侧已接线（`resize_pull_scrollback = false`）。
