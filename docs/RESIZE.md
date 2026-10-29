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
- `alacritty_terminal` 目前忽略 DEC 2026 synchronized output；帧节流降低了闪烁，但不等于严格同步。补齐计划见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P8，产品结论见 [PRODUCT.md](PRODUCT.md) 第 3.1 节：不靠 Linux Server 解决，只在本机 VT 做 2026 状态机并延迟发布帧。
- 极端情况下（单行超长、宽字符跨边界），reflow 的折行位置由 VT 内核决定；测试保证的是“内容不重复/不丢失”，不是“每一行视觉上完全不变”。向 Ghostty 看齐时，soft-wrap reflow 与 ConPTY「不从 scrollback 回拉」也走 P8，而不是第二份远端 VT。
