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

### 3.2 SFTP 拖拽上传/下载（2026-10-30 记录，2026-11-06 实现）

目标：SSH 工作区打开远程目录时，文件可以在 Windows 资源管理器与 FILES 之间直接拖拽，不新增组件或服务端：

- **上传**：从 Windows 资源管理器拖动本地文件/文件夹到 FILES 的某个远程目录行/目录区域，文件通过现有 SSH 连接的 SFTP 写入该目录；拖到文件行时落到其父目录。同名目标弹出 **覆盖 / 跳过已有 / 取消**。
- **下载**：从 FILES/GIT 拖动远程文件/文件夹出应用窗口，落到资源管理器/桌面/任意文件夹，文件下载到用户实际放下的位置；目标位置由操作系统选择，CobDeck 不预设下载目录。
- **传输路径**：复用现有 SSH/SFTP（`RemoteFs`）和 Windows OLE 拖放 / `CF_HDROP` 能力；不引入新的常驻服务、传输守护进程或第三方组件。实现见 `apps/desktop/src/drag_out.rs`（shell 数据对象 + `IDropSource` + `DoDragDrop`）与 `apps/desktop/src/app/transfers.rs`（传输队列）。
- **已覆盖**：悬停目录高亮与精确落点、重名覆盖确认、流式进度与逐项取消、单文件失败不阻断其他文件、断线/权限错误显示在传输行、暂存目录延迟清理（投放后 30 分钟；启动时清理超过 24 小时）以及递归目录。
- **拖出方式**：远程内容先完整下载到 `%TEMP%/<slug>-drag/` 下的暂存目录，再把本地路径交给 OLE；按住鼠标期间下载，松开或 `Esc` 即取消。没有采用虚拟文件流。
- **范围与限制**：Windows 优先，macOS/Linux 的拖出 API 未实现；递归传输跳过符号链接；超大目录需要等待完整下载后才能投放。

### 3.3 SSH 窗口模型与远程工作区（2026-10-31 确认）

SSH 连接不再往当前本地工作区插入 tab。连接成功后打开一个**独立的远程窗口**，窗口绑定一个 `user@host:port`：

- **启动恢复上次场景**（`last-session.json`）：上次最后激活的是本地窗口就恢复本地工作区；上次是远程窗口就用该主机的已保存凭据自动重连，并直接打开它上次 active 的远程 workspace，不再先显示 local。重连期间是一个可取消的加载层；没有保存凭据或连接失败时回退到本地窗口并打开预填的 SSH 表单；
- 一个窗口不可能同时是本地和远程，与 VS Code 的 Remote 窗口一致；想留在本地就取消启动恢复或继续用原来的本地窗口；
- 状态栏 SSH 按钮先打开**远程主机快速选择**（已保存主机、`Connect to Host…`；远程窗口内还有 `Open Local Window…`）。有已保存凭据的主机点击即重连，否则打开表单补密码/口令；
- SSH 用户名默认 `root`，用户仍可改成任意账号或从已保存会话带入；
- 连接成功后优先复用该主机上次 active 的远程 workspace；主机还没有工作区时，才用登录 shell 的 `pwd`（即 `~`）作为远程 workspace，不弹出文件夹选择器。只有该目录无法通过 SFTP 规范化时才回退到**远程文件夹选择器**。侧栏 `+` 或窗口中央的 `打开远程目录…` 仍可打开其他目录；
- 确认文件夹后复用打开窗口的那条 SSH 连接作为第一个 tab（不额外建连）；如果选中的目录与登录目录不同，向 shell 写入一行 `cd` 进入该目录；
- 远程窗口的侧栏工作区是远程绝对路径，按连接持久化到 `remote/<user>@<host>-<port>/state.json`（`layouts.json` 同目录）；
- 在远程窗口点 `+` 新建工作区时，输入路径会异步列出服务器上的子目录，点击补全/下钻；`打开` 先用 SFTP `canonicalize` + 目录校验，再把规范路径加为 workspace；
- 远程 tab/分屏各自建立一条 SSH 连接（复用窗口的连接凭据）；新 tab 进入当前 workspace 根，分屏进入源 pane 当前 shell 的目录（必要时写一行 `cd`）；不共用一条连接承载多个交互 shell，因为 agent 进程探测依赖“一个连接只有一个登录 shell”的 sshd 进程树；
- 启动恢复远程场景时，用已保存凭据重连并打开该主机上次 active 的 workspace；远程 tab/分屏布局不逐 pane 恢复（每个 workspace 打开一个新的 Shell tab），其他 workspace 按需连接；
- 本地 `layouts.json` 中遗留的 SSH pane 不再在本地窗口恢复，避免重新引入本地/远程混用。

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
| 本地 ↔ 远程文件拖拽上传/下载（新增目标，2026-10-30） | ✅ 2026-11-06 实现（Windows）；见 3.2 |
| 远程 Linux 访问 | ✅ 直接 SSH（远端 Linux 是运行环境，不是自研 VT 服务端） |
| 鉴权与网络安全 | ✅ SSH known_hosts + 加密凭据；无 HTTP token（自研服务端已放弃） |
| 跨设备布局恢复 | ⛔ 服务端同步已放弃；保留本地 `layouts.json` / `workspace-state.json` |
| Server 端 Agent 进程管理 | ⛔ 不适用；Agent 是 SSH/本地 PTY 里的 CLI 进程。放弃的是双 VT Server，不是远端机器 |

## 5. 仍待确认 / 待办

- **文件路径拖拽到终端/Agent 输入区**：已实现（FILES/GIT → 任意终端 pane，本地/远程分别解析为绝对路径并按目标 shell 引用；拖拽只传路径，不移动/复制文件）。终端 pane 就是 PRD 所说的“输入区”，不另做拖拽目标。
- **Agent 状态粒度**（已确认 2026-10-29；2026-11-01 补充）：**不做 token 消耗、工具调用历史**。**Agent 归属只认进程**：本地 pane 的后代进程树、SSH pane 的远端 `ps` 探测；用户在终端输入的命令不产生 Agent 徽标。状态来源参考 Herdr：进程归属 + 屏幕清单（`cob-agent::detect`，内置 Claude Code / Codex / Gemini / OpenCode / Cursor / Amp 规则）+ 集成上报（OSC 7501）；屏幕上的可见审批 UI 可覆盖非 blocked 的集成状态。实现与缺口见 [AGENT-STATUS.md](AGENT-STATUS.md)。
- **独立 Agent 对话/输入 pane**（已确认 2026-10-29）：**不需要**。产品目的是执行系统命令或运行 Agent CLI，终端 tab/分屏 + 每 pane 独立 PTY 就是对话交互区；不再做专用 composer/chat pane。
- **侧栏是 Agent 监控面板**（已确认 2026-10-31）：工作区展开后默认只列出带 Agent 的会话，普通终端 pane 不显示（与 Herdr 的监控视图一致）；Agent 行的标题优先使用 Agent 发布的会话主题（去掉 `✳` / `◐` / `⠋` 等状态符号），没有主题时显示 Agent 名称（如 `Claude Code`），绝不退回 shell 名（`Windows PowerShell` 等）。在工作区标题右键可切换 **显示终端**，开关按工作区写入 `state.json`，默认关闭。终端本身仍通过 tab/分屏正常使用，不因侧栏隐藏而失去入口。
- **Tab 默认标题是数字**（已确认 2026-10-31）：新建本地/SSH tab 的默认标题取当前工作区最小的空闲正整数（`1`、`2`、`3`…），与 Herdr 一致；用户重命名后保留自定义标题。shell 名/SSH 主机名只作为 pane 自身标题，不再占用 tab 名。
- **文件全屏**：已支持；其余 PRD P2/P3 项按本地持久化处理，跨设备同步不做。
- **Ghostty 级终端质量**（已确认方向，不是 Explorer 对齐）：DEC 2026 同步输出、soft-wrap reflow / ConPTY 语义、高速输出 + 连续 resize 回归。架构不回到 Linux VT Server。详见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P8 与 [RESIZE.md](RESIZE.md)。

## 6. 重构守则（不可丢）

1. **终端契约**：一个会话一个 `Terminal`，只有 actor 线程持有 VT；UI 不解析 ANSI、不重放字节、不保留第二份网格。远程 Linux 上不得再维护第二份 headless VT 或 ANSI 快照。
2. **本地/远程同构**：文件、Git、搜索、编辑器、Agent 发现/启动在 SSH 窗口内与本地窗口行为一致；远程降级必须显式可见。窗口之间不做混合：本地窗口只有本地 pane，远程窗口只有该主机的远程 pane。
3. **Agent 工作流优先**：多工作区、多 Agent、状态可见、远程可用，比“长得像 VS Code”更重要。VS Code 对齐是手段，不是产品目标。
4. **路径传递低摩擦**：拖拽/插入路径到 Agent 输入区是产品差异点，不能因重构丢失。
5. **输入路由**：终端聚焦时裸 `Ctrl+字母` 交给 shell；应用快捷键不抢占 readline 键位。
6. **持久化不退化**：workspace、layout、open editors、SCM 折叠/选择等本地状态可恢复。
7. **性能重构不改变语义**：P6 的虚拟化/渲染隔离只能改变“怎么画”，不能改变会话状态、选择、焦点、终端字节流。

## 7. 变更流程

- 新功能或重构先对照 [PRD.md](PRD.md) 与本文。
- 如果会改变产品意图或已确认架构决策，先更新本文并记录日期与理由，再改代码。
- 如果 PRD 与当前架构冲突（例如 Server/浏览器条目），以第 3 节为准，并在 PRD 映射表中标注“不适用/已放弃”。
