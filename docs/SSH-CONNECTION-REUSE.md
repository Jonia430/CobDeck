# SSH 连接复用与断线重连（方案记录）

> 状态：**部分实现**（方案记录于 2026-11-16；共享 shell、PID anchor、通道预算、链路健康状态与按需宿主重连于 2026-12-14 落地，自动断线恢复状态机仍未完成）。
> 基线：`a736d2f`（2026-11-16，工作区干净）。
> 一句话：现在一个远程窗口维护一组可自动扩展的已认证 transport，tab/分屏/工作区只开 shell channel，SFTP 在窗口内共享一个 subsystem；单条 transport 的 shell 名额满后继续建立下一条，空闲 transport 收缩、总量上限与认证失败退避已实现。

> 实现差异（2026-12-14）：PID + 进程启动时间 + SID/TTY anchor 由 `open_shell` 在 PTY exec 包装中输出随机
> marker 并原地捕获，没有使用 PID 文件；anchor 在进入终端网格前剥离，探针在同一份带 `lstart` 的 `ps`
> 快照中同时校验这些字段以拒绝 PID 复用；CWD 读取前后也会复核同一身份。通道预算实际
> 每条 transport 为总 10、shell 默认 1（可在设置页终端分区配置为 1–8）、SFTP 1，并为交互 exec 与探针保留控制容量；
> shell 满载时自动增加 transport，终端数量不受单连接上限约束，所有获取都带 deadline。link 标记为不健康时会 fail-fast 该 link 上的既有 channel；每个 shell 的 reader 独立排空输出，单终端消费背压不会再阻塞整个 transport。
> 这已消除多 pane 串号和长生命周期通道永久饿死控制操作的问题；链路健康状态
> （`Healthy` / `Degraded` / `Down`）和占位符/终端的手动宿主重连入口已落地，自动断线重连
> 仍需按 §6.4 单独实现。

## 1. 结论先行

| 问题 | 现状 |
| --- | --- |
| 首要目的是什么？ | 降 SSH 场景的性能消耗：省掉反复的 TCP + 握手 + 认证与 SFTP 握手，让 tab/分屏/工作区切换即时可用（见 §4 G5）；登录 shell 启动开销不在本方案范围（见 §4 非目标） |
| 一条 SSH 连接能承载多个 shell 吗？ | 默认一终端一连接；可在设置页终端分区把每条 transport 的 shell 上限配置为 1–8，容量满后连接池自动认证下一条 transport |
| 同一工作区开多个 tab 会重连吗？ | 通常不会。优先复用连接池中的空闲 shell 名额，只有全部满载才新增 transport |
| 多个远程工作区会各自重连吗？ | 不会。窗口内所有工作区共享同一个连接池 |
| SFTP 会复用吗？ | 会。窗口内共享一个 SFTP subsystem，远程文件能力复用同一 `SshControl` |
| 断线后能重连吗？ | 仍不能自动恢复整个主机；这是尚未完成的独立状态机 |

## 2. 现状确认（含证据）

### 2.1 连接从哪来（改造前基线）

- 新 tab：`spawn_remote_tab_named`（`apps/desktop/src/app/remote.rs:579`）→ `start_remote_connection`（`:735`）→ `connect_remote_session`（`:1671`）→ `cob_ssh::connect_session`（`crates/cob-ssh/src/lib.rs:656`）。每次都新建 TCP、握手、认证、PTY、shell。
- 分屏：`split_remote_pane`（`remote.rs:603`）同样走 `connect_remote_session`；cwd 探测用**源 pane 自己那条连接**的 exec 通道。
- 新工作区：只有第一个工作区能复用窗口初始连接（`install_pending_remote_session`，`remote.rs:424`）；之后每个工作区首个 tab 也是新连接（`open_remote_workspace_at`，`apps/desktop/src/app/workspaces.rs:741` → `switch_workspace` → 空布局 `spawn_local_tab` → 远程分支又建连接）。
- 切回已打开的工作区：`spaces` 里保留 `SpaceRuntime`，会话不重建（`workspaces.rs:397`）。
- 应用重启恢复：只重连“上次 active 的远程工作区”（`load_workspace_runtime` 对 remote 直接返回 `false`，`workspaces.rs:408`）。
- 窗口级 `RemoteWindow.control` 还单独持有一条连接，只给远程目录选择器用（`app.rs:960`）。

### 2.2 SFTP

- `SshControl` 每条连接缓存一个 `SftpSession` 和它的通道许可（`cob-ssh/src/lib.rs:327`、`:558`）。
- `RemoteFs` 是**工作区级**：`ensure_remote_workspace` 找到任意 pane 的 `RemoteFs` 就复制给其他 pane（`remote.rs:906-935`、`:996-1002`），所以同一工作区的 N 个 tab 只有 1 个 SFTP subsystem。
- 但每个工作区的 `RemoteFs` 绑定在各自那条连接上，所以 **M 个工作区 = M 条 transport + M 个 SFTP subsystem**；目录选择器再占一份。

### 2.3 断线

- `run_channel` 收到 `Close`/`None` 就发 `Feed::Exit`，pane 只显示 “process exited”（`cob-ssh/src/lib.rs:985`、`apps/desktop/src/ui/terminal_view.rs:2229`）。
- `SshControl` 里已经预留了语义（`open_session` 报 “SSH connection is closed; reconnect required”，`:375`；`is_connected` `:347`），但上层没有实现重连。
- `SshControl::shutdown()` 全仓库只有两个测试调用（`crates/cob-remote/tests/sftp_e2e.rs:849`、`crates/cob-ssh/tests/remote_probe_e2e.rs:164`）。
- `ensure_remote_workspace` 的失败重试只有 3 次（`remote.rs:1058`），之后 FILES/GIT 保持不可用。

### 2.4 已知泄漏

用户选择已有工作区时，`discard_pending_remote_session`（`remote.rs:458`）只 kill 了初始 shell，`RemoteWindow.control` 仍持有那条 transport 的句柄；没有 `shutdown` 路径，它靠句柄释放或服务端超时才会消失。改造时应顺手处理（复用为控制连接，或显式关闭）。

## 3. 为什么当初这样（约束，不是随手写）

1. **Agent 进程归属绑定 sshd 父子结构**：`probe_agent` 执行 `PS_COMMAND`，从探测 shell 向上找“除探测分支外还有交互 shell 子进程”的祖先进程，也就是连接 sshd（`crates/cob-agent/src/process.rs:66`、`:187`、`:250`）。多 pane 共享一条连接时，所有 pane 的 shell 都成了同一个 sshd 的兄弟，探针会把整条连接上所有 agent 算给每个 pane；`probe_shell_cwd` 取“第一个交互 shell”也会拿错 pane 的目录（`:205`）。
2. **通道预算（修复前）**：每条连接 `Semaphore::new(6)`，且许可与通道同生命周期；服务端 `MaxSessions` 默认 10。共享后 5 个 shell + SFTP 就会让 exec 探针永久排队。
3. 这个决定被写进了文档：`docs/ARCHITECTURE.md:173`、`docs/AGENT-STATUS.md:66-95`。本方案落地时必须同步改写这些段落，而不是留下互相矛盾的两套说法。

## 4. 目标与非目标

目标：

- **G1** 一个远程窗口只维护一条（必要时少量）transport；tab、分屏、工作区切换都只开 shell channel 或换 `RemoteFs` 根。
- **G2** 一条连接上的多个 pane 仍能各自正确归属 agent、各自探测当前目录。
- **G3** 断线可恢复：自动重连 + 手动重连，恢复窗口内所有 pane（含 `spaces` 里折叠的工作区）。
- **G4** 不破坏既有不变量：一个 `Terminal`/session actor、UI 不重放字节、通道全部排空、远程写入原子。
- **G5（首要目的）** 降 SSH 场景的性能消耗：省掉每条连接的 TCP + 握手 + 认证，以及跨工作区的 SFTP subsystem 握手，让 tab/分屏/工作区切换不再等待连接建立、即时可用。

非目标：

- 不做 tmux/screen 式的“远端进程持久化”（断线后 shell 本身丢失，和 VS Code 一致，只恢复布局与起始目录）。
- 不做跨窗口/跨进程共享连接。
- 不改本地 pane、不改 SFTP 传输功能（下载入口仍是产品决定移除的状态）。
- 不设置固定终端数量上限；连接池按需增长，单条 transport 达到容量时增加下一条。
- 不优化登录 shell 启动：每个新 tab/分屏仍要开一条 shell channel、跑一次登录 shell（rc 加载），这部分延迟不在本方案范围内——本方案只省 transport 层开销。

> 更长期的远端进程持久化、client detach/attach 和权威 VT 方案单独记录在
> [SESSION-SERVER.md](SESSION-SERVER.md)。本文件的共享连接可以作为其 transport
> 基础，但“连接不断”不等于“session 已持久化”。

## 5. 目标架构

```text
RemoteWindow (host, config, home, shell)
  └─ SshLink  ── 1 条可重连 transport（keepalive / generation / 状态机）
       ├─ SFTP subsystem ×1（缓存，所有工作区共用；目录选择器也走它，不再单独占通道）
       ├─ exec channels（Git / 搜索 / 探针 / cwd）
       ├─ shell channels ×N（每个 tab/split 一条，跨工作区）
       └─ (可选) 备用 link：通道预算耗尽时才建第二条
```

不变的部分：每个 shell channel 仍然对上一个独立 session actor 和 `SessionHandle`，字节流模型不动。

## 6. 分层方案

### 6.1 cob-ssh：`SshLink`

直接扩 `ControlInner`（`SshControl` 的共享内部，`Arc<ControlInner>`），而不是在 `SshControl` 外面再包一层：

```rust
pub struct SshLink { /* Arc<LinkInner> */ }

impl SshLink {
    pub async fn connect(config: SshConfig) -> Result<Self>;        // 建 transport + 认证
    pub fn state(&self) -> LinkState;                               // Connected / Reconnecting / Disconnected
    pub async fn open_shell(&self, cols: u16, rows: u16) -> Result<ShellSession>;
    pub async fn open_shell_at(&self, cols: u16, rows: u16, dir: Option<&str>) -> Result<ShellSession>;
    pub async fn exec(&self, cmd: &str, timeout: Duration, max: usize) -> Result<ExecOutput>;
    pub async fn sftp(&self) -> Result<Arc<SftpSession>>;             // 缓存，跨工作区复用
    pub async fn reconnect(&self) -> Result<()>;                     // 用保存的 config 重握手
    pub fn mark_broken(&self, reason: &str);                         // 任一子系统发现连接失效
    pub async fn shutdown(&self);
}

pub struct ShellSession {
    pub terminal: SessionHandle,
    pub anchor: Option<ShellAnchor>,   // 交互 shell 的远端 PID（见 6.2）
}
```

语义要点：

- `LinkInner`（即升级后的 `ControlInner`）用 `Mutex<Option<Handle>> + generation: AtomicU64`；`reconnect()` 持锁完成 connect/auth 后原子替换 `Handle`，清空 SFTP 缓存与旧通道许可。`exec`/`sftp`/`open_shell` 先取 generation，失败且 generation 未变时重试一次；generation 变了直接返回“正在重连”。**关键：`RemoteFs`/`RemoteGit`/agent watcher 手里的 `SshControl` 都是同一个 `Arc<LinkInner>` 的克隆，`reconnect()` 替换 `Handle` 后它们自动指向新连接、无需逐个刷新——这是“FILES/GIT 自动恢复”能成立的前提。**
- 通道许可改成每 link 一个预算：默认总 10，长生命周期的 shell 8 和共享 SFTP 1 各占分类许可，同时各持一个总许可；剩余 1 个总许可由交互 exec 与探针共享并轮转，保证长任务不会永久饿死控制类操作。`SshControl` 维护连接池；所有现有 link 的 shell 名额都占满时，串行认证并加入下一条 link，再继续打开终端。
- 断线检测：keepalive 已有（30 s × 3，`lib.rs:687`）；再加两个即时信号——(a) shell channel 在用户未关闭 pane 时结束，(b) exec/sftp 返回连接关闭错误。任一信号 → `mark_broken` → 状态机进入 `Reconnecting`，由窗口统一重连，避免每个 pane 各自探测。
- `SshControl` 就是门面（可保留名字，或改名 `SshLink`），`state()`/`reconnect()`/`open_shell()` 都挂在 `LinkInner` 上、克隆共享同一个 `generation`；`RemoteFs` 现在持有 `SshControl`，可以最小改动继续用，不要求一次性重写所有调用点。
- 现有 `connect_session`（`cob-ssh/src/lib.rs:656`）一次做完 transport + 认证 + PTY + shell，返回 `SshSession { terminal, control, remote_ip, warning }`，桌面端 6 处消费/构造：`open_remote_window`（remote.rs:132，取 `control` 给 `RemoteWindow`）、`build_remote_pane`（remote.rs:521，解构四个字段）、`install_pending_remote_session` / `discard_pending_remote_session`（remote.rs:424/458，`pending_remote_session` 存整个 `SshSession`）、`start_remote_restore`（remote.rs:242）、`connect_remote_session`（remote.rs:1671）、SSH 连接表单（ssh.rs:282/369）。改造拆成 `SshLink::connect`（transport + 认证）+ `open_shell`，`SshSession` 变成 `(SshLink, 首个 ShellSession)`，`remote_ip`/`warning` 上移到 `SshLink` 或窗口；上述调用点逐个改，不能只改 `cob-ssh`。

### 6.2 探针：按 pane 的 shell PID 锚定

这是共享连接的前置条件。开 shell 时拿到该 pane 交互 shell 的远端 PID：

- 主路径（anchored）：`request_pty` 后用 **exec** 而不是 `request_shell`：
  当前实现由 `open_anchored_shell_channel` 输出随机 marker（PID + `lstart` + SID + TTY），剥离标记后直接原地 `exec` 登录 shell。
- 降级路径：`ForceCommand`、禁 PTY+exec、登录包装器把 PTY 通道当成交互登录时回退 `request_shell`。随后在同一 `SshControl` 上串行执行“打开前/打开后”无 PTY `ps` 快照差分，只接受该 shell 所在 transport 的 `sshd` 根下唯一新增的终端分支，并把它转换为 `ShellAnchor`。失败一次后缓存 PTY+exec 包装不可用，后续 shell 直接走快照恢复；仍无法确认唯一分支时返回 `Unavailable`，绝不跨 pane 猜。
- `probe_agent(anchor)`：`PS_COMMAND` 快照 + `identify_agent(root = shell_pid)`（这个函数已存在，`cob-agent/src/process.rs:140`），不再走 `probe_root` 的 sshd 兄弟判断；`Unavailable` 语义不变。
- `probe_shell_cwd(anchor)`：直接对 `shell_pid` 做 `readlink /proc/<pid>/cwd` / `lsof` / `pwdx`，不再先跑 `ps` 找 shell。
- 锚点有效性：每次探测前确认 PID 仍是 shell 进程（名字匹配），PID 复用时判 `Unavailable`，不清徽标。
- 没有锚点的 pane 不得在共享连接上用“sshd 兄弟”启发式去猜（必然猜错）；应返回 `Unavailable`，保留旧徽标。旧启发式只保留给“一连接一 shell”的兼容模式。

快照差分方案早期因并发建 tab 的不确定性被否决；公司服务器确认存在“PTY+exec 被忽略、无 PTY exec 正常”的环境后重新采用，并通过每个 `SshControl` 的 `anchor_discovery` 串行锁、同 transport 的 after 快照和唯一新增分支约束消除歧义。

风险：`exec` 包装与 `request_shell` 在登录 shell 语义上可能有细微差异（`-l` vs sshd 的 argv0 约定、各 shell 对 `-l` 的支持）。必须先用 `ssh_e2e` 的进程内服务器 + 一台真实主机验证 bash/zsh/fish/dash，再决定是否把 anchored 作为默认。

### 6.3 桌面端

- `RemoteWindow` 持有 `link: SshLink`（替换现在的 `control` 与 `config` 中 transport 相关的部分；`config` 仍保留给重连和新窗口）。
- `PaneRuntime.ssh_control` 继续存在，指向同一个 link 的门面；`remote_fs` 仍按工作区一份，但都建在同一 link 上（SFTP 复用）。
- `spawn_remote_tab_named` / `split_remote_pane`：不再 `connect_remote_session`，改为在同 link 上 `open_shell_at(root | probed_cwd)`；分屏的 cwd 探测优先用**源 pane 的 anchor**，不阻塞开 shell。
- `start_remote_connection` 删除或收缩为“新窗口首次连接”；`pending_remote_session` 变成“pending shell”（首个工作区复用，其余工作区直接开）。
- `discard_pending_remote_session` 只关 shell；初始连接变成 link 本身，不再泄漏。
- `ensure_remote_workspace`：新工作区只 `RemoteFs::connect(link, root)`；失败重试保持，但错误文案区分“连接断开（等待重连）”和“SFTP 权限/路径问题”。
- `open_remote_workspace_at`、`adopt_remote_workspace`、`switch_workspace` 的远程分支只换根，不建连接。
- 远程保存/写入在 `Disconnected` 时直接返回明确错误（缓冲保留，不清 dirty），不允许静默排队。

### 6.4 重连状态机

状态：`Connected` → `Reconnecting { attempt }` → `Connected` 或 `Disconnected { error }`。

触发：

| 信号 | 处理 |
| --- | --- |
| keepalive 3 次无响应 | 立即 `mark_broken` |
| 用户未关闭 pane，但 shell channel 结束 | 立即 `mark_broken`（若只有单个 shell 异常退出，先看 link 是否仍 `is_connected`，避免把用户 `exit` 当成断线） |
| `exec`/`sftp`/`open_shell` 返回连接关闭 | 调用方 `mark_broken`，本次调用失败 |
| 用户点“重连” | 跳过退避，立即尝试 |

重建顺序（必须在 UI 线程外做 I/O，回来后一次性应用，带 generation 守卫）：

1. `link.reconnect()`（`SSH_CONNECT_TIMEOUT` 不变，退避 0.5/1/2/4/8 s，上限 15 s，最多 5 次或用户取消）。
2. 遍历窗口内所有工作区（active + `spaces`）的 pane，按各 pane 的 `start_dir` 重新 `open_shell`：
   - 优先用断线前探测到的 `last_cwd`，只来自成功 `probe_shell_cwd`（分屏/开工作区时顺手更新）；客户端看不到远端 shell 的 `cd`、无法逐次追踪，所以是“最近一次探测值”而非实时值；
   - 否则用该 pane 所在工作区的根；
   - 新 `SessionHandle` 替换 `PaneRuntime.session`，重建 `TerminalView`（scrollback 清空，与 VS Code 一致）。
3. 每个工作区重建 `RemoteFs`（SFTP 只开一次），重新同步 Git/tree/agents。
4. 失败进入 `Disconnected`，保留手动重连；连续失败后停止自动重试，避免打爆服务器。

保留 vs 丢弃：

- 保留：tab/split 布局、标题、每个 tab 的 active pane、编辑器缓冲与 dirty 状态、命令历史、FILES 展开状态（可重建）。
- 丢弃：终端 scrollback、远端进程（shell 重新启动）、搜索/Git 的进行中请求（立即失败）。

UI：

- pane 顶部细条：“连接已断开 · 正在重连（2/5）” / “连接已断开” + “重连”按钮；
- 窗口标题或侧栏用状态点区分 `Connected/Reconnecting/Disconnected`；
- 命令面板加 “Reconnect SSH” 和 “Explain SSH connection”（可选，复用现有诊断风格）。

### 6.5 容量与第二条连接

- 当前每条 transport 预算为总 10、shell 默认 1（可配置 1–8）、SFTP 1，并保留 exec/探针控制容量；在 OpenSSH 默认 `MaxSessions=10` 下，默认每个终端独占一条 transport，提高 shell 上限后可在同一 transport 上复用并保留共享 SFTP 与控制通道容量。shell 名额耗尽后会自动触发下一条 transport，不再向用户返回 `MaxSessions` 配额错误。
- 已实现连接池：`RemoteWindow.control` 维护按需扩容的 transport pool，关闭 pane 时归还对应 shell 名额；探针锚点是 PID，不受 transport 归属影响；link 不健康时既有 channel 立即失败，单 channel 输出背压由独立 reader 隔离；空闲 transport 自动收缩到至少一条，池总量受 `max_transports` 限制（默认 128），认证失败按指数退避。后续只保留显式 `MaxSessions` 探测。

### 6.6 文档与测试同步

实现落地时必须一起改：

- `docs/ARCHITECTURE.md` 远程窗口模型（`:172-176`）：tab/分屏/工作区不再各自建连接；重连语义；`SshLink` 与 `SshControl` 的关系。
- `docs/AGENT-STATUS.md` P2 一节（`:66-95`）：探针改为 PID 锚定，说明“什么时候还用 sshd 启发式”。
- `CLAUDE.md` 的 “SSH and remote windows” 段落：同步新模型，避免后续改动按旧约束走。
- `docs/LIMITATIONS.md` / `README.md`：如果“每个 tab 一条连接”“断开只能重开窗口”这类描述存在，同步删除或改写。
- 本文件状态改为“已实现”，并记录实际与方案的差异。

### 6.7 实现缺口（开工前必须补齐）

以下各项当前方案未覆盖，会直接卡住开工或导致实现返工：

1. **断线监控的落点**：`RemoteWindow` 只是 `CobDeckApp` 的一个字段（`app.rs:960`，`control`/`config`），没有 `Context`、不能 `spawn`。“谁在 `mark_broken` 后触发重连”未定义——否则断线后只会显示 exited，状态机永远停在 `Connected`。需要 `CobDeckApp` 级 monitor（`SshLink` 暴露 `watch()`/事件流），关窗时取消。
2. **重连要一并作废的既有异步状态**：`git_async_generation`（`scm.rs`/`app.rs:1848`）、`remote_picker.generation`（`remote.rs`）、`remote_fs_retry_generation`（`app.rs:1667`）、搜索取消标志、`RemoteGit`（`app.rs:439` 持 `control`，`active_remote_git` 经 `panes.rs:177` 取 `pane.ssh_control`）、每个 pane 的 agent watcher。尤其 `spawn_remote_agent_watch`（`ssh.rs:391`）用 `Weak<SessionHandle>` + `control.is_connected()`：链路断开它会自行退出，重连后必须为新 `SessionHandle` 重新 `spawn`。
3. **编辑器断线保护不完整**：§6.3 只写了“报明确错误”。远程 `OpenFile.etag` 在重连后可能已过期，恢复保存必须重新走冲突检测（Reload/Force 横幅，`editor/mod.rs` 的 `current_etag` 对比），不能直接写。
4. **所有权/关闭顺序**：删工作区、关 pane、关窗口三条路径下 shell / `RemoteFs` / link 谁关谁不关要写死。建议：工作区只关自己的 shell + `RemoteFs`；link 只随窗口关闭 `shutdown()`（`Drop` 里的异步 shutdown 要么 `spawn`，要么接受靠句柄释放）。
5. **锚点健壮性**：登录 shell 若是 tmux 等非 shell 程序，anchor 的 cwd 不可信，要按进程名校验；PID 复用判 `Unavailable`；`parse_probe` 现在假设第一行是 `$$`，anchor 版要加“无 `$$` 行”的入口。
6. **初始连接语义**：初始 link 变成窗口控制连接后，“选已有工作区就 `discard_pending_remote_session`”要改成“复用 link、只关初始 shell”，否则 link 没人持有（§6.3 已原则覆盖，此处补强）。
7. **回退开关语义**：`COBDECK_SSH_SHARED=0` 时是否保留重连要写明。建议重连只在共享模式实现，旧模式保持“断开即重开窗口”，避免维护两套状态机。
8. **`MaxSessions` 只有本地估算**：没有探测手段。当前按 OpenSSH 默认 10 规划每条 transport；若服务端以更小的 `MaxSessions` 拒绝新 session，客户端识别容量错误、标记该 transport 已满并自动扩池。

## 7. 风险与回退

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| exec 包装改变登录 shell 语义 | shell 启动失败 / rc 不加载 / 别名丢失 | 真机验证 bash/zsh/fish/dash；失败自动回退 `request_shell`；用设置/环境变量 `COBDECK_SSH_SHARED=0` 强制旧行为 |
| 服务端 `MaxSessions` 很小 | 多 tab 打不开 channel | 每条 transport 保留控制名额；容量拒绝时自动增加 transport |
| PID 文件不可写 / exec 被禁 | 退化为无归属 | 归 `Unavailable`，绝不用 sshd 启发式跨 pane 猜 |
| 一条连接断开 = 整窗 pane 同时断 | 一次性影响面比现在大（共享连接的代价） | 统一状态机与一次性重连；保留手动重连；缓冲与布局不丢；明确取舍——省下的每-tab 认证开销须大于单点故障影响面，必要时把 §6.5 的第二条 link 提前为断线容错兜底 |
| 重连竞态（用户同时关 pane/切工作区） | 把 shell 挂到已关闭的 pane | 沿用现有 generation/`pending_panes` 守卫；回包时按 pane 是否仍在布局里判断 |
| 探针错误归属（最严重） | 徽标指错 agent | 锚点失效一律 `Unavailable`；e2e 覆盖“两个 shell 各自不同 agent，互不串” |

回退开关：`COBDECK_SSH_SHARED=0`（或设置项，默认开）恢复“每个 pane 一条连接 + 旧探针”，用于线上问题定位；稳定一个版本后删除。回退模式**不含重连**（断开即重开窗口），重连只在共享模式实现，避免维护两套状态机。

## 8. 实施阶段

- **阶段 0（本次）**：记录本方案，不改代码。
- **阶段 0.5（spike，可行性 gate）**：真机验证 anchored 探针——bash/zsh/fish/dash 下 `exec "$SHELL" -l` 是否为交互登录 shell、`ps` 里该 shell 的 PPID 是否 sshd、PID 文件读回是否一致、`sshd -T | grep maxsessions` 实际值；不通过则回退 `request_shell` 并重评 §6.2。此步不做完不开工阶段 1。
- **阶段 1**：`cob-ssh` 引入 `SshLink` + `open_shell` + anchored 探针（旧路径保留）；`cob-agent` 加 `probe_agent_for_pid` / `probe_cwd_for_pid`；`ssh_e2e` 覆盖“一条连接两个 shell、两个 agent 不串、anchor 读回”。
- **阶段 2**：桌面端切换到共享 link（tab/split/工作区），删除逐 pane `connect_session`；SFTP 跨工作区复用；修僵尸句柄。
- **阶段 3**：重连状态机 + UI + 编辑器断线保护 + 文档改写 + 手工回归。
- **阶段 4（已实现）**：连接池/自动扩容；按服务端容量拒绝继续增加 transport；已增加空闲 transport 收缩、总量上限与认证失败退避；后续可增加显式 `MaxSessions` 探测。

## 9. 验收

功能：

- 同一工作区开 3 个 tab + 2 个分屏：服务端只看到 1 个 sshd 会话进程；`ss -tnp` 到 22 端口只有 1 条本应用连接。
- 打开 2 个工作区（各 2 个 tab）：仍然 1 条 transport、1 个 SFTP subsystem。
- 切工作区、切 tab：无新的 TCP/认证；FILES/GIT/搜索立即可用。
- 每个 pane 的 agent 徽标、分屏 cwd 与单连接前一致；两个 pane 跑不同 agent 时不串。
- 断网持续到 keepalive 判定（约 90 s：30 s × 3 次）或服务端/exec 主动断链：pane 显示重连中；恢复后所有 pane（含折叠工作区）回到各自目录；编辑器缓冲与布局不变；远程保存期间给出明确错误。
- 服务端 `MaxSessions=2`：继续打开终端时自动增加 transport；只有认证或 TCP 本身失败才向用户报错。

性能（相对基线 `a736d2f`，同一主机、同一账号、稳定网络）：

- 开第 2/N 个 tab 的 **PTY + shell channel 建立完成耗时**（`open_shell` 返回 / 首字节输出）显著低于“每 tab 一次完整 transport + 认证”；记录实测数字作基线。（不测“到可输入”，那含 rc 加载、属非目标。）
- 切换工作区到 FILES/GIT/搜索可用的耗时低于现状 SFTP 冷启动（跨工作区复用后 SFTP 只握手一次）。
- 断网恢复后所有 pane 回到可用状态的总耗时（重连 + 逐 pane 重建 shell）记录在案。
- 多 pane 并发触发 Git/搜索/探针时，探针 exec 不因 shell 或长任务占满而排队（对应 §6.1 三池预算）。

测试：

- `crates/cob-ssh/tests/ssh_e2e.rs`：单连接多 shell、超出容量自动扩展 transport、4 个工作区 × 25 个终端按需逐一建立、SSH 服务端整连接断开并在同一端口重启后按 pane 重新建立、anchor 读回、`shutdown` 后拒绝新通道。**前置**：现有 `EchoServer` + `SYNTHETIC_PS`（固定 echo/合成 ps）要改造——按 exec 命令里的 uuid 返回不同 anchor PID、支持多条 shell channel、能被关掉再重启同一端口；真实 `ps` 仍走 opt-in 的 `remote_probe_e2e`。
- `crates/cob-ssh/tests/real_ssh_regression.rs`：默认忽略的真实主机验收；从 `COBDECK_REAL_SSH_HOST` / `COBDECK_REAL_SSH_USER` / `COBDECK_REAL_SSH_PASSWORD`（可选 `COBDECK_REAL_SSH_PORT`）读取凭据，4 个工作区 × 25 个终端按需逐一建立，关闭连接池后再逐一重建。
- `apps/desktop/src/layout_store.rs`：4 个远程工作区各保存 25 个终端 pane，重载后 100 个 pane 与 cwd 元数据完整保留；主机断开清理只释放 live session，不删除工作区和布局。
- `crates/cob-agent`：`identify_agent(root=pid)` 的远端快照用例；无 anchor 时 `Unavailable`；旧启发式用例保持。
- `crates/cob-remote/tests/sftp_e2e.rs`：两个 `RemoteFs` 根共用一个 `SftpSession`；reconnect 后旧 subsystem 被丢弃、新 subsystem 可用。
- `apps/desktop`：重连计划的纯函数测试（哪些 pane、什么 `start_dir`、generation 守卫）；状态迁移测试。
- 手工：上述验收清单 + Windows 主开发路径（`scripts/run.ps1`）。

## 10. 待决策

- 范围：**A（推荐）** 共享连接 + PID 锚定 + 重连 + 修泄漏；**B** 完整（含链接池与重连 UI 打磨）；**C** 只保留本设计文档。
- anchored 探针是否默认开启，还是先用设置项灰度。
- 重连自动重试次数/退避是否可配置（默认 5 次、0.5–15 s 退避）。

## 11. 参考

- `crates/cob-ssh/src/lib.rs`：`connect_session`（`:656`）、`SshControl`（`:317`）、通道预算（`:338`）、SFTP 缓存（`:558`）、`shutdown`（`:598`）、keepalive 配置（`:687`）。
- `apps/desktop/src/app/remote.rs`：tab（`:579`）、分屏（`:603`）、工作区安装（`:424`）、`ensure_remote_workspace`（`:906`）、连接工厂（`:1671`）。
- `apps/desktop/src/app/workspaces.rs`：切换、远程布局重放入口（`load_workspace_runtime` → `restore_remote_workspace_layout` / `start_missing_remote_panes`）、按 pane 目录开工作区。
- `crates/cob-agent/src/process.rs`：`PS_COMMAND`（`:66`）、`identify_agent`（`:140`）、`identify_agent_from_ps`（`:187`）、`probe_root`（`:250`）。
- `docs/ARCHITECTURE.md:167-176`、`docs/AGENT-STATUS.md:66-95`、`CLAUDE.md` “SSH and remote windows”。
