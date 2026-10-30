# 产品定位与重构约束

更新于 2026-10-30。

## 1. 需求来源

- 原始 PRD：[PRD.md](PRD.md)（从 `D:\workspace\hive-desk\PRD.md` 原样复制，87 行）。
- 本文记录**已确认的产品意图、架构取舍、不可丢的语义和重构守则**。
- 两者冲突时，以本文的“已确认架构决策”为准；PRD 保留为历史背景和功能来源。

## 2. 产品目标

> Windows 开发者在原生工作台中，直接使用远程 Linux 服务器上的 Claude Code 等 CLI Agent 编程。服务器可能没有图形环境，只有终端。

远程不是附加能力，而是核心场景。产品不是“一个终端模拟器 + 文件树”，而是**以 Agent 会话为中心的工作台**：

- 多工作区；每个工作区多个 Agent/终端会话；
- 每个会话独立 PTY，终端输出与输入可回传；
- Agent 状态可见（工作中 / 等待确认 / 出错 / 耗时等）；
- 文件列表、Git 变更、文件内容查看与全屏；
- 低摩擦地把文件路径传给 Agent；
- 本地与远程文件可以直接拖拽上传/下载；
- tab/pane 可调整大小；
- 安全地访问远程 Linux；
- 布局与会话状态可恢复。

## 3. 已确认架构决策（2026-10-29）

**最终实现方式：原生单进程 + 直接 SSH。**

已确认放弃：

- **带 VT / ANSI 快照 / WebSocket 的自研 Linux Server**（见下方 2026-10-29 复评）；
- 浏览器 / 桌面壳前端；
- WebSocket + REST 服务端通信；
- 服务端 Agent 进程管理、状态聚合与崩溃恢复；
- 跨设备布局/状态同步。

当前落点：

- 原生 Rust + GPUI，单进程；
- 本地 PTY（`portable-pty`）与 SSH PTY（`russh`）；
- 每个会话一个 actor 线程，UI 只消费不可变 `Frame`；
- 远程 shell、文件（SFTP）、Git（`git -C`）、搜索、Agent 发现/启动都通过同一个 SSH 连接的控制通道完成；
- 远程与本地必须同构，远程不能成为二等公民；
- 安全边界是 SSH：known_hosts 校验、密码/私钥、DPAPI 加密保存凭据；没有 HTTP 鉴权层。

取舍理由：

- 旧 Web 方案存在浏览器 xterm.js 与服务端 headless 两个 VT，高速输出 + resize 会交错重放；
- 原生单 actor 从架构上消除第二个 VT、ANSI 重放和断线快照；
- 用户的远程环境已经提供 SSH，无需再部署服务端；
- 减少运行时（无 Node/浏览器/WebView）和部署面。

### 3.1 复评：Linux Server 与 Ghostty 级终端（2026-10-29）

对照目标是 Ghostty：窗口尺寸连续变化、AI CLI 仍在高速输出时，画面不重复、不错位、不因快照重放变乱。对照实现是 Ghostty 源码（单份 `Terminal`、IO 线程独占写网格、渲染线程短拷贝后 GPU 绘制、列宽变化做 soft-wrap reflow、支持 DEC 2026），不是 PRD 第 3 节的 Web+Server。

**放弃的是双 VT 服务端，不是「远程不能有 Linux」。** 远程 Linux 仍是核心场景：PTY、文件系统、`git -C`、Agent CLI 都跑在那台机器上。本机通过 SSH 直连即可；远端真正需要的 PTY 服务已经是 OpenSSH，不必再部署一层自研 Server。

Ghostty 本身也没有会话服务端。远程用法是本机模拟器里跑 `ssh`：字节和 window-change 过网络，**网格、reflow、绘制全在本地**。PRD 的 Linux Server（Agent 托管、headless VT、WebSocket 转发、跨设备布局）解决的是另一类产品形态；旧版把第二份 VT 放在 Server 上，才导致拖动窗口时 AI 输出交错重放。

因此：

- 不恢复「服务端再解析 ANSI / 序列化快照 / 前端 `reset()` 重放」；
- 即使将来为浏览器或崩溃恢复加进程托管，Server 也只能是 dumb PTY 管道，VT 仍只在原生进程里——那只是自运维的 SSH，对「拖动不乱」没有加分；
- 向 Ghostty 看齐走本机终端质量，见第 5 节与 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) 的 P8，不走架构回退。

### 3.2 SFTP 拖拽上传/下载（2026-10-30 记录，未实现）

目标：SSH 工作区打开远程目录时，文件可以在 Windows 资源管理器与 FILES 之间直接拖拽，不新增组件或服务端：

- **上传**：从 Windows 资源管理器拖动本地文件到 FILES 的某个远程目录行/目录区域，文件通过现有 SSH 连接的 SFTP 写入该目录；拖到文件行时落到其父目录。
- **下载**：从 FILES 拖动远程文件出应用窗口，落到资源管理器/桌面/任意文件夹，文件下载到用户实际放下的位置；目标位置由操作系统选择，CobDeck 不预设下载目录。
- **传输路径**：复用现有 SSH/SFTP（`RemoteFs`）和 Windows OLE 拖放 / `CF_HDROP` 能力；不引入新的常驻服务、传输守护进程或第三方组件。
- **需要覆盖**：目标目录高亮、重名覆盖确认、进度/取消、单文件失败不阻断其他文件、断线/权限错误可见、临时文件清理。
- **当前差距**：本地文件拖入窗口目前只会按“当前选中的远程目录”上传，不能精确落到悬停目录；远程文件拖出窗口尚未实现。拖出需要把远程内容先落到本地临时文件再交给 OLE 拖放，或使用虚拟文件流；具体方案未定。
- **范围**：Windows 优先；macOS/Linux 的拖出 API 后续再评估。

## 4. PRD 映射

| PRD 需求 | 当前状态 |
| --- | --- |
| 多工作区 | ✅ 本地/SSH 工作区 |
| 每个工作区多个 Agent 会话 | ✅ 终端 tab/递归 split |
| Agent 状态跟踪 | ✅ 屏幕清单（Claude Code / Codex / Gemini / OpenCode / Cursor / Amp）+ OSC 7501/133 + 启发式；已确认不做 token/工具调用历史 |
| Agent 对话交互区 tab/pane | ✅ 已确认终端即交互区：每个 pane 独立 PTY + tab/分屏；不做专用输入 pane |
| 区域大小可调整 | ✅ 终端 split、侧栏/编辑器/右侧栏宽度 |
| 终端命令 / 独立 PTY | ✅ 本地与 SSH |
| 文件列表 / Git 变更 / 点击查看 | ✅ FILES / GIT / 编辑器 |
| 文件内容全屏 | ✅ 编辑器全屏 |
| 文件路径拖拽到输入区 | ✅ FILES/GIT 拖到终端 pane 插入绝对路径（多选空格分隔、按目标 shell 引号）；拖拽不移动文件 |
| 本地 ↔ 远程文件拖拽上传/下载（新增目标，2026-10-30） | ⏳ 已记录，未实现；见 3.2 |
| 远程 Linux 访问 | ✅ 直接 SSH（远端 Linux 是运行环境，不是自研 VT 服务端） |
| 鉴权与网络安全 | ✅ SSH known_hosts + 加密凭据；无 HTTP token（自研服务端已放弃） |
| 跨设备布局恢复 | ⛔ 服务端同步已放弃；保留本地 `layouts.json` / `workspace-state.json` |
| Server 端 Agent 进程管理 | ⛔ 不适用；Agent 是 SSH/本地 PTY 里的 CLI 进程。放弃的是双 VT Server，不是远端机器 |

## 5. 仍待确认 / 待办

- **文件路径拖拽到终端/Agent 输入区**：已实现（FILES/GIT → 任意终端 pane，本地/远程分别解析为绝对路径并按目标 shell 引用；拖拽只传路径，不移动/复制文件）。终端 pane 就是 PRD 所说的“输入区”，不另做拖拽目标。
- **Agent 状态粒度**（已确认 2026-10-29）：**不做 token 消耗、工具调用历史**。状态来源参考 Herdr：前台进程识别（CobDeck 目前用启动命令识别，见待办）、屏幕清单（`cob-agent::detect`，内置 Claude Code / Codex / Gemini / OpenCode / Cursor / Amp 规则）、集成上报（OSC 7501）三层；屏幕上的可见审批 UI 可覆盖非 blocked 的集成状态。实现与缺口见 [AGENT-STATUS.md](AGENT-STATUS.md)。
- **独立 Agent 对话/输入 pane**（已确认 2026-10-29）：**不需要**。产品目的是执行系统命令或运行 Agent CLI，终端 tab/分屏 + 每 pane 独立 PTY 就是对话交互区；不再做专用 composer/chat pane。
- **文件全屏**：已支持；其余 PRD P2/P3 项按本地持久化处理，跨设备同步不做。
- **Ghostty 级终端质量**（已确认方向，不是 Explorer 对齐）：DEC 2026 同步输出、soft-wrap reflow / ConPTY 语义、高速输出 + 连续 resize 回归。架构不回到 Linux VT Server。详见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P8 与 [RESIZE.md](RESIZE.md)。

## 6. 重构守则（不可丢）

1. **终端契约**：一个会话一个 `Terminal`，只有 actor 线程持有 VT；UI 不解析 ANSI、不重放字节、不保留第二份网格。远程 Linux 上不得再维护第二份 headless VT 或 ANSI 快照。
2. **本地/远程同构**：文件、Git、搜索、编辑器、Agent 发现/启动在 SSH 下与本地行为一致；远程降级必须显式可见。
3. **Agent 工作流优先**：多工作区、多 Agent、状态可见、远程可用，比“长得像 VS Code”更重要。VS Code 对齐是手段，不是产品目标。
4. **路径传递低摩擦**：拖拽/插入路径到 Agent 输入区是产品差异点，不能因重构丢失。
5. **输入路由**：终端聚焦时裸 `Ctrl+字母` 交给 shell；应用快捷键不抢占 readline 键位。
6. **持久化不退化**：workspace、layout、open editors、search history、SCM 折叠/选择等本地状态可恢复。
7. **性能重构不改变语义**：P6 的虚拟化/渲染隔离只能改变“怎么画”，不能改变会话状态、选择、焦点、终端字节流。

## 7. 变更流程

- 新功能或重构先对照 [PRD.md](PRD.md) 与本文。
- 如果会改变产品意图或已确认架构决策，先更新本文并记录日期与理由，再改代码。
- 如果 PRD 与当前架构冲突（例如 Server/浏览器条目），以第 3 节为准，并在 PRD 映射表中标注“不适用/已放弃”。
