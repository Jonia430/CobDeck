# Web-first 原型（已归档）

当前 `master` / 工作树是原生 Rust 版本。旧版 Web-first 实现保留在 Git 中：

```text
tag: archive/web-first-2026-10-24  (a3fd7a1)
```

该 tag 指向原生重写 `c0b6621` 的父提交 `a3fd7a1`，即最后一份 Web-first 工作树。

查看旧代码：

```bash
git show archive/web-first-2026-10-24:src/components/TerminalPane.tsx
git show archive/web-first-2026-10-24:server/sessions.ts
git worktree add ../cobdeck-web archive/web-first-2026-10-24
```

旧版栈：Vite + React 19 + xterm.js + CodeMirror 6；Node 24 + `node-pty` + `ws` + `@xterm/headless`。
它在浏览器里维护一个终端，服务端又维护一个 headless 终端，并通过 ANSI 快照重连。这个“双终端 + 重放”模型是 resize/高速输出重复的根因，详见 [RESIZE.md](RESIZE.md)。

归档只用于对照和取回旧的 Agent 工作台 UI，不再作为构建目标。
