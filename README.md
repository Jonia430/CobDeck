# Hive · Agent Workspace

> 多 Agent 终端工作台。Agent 跑在 Linux 服务器上，Windows / macOS / 浏览器里操作。
> 这是根据 `PRD.md` 落地的第一版可运行原型：先把交互和状态模型跑通，再看效果。

![Hive overview](docs/overview.png)

## 它是什么

一个面向 **Claude Code / Codex / Aider / shell** 的终端工作台：

- **多工作区**：每个工作区是 agent 服务器上的一个目录，文件、Git、终端都以它为根。
- **多 Agent**：一个工作区里同时跑多个 CLI Agent，每个会话绑定独立 PTY。
- **可拖拽分屏**：tab + 递归 split 树，拖动分隔条调整比例；拖动窗格标题可交换。
- **状态跟踪**：运行中 / 思考中 / 等待确认 / 需要你 / 空闲 / 已退出，左侧列表和状态面板实时更新。
- **断线不丢**：关掉浏览器、断网、刷新，Agent 进程继续运行；重连时服务端把无头终端序列化成 ANSI 快照，画面立刻恢复。
- **文件与 Git**：懒加载文件树、文件预览/编辑、全屏查看、unified diff、暂存/取消暂存/提交/放弃修改。
- **路径拖拽**：把文件树节点拖到终端窗格，插入服务端计算好的绝对路径（带 shell 引号，不回车）。
- **远程访问**：服务端只需要 Node.js，浏览器通过 SSH 隧道访问 `127.0.0.1`，不需要在 Windows 上装 Linux 工具链。

## 快速开始

要求：Node.js ≥ 20，Linux / macOS / Windows 均可运行服务端。

> Linux 上 `node-pty` 没有内置预编译包时会用 `node-gyp` 编译，需要 `python3 make g++`。如果目标机完全没有编译工具，可以先把 `node_modules` 一起打包上传，或等后续换成预编译分支。

```bash
pnpm install
pnpm dev
```

- 前端：http://127.0.0.1:5173
- 服务端：http://127.0.0.1:7420
- 首次启动会在状态目录生成访问 token（默认 `~/.local/state/hive/token`，Windows 为 `%LOCALAPPDATA%\hive\token`；可用 `HIVE_STATE_DIR` 覆盖），终端里也会打印。登录页粘贴 token 即可。
- 默认把启动目录注册为第一个工作区（可用 `HIVE_WORKSPACE=/path/to/project` 覆盖）。

生产模式（单进程同时提供 API 和前端）：

```bash
pnpm build
HIVE_PORT=7420 pnpm start
# 打开 http://127.0.0.1:7420（token 在启动日志或状态目录的 token 文件）
```

想直接看演示效果（需要服务端已启动）：

```bash
node scripts/seed-demo.mjs
# 脚本会打印带 token 的 URL；三个 demo Agent + 双 tab 布局
```

> 演示脚本只用于展示交互：`scripts/demo-agent.mjs` 是一个脚本化的假 Agent，不会调用任何模型。

## 远程 Linux：核心使用方式

Agent 服务器（Linux）只需要 Node 20+，不需要图形库、不需要浏览器：

```bash
# Linux 服务器
git clone <repo> hive && cd hive
pnpm install && pnpm build
HIVE_HOST=127.0.0.1 HIVE_PORT=7420 HIVE_WORKSPACE=/srv/my-project pnpm start
```

Windows 侧只开一个 SSH 隧道，然后用本地浏览器访问：

```powershell
ssh -N -L 7420:127.0.0.1:7420 you@linux-box
# 浏览器打开 http://127.0.0.1:7420
```

服务端默认只监听 `127.0.0.1`；所有远程访问都经过 SSH，不额外暴露端口。token 是每个部署独立的 32 字节随机串，HTTP 和 WebSocket 都要校验。

> 局域网直连可以设 `HIVE_HOST=0.0.0.0`，但请放在受控网络里，或自己加 TLS 反向代理。当前版本没有账号体系，token 等同于全部权限。

## 界面与交互

```
┌────────┬──────────────────────────────┬───────────────┬────┐
│ 工作区  │ tab: main | build | +        │ 编辑器 / diff  │ 文 │
│ ────── ├──────────────────────────────┤ （可全屏）     │ 件 │
│ ●claude│ ┌──────────┬───────────────┐ │               │ Gi │
│ ●shell │ │ xterm    │ xterm         │ │               │ 状 │
│ ●build │ └──────────┴───────────────┘ │               │ 态 │
└────────┴──────────────────────────────┴───────────────┴────┘
```

- 左侧：工作区、Agent 列表、状态点、运行时长、输出活跃度。
- 中间：tab + 分屏树；每个窗格标题带状态、耗时、当前标题。
- 右侧：文件 / Git / Agent 状态三个面板，宽度可拖。
- 编辑器：默认只读打开，点铅笔进入编辑；`Ctrl+S` 保存；保存前比对 `mtime + size + sha1`，冲突会提示「重新载入 / 强制覆盖」。
- 全屏：编辑器右上角或 `Ctrl+B z`。
- 文件树节点 `draggable`，拖到任意终端窗格松手，路径写入该会话的 PTY（不回车）。

### 界面细节

**Git diff 与暂存**

![Git diff](docs/git-diff.png)

**登录 / 全屏阅读 / 新建 Agent**

<p>
  <img src="docs/login.png" width="32%" alt="登录" />
  <img src="docs/editor-fullscreen.png" width="32%" alt="全屏阅读" />
  <img src="docs/new-agent.png" width="32%" alt="新建 Agent" />
</p>

### 快捷键

窗格操作使用 `Ctrl+B` 前缀，避免和 Agent / shell 抢组合键：

| 快捷键 | 动作 |
| --- | --- |
| `Ctrl+B` `%` | 向右分屏（新 Agent） |
| `Ctrl+B` `"` | 向下分屏 |
| `Ctrl+B` `x` | 关闭窗格（保留会话） |
| `Ctrl+B` `c` | 新建 Agent 标签页 |
| `Ctrl+B` `n` / `p` | 下一个 / 上一个标签 |
| `Ctrl+B` `方向键` | 切换窗格 |
| `Ctrl+B` `z` | 编辑器全屏 |
| `Ctrl+B` `1-9` | 跳转标签 |
| `Ctrl+F` | 终端内查找 |
| `Ctrl+Shift+C/V` | 终端复制 / 粘贴 |
| `Ctrl+P` / `Ctrl+K` | 快速打开文件 / 命令面板 |
| `Ctrl+S` | 保存编辑中的文件 |
| `?` | 快捷键帮助 |

## 状态是怎么来的

PTY 层能拿到的信息只有四层，按可信度合并：

| 层 | 来源 | 用途 |
| --- | --- | --- |
| L1 | OSC 7501 | Agent 自报 `state` / `task`，最准（demo agent 支持） |
| L2 | OSC 133 | shell integration 的命令开始/结束/退出码 |
| L3 | 输出活跃度 + 静默 | 兜底：持续输出 = 运行中，静默 > 45s = 空闲 |
| L4 | OSC 0/2 标题、确认提示正则 | 补充当前任务、等待确认 |

`blocked` 判定刻意保守：静默超过 45 秒且尾部出现 `[y/N]`、`Allow` 等模式才升级为红色「需要你」。**token 消耗与工具调用明细在 PTY 层拿不到**，当前版本不提供；要拿到需要给 Agent 套一层发 OSC 7501 的包装脚本。

## 架构

```
Browser (React + xterm.js + CodeMirror)
   │  HTTP REST：工作区 / 会话 / 文件 / Git / 布局
   │  WebSocket：PTY 字节流、会话状态事件
   ▼
Node.js server (Linux / macOS / Windows)
   ├── node-pty × N        每个会话一个 PTY
   ├── @xterm/headless     服务端无头终端，重连时序列化 ANSI 快照
   ├── status tracker      OSC 扫描 + 活跃度 + 确认提示
   ├── files / git         路径 realpath 校验、porcelain v2、args 数组
   └── JSON state          工作区、布局、会话元信息（默认 ~/.local/state/hive）
```

关键实现：

- **快照重连**：服务端维护 `@xterm/headless`，attach 时用 `@xterm/addon-serialize` 输出 ANSI，客户端 `reset()` 后写入，再接收实时字节。比原始字节回放可靠，不会从半个转义序列中间开始。
- **PTY 在服务端**：浏览器断开关闭 WebSocket，PTY 继续跑，输出进 2 MB 环形缓冲。
- **路径安全**：所有文件 API 先 `realpath`，再判断是否落在已注册工作区内，不做字符串前缀比较。
- **Git 安全**：`LANG=C`、`--no-optional-locks`、`GIT_LITERAL_PATHSPECS`、路径走 stdin + NUL 分隔、commit 走 `-F -`，从不拼 shell 字符串。
- **布局持久化**：服务端保存 tabs / split 树 / 比例 / 会话绑定；跨设备打开会先 reconcile 已失效的会话。

## 与 `TECH_DESIGN.md` 的关系

`TECH_DESIGN.md` v3 的最终形态是 **GPUI 客户端 + Rust agentd + SSH 二进制协议**。这一版**没有**照那个架构实现，原因很直接：

1. 当前环境没有 Rust / GPUI 工具链，先要「做一版看看效果」；
2. 交互层（分屏、拖拽、编辑器、状态语义）用 Web 迭代最快，PRD 的「自研路线」也把 Node + WebSocket + React + xterm.js 列为可行起点；
3. `TECH_DESIGN.md` 里真正值钱的部分——PTY 生命周期、OSC 状态聚合、快照重连、路径/Git 安全规则——已经在这一版里跑通，后续可以迁移到 Rust 内核而不推翻产品决策。

明确未实现/未对齐的部分：

- 没有 alacritty `Processor` / `Term` 引擎，终端渲染是 xterm.js；
- 没有 GPUI 桌面壳、没有 `ssh -W` 二进制协议，远程走浏览器 + SSH 端口转发；
- 服务端是 Node，不是 musl 静态 `agentd`，目标机需要 Node 20+。

## 已知限制

- **服务端重启不保留 PTY**：客户端断开不影响 Agent；但服务端进程重启后，会话变成离线记录，可一键重启命令（布局和名称保留）。
- **多客户端尺寸**：同一会话多个观察者时，PTY 尺寸以最后一次 resize 为准。
- **编辑器单文件**：一次只开一个文件/一个 diff；没有编辑器 tab 组。
- **无账号体系**：单 token；token 泄露等于全部权限。不要监听公网地址。
- **Windows 演示 shell**：默认用系统 PowerShell；ConPTY 下部分 TUI 的鼠标模式支持有限，生产建议在 Linux 上跑。

## 开发

```bash
pnpm dev          # 服务端 watch + Vite dev server
pnpm typecheck    # tsc
pnpm build        # 产物在 web/dist
pnpm test         # 单元测试（node:test）
pnpm screenshot   # 用本机 Edge 生成 docs/overview.png
```

目录：

```
server/        HTTP / WS / PTY / 状态 / 文件 / Git / 持久化
shared/        前后端共享类型
src/           React 客户端（store、组件、样式）
scripts/       demo agent、seed、截图
web/dist/      构建产物
```

## 下一步（按 PRD 优先级）

- **P0 收尾**：服务端 crash recovery、PTY 尺寸/流控、Linux 上的真实 `claude` / `codex` / `vim` / `htop` 回归。
- **P1**：pane 拖拽换位/四边分屏、布局跨设备恢复的边界、Agent `currentTask` 更细粒度。
- **P2**：编辑器 E2（撤销栈、IME、并排 diff E3）、文件树多选、Git hunk 级暂存。
- **P3**：多主机管理、TLS、systemd `--user` 自启、可选桌面壳（Tauri / Electron）。

## License

MIT。演示脚本与 UI 都是原创；xterm.js、CodeMirror、React 等依赖遵循各自许可证。
