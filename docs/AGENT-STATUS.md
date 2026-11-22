# Agent 状态检测（Herdr 对齐）

更新于 2026-10-31。实现位置：`crates/cob-agent/src/detect.rs`、`crates/cob-agent/src/process.rs`（进程树归属与 `ps` 解析）、`crates/cob-agent/src/status.rs`、`crates/cob-session/src/process.rs`（本地平台枚举与监听线程）、`crates/cob-session/src/actor.rs`、`crates/cob-session/tests/agent_ui_capture.rs`（S1 真实 UI 采集器）、`crates/cob-ssh/src/lib.rs`（远端探测）、`apps/desktop/src/app.rs`（远端监听循环）。执行顺序见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P7；其余 Agent UI 核对的逐项清单只在本文 P3 维护。

参考实现：Herdr v0.9.5（Apache-2.0）的 `src/detect/manifest.rs`、`src/detect/mod.rs`、`src/pane/agent_detection.rs`、`src/detect/manifests/*.toml`。本项目的规则是按这些清单重写的子集，不是原样复制；语义（大小写、门结构、优先级、回退）已按源码对齐。

## 已确认的产品取舍

- **不做 token 消耗、工具调用历史**。
- **终端就是 Agent 交互区**：不做专用 composer/chat pane。
- **状态只在终端 pane 上展示**，不新增独立 Agent 状态面板。
- 文件路径拖拽的落点就是终端 pane（P7 已完成）。

## 数据流

```text
Terminal (actor 线程，唯一 VT)
  ├── OSC 7501 / OSC 133 ──┐
  ├── visible_lines() 100ms（软渲染 ~200ms）│（仅对带屏幕清单的 agent）
  └── 标题 ────────────────┤
                           ▼
                 StatusTracker（cob-agent，纯逻辑）
                           ▲
本地进程监听 750ms ────────┤
  └── 枚举 shell 后代 → identify_agent → Feed::Agent
SSH exec 探测 2s（软渲染 5s；空闲 15s）───┘
  └── echo $$ + ps → identify_agent_from_ps → set_agent_from_process
                           ▼
              SessionMeta → SessionEvent → UI
```

- 屏幕采样：actor 每 `SCREEN_POLL = 100ms` 读取一次可见屏幕；`tracks_screen()` 为 false 的会话（普通 shell、无清单 agent）不读屏。
- 不复制网格、不解析 ANSI 重放；`visible_lines` 只读**当前可见**的行，忽略 scrollback 视口偏移。
- 屏幕清单是 UI 语义检测，不改变终端字节流，也不影响 resize/DEC 2026 契约。
- 完成锁存（2026-11-20）：Agent 从 `Working/Thinking/Waiting/Blocked` 回到 `Idle` 时，`StatusTracker` 置 `SessionMeta.finished_unread`，工作区行据此显示绿色的“已结束”数量，会话行也只在锁存有效时显示绿灯；只有 agent 已归属且确实工作过才置位（`Starting → Idle` 不算）。pane 在屏幕上可见时 `sync_pane_visibility` 发送 `Command::MarkSeen`（`SessionHandle::mark_seen`）清除锁存；新的一轮工作、切换/退出 agent 或 pane 退出也会清除。清除后会话行回到中性灰，闪烁黄色始终只表示当前确实在 `Working`。锁存只存在于内存，随 `MetaChange.finished` 唤醒界面。

## Agent 归属（进程树，P1 已完成）

Windows ConPTY 没有 Unix 的“前台进程组”（Herdr 的 Windows beta 也把它列为不支持），所以本地 pane 采用与 Herdr 相同的替代方案：**扫描 pane shell 的后代进程**，而不是查询前台进程组。**进程是唯一的 Agent 归属来源，输入的命令不参与归属**：

1. **进程树**（`cob-session` 的监听线程，每 `PROCESS_POLL = 750ms`）：枚举 shell 的后代，交给 `cob-agent::identify_agent`。匹配顺序是：可执行文件本身是已注册 agent → 脚本宿主（`node`/`bun`/`python`）的命令行指向 agent 包或脚本（`AgentDefinition.packages` 的路径片段，例如 `@earendil-works/pi-coding-agent`，覆盖入口是通用 `dist/bundle/cli.js` 的 npm 包）→ shell（`sh -c`/`cmd /c`/`powershell -Command`）的命令行是 agent 命令。最深的匹配胜出（最接近当前实际运行的进程），同深度取创建顺序更晚者。shell 根进程本身也参与匹配，覆盖 `exec` 替换 shell 或以 agent 作为 pane 程序的场景。
2. **用户输入的启动命令不产生 Agent**：终端里输入 `claude` 不会显示徽标，只有扫描到真实的 `claude` 进程才会。没装 CLI 的服务器、拼错命令或手动 `ssh` 到另一台机器后再启动 Agent，都不会留下假会话。因此 `cob-agent` 不再解析输入行，`LineEditor` / `is_agent_exit` 已删除；`recognize_command` 只用于识别**进程命令行**里的 shell 包装（`sh -c claude` 等）。
3. 进程确认后来源为 `process`；进程消失（扫描/探测明确看到没有 agent）时徽标立即清除。远端探测的 `Snapshot(None)` 同样清除；`Unavailable`（缺 `sh`/`ps`、超时、布局异常）不改变现有徽标，但**也不再回退到输入命令**——该 pane 暂时没有 Agent 归属，等探测恢复后由下一个真实进程结果决定。
4. 每次扫描都会重新上报匹配结果（actor 对相同 id 无操作）。这样同 shell 下另一个 agent 进程的归属变化会在下一次扫描纠正。

平台实现：

- Windows：`CreateToolhelp32Snapshot` 枚举 PID/PPID/可执行名，对脚本宿主和 shell 用 `NtQueryInformationProcess(ProcessCommandLineInformation)` 读取完整命令行（只对需要分类的进程调用）。
- Linux：读取 `/proc/<pid>/stat` 与 `/proc/<pid>/cmdline`。
- macOS：暂不枚举本地进程（`platform::SUPPORTED = false`）。本地 pane 因此不显示 Agent 徽标（不会退回输入命令识别）；SSH pane 仍由远端探测归属。
- 监听线程独立于 actor，扫描失败不会阻塞终端输出或 resize；首个快照可能看不到刚创建的 shell，因此**只有 shell 连续 3 次（约 2.25s）不在进程表中**才停止监听。"树里没有 agent" 是另一种结果，监听线程会持续按 750ms 轮询并继续上报空结果，供 actor 判断输入提示是否应当过期。2026-11-05 修复：此前 `scan` 用同一个 `Ok(None)` 表示“shell 不存在”和“没有 agent”，监听线程在 pane 打开约 2.25s 后就会退出，用户随后才启动的 `claude` 永远不会被发现；`ScanOutcome::{ShellMissing, Agents}` 把两种结果分开。
- 根视图刷新（2026-11-05）：`SessionEvent::Meta` 由 `TerminalView` 消费，而侧栏 Agent 列表、标签与状态点由根视图绘制。`TerminalView` 现在只在 "agent / 状态 / 标题" 这组可见字段变化时发出 `TerminalViewEvent::MetaChanged`，应用订阅后 `cx.notify()`；否则 agent 启动或退出后界面会一直停留在上一次无关交互时的状态（Agent 已退出仍显示徽标）。
- 快照共享（2026-11-02）：整张进程表在所有 pane 之间按 `SNAPSHOT_TTL = 1s` 共享，命令行按 `COMMAND_TTL = 2s` 缓存（`cob-session/src/process.rs`）。此前每个 pane 每 750ms 各自枚举全表并为全部后代读命令行，pane 越多开销越大；现在 N 个 pane 约等于每秒一次快照。每个 pane 只复制并分类自己的子树（shell + 后代），归属延迟最坏增加约一个轮询周期。新建 pane 会立即让共享快照失效，避免刚启动的 shell 被旧表判成“不存在”。
- 快照失败的计数与“shell 消失”分开：连续 40 次（约 30s）快照失败才停止监听，短暂的枚举错误不会再让该 pane 永久失去归属。

`probe_version`（Settings → Agents 的刷新）会读完 `--version` 的输出（只保留前 64 KiB，其余排空丢弃，避免子进程写满管道阻塞），并且**以退出码判定**：非零退出视为探测失败，不再把首行输出当成版本号。

验证：

- `cob-agent::process` 纯逻辑单测覆盖直接匹配、npm/Node 包路径、`cmd /c`、`sh -lc`、`echo claude` 误报、最深匹配、树外进程、根进程即 agent，以及 npm 包入口为通用 `cli.js` 的 Pi（`node_wrapper_matches_the_pi_package_entry_point`）。
- 真实 Pi（`@earendil-works/pi-coding-agent`，npm 全局安装）：实测 Windows 进程命令行为 `node "<...>\\npm\\node_modules\\@earendil-works\\pi-coding-agent\\dist\\bundle\\cli.js"`，与本仓库的 `packages` 规则一致（2026-11-06 核对；真实窗口里的徽标验证仍需人工跑一次）。
- `cob-session` 集成测试用改名为 `claude.exe` 的 `cmd.exe` 验证 Toolhelp/命令行枚举、监听线程的启动与退出上报；`watcher_keeps_polling_until_an_agent_starts_later` 让 shell 先空转超过 3 个轮询周期再启动 agent，断言监听线程仍然存活并完成归属；actor 测试验证本地 PowerShell 会话中按路径启动的 agent 能被归属、进程退出后徽标清除。
- actor 测试 `a_typed_agent_command_does_not_create_an_agent`（输入 `claude` 不产生徽标）与 `the_process_probe_is_the_only_attribution_source`（SSH 探测结果设置/清除 Agent，来源必须是 `process`）。

## SSH 远端归属（P2 已完成）

远端没有本地进程表，但 SSH 通道的父子关系足够定位 pane：sshd 为每条会话通道（交互 shell 和 exec 命令）各 fork 一个子进程，因此**交互 shell 与 exec shell 是兄弟进程**。探测命令在 exec 通道执行：

```sh
sh -c 'echo $$; ps -axo pid,ppid,args 2>/dev/null || ps -eo pid,ppid,args || ps -A -o pid,ppid,args'
```

- 命令体放在 `sh -c` 里执行，**不依赖登录 shell 的语法**：fish 没有 `$$`（它用 `$fish_pid`），但 `sh -c '…'` 在 fish / bash / zsh / csh 下都成立；Unix 主机只要运行 Agent CLI，就一定有 `sh`。
- `$$` 给出探测 shell（通常是内层 `sh`）的 PID。解析时从它向上最多走 4 层，找到第一个“除探测分支外还有交互 shell 子进程”的祖先，也就是本次连接的 sshd。这样同时覆盖：
  - login shell 把命令 `exec` 成 `sh`（探测 shell 直接挂在 sshd 下）；
  - fish/bash 保留一层 login shell，再 fork `sh`（探测 shell 挂在 login shell 下）。
- 根节点识别有两条路：优先看祖先进程名是否为 `sshd` / `sshd-session` / `dropbear`，并要求它还有其他子进程（防止截断快照误报“没有 agent”）；名称被改（容器/自定义服务端）时，退回“除探测分支外还有交互 shell 子进程”的判断。**最近的 sshd 命名祖先就是根，不再继续向上爬到监听器**：容器里 `sshd -D` 常是 PID 1，监听器的其他子进程属于别的会话，爬上去会把别人的 agent 算到本 pane；找不到可信根时返回 `Unavailable`。交互 shell 用进程名识别（`-bash`、`-fish`、`-zsh`、`dash`、`ksh`、BusyBox 的 `busybox sh` / `ash` / `hush` 等），所以登录 shell 是 `tmux`/`screen` 这类非 shell 程序时也能找到根；`sftp-server`、`busybox httpd` 之类的非 shell 兄弟不会被误当成交互会话。
- `ps` 依次尝试 procps/BSD（`-ww -axo`）、BusyBox/兼容（`-w -A -o`）、BusyBox 默认全进程（`-w -o`）、无宽输出（`-A -o`）。所有形式都要求宽输出：exec 通道没有 TTY，procps 与 BusyBox 默认按 80 列截断 `args`，长脚本路径会被切掉；`-e` 不使用，因为 BusyBox 的 `-e` 是“显示环境变量”，会把 `KEY=value` 混进命令行。解析在 `cob-agent::identify_agent_from_ps`，与本地共用 `identify_agent` 的匹配规则（直接可执行名、node/bun/python 包装、`sh -c` 包装、最深匹配）。
- 结果包装成 `ProcessProbe`：`Snapshot(Some)` / `Snapshot(None)` / `Unavailable`。以下情况都是 `Unavailable`，**不会清除**现有徽标：`ps` 缺失、`sh` 缺失、超时、输出截断、找不到探测 shell 或祖先、没有可识别的交互 shell 兄弟（说明不是预期的 sshd 布局）。
- `apps/desktop/src/app.rs` 每 2 秒探测一次，每次都重新上报匹配结果（actor 对相同 id 无操作）。`Snapshot(None)` 也会上报并立即清除现有徽标；`Unavailable` 不清除，也不回退到输入命令。任务持有 `Weak<SessionHandle>` 并在每轮检查，pane 关闭后自动停止，不会拖住 SSH 连接。
- `SshControl::probe_agent` 复用现有 exec 通道；每次探测是一次独立 channel，受连接上 6 个通道的信号量约束。

真实主机验证（2026-10-29）：

- 主机：Alibaba Cloud Linux 8（kernel 5.10），OpenSSH，`procps-ng 3.3.15`。
- 无 agent 时返回 `Snapshot(None)`，证实“exec shell 的父进程即连接 sshd、交互 shell 是其兄弟”的布局在真实 sshd 上成立。
- 把一个改名的 `sleep` 放到 `/tmp/cobdeck-probe/claude` 并后台启动后，探测返回 `Direct` 归属（pid 正确）；`pkill` 后回到 `Snapshot(None)`。
- 该流程固化为 opt-in 测试 `crates/cob-ssh/tests/remote_probe_e2e.rs`，缺少 `COBDECK_TEST_SSH_*` 环境变量时自动忽略；凭据只从环境变量读取，不写入仓库或日志，测试结束会清理临时文件。
- 2026-11-01 起探测命令改为 `sh -c` 包装并向上寻找 sshd 根；上面的真实主机验证是旧命令的结果。包装后的路径由合成快照覆盖（含 fish、exec 优化、非 shell 兄弟），尚未在真实主机重跑；可用同一 opt-in 测试复核。

已知限制：

- 远端登录 shell 本身不再要求 POSIX 语法（fish 通过 `sh -c` 正常工作）；但主机必须提供 `sh` 和可用的 `ps`。两者都缺失时该 pane 暂时没有 Agent 归属（不回退到输入命令）。
- 依赖 OpenSSH/Dropbear 的“每通道 fork 子进程、父进程是连接 sshd”布局；容器或异常的 sshd 包装会让兄弟检查失败，从而返回 `Unavailable`（安全退化，但不归属）。
- 真实主机只验证了 procps-ng 分支；BusyBox `ps`、容器内 sshd 仍是**合成输入**覆盖（2026-11-06），尚未在真实 BusyBox/容器主机上实测。fish 登录 shell 用合成的 `fish -c sh -c …` 快照覆盖（2026-11-01），未在真实 fish 主机上实测；非 shell 登录程序（如 tmux）也有合成覆盖。其他合成测试覆盖典型布局、exec 优化、无匹配、缺 `ps`、缺兄弟会话和其他登录会话隔离。
- 2026-11-06 S4 合成覆盖：BusyBox 头行与 `-ash` 登录 shell、`busybox sh` applet、非 shell applet（`busybox httpd`）不锚定根、无 PPID 的默认 `ps` 输出判为 `Unavailable`；容器里 `sshd -D` 为 PID 1 时根仍取连接进程、`sshd-session` 命名、被改名的根通过 shell 兄弟识别、PID 命名空间边界缺失父进程判为 `Unavailable`；以及“连接进程无可见兄弟时不向监听器上爬，避免串到其他会话的 agent”。

## 判定顺序

1. **集成上报（OSC 7501）**：8 秒内有效，作为权威状态。
2. **可见审批覆盖**：屏幕清单匹配到 `visible_blocker` 的 blocked UI 时，覆盖非 blocked 的集成上报；集成已经报 blocked 则保持。
3. **版本化清单选择**：先按运行中客户端版本选择精确版本、semver 范围或无版本条件的通用清单；版本专用清单不匹配时不能套用。
4. **屏幕清单**：按优先级取最高匹配规则；同优先级先定义者胜。规则支持 `contains`（大小写不敏感、全部命中）、`regex`（全部命中）、`line_regex`（每个模式至少命中一行）、`any`/`all`/`not` 门，以及 `visible_idle`/`visible_blocker`/`visible_working`。
5. **无匹配**：有适用清单但屏幕规则没命中时回退 `Idle`；没有适用 manifest 时状态为 `Unknown`，不能伪装成空闲。
6. **Working → 普通 idle 防抖**：没有可见 idle chrome 时，需要 3 次观察（上限 700ms）才发布 Idle；显式 prompt 或 blocker 立即发布。
7. **无清单 agent / 普通 shell**：沿用输出节奏 + 等待关键词的启发式。

状态映射：Herdr 的 `working/blocked/idle/unknown` → CobDeck 的 `Working/Blocked/Idle`；`skip_state_update` 规则（transcript viewer、model picker）不改变当前状态。CobDeck 额外的 `Waiting/Thinking` 仍可由 OSC 7501 或通用启发式产生。

## 覆盖矩阵

| Agent | 清单 | working | blocked | idle | 备注 |
| --- | --- | --- | --- | --- | --- |
| Claude Code | ✅ | ✅ | ✅ | ✅ | 2.1.316 实测（S1）；含 MCP elicitation、dynamic workflow、/btw overlay |
| Codex | ✅ | ✅ | ✅ | ✅ | 含 trust directory、startup update、弱 blocker |
| Gemini | ✅ | ✅ | ✅ | 回退 | 规则来自 Herdr v0.9.5 |
| OpenCode | ✅ | ✅ | ✅ | 回退 | 含进度条 working |
| Cursor Agent | ✅ | ✅ | ✅ | 回退 | 含 write/command approval、spinner |
| Amp | ✅ | ✅ | ✅ | ✅ | 标题规则 + approval footer |
| Pi | ❌ | 启发式 | 启发式 | 启发式 | npm 包 `@earendil-works/pi-coding-agent` 已能归属（2026-11-06 核对真实进程命令行）；屏幕清单待真实 UI 采集 |
| aider / crush / goose 等 | ❌ | 启发式 | 启发式 | 启发式 | 后续补清单 |

## 状态诊断（P3，诊断入口已完成）

`SessionMeta.diagnostics: AgentDiagnostics` 是只读、不持久化的证据快照，随每次 `evaluate` 更新：

| 字段 | 含义 |
| --- | --- |
| `has_manifest` | 当前 agent 是否有屏幕清单 |
| `screen_rule` | 最近一次屏幕检测命中的规则 id（如 `permission_prompt`） |
| `visible_idle/blocker/working` | 命中的规则是否代表实时可见的 UI |
| `integration` / `integration_age_ms` | 8 秒 TTL 内的 OSC 7501 状态与年龄 |
| `reason` | 当前状态的判定层：`starting` / `integration` / `visible_blocker` / `screen_manifest` / `idle_fallback` / `pending_idle` / `heuristic` / `exited` |

命令面板（`Ctrl+Shift+P` / `Ctrl+P`）新增 **Explain agent state**：只读弹窗展示 agent（来源只可能是 `process`）、状态、判定层、屏幕清单与否、命中规则、可见证据和集成上报。Esc 或 Close 关闭，不改变终端或编辑器状态。这对应 Herdr 的 `agent explain`，但只暴露证据，不暴露规则表。

两条证据生命周期规则（2026-11-01）：

- 进程探测每次都会把「同一个 agent」重新上报；`set_agent` 在 agent 未变化时**不再清空**屏幕规则和可见证据，否则阻塞中的审批框会在每个探测周期闪回 idle。
- `StatusTracker::exit` 会清空 `screen_rule` 与 `visible_idle/blocker/working`：进程已经结束，再显示「正在工作时被阻塞」的证据只会误导排查。

测试：`diagnostics_explain_a_screen_rule`、`diagnostics_explain_the_visible_blocker_override`、`diagnostics_explain_the_generic_heuristic`、`exit_clears_the_screen_evidence`、`repeating_the_same_agent_keeps_the_screen_state`。

## 真实 Claude Code UI 验证（S1，2026-10-31）

方法：新增 opt-in 采集器 `crates/cob-session/tests/agent_ui_capture.rs`，用 `spawn_local` 在 ConPTY 里启动 PowerShell，再按用户方式输入 `claude`；按场景驱动键盘（Enter、Esc、Ctrl+O、resize、`/exit`），记录每一幕的可见屏幕、`SessionMeta` 判定层和 `detect()` 结果，写到 `crates/cob-session/target/agent-ui/<stamp>/`（构建产物，不入库）。默认 ignored，且需显式开启：

```text
COBDECK_AGENT_UI_CAPTURE=1 cargo test -p cob-session --test agent_ui_capture -- --ignored --nocapture
```

环境：Claude Code 2.1.316（Windows 11、ConPTY、100×32，窄屏 40×32）。审批框用 `--permission-mode manual` 加会话级 `permissions.ask` 强制显示（用户自己的 allow 规则会直接放行）；采集器会清除嵌套会话标记 `CLAUDECODE` / `CLAUDE_CODE_CHILD_SESSION`。

| 场景 | 真实屏幕证据 | 修正前判定 | 现在判定 |
| --- | --- | --- | --- |
| 首次进入目录 | “Quick safety check: …” + 编号选项 + Enter/Esc | `blocked_form` | `workspace_trust`（Blocked） |
| 空闲输入框 | `❯` + 分隔线 + 模式页脚 | `prompt_idle`（正确） | 不变 |
| 生成中 | 标题 `◐ Claude Code` + “· Processing…” + “esc to interrupt” | `osc_title_working`（正确） | 不变 |
| 写入审批 | “Do you want to create …?” + `1. Yes` / `3. No` | 仅靠 `amend_hint`（“Tab to amend”）兜底 | `permission_prompt`（Blocked） |
| Esc 取消审批 | “User rejected write …” | `prompt_idle`（正确） | 不变 |
| Ctrl+O transcript | “Showing detailed transcript … ctrl+o to toggle” | `transcript_viewer`（Skip） | 不变 |
| `/btw` 覆盖层（短/长答案） | `/btw …` + “Esc to close” | 短答案卡在 Working；长答案提前回到 Idle | `btw_overlay`（Skip） |
| 窄屏 40 列 | 输入框与页脚换行 | `prompt_idle`（正确） | 不变 |
| `/exit` | 回到 PowerShell 提示符 | 徽标清除（正确） | 不变 |

修正：

- `permission_prompt`：2.1 按工具措辞提问（“Do you want to create/run …?”），旧规则只认 “Do you want to proceed?”，真实审批框实际是被 `amend_hint` 判成 Blocked 的。现在匹配任意 “Do you want to …?” 问句（允许窄屏换行）+ 编号 Yes/No + “Esc to cancel”。
- `workspace_trust`：首次进入目录的信任对话框原本落到通用 `blocked_form`；新增专用规则（Blocked），诊断里能直接看到是哪种阻塞。
- `/btw` 覆盖层：原 `btw_overlay_working` 用 `Bottom(5)`，只在答案很短时命中——短答案答完后一直报 Working，长答案流式输出时 `/btw` 行滚出底部区域又错误回到 Idle。现在整屏匹配 `/btw` + “Esc to close”，状态为 `Skip`（保持上一状态）；覆盖层开着时不再把徽标钉在 Working。
- 合成测试固化：`claude_blocked_permission_prompt_names_the_tool`、`claude_permission_prompt_survives_wrapping`、`claude_workspace_trust_prompt`、`claude_btw_overlay_keeps_the_previous_state`。

未覆盖：Codex / Gemini / OpenCode / Cursor / Amp 未安装，未实测；MCP elicitation 与 dynamic workflow 弹窗无法在本地稳定触发，仍只有合成测试。采集环境里 Claude 写 `%LOCALAPPDATA%\Temp\claude` 被拒绝（沙箱/权限），只影响工具执行，不影响审批框、状态栏等 UI 判定。

## 已知缺口（按优先级）

1. **真实 Agent UI 验证**：Claude Code 2.1.316 已实测（见上）；Codex / Gemini / OpenCode / Cursor / Amp 仍未实测。远端 `ps` 探测已在真实主机上验证（见 P2）；fish 登录 shell 已用合成快照覆盖（`sh -c` 包装），BusyBox `ps`、容器内 sshd 已有合成输入覆盖（2026-11-06），但还没有在真实 BusyBox/容器主机上跑过。
2. **缺失区域**：`osc_progress`（OSC 9;4）、`prompt_box_body`、`after_last_prompt_marker` / `before_current_prompt_marker`、`last_non_empty_above_prompt_box` 未实现；相关规则目前用 `whole_recent` / `bottom_non_empty_lines` 近似。**2026-11-06 决定不实现**：Agent 范围冻结在 Herdr 内置的 6 个，且没有真实误判证据支持这套区域；实现需要 `cob-term` 帧快照额外暴露 OSC 9;4 进度与提示符行范围，收益不成比例。出现真实误判时先在 `detect.rs` 补合成用例再评估。
3. **清单分发**：规则已迁移到版本化 TOML，并支持多候选、精确/范围客户端版本条件、本地 override、严格校验、内容哈希去重和约 1 秒热重载；内置通用清单仍在二进制中作为离线 fallback。远端目录、稳定/预览通道和远端规则版本回滚保护尚未实现，详见 [AGENT-MANIFESTS.md](AGENT-MANIFESTS.md)。
4. **非 Windows 本地归属**：Linux 已按 `/proc` 实现；macOS 暂不枚举本地进程，本地 pane 没有 Agent 归属（SSH pane 不受影响）。
5. **进程树归属的固有限制**：没有前台进程组时，后代扫描无法区分“当前前台”和“同 shell 下仍在运行的旧 agent 进程”。Herdr 的 Windows 版有同样限制。另外，在本地 pane 里手动 `ssh` / `wsl` / `docker exec` 进入另一层环境后启动的 Agent 不在宿主进程树里，输入命令也不再兜底，因此不会显示 Agent；远程场景应使用 CobDeck 的 SSH pane（远端 `ps` 探测）。
6. **远端 shell 覆盖**：探测命令包在 `sh -c` 里，因此 fish 等非 POSIX 登录 shell 已可用；仍需主机提供 `sh`/`ps`，且 sshd 采用每通道 fork 的常见布局。不满足时该 pane 暂时没有 Agent 归属。

## 下一步计划

> 2026-10-31 阶段二启动：P3 真实 Agent UI 验证优先，其余顺序见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) 的 S1–S7。Claude Code 的 UI 核对已完成（见上文“真实 Claude Code UI 验证”），其余 agent 待安装后沿用同一采集器。

### P1 本地 ConPTY 进程归属（已完成，2026-10-29）

- 已从 `portable-pty` 取得 shell 子进程 PID，由独立监听线程每 750ms 扫描后代；Windows 用 Toolhelp + `ProcessCommandLineInformation`，Linux 用 `/proc`。
- 匹配规则在 `cob-agent::process`：直接可执行名、`node`/`bun`/`python` 脚本宿主（包路径/脚本名）、`sh -c`/`cmd /c`/`powershell -Command` 包装；`recognize_command` 只用于解析这些进程命令行，不再解析用户输入。
- 验收证据见上文“验证”：改名 `claude.exe` 集成测试、本地 PowerShell 按路径启动 agent 的 actor 测试。

### P2 SSH 远端归属（已完成，2026-10-29）

- 未采用按 TTY/`tpgid` 匹配的初始方案：exec 通道没有 TTY，TTY 也无法直接对应到 pane。改为利用 sshd 的父子关系——exec shell 的父进程即连接 sshd，交互 shell 是其另一个子进程。
- `cob-ssh::SshControl::probe_agent` 执行 `echo $$; ps …`，`cob-agent::identify_agent_from_ps` 解析并复用本地匹配规则；结果区分 `Snapshot` 与 `Unavailable`，探测失败不清除徽标。
- 桌面端每个 SSH pane 每 2 秒探测一次，只清除自己发布过的 agent；pane 关闭后任务因 `Weak` 失效自动退出。
- 证据：`cob-agent` 的远端快照单测（典型布局、无匹配、缺 `ps`、缺兄弟会话、其他登录会话隔离）；`cob-ssh` e2e 验证 `probe_agent` 在无进程信息的服务器上返回 `Unavailable`。真实远端主机验证并入 P3。

### P3 诊断与真实 UI 验证（Claude Code 已验证，其余 agent 待做）

- [x] `SessionMeta.diagnostics`（`AgentDiagnostics` / `StatusReason`）+ 命令面板 **Explain agent state** 只读弹窗，见上文“状态诊断”。
- [x] 用真实 Claude Code 2.1.316 核对审批框、transcript viewer、窄窗口换行、`/btw`、启动与退出清徽标（2026-10-31，见上）。采集器直接读取 `SessionMeta` 的判定层与命中规则，等价于诊断弹窗的证据。
- [ ] Codex / Gemini / OpenCode / Cursor / Amp 的同类核对；这些 CLI 在当前开发机上未安装。**这项核对的复选框只在本节维护**；[VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) 的 P7 与「当前剩余待办」只做索引，不重复记录。
- [x] 在真实 SSH 主机上核对 P2 的 `ps` 探测（Alibaba Cloud Linux 8 + procps-ng，见 P2 的“真实主机验证”）；fish 登录 shell 已通过 `sh -c` 包装与合成快照覆盖。
- [x] BusyBox `ps` 与容器内 sshd 的合成输入覆盖（2026-11-06）：宽输出命令链（去掉 BusyBox 语义不同的 `-e`）、BusyBox applet 登录 shell、默认 `ps` 无 PPID 时安全退化、`sshd -D` 为 PID 1 / `sshd-session` / 改名根 / PID 命名空间边界，以及不向监听器上爬的串会话防护。真实 BusyBox/容器主机验证仍未做（没有环境）。
- [x] 把 Claude Code 的误报/漏报固化为合成屏幕测试（`detect.rs` 的 4 个新测试）。

### P4 清单扩展（2026-11-06 收口：不扩展）

- Agent 范围冻结在 Herdr 内置的 6 个（Claude Code / Codex / Gemini / OpenCode / Cursor / Amp）。不再为 aider/crush/goose 采集屏幕或新增规则，这些 CLI 继续走通用启发式。
- 不再实现缺失区域（`prompt_box_body`、prompt marker、`osc_progress`）；现有近似只在出现真实误判时用合成用例定位并修规则（见“已知缺口”2）。
- TOML 清单加载仍不做；没有新的清单要加载。

## 非目标

- 不采集 token、工具调用明细、Agent 对话历史。
- 不新增独立 Agent 输入 pane/聊天面板。
- 不在服务端再维护第二份 VT；状态检测只读本地 `Terminal` 的可见行。
