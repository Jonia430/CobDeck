# 终端 Pane 栈溢出、资源回收与压力测试（2026-12-24）

> 关联文档：[`SSH-SPLIT-CRASH-ANALYSIS-2026-12-15.md`](SSH-SPLIT-CRASH-ANALYSIS-2026-12-15.md)、
> [`PANE-DOCK-PROTOTYPE.md`](PANE-DOCK-PROTOTYPE.md)、[`SSH-CONNECTION-REUSE.md`](SSH-CONNECTION-REUSE.md)
>
> 对应分支：`cobdeck-v0.2`（0.2.5 内网打包反馈 + 关闭回收审计）

## 1. 背景与现象

内网环境用 `cobdeck-v0.2` 分支打包 0.2.5，在 SSH 场景下连续创建较多终端 pane 后：

1. 界面突然卡死，点击 split 无反应；
2. 随后进程以 `0xC000041D` 结束，状态目录没有 `panic.log`；
3. 事件结束后再检查代码，进一步发现关闭 tab / pane / 工作区时的资源回收不完整。

崩溃 dump 的关键事实：

- 异常码：`0xC000041D STATUS_FATAL_USER_CALLBACK_EXCEPTION`，发生在窗口回调（WndProc）绘制线程；
- 栈占用已到约 97.5%，`__chkstk` 正在探测一个 `0x5AF8`（23,288 字节）的栈帧；
- 对 0.2.5 release exe（`target\release\cobdeck.exe`）按 RVA 反查，申请该栈帧的函数位于 `gpui-fast` 的 layer repaint 绘制路径（引用 `"the layer being painted"`）；
- PE 头 `SizeOfStackReserve` 是 Windows 默认的 **1 MB**（`0x100000`）。

## 2. 根因

### 2.1 绘制递归深度随 pane 数量增长

- GPUI 通过递归绘制元素树完成一帧；`DockArea` 每个 split 节点都会包一层可调整容器，`DockPanePanel` 再包 `TerminalPane`，终端自身还有多层 `div` 与终端元素。
- 不断对当前活动 pane 执行 split 时，`cob-layout` 的二叉 split 树会形成线性偏斜链：N 个 pane 的树深度为 N。
- 复核 `gpui-base-0.11.0` 源码：`DockArea::set_center` 经 `PaneTree::from_layout` 调用 `tree.normalize()`；`normalize_node` 的规则 3 在后序遍历中直接把同轴嵌套的 Split 子节点 splice 进父节点，一次遍历即可把同方向链压成一层，且不受 `MAX_NORMALIZE_PASSES` 限制。因此旧的二叉 `build_node_layout` 交给 `DockArea` 后、真正绘制前也已经是 flat 的；原先将崩溃完全归因于“投影未展平导致绘制递归 N 层”并不准确。
- 投影展平仍有价值：减少 `build_node_layout` → `DockLayout` → `PaneTree::from_layout` 的构造递归，并让最终形状显式可测；交替方向 split 的深度仍随 pane 数线性增长。
- 栈耗尽发生在 WndProc 内，异常被 `KiUserCallbackDispatcher` 升级为 `0xC000041D`，Rust panic hook 捕获不到，因此 `panic.log` 为空。1 MB 主线程栈对深层绘制/布局帧没有余量，真正扩大预算的是 16 MB 栈保留。

### 2.2 修复手段（两层）

1. **投影时显式展平同方向 split 链**：`apps/desktop/src/pane_dock.rs` 的 `build_node_layout` 用 `collect_layout_children` 把同一方向的嵌套 `PaneNode::Split` 收拢成一个 n-ary `DockLayout::h_split()/v_split()`，按比例分配 1000 px 权重。`a_long_same_axis_split_chain_renders_as_a_flat_dock` 现在同时断言 `collect_layout_children` 直接得到 128 个叶子；仅断言 `DockArea` 最终树深 ≤3 在旧二叉投影上也会因 gpui-base normalize 而通过，不能单独证明投影改动。
2. **提高 Windows 主线程栈保留**：`apps/desktop/build.rs` 为 `cobdeck` 二进制设置 16 MB 栈保留：
   - GNU / `rust-lld`：`--stack=16777216`
   - MSVC：`/STACK:16777216`

   Windows 按需提交栈页，16 MB 是虚拟保留而非常驻占用；即使交替方向 split 形成较深嵌套，也留出足够余量。

### 2.3 关闭回收不完整（同轮审计发现）

1. **`pane_docks` 缓存没有在关闭时删除**
   - `pane_docks` 按 `host:workspace:tab` 缓存 `PaneDockLab`；`PaneDockLab.panels` 强引用 `DockPanePanel`，后者持有 `Entity<TerminalPane>` / `EditorPane` / `DiffPane`。
   - `close_tabs_now`、`close_pane_now`、`close_all_files_now`、`remove_workspace_now`、工作区/主机 pop-out 与主机关闭都没有释放对应缓存；`disconnect_host`、`join_host` 的 `previous_dead` 重建路径、`kill_all_sessions` 与预览 tab 替换 pane 也会清空或替换 `spaces` 而不释放缓存。
   - 结果：已关闭 tab 的 Dock、面板、编辑器缓存长期驻留；删除工作区时没有先 `kill` 终端，而被 `pane_docks` 强引用的 `TerminalPane` 又让 session、SSH watcher、终端视图无法析构。
2. **`TerminalPane::kill` 清理不完整**
   - 未清 `context_menu`（持有 `PopupMenu` 实体和订阅）；
   - 未丢弃 `remote_visibility` sender，隐藏中的远端 watcher 只能等待超时或下一次探测自行退出。
3. **session actor 通道关闭兜底**
   - `SessionHandle::drop` 使用 `try_send(Kill)`；命令队列满时 Kill 发不出去，actor 因通道关闭退出时没有显式 `backend.close()`，本地 PTY/job 与 SSH channel 只能依赖析构。现在在未显式退出分支补上 `backend.close()`。
4. **SFTP 子系统被拒绝时 channel 未关闭**
   - `SshControl::sftp` 打开 session channel 后直接请求 `sftp` 子系统；服务端拒绝、握手超时或异常时，早期返回只 drop 了 `russh::Channel`（其没有自动发送 CHANNEL_CLOSE 的析构），服务端会留下一个已无租约的 session slot，直到整条 transport 断开。
   - 现复用 `PendingChannel`（原 `PendingShellChannel`）守卫，在任何提前退出路径上异步发送 CHANNEL_CLOSE；`TestSshServer` 也显式拒绝 SFTP 子系统，避免测试等待 10 s 超时。
5. **服务端连接/会话上限提示与释放**
   - 新 transport 认证后仍被服务端拒绝 channel（`AdministrativelyProhibited` / `ConnectFailed` / `ResourceShortage`）或 channel open 超时，会被归类为 `ServerLimitError`（`cob_ssh::server_limit_error`），pane 显示本地化的“SSH 服务端限制：…。关闭不再使用的终端后重试。”，不再长时间停留在连接中；
   - 持续 `ResourceShortage` 只重试 2 s 后报告服务端限制，不再循环等待 60 s 的 shell 打开上限；
   - 打开新 shell 前 `reap_idle_shell_transports` 会先关闭已无 channel、shell 槽已消费的空闲 transport（包括最后一条），使关闭旧 pane 后服务端连接/登录名额立即释放，新建 pane 可成功；若随后连接失败，连接池进入 `Down`，走正常的主机重连路径。

### 2.4 修复文件

- `apps/desktop/build.rs`：16 MB Windows 栈保留。
- `apps/desktop/src/pane_dock.rs`：同方向 split 链展平 + 128 pane 平面 dock 回归测试。
- `apps/desktop/src/app.rs`：
  - `drop_pane_dock` / `drop_workspace_pane_docks` / `drop_host_pane_docks`；
  - 接入 `close_tabs_now`、`close_pane_now`、`close_all_files_now`、`remove_workspace_now`、`detach_space_for_handover`、`close_all_on_host`、`pop_out_host`、`disconnect_host`、`join_host` 的 `previous_dead` 重建路径、`kill_all_sessions` 与预览 tab 的 `place_file_tab` 替换路径；
  - 删除工作区前遍历终止其 terminal pane；
  - 缓存回收测试与压力测试（见下文）。
- `apps/desktop/src/terminal_pane.rs`：`kill` 清理菜单与 visibility sender；补充测试用连接状态访问器；服务端限制错误显示本地化提示。
- `crates/cob-session/src/actor.rs`：通道关闭时显式 `backend.close()`。
- `crates/cob-ssh/src/lib.rs`：SFTP 打开失败路径使用 `PendingChannel` 关闭 channel；新增 `ServerLimitError`、持续 `ResourceShortage` 2 s 上限与打开新 shell 前的空闲单次 transport 回收。

## 3. 测试覆盖

### 3.1 常规回归测试（随 `cargo test -p cobdeck` 运行）

| 测试 | 覆盖点 |
|---|---|
| `pane_dock::tests::same_axis_split_chains_flatten_into_one_dock_split` | 权重比例和同方向展平；交替方向不被错误展平 |
| `pane_dock::tests::a_long_same_axis_split_chain_renders_as_a_flat_dock` | 128 个线性偏斜 pane 投影后 `collect_layout_children` 直接得到 128 个叶子，且 gpui Dock 深度 ≤ 3（单测 gpui 深度在旧投影上也会因 normalize 通过，故同时断言投影本身） |
| `app::session_pane_zoom_tests::closing_a_tab_releases_its_cached_pane_dock` | 关闭 tab 后 `pane_docks` 缓存释放 |
| `app::session_pane_zoom_tests::closing_the_last_pane_releases_its_cached_pane_dock` | 关闭最后一个 pane 后 tab 与缓存一起释放 |
| `app::session_pane_zoom_tests::deleting_a_workspace_releases_its_cached_pane_docks` | 删除工作区后缓存释放 |
| `app::deferred_restore_tests::ssh_pane_creation_stops_at_transport_limit_cleanly` | SSH 传输上限：`max_transports=4` 时创建 6 个 pane，4 个连接成功、2 个配置错误（`transport limit reached`），不挂起不崩溃；关闭后清理缓存 |
| `app::deferred_restore_tests::disconnecting_a_host_releases_its_cached_pane_docks` | `disconnect_host` 清空主机 spaces 后该 host 前缀的 `pane_docks` 全部释放 |
| `app::deferred_restore_tests::rejoining_a_dead_host_releases_its_cached_pane_docks` | 活动主机 `join_host` 的 `previous_dead` 重建路径释放旧 `pane_docks` |
| `app::session_pane_zoom_tests::replacing_a_preview_file_pane_releases_its_cached_dock` | 预览 tab 替换文件 pane 后旧编辑器不再被缓存的 Dock 强引用钉住 |
| `cob_ssh::tests::a_refused_sftp_subsystem_closes_its_channel`（`crates/cob-ssh/tests/ssh_e2e.rs`） | 服务端拒绝 SFTP 子系统后客户端立即关闭该 session channel，服务端打开的 channel 数回到仅剩 shell 的 1 个 |
| `app::deferred_restore_tests::a_server_limit_error_explains_itself_and_retry_works_after_closing_a_pane` | 服务端拒绝新 shell 时 pane 显示“SSH 服务端限制…关闭不再使用的终端后重试”，关闭旧 pane 后重试可连接 |
| `cob_ssh::tests::server_channel_limit_fails_clearly_and_frees_capacity_when_a_shell_closes` | 服务端 channel 上限返回 `ServerLimitError` 不挂起；关闭旧 shell 后新 shell 成功并回收空闲 transport |
| `cob_ssh::tests::persistent_resource_shortage_reports_a_server_limit_promptly` | 持续 `ResourceShortage` 约 2 s 后报告服务端限制，而非等待完整 exec/shell 超时 |
| `cob_ssh::tests::channel_open_timeout_on_a_new_transport_reports_a_server_limit` | 新 transport 认证后 channel open 超时归类为 `ServerLimitError` |
| `cob_ssh::tests::the_last_closed_shell_transport_is_replaced_on_the_next_shell_open` | 关闭最后一个 shell 后，下一条新 shell 会先回收空闲单次 transport 再认证替代连接 |

### 3.2 压力测试（默认 `#[ignore]`，按需运行）

两个压力测试都走真实的应用创建路径（`create_terminal_tab` / `split_active`），创建线性偏斜的 split 链，测量创建速度并验证关闭回收。

#### 本地终端压力：`local_pane_creation_stress`

- 默认创建 16 个本地 pane；`COBDECK_STRESS_LOCAL_PANES` 可调大（例如 32 / 64）；
- 输出：总创建耗时、每 pane 毫秒数、偏斜树深度、一次渲染耗时；
- 断言：全部本地 session 进入 ready；关闭全部 tab 后 `space.panes` 与 `pane_docks` 为空。

```powershell
. .\scripts\env.ps1
Set-Location $root
cargo test -p cobdeck local_pane_creation_stress -- --ignored --nocapture
# 扩大规模
$env:COBDECK_STRESS_LOCAL_PANES = "32"
cargo test -p cobdeck local_pane_creation_stress -- --ignored --nocapture
```

> 本地 pane 的真实上限由操作系统进程数、ConPTY/句柄、内存与测试机负载决定，代码没有硬上限；压力测试验证配置目标能否达到并记录吞吐，不建议在普通 CI 中无上限探测。

#### SSH 压力：`ssh_pane_creation_stress`

- 使用 `cob-ssh::test_support::TestSshServer` 进程内 SSH 服务器，覆盖真实 TCP、host key 信任、公钥认证、session channel、PTY、shell 请求和终端 actor 全链路；
- 默认创建 16 个 SSH pane；`COBDECK_STRESS_SSH_PANES` 可调大（默认池上限 `DEFAULT_MAX_TRANSPORTS = 512`，每个 transport 一个 shell，因此默认最多 512 个 SSH shell）；
- 输出：实体创建耗时、全部连接完成耗时及每 pane 毫秒数；
- 断言：每个 pane 成功连接；`server.shell_requests == pane 数`；关闭全部 tab 后 `pane_docks` 为空，且**不 shutdown 连接池**时 `server.active_shell_channels == 0`、`server.active_channels == 0`（pane 的 shell channel 与失败的 SFTP channel 都已关闭）；空闲窗口后 transport 自动回收到 1 条且池保持 `Healthy`；最后 `shutdown` 后 `server.active_connections == 0`、`server.active_channels == 0`（无残留 transport/channel）。

```powershell
. .\scripts\env.ps1
Set-Location $root
cargo test -p cobdeck ssh_pane_creation_stress -- --ignored --nocapture
# 扩大规模
$env:COBDECK_STRESS_SSH_PANES = "32"
cargo test -p cobdeck ssh_pane_creation_stress -- --ignored --nocapture
```

真实主机 SSH 压测（可选，需提供主机账号）：

```powershell
$env:COBDECK_REAL_SSH_HOST = "10.10.61.22"
$env:COBDECK_REAL_SSH_USER = "<user>"
$env:COBDECK_REAL_SSH_PASSWORD = "<password>"
cargo test -p cob-ssh --test real_ssh_regression -- --ignored --nocapture
```

该测试默认真实打开 100 个 shell（4 工作区 × 25 pane；`COBDECK_REAL_SSH_PANES` 可调大，例如 256），验证连接池跨 `MaxSessions` 扩容与重连；每轮关闭连接池后，再以一条新连接执行 `ps -eo user:32=,tty=,args=`，要求远端 `sshd: <user>@` 会话进程数与 `pts/*` 交互 shell 进程数回到基线（本次实测 1 个 sshd 会话进程 / 2 个 csh 包装 shell 进程）。实测 100 与 256 个连接通过；512 在约 290 个连接时服务端拒绝新 channel，属服务端资源上限而非客户端 `max_transports`。高并发关闭后旧 shell 在低配 VPS 上可能晚于 15 s 才退净，清理检查使用 60 s 上限并等待基线稳定后比较。

### 3.3 上限说明

- **UI 栈深度**：同方向 split 已展平；交替方向 split 深度受 16 MB 栈保留约束，远高于此前 1 MB 下的崩溃阈值。
- **本地 pane**：没有应用内硬上限，受系统资源约束；压力测试用于测量目标规模与速度。
- **SSH pane**：软上限为 `max_transports`（默认 512），按“每 transport 一个交互 shell”规划；达到上限时返回明确错误，不静默挂起。上限行为由 `ssh_pane_creation_stops_at_transport_limit_cleanly` 固定验证。

## 4. 本次教训（检查清单）

1. **缓存持有 `Entity` 必须绑定生命周期清理**
   - 任何 `HashMap<Key, Entity<...>>` 缓存都要在 tab 关闭、pane 移除、工作区删除、pop-out/移交、主机关闭等所有出口删除；
   - 测试必须直接断言缓存 map 在关闭后为空。
2. **不要依赖“没有引用了自然析构”**
   - 删除工作区必须显式 `kill` 每个终端 session；否则只要还有面板/缓存持有实体，shell、SSH channel、watcher 都会继续存活。
3. **原生栈不是无限的**
   - Windows 默认主线程栈 1 MB；GPUI 递归绘制每层有真实栈成本；
   - 深布局先展平/限深，再用 PE 头栈保留兜底；改完要检查生成二进制 PE 的 `SizeOfStackReserve`。
4. **后台任务用弱引用 + 明确唤醒**
   - 远端 watcher 依赖 `Weak<SessionHandle>` 与 visibility sender；关闭时主动丢弃 sender，缩短退出延迟。
5. **析构不能替代显式关闭**
   - 通道断开/队列满时也要 `backend.close()`，确保 PTY/job/SSH channel 确定释放。
6. **压力测试必须覆盖本地 + SSH 两条路径**
   - 常态回归测边界和回收；`#[ignore]` 压力测试测速度、目标规模和关闭后的资源归零；
   - 压力测试参数用环境变量暴露，便于在测试机上调大规模。

## 5. 验证记录

- `cargo fmt --all -- --check`：通过
- `cargo test -p cobdeck`：293 passed / 5 failed / 2 ignored；5 个失败为分支既有测试（`app::deferred_restore_tests` 3 个焦点断言、`terminal_pane::tests` 2 个重连状态断言），与本次改动无关
- `cargo test -p cob-session`：63 passed / 4 failed；失败为本地 PowerShell/进程探测相关既有用例
- `scripts/check-layers.ps1`：通过
- 新增常规回归测试：`same_axis_split_chains_flatten_into_one_dock_split`、`a_long_same_axis_split_chain_renders_as_a_flat_dock`、3 个 `pane_docks` 回收测试、`ssh_pane_creation_stops_at_transport_limit_cleanly` 均通过
- 压力测试实测（Windows，debug 测试构建，默认规模 16 pane）：
  - 本地：16 个 pane 创建耗时 1.22 s（76.6 ms/pane），偏斜树深度 16，首次 render/park 3.9 s；全部 connected，关闭后 `space.panes` / `pane_docks` 为空
  - SSH（进程内服务器）：16 个 pane 实体创建耗时 375.8 ms（23.5 ms/pane），全部连接耗时 2.03 s（126.9 ms/pane）；关闭并 shutdown 连接池后 `server.active_connections == 0`

### 5.1 SSH 关闭残留复核（2026-12-24 补测）

- `cargo test -p cob-ssh`：lib 20 passed，`ssh_e2e` 28 passed（含新增 `a_refused_sftp_subsystem_closes_its_channel`），其余 opt-in ignored 不变。
- `cargo test -p cobdeck`：295 passed / 5 failed / 2 ignored；5 个失败仍是上文列出的分支既有用例。
- 进程内 SSH 压力（debug 测试构建，直接运行测试二进制）：
  - 16 pane：实体创建 144.5 ms（9.0 ms/pane），全部连接 912.1 ms；关闭全部 tab 后 shell channel 0、总 channel 0，空闲回收 1 条 transport 用时 462.8 ms，`shutdown` 20.8 ms，测试总耗时 1.46 s。
  - 64 pane：创建 710.0 ms，连接 11.19 s；channel 0，1 条 transport（469.7 ms），`shutdown` 20.2 ms。
  - 128 pane：创建 1.27 s，连接 33.88 s；channel 0，1 条 transport（521.2 ms），`shutdown` 20.3 ms。
  - 256 pane：创建 3.27 s，连接 176.95 s；channel 0，1 条 transport（473.0 ms），`shutdown` 20.3 ms。
- 根因复核（2026-12-25）：临时恢复旧 `build_node_layout` 的二叉投影后运行 `a_long_same_axis_split_chain_renders_as_a_flat_dock` 仍通过（0.02 s），证实 `gpui-base` normalize 已在绘制前压平同轴链，原测试不能区分投影改动；已更正 2.1 归因并在测试中直接断言 `collect_layout_children` 的 128 叶子结果。
- 缓存回收补测：新增 `disconnecting_a_host_releases_its_cached_pane_docks`、`rejoining_a_dead_host_releases_its_cached_pane_docks`、`replacing_a_preview_file_pane_releases_its_cached_dock` 均通过；`cargo test -p cobdeck` 298 passed / 5 failed / 2 ignored（5 个失败仍为分支既有焦点/重连用例）。
- 真实主机（`cobcsh@123.57.46.125`，OpenSSH 8.0 / csh 包装）：
  - 8 pane：6.57 s 通过，清理后会话/pty 进程与基线一致。
  - 100 pane（默认）：70.62 s 通过；两轮关闭后远端均为 `sshd` 会话进程 1、`pts` 进程 2，与基线一致。
  - 256 pane：首次在 15 s 清理窗口内曾见 18 个旧 pty 进程未退出（此时 `sshd` 会话进程已回落到 1）；放宽到 30 s 后 234.74 s 通过，清理后同样会话进程 1、`pts` 进程 2，与基线一致。判断为服务端集中回收滞后而非客户端残留；最终代码改为等待基线稳定并使用 60 s 上限，随后在 100 pane 复测通过。
