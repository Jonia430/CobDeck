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

## Grid live / PTY settled（拖动分割线）

> 2026-11-05 引入，动机：无序拖动分割线时，每个中间宽度都同步给 PTY，Claude 等 TUI 会按中间宽度重排它的对话区；重排产物是硬换行，滚进 scrollback 后任何 reflow 都拼不回来，表现为“历史内容永远很窄”（Ghostty 的 resize 合并只降低频率，同样根治不了，因为它把每个合并 tick 的尺寸都给了 PTY）。

新契约把网格和 PTY 解耦：

```text
网格（grid）：实时跟随 pane 宽度，reflow 可逆，内容始终填满 pane
PTY/程序：    只在尺寸“稳定”后才同步一次，拖动全程看到 0 个中间宽度

UI 每帧:   Resize{cols,rows}            → 仅合并进 pending（只留最新值）
actor 8ms tick: 应用最新 pending       → 先消化已到输出 → 网格 reflow → 发布帧
actor:    距最后一次应用 ≥150ms 且未 hold → backend.resize(clamp(cols,20), rows)
App:      拖动开始 → HoldPty(true)（暂停同步；actor 2s 超时自动解除）
App:      拖动结束 → HoldPty(false)（立即 flush 最终尺寸，不等 150ms）
```

- **网格 resize 与输出同队列**的不变量不变：应用时先消化已到达的输出（512 KiB 上限）。
- **PTY 同步是纯尺寸下发**，不改变网格；输出在同步前按网格宽度解析，同步后程序一次重排。窗口尺寸拖动走同一条 150ms 稳定路径（无 hold）。
- **PTY 最小 20 列**：pane 比 20 列窄时，网格照常跟随（软折行、可回弹），程序保持 20 列可用宽度，避免 TUI 在 2 列下重排出的垃圾进入 scrollback。
- 拖动瞬间程序仍按旧宽度做光标定位的重绘可能短暂错位，松手后程序一次重绘即恢复；这是换取“历史不被烧窄”的明确取舍。若实测不可接受，把网格也改为稳定后应用（裁切显示）只需改动同一处策略。
- 实现位置：`crates/cob-session/src/actor.rs`（`pending_resize`/`pending_sync`/`PTY_SYNC_SETTLE`/`PTY_MIN_COLS`/`HoldPty`）与 `apps/desktop/src/app/shell.rs`（`begin_split_drag`/`end_split_drag`）。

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
- 缩窄列时，如果光标停在满行行尾，alacritty 会保持该逻辑行末尾所在的屏幕行不变，把前半段推进 scrollback（`display_offset = 0` 时不在视口）。内容仍在 scrollback 中，但视口看到的不是该行的开头；这是 alacritty 的光标锚定行为，当前不做补偿。
- 高度增加时 `alacritty_terminal 0.26` 的 `Grid::grow_lines` 总是 `from_history = min(history_size, lines_added)`，即从 scrollback 回拉；`Config` 没有 `resize_pull_scrollback` 开关。因此本地 ConPTY 与 SSH 共用同一行为，无法在不 patch/vendor 依赖的前提下实现 Ghostty 的 ConPTY no-pull 语义。`stream_resize_keeps_output_ordered_and_updates_dimensions` 固定了 actor 侧 resize 与输出同队列、尺寸和内容正确的契约。
