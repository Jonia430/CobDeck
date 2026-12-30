# 架构

## 目标

1. **原生**：桌面进程开窗口，独立 server 进程开 PTY；没有本地 HTTP 服务、没有浏览器、没有 WebView。
2. **本地与远程同构**：桌面经本地 IPC 或 SSH 桥接同一套 [Server API](SERVER-API.md)。
3. **拖动窗口不重复/不串行**：终端状态只有一个写者；resize 与输出严格有序；UI 只画快照。
4. **可演进**：终端、会话、SSH、UI 分开，后续加 Agent 状态、文件树、Git 不碰终端正确性。

## 框架版本

GUI 框架使用官方 `gpui` 0.3.0（Zed 的 GPU 加速 UI 框架），经 `gpui-kit` 1.1（feature `gpui-pre`，沿用旧名）引入；入口为 `gpui_kit::application()`，`crates/cob-term-gpui` 直接依赖 `gpui =0.3.0`。2026-12-25 前曾使用 `gpui-fast` 0.1.19 分支，历史记录与当时的原因、回滚点见 [`GPUI-FAST.md`](GPUI-FAST.md)。

##  crate 边界

```text
apps/desktop (GPUI, Frame 投影、输入与编辑缓冲)
   ▼
cob-server-client ── 本地 IPC / SSH --attach
   ▼
apps/server + cob-server-core (工作区、文件、Git、Agent、Chat、布局)
   ▼
cob-session (每个会话唯一的 Terminal 写者)
   ├── portable-pty ── server 所在主机的 shell
   ▼
crates/cob-term-core  (pure)
   libghostty-vt VT + grid + reflow
```

- `cob-term-core` 不依赖 GPUI、不依赖 PTY/SSH，可单测。
- `cob-session` 不依赖 GPUI，只暴露 `SessionHandle` / `FrameSink` / `StreamPeer`。
- `cob-ssh` 不依赖窗口，只把 SSH 通道桥成 `StreamPeer`。
- `cob-theme` 只放显示数据：内置调色板、TOML 主题文档、派生与校验；不依赖 GPUI，内核四 crate 也不依赖它（`scripts/check-layers.ps1` 断言）。
- `apps/desktop` 不解析 ANSI，只消费 `Frame` 并编码按键。
- `cob-brand` 只放常量：产品名、slug、状态目录/环境变量/日志名；所有 crate 与 UI 从这一处取名。
- `cob-fsops` 只放本地 / SFTP 共用的文件语义：同路径 no-op、目录移入自身、目标已存在、etag 冲突判定、临时文件名；真正的 IO 仍留在 `cob-fs` / `cob-remote`，两边通过同一个 `FsOps` trait 决定。
- `cob-persist` 只放 JSON 状态的原子写（同目录临时文件 + fsync + rename），避免各存储各写一套。
- `cob-gitcmd` 只放 Git 命令构建与校验：同一个 `GitCommand` 渲染本地 argv 和远程 POSIX shell，路径 / 分支 / 修订在进入 shell 前校验；IO 与解析仍留在 `cob-git` / `scm.rs`。
- `cob-search::plan` 把同一组 `SearchOptions` 编译成本地 walker 参数与远程 grep 命令，远程输出也只在 `parse_remote` / `parse_grep_lines` 中解析。
- `cob-history` 只放 shell 命令历史模型（MRU 列表、大小写不敏感的前缀匹配、单条命令提醒），不依赖 GPUI/PTY；文件读写、按作用域（`history/local.json` 与 `history/<user>@<host>-<port>.json`）分文件和窗口合并由 `apps/desktop/src/command_history.rs` 负责，`TerminalView` 只维护输入行镜像和提醒状态，键仍是单一终端输入通道（不复制 grid、不重放 ANSI）。提醒是否可用由终端模式（备用屏幕/鼠标上报）和“Agent 界面是否在屏幕上”（屏幕清单证据，而不是进程树里是否有 Agent 进程）决定；`Tab` / `Shift+Tab` 直接交给 shell，`↑` / `↓` 和 `Esc` 不再由提醒层拦截，只有提示存在时裸 `→` 由 CobDeck 接受。

## 一个会话的数据流

```text
             ┌──────────────── session actor thread ────────────────┐
PTY reader ─►│ Feed::Bytes ─► Terminal::feed ─► grid/scrollback     │
SSH task   ─►│                              │                       │
             │                              ├─► TerminalOutput      │
             │                              │   (DSR/DA/OSC reply)  │
             │                              ▼                       │
             │                         frame throttle ─► FrameSink │
             └───────────────▲───────────────────────┬──────────────┘
                             │ Command::Resize       │ wake + latest Frame
                             │ Command::Write        ▼
                        SessionHandle ◄──────── UI (GPUI)
```

- `SessionHandle::write` / `resize` / `scroll` 只是往 actor 的 crossbeam 队列投递命令。
- actor 线程同时 `select!` 命令和字节；字节优先被处理，保证输出不会因为命令而丢失。
- 每 8 ms 最多发布一帧；快速输出时中间帧被覆盖，最新帧始终完整。滚动也走同一条节流路径，不额外分配快照。
- 输出队列是**有界**的（`FEED_CAPACITY` = 128 个 ≤64 KiB 的块）：actor 落后时读取线程阻塞在入队，反压顺着 PTY/SSH 回到程序本身，内存不会无界增长；字节仍然一个不丢（只是生产端变慢）。
- 会话结束发布最后一帧并发送 `SessionEvent::Exited`；`finish` 是幂等的，正常退出后再走到循环尾部也不会重复发布或被记成 killed。
- 会话元数据（标题、任务、状态）只存一份：`SessionHandle.meta` 互斥量里的 `SessionMeta`。`SessionEvent::Meta` 只是“已变化”通知，不携带快照；UI 收到后重新读 `SessionHandle::meta()`，不会落后于事件队列。
- 会话标题同样只有 `SessionMeta::title` 一个来源，由 `cob-agent::StatusTracker` 解析 OSC 0/2；`Frame` 与 `Terminal` 都不再保存标题副本。
- 主题切换通过 `SessionHandle::set_palette`（即 `Command::SetPalette`）进入 actor：颜色在 `cob-term-core` 构建 Frame 时解析并写进 cell，UI 只画 Frame，不会自己改单元格颜色。显示层把一次主题变更打包成 `TerminalStyle`（palette + font_family + font_size + padding + scrollbar_width），由 `TerminalView::apply_style` 一次性应用：它负责推 palette 给 actor 并在度量变化时让下一帧重测网格；`apply_style` 是唯一调用 `set_palette` 的地方。主题是纯显示数据：内核只认 `Palette`，不得依赖 `cob-theme`；扩展方案与边界见 [THEMING.md](THEMING.md)。渲染层每个窗口持有 `CobDeckApp.theme: Arc<ThemeSnapshot>`（调色板 + 度量 + 语法色的不可变快照，带 `revision`），`apply_theme` 是唯一替换入口；组件函数接收 `&ThemeSnapshot`，因此一帧不会混用两套主题。需要跨帧保存的装饰（FILES 行徽标、Git 状态、会话状态点）只存语义 `Tone` 或 `(tone, inherited)`，绘制时才解析成颜色，所以换主题只重绘、不重建行模型；Markdown 代码块与 diff 文本的 `[syntax]` token 同样在绘制时从快照取色。
- 交互组件只有一份实现，集中在 `apps/desktop/src/ui/kit/`：`row`（列表行的缩进/高度/选中/hover）、`button`（所有对话框、工具栏、dock rail、设置页按钮与开关）、`overlay`（遮罩、居中、Esc 键语义）、`tabs`（窗口/编辑器/设置页标签与关闭按钮）、`surface`（对话框卡片、浮动菜单）。feature 模块只传语义（状态、`Tone`、标签、回调），不写 hover/cursor/选中样式；`interaction_styling_lives_in_kit` 会扫描 `app/` 并拒绝回归。列表键盘语义由 `kit::RowKey`/`classify_key`/`RowNav` 定义一次，FILES、GIT、SEARCH 与 SSH 选择列表都调用同一个状态机（Enter/Space 激活、方向键/Home/End 移动、Menu 打开右键菜单），列表焦点由 `files_focus`/`git_focus`/`search_focus`/`ssh_picker_focus` 持有。
- 动效与材质只在显示层：`ui/motion.rs` 把主题的 `[motion]`（`MotionSpec`）映射为 GPUI 的入场/退场动画（`fade_in`/`rise_in`/抽屉滑入滑出），并汇总三条关闭条件——系统 `SPI_GETCLIENTAREAANIMATION`/`COBDECK_REDUCE_MOTION`、软件渲染器和 `FrameBudget` 的 P95 闸门（构造 P95 > 8 ms 时进程内粘滞关闭）。状态灯脉冲（`StatusMotion`）例外：它不随软件渲染关闭（无 GPU 的 Windows 虚拟机上的 Working 灯仍闪烁，只是采样步进 80 ms → 150 ms），只受“减少动画”与实测帧预算闸门约束；`ui/material.rs` 用 `BoxShadow` 表达两级 elevation（阴影色由 `ThemeSnapshot::shadow` 从主题背景推导）、输入框聚焦光圈、抽屉左投影，以及浮动表面的渐变 + 顶部高光。终端、编辑器/diff 正文与所有列表不参与动效，抽屉只动外层容器。主题目录的自动重载只在打开设置页时做一次目录指纹比较（`theme::reload_if_changed`），`COBDECK_THEME_DIR` 可覆盖目录。

## resize 的顺序契约

这是整个设计最关键的 20 行：

```text
UI 每帧:  Resize{cols,rows} → 命令队列（只保留最新 pending）

actor tick:
  1. 先消化已经到达的旧尺寸输出（最多 512 KiB）
  2. 未 HoldResize 时应用最新 pending：terminal.resize(cols, rows) → 网格 reflow
  3. terminal.resize 改变了尺寸 → pending_sync = true
  4. 尺寸稳定 150ms 且未 HoldPty → backend.resize(clamp(cols,20), rows)
     成功后 note_pty_resize()；程序 repaint 安静后 settle_post_resize_repaint()
     再做一次顶部可见性修复
  5. 发布帧

分割线拖动:
  App 开始: HoldResize(true) + HoldPty(true)
  App 结束: HoldResize(false) → 应用最新网格 → HoldPty(false) → 立即 flush PTY
  每次 Resize 刷新两个 hold 的计时；2s 无新 resize 时自动解除
```

要点：

- **先消化已到达的输出，再 resize**。旧尺寸下产生的字节按旧宽度解析，避免把半行按新宽度重新折行。
- **Resize 合并**：一次 tick 只应用最新尺寸；拖动经过很多宽度只 reflow 一次，PTY/SSH 只在尺寸稳定后收到一次最终尺寸。
- **分割线拖动冻结网格和 PTY**：拖动期间显示上一稳定尺寸（可裁切/留白），松手一次性 reflow。hold 每次 Resize 都会续期，不会因长拖动中途失效；没有 mouse-up 时由超时兜底。
- **网格 resize 与 PTY resize 在同一线程、同一顺序**。不存在“客户端已经变宽、服务端还在发旧宽度字节”的第二个模拟器。
- **不重放**。没有快照、没有 `reset()`、没有“把 ANSI 快照写给前端”。画面来自当前网格的完整帧。
- **不丢字节**。输出队列满时 PTY/SSH 反压，而不是丢包；UI 帧可以丢，字节不可以。

## Frame 契约

`Frame` 是一次完整、不可变的视口快照：

- `cols` / `rows`；
- 每个 cell 的字符、组合字符、fg/bg、粗体/斜体/下划线/删除线/反显/隐藏、宽字符标记；
- 光标位置、形状、可见性；
- display offset、history size、模式位；
- `generation` 单调递增。

标题不在 `Frame` 里：它属于会话元数据，见 `SessionMeta::title`。`row_text` / `visible_text` 会校验 cell 缓冲区长度，畸形帧返回空串而不是越界。

UI 不做增量 patch，也不假设两帧之间的差异。这样即使 UI 掉帧、窗口被遮挡、tab 切换，下一次绘制一定是正确画面。

## 线程模型

| 线程 | 职责 | 不做 |
| --- | --- | --- |
| GPUI 主线程 | 窗口、输入、绘制 Frame | 不解析 ANSI、不持有 VT |
| session actor | 唯一写 Terminal；命令/字节排序；发布帧 | 不阻塞在 UI 上 |
| PTY reader | `read()` → `Feed::Bytes` | 不改 Terminal |
| PTY waiter | `wait()` → `Feed::Exit` | 不改 Terminal |
| Tokio worker | SSH 连接/认证/通道读写 | 不改 Terminal |
| UI wake task | 取 latest frame → `cx.notify()` | 不解析字节 |

背压：

- actor 的 feed 队列无界，但 PTY 读取线程只有 64 KiB buffer；actor 慢时，OS pipe 满，子进程自然被阻塞，不会无限占内存。
- 帧是 latest-wins，UI 慢不会积压帧，只会错过中间画面。

## UI 布局

原生窗口采用 VSCode 式纵向分栏，而不是把编辑器塞进右侧工具面板：

```text
┌──────────────────────────────────────────────────────────────┐
│ sidebar  │ tab bar + terminal panes │ editor │ FILES/GIT │ rail │
│ (workspaces / sessions) │             │ (独立) │ (可收起) │  ⚙  │
└──────────────────────────────────────────────────────────────┘
```

- 默认的 `drawer` 模式把编辑器作为浮层显示；在 `Settings → General → Editor → Use editor drawer` 关闭后切到 `classic` 模式（`settings.json` 的 `editor_mode`），使用上面的分栏。抽屉是 root 级浮层，不参与 flex 布局：pane 布局宽度和 PTY 列数保持不变，编辑器从标题栏下沿展开，右侧停在 FILES 左缘，左侧 sidebar/终端条由主题 overlay 压暗并作为“只收起”的命中层；
- 经典模式下左侧栏、编辑器、右侧 FILES/GIT 面板左侧各有 1px 分隔线（约 9px 透明拖动热区），宽度分别持久化到 `settings.json`；抽屉宽度固定为窗口约 25%，窄窗口保留最小编辑区；rail 顶部（FILES 之上）的 **编辑** 按钮负责打开/收起抽屉，点击左侧命中层也会收起，编辑器头部不再有 `«` / `»` 按钮；
- 侧栏分上下两区：工作区列表（状态灯 + 待处理数字胶囊，灯在展开/收起态都按优先级取色）与会话列表（只显示当前工作区的会话），中间的分隔条只改侧栏内部比例，不触发终端 resize；
- 点击文件只在终端和右侧栏之间展开编辑器，不会替换 FILES/GIT；编辑器停止输入约 350ms 自动保存，关闭文件前先落盘；全屏按钮把编辑器覆盖到整个内容区域；
- 最右侧 rail 始终存在，点击 FILES/GIT 切换面板，点击已激活项收起；抽屉模式下它在 FILES 之上显示 **编辑** 入口（有未保存文件时带红点）；底部只有 ⚙ 设置（SSH 入口已移到工作区 `+` 菜单、空白处右键和命令面板，见 `design/ssh-entry/`）；
- 终端 pane 内部仍是递归 split，拖动分隔条修改 ratio；
- Windows 高 DPI：入口先调用 `SetProcessDpiAwarenessContext(PerMonitorV2)`，使 `Window::viewport_size()` 返回逻辑像素；布局直接使用逻辑尺寸，不再除以 `scale_factor()`，避免窗口内出现一半空白/不可交互区域。

## SSH

`cob-ssh::connect`：

1. `russh::client::connect`，`ClientHandler::check_server_key` 依次读取 `~/.ssh/known_hosts` 和可选的 app 状态目录 `known_hosts`（`SshConfig::known_hosts_fallback_path`）；
   - 任一文件已知且匹配 → 接受；
   - 任一文件已知但变化 → 拒绝（`KeyChanged`，fallback 不能掩盖 key 变化）；
   - 未知 + `accept_unknown_host_key` → 优先追加到 `~/.ssh/known_hosts`；该文件不可写（只读 profile、杀毒软件/受控文件夹访问、沙箱、文件被占用）时改写 app 状态目录下的 fallback，下次连接直接命中；两个位置都失败时不阻断本次连接，而是记录 warning 并通过 `SshSession::warning` 显示；
   - 未知且未授权 → 拒绝，并给出 SHA256 指纹。
2. 认证：password 或 private key（支持 passphrase；RSA 自动协商 hash）。OneKey 是应用层的可复用账号凭据；连接前解析成对应 username + password，`cob-ssh` 不感知 OneKey。
3. `channel_open_session` → `request_pty("xterm-256color", cols, rows)` → `request_shell(true)` 直接打开普通交互 shell，建连路径不等待 PID anchor。终端打开后，pane watcher 立即异步执行一次 `ps` 快照，在该 shell 自己的 transport（固定只有一个 shell）的 `sshd` 根下选取唯一的交互终端分支，把这组 PID + 启动时间 + SID/TTY 提升为该 pane 的 `ShellAnchor`；后续探测在同一份带 `lstart` 的快照中匹配 anchor 行再枚举子树，避免 PID 复用误归属。身份确认前（或旧式 `ps` 缺少 TTY/启动时间列时）watcher 每次仍按单终端分支兜底归属（0.1 方式），多分支快照绝不猜测；每条 transport 的 shell 槽只使用一次，不复用于后续 shell。连接完成后不写入启动命令：shell 停在 sshd 给它的登录目录。只有 workspace 根与登录目录不同（恢复已有 workspace、新 tab、分屏目标目录）时，应用才向 PTY 写入一行带引号的 `cd`，让该 shell 进入对应目录；新主机的 `~` 工作区不写任何命令。
4. `spawn_stream` 创建 session actor 和 `StreamPeer`。
5. Tokio task 循环 `select!`：
   - `StreamCommand::Write` → `channel.data_bytes`；
   - `StreamCommand::Resize` → `channel.window_change`；
   - `StreamCommand::Close` → 关闭通道；
   - `channel.wait()` → `Feed::Bytes` / `Feed::Exit`。

SSH 通道任务和 session actor 之间只有字节、退出和 resize 命令，没有终端状态复制。

### 同一窗口中的本地和 SSH 工作区

`HostIdentity` 区分本机与 SSH 账号。SSH 身份包含用户名、主机名和端口。每台主机通过独立的 Server 客户端维护默认会话树，本机走 IPC，远端走 SSH。离线时保留主机身份，远程目录始终由对应主机解析。

- [workspace_picker.rs](../apps/desktop/src/app/workspace_picker.rs) 保存弹窗中的临时主机、输入路径和待认证请求。目标路径通过校验或匹配已打开的工作区后，才激活主机。认证返回的账号必须与请求一致才会继续打开原目录。
- 各主机分别保存 `recents.json`。弹窗按 `opened_at_ms` 合并最近目录，使用弹窗所选主机进行筛选。旧记录没有时间戳，按各文件原来的相对顺序排在带时间的记录之后。
- `DeckApp` 的 `host_order` 维护主机显示顺序，`active_host` 标识活动主机。其余主机的 `HostSlot` 保存连接状态和 `HostState`。主机切换时保留原来的工作区、终端和编辑器。后台会话树暂存收到的快照，激活后再同步到界面。
- 从主机行选择「移动到新窗口」时，`new_host_handover` 接收该主机的运行状态并重建订阅。工作区也可单独移出。

> 2026-12-14 已落地共享 transport、shell PID anchor、分池通道预算、链路健康状态（`Healthy` / `Degraded` / `Down`）与按需宿主重连入口；自动断线恢复状态机仍未完整实现，见 [SSH-CONNECTION-REUSE.md](SSH-CONNECTION-REUSE.md) 与 [SSH 重连评审](CODE-REVIEW-2026-12-14-SSH-RECONNECT.md)。

> 2026-11-26 记录了更长期的持久会话方向，**尚未实现**：见
> [SESSION-SERVER.md](SESSION-SERVER.md)。它把 PTY/VT 权威、固定逻辑尺寸、
> detach/attach、快照和增量集中到 session/server；普通的 client pane resize 不再
> 自动等于 agent 的 PTY resize。连接复用方案成立后，持久 session 仍需在其上单独实现。

本地分屏通过 `SessionHandle::current_dir()` 读取 shell 进程的实时 cwd（Windows 读 PEB，Linux 读 `/proc/<pid>/cwd`；macOS 本地不支持，回退到创建目录），因此用户手动 `cd` 之后分屏会落在同一个目录。

### 文件传输

> 2026-11-07 产品决定：拖拽上传/下载（S7）与 FILES 右键 **Download file…** 均已移除；`drag_out.rs`、`transfer.rs`、`app/transfers.rs`、`TRANSFERS` 传输条和下载进度行不再存在。不要在不经明确要求时重新引入。

- 当前没有面向用户的批量上传/下载入口。远程文件只能在编辑器里打开/保存，文件树、Git 与搜索不受影响。
- SFTP 写入（编辑器保存、新建文件）仍走 `RemoteFs::upload_stream` / `write_file` 等原子写入路径：同级临时文件 + rename，失败不破坏旧内容；`RemoteFs::download_stream` 保留为库能力与测试用途，但桌面层不再调用它。
- 应用内拖拽仍保留：FILES/GIT 行拖到终端 pane 插入路径、树内拖动移动/复制、GIT 资源拖动。

### 启动恢复

`last-session.json` 的 `window` 记录保存活动主机 `active` 和有序主机列表 `hosts`。旧版 `local` 和 `remote` 由 `LastSession::into_hosts` 转换。旧版远程记录会加入本机入口，缺失主机列表时使用记录中的账号。凭据由独立的 SSH 会话存储管理。

`DeckApp::new` 在原窗口登记各主机。活动主机是本机时直接初始化本地会话。活动主机是 SSH 时尝试用已保存的凭据重连，其他 SSH 主机按需连接。取消或认证失败时保留可用的本地工作区和已登记的主机。

## 测试策略

- **纯核心测试**：`cob-term-core` 不启动 PTY，直接用编号文本 + 连续 resize 断言每个 token 恰好出现一次。
- **本地 PTY 测试**：`cob-session` 启动真实 ConPTY 进程，验证输出到达 Frame。
- **SSH 端到端**：`cob-ssh/tests/ssh_e2e.rs` 在进程内起 `russh` server，真实走 TCP、host key、公钥认证、PTY、shell、数据回显，最终在 Frame 里看到 `ECHO:hello`。
- **UI 冒烟**：Windows 上实际启动窗口并截图（见 `docs/overview.png` / `docs/ssh.png`）。

## 后续扩展点

- **split pane**：布局树放在 `apps/desktop`，每个 pane 仍是一个独立 `TerminalView` + `SessionHandle`；终端层不需要改。
- **选择/搜索**：在 `cob-term-core` 里基于 libghostty-vt 的 selection/search API 生成结果，Frame 增加 selection 字段。
- **Agent 状态**：actor 每 100ms 从同一个 `Terminal` 读取可见屏幕（`visible_lines`），连同 OSC 7501/133 一起交给 `cob-agent::StatusTracker`。运行中客户端版本来自本地或 SSH 的 `--version` 探测；同一 Agent 可有多份 TOML，按精确版本、semver 范围、通用清单依次选择。没有适用 manifest 时进入 `Unknown`，不会套用不匹配版本或伪装成 Idle。用户 override 每秒递归检查并在约 1 秒内热重载，规则变化会强制重新评估当前屏幕。判定顺序是集成上报 → 可见审批 UI → 适用屏幕清单 → 通用启发式；状态只作为 `SessionEvent` 发布，不复制网格、不影响 VT。
- **文件树/编辑器/Git**：直接走本地文件系统或 SFTP，不需要 PTY 通道。
- **替换终端内核**：`cob-term-core` 的公开 API 是 `feed/resize/frame`，可以在不改 UI 的情况下换成 Ghostty 的 `libghostty-vt`（评估与计划见 [LIBGHOSTTY-VT.md](LIBGHOSTTY-VT.md)）。
- **持久 session / 远程 session server**：把 PTY、权威 VT 和 agent 生命周期移入
  session authority，client 通过 snapshot + sequence delta attach/detach。方案边界、
  协议草案与迁移阶段见 [SESSION-SERVER.md](SESSION-SERVER.md)。
