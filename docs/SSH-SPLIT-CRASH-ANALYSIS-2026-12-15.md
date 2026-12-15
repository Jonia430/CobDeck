# SSH 连接池、终端分屏慢与崩溃分析报告（2026-12-15）

> 目的：记录本轮排查到的现象、日志证据、已修复问题，以及在 Windows 上继续分析 `crash.dmp` 所需的步骤。
>
> 相关提交：
> - 崩溃版本：`6d9b9f5`（tag `v0.2.0`）
> - 修复提交：`34d5442 fix(ssh): harden pooled shell recovery and unify Beijing timestamps`
>
> 说明：Linux 开发机只做静态修改，未在 Linux 上编译；所有构建/测试需在 Windows 上完成。

## 1. 现象汇总

远程 SSH 窗口下：

1. 连接主机很快；之前保存了很多工作区，每个工作区有很多 tab/终端，终端默认按需延迟创建（deferred，符合预期）。
2. 点击一个延迟终端后，终端建立连接较慢，平均约 5 秒。
3. 存在 split 时，新建终端偶尔显示：
   ```text
   连接失败：server refused an SSH session channel:
   Failed to open channel (ConnectFailed)
   ```
   点击“重新连接”无效果，画面一直相同。
4. 达到 8 个终端左右再点击 split，出现卡死/崩溃；Windows 上生成了 `crash.dmp`，但状态目录没有 `panic.log`。
5. 顶部进度条/界面卡在约 80% 处（与上面的卡死现象同时出现）。
6. 日志时间戳比北京时间少 8 小时（`env_logger` 默认输出 UTC `Z`）。

## 2. 日志证据

用户提供的旧版本日志（尚未包含本次新增的阶段日志，时间仍为 UTC）：

### 2.1 ConnectFailed 反复出现

```text
[2026-12-15T20:24:01Z WARN  ...terminal]
pane 1.0 SSH pane p1a27703d415 xuyang@10.10.61.22: reconnect failed:
Server refused an SSH session channel: Failed to open channel (ConnectFailed)
```

### 2.2 连接中卡住后取消

```text
[2026-12-15T20:41:47Z INFO] 1.0 SSH pane p-6e45...: opening shell (generation 1)
[2026-12-15T20:41:55Z INFO] 1.0 SSH pane p-6e45...: kill
[2026-12-15T20:41:55Z INFO] 1.0 SSH pane p-6e45...: shell open cancelled
```

8 秒内没有 `shell result arrived`；随后 pane 被关闭并取消。没有 `panic.log`，说明不是普通的 Rust panic，至少不是能触发 panic hook 的路径（也可能是卡死/被关闭/原生崩溃，需要结合 `crash.dmp` 和 Windows 事件日志判断）。

### 2.3 新 split 正好耗时 10 秒

```text
[2026-12-15T03:14:00Z INFO] 1.0 SSH pane p1a277b155de_1 xuyangt@10.10.61.22: opening shell (generation 1)
...
[2026-12-15T03:14:10Z INFO] 1.0 SSH pane p1a277b155de_1 xuyangt@10.10.61.22: shell result arrived (generation 1)
[2026-12-15T03:14:10Z INFO] 1.0 SSH pane p1a277b155de_1 xuyangt@10.10.61.22: shell connected
[2026-12-15T03:14:10Z INFO] SSH shell xuyangt@10.10.61.22: first output arrived (57 bytes)
```

相差正好 10 秒，对应 `CHANNEL_SETUP_TIMEOUT = 10s`。旧代码里 anchor 包装命令失败时只有 debug 日志，随后静默回退到 unanchored shell；`request_shell(true)` 只发送请求不等待响应，所以返回时间落在 10 秒整的位置。日志中没有 `opened another transport`，说明这次慢不是连接池扩容，而是 **anchor 尝试超时后回退普通 shell**。

## 3. 根因分析

### 3.1 池化模型的容量与错误分类

0.1 版本每个终端独占一条 SSH 连接，单个 channel 失败只影响自己；现在多个 pane 共用一条 SSH transport，池层必须把 channel 失败分类后决定：换 link / 扩池 / 等待 / 返回给 pane。

当前（修复前）的预算：

- 每条 transport：总通道 `10`，shell 上限 `8`，SFTP `1`，为 control 预留 `1`；
- 8 个 shell 占满后，第 9 个终端进入 `open_overflow_channel`，持 `grow` 锁执行新的 TCP + KEX + 认证；
- 服务端 `MaxSessions` 可能低于客户端假设（或单连接会话数已满）。

### 3.2 `ConnectFailed` 没有被归类（重试无效的直接原因）

`crates/cob-ssh/src/lib.rs` 的 `channel_rejection` 原来只识别：

- `AdministrativelyProhibited` → `SessionLimit`
- `ResourceShortage` → `ResourceShortage`

`ChannelOpenFailure::ConnectFailed` 落入 `None`：

- 该 link 不会被标记为 `session_limit_reached` 或 `unhealthy`；
- 如果该 link 本地还有容量，`open_session_at_locked` 直接返回 `last_error`，不会 fallback 到其他 link，也不会 overflow 新建 transport；
- `control.is_connected_now()` 仍为 true（handle 没关闭），pane 的“重新连接”继续复用同一个失败 link，所以每次都得到相同错误和相同画面。

### 3.3 取消连接可能泄漏服务端 session 名额

`TerminalPane::start_remote` 原来用 `tokio::select!` 在取消时直接 drop `open_shell` future：

- `russh::Channel` 没有在 Drop 时发送 `CHANNEL_CLOSE` 的实现；
- 如果 channel 已经打开但仍处于 PTY/exec/anchor 阶段，drop 只会释放客户端本地 lease，服务端 session channel 可能保留到整条 transport 断开；
- 反复新建/关闭终端会累积服务端已占用 session，最终让后续 channel 打开被拒绝。

### 3.4 anchor 的作用与 10 秒慢

anchor 是每个 pane 的**远端 shell 进程身份标识**（PID + 启动时间 + SID + TTY）：

- 共享一条 SSH transport 后，所有 shell 都在同一个 sshd 下，不能再靠 sshd 父子树判断某个进程属于哪个 pane；
- 创建 shell 前先执行包装命令，打印隐藏 marker 后 `exec "$SHELL" -l`；
- 后续每 2 秒探测该 shell 的进程子树，用于远端 agent 状态、CWD 跟踪（quick-open / 拆分目录）、关闭标签时的运行中程序判断、shell 标题等；
- 初始目录本身不依赖 anchor（应用在 shell 连上后向 PTY 写 `cd -- <dir>`）。

旧实现把 anchor 尝试串行放在新终端建立路径里，并且失败超时是 `CHANNEL_SETUP_TIMEOUT = 10s`；服务端/登录壳包装（例如 ForceCommand、shell wrapper）不执行包装命令时，每个新终端都要等满 10 秒才回退。已改为 3 秒，并在同一连接上失败一次后记住 `anchor_unavailable`，后续终端直接走普通 shell。

### 3.5 隐藏终端探测开销

原来每个已连接的远端 pane 都独立运行 watcher，固定每 2 秒 `probe_processes` + `shell_cwd_for_pid`，不管是否可见。100 个终端会产生大量远端 `ps` 和 exec channel 压力。

### 3.6 其他池层边界

- `has_capacity` 同时检查分类名额和 total 名额；total 被 control 临时占用时，旧逻辑直接判定无容量并 overflow 新建连接，而不是等待短 exec 释放；
- `channel_open_session` 返回的非 `ChannelOpenFailure` 错误（Disconnect/SendError/IO 等）没有统一标记 link unhealthy；
- `grow` 锁等待没有受调用方 deadline 约束；
- 日志统一使用 `env_logger` 默认 UTC 时间，不符合北京时间要求。

### 3.7 崩溃现场（由 3.8 的 dump 分析继续收敛）

8 个终端 + split 时的卡死/崩溃目前没有 `panic.log`：

- 可能停在 `open_overflow_channel` 的扩容认证 / `grow` 锁等待；
- 也可能是原生崩溃、栈溢出或 UI 进程被外部终止。

Win10 上实际生成的 `cobdeck.exe.284372.dmp` 已把故障缩小到 GPUI 的绘制路径，见 3.8。

### 3.8 Win10 v0.2.0 崩溃 dump 定位（2026-12-15 补充）

本次崩溃的 exe 是本机安装的 v0.2.0 包 `D:\NiceTools\CobDeck\cobdeck.exe`（61,841,920 字节，SHA-256 `053BD6C3433D26E545E2C3DCBE4B8C3CA3CE9F42DB370A766F32269A2DCD98D2`），对应提交 `6d9b9f5`，**不包含** `34d5442` 的 SSH 修复。因此新版本的日志不能直接解释这次崩溃，`34d5442` 的 SSH 连接池修改也没有覆盖下面这条 UI 绘制路径。

用户提供的 Win10 崩溃分析截图包含以下关键事实：

- `cobdeck.exe.284372.dmp`（64 位）：异常码 `0xC000041D STATUS_FATAL_USER_CALLBACK_EXCEPTION`；崩溃线程 15016；RIP 为 `cobdeck.exe+0x9227C7`，该指令调用 `cobdeck.exe+0xa5a1a0`。
- 用安装包 exe 的 PE 映像按 RVA 反汇编，并与 `6d9b9f5` 同源构建的符号表对照，得到：
  - `+0x922760`：`<SmallVec<[gpui::element::GlobalElementId; 2]> as FromIterator<GlobalElementId>>::from_iter<Cloned<Iter<GlobalElementId>>>`；
  - `+0xa5a1a0`：上述 `SmallVec` 的 `try_grow`，最终调用 Windows 进程堆（`HeapAlloc`/`HeapReAlloc`）；
  - 4 个调用点为 `gpui::elements::div::Interactivity::paint_mouse_listeners`（2 处）、`paint_scroll_listener`、`paint_hover_group_handler`。
- 这 4 个调用点都来自 `gpui-fast/src/fast/retained.rs` 的 `enclosing_retained_subtrees(window)`：绘制 `Div` 时为了注册 hover / scroll / group-hover 监听器，克隆 `Window.retained_state.subtree_stack`（`Vec<GlobalElementId>`）。
- 因而这次崩溃发生在 **UI 绘制阶段**（Win32 窗口回调中执行 `Div` 绘制与事件监听器注册），不是 SSH transport 扩容、Tokio 认证或 `grow` 锁等待。`0xC000041D` 表示异常从用户回调边界逃逸；结合 v0.2.0 已安装 `panic.log` hook 但没有生成 `panic.log`，证据更符合原生异常/堆分配失败，而不是普通可 unwind 的 Rust panic。

截图中的两处判断需要修正：

- **`cobdeck.exe` 不是搜狗输入法进程。** 它是 Rust/GPUI 应用；中文 Windows 上 GUI/文本输入进程加载 `SogouPY.ime`、`SogouTSF.ime`、`PicFace64.dll` 等 IME DLL 是正常注入/输入法组件行为，不能据此把崩溃归因于输入法或把 `cobdeck.exe` 的代码称为“C++ 模板辅助方法”。
- **`crashrpt.exe.221960.dmp` 与 CobDeck 无关。** 这是 32 位搜狗 CrashRpt 上报进程自身的 `0xC0000409`（`FAST_FAIL_STACK_COOKIE_CHECK_FAILURE`），栈在 `wininet.dll` 的网络下载路径；CobDeck 不导入 `wininet.dll`/`urlmon.dll`/`winhttp.dll`，也没有链接 CrashRpt。两份 dump 间隔约 6 秒不表示 CobDeck 连续发生两次同类崩溃。

当前只能确认到 `gpui-fast 0.1.19` 的 retained-subtree 绘制路径与 Windows 堆分配失败/原生异常；要区分“堆已被更早的 native 代码破坏”“`subtree_stack` 异常增长/损坏”还是渲染/终端 native 依赖越界，仍需要该 dump 的完整异常上下文与调用栈（`!analyze -v`、`.ecxr; kv`、`~*k`、`lm`）或同构建 PDB。注意：解析模块 RVA 不需要全内存 dump，匹配的 exe/PDB 即可；全内存 dump 只在需要检查堆内容和损坏痕迹时才有必要。

可用于隔离验证（不是最终修复）的环境变量是 `GPUI_VIEW_RETENTION=0`：v0.2.0 的 `gpui-fast` 会关闭 view retention，`subtree_stack` 保持为空，`enclosing_retained_subtrees` 不再走 `SmallVec::try_grow` 的堆分配路径。若设置后不再崩溃，可确认问题由 retained-subtree 绘制路径触发；若仍崩溃，说明在进入该路径之前已有更底层的内存破坏。

## 4. 已完成的修复（提交 `34d5442`）

### `crates/cob-ssh/src/lib.rs`

1. `channel_rejection` 将 `ChannelOpenFailure::ConnectFailed` 与 `AdministrativelyProhibited` 一样归为 `SessionLimit`；被拒绝的 link 标记饱和，自动尝试其他 link 或 overflow 新 transport。增加回归测试 `shell_open_grows_a_transport_after_connect_failed_rejection`。
2. `open_channel` 对非 `ChannelOpenFailure` 的 transport 级错误统一 `mark_unhealthy()`。
3. 新增 `PendingShellChannel`：未来被 drop/提前返回时自动发送 `CHANNEL_CLOSE`，避免服务端 session 泄漏。
4. 新增 `ANCHOR_SETUP_TIMEOUT = 3s`；anchor 失败日志升级为 warn 并附带远端输出预览（sanitize 后最多 160 字节）。
5. `ControlInner.anchor_unavailable`：同一连接 anchor 失败一次后，后续 shell 直接走普通 shell；主机重连创建新 `SshControl` 后会重试一次。
6. `open_session_at_locked` 增加 `waiting_for_total_budget`：当分类名额存在、只是 total 被 control 临时占满时等待释放，不再误扩池。
7. `open_overflow_channel` 的 `grow` 锁获取受 deadline 约束；增加阶段日志（等待/获得锁、开始扩容、认证耗时、失败/超时、完成耗时）。
8. `open_shell` / anchor 阶段增加耗时 debug 日志。
9. 调整 `read_shell_anchor` 超时/异常错误，包含已接收字节数和输出预览。

### `apps/desktop/src/terminal_pane.rs`

1. 取消远程连接时不再立即 drop `open_shell` future：最多等 5 秒收尾；若期间成功则立即 `kill` 新 session，配合 `PendingShellChannel` 避免泄漏。
2. watcher 改为按可见性调度：
   - 当前可见 pane：2 秒探测进程 + CWD；
   - 隐藏但有 agent/前台进程：保持 2 秒探测（不做 CWD），保证后台 agent 完成通知及时；
   - 隐藏且空闲：停止周期探测，等待可见性变化；
   - 可见性变化立即触发探测；隐藏时的 CWD 在重新显示时刷新。
3. 通过 `tokio::sync::watch` 从 `TerminalPane::set_visible` 通知 watcher，使用 `send_replace` 避免尚未订阅时丢状态。

### 时间与时区

1. 新增 `crates/cob-brand/src/time.rs`：
   - `beijing_log_timestamp()`：`YYYY-MM-DDTHH:MM:SS+08:00`
   - `beijing_clock_time()`：`HH:MM:SS.mmm`
   - 纯标准库实现，固定 UTC+8（中国无夏令时），含跨日、毫秒、闰日测试。
2. `apps/desktop/src/main.rs`：`env_logger` 自定义格式统一输出北京时间；`panic.log` header 改为 `=== panic at <北京时间> ===`。
3. `crates/cob-term-gpui/src/lib.rs`：终端行时间戳 gutter 改用固定北京时间；移除 `chrono` 依赖并同步 `Cargo.lock`。
4. `apps/desktop/README.md` 补充日志时间说明。

## 5. Windows 上继续验证的步骤

### 5.1 构建与测试

```powershell
cargo test -p cob-brand
cargo test -p cob-ssh
cargo test -p cob-term-gpui
cargo test -p cobdeck
.\scripts\check-layers.ps1
```

### 5.2 复现并收集新日志

```powershell
$env:COBDECK_STATE_DIR = "$PWD\target\debug\ssh-crash-logs"
$env:RUST_LOG = "debug"
.\scripts\dev.ps1
```

日志与 panic 日志位置：

- 显式设置 `COBDECK_STATE_DIR` 时：该目录下的 `cobdeck.log` / `panic.log`；
- 未设置时优先 `<exe 目录>\.cobdeck\`（`dev.ps1` 为 `target\debug\.cobdeck\`）；
- exe 目录不可写时回退 `%APPDATA%\cobdeck\`。

新日志中时间应为 `+08:00`，重点查找：

| 日志 | 含义 |
|---|---|
| `PID anchor failed after 3s: ... (received N bytes: ...)` | anchor 包装失败原因与远端输出预览 |
| `PID anchor disabled for this connection; later shells open directly` | 该连接后续直接走普通 shell |
| `transport refused another session channel; rotating to another transport` | 服务端拒绝了 channel，正在换 link |
| `opening another transport for shell capacity` | 9 个 shell 后开始扩容新 SSH 连接 |
| `waiting/acquired transport grow lock` | 是否卡在并发扩容串行锁 |
| `overflow transport failed/timed out after ...` | 新 transport 认证失败/超时及耗时 |
| `session channel opened after ...` / `PTY requested after ...` / `PID anchor received after ...` | open_shell 各阶段耗时，用来定位是否仍卡在 anchor/PTY/exec |

预期行为：

- 普通连接若支持 anchor：新终端应快速完成，不再等 10 秒；
- 若服务端不执行/不支持 anchor：首个终端最多等约 3 秒，之后同一连接的新终端直接普通 shell；
- 服务端会话满/ConnectFailed：应打印旋转日志并自动新建 transport，而不是让重试一直复用失败 link。

### 5.3 分析 `crash.dmp`

先确认文件类型：

```powershell
Format-Hex .\crash.dmp -Count 16
# 开头 4D 44 4D 50 -> MDMP，Windows minidump
```

推荐使用 WinDbg（现代版）：

```powershell
winget install Microsoft.WinDbg
WinDbgX.exe -z "C:\path\to\crash.dmp"
```

WinDbg 命令窗口：

```text
.symfix C:\symbols
.reload
!analyze -v
.ecxr
kv
~*k
lm
```

如果 stack 中 `cobdeck.exe` 只有地址没有函数名，把**产生该 dump 的同一构建**的 exe/pdb 所在目录加入符号路径（需要与 dump 对应的 commit/构建一致）：

```text
.sympath+ C:\path\to\target\debug
.reload /f
```

也可以使用 Windows SDK 的 `cdb.exe` 直接输出到文件：

```powershell
$env:_NT_SYMBOL_PATH = "srv*C:\symbols*https://msdl.microsoft.com/download/symbols"
& "C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe" `
  -z .\crash.dmp `
  -logo .\crash-analysis.txt `
  -c ".symfix C:\symbols; .reload; !analyze -v; .ecxr; kv; ~*k; lm; q"
```

重点关注：

- 异常码：`0xC0000005`（访问冲突）、`0xC00000FD`（栈溢出）、`0xC0000409`（fail-fast）等；
- faulting module 是 `cobdeck.exe`、`gpui`/渲染相关 DLL，还是系统 DLL；
- 出错线程栈是否在 `russh` / `tokio` / `connect_transport` / `open_overflow_channel` / `gpui`；
- 如果进程卡死而非崩溃，`~*k` 看所有线程是否都在等待，是否出现锁/通道阻塞；
- 若 `panic.log` 为空，检查 Windows 事件查看器和 WER：
  ```powershell
  Get-WinEvent -FilterHashtable @{LogName='Application'; Level=2; StartTime=(Get-Date).AddDays(-1)} |
    Where-Object { $_.Message -match 'cobdeck|CobDeck' } |
    Format-List TimeCreated, ProviderName, Id, Message
  ```
  以及 `%LOCALAPPDATA%\CrashDumps\`、`%ProgramData%\Microsoft\Windows\WER\ReportArchive\` / `ReportQueue\`。

注意：dump 可能包含终端内容、路径或内存中的凭据信息，不要公开上传完整 dump；分享调用栈文本即可。需要提供的关键输出：

- `!analyze -v` 完整结果；
- `.ecxr` 后的 `kv`；
- `~*k`（线程栈汇总）；
- 若应用符号缺失，给出 `lm` 中包含 `cobdeck` 的模块行和对应构建路径。

### 5.4 仍需关注/后续项

- 8 终端 + split 的崩溃在 v0.2.0（`6d9b9f5`）上已由 dump 将故障缩小到 `gpui-fast` 的 `Div` 绘制 / `enclosing_retained_subtrees` 堆分配路径，但原生异常的根本诱因仍需完整异常上下文/调用栈或同版本 PDB 才能确认；`34d5442` 只修复 SSH 池与日志问题，不能视为已修复该崩溃。先用 `GPUI_VIEW_RETENTION=0` 做隔离验证，再按 5.2/5.3 收集完整 `kv`/`lm` 输出。
- `ChannelOpenFailure::Other { code }` 等未知服务端错误目前仍作为普通错误返回，没有统一重试策略。
- 强制取消超过 5 秒后 drop 正在 `channel_open_session()` 的 future，理论上仍存在极小的确认回包竞态；如果 dump/日志显示服务端 session 仍泄漏，需要进一步处理。
- `split_pane` 当前远端取的是 `cwd_display()`（保存的 `start_dir`），不是实时 `working_dir()`；源 pane `cd` 后再 split 会回到旧目录，需要单独决定是否改为实时路径（会依赖 anchor 上报的 CWD）。
- 后续修复：PTY+exec anchor 被网关忽略时，会打开普通 shell 并用同一 transport 的无 PTY `ps` 前后快照差分恢复 anchor，因此正常的堡垒机/登录包装环境仍可获得远端 agent 状态、实时 CWD、关闭运行中程序判断和 shell 名称标题；只有无法确认唯一新增终端分支时才保持不可用。
- SFTP 缓存 subsystem 在所属 link 故障时不会主动标 unhealthy，需要下一次 channel 操作触发。
- 隐藏 pane 有 agent/前台进程时仍按 2 秒探测，保证完成通知及时；大量后台 agent 同时运行时仍有 `ps` 开销，后续如需进一步优化可考虑按连接批量探测或共享 `PS_COMMAND` 快照。
