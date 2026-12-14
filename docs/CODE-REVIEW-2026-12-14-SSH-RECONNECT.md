# e904c22 SSH 重连修复评审（2026-12-14）

> 评审对象：`e904c22 fix(remote): restore SSH workspaces after reconnect`
> 状态：**P0-1 / P0-2 已修复；P0-3、P1、P2 待处理**（问题来自同一次提交把
> “每个 pane 一条 SSH 连接”改成“每个远程窗口一条共享连接”）。
> 关联方案：[SSH-CONNECTION-REUSE.md](SSH-CONNECTION-REUSE.md)。该方案把
> “共享 transport + PID 锚点探针 + 断线状态机”作为一个整体；本次提交只落地了
> `open_shell` 复用和重连恢复的一部分。

## 1. 结论

用户报告的“重连后三个工作区只有一个 pane 正常，其余空白”确实修好了，根因判断正确：

- `pane_dock` 只按 pane id 判断面板是否存在，重连后同一 pane id 已换成新的
  `TerminalPane` 实体，旧面板仍指向被 kill 的旧实体。
- `PaneDockLab::sync` 现在比较实体（`pane_dock.rs:53` `same_entity`、
  `pane_dock.rs:576` `update_seed`），实体变化时替换内容、重新挂观察订阅并重绘。
- `same_entity` 的提前返回避免了每次 render 都重挂订阅/通知，逻辑本身没有发现问题。

验证记录（本机 Windows，`pwsh` + `scripts/env.ps1` 环境）：

| 命令 | 结果 |
| --- | --- |
| `cargo check -p cobdeck` | 通过，无 warning |
| `cargo test -p cobdeck` | 184 passed |
| `cargo test -p cob-term-gpui -p cob-session` | 63 passed |
| `cargo fmt --all -- --check` | 通过 |
| `scripts/check-layers.ps1` | OK |

## 2. 待处理问题

### P0-1 共享连接后，Agent / cwd / 运行进程探针会跨 pane 串号（已修复）

提交把每个 pane 的 shell 挂到了同一个 `SshControl` 上
（`terminal_pane.rs:520` 每 pane 的 `spawn_remote_agent_watch` 使用共享 control），
但探针仍按“这条 sshd 连接 = 这个 pane”的旧模型工作：

- `PS_COMMAND`（`crates/cob-agent/src/process.rs:72`）只上报 exec shell 自己的 `$$`；
- `probe_root`（`process.rs:467`）向上找到“拥有其他交互 shell 子进程”的 sshd
  作为 root——共享连接下这就是**整条连接**的 sshd；
- `identify_agent_from_ps` / `observe_processes_from_ps`
  （`process.rs:231` / `process.rs:248`）在 root 的整棵子树里挑 agent / 统计进程；
- `terminal_branch`（`process.rs:357`）要求 root 下**只有一条**带 TTY 的分支，
  多个 pane 的 shell 会让它返回 `None`，随后 `legacy_interactive_shell`
  （`process.rs:385`）直接取 root 下的第一个 shell。

结果（同一连接上 ≥2 个 pane 时就会发生）：

- 每个 pane 的告警徽标显示同一个（可能是别的 pane 的）agent；
- 每个 pane 的 `running_processes` 数量相同，关闭确认可能误报/漏报；
- `handle.report_cwd` 上报的都是“第一只 shell”的目录，进而影响
  `TerminalPane::working_dir()`（`apps/desktop/src/app.rs:11645`）——
  从一个 pane 新开 tab / 分屏可能落到另一个 pane 的目录。

这正是 [SSH-CONNECTION-REUSE.md](SSH-CONNECTION-REUSE.md) §3 约束 1 和 §6.2
列为“共享连接前置条件”的锚点探针，本次没有实现。

建议方向：按方案补 `open_shell` 的 PID 锚点（exec 包装写 PID 文件，探测时按
pane 的 shell PID 归属）；在锚点落地前，要么回退为每 pane 独立连接，要么对
共享连接上的探针返回 `Unavailable`（宁可不显示，也不要串号）。

修复记录（2026-12-14）：`open_shell` 通过随机 token exec 包装捕获登录 shell PID、
进程启动时间、SID 和 TTY，标记字节在进入终端流前剥离；`SshControl` 的探针接口必须携带 anchor，
每次探测在同一份带 `lstart` 的 `ps` 快照中校验这些字段，再从该行扫描 shell 子树。CWD 读取也会在操作前后复核交互 shell 身份。marker 失败时回退 `request_shell` 且 anchor 为空，共享连接探针返回
`Unavailable`。合成 E2E 已覆盖一条连接上两个 shell、两个 Agent、不同 cwd/count 互不串。

### P0-2 6 个 channel 的配额被长生命周期 shell/SFTP 占满，控制类操作会被饿死（已修复）

背景：`SshControl::channels = Semaphore::new(6)`（`crates/cob-ssh/src/lib.rs:333`），
改动前每个连接各有一份配额；现在所有 pane 共用一份，而且：

- 每个 shell 在生命周期内持有 permit（`lib.rs:417`）；
- SFTP 子系统永久缓存一个 permit（`lib.rs:678-711`），`shutdown()` 在桌面端从未调用；
- `exec` / agent 探针 / 远端 Git / 搜索每次都临时申请 permit。

后果：

| 同时打开的 pane 数 | 现象 |
| --- | --- |
| 5（+ FILES 的 SFTP） | 6 个 permit 全被占，`open_session` 的 `acquire_owned()`（`lib.rs:364`）无超时，探针/exec 永久排队：Agent 状态、cwd、运行进程检测冻结 |
| 6 | `RemoteFs::connect` → `control.sftp()` 永久阻塞，`backend_connecting` 永远清不掉，FILES 面板一直空；第 7 个 pane 打开 shell 在 30 s 后报“连接超时” |

注意切换工作区不会 kill pane，所有已恢复工作区的 pane 都计入这个配额，
“3 个工作区 × 2 个 pane”就会到 6。

建议方向：至少给控制类 channel 预留专用 permit（shell 池用更小的上限）；
把 `open_session` 的 permit 获取也纳入超时，避免 UI 状态永久挂起。

修复记录（2026-12-14）：每条 transport 的通道预算为总计 10、shell 8、SFTP 1，
为 exec/探针保留 1 个轮转名额；组合 lease 同时持有分类和总 permit。shell 满载时
自动串行认证下一条 transport，因此打开任意数量的终端不会被单连接配额挡住。permit
获取、通道打开和命令执行共享调用方 deadline，异常耗尽返回明确错误且不再无限等待。

### P0-3 共享 transport 自己断掉后，单 pane 的“重新连接”无法恢复

`TerminalPane::restart`（`terminal_pane.rs:797`）现在只做 `control.open_shell`，
不再像改动前那样重新 `connect_session`。网络断开/keepalive 判定连接已死后：

- 所有 pane 依次显示退出和“重新连接”；
- 点击后只会反复得到 `SSH connection is closed; reconnect required`
  （`cob-ssh/src/lib.rs:370`）；
- 侧栏 `host_connection`（`apps/desktop/src/app.rs:3938`）只看
  `self.remote.is_some()`，不检查 `control.is_connected()`，所以主机仍显示“已连接”，
  点主机行只会切换，不会重连。

用户只能手动“断开连接”再重连主机。改动前每个 pane 会新建连接，所以不存在这个坑。

建议方向：`restart` 发现 `!control.is_connected()`（或 `open_shell` 返回连接已关闭）
时走主机级重连（`start_saved_host_reconnect` / 把 slot 标成 Disconnected）；
或者按方案 §6.4 增加 link 状态机与断线监控。

### P1-1 握手排队没有超时

`acquire_ssh_handshake_slot`（`apps/desktop/src/remote.rs:36`）在
`remote::connect` 的 30 s 超时之外；同一账号已有另一条握手在排队时，本窗口的
重连可能长时间无反馈（`host_reconnecting` 期间点主机行也是直接返回）。
单窗口影响有限，多窗口同时重连同一账号时才会明显。建议把排队也纳入超时。

### P1-2 诊断日志留在了 info 级

- `TerminalPane::set_visible`（`terminal_pane.rs:700`）每次可见性变化都打 `info`，
  本地 pane 也被标成 “SSH pane”；
- `frame_summary`（`terminal_pane.rs:899`）会把终端屏幕第一行内容（可能包含主机名、
  正在输入的命令）写进 `cobdeck.log`；默认日志过滤是 `info`（`apps/desktop/src/main.rs:83`）。

建议删除或降为 `debug`。`set_visible` 里 50 ms 后 `pull_latest_frame` 的补帧也建议复核：
`SetVisible(true)` 会强制 publish，`TerminalView::new` 又加了
`initial_frame = peek()`（`crates/cob-term-gpui/src/lib.rs:703`），补帧可能已不必要。

### P2 清理项

- `DockPanePanel::new`（`pane_dock.rs:552-559`）与新增的
  `PaneDockContent::observe`（`pane_dock.rs:592`）重复，建议 `new` 复用 helper。
- “重连后同一 pane id 换成新实体”这条路径没有回归测试；可把种子比较抽成纯函数加单测。
- 工作区里还有未提交的 `Cargo.toml` / `Cargo.lock`，把 workspace 版本从
  `0.2.0` 降成了 `0.1.17`，与 `e904c22` 无关，提交时不要带上。

## 3. 行为变化备注（确认符合预期）

- `activate_workspace` 在远程窗口离线时直接返回（`app.rs:5465`），
  离线工作区只能通过主机行重连后打开；侧栏对应行也已禁用。
- `open_workspace_on_host` 在主机未连接时直接返回，避免出现第二条连接路径。

## 4. 后续处理清单

- [x] P0-1：实现 PID 锚点探针（或暂时回退 `open_shell` 共享）；补 e2e：
      “一条连接两个 pane、两个不同 agent 互不串、cwd 各自正确”。
- [x] P0-2：拆 channel 预算（shell / SFTP / 交互 exec / 探针分池或预留），
      并给 permit 获取加超时；验证超过单连接容量的 pane 会自动扩展 transport，
      且 FILES/GIT/徽标仍可用。
- [x] 回归：4 个工作区共 100 个 SSH 终端可逐个建立；服务端断开并重启后
      布局与 pane 元数据不丢失，终端保持按需恢复，用户激活哪个 pane 才重连哪个。
- [ ] P0-3：断线后的主机级重连入口 + `host_connection` 感知
      `control.is_connected()`；真机验证拔网/服务端重启后的恢复。
- [ ] P1：握手排队超时；清理 info 日志与 50 ms 补帧。
- [ ] P2：复用 `PaneDockContent::observe`；补重连实体替换的单测；
      不要把 Cargo 版本降级带进提交。
