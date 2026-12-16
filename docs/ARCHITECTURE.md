# 架构

## 目标

1. **原生**：一个可执行文件，直接开窗口、直接开 PTY；没有本地 HTTP 服务、没有浏览器、没有 WebView。
2. **本地与远程同构**：本地 shell 和 SSH shell 都是“一串字节 + 一个 resize 通道”，终端内核不关心来源。
3. **拖动窗口不重复/不串行**：终端状态只有一个写者；resize 与输出严格有序；UI 只画快照。
4. **可演进**：终端、会话、SSH、UI 分开，后续加 Agent 状态、文件树、Git 不碰终端正确性。

## 框架版本

GUI 框架使用 `gpui-fast` 0.1.19（`gpui-fast` / `gpui-fast-platform`，Longbridge 维护的 Zed GPUI fork），入口为 `gpui_platform::application()`，依赖精确锁定 `=0.1.19`。采用原因、验证状态、官方版本的备份分支（`backup/gpui-official`，tag `archive/gpui-official-2026-11-25`）与回滚步骤见 [`GPUI-FAST.md`](GPUI-FAST.md)。

##  crate 边界

```text
apps/desktop  (GPUI)
   │  只读 Frame，只发输入/滚动/resize
   ▼
crates/cob-session  (actor, threads)
   │  唯一持有 Terminal；本地 PTY / stream 桥
   ├── portable-pty ── 本地 shell
   └── StreamPeer ◄──── cob-ssh (russh + tokio)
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
3. `channel_open_session` → `request_pty("xterm-256color", cols, rows)` → 带随机 token 的 exec 包装：先输出 shell PID、进程启动时间、SID 和 TTY，再 `exec ${SHELL:-/bin/sh} -l`。`cob-ssh` 读取并剥离标记，把 PID + 启动时间 + SID/TTY 作为该 pane 的 `ShellAnchor`；每次进程探测都在**同一份 `ps` 快照**中匹配 anchor 行，再从该行枚举子树，避免 shell 退出后 PID 复用造成跨 pane 误归属。若堡垒机、`ForceCommand` 或登录包装器把 PTY 通道当成交互登录而忽略 exec 命令，则改为正常 `request_shell`，在打开前后各执行一次无 PTY `ps`，用快照差分只认同一 SSH transport 的 `sshd` 根下**唯一新增的终端分支**作为该 pane 的 anchor；同一 `SshControl` 上串行执行该恢复流程，并在首次失败后缓存 exec 包装不可用，后续 tab/分屏不再等待 anchor 超时。若仍找不到唯一分支，anchor 保持为空，进程探针返回不可用，绝不跨 pane 猜。连接完成后不写入启动命令：shell 停在 sshd 给它的登录目录。只有 workspace 根与登录目录不同（恢复已有 workspace、新 tab、分屏目标目录）时，应用才向 PTY 写入一行带引号的 `cd`，让该 shell 进入对应目录；新主机的 `~` 工作区不写任何命令。
4. `spawn_stream` 创建 session actor 和 `StreamPeer`。
5. Tokio task 循环 `select!`：
   - `StreamCommand::Write` → `channel.data_bytes`；
   - `StreamCommand::Resize` → `channel.window_change`；
   - `StreamCommand::Close` → 关闭通道；
   - `channel.wait()` → `Feed::Bytes` / `Feed::Exit`。

SSH 通道任务和 session actor 之间只有字节、退出和 resize 命令，没有终端状态复制。

### 远程窗口模型

连接成功后不把 SSH pane 插入当前工作区，而是由 `app/remote.rs` 用 `App::open_window` 打开一个新窗口。窗口持有 `RemoteWindow { user, host, port, home, control, config }`：

- 工作区根是远程绝对路径，列表和布局存到 `state.json` 同级的 `remote/<user>@<host>-<port>/`；
- 窗口打开时优先复用该主机上次 active 的 workspace；主机还没有工作区时才用登录 shell 的 `pwd`（`~`）作为第一个 workspace，不自动弹选择器，只有该目录无法通过 SFTP 规范化时才回退到远程文件夹选择器。连接本身放进 `pending_remote_session`，填入该 workspace 保存布局的 active pane（新 workspace 则是第一个 tab），不额外建一条连接；workspace 根与登录目录不同时，这条 shell 会收到一行 `cd` 进入启动目录；
- 远程 workspace 重放与按需恢复规则：启动或主机重连时立即安装保存的 layout、tab 标题、分屏比例和 active tab/pane，但已保存的终端 pane 只显示“点击连接”占位，不创建 shell。用户点击窗格、按 Enter/Space 或选择该 tab 时，才消费初始连接或通过 `RemoteWindow.control.open_shell` 为这一个 pane 创建 shell，因此重连 100 个历史终端不会瞬间启动 100 个远端进程。
- 远程窗格启动目录规则：pane 从保存的 cwd 启动，没有有效 cwd 时回退到 workspace 根；cwd 由该 pane 的 `ShellAnchor` 进程子树探测顺带读取并写回布局。
- 后台 workspace 与离线主机规则：后台 workspace 同样只恢复结构和占位，切回后仍按 pane 激活。宿主和占位符按 `SshControl` 的真实链路健康状态（`Healthy` / `Degraded` / `Down`）判断在线；控制链路全部失效时保留 deferred 记录并触发宿主重连，重连成功后激活等待中的 pane；
- tab、分屏和 workspace 共享窗口级已认证 transport pool，每个 shell 只占自己的 session channel，并携带独立 PID anchor。探针只扫描 anchor 子树，缺失或失效时返回不可用，不再把连接级 sshd 当成 pane；
- 新 tab 在共享连接上打开 shell 后进入 workspace 根；分屏先通过源 pane 的 anchor 探测其交互 shell 的当前目录（`PS_COMMAND` 先取 `pgid,sid,tpgid,tty`，按终端的**前台进程组**向上找到用户正在输入的交互 shell——兼容 `csh -c csh` 这类登录包装壳和前台命令/管道；`ps` 不支持这些列时回退到树形规则；再 `readlink /proc/<pid>/cwd`，或 `lsof`/`pwdx`），探测与新 shell channel 并行，新 shell 随后进入探测目录；探测失败时回退到 workspace 根并提示。窗格标题栏的 **以此目录打开工作区** 复用同一探测和超时预算，并支持 sshd 与非 shell 登录包装进程之间的嵌套 shell；快速打开在探测失败时不回退到 workspace 根，而是显示错误，避免在 pane 已 `cd` 后误开 `~`；
- `ensure_remote_workspace` 为活动 pane 建立 `RemoteFs` 并同步 FILES/GIT/Agent；窗口级 `control`、FILES/GIT/搜索和远程目录选择器共享连接池。每条 transport 按 OpenSSH 默认 `MaxSessions=10` 规划：shell 上限默认 1（可在设置页的终端分区配置为 1–8）、SFTP 上限 1，并为 exec/探针保留控制通道；shell 名额耗尽、link 被标记为不健康或服务端以更小的 `MaxSessions` 拒绝新 session 时，自动建立下一条 transport 或 fail-fast 该 link 的既有 channel，因此终端数量不受单连接上限约束；shell 输出由独立 reader 持续排空，单 channel 的消费背压达到上限时只关闭该终端，不会阻塞同 transport 的兄弟终端；空闲 transport 自动收缩到至少一条，池总量受 `max_transports` 限制（默认 128，保留一终端一连接时的总容量），认证失败按指数退避；溢出认证受调用方 deadline 约束，空闲回收关闭 transport 受固定超时约束；
- 本地窗口恢复旧 `layouts.json` 时拒绝 `ssh` pane，防止重新出现本地/远程混用。

**多主机窗口**（2026-11-18，`app/hosts.rs`）：

- 一个远程窗口持有 `active_host: HostIdentity` 和 `hosts: HashMap<HostId, HostSlot>`；`HostId` 是 `user@host:port`（同一地址的不同端口/用户是不同主机）。`remote` 只表示当前主机的连接，`remote_window` 由构造决定：所有主机离线时窗口仍是远程窗口，不会退化成本地 shell/文件规则。
- 非活动主机的 `RemoteWindow`、工作区列表、布局、`spaces`、`workspace-state`、shell 历史与远端 Agent 缓存都在 `HostState` 里。切换主机时整体 `take_active` / `install`，所以既有代码仍读写 `self.workspaces` / `self.spaces` / `self.state_path`。不变量：活动主机的活动工作区在扁平字段（`layout`/`panes`/`editors`/`nav`）里，其他主机的活动工作区在该主机 `spaces` 里；活动主机永远不在 `hosts` 里，`host_order` 列出全部主机。
- 每个主机的工作区/布局仍存到各自的 `remote/<user>@<host>-<port>/`，没有数据迁移。`last-session.json` 的 remote 记录新增 `hosts` 列表（v1 文件缺省为空），启动只重连 active 主机，其余注册为「未连接」行。`multi_host_window` 只决定从远程窗口再连一台新主机时并入还是新开窗口；从本地窗口连接始终新开远程窗口。
- 异步连接、分屏探测、SFTP 初始化与 `~` 工作区探测都带主机身份（`finish_remote_connection` 的 `host_id`、`ensure_remote_workspace` 的入口检查、`remote_home_generation`），切换主机后迟到的结果被丢弃；切换还会 kill `pending_remote_session`，避免 A 主机的 pane/文件后端装进 B 主机。
- 「移到新窗口」不重连：`pop_out_host` 把整个 `HostSlot`（含 `SpaceRuntime`、`Entity<TerminalView>`、`SessionHandle`、编辑器缓冲和 undo）交给 `CobDeckApp::new_handover`。`PaneRuntime.subscription` 保存根实体对视图的订阅；交接时先 drop 旧订阅，新窗口对活动与后台工作区的每个 pane 重新 `subscribe_terminal_events`，再 `sync_pane_visibility` 并把 `next_id` 推到已搬走的 pane/tab/split id 之后。
- 后台主机在窗口关闭时由 `write_stashed_host_backups` / `flush_stashed_hosts` 各自落盘，主题/字体变化通过 `apply_terminal_style` 同样推到后台主机的 pane。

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

`last-session.json` 记录最后激活的窗口模式（`local` 或 `remote{user,host,port,hosts}`）。窗口在构造时、切换主机和工作区时写入；`Drop` 之外的激活事件保证多窗口时以最后聚焦的窗口为准。`hosts` 是这个窗口的全部主机（含 active）；v1 文件没有该字段时按单主机恢复。

启动时 `main` 读取该文件。remote 模式先打开一个本地加载窗口（不初始化本地 session），从 `ssh-sessions.json` 取回该主机的 profile 并解密 `cob-secret` 凭据，在 Tokio runtime 中连接并读取 `pwd`：

- 成功：打开远程窗口，跳过文件夹选择器，用 `remote/<user>@<host>-<port>/state.json` 的 active workspace 作为目标；重放该 workspace 保存的 tab/分屏布局，但终端 pane 保持按需恢复占位，只有用户点击/激活时才建立 shell。随后移除本地加载窗口。保存的 `hosts` 里其余主机只注册为「未连接」行，不发起连接；
- 取消或失败：加载窗口转为普通本地窗口（恢复本地布局/编辑器），SSH 表单预填主机信息；没有保存密码时直接要求补密码。

加载窗口的 `Drop` 在恢复未完成时跳过本地状态写入，避免空 editor 列表覆盖真实的本地状态。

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
