# 本地工作区迁移到本地 Server 任务书

更新于 2026-12-29。状态：**本地默认走独立 server，真机与性能验收待完成**。

## 当前实现与回退

- D1、D2：桌面首次打开本地工作区时启动一个 `cobdeck-server --local`，各窗口共享进程、分别连接。Windows 用命名管道，Unix 用 Unix socket。桌面持有 stdin，退出后 server 收到 EOF 并清理会话。重连恢复布局和编辑缓冲，进程退出后原 shell 的内存状态无法恢复。
- D3、D5：本地控制凭据由桌面按 pane 授予，只有本地连接能传入受限字段。终端滚动、搜索、范围复制走 `terminal.view`，详见 [协议](SERVER-API.md)。调整窗口不会自动改变共享终端尺寸，可从终端菜单显式调整。
- D4：多窗口共享默认 Session，按 revision 提交布局，各窗口保留自己的选择、分组与 Dock。重连时先重新绑定脏编辑器，避免树快照覆盖未保存内容。
- D6：开发构建将两个程序放在一起，发布包随附版本化 server、校验文件及 ConPTY 依赖。路径与故障排查见 [桌面说明](../apps/desktop/README.md)。
- D7：在桌面状态根下使用独立的 `local-server` 与 `local-ui`。首次导入保留旧文件，备份和完成标记在 `local-server/state/migration-v1/`。已有 server 树优先，重复启动不会用旧布局覆盖它。若旧文件损坏，先备份状态根，修复报错文件后重试。
- 回退前先正常退出桌面并完整备份状态目录，再运行上一版读取原有的 `workspaces.json` 和 `layouts.json`。新版新增的布局不会反向写入旧格式。命令历史仍使用 `history/local.json`。

下文保留迁移前基线、决策候选与验收标准。

相关文档：

- [COBDECK-SERVER-PLAN.md](COBDECK-SERVER-PLAN.md)：§10 第 9 项、§12（目标架构与本地模式）、§49（Session/Workspace/Tab/Pane/Agent 层级）、§53–§54（本地边界）
- [SERVER-API.md](SERVER-API.md)：现有协议、RPC 与 DTO
- [SESSION-SERVER.md](SESSION-SERVER.md)：会话权威、稳定几何、快照+增量契约
- [ARCHITECTURE.md](ARCHITECTURE.md)：唯一 Terminal、Frame 与 resize 契约

目标读者：接手实现、评审或验收这项迁移的开发者。

---

## 1. 背景

迁移前 CobDeck 的本地工作区和远程 SSH 工作区是**两套运行形态**：

| 能力 | 远程工作区（SSH） | 本地工作区（桌面内置） |
| --- | --- | --- |
| 服务进程 | 远端 `cobdeck-server --daemon`，SSH 经 `--attach` 桥接 stdio | 无 server 进程，桌面进程内直接调用 core 库 |
| 文件 / 搜索 / Git | `ServerFs` + `cobdeck-server` RPC + 事件订阅 | `Backend::Local(NativeWorkspace)`、`cob_server_core::git` 直接调用 |
| 终端 | `session.create` + `spawn_projection` + `server_session.rs` 投影会话 | 每 pane 一个进程内 `SessionHost`，`create_embedded` 后用 `SessionHandle` |
| 布局 / Tab / Pane | server `tree.attach/tree.update`，权威在 `state/sessions/default.json` | 桌面 `layouts.json`，`persist_layouts` 写盘 |
| 工作区列表 | 远端 `tree` + 桌面缓存 | 桌面 `workspaces.json` |
| Agent 状态 | server `AgentHost` + `agent.changed` 推送 | 进程内 `SessionHost`/`AgentHost`，UI 直接消费 |
| Chat | server `chat` RPC | `cob_server_core::chat::Session::open` 直接调用 |
| 本地控制 CLI | — | 由桌面注入 `COBDECK_CONTROL_*` 环境变量到本地 shell |

带来的问题：

1. 同一个功能要在桌面维护“本地直接调用”和“远端 RPC”两条路径，`app.rs` 里存在大量 `is_remote()` / `Backend::Local` 分支。
2. 本地工作区状态（布局、终端、Agent）绑在桌面进程和窗口生命周期上，UI 并不轻量。
3. 本地和远端的会话语义持续漂移：自动 resize 与显式 resize、断线恢复、多客户端共享布局、窗口关闭后的进程存活等行为不一致。
4. server 已经具备的能力（统一 watcher、事件回放、Git 串行写、传输续传、会话回收）在本地无法复用。

## 2. 目标与非目标

### 2.1 总目标

本地工作区与远程工作区使用**同一套架构**：

```text
Desktop UI
   │  typed commands / immutable Frame / typed events
   ▼
Backend / cob-server-client
   │  NDJSON 协议、请求响应、订阅、重连、能力协商
   ├─ 远程：SSH exec stdio ──► cobdeck-server --attach ──► 远端 --daemon
   └─ 本地：本机 IPC/stdio ──► 本地 cobdeck-server 进程（同一份二进制与 Core）
```

- 本地由独立的 `cobdeck-server` 进程持有权威状态：已打开 workspace、文件 watcher/事件日志、Git 缓存与写队列、用户 Session 布局树、终端 PTY/VT 会话、Agent 状态。
- 桌面 UI 只做展示、输入/IME、主题、字体、本地显示偏好；通过 `cob-server-client` 与本地 server 通信，不再直接创建嵌入终端、直接挂本地 watcher、直接维护本地布局权威。
- 本地与远端共用 `cob-server-core`、`cob-server-protocol`、`cob-server-client`、`session_tree.rs`、`server_session.rs` 等实现，不新增第二套业务语义。
- 原有终端正确性契约不变：一个会话一个 PTY/一个 Terminal，UI 只消费不可变 Frame，字节不丢不重放。

### 2.2 非目标

- 不改造远端部署、SSH 传输、版本化二进制上传和远端升级流程。
- 不把本地 server 做成系统服务或跨桌面重启常驻（第一版本地 server 生命周期跟随桌面，具体见 D1）。
- 不引入多用户本地 Session、命名 Session 选择器（沿用默认 Session 首版）。
- 不修改终端几何/显式 resize 契约，不恢复“server 固定宽度 + client 可变宽度 reflow”的旧模式。
- 不要求把桌面侧边栏分组、工作区排序、窗口尺寸、主题字体等 UI 偏好迁到 server。
- 不承诺整机重启后恢复运行中的 Agent/终端进程。

### 2.3 完成定义（DoD）

满足以下全部条件才算完成：

1. 桌面本地窗口启动时连接本地 `cobdeck-server`，本地工作区的文件/搜索/Git/事件/终端/Agent/布局全部经协议读写；桌面进程内不再直接创建本地 PTY、直接挂本地文件 watcher、直接作为布局权威。
2. `Backend::Local` 直接文件/Git 调用、`SessionHost::create_embedded` 本地调用、本地 `persist_layouts` 作为权威的路径被移除或降级为只读缓存/迁移兼容代码。
3. 现有本地工作区数据（`workspaces.json`、`layouts.json`、历史记录等）在首次升级时可无损迁移且可回退。
4. 功能对齐清单（第 7 节）逐项通过；远程回归不受影响。
5. 自动化测试、真实窗口 smoke、性能和打包检查通过（第 9 节）。

## 3. 迁移前基线（代码定位）

| 领域 | 当前本地实现 | 当前远端的同类实现（可复用） |
| --- | --- | --- |
| 文件/搜索/Git 后端选择 | `apps/desktop/src/backend.rs` 的 `Backend::Local(NativeWorkspace)`；`backend/git.rs` 直接调用 `cob_server_core::git::*` | `Backend::Server(ServerFs)`；`apps/desktop/src/server_backend.rs` |
| 本地文件监控 | `app.rs` 的 `files_watcher` / `restart_files_watcher`，仅活跃 workspace 且右侧面板可见时启用 | `server_events.rs` 订阅 `files.changed` / `git.changed` |
| 终端会话 | `terminal_pane.rs`：`TerminalPane::new` 创建 `SessionHost::new()` 并 `create_embedded`；直接使用 `SessionHandle` 输入/自动 resize/滚动 | `terminal_pane.rs::begin_server_start` → `session_create` → `spawn_server_session` → `server_session.rs` 投影适配器 |
| Agent 状态 | 嵌入式 `SessionHost` 内 `AgentHost`；`TerminalViewEvent` 调用 `host.sync_embedded` | `server_session.rs` 通过 `AgentWatch` 消费 `agent.changed`，折入投影 SessionMeta |
| 布局/工作区 | `layout_store.rs`、`workspaces.json`、`DeckApp::persist_layouts`、`new_local_shell`、`restore_space_layout` | `app/session_tree.rs` 的 `Tree`：`tree.attach`、`tree.update(expected_revision)`、`tree.changed` |
| 多窗口/移交 | `pop_out_workspace`、`new_handover` 把活的 `Space`（含终端/编辑器）整体移交给新窗口 | 远端多窗口共享 server 默认 Session，使用 revision 冲突与未保存编辑器延迟应用（`session_tree.rs` 的 `deferred`） |
| Chat | `chat_pane/transport.rs`：`Backend::Local` 直接 `cob_server_core::chat::Session::open` | 同一文件 `Backend::Server` 分支走 `chat` RPC（`METHOD_CHAT`） |
| 本地控制 CLI | `terminal_pane.rs` 通过 `SessionConfig.env` 注入 `COBDECK_CONTROL_ENDPOINT/TOKEN/PANE_ID/EXE`；`control/mod.rs` 在桌面窗口侧处理 whoami/list/focus 等 | 远端无此环境变量与桌面控制面 |
| 布局校验/持久化 | 桌面 `LayoutStore::save_merged` 合并 `layouts.json` | `crates/cob-server-core/src/manager.rs` 的 `SessionState::update`；`workspace.rs` 的 `METHOD_TREE_*` dispose |

## 4. 目标架构

```text
                        ┌──────────── Desktop: cobdeck (GPUI) ────────────┐
                        │ UI：terminal / editor / diff / chat / files /   │
                        │     git / search / sidebar / dialogs            │
                        │       │ typed commands & immutable frames       │
                        │ Backend 统一接口（Local 与 Remote 都走 client）  │
                        │       │                                         │
                        │ cob-server-client（NDJSON、请求、订阅、重连）     │
                        │ cob-server-bootstrap（仅远端部署/启动）           │
                        └───────┼───────────────────────────────┬─────────┘
                                │                               │
                  本机 IPC / stdio                        SSH exec stdio
                                │                               │
                                ▼                               ▼
                    ┌──────────────────┐          ┌───────────────────────────┐
                    │ 本地 cobdeck-server│          │ 远端 cobdeck-server        │
                    │  --daemon / --attach│          │  --attach ──► --daemon     │
                    │  (同一 Core/协议)  │          │  (同一 Core/协议)          │
                    └──────────────────┘          └───────────────────────────┘
                                └──────────────┬───────────────────────────────┘
                                               ▼
                                      cob-server-core::Core
                        SessionManager.default ─► SessionState（布局树，default.json）
                                                ─► Inner.workspaces（watcher/事件/Git/chats）
                                                ─► SessionHost（PTY/VT/快照增量，AgentHost）
```

状态归属：

| 状态 | 归属 | 说明 |
| --- | --- | --- |
| 工作区运行时、文件 watcher、事件日志、Git 缓存/写队列、传输状态 | 本地 server | 与远端一致 |
| 用户 Session 布局（Tab/Split/Pane/active/zoomed）、工作区 attached 状态 | 本地 server | 持久化 `state/sessions/default.json` |
| 终端 PTY、权威 VT、Frame/delta、seq/generation、Agent 快照 | 本地 server | 不再由桌面进程内 `SessionHost` 持有 |
| 窗口、主题、字体、侧栏宽度、右侧面板显隐、侧边栏分组/排序 | 桌面 | 纯展示偏好，不进 server |
| 本地控制 CLI 的窗口路由（whoami/list/focus） | 桌面 | 需要与 server 会话的身份/环境对接，见 D3 |
| `prefs.json`、SSH 配置、known_hosts、更新检查 | 桌面 | 不变 |

## 5. 原始决策候选（采用方案见文首）

| 编号 | 议题 | 选项 | 建议 |
| --- | --- | --- | --- |
| D1 | 本地 server 进程生命周期 | A. 随桌面启动、最后一个窗口关闭/桌面退出时结束（app-owned）；B. 像远端 daemon 一样脱离桌面常驻 | 选 A（符合计划 §12.2 第一版）；实现上用父进程看护或 `--local` 生命周期参数，确保无孤儿进程 |
| D2 | 本地传输方式 | A. 直接连 Windows 命名管道 daemon（已有 `--daemon` 实现）；B. 桌面起 `--attach` 子进程走 stdio | 推荐 A + 桌面管理 daemon 启动；如果多窗口连接/生命周期原型复杂，B 可作为过度方案 |
| D3 | 本地控制 CLI 与 `COBDECK_CONTROL_*` 环境变量 | A. 扩展 `session.create` 可选 env/会话上下文（capability 门控）；B. 本地控制 token 不经环境变量，另设注入通道 | 倾向 A，但需评估远端不得接受任意环境变量的安全边界；至少协议要兼容旧 server（新字段缺省） |
| D4 | 多窗口/布局共享语义 | A. 本地多窗口与远端一样共享同一个默认 Session（同一份布局树）；B. 本地仍按窗口隔离工作区集合，仅把各自布局托管给 server | 倾向 A，但先确认“弹出到新窗口”的产品语义；若保留窗口独立 active workspace，需明确 server 快照如何投影到各窗口 |
| D5 | 终端功能对齐范围 | A. 补齐 scrollback 搜索与范围复制（扩协议或 server 返回历史/结果）；B. 第一版接受本地搜索/复制能力调整，后续再补 | 不能静默降级；若选 B 必须在产品验收中显式记录 |
| D6 | 本地 server 二进制形态 | A. 单独打包 `cobdeck-server.exe` 随安装包发布；B. 桌面与 server 共用入口/同包多角色 | 推荐 A，沿用远端“版本化二进制路径 + 校验”的经验；安装器与 `build.ps1 -Package` 同步更新 |
| D7 | 本地状态根与旧数据迁移 | A. 本地 server 使用桌面状态目录（`COBDECK_STATE_DIR` / 可执行文件旁 `.cobdeck`）；B. 使用 `~/.cobdeck` 独立目录 | 推荐 A，便于沿用 `COBDECK_STATE_DIR` 以及已有 `layouts.json`/`workspaces.json` 迁移；但要与远端目录布局解耦，避免误用同一目录 |

## 6. 工作分解

以下阶段按顺序推进；每个阶段结束都要可运行、可回退，不允许一次性删除旧路径后才验证。

### 阶段 0：决策与协议准备（约 2–3 天）

| 任务 | 内容 | 交付物 | 验收 |
| --- | --- | --- | --- |
| T0.1 | 评审并记录 D1–D7 决定，更新本任务书与 `COBDECK-SERVER-PLAN.md` | 决策记录 | 无悬空决策阻塞后续阶段 |
| T0.2 | 盘点本地/远端功能差异，补齐第 7 节对齐清单的“保留/延后/扩展协议”结论 | 对齐矩阵更新 | 产品/研发确认 |
| T0.3 | 协议扩展草案：`session.create` 可选 env 或受控上下文、本地终端搜索/复制接口（若选 A）、旧 server 能力协商与 JSON 兼容 | 协议字段/方法草案及兼容说明 | 旧版协议解析/回放测试用例明确 |
| T0.4 | 本地 server 生命周期与状态目录方案：启动命令、端点发现、单实例锁、退出时机、日志路径 | 简短设计记录 | 与 `apps/server` 现有 `--daemon/--attach` 行为一致或差异有说明 |
| T0.5 | 建立端到端测试基座：桌面测试中能启动隔离状态目录的本地 server（`--stdio` 或命名管道），供后续阶段使用 | 测试 helper 与 1 个连通性测试 | `cargo test -p cobdeck` 可控运行；不杀主进程（遵守 AGENTS.md 进程规则） |

**退出条件**：决策冻结，协议/生命周期方案评审通过，测试基座可连本地真实 `cobdeck-server`。

### 阶段 1：本地 server 启动与文件/搜索/Git/事件切换（约 4–6 天）

| 任务 | 内容 | 涉及文件（初步） | 验收 |
| --- | --- | --- | --- |
| T1.1 | 桌面启动/连接本地 server：使用桌面状态目录，复用 `cob-server-client::Client`；本地窗口持有与远端同类型的 client 连接；连接失败有明确 UI 错误/重试 | `apps/desktop/src/app.rs`、新增/复用本地连接模块、`apps/desktop/src/remote_server.rs` 类比 | 本地窗口启动即握手成功（`welcome`/`health`）；无孤儿进程 |
| T1.2 | 本地窗口的 `Backend` 从 `Local` 切换到 `Server(ServerFs)`；`workspace.open` 负责本地工作区根目录打开 | `apps/desktop/src/backend.rs`、`server_backend.rs`、`app.rs` | 文件树、读写、创建、重命名、删除、回收站、编码/换行保留、etag 冲突等测试通过 |
| T1.3 | 删除/停用桌面本地 `files_watcher`，改用 `files.changed`/`git.changed` 订阅；保持“面板可见时刷新”的 UI 语义但由 server 事件驱动 | `app.rs`、`server_events.rs` | 外部改文件、内部保存、工作区切换都能刷新；不再出现双 watcher |
| T1.4 | 本地 Git 全部经 server RPC：状态/差异/日志/提交/分支/stage/discard/合并/推送等；本地 `Backend/git.rs` 的 `Local` 分支逐步移除 | `apps/desktop/src/backend/git.rs`、`diff_pane.rs`、`app/repository*`、`app/commit.rs` 等 | 本地 Git 回归测试；push 凭据/AskPass、超时、冲突提示与远端一致或差异有记录 |
| T1.5 | 本地外部文件/绝对路径：按远端“以父目录打开 workspace”模型统一；目录选择器、拖拽/粘贴、图片预览、reveal 等逐项验证 | `app.rs`、`editor.rs`、`backend.rs` 等 | 外部文件可打开、保存、重命名、删除；路径包含校验仍生效 |
| T1.6 | 搜索/Find 切 server：`files.search` / `files.find`，保留取消和超时行为 | `search_model.rs`、`tool_panel`、`backend.rs` | 搜索取消、上限、gitignore 等现有用例通过 |
| T1.7 | 旧 `Backend::Local` 文件/Git 直接调用清理或仅留迁移/测试用途 | `backend.rs`、`backend/git.rs` | 代码中无本地专属文件/Git 权威路径（除显式兼容） |

**退出条件**：本地工作区的文件、搜索、Git、事件已由本地 server 完整承载；终端和布局暂时仍走旧路径但可共存；本地/远端文件/Git 行为一致。

### 阶段 2：本地终端切换到投影会话（约 1–2 周）

| 任务 | 内容 | 涉及文件（初步） | 验收 |
| --- | --- | --- | --- |
| T2.1 | 本地 pane 创建路径改为 `session.create` → `spawn_server_session`（复用 `terminal_pane.rs::begin_server_start` 的通用部分），不再调用 `SessionHost::create_embedded` | `terminal_pane.rs`、`server_session.rs`、`app.rs` | 本地新 tab/pane 的 shell 由本地 server 创建；`session.list` 可见；重置/关闭行为正确 |
| T2.2 | 输入、粘贴（含 bracketed paste）、IME、鼠标、链接、拖拽、剪贴板等经 `SessionInput` 与投影命令；验证 `Win32 input mode` 与中文标点回归 | `terminal_pane.rs`、`server_session.rs`、`cob-term-gpui` | 本地终端交互与当前一致；现有终端契约测试通过 |
| T2.3 | resize 语义统一：投影会话走显式 `session.resize`，与 splitter 拖动 hold/coalesce/150ms settle 协同；确认 ConPTY 无回放/错位 | `terminal_pane.rs`、`server_session.rs`、`cob-session`、`cob-server-core/sessions.rs` | 拖动分屏/缩放/新建 tab 后 prompt 和 TUI 正常；旧 resize 回归用例通过 |
| T2.4 | 本地控制 CLI：实现 D3 方案，使本地 shell 仍能获得 `COBDECK_CONTROL_ENDPOINT/TOKEN/PANE_ID/EXE`（或等价通道）；`cobdeck ctl` 的 whoami/list/focus 与窗口路由正常 | `terminal_pane.rs`、`control/mod.rs`、`crates/cob-control-*`、协议 `session.create` | 本地 pane 内运行 CLI 协作测试通过；多窗口路由与焦点恢复正常 |
| T2.5 | 本地命令历史与 Agent：本地历史路径（`history/local.json`）保持可用；Agent 状态改走 `AgentWatch`/`agent.changed`；确认自定义 Agent/禁用列表配置是否需下发 server | `terminal_pane.rs`、`server_session.rs`、`app.rs`、`cob-agent` | Agent badge/状态、pending 交互、respond、seen 通过；历史建议正常 |
| T2.6 | 终端滚动与复制能力：按 D5 落定，若选 A 则扩展协议并实现 server 侧 scrollback 搜索/范围文本；UI 搜索面板与复制选区对齐；若选 B 记录降级项 | `server_session.rs`、`cob-server-protocol/session.rs`、`cob-server-core/sessions.rs`、`cob-term-gpui` | 搜索/复制验收用例通过或降级项被批准记录 |
| T2.7 | 关闭/退出语义：投影会话 `Kill` → `session.detach`；关闭 tab/工作区 → 按约定 `session.close`（与远端现有语义一致），确认无残留终端 | `terminal_pane.rs`、`server_session.rs`、`app.rs` | 关闭 pane/窗口后 `session.list` 与进程状态符合约定 |
| T2.8 | 移除本地 `SessionHost` 嵌入路径的使用（`create_embedded`、`sync_embedded` 仅保留测试/兼容或删除） | `terminal_pane.rs`、`crates/cob-server-core/src/sessions.rs` | 桌面不再直接创建本地 PTY |

**退出条件**：本地终端完全由本地 server 托管，UI 通过投影 Frame 渲染；输入、输出、resize、Agent、控制 CLI 与历史回归通过；性能基线达标（见第 9 节）。

### 阶段 3：本地工作区、布局与多窗口迁移（约 1–2 周）

| 任务 | 内容 | 涉及文件（初步） | 验收 |
| --- | --- | --- | --- |
| T3.1 | 本地窗口接入 `tree.attach`，建立与远端一致的 `Tree` 命令流（`SessionSnapshot` → `WorkspaceSnapshot` → `WorkspaceLayout`）；本地布局以 server 快照为权威 | `app.rs`、`app/session_tree.rs`、`layout_store.rs` | 本地窗口启动能显示 server 返回的工作区与布局；重启后一致 |
| T3.2 | 所有本地布局变更走 `tree.update`：tab 增删/重排/改名、split/ratio、active/zoomed、pane 类型与 `server_session` 身份、preview tab 规则；处理 `Conflict` 重拉快照 | `app.rs`、`app/session_tree.rs`、`layout_store.rs` | 布局操作正确同步；多连接/冲突不会覆盖他人改动 |
| T3.3 | 旧数据迁移：首次升级导入 `workspaces.json` / `layouts.json`（含本地 pane 记录、active workspace、preview tab 规则、remote 缓存边界）；保持幂等和备份；`layouts.json` 降级为缓存或删除 | `legacy_migration.rs`、`layout_store.rs`、`app.rs`、本地 server 启动脚本 | 用现有真实/构造数据升级后布局不丢；重复启动不重复导入；失败可回退 |
| T3.4 | 多窗口与 handover：实现 D4；处理 `pop_out_workspace`、窗口关闭、未保存编辑器、隐藏工作区、`last-session.json` 恢复；与远端 `deferred` 逻辑复用 | `app.rs`（`new_local_shell`、`new_handover`、`pop_out_workspace`、`restore_space_layout` 等）、`session_tree.rs` | 多窗口弹出/关闭/重开不丢编辑器内容、不重复启动终端；隐藏/恢复语义符合决策 |
| T3.5 | 工作区生命周期：本地 `workspace.open`/`tree.detachWorkspace`/关闭/重建；`prefs.json` 的 `workspace_session_idle_days` 同步 `tree.retention`；server 回收后本地 UI 的占位/重开行为 | `app.rs`、`prefs.rs`、本地 server 配置 | 本地关闭工作区、重新打开、TTL 回收场景通过；设置与 server 一致 |
| T3.6 | 删除桌面本地布局权威：`persist_layouts` 只保留 UI 显示偏好/缓存或仅保留迁移期只读；移除本地 `LayoutStore` 直接写权威路径 | `app.rs`、`layout_store.rs` | 本地布局只以 server 为准；旧文件不再被写入为权威 |

**退出条件**：本地工作区、Tab/Split/Pane、多窗口全部由本地 server 的默认 Session 管理；旧数据迁移与回退验证通过；本地与远端使用同一 `Tree` 逻辑。

### 阶段 4：生命周期、打包、清理与文档（约 3–5 天）

| 任务 | 内容 | 涉及文件（初步） | 验收 |
| --- | --- | --- | --- |
| T4.1 | 本地 server 生命周期：按 D1 实现桌面启动/退出管理、单实例锁、端点发现、异常重连；确保桌面退出/崩溃后无孤儿 daemon（或有明确清理策略） | 新增本地 server 管理模块、`apps/server/src/transport.rs`（如需 `--local` 行为）、`app.rs` | 启动/退出/重复启动/崩溃模拟测试通过；不影响用户其他进程 |
| T4.2 | 打包与安装：构建并随 Windows 安装包/便携包放置 `cobdeck-server.exe`；版本化路径、SHA-256 校验、更新时替换、旧版本清理；`build.ps1`、`installer.ps1`、`release-common.ps1` 调整 | `scripts/*.ps1`、`installer/`、`.github/workflows/`、`apps/desktop/src/remote_server.rs` 类比 | `-Package` 产物包含本地 server；安装/升级/回滚路径验证 |
| T4.3 | 状态目录与日志：本地 server 状态根（D7）、日志位置、诊断输出；`COBDECK_STATE_DIR` 与桌面一致；不污染远端 `~/.cobdeck` | `apps/server/src/state.rs`、`apps/desktop/src/prefs.rs`、新本地启动配置 | 隔离状态目录测试；日志可定位问题 |
| T4.4 | 清理旧路径：删除 `Backend::Local` 直接文件/Git 分支、`is_remote()` 中与本地专属相关的分叉、本地 watcher、`create_embedded` 本地调用、重复的本地 chat 直接分支（若 Chromium/Chat 也统一）；处理 `#[allow(dead_code)]` | `backend.rs`、`backend/git.rs`、`app.rs`、`terminal_pane.rs`、`chat_pane/transport.rs` 等 | 代码搜索无遗留本地权威实现；分层检查通过 |
| T4.5 | 文档更新：`SERVER-API.md` 新字段/方法；`COBDECK-SERVER-PLAN.md` 落地记录与本任务书状态；`apps/desktop/README.md` 说明本地 server 模式；更新相关架构文档 | `docs/*`、`apps/desktop/README.md` | 文档与实际行为一致；英文/中文按仓库约定 |

**退出条件**：本地 server 随安装包发布且生命周期可控；旧本地权威代码清理完成；全量测试与文档通过。

### 阶段 5：验收（贯穿，收尾 2–3 天）

- 按第 9 节验证矩阵逐项勾选，记录环境、命令、结果。
- 真实窗口手工/脚本化验收：本地新工作区、重启恢复、多窗口、拖拽分屏、终端/TUI/Agent、控制 CLI、文件外部编辑、Git 冲突。
- 性能对比与回退演练。

## 7. 功能对齐清单

| 功能 | 现状 | 目标/备注 | 验收 |
| --- | --- | --- | --- |
| 终端输入/IME/粘贴/鼠标/链接/选区 | 本地直接 `SessionHandle` | 投影会话 + `SessionInput` | 现有终端契约与 CJK/IME 回归通过 |
| 终端显式 resize/分屏拖动 | 本地自动 resize | `session.resize` + hold/coalesce/settle | `RESIZE.md` 场景通过 |
| 终端滚动回看 | 本地 actor 持有完整 scrollback | server 权威 VT + Frame/offset | 滚动位置与输出一致 |
| 终端内容搜索 | 本地 `SessionHandle::search` | 方案见 D5（协议扩展或记录降级） | 按决策验收 |
| 范围复制/剪贴板 | 本地 actor 生成文本 | 方案见 D5 | 按决策验收 |
| 命令历史建议 | 本地 `history/local.json` | 保持本地历史文件或映射到本地 server 会话；需确认写入方 | 建议行为一致 |
| Agent badge/状态/respond/seen | 嵌入式 AgentHost | server AgentHost + `AgentWatch` | 状态转换用例通过 |
| Chat pane（Codex/ACP） | 本地直接 `chat::Session` | 本地浏览器/桌面走本地 server `chat` RPC | 对话、恢复、额度查询正常 |
| 文件树/编辑器/图片/外部文件 | 本地 `NativeWorkspace`/绝对路径 | `ServerFs` + 父目录工作区模型 | 文件与外部文件测试通过 |
| 文件监控/刷新 | 桌面 `files_watcher` | server `files.changed` | 外部修改、内部保存、面板切换 |
| Git 面板/操作/推送 | 本地 core 直接调用 | server RPC + 事件 | 含冲突、合并/变基、push 凭据 |
| 布局 Tab/Split/active/zoom/预览 tab | 桌面 `layouts.json` | server `tree.update` | 双向同步与 revision 冲突 |
| 侧边栏分组/排序/工作区列表 | 桌面 `cob-workspace` + `workspaces.json` | 仍属桌面；需与 server workspace 映射 | 迁移后列表不丢、顺序保留 |
| 多窗口弹出/移交 | 桌面 `Space` 移交 | 按 D4 设计 | 无丢内容/重复进程 |
| 本地控制 CLI（`cobdeck ctl`） | 环境变量 + 桌面控制面 | 按 D3 设计 | whoami/list/focus/协作测试 |
| 主题/调色板 | 本地创建时传 palette | `session.set_palette` 下发 | 主题切换即时生效 |
| 退出/关闭 | 桌面进程结束即结束 | 按 D1；明确窗口关闭是否 detach/close | 与远端语义差异有记录 |

## 8. 数据迁移与兼容

1. **本地旧状态**：
   - `workspaces.json`：本地工作区条目、顺序、分组；映射为 server 的 `workspace.open` + `tree` 工作区快照；侧边栏分组仍留桌面。
   - `layouts.json`：按 workspace 转为 `WorkspaceLayout`（`Layout` + `PaneRecord`），终端 pane 无 `server_session` 时首次进入新本地 server 后创建新终端并写回身份；无法恢复的旧终端按远端“回收后重建”规则处理。
   - `history/local.json` 保留；命令历史继续由 UI 读取。
   - `last-session.json` / 窗口恢复：随 D4 调整。
   - Agent 持久化旧文件不迁移（server 的 `AgentHost` 启动时不读旧文件，按现有约定只覆写/删除新身份）。
2. **迁移实现要求**：
   - 只执行一次并记录版本/标记，重复启动幂等；
   - 迁移前备份旧 `workspaces.json` / `layouts.json`；
   - 任一步骤失败保留原文件与可重试路径，不覆盖用户数据；
   - 回退到旧版本桌面时旧文件仍在且可用（迁移期内旧文件不删除，直到确认稳定后另行清理）。
3. **server 状态目录**：本地 server 使用 D7 决定的目录，必要时把旧桌面状态作为输入，但不能读取/写入远端 `remote/<user>@<host>-<port>/` 目录。

## 9. 验证与性能门槛

### 本次验收记录（2026-12-29，Windows x64）

- 使用独立的 Cargo 输出目录与 `COBDECK_STATE_DIR`。`cargo test --workspace --no-fail-fast -- --test-threads=4` 通过 1,697 项，默认跳过 17 项。额外单独运行 `local_pane_creation_stress`，16 个窗格创建成功。该测试不衡量真实渲染或输入延迟。
- `apps/server/tests/local.rs` 使用真实子进程，覆盖单实例、独立连接、树广播与冲突、重启恢复、终端输入/搜索/复制/显式 resize、临时文件句柄回收。桌面测试 `local_tree_reconnect_keeps_dirty_editor_and_saves_over_new_ipc` 验证 server 退出后可通过新连接保存未提交的编辑。
- `scripts/check-layers.ps1`、`git diff --check` 通过。全量 rustfmt 检查仍有差异，改动前涉及 47 个文件，本次检查涉及 37 个，均在原有列表中。
- `scripts/build.ps1 -Release -Package` 与 `scripts/installer.ps1` 通过。检查 ZIP 完整性、包内 server SHA-256 与 ConPTY 文件。使用便携版连续启动两次，均连接本地 server、挂载 PowerShell，确认关闭窗口后子进程退出，再次启动恢复原工作区与 pane ID。
- 待验收：真实多窗口操作、CJK 输入和粘贴、真实 SSH 部署、真实 Agent、安装升级与回退演练，以及 §9.3 的性能对比。此次包使用已有 Linux x64/ARM64 远端资源，缺少 macOS 远端资源。安装包未签名、未安装。

### 9.1 自动化

```powershell
cargo fmt --all -- --check
cargo test -p cobdeck
cargo test -p cobdeck-server -p cob-server-core -p cob-server-protocol
cargo test -p cob-server-client
cargo test --workspace
.\scripts\check-layers.ps1
```

- 新增/修改阶段必须包含单测/集成测试；本地 server 相关至少覆盖：启动/退出/单实例/重连、文件与 Git RPC 往返、会话 create/attach/input/resize/detach/close/ack、布局 tree 冲突与广播、Agent 推送、迁移幂等。
- 进程类测试遵守仓库规则：仅按本次测试的精确 PID 清理，不按进程名杀进程；不触碰运行中的主 CobDeck 进程。
- 若改动发布/打包：`.\scripts\build.ps1 -Release -Package` 与 `.\scripts\installer.ps1` 相关检查。

### 9.2 真实窗口

使用 `scripts/ui.ps1` / `scripts/smoke.ps1`，在隔离 `COBDECK_STATE_DIR` 中验证：

- 首次启动本地 server、新建本地工作区和终端、输入输出、CJK 输入法、粘贴；
- 重启桌面恢复布局与终端；关闭窗口/退出后无残留本地 server（按 D1）；
- 多窗口弹出、关闭、再打开；未保存编辑器不丢；
- 文件外部修改刷新、Git 提交/推送、终端滚动搜索/复制；
- 本地控制 CLI 与多 Agent 协作命令；
- 远端 SSH 工作区回归（部署、连接、会话、布局）不受影响。

### 9.3 性能门槛（建议，最终数值在阶段 0 确认）

在典型开发机、本地 10 万行输出场景下，与迁移前对比：

- 键盘输入到回显的端到端延迟 p95 不劣于迁移前 + 2 ms；
- 高频输出时桌面 UI 线程帧预算不劣化（无新增长帧/掉帧）；
- 空闲本地 server CPU 与内存有记录且无持续增长；IPC/序列化开销在可接受范围（如整机 CPU 不高于迁移前 + 10%）；
- 本地 server 进程退出后端口/命名管道/锁清理干净。

## 10. 风险与回滚

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 终端投影功能回归（搜索/复制、resize、IME、CJK） | 高 | 阶段 2 先保留 feature flag 回退 embedded；补齐协议后再删除旧路径；专项回归与性能对比 |
| 多窗口/布局迁移破坏用户布局或编辑器内容 | 高 | 迁移前备份；未保存编辑器延迟应用（复用远端逻辑）；阶段 3 保留旧 `layouts.json` 只读回退；分步验证 |
| 本地 server 生命周期失控（孤儿进程/重复实例/锁残留） | 中高 | app-owned 生命周期 + 单实例锁 + 测试覆盖退出/崩溃/重连；精确 PID 清理测试 |
| 本地控制 CLI/协作功能失效 | 中 | D3 优先解决；阶段 2 先做端到端 `cobdeck ctl` 用例 |
| Git 推送/凭据在无控制台 daemon 环境下行为变化 | 中 | 复用远端 AskPass/超时实现；本地 Windows 实机验证 |
| 打包/签名/升级遗漏本地 server 二进制 | 中 | 阶段 4 在 `build.ps1 -Package` 与安装器测试中强制检查产物与 SHA-256 |
| 旧数据迁移错误或不可逆 | 高 | 幂等迁移、备份原文件、失败回退；保留旧格式读取至少一个版本 |
| 性能回退（JSON Frame 序列化/本机 IPC） | 中 | 先测基线；必要时对本地 transport 优化（但不得绕开协议语义或引入第二套权威）；阈值把关 |
| 阶段间共存导致双权威 | 中 | 每个领域一次只保留一个权威；feature flag 明确开关与默认值；每阶段删除对应旧路径 |

**回滚原则**：每个阶段通过配置/编译开关可回到旧实现，直到该阶段验收通过并完成全量回归；回滚不得破坏用户数据或正在运行的远端会话。

## 11. 交付物清单

1. 代码：本地 server 启动/连接、Backend 切换、终端投影、布局树接入、生命周期/打包、清理旧路径。
2. 测试：第 9 节自动化与真实窗口用例；必要的新测试 helper（隔离本地 server 启动）。
3. 数据迁移：`workspaces.json` / `layouts.json` 迁移与备份/回退机制。
4. 打包产物：Windows 安装包/便携包内的 `cobdeck-server`（版本化/校验）。
5. 文档更新：本任务书、`SERVER-API.md`、`COBDECK-SERVER-PLAN.md`、`apps/desktop/README.md` 及相关架构说明。
6. 验收记录：命令、环境、结果、未验证项（尤其真实多窗口/性能/真机环境）。

## 12. 排期建议

按 1 名熟悉代码的工程师估算（含自测与回归，不含跨团队等待）：

| 阶段 | 估算 | 可并行性 |
| --- | --- | --- |
| 阶段 0 决策与协议准备 | 2–3 天 | 可与阶段 1 的测试基座部分并行 |
| 阶段 1 文件/Git/搜索/事件切换 | 4–6 天 | 与阶段 2 的终端协议扩展部分并行（需先定 D3/D5） |
| 阶段 2 终端投影会话 | 1–2 周 | 依赖阶段 0/D3/D5 |
| 阶段 3 布局/多窗口迁移 | 1–2 周 | 依赖阶段 1 的 server 连接与阶段 2 终端身份 |
| 阶段 4 生命周期/打包/清理 | 3–5 天 | 部分可提前（打包/启动脚本） |
| 阶段 5 验收 | 2–3 天 | 收尾 |

总计约 **4–8 周**（MVP 2–4 周）。阶段 2、3 的功能对齐与多窗口语义是最大不确定性，建议先做阶段 1 作为最小可验证切片。

## 13. 附：关键文件索引

- 桌面入口与状态：`apps/desktop/src/app.rs`、`prefs.rs`、`layout_store.rs`、`legacy_migration.rs`
- 桌面文件/Git 后端：`backend.rs`、`backend/git.rs`、`server_backend.rs`、`diff_pane.rs`、`editor.rs`、`search_model.rs`
- 桌面终端/会话适配：`terminal_pane.rs`、`server_session.rs`、`crates/cob-term-gpui/`
- 桌面布局/事件/控制：`app/session_tree.rs`、`server_events.rs`、`control/mod.rs`
- 桌面 chat：`chat_pane/transport.rs`
- server 进程与传输：`apps/server/src/main.rs`、`transport.rs`、`lib.rs`、`state.rs`
- server core：`crates/cob-server-core/src/workspace.rs`、`manager.rs`、`sessions.rs`、`agents.rs`、`files.rs`、`git.rs`、`search.rs`、`chat/`
- 协议与客户端：`crates/cob-server-protocol/src/`、`crates/cob-server-client/src/`、`crates/cob-server-bootstrap/src/`
- 历史/设计：`docs/COBDECK-SERVER-PLAN.md`、`docs/SERVER-API.md`、`docs/SESSION-SERVER.md`、`docs/ARCHITECTURE.md`、`docs/RESIZE.md`
