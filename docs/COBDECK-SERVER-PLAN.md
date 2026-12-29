# CobDeck Server 长期方案（草案）

> 状态：**方向记录；目标架构与本地模式已确定，M0 骨架与 M1 前十八个阶段（workspace/Files/监控/Git 只读 → Files 搜索/Git 写操作 → 事件过滤/多连接广播/即时唤醒 → SSH exec 双向字节通道与远程附着 → 原始字节读取/提交详情/push/完整 diff → Git 状态缓存/写后即时事件/取消订阅 → Files 分块上传/范围下载 → 文件写操作幂等键 → 有界事件队列/按 topic 取消订阅/重复 Git 事件抑制 → Git 写操作幂等键 → 上传 begin/chunk 幂等与断点续传 → 上传取消/进度事件 → 上传进度事件节流与合并 → 按上传合并事件日志与进度日志配额 → 下载进度/取消事件 → 下载状态查询与空闲传输回收取消事件 → 桌面端 server 文件适配层第一切片 → Git 查询 gix 主路径）已实现**（2026-12-16 记录，2026-12-19 更新，见 §11、§12、§13、§14、§15、§16、§17、§18、§19、§20、§21、§22、§23、§24、§25、§26、§27、§28、§29、§30、§31）。
> 目标版本：下一个大版本。  
> 一句话：远程工作区不再由桌面端逐项执行 SFTP / SSH exec，而是在服务器上运行与桌面端同版本的 `cobdeck-server`，由它统一托管文件、Git、终端、会话和 Agent 状态。

## 1. 结论先行

1. 桌面端通过 SSH 连接服务器后，把内置的 server 二进制上传到远端 `~/.cobdeck/` 并启动。
2. server 文件名带完整版本号，例如 `cobdeck-server-v1.2.0`；版本号与桌面客户端一致。
3. 启动和版本握手完成后，远程工作区的主要通信都直接和 server 进行：
   - 工作区文件树、文件变更事件和文件操作；
   - 集成 `gix` 的 Git 监控、状态、diff、日志和仓库操作；
   - PTY、终端输入输出和命令通信；
   - 会话的创建、维持、断开和恢复；
   - Agent 状态、待处理交互和任务保持；
   - 搜索、cwd/进程探测、文件传输等后续能力。
4. SSH 最后只承担认证、安全传输、首次上传和启动 server 的职责，不再按功能拆成大量临时 exec / SFTP 调用。
5. 桌面端继续只负责窗口、渲染、输入、主题和本地设置；远端权威状态归 server。桌面端关闭或断线不能结束远端会话和 Agent 任务。

## 2. 与现有方案的关系

现有文档已经分别记录了部分约束：

- [SESSION-SERVER.md](SESSION-SERVER.md)：单写者、单 VT、稳定几何、detach/attach、快照加增量的会话模型。
- [SSH-CONNECTION-REUSE.md](SSH-CONNECTION-REUSE.md)：SSH transport 复用、通道预算和断线重连。
- [ARCHITECTURE.md](ARCHITECTURE.md)：当前终端 actor、Frame 契约和模块边界。
- [AGENT-STATUS.md](AGENT-STATUS.md)：Agent 识别、状态和待处理交互。

本方案把上述方向收敛为一个统一的远端 server。`SESSION-SERVER.md` 中的 session authority 可以作为 `cobdeck-server` 内部的会话层；`SSH-CONNECTION-REUSE.md` 中的连接管理作为 bootstrap 和传输基础。后续实现时应同步更新这些文档，避免保留两套互相矛盾的架构描述。

## 3. 版本与部署

### 3.1 命名和安装路径

server 二进制与桌面客户端版本绑定：

```text
桌面版本 1.2.0
  -> 内置 server: cobdeck-server-v1.2.0
  -> 远端路径:   ~/.cobdeck/cobdeck-server-v1.2.0
```

`~/.cobdeck/` 同时承载版本化二进制、运行状态和日志。草案布局：

```text
~/.cobdeck/
  cobdeck-server-v1.2.0
  cobdeck-server-v1.3.0          # 升级过渡期允许并存
  state/
    server.lock                   # 单实例锁
    workspaces/
    sessions/
    agents/
  logs/
  run/                            # pid / socket 等运行时文件
```

要求：

- 目录和文件只允许当前用户访问，建议目录 `0700`、二进制 `0700` 或 `0755`。
- server 不能依赖远端预装 Rust 工具链；桌面端内置预编译目标，或按远端 OS/arch 选择对应二进制。
- 不同版本二进制可以短时间并存，但同一 `~/.cobdeck` 只能有一个活动 server 实例。
- 升级不在运行中的二进制上原地覆盖，而是上传新文件名、校验、优雅停止旧版本、启动新版本并在同一状态目录上恢复持久布局；不迁移旧进程的运行态（见 §3.3）。

### 3.2 连接与启动流程

1. 桌面端建立 SSH 认证连接。
2. 探测远端 OS、CPU 架构和 `~/.cobdeck/` 状态。
3. 选择桌面端内置的对应 server 二进制。
4. 检查远端是否存在同名 server，以及校验和、可执行权限是否匹配；缺失或不匹配时上传。
5. 先写临时文件，再原子重命名为 `cobdeck-server-vX.Y.Z`。
6. 检查 server 版本、目标平台和协议版本。
7. 启动或附着已有 server，并完成 capabilities 握手。
8. 桌面端关闭 SSH 登录 shell 的临时控制逻辑，后续业务通信统一走 server 协议。

桌面端和 server 的产品版本要求一致；协议本身仍应有独立 `protocol_version`。版本或协议不兼容时明确报错并触发上传/升级，不静默连接旧 server。

### 3.3 升级与状态兼容（2026-12-27 决定）

采用**冷切换（排空重启）**：把换 server 版本定义为一次受控的 daemon 重启，不做 PTY/进程交接，也不允许新旧版本 daemon 同时运行。

状态分两类：

- **持久数据**：`state/sessions/*.json`（工作区与布局，落盘时清空 pane 的 `server_session`）、`state/agents/*.json`（Agent 快照与待处理队列）、工作区真实文件。持久 JSON 增加 `schema_version`，新版本启动时只做前向迁移，不复活旧代 Agent 快照和终端身份。
- **运行态**：PTY 子进程、VT 屏幕与回滚、事件 seq/generation、watcher 缓存、上传/下载传输会话、连接 token。**升级即丢弃**，不承诺跨 daemon 重启；重启后只剩布局，终端 pane 在 attach 时按需重建新会话。

版本策略：

- `protocol_version` 不同：禁止附着旧 daemon，必须切换。
- `protocol_version` 相同但产品版本不同：默认也切换，不静默长期连接旧 server；允许把切换推迟到现有会话结束（旧 daemon 保持运行，自己的会话跑完后优雅退出）。推迟期间客户端只按 `capabilities` 使用功能，不假设新版本能力存在。
- 切换时机：没有存活终端会话（含保留中的分离会话）时自动停旧起新；有存活会话时明确提示将终止的远端终端/Agent 数量，用户确认后切换，或选择推迟。文件与布局不受影响。
- 受控停止：通过管理员 RPC 或信号让旧 daemon 优雅退出并释放 `state/server.lock`，确认锁释放后再由 `--attach` 拉起新版本。
- 切换完成后清理旧版本二进制与不属于当前代的 `state/` 残留文件。

桌面端 `session.attach` 得到 `NotFound` 时应按本地 `layouts.json` 里记录的身份在同一 pane 重建会话，不把旧会话身份当作有效状态。

## 4. 职责边界

| 层 | 负责 | 不负责 |
| --- | --- | --- |
| 桌面端 | 窗口、渲染、输入/IME、主题、本地偏好、连接与升级 UX | 远端工作区状态、远端进程生命周期 |
| SSH 层 | 认证、加密传输、上传/启动 server、必要时承载字节通道 | 文件、Git、终端、Agent 等业务语义 |
| `cobdeck-server` | 工作区文件与事件、Git/gix、PTY、会话、Agent 状态和任务、搜索与探测 | 桌面端视觉和本地设置 |

原则：

- 每个领域只有一个权威状态来源，不能桌面端和 server 各维护一份 watcher 或 Git 状态。
- 桌面端看到的是 server 提供的类型化快照和增量，不直接解释底层命令输出。
- 本地工作区在目标形态下同样走 UI → client → server，复用同一核心接口和协议模型（见 §12）；实现上先以远程 server 为重点，不强求 M0–M3 期间马上拆出本地 server 进程。

## 5. 核心能力域

### 5.1 工作区与文件

server 负责：

- 工作区根目录、文件树和 stat/list/read/write/rename/delete/copy；
- 目录监听、事件合并、忽略规则和变更顺序；
- 大文件、二进制、上传/下载、原子写和冲突检测；
- 向桌面端推送文件树和文件内容变更事件。

桌面端不再为每个目录、每个搜索结果或每个文件操作单独创建 SSH exec 通道。

### 5.2 Git 与 `gix`

server 端集成 `gix`，把 Git 计算放在仓库所在机器：

- 监听仓库状态变化，缓存 status/index/refs 信息；
- 提供 status、diff patch、log、branch、stage/unstage/discard 等类型化接口；
- 文件 diff 由 server 直接返回 unified patch，桌面端只渲染；
- 避免为一次点击拉取多个 blob 再在客户端计算 diff。

兼容性约束：

- hooks、签名、credential、filter/attributes、LFS、merge/rebase/cherry-pick 等尚未由 `gix` 完整覆盖或必须与系统 Git 完全一致的操作，可以由 server 调用系统 `git`。
- 对上层仍只暴露一套 Git 接口，不能出现 `gix` 状态和 Git CLI 状态两个来源。
- 每次 diff/status 都应带仓库和文件版本标识；仓库变化时主动失效缓存。

### 5.3 终端与会话

server 持有 PTY、终端状态机和会话生命周期：

- 每个会话只有一个 PTY、一个进程树和一个权威 VT/transcript；
- 桌面端只负责显示与输入，断开后会话继续运行；
- 重连时先取权威快照，再按 sequence 接收增量；
- 普通窗口或 pane resize 不应自动改变 Agent 的逻辑终端尺寸，resize 必须走显式会话命令；
- 会话列表、pane 归属、滚动和待交付输出由 server 保存。

具体不变量沿用 [SESSION-SERVER.md](SESSION-SERVER.md)。

### 5.4 Agent 状态与任务保持

Agent 相关进程和状态归 server：

- 识别当前工作区和 pane 下的 Agent 进程树；
- 维护 Agent 类型、运行状态、标题、任务和待处理交互；
- 客户端断线期间继续保留 Agent 进程、待处理问题和任务进度；
- 重连后直接返回当前 Agent 快照，而不是要求客户端重新探测；
- 对支持结构化协议的 Agent 提供语义事件；未知 Agent 回退到终端投影。

第一阶段不要求所有 Agent 协议都结构化，但进程和任务的生命周期必须归 server，不能因为桌面端退出而清理。

## 6. 通信协议方向

后续应定义一套统一的双向协议，而不是让每个 UI 功能自己拼 SSH 命令。

建议至少包含四类消息：

1. **RPC 请求/响应**：文件操作、Git 操作、会话控制、任务控制。
2. **订阅/事件**：文件变化、Git 状态变化、会话输出、Agent 状态变化。
3. **流式数据**：PTY 输出、文件传输、大 patch、搜索流。
4. **控制消息**：握手、心跳、能力协商、取消、错误和关闭。

协议约束：

- 握手返回 `protocol_version`、`server_version`、`capabilities`、目标平台和可用领域。
- 事件带单调递增序号或 generation；重连时客户端提交最后确认位置，server 返回快照或增量。
- 写操作带 idempotency key，断线重试不能重复执行 stage、删除、提交等副作用。
- 所有队列有界并支持反压；终端帧可覆盖，但输入、文件写入和确认事件不能静默丢失。
- 错误使用结构化错误码，保留 server 日志，不把大量底层 stderr 直接当成 UI 文案。
- 先确定消息语义，再决定编码方式（JSON、MessagePack、postcard 等）。

传输上可以先采用最简单的 bootstrap：

```text
SSH exec: ~/.cobdeck/cobdeck-server-vX.Y.Z --stdio
```

桌面端和 server 在 stdin/stdout 上交换带帧协议。后续如果需要多客户端、独立重连或桌面端多次附着，可在 `~/.cobdeck/run/` 下提供仅本用户可访问的 Unix socket，由 SSH 转发或启动轻量桥接进程。该选择不阻塞第一阶段。

## 7. 演进阶段

### M0：Server 骨架

- 定义协议 envelope、错误、取消、心跳和能力协商；
- 实现版本探测、二进制上传、校验、启动和单实例锁；
- 实现一个最小 health/echo RPC，验证桌面端可以附着 server 并在断线后重连；
- 确定 server 的构建目标矩阵和 `~/.cobdeck/` 布局。

### M1：文件与 Git

- 引入不依赖 GPUI 和传输层的 `cob-server-core`（领域逻辑与权威状态），`cobdeck-server` 二进制只做传输/进程外壳；
- 将工作区文件树、文件事件和文件操作迁到 server；
- 在 server 集成 `gix` 监控和 Git 状态/diff 接口；
- 桌面端 GIT 面板和 diff 不再直接调用远程 SSH exec/SFTP；
- 保留必要的系统 Git fallback，并统一结果模型。

### M2：终端与会话

- PTY、终端 actor 和会话生命周期的权威迁移到 server；
- 实现 detach/attach、快照加增量、显式 resize 和断线恢复；
- 桌面端关闭、重启或临时断网不影响远端会话。

### M3：Agent 与任务

- Agent 进程发现、状态和待处理交互迁到 server；
- 实现任务保持、客户端重连后的 Agent 快照和待处理队列恢复；
- 逐步接入支持结构化协议的 Agent，未知 Agent 保持终端投影。

### M4：收口

- SSH 层只保留认证、上传、启动和传输；
- 清理桌面端按功能拆分的 remote exec/SFTP 路径；
- 让本地与远程共享尽可能多的核心模型和协议接口。

每个能力域都通过桌面端统一的 backend 接口切换，迁移期间可保留旧路径回退；但最终完成标准是 UI 不再直接感知远端 SSH 命令。

## 8. 不变量与非目标

必须保持：

- 一个会话一个 PTY、一个进程树、一个权威终端状态机；
- 一个工作区一个权威文件/Git 观察者；
- 客户端退出不终止远端会话和 Agent 任务；
- server 只能管理自己启动的进程，不能按名称或宽泛条件清理用户进程；
- server 只监听用户私有目录/stdio，不暴露公网端口。

第一版暂不承诺：

- 服务器重启或整机重启后恢复所有运行中的 Agent（需要单独的持久化/重启策略）；
- 跨用户共享 server；
- 复杂多客户端同时编辑冲突合并；
- 用 `gix` 替换所有 Git porcelain 操作。

## 9. 主要风险

1. **目标平台分发**：Linux x86_64/aarch64 的 libc 兼容、静态链接、macOS 目标与包体大小。
2. **升级时的运行中会话**：已决（2026-12-27）：冷切换/排空重启，运行态不跨重启，持久数据按 `schema_version` 前向迁移，详见 §3.3。
3. **安全问题**：上传文件的校验、`~/.cobdeck` 权限、SSH 复用、避免任意远程命令执行面。
4. **状态一致性**：server 重启、协议断线、重复请求、事件乱序和缓存失效。
5. **`gix` 与 Git CLI 行为差异**：必须用仓库级兼容测试覆盖 hooks、filters、LFS、submodule 和异常仓库。
6. **资源控制**：大量 PTY、文件 watcher、Agent 和 diff 任务下的内存、文件描述符和日志上限。

## 10. 下一步与当前待办

按开发会话接手任务、查看依赖和验收条件，请看[Server 开发会话安排](SERVER-WORK-SESSIONS.md)。本节保留范围定义，实际落地记录从 §56 继续追加。

截至 2026-12-27，M0–M3 的代码已落地。M4 默认 Session 和本地进程内 host 已接入，实施范围见 §53–§55。A–G 已落地，H 已完成设计评估。V1–V4 的实测结果和剩余环境见 §65。接口和界面索引见 [Server API](SERVER-API.md) 与 [UI 交互](UI-INTERACTION.md)。

1. **部署验收**。在 Linux musl 和 macOS 的 x86_64、aarch64 runner 执行 Server assets 工作流，验证四份产物、打包、真实 SSH 安装、权限、升级和失败重试。仅首次部署或替换不兼容版本时需要本地资产。
2. **M2 与默认 Session 实机验收**。真实桌面和 SSH 主机用编号输出验证断线重连、重启桌面、跨窗口布局冲突、分离重开、多工作区隔离、过期回收及 daemon 空转退出。daemon 重启只恢复布局。
3. **M3 实机验收**。验证 Claude Code、Codex、OpenCode 的探测、OSC 7501 上报与应答、已读状态、重连。按 §48 保留 CLI 交互，评估 P2 采样降频。
4. **文件验收与增强**。实机验证不支持回收站时保留原文件，以及可用时删除和撤销。下载续传 UI 仍为可选项。
5. **传输与事件收尾**
   - 同状态目录重启可恢复传输，`download.finish` 保留范围读取并复核版本，见 §59。
   - 上传/下载进度节流间隔、进度日志配额与生命周期日志配额均已通过 `Core` 构造器与 server CLI 开关可调（§32、§33）。文件事件回放软配额见 §56。
6. **长操作与 Files 语义**
   - `files.search`/`files.find` 与服务端只读 Git 查询（`git.status`/`diff`/`log`/`show`/`branches`）已在后台线程执行并支持取消响应（§35、§36），并已有 stdio 端到端覆盖（§37）；Git 查询支持协作取消，详见 §58。`Cancel` 帧先于对应 `Request` 帧的预取消不属于协议语义，会被当作未知 id no-op（`discard_early`）。
   - 文件权限、非目录和结构化版本冲突错误已补齐，见 §65。
7. **Git 深化**
   - `diff`/`log`/`branches` 已切到 gix 主路径并保留系统 Git fallback（§31），filters/LFS pointer/submodule/异常仓库/等时间戳排序等兼容测试与差异修复已完成（§33）；后续扩展到 hooks、真实 LFS 进程与更复杂仓库布局。
   - merge、rebase、cherry-pick 及冲突处理已接入服务端，见 §61。
   - push 已支持主机凭据、超时及进度查询，见 §60。
8. **Agent 控制面与多 agent 协作（协议见 §43，本地发现、身份和查询见 §62，协作命令见 §63）**
   - 目标：让 CobDeck 内的 agent 能自动发现并操作 CobDeck 及同 workspace 的其他 agent——自己开 tab/分屏、启动子 agent、注入输入、读取屏幕、等待子 agent 空闲/退出、把焦点拉回自身，实现类似 tmux 的多 agent 协作，而不依赖外部 tmux。
   - 身份与自省：调用方以稳定 `pane_id` + 每 pane 独立的 capability token 识别（token 随终端启动环境注入）；tab/workspace 归属每次由布局实时反查，不依赖启动时环境变量快照。`whoami` 返回调用方 pane、当前 tab、workspace、cwd、agent 状态、host 等；`list` 的只读范围为 **B 档：仅调用方所在 workspace 内的全部 tab/pane 元数据**（id、标题、cwd、agent 状态、是否自己创建、是否可控制），不跨 workspace、不跨 host。
   - 布局与命名：`split` 在目标 pane（默认自身，可 `--pane`）所在 tab 内拆分（row/column，支持 `--cwd`/`--cmd`/`--title`/`--ratio`/`--no-focus`）；`new-tab` 在调用方所在 workspace 新建 tab（支持标题/cwd/命令/`--no-focus`）；`rename-pane` 改 `custom_title`；`rename-tab` 允许改自己创建的 tab，也允许改自己当前所在的 tab（不限定原为默认编号标题）。`send`/`capture`/`kill`/`rename-pane`/`split`/`focus` 仍限于自身 + 自己创建的 pane。
   - 焦点：UI 层 split/new-tab 本身会抢应用内焦点，因此暴露 `focus [--pane <id>]`（默认自身）：切到该 workspace 的 active tab、设 active pane、窗口内键盘焦点落到该 pane；权限限于自身 + 自己创建的 pane；**不抢 OS 窗口焦点**。agent 被抢焦点后可用 `focus` 拉回自身，创建时也可用 `--no-focus`。
   - 交互：`send` 经 `SessionHandle` 有序队列写入授权 pane（默认补回车，可 `--no-enter`）；`capture` 保留，返回只读最新 `Frame::visible_text()` 可见文本（用于 `wait --pattern`、读取子 agent 结果/错误，并对应后续 tmux `capture-pane`）；`wait` 支持 `--agent-idle`/`--exit`/`--pattern` + timeout；`kill` 仅结束自身或自建 pane 的 session，绝不按进程名清理。
   - Agent 状态：`whoami`/`list` 直接读取 `SessionHandle::meta()` 的归一化状态（`SessionStatus`：Starting/Unknown/Working/Thinking/Waiting/Blocked/Idle/Exited/Error）及 agent id/name/version、task、exit_code；不新建 agent 上报协议（上游 OSC 7501 Program Status Protocol rev 0.4 属后续，控制面不等它）。`wait --agent-idle` 要求 `meta.agent.is_some()`，并先观察到离开 Idle 再回到 Idle，避免 send 后立即误返回；普通 shell 报错并提示改用 `--exit`/`--pattern`。
   - 明确不暴露：工作区创建/删除/重命名/切换 active、改 workspace root/tag；跨 workspace/window 移动 tab/pane；host 切换与连接管理；设置、文件写、git 写；远程 pane（SSH/server）首版返回 `unsupported`；抢 OS 窗口焦点。
   - 首版技术选型：新增纯协议 crate `cob-control-protocol`（NDJSON 编解码，无 GPUI 依赖；已于第六波 T38 落地，§43：信封/11 个命令 DTO/`AgentStatus`/稳定错误码/纯 std 行编解码，仅依赖 serde/serde_json）+ 桌面端 `apps/desktop/src/control/` 本地控制面（回环 TCP `127.0.0.1:0` + NDJSON、状态目录 discovery 文件、监听在 `crate::runtime::runtime()`，需改 UI 状态的命令经每窗口 GPUI 任务回主线程）；外部入口为同二进制的 `cobdeck ctl` CLI（状态目录管理员 token 仅给外部 CLI，不注入 agent 环境；权限始终围绕 caller pane）。新 pane 注入 `COBDECK_CONTROL_ENDPOINT`/`COBDECK_CONTROL_TOKEN`/`COBDECK_PANE_ID`/`COBDECK_EXE`，不注入 workspace 快照。
   - 已提供共享协议、桌面本地控制面和 `cobdeck ctl`。tmux 兼容、技能安装和远程控制授权按 §64 独立评估。MCP server 不在本轮范围。
9. **长期演进**。命名 Session 与选择器、终端 RPC 命名与版本迁移、独立本地 Server 进程另行排期。首版本地布局仍由桌面保存，本地任务跟随桌面生命周期。
10. **Server 升级冷切换（§3.3）**
    - 校验 daemon 版本：`--attach` / 握手路径把 daemon 的 `server_version` 与当前客户端版本比较，区分协议不兼容（禁止附着）与同协议版本不一致（默认升级、可推迟）。
    - 受控停止：旧 daemon 的管理入口（RPC 或信号）优雅退出并释放 `state/server.lock`，`--attach` 等锁释放后由新版本二进制拉起。
    - 状态版本化：`state/sessions/*.json` 与 `state/agents/*.json` 增加 `schema_version` 前向迁移；启动时清理旧代 `agents/*` 残留与旧版本二进制。
    - 桌面端交互：空闲自动切换；有存活终端/Agent 时提示将终止数量并让用户确认或推迟（推迟期间按 `capabilities` 降级）；`session.attach` 返回 `NotFound` 时按 `layouts.json` 身份在同一 pane 重建会话。

## 11. M0 骨架落地记录（2026-12-18）

分支：`develop`（从 `master`/`cobdeck-v0.2` 的 `33c102d` 切出）。

### 11.1 已确定并实现的决策

1. **协议编码（protocol_version = 1）**：stdio 上使用 NDJSON——每行一个紧凑 UTF-8 JSON 对象，单帧上限 16 MiB。
   JSON 便于调试和测试；后续需要更紧凑的编码或二进制流时提升 `protocol_version`，消息语义保持不变。
2. **消息模型**：`hello` / `welcome`（协议版本、server 版本、平台、capabilities、心跳间隔）、
   `request` / `response`（带 id 的结构化错误码）、`event`（预留订阅）、`ping` / `pong`、
   `cancel`、`goodbye`。错误码统一 `snake_case`：`malformed_frame`、`frame_too_large`、
   `unsupported_protocol`、`handshake_required`、`already_initialized`、`unknown_method`、
   `invalid_params`、`cancelled`、`already_running`、`heartbeat_timeout`、`internal`。
3. **心跳**：server 每 15 s 发 `ping`；连续 3 个间隔没收到匹配 `pong` 判定 `heartbeat_timeout` 并关闭。
   客户端读取任务自动回 `pong`，也可主动 `ping`。`--heartbeat-ms` 可覆盖间隔（测试用）。
4. **首个能力切片**：`health`、`echo` 两个 RPC；`capabilities = ["health", "echo"]`。
   `--info` 输出 `ServerInfo` JSON，用于不启动 server 就校验版本、协议和平台。
5. **状态目录与单实例锁**：默认 `~/.cobdeck/`（可用 `--state-dir` 或 `COBDECK_SERVER_STATE_DIR` 覆盖），
   布局为版本化二进制 + `state/{workspaces,sessions,agents,server.lock}` + `logs/` + `run/`；
   Unix 下目录 0700、锁文件 0600。锁通过打开文件句柄 + OS 独占锁（Unix `flock`、Windows 拒绝并发写共享）
   持有，进程崩溃时自动释放，无需陈腐 pid 清理；锁文件内记录 pid、版本、协议版本和启动时间。
   M0 的 `--stdio` 同一状态目录只允许一个活动 server；断线/退出后释放锁即可重连。
6. **部署编排**：`crates/cob-server-bootstrap` 定义 `ensure_server`：`uname` 探测目标平台 →
   校验期望目标 → 远端 `sha256sum`/`shasum -a 256` 对比本地 SHA-256 → 需要时 `mkdir -p` + `chmod 700` →
   SFTP 写隐藏临时文件 → `chmod 700 && mv -f` 原子重命名 → 复核校验和 → 运行 `--info`
   核对版本/协议/平台。所有路径经 POSIX 单引号转义；启动命令为
   `exec '<binary>' --stdio --state-dir '<state_root>'`。
   文件名校验只允许 `[A-Za-z0-9.+-]`，拒绝路径分隔符。
7. **构建目标矩阵**（server 只面向 POSIX 远端；本机 Windows 构建用于开发和测试）：
   - Linux x86_64：`x86_64-unknown-linux-musl`（静态链接，避免远端 glibc 版本问题）
   - Linux aarch64：`aarch64-unknown-linux-musl`
   - macOS x86_64：`x86_64-apple-darwin`
   - macOS aarch64：`aarch64-apple-darwin`
   上架包名规则：`cobdeck-server-v<workspace version>`，与桌面版本一致。

### 11.2 新增代码

- `crates/cob-server-protocol`：共享消息类型、错误码、握手/health 数据结构、同步帧编解码（含上限与 CRLF 容忍）。
- `apps/server`（包名/二进制 `cobdeck-server`）：
  - `cobdeck-server --stdio`（默认模式需显式指定）服务协议；`--info`、`--version`、`--help`、
    `--state-dir`、`--heartbeat-ms`；
  - `state` 模块：目录布局、权限、`ServerLock`；
  - `Connection` 状态机与 `run_blocking`：握手、health/echo、ping/pong、心跳超时、cancel 占位、goodbye；
    malformed 帧回结构化错误后保持连接，超大帧关闭连接；
  - stdin 读取线程 + `recv_timeout` 主循环，使心跳不受阻塞读影响。
- `crates/cob-server-client`：异步客户端 `Client`（握手、按 id 路由响应、自动回 pong、超时取消、
  主动 ping、health/echo 封装、close）、`connect_command` 本地子进程连接；
  单测覆盖脚本化双向流。
- `crates/cob-server-bootstrap`：目标平台映射、远端路径/命令构造、SHA-256、`ServerTransport` 抽象、
  `SshServerTransport`（`SshControl::exec` + SFTP）、`ensure_server`/`probe_target`/`verify_server`；
  用内存 fake host 覆盖首次上传、已安装复用、校验和不匹配重传、平台不支持/目标不匹配、info 不兼容、
  上传失败清理、路径转义等。
- 集成测试 `apps/server/tests/stdio.rs`：真实子进程端到端验证握手、health/echo、小间隔心跳下保持连接、
  单实例锁拒第二实例、优雅退出后重连、强杀后锁释放重连、协议版本不匹配、心跳超时关闭、`--info`/`--version`。

### 11.3 M0 尚未完成的部分

- 桌面端打包尚未把各目标 server 二进制嵌入 `cobdeck`；打包脚本也尚未改名/落盘版本化二进制。
- `cob-ssh` 目前只有 PTY shell 和一次性 `exec`，还缺双向 exec 字节通道；因此 server 的
  `--stdio` 目前只能本地子进程 attach，尚未从桌面远程窗口真正启动并附着，也尚未接入自动重连。
- `cancel` 仅解析并忽略（M0 方法均同步且瞬时返回）；事件订阅与流式数据尚未实现。
- M0 之后按 §7 进入 M1（文件 + Git）。

## 12. 目标架构与本地模式（2026-12-18 确定）

### 12.1 角色与边界

目标形态下，本地和远程使用同一套分层：**UI → client → server**。`client` 不是“本地模式”的名字，而是桌面端内的协议/传输层；本地同样有 server 角色，拥有权威状态。本地与远程的差别只在传输方式和进程位置，不在职责划分。

```text
Desktop (cobdeck)
  UI / shell          窗口、渲染、输入/IME、主题、本地偏好
       │              只消费类型化快照/事件，发送类型化命令
  Backend 接口         统一的 workspace / session / agent 接口
       │
  cob-server-client   握手、请求响应、订阅、心跳、重连、能力协商
       │
       ├─ 远程：SSH exec stdio（后续可换 unix socket）
       │        └─> 远端 cobdeck-server 进程
       └─ 本地：本地 server 核心（同一套 core）
                └─> 本地 server 角色（分阶段实现，见 12.2）
```

| 角色 | 负责 | 不负责 |
| --- | --- | --- |
| UI / shell | 窗口、渲染、输入/IME、主题、本地偏好 | 文件、Git、PTY、会话、Agent 等权威状态 |
| Backend 接口 | 对 UI 暴露稳定、类型化的命令与快照/事件 | 底层传输、重连细节 |
| `cob-server-client` | 协议手写、请求响应路由、订阅、心跳、重连、能力协商 | 业务逻辑 |
| `cob-server-core` | 文件、Git、PTY/终端会话、Agent、搜索等权威状态与领域逻辑；不依赖 GPUI 和传输 | 窗口、主题、本地设置 |
| `cobdeck-server` 二进制 | `cob-server-core` 的进程与传输外壳（stdio / 本地 socket） | 业务语义 |

约束：

- UI 不直接操作本地或远端权威状态；本地和远程调用同一套 Backend 接口和类型化消息。
- 领域逻辑放 `cob-server-core`，不继续堆进 `apps/server` 二进制或 `apps/desktop`。
- 长期不保留“本地直接调用一套、远程协议一套”的双实现；迁移期现有的本地直接调用只能作为 Backend 接口后的临时实现逐步收敛。
- 现有 `apps/desktop/src/backend.rs` 目前只是文件层的 `Local`/`Remote` 枚举，后续扩展为统一 Backend 接口并逐步收敛到 client/server 模型。

### 12.2 本地模式

- 目标上，本地也通过同一个 client/Backend 接口与“本地 server”通信，不把本地模式定义为纯 client 或直接调用。
- 物理形态分两步，避免一次改造过大：
  1. 先在 M1 引入 `cob-server-core`，远程 server 优先迁移（M1–M3）；本地现有实现暂留在 Backend 接口后。
  2. 本地迁移时先做**进程内 host**（同一 core、同一 Backend/client 接口、内存传输），核心稳定后再改为**独立本地 server 进程**（stdio 或本机命名管道 / Unix socket）。
- 最终目标是独立本地 server 进程，使本地与远程的会话/重连语义、可测试性和进程隔离一致。
- 本地 server 生命周期第一版**跟随桌面 app**：app 启动时拉起，退出时结束；“关闭窗口后本地任务继续运行”的常驻/保活模式作为单独产品决策，不在第一版承诺；远程 server 则独立于桌面端退出。

### 12.3 远程（SSH）模式

- UI 只负责显示和输入；client 负责握手、订阅、断线重连和按 sequence 恢复；SSH 只负责认证、加密传输、首次上传/启动 server（以及早期承载 stdio 字节通道）。
- 远端 `cobdeck-server` 是唯一权威：PTY、会话、Agent 任务都在服务器上，桌面关闭或断网不结束它们；重连后 client 提交已确认位置，server 返回快照再续增量。
- 后续新增领域（文件、Git、终端、Agent）先定义类型化协议消息，UI 不再拼 SSH 命令，也不直接解释底层命令输出。

## 13. Server 层内容清单与现有代码映射（2026-12-18 整理）

原则：server 层是远端/本地工作区运行时的唯一权威。领域逻辑放 `cob-server-core`，协议类型放 `cob-server-protocol`，`cobdeck-server` 二进制只做进程/传输外壳；UI 只做展示和输入。

### 13.1 Workspace 运行时与共享观察者

- **职责**：workspace root 校验与规范化；按 root 管理文件观察者、Git 观察者、搜索/索引缓存、终端会话和 Agent 注册表；管理打开/关闭生命周期和事件 generation/seq。
- **共享观察者**：每个 workspace 只保留一个权威文件观察者（基于 `notify`），负责防抖、事件合并、忽略规则和顺序编号；Files 与 Git 共用这份变化源，Git 状态/索引/refs 缓存按 generation 失效，不再各自维护 watcher。
- **现有位置**：桌面 `apps/desktop/src/app.rs` 的 `files_watcher`（仅跟随活跃本地工作区，随面板显示启停）；远端目前没有统一 watcher，依赖逐项 SFTP/exec。`cob-workspace` 中工作区列表、侧边栏分组/顺序/选中仍属于桌面状态；server 只管理“已打开 root”的运行时。
- **不归 server**：侧边栏工作区分组与顺序、tab/split/dock 布局、面板显隐。（2026-12-25 目标调整：tab/split/pane 布局与全部 pane 类型改由 server 会话树持有，见 §49；本条仅描述 §13 当时的实现边界。）

### 13.2 Files 与文件监控

- **职责**：
  - 文件树与操作：list/stat/read/write/create/rename/delete/copy/move；
  - 保存语义：UTF-8 BOM / UTF-16 LE/BE、LF/CRLF/CR 保留，临时文件 + rename 原子写，etag/大小/冲突检测，二进制与大文件限制；
  - 传输与搜索：上传/下载流、文件与内容搜索（流式结果、取消、截断标记、有界队列和反压）；
  - 事件：文件/目录变化批次，重连后按最后确认 seq 续增量，无法续传时要求客户端重新列目录。
- **代码映射**：
  - 现有本地/远端两套文件逻辑收敛为 server 侧 workspace-scoped 的 `cob-fs` + `cob-fsops`（路径 canonicalize 防逃逸、统一写决策/冲突规则）；
  - 搜索用 `cob-search` + `ignore_rules`（server 在 workspace 所在机器直接搜索，不再在桌面侧拼远程 grep shell 命令）；
  - `cob-remote` 的 SFTP 文件后端只用于迁移前的旧远端路径和 bootstrap 上传，Files 领域迁完后不再承载工作区文件操作；
  - `cob-explorer` 的排序、过滤、嵌套、选中仍是 UI 模型，server 只返回目录项和 stat。
- **不变量**：一个 workspace 一个权威文件观察者；写操作带幂等 key；路径相对 workspace 根并在 server 侧校验包含关系；不再为每个目录/搜索/文件操作单独开 SSH exec/SFTP 通道。
- **协议方向**：`files.list/read/write/.../search` RPC（传输/搜索走流式），`files.changed` 订阅事件（workspace generation + seq）。

### 13.3 Git 管理

- **职责**：仓库发现；gix 侧状态/index/refs 监听与缓存；`status`、unified `diff patch`、`log`、`branch`、`stage`/`unstage`/`discard`、commit 等类型化接口；同一仓库的写操作串行化避免 `index.lock` 冲突；结果附带 repo generation / 文件版本标识，变化时主动失效缓存并推送事件。
- **实现边界**：核心状态/diff/log 用 `gix` 在 server 所在机器计算；hooks、签名、credential、filter/attributes、LFS、merge/rebase/cherry-pick 等由 server 调用系统 `git`；对上层只有一套结果模型，不允许 gix 状态与 CLI 状态形成两个来源。
- **代码映射**：现有桌面本地 `cob-git` 与远端 `scm.rs` 的 `git -C` shell 调用都收敛到 server；`cob-gitcmd` 继续提供 argv/路径/修订校验；`cob-git` 的系统 Git 结果模型作为 fallback 基础；`cob-scm` 的分组展示模型可留在 UI（或作为共享纯模型）。桌面 GIT 面板与 `diff_pane` 只消费 server 返回的 status/patch。
- **协议方向**：`git.status/diff/log/branches/stage/...` RPC，`git.changed` 事件（状态/HEAD/分支/进行中的操作变化），查询可带 `since_generation`。

### 13.4 终端进程管理（PTY / Session）

- **职责**：
  - 每个 session 唯一 PTY、进程树和权威 VT / scrollback / transcript（`cob-session` + `cob-term-core`）；
  - session 的创建、列表、attach/detach、close；输入字节、输出流、权威快照 + 增量、seq/ack；显式 resize（窗口/pane 变化不改逻辑尺寸）；退出状态；
  - 进程探测：前台进程/cwd/进程树/终端标题采样，shell 启动与环境注入，shell 集成脚本和 OSC 解析；
  - 资源控制：PTY 数、fd、内存/队列、日志上限；有界背压；
  - server 只管理自己启动的进程树，不按名称或宽泛条件清理用户进程。
- **代码映射**：`cob-session` 的 actor（单写者、有序队列、不可变 Frame）和 `cob-term-core` 已按 server 侧权威设计。目前本地在桌面进程内由 `spawn_local` 启动，远端由 `cob-ssh::open_shell` 的 SSH shell 通道承载。迁移后两者统一由 server 的 terminal 模块创建 PTY；桌面只显示 server 快照/增量；进程探针从桌面/SSH 的 `probe_processes*`、PID anchor、`shell_cwd_for_pid` 迁到 server 侧采样器。
- **不变量**：沿用 `SESSION-SERVER.md`——一个 session 一个 PTY/进程树/权威 VT；稳定几何；只有显式 `resize_session` 改变逻辑尺寸；快照替代重放；客户端断开不结束会话。

### 13.5 Agent 通信、状态监控与任务保持

- **与 Agent 通信**：
  - 终端投影模式：Agent 是 server 终端 session 里的子进程，stdin/stdout 由 server PTY 承载，客户端输入经 session input 命令进入；server 的权威 VT 解析 OSC 7501 等状态序列；
  - 结构化模式（后续）：支持结构化协议的 Agent 由 server 侧适配器翻译为语义事件（消息、工具调用、审批、回合结束等），UI 只渲染；未知 Agent 回退终端投影。
- **状态监控**：
  - 根据 session/工作区进程树识别 Agent（沿用 `cob-agent` 的 registry/manifests/discovery），维护 Agent 类型、版本、运行状态、标题、任务、待处理交互和完成未读；
  - 来源优先级按 `AGENT-STATUS.md`：OSC 7501 在线上报、版本化屏幕清单、通用启发式；由 server 基于权威 VT 屏幕和进程信息评估，桌面不再自行探测或判定状态；
  - 清单的内置目录与热重载配置归 server（server 版本与桌面一致，内置定义可继续复用 `cob-agent`），桌面只渲染状态。
- **生命周期与任务保持**：
  - 客户端断线/退出期间 Agent 进程、待处理问题和任务进度继续保留；状态与待处理队列写入 `state/agents`（第一版不承诺 server/整机重启后恢复运行中的 Agent 进程）；
  - 重连直接返回当前 Agent 快照与待处理交互队列；状态变化、待处理交互等以带 seq 的事件推送。
- **代码映射**：`cob-agent` 的 detect/status/discover/process 已 UI-free，可作为 server 侧库直接使用；桌面 `terminal_pane.rs` 等处的 badge/状态展示保留在 UI；`cob-session` 的 OSC 解析与 `cob-agent` 状态判定在 server 侧组合；`cob-ssh` 的远程 Agent 探针不再需要。
- **协议方向**：`agent.snapshot/list`、`agent.respond`（待处理交互回复）等 RPC，`agent.changed` 事件；终端输出仍走 session 流。

### 13.6 传播边界：什么不进 server

- **UI 专属**：窗口、主题、字体、颜色、动效、IME、剪贴板、tab/split/dock 布局与像素比例、侧边栏分组/排序/选择、通知呈现、本地偏好、连接表单/凭据/known_hosts、更新检查。
- **client 专属**：握手/能力协商、请求 id 与取消、订阅路由、心跳、重连编排、本地显示缓存；桌面可以保留渲染/绘制缓存，但重连必须丢弃并以 server 快照为准。
- **SSH / bootstrap 专属**：认证、加密传输、上传版本化二进制、启动/升级 server、后续 socket 转发；SSH 层不实现文件/Git/终端/Agent 业务语义。
- **当前桌面状态继续留客户端**：`cob-layout`、`cob-theme`、`cob-persist`、`cob-config`、`cob-connections`、`cob-secret` 等。

### 13.7 代码分层与迁移顺序

- **`cob-server-core`（M1 引入）**：无 GPUI、无传输依赖。建议模块：`workspace`（运行时 + 共享 watch hub）、`files`、`search`、`git`、`terminal`、`agents`、`store`、`events`。复用 `cob-fs`/`cob-fsops`/`cob-search`/`cob-git`/`cob-gitcmd`/`cob-session`/`cob-term-core`/`cob-agent`；不依赖 `cob-remote` 的 SFTP（server 在 workspace 本机工作）。
- **`cob-server-protocol`**：按领域增加请求/响应/事件类型与能力名（files/git/sessions/agents/search），随 `protocol_version` 演进。
- **`apps/server`**：只保留 CLI、状态目录/锁、stdio 或 socket 传输、多连接与升级、生命周期；不写领域逻辑。
- **桌面 `backend.rs`**：从当前只有文件层的 `Local`/`Remote` 枚举扩展为统一 Backend 接口；迁移期旧路径可作 fallback，但同一功能只能有一个权威（例如启用 server Files 后，桌面不再同时运行自己的 watcher 或 SFTP 文件轮询）。
- **顺序（对应 §7）**：M1 引入 `cob-server-core` + Files/监控/Git；M2 Terminal/PTY/Session/进程探测；M3 Agent 通信/状态/任务保持；M4 清理桌面按功能拆分的 remote exec/SFTP 路径与旧双实现，本地切到同一 core（先进程内 host，后独立进程）。

## 14. M1 第一阶段落地记录（2026-12-18）

范围：引入 `cob-server-core`，把 workspace 运行时、Files 读写/监控和 Git 只读查询接入协议 v1；桌面端迁移、流式传输和 Git 写操作尚未开始。

### 14.1 新增与调整

- **`crates/cob-server-core`**（无 GPUI、无传输依赖，同步 API）：
  - `workspace`：`Core` 管理已打开 workspace；按 canonical root 幂等 open，id 为 `ws-N`；每个 workspace 持有一个 `LocalFs`、一个 `notify` 递归 watcher（350 ms 静默窗口合并、4096 路径上限与 overflow 标记）、递增 generation/seq 和 256 条环形事件日志；`events_since` 返回增量或在越界时 `reset=true`。
  - 共享观察者：一个 workspace 只有一个 watcher；每批变化生成 `files.changed`（paths/tree_paths/overflow/git_changed），有变化时同一批再追加 `git.changed`；Files 与 Git 共用同一变化源。
  - `files`：包装 `cob-fs` 的 list/stat/read/write/create/rename/copy/delete；保留 UTF-8 BOM/UTF-16 LE/BE 与 LF/CRLF/CR；`write` 支持 `expected_etag`/`force` 冲突检测。`files.delete` 当前为永久删除（服务端回收站语义待定）。
  - `git`：使用 `gix` 0.90（`status`/`revision`/`sha1`/`parallel`）做仓库发现与 worktree status（staged/unstaged/untracked/ignored、branch/upstream/ahead/behind、进行中操作），失败回退 `cob-git` 系统 Git；`git.diff`/`git.log`/`git.branches` 当前由 `cob-git` 提供，对上层只暴露统一结果模型；非仓库的 `git.status` 返回 `is_repo=false`。
  - `error`：`FsError`/`GitError` 统一映射为协议错误码。
- **`cob-server-protocol`**：`protocol_version` 保持 1；capabilities 新增 `workspace`/`files`/`git`/`events`；新增方法常量与类型（`workspace.open/list/close`、`files.list/stat/read/write/create/rename/copy/delete`、`git.status/diff/log/branches`、`events.subscribe/since`）；错误码新增 `not_found`/`already_exists`/`conflict`/`is_directory`/`not_a_directory`/`not_empty`/`too_large`/`permission_denied`/`unsupported`/`not_a_repository`；事件主题 `files.changed`/`git.changed` 与类型化 payload。
- **`cobdeck-server`**：`Connection` 持有 `Arc<Core>` 与 workspace 订阅集合；`events.subscribe` 记录订阅并返回起始 `(generation, seq)`；其余非 health/echo 请求委托 `Core::call`；有订阅时主循环以 50 ms 上限唤醒并 `poll_events` 推送 `ServerMessage::Event`；新增 `Connection::with_core` 供测试/多连接复用。
- **`cob-server-client`**：新增 `request_typed`、`event_receiver`、`subscribe_events`；读取任务把 `event` 广播给事件接收者。

### 14.2 测试

- `cob-server-protocol` 9 个、`cob-server-core` 12 个（文件编码/EOL/冲突/逃逸、watcher 事件与 generation/seq、`events_since` reset、gix status 与系统 Git fallback、子目录 workspace 路径、diff/log/branches）。
- `cobdeck-server` 单元 10 个、stdio 集成 7 个（新增真实子进程端到端：workspace open/list/close、files 全套读写与冲突、Git status/diff/log/branches、订阅与 watcher 事件、`events.since`）。
- `scripts/check-layers.ps1` 通过。

### 14.3 M1 尚未完成

> Files 内容/名称搜索、Git stage/unstage/discard/commit 与分支写操作已在 §15 第二阶段完成。

- 桌面端 Backend 尚未切换到 server：依赖 M0 遗留的 `cob-ssh` 双向 exec 字节通道与打包内置 server；桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径。
- Files：字节上传/下载流、大文件/二进制读取（`read_bytes`）、写操作 idempotency key、长操作取消、服务端回收站语义、错误细分。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick 等复杂写操作未接入；状态缓存按 generation 失效尚未实现（当前每次查询直接计算）。
- 事件：`events.subscribe` 只按 workspace 订阅全部主题，暂无 topic 过滤与多连接广播；事件推送为 50 ms 轮询，未做独立唤醒。

## 15. M1 第二阶段落地记录（2026-12-18）

范围：在 M1 第一阶段基础上补齐 Files 搜索与 Git 写操作，仍不包含桌面端切换、流式文件传输和事件模型升级。

### 15.1 新增与调整

- **`cob-server-protocol`**：capabilities 新增 `search`；新增方法常量与 DTO：
  - `files.search`（内容搜索，`FilesSearchParams`/`FilesSearchResult`/`FileSearchHit`，选项模型 `SearchOptionsParams` 镜像 `cob_search::SearchOptions`）、`files.find`（文件名搜索，`FilesFindParams`/`FilesFindResult`/`FileFindHit`）；
  - `git.stage`/`git.unstage`（`GitPathsParams`，支持 `all` 整仓操作）、`git.discard`（`GitDiscardParams`，`staged` 选择丢弃暂存副本或工作区改动）、`git.commit`（`GitCommitParams`/`GitCommitResult`，支持 amend/all/sign_off/no_verify/allow_empty，返回新提交 hash）、`git.branch.create`/`git.branch.switch`/`git.branch.delete`（`GitBranchParams`/`GitBranchDeleteParams`）。
- **`cob-server-core`**：
  - 新增 `search` 模块：直接调用 `cob-search` 在 workspace 主机搜索，映射选项、命中字段和错误（非法正则 → `invalid_params`，根目录失效 → `not_found`，过期 → `conflict`）；结果路径为 workspace 相对路径，字节偏移与 `files.read` 的解码文本一致。
  - `git` 新增 stage/unstage/discard/commit/branch 写操作，继续通过 `cob-git` 调用系统 Git；`Core` 按仓库 git 目录维护写锁，同一仓库的写操作串行化（同一仓库下的不同 workspace 子目录共享锁）。
  - `error::from_git` 补充常见系统 Git 失败消息分类：已存在 → `already_exists`，dirty worktree/未合并/无可提交 → `conflict`，路径或引用不存在 → `not_found`，非法参数 → `invalid_params`。
  - `cob-git` 新增 `GitRepo::head_hash()`，`git.commit` 用它返回新提交 hash（系统 Git `--quiet` 不输出 hash）。
- **`cobdeck-server`**：capabilities 增加 `search`；新方法经 `Core::call` 分发，连接/心跳/事件路径不变。

### 15.2 测试

- `cob-server-protocol` 10 个、`cob-server-core` 15 个（搜索选项/命中/非法正则、Git 写操作与错误分类、workspace 分发）、`cobdeck-server` 单元 10 个、stdio 集成 8 个（新增端到端：内容/名称搜索、stage all/unstage/discard/commit、分支创建/切换/删除及 `already_exists` 错误）。
- 验证 `cargo fmt` 与 `scripts/check-layers.ps1`。

### 15.3 M1 尚未完成

- 桌面端 Backend 尚未切换到 server（依赖 `cob-ssh` 双向 exec 字节通道与打包内置 server；桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径）。
- Files：字节上传/下载流、大文件/二进制读取（`read_bytes`）、写操作 idempotency key、长操作取消、服务端回收站语义、错误细分；搜索当前在连接线程同步执行，超时受 `timeout_ms` 限制，尚未做后台任务与取消。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；状态缓存按 generation 失效尚未实现（当前每次查询直接计算）。
- 事件：topic 过滤、多连接广播与即时唤醒已在 §16 第三阶段完成；Git 写操作仍不立即发布事件，依赖共享 watcher 的下一批变化；暂无单独 `events.unsubscribe`，订阅随连接关闭释放。

## 16. M1 第三阶段落地记录（2026-12-18）

范围：升级事件模型——按主题过滤订阅、多连接独立广播、传输循环即时唤醒；不改变最终桌面端切换和文件流式传输。

### 16.1 新增与调整

- **`cob-server-protocol`**：
  - `SubscribeEventsParams` 新增 `topics: Vec<String>`（默认空）：空表示订阅全部主题；重复订阅同一 workspace 时合并过滤条件（空列表升级为全部主题）；未知主题不匹配任何事件。
  - `EventsSinceParams` 新增 `topics: Vec<String>`（默认空）：按主题过滤历史回放；`reset` 仍按整体日志保留窗口保守判断。
- **`cob-server-core`**：
  - `Core` 用 `Broadcast` 替换单一事件通道：每个消费者通过 `event_stream()` / `event_stream_with_wake(wake)` 获得独立 `mpsc::Receiver<CoreEvent>`，watcher 每批事件扇出给全部存活订阅者，接收端断开自动移除。
  - `Core::events_since(workspace_id, after_seq, topics)` 支持主题过滤；`Core` 不再提供抢占式 `drain_events`。
- **`cobdeck-server`**：
  - `Connection` 用 `HashMap<String, TopicFilter>` 保存 workspace → 主题过滤；首次订阅时惰性注册事件流，`poll_events` 按 workspace 与 topic 过滤后写出。
  - 新增 `Connection::set_event_wake`，事件入队后唤醒传输循环；`next_tick_in` 恢复纯心跳/超时计算，不再用 50 ms 上限轮询。
  - `--stdio` 主循环用有界输入通道同时承载帧与合并后的唤醒信号（`Input::Frame` / `Input::Wake`），唤醒后立即 `poll_events`。
- **`cob-server-client`**：新增 `subscribe_events_topics(workspace_id, topics)`；`subscribe_events` 等价于空主题列表（全部主题）。

### 16.2 测试

- `cob-server-protocol` 11 个、`cob-server-core` 17 个（新增事件多订阅者扇出/唤醒回调、`events_since` 主题过滤）、`cobdeck-server` 单元 12 个（新增 `TopicFilter` 合并、多连接广播与主题过滤）、stdio 集成 8 个（订阅改为仅 `files.changed` 验证过滤，补充 `events.since` 主题过滤，事件经即时唤醒送达）。
- 验证 `cargo fmt` 与 `scripts/check-layers.ps1`。

### 16.3 M1 尚未完成

> `cob-ssh` 双向 exec 字节通道、bootstrap 启动流与真实 server 经 SSH 附着已在 §17 第四阶段完成；桌面端切换与打包内置 server 仍未完成。

- 桌面端 Backend 尚未切换到 server（依赖 `cob-ssh` 双向 exec 字节通道与打包内置 server；桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径）。
- Files：字节上传/下载流、大文件/二进制读取（`read_bytes`）、写操作 idempotency key、长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；状态缓存按 generation 失效尚未实现。
- 事件：每连接事件队列仍为无界 `mpsc`（按连接轮询排空），尚无显式反压/丢弃策略；没有单独的 `events.unsubscribe`（订阅随连接关闭释放）；Git 写操作不立即发布事件，依赖共享 watcher 的下一批变化。

## 17. M1 第四阶段落地记录（2026-12-18）

范围：补齐远程 server 的传输基础——`cob-ssh` 长连接双向 exec 字节通道、bootstrap 启动流与真实 server 经 SSH 附着的端到端验证；仍不包含桌面端 Backend 切换和打包内置 server。

### 17.1 新增与调整

- **`cob-ssh`**：
  - 新增 `SshControl::open_exec_stream(command, timeout)` 与 `ExecStream`：打开无 PTY 的 exec 会话通道，以字节流实现 `AsyncRead + AsyncWrite`；持有通道预算租约，传输失效时读写返回 `ConnectionAborted`，远端 stderr 被排空丢弃，drop 关闭通道。
  - `test_support::TestSshServer` 新增 `set_exec_program(program, args)`：把 exec 请求桥接到本地子进程 stdio（用于真实 `cobdeck-server --stdio` 端到端测试），并保留 `stream-echo` 原始回显模式；`test-support` feature 启用 `tokio/process`。
- **`cob-server-bootstrap`**：新增 `ServerInstall::launch_stdio_command()` 与 `open_stdio_stream(&SshControl, &ServerInstall)`，在已校验的安装结果上打开承载协议的 SSH exec 流；失败映射为 `BootstrapError::Remote`。
- **测试**：`apps/server/tests/ssh_attach.rs` 新增 2 个端到端用例：
  - 通过进程内 SSH 服务器桥接本地 `cobdeck-server --stdio`，经 `open_stdio_stream` 建立 `cob-server-client::Client`，完成握手、能力检查、`health`、`workspace.open`、`files.list` 与关闭；
  - 直接验证 `ExecStream` 的原始双向字节传输与 EOF 关闭。

### 17.2 测试

- `cobdeck-server --test ssh_attach` 2 个通过；`cob-server-bootstrap` 10 个通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 17.3 M1 尚未完成

> Files 原始字节读取、Git 提交详情/push 与重命名/未跟踪 diff 已在 §18 第五阶段完成。

- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：字节上传/下载流、大文件/二进制读取（`read_bytes`）、写操作 idempotency key、长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；状态缓存按 generation 失效尚未实现。
- 事件：每连接事件队列仍为无界 `mpsc`（按连接轮询排空），尚无显式反压/丢弃策略；没有单独的 `events.unsubscribe`（订阅随连接关闭释放）；Git 写操作不立即发布事件，依赖共享 watcher 的下一批变化。

## 18. M1 第五阶段落地记录（2026-12-18）

范围：补齐桌面端远程 Files/Git 面板迁移所需的协议与核心能力——原始文件字节读取、提交详情、push，以及支持重命名与未跟踪文件的 diff；仍不包含桌面端 Backend 切换和打包内置 server。

### 18.1 新增与调整

- **`cob-fs`**：新增 `FileBytes` 与 `LocalFs::read_bytes_meta`，一次读取返回原始字节及与 `read_file` 一致的 `etag`/`mtime`/`size`。
- **`cob-server-protocol`**：
  - 新增 `files.read_bytes`（`FileBytes`，标准 base64 载荷，`MAX_FILE_BYTES = 8 MiB`，`encode_file_bytes`/`decode_file_bytes` 辅助函数）。
  - 新增 `git.show`（`GitShowParams`/`GitShowResult`：hash/author/date/message/patch 与 `MAX_PATCH_BYTES = 2 MiB` 截断标记）。
  - 新增 `git.push`（`GitPushParams`，返回 `OperationResult`）。
  - `GitDiffParams` 增加 `orig_path`，用于重命名条目的双端 diff。
- **`cob-server-core`**：
  - `files::read_bytes` 在读取前按大小上限拒绝超大文件，返回原始载荷与元数据。
  - `git::diff` 改用 `GitRepo::file_diff` + `unified_patch`，未跟踪文件与重命名路径都生成与桌面本地一致的 unified patch；`binary`/`truncated` 来自同一 `FileDiff` 模型。
  - `git::show` 使用 `GitRepo::commit_detail` 并返回截断后的提交详情；`git::push` 委托 `GitRepo::push`，经仓库写锁串行化。
  - `error::from_git` 补充 push 失败分类：无上游/无推送目标 → `invalid_params`，rejected/non-fast-forward → `conflict`，鉴权失败 → `permission_denied`。
- **测试**：`cob-server-protocol` 12 个、`cob-server-core` 21 个（新增原始字节读取与上限、未跟踪/重命名 diff、提交详情与 patch 截断）、`cobdeck-server` stdio 8 个（新增 `files.read_bytes`、`git.show`、`git.push` 分发覆盖）。

### 18.2 测试

- `cargo test -p cob-server-protocol -p cob-fs -p cob-server-core`、`cargo test -p cobdeck-server` 通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 18.3 M1 尚未完成

- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：上传/下载流（大文件分块）、写操作 idempotency key、长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；状态缓存按 generation 失效尚未实现；push 的凭据交互、超时与进度流未建模。
- 事件：每连接事件队列仍为无界 `mpsc`（按连接轮询排空），尚无显式反压/丢弃策略；没有单独的 `events.unsubscribe`（订阅随连接关闭释放）；Git 写操作不立即发布事件，依赖共享 watcher 的下一批变化。


## 19. M1 第六阶段落地记录（2026-12-18）

范围：补齐服务端状态一致性与事件订阅生命周期——`git status` 按 workspace generation 缓存、Git 写操作成功后立即发布 `git.changed`、`events.unsubscribe`；仍不包含桌面端 Backend 切换和打包内置 server。

### 19.1 新增与调整

- **`cob-server-protocol`**：新增 `events.unsubscribe`（`METHOD_EVENTS_UNSUBSCRIBE`、`UnsubscribeEventsParams { workspace_id }`、`UnsubscribeEventsResult { workspace_id, unsubscribed }`），移除连接对某个 workspace 的全部事件订阅。
- **`cob-server-client`**：新增 `Client::unsubscribe_events(workspace_id)`。
- **`cob-server-core`**：
  - `WorkspaceState` 增加 `git status` 缓存，按 workspace generation 命中；watcher 批次推进 generation 后自然失效，成功的文件写操作（write/create/rename/copy/delete）主动清空缓存，避免写后读取旧状态。
  - Git 写操作（stage/unstage/discard/commit/push/branch.create/switch/delete）成功后同步推进 generation 并立即发布会话内 `git.changed` 事件、写入事件日志，不再等待 350 ms 防抖的 watcher；watcher 后续仍会产生自己的变化批次。
  - 抽出统一的事件追加 helper，复用日志截断与 seq 分配。
- **`cobdeck-server`**：`Connection` 处理 `events.unsubscribe`；当连接不再有任何 workspace 订阅时丢弃事件接收流，停止广播排队和唤醒，重新订阅时再建立。

### 19.2 测试

- `cob-server-protocol` 12 个、`cob-server-client` 2 个、`cob-server-core` 23 个（新增缓存命中/失效、文件写入后立即刷新状态、Git 写后同步事件与 generation 刷新）、`cobdeck-server` 单元 12 个（新增取消订阅与重复取消）、stdio 8 个（新增 `unsubscribe_events`）。
- `cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 19.3 M1 尚未完成

- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：上传/下载流（大文件分块）、写操作 idempotency key、长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件：每连接事件队列仍为无界 `mpsc`，尚无显式反压/丢弃策略；`events.unsubscribe` 仅支持按 workspace 整体取消，不支持移除部分 topic；Git 写后事件与随后的 watcher 批次可能重复。


## 20. M1 第七阶段落地记录（2026-12-18）

范围：补齐 Files 大文件/二进制传输——分块上传会话与按修订范围下载；仍不包含写操作 idempotency key、桌面端 Backend 切换和打包内置 server。

### 20.1 新增与调整

- **`cob-fs`**：新增 `transfer` 模块：
  - `LocalFs::start_upload` / `FileUpload`：分块追加原始字节，临时文件放在系统临时目录（避免长上传在工作区留下半成品和 watcher 噪声）；`finish` 把暂存内容复制到目标同目录的临时文件、同步、保留目标权限并原子重命名；支持 `expected_etag`/`force` 条件替换，冲突时目标不变；`Drop` 清理暂存文件。
  - `LocalFs::open_download` / `FileDownload`：打开时以流式 SHA-1 计算与现有 `etag` 同格式的修订标识；每块读取前重新校验路径、大小和 mtime，文件变化时返回 `Conflict` 与最新修订；支持随机偏移范围读取。
  - 附带上传/下载往返、越界大小、过期 etag、临时文件位置测试。
- **`cob-server-protocol`**：
  - 新增常量 `MAX_FILE_CHUNK_BYTES = 4 MiB`、`MAX_UPLOAD_BYTES = 4 GiB`。
  - 新增 RPC：`files.upload.begin/chunk/finish/cancel`（`UploadBeginParams`/`UploadBeginResult`、`UploadChunkParams`/`UploadProgress`、`UploadFinishParams`、`UploadCancelParams`）与 `files.download.begin/chunk/finish`（`DownloadBeginParams`/`DownloadBeginResult`、`DownloadChunkParams`/`FileChunk`、`DownloadFinishParams`）；载荷沿用标准 base64 辅助函数。
- **`cob-server-core`**：
  - 新增 `transfer` 模块管理上传/下载会话：上传 offset 必须等于已接收字节数；声明大小、单块上限和总量上限在追加前校验；finish 校验声明大小后原子替换并清空 `git status` 缓存；取消和 workspace 关闭会释放会话与暂存文件。
  - 会话总数上限 32、空闲 10 分钟自动回收；下载块长限制 1..=4 MiB，offset 不允许越过文件大小。
- **`cob-server-client`**：新增 `upload_bytes` 与 `download_bytes` 便捷方法，自动按服务端 `chunk_size` 循环并在失败时清理会话。

### 20.2 测试

- `cob-fs` 58 个（新增 transfer 4 个）、`cob-server-protocol` 13 个（新增传输 DTO 往返）、`cob-server-client` 2 个、`cob-server-core` 24 个（新增完整 RPC 上传/下载往返、offset 校验、过期 etag、取消与会话结束）、`cobdeck-server` 单元 12 个、ssh_attach 2 个、stdio 9 个（新增 5 MiB 跨块上传/下载、空文件、过期 etag 的端到端用例）。
- `cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 20.3 M1 尚未完成

> 文件写操作与 `files.upload.finish` 的 idempotency key 已在 §21 第八阶段完成。

- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：写操作（write/create/rename/copy/delete/upload）idempotency key、长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消；上传会话尚无进度事件。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件：每连接事件队列仍为无界 `mpsc`，尚无显式反压/丢弃策略；`events.unsubscribe` 仅支持按 workspace 整体取消；Git 写后事件与随后的 watcher 批次可能重复。


## 21. M1 第八阶段落地记录（2026-12-18）

范围：为 Files 写操作补齐幂等键重放，避免请求成功但响应丢失后的重试重复写入；仍不包含桌面端 Backend 切换和打包内置 server。

### 21.1 新增与调整

- **`cob-server-protocol`**：
  - `WriteFileParams`、`CreateFileParams`、`TransferFileParams`、`DeleteFileParams`、`UploadFinishParams` 新增可选 `idempotency_key` 字段（`#[serde(default, skip_serializing_if = "Option::is_none")]`）。
- **`cob-server-core`**：
  - `Core::call` 对带 `idempotency_key` 的 `files.write`/`create`/`rename`/`copy`/`delete`/`upload.finish` 走幂等路径：以 `(method, key)` 缓存成功结果与参数指纹；同 key 同参数直接重放缓存结果，同 key 不同参数返回 `invalid_params`；失败结果不缓存，可修正后重试。
  - 缓存最多保留 256 条成功记录（FIFO 淘汰），操作期间持有缓存锁以保证同一 key 的并发重试只执行一次副作用。
  - key 校验：必须为字符串、1–200 字节且不含控制字符。
- **测试**：`cob-server-protocol` 13 个（新增默认值断言）、`cob-server-core` 25 个（新增写入重放不覆盖外部改动、不同参数冲突、失败不缓存、`upload.finish` 会话消费后重放）、`cobdeck-server` stdio 10 个（新增跨 stdio 的幂等写入与复用 key 冲突）。

### 21.2 测试

- `cargo test -p cob-server-protocol -p cob-server-client -p cob-server-core`、`cargo test -p cobdeck-server` 通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 21.3 M1 尚未完成

> 事件队列反压、按 topic 取消订阅与 Git 重复事件抑制已在 §22 第九阶段完成。

- 幂等键目前只覆盖 Files 写操作与 `upload.finish`；`upload.begin/chunk`、Git 写操作尚无幂等 key；整段上传网络重试仍需要客户端复用同一 `upload_id` 或自行恢复 offset。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消；上传会话尚无进度事件。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件：每连接事件队列仍为无界 `mpsc`，尚无显式反压/丢弃策略；`events.unsubscribe` 仅支持按 workspace 整体取消；Git 写后事件与随后的 watcher 批次可能重复。


## 22. M1 第九阶段落地记录（2026-12-18）

范围：事件推送从无界 `mpsc` 改为有界队列并显式报告滞后，`events.unsubscribe` 支持移除部分 topic，抑制 Git 写后即时事件与随后 watcher 批次的重复 `git.changed`；仍不包含桌面端 Backend 切换和打包内置 server。

### 22.1 新增与调整

- **`cob-server-protocol`**：
  - 新增 topic 常量 `events.lagged` 与 `EventsLaggedPayload { workspace_id, dropped, seq }`：连接事件队列满时丢弃后续事件，并在下次排空时提示客户端用 `events.since` 或重新加载快照重同步。
  - `UnsubscribeEventsParams` 新增可选 `topics`（空表示整 workspace 退订）；`UnsubscribeEventsResult` 新增 `removed_topics`，`unsubscribed` 表示该 workspace 订阅已被完全移除。
- **`cob-server-core`**：
  - `Core::event_stream` / `event_stream_with_wake` 改为返回 `EventStream`；每次连接队列上限 `EVENT_QUEUE_LIMIT = 256`，满时按 workspace 累计 `dropped` 与最新 `seq`，通过 `drain()` 的 `EventDrain { events, lagged }` 交给传输层；丢弃流后自动从广播列表移除。
  - `WorkspaceState` 记录写后即时 `git.changed` 时间（10 秒窗口）：随后仅包含 `.git/` 元数据路径的 watcher 批次不再重复发布 `git.changed`（`files.changed.git_changed` 同步为 false）；包含工作区文件改动、溢出或超时的批次仍发布 `git.changed`。
- **`cobdeck-server`**：
  - `Connection` 持有 `EventStream`；`poll_events` 先按订阅与 topic 过滤发送事件，再为仍订阅的 workspace 发送 `events.lagged`。
  - `TopicFilter` 支持全量模式下的排除集合：按 topic 退订从 catch-all 过滤中排除该 topic 且保留其余/未来 topic；显式模式下移除最后一个 topic 时自动删除 workspace 订阅并在全部为空时释放事件流。
- **`cob-server-client`**：新增 `unsubscribe_events_topics`，`unsubscribe_events` 保持整 workspace 退订语义并复用新方法。
- **测试**：`cob-server-protocol` 13 个（新增 `events.lagged` 与 `removed_topics` 断言）、`cob-server-core` 27 个（新增有界队列丢弃/滞后统计、即时 Git 事件抑制元数据批次重复）、`cobdeck-server` 单元 14 个（新增 topic 过滤排除、按 topic 退订、滞后通知输出）、`ssh_attach` 2 个、`stdio` 10 个（新增跨 stdio 的按 topic 退订与整退订组合）。

### 22.2 测试

- `cargo test -p cob-server-protocol -p cob-server-client -p cob-server-core`、`cargo test -p cobdeck-server` 通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 22.3 M1 尚未完成

> Git 写操作幂等键已在 §23 第十阶段完成。

- 事件队列满时目前直接丢弃新事件并累计滞后计数，暂无按 topic 合并/压缩策略（例如连续 `files.changed` 合并）；`events.lagged` 仅提示需重同步，不会自动重放日志。
- 幂等键目前只覆盖 Files 写操作与 `upload.finish`；`upload.begin/chunk`、Git 写操作尚无幂等 key；整段上传网络重试仍需要客户端复用同一 `upload_id` 或自行恢复 offset。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消；上传会话尚无进度事件。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。


## 23. M1 第十阶段落地记录（2026-12-18）

范围：把第八阶段的幂等键机制扩展到 Git 写操作，避免请求成功但响应丢失后重试导致重复提交、重复建分支或切错分支；仍不包含桌面端 Backend 切换和打包内置 server。

### 23.1 新增与调整

- **`cob-server-protocol`**：
  - `GitPathsParams`（`git.stage`/`git.unstage`）、`GitDiscardParams`、`GitCommitParams`、`GitPushParams`、`GitBranchParams`（`git.branch.create`/`switch`）、`GitBranchDeleteParams` 新增可选 `idempotency_key` 字段（`#[serde(default, skip_serializing_if = "Option::is_none")]`）。
- **`cob-server-core`**：
  - `IDEMPOTENT_METHODS` 扩展到 `git.stage`、`git.unstage`、`git.discard`、`git.commit`、`git.push`、`git.branch.create`、`git.branch.switch`、`git.branch.delete`，复用现有 `(method, key)` 结果缓存、参数指纹校验与失败不缓存语义：同 key 同参数重放成功结果（提交返回原 hash、分支创建不再报 `already_exists`），同 key 不同参数返回 `invalid_params`。
  - 幂等键校验（字符串、1–200 字节、无控制字符）在 Git 写操作分发前同样生效。
- **测试**：`cob-server-protocol` 13 个（新增 Git 参数 `idempotency_key` 默认值断言）、`cob-server-core` 28 个（新增 `git.stage`/`git.commit`/`git.branch.create` 重放、不同参数冲突、失败不缓存后可重试、Git 写非法 key 拒绝）、`cobdeck-server` stdio 10 个（既有 Git 写操作用例新增提交与建分支的跨 stdio 重放断言）。

### 23.2 测试

- `cargo test -p cob-server-protocol -p cob-server-core`、`cargo test -p cobdeck-server` 通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。
- 与第五阶段相同，`git.push` 成功路径依赖远端仓库，当前沙箱下 MSYS Git 的 `sh.exe` 不可用，未覆盖真实 push 重放；仅验证其键校验与错误分类。

### 23.3 M1 尚未完成

> `files.upload.begin/chunk` 幂等与断点续传已在 §24 第十一阶段完成。

- 幂等缓存仅保存在进程内，server 重启后不保留；key 命名空间是 `(method, key)` 全局表，跨 workspace 复用同一 key 且参数不同会返回 `invalid_params`，客户端应生成全局唯一 key。
- `files.upload.begin/chunk` 仍无幂等 key；整段上传网络重试仍需要客户端复用同一 `upload_id` 或自行恢复 offset。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Files：长操作取消、服务端回收站语义、错误细分；搜索在连接线程同步执行，尚未后台化与取消；上传会话尚无进度事件。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件队列满时直接丢弃新事件并累计滞后计数，暂无按 topic 合并/压缩策略。


## 24. M1 第十一阶段落地记录（2026-12-18）

范围：为 `files.upload.begin`/`files.upload.chunk` 补齐幂等键与基于当前 `received` 的断点续传，并新增 `files.upload.status` 查询进度；仍不包含桌面端 Backend 切换和打包内置 server。

### 24.1 新增与调整

- **`cob-server-protocol`**：
  - 新增 `files.upload.status` 方法、`UploadStatusParams { upload_id }` 与 `UploadStatusResult { upload_id, workspace_id, path, received, chunk_size, size }`。
  - `UploadBeginParams`、`UploadChunkParams` 新增可选 `idempotency_key`（`#[serde(default, skip_serializing_if = "Option::is_none")]`）。
- **`cob-server-core`**：
  - `IDEMPOTENT_METHODS` 扩展至 `files.upload.begin` 与 `files.upload.chunk`：begin 同 key 同参数重放原 `UploadBeginResult`（同一 `upload_id`，不新建会话/临时文件），chunk 同 key 同参数重放缓存 `UploadProgress`，不同参数返回 `invalid_params`。
  - `files.upload.chunk` 的自动幂等：当 `offset < received` 且重发字节与暂存文件对应区间完全一致时按无操作处理并返回当前 `received`；字节不一致、跨过 `received` 的部分重叠或 `offset > received` 均返回 `invalid_params`。
  - `files.upload.status` 返回当前 `received`、声明 `size`、`chunk_size` 并刷新空闲计时。
  - 提前调用 `files.upload.finish`（声明大小未收齐）返回 `invalid_params` 但保留会话，补齐后可继续 `finish`（同一幂等 key 也可重试成功）。
  - 幂等参数指纹改为 SHA-1 摘要（`cob-server-core` 新增 `sha1` 依赖），避免大块 base64 数据在 256 条缓存中按原文占用内存。
- **`cob-fs`**：新增 `FileUpload::matches_received(offset, bytes)`，校验已暂存区间内容，供 chunk 重发去重使用。
- **`cob-server-client`**：新增 `upload_begin`、`upload_status`、`upload_chunk`、`upload_finish` 与 `resume_upload`（读取 `received` 后从该 offset 续传并 finish，失败不取消会话）；`upload_bytes` 改为复用这些基础方法。
- **测试**：`cob-fs` 59 个（新增 `matches_received` 区间校验）、`cob-server-protocol` 13 个（更新传输 DTO 默认值与 `UploadStatusResult` 往返）、`cob-server-client` 2 个、`cob-server-core` 29 个（新增 begin/chunk 重放、相同字节重复无操作、不同字节/重叠拒绝、status、提前 finish 保留会话后补传完成）、`cobdeck-server` 单元 14 个、`ssh_attach` 2 个、`stdio` 11 个（新增跨 stdio 的 begin/chunk 幂等与 `resume_upload` 端到端用例）。

### 24.2 测试

- `cargo test -p cob-fs -p cob-server-protocol -p cob-server-client -p cob-server-core`、`cargo test -p cobdeck-server` 通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 24.3 M1 尚未完成

- 上传会话仍只在内存中保存：server 进程退出/重启后丢失，空闲 10 分钟回收；断点续传适用于会话存活期间（含临时网络重试）。begin 幂等缓存重放的 `upload_id` 若对应会话已结束会得到 `not_found`，客户端此时应以新 key 重新 begin；幂等缓存本身也不跨进程持久化。
- 上传取消/进度事件已在 §25 第十二阶段完成；长操作取消、服务端回收站语义、错误细分仍未做；搜索仍在连接线程同步执行。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件队列满时直接丢弃新事件并累计滞后计数，暂无按 topic 合并/压缩策略。


## 25. M1 第十二阶段落地记录（2026-12-18）

范围：为上传会话补上可订阅的生命周期/进度事件（`files.upload.progress`）与取消语义，使同一 workspace 的订阅者能够跟踪 begin/chunk/finish/cancel，并在取消时丢弃暂存字节；仍不包含桌面端 Backend 切换和打包内置 server。

### 25.1 新增与调整

- **`cob-server-protocol`**：
  - 新增事件 topic `TOPIC_FILES_UPLOAD_PROGRESS = "files.upload.progress"`。
  - 新增 `UploadEventState`（`started`/`progress`/`completed`/`cancelled`，`snake_case`）与 `UploadProgressEvent { workspace_id, upload_id, path, state, received, size }`（`size` 在声明大小或完成时提供，缺省省略）。
- **`cob-server-core`**：
  - `files.upload.begin` 成功后发布 `started`（`received = 0`，带声明 `size`）；`files.upload.chunk` 仅在 `received` 前进时发布 `progress`（同 key 重放与相同字节重复无操作不再触发事件）；`files.upload.finish` 成功后发布 `completed`（`received`/`size` 为最终大小）；`files.upload.cancel` 移除会话后发布 `cancelled`（携带取消时的 `received` 与声明 `size`，暂存临时文件先释放再发布）。
  - 上传事件与其他 workspace 事件共用序号、`EVENT_LOG_LIMIT` 日志与广播队列，可通过 `events.subscribe`/`events.since` 按 topic 过滤或回放。
  - `Transfers::cancel_upload` 返回被移除的会话；对不存在或已结束的 `upload_id` 调用 `files.upload.cancel` 仍返回 `ok` 且不产生事件（保持幂等）。
- **`cob-server-client`**：新增 `Client::upload_cancel(upload_id)`；`upload_bytes` 失败清理改用该方法。
- **测试**：`cob-server-protocol` 13 个（新增 `UploadProgressEvent` 往返与 topic 断言）、`cob-server-core` 30 个（新增 begin/chunk/finish/cancel 事件内容、幂等重放与重复字节不重复发事件、重复取消无事件、`events.since` 按上传 topic 过滤）、`cobdeck-server` 单元 14 个、`ssh_attach` 2 个、`stdio` 12 个（新增跨 stdio 的上传进度事件订阅与取消端到端用例）。

### 25.2 测试

- `cargo test -p cob-server-protocol -p cob-server-client -p cob-server-core`、`cargo test -p cobdeck-server` 通过；`cargo fmt` 与 `scripts/check-layers.ps1` 通过。

### 25.3 M1 尚未完成

- 上传会话仍只在内存中保存，server 重启丢失；空闲 10 分钟过期回收与关闭 workspace 时直接丢弃会话，不发布 `cancelled` 事件；`files.upload.finish` 在最终条件替换阶段失败（如 `expected_etag` 冲突）也不发布终态事件。
- 每个推进的 chunk 都产生一条 `progress` 事件的问题已在 §26 第十三阶段通过节流与实时队列合并处理；上传取消仅按 `upload_id` 生效，没有按连接/workspace 批量取消。
- 长操作取消（搜索/Git/下载）、服务端回收站语义、错误细分仍未做；搜索仍在连接线程同步执行。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件队列满时直接丢弃新事件并累计滞后计数，暂无按 topic 合并/压缩策略。


## 26. M1 第十三阶段落地记录（2026-12-18）

范围：为上传 `progress` 事件加上源头节流与实时队列合并，避免高频小分块上传把 `files.upload.progress` 刷满 256 条事件日志、每连接事件队列或被慢消费者拖成滞后；仍不包含桌面端 Backend 切换和打包内置 server。

### 26.1 新增与调整

- **`cob-server-core`**：
  - 新增 `UPLOAD_PROGRESS_EVENT_INTERVAL = 100 ms`（每上传会话的 `progress` 最小间隔）及 `Core::with_upload_progress_interval(interval)` 覆盖入口（测试与后续调参用）。
  - `UploadSession` 记录 `last_progress_event: Option<Instant>`：首个推进 `received` 的 chunk 立即发布 `progress`（leading edge），之后同一会话的 `progress` 在间隔内节流；`started`/`completed`/`cancelled` 永不节流。被节流的 chunk 不写事件日志，但服务端 `received`、`files.upload.status` 与最终 `completed`/`cancelled` 事件仍带最新进度。
  - 实时事件队列 `StreamState::push` 对尚未被消费者取走的 `progress` 快照按 `(workspace_id, upload_id)` 合并：新快照替换旧快照并移到队尾，保持队列内 `seq` 升序；`started`/`completed`/`cancelled` 不参与合并。合并不触发 drop/lag，因此单个上传的高频进度不会填满实时队列；事件日志仍保留每条已实际发出的进度事件供 `events.since` 回放。
> 进度事件日志的按上传合并与配额已在 §27 第十四阶段完成。
- **测试**：`cob-server-core` 32 个（新增节流测试：首个 chunk 立即发、间隔内后续 chunk 被节流且不占日志、`upload.status` 仍最新、`completed` 带最终大小、间隔过后恢复发送；新增实时队列合并测试：同上传旧快照被替换并保序、终态不合并、高频突发不占满队列也不报 lag）、其余包计数不变（`cob-server-protocol` 13、`cob-server-client` 2、`cobdeck-server` 单元 14、`ssh_attach` 2、`stdio` 12）。

### 26.2 测试

- `cargo test -p cob-server-core`、`cargo test -p cobdeck-server`、`cargo fmt -p cob-server-core -p cobdeck-server -- --check`、`scripts/check-layers.ps1` 通过。

### 26.3 M1 尚未完成

- 节流间隔固定为默认 100 ms，server 尚无 CLI/配置开关；间隔内的最后一个中间进度不会单独补发（由 `completed`/`cancelled` 的最终 `received` 兜底），观测延迟上限约 100 ms。
- 合并只作用于实时未读队列的问题已由 §27 第十四阶段的按上传日志合并/配额处理；取消上传仅按 `upload_id`，没有按连接/workspace 批量取消。
- 长操作取消（搜索/Git/下载）、服务端回收站语义、错误细分仍未做；搜索仍在连接线程同步执行。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件队列满时对不可合并事件直接丢弃新事件并累计滞后计数，暂无其他 topic 的合并/压缩策略。


## 27. M1 第十四阶段落地记录（2026-12-18）

范围：为 workspace 事件日志加上按上传合并与进度日志配额，避免长时间/多并发上传的 `progress` 快照持续挤占 256 条 `events.since` 日志、冲掉文件与 Git 事件；实时投递仍保持 §26 的节流/合并语义，仍不包含桌面端 Backend 切换和打包内置 server。

### 27.1 新增与调整

- **`cob-server-core`**：
  - 新增 `UPLOAD_PROGRESS_LOG_LIMIT = 32`（与最大并发传输数一致），限制单个 workspace 事件日志中保留的 `progress` 快照数量。
  - `WorkspaceState::append_events` 识别上传事件 `(state, upload_id)`：追加 `progress` 前先移除日志中同一 `upload_id` 的旧 `progress` 记录再追加最新快照；追加 `completed`/`cancelled` 前移除该上传保留的 `progress` 快照再追加终态事件。实时返回/广播的事件不变（所有已发出事件仍按序投递）。
  - 日志配额与保护：追加后若保留的 `progress` 记录超过 `UPLOAD_PROGRESS_LOG_LIMIT`，从最旧的上传进度快照开始淘汰；日志已满（`EVENT_LOG_LIMIT`）时，上传进度/终态事件优先淘汰最旧的保留进度快照而非普通事件；若日志全为非进度事件且无进度可淘汰，新 `progress` 仍分配 `seq` 并实时广播，但不写入保留日志（best-effort 回放）；终态事件仍会按总容量淘汰最旧记录。
  - `events.since` 回放不再包含被合并/被终态覆盖/被配额淘汰的进度快照序号；若非进度事件未被淘汰，文件/Git 事件回放不受影响。若被删除的记录原本位于日志最前端，既有 reset 检测会把该回放判定为 `reset = true`（保守语义）。
> 下载进度/取消事件与共享进度日志配额已在 §28 第十五阶段完成（配额常量泛化为 `TRANSFER_PROGRESS_LOG_LIMIT`）。
- **测试**：`cob-server-core` 33 个（新增 `upload_progress_log_coalesces_per_upload_and_respects_quota`：同上传进度替换保持与 `files.changed` 的日志顺序、终态移除进度、不同上传互不干扰、超配额淘汰最旧进度、满日志非进度事件不被进度挤掉、混合满日志优先淘汰旧进度）、`cobdeck-server` 单元 14 个、`ssh_attach` 2 个、`stdio` 12 个（更新 `events.since` 断言为每上传 started+终态各一条）、`cob-server-protocol` 13 个、`cob-server-client` 2 个。

### 27.2 测试

- `cargo test -p cob-server-core`、`cargo test -p cobdeck-server`、`cargo fmt -p cob-server-core -p cobdeck-server -- --check`、`scripts/check-layers.ps1` 通过。

### 27.3 M1 尚未完成

- 进度快照的日志保留为 best-effort：日志满且无旧进度可淘汰时会产生 `seq` 间隙，客户端应按完成/取消事件的最终 `received` 兜底；`started`/`completed`/`cancelled` 仍按普通事件占用容量，大量上传的终态事件同样会淘汰更早的文件/Git 事件（无按 topic 的独立配额）。
- `UPLOAD_PROGRESS_LOG_LIMIT` 固定为 32，无配置入口；取消上传仍仅按 `upload_id`，没有按连接/workspace 批量取消。
- 长操作取消（搜索/Git/下载）、服务端回收站语义、错误细分仍未做；搜索仍在连接线程同步执行。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件队列满时对不可合并事件直接丢弃新事件并累计滞后计数，暂无其他 topic 的合并/压缩策略。
> 下载进度/取消事件已在 §28 第十五阶段完成；进度日志配额已泛化为上传/下载共享的 `TRANSFER_PROGRESS_LOG_LIMIT`。


## 28. M1 第十五阶段落地记录（2026-12-18）

范围：为范围下载会话补上可订阅的生命周期/进度事件（`files.download.progress`）与取消 RPC（`files.download.cancel`），并把上传专用的进度节流、实时队列合并、事件日志合并/配额泛化到下载；仍不包含桌面端 Backend 切换和打包内置 server。

### 28.1 新增与调整

- **`cob-server-protocol`**：
  - 新增方法 `METHOD_FILES_DOWNLOAD_CANCEL = "files.download.cancel"` 与 `DownloadCancelParams { download_id }`。
  - 新增事件 topic `TOPIC_FILES_DOWNLOAD_PROGRESS = "files.download.progress"`。
  - 新增 `DownloadEventState`（`started`/`progress`/`completed`/`cancelled`，`snake_case`）与 `DownloadProgressEvent { workspace_id, download_id, path, state, transferred, size }`；`transferred` 为该会话累计已返回的字节数（重复/重叠范围读取按每次返回累加），`size` 为打开时固定的文件修订大小（必填）。
- **`cob-server-core`**：
  - `DownloadSession` 记录累计 `transferred` 与 `last_progress_event`；`transfer::download_chunk` 成功读取后累加返回字节数。
  - `files.download.begin` 成功后发布 `started`（`transferred = 0`、`size`）；`files.download.chunk` 仅在返回字节数前进时发布 `progress`，按 `DOWNLOAD_PROGRESS_EVENT_INTERVAL = 100 ms` 节流（首个推进 chunk 立即发送，终态不节流，与上传一致）；`files.download.finish` 成功后发布 `completed`（携带累计 `transferred` 与文件 `size`）；`files.download.cancel` 移除会话后发布 `cancelled`（不存在或已结束的 `download_id` 仍返回 `ok` 且不产生事件）。
  - 新增 `Core::with_download_progress_interval(interval)` 覆盖节流间隔（测试/后续调参）。
  - 进度合并逻辑泛化为传输事件：实时队列与事件日志按 `(workspace_id, topic, transfer_id)` / `(topic, transfer_id)` 识别并合并 `progress` 快照，`completed`/`cancelled` 覆盖各自上传或下载的保留进度；日志配额改为 `TRANSFER_PROGRESS_LOG_LIMIT = 32`，上传与下载进度共享该配额，满日志保护非进度事件与 best-effort 语义不变。
  - `events.since` 回放同样按 `files.download.progress` 过滤/回放保留的 started + 终态事件。
- **`cob-server-client`**：
  - 新增 `download_begin`、`download_chunk`、`download_finish`、`download_cancel` 基础方法；`download_bytes` 改为复用它们，失败清理从 `download_finish` 改为 `download_cancel`（不再发出 `completed` 事件）。
- **测试**：
  - `cob-server-protocol` 13 个（新增 `DownloadCancelParams`/`DownloadProgressEvent` 往返、`snake_case` 与 topic 断言）、`cob-server-core` 37 个（新增下载 started/progress/completed/cancelled 内容与重复范围累加、重复取消无事件、下载节流与间隔后恢复、实时队列按下载合并、按下载日志合并且上传/下载共享进度配额）、`cob-server-client` 2 个、`cobdeck-server` 单元 14 个、`ssh_attach` 2 个、`stdio` 13 个（新增跨 stdio 的下载进度订阅、取消与完成事件端到端用例）。

### 28.2 测试

- `cargo test -p cob-server-protocol -p cob-server-client -p cob-server-core`、`cargo test -p cobdeck-server`、`cargo fmt -p cob-server-protocol -p cob-server-client -p cob-server-core -p cobdeck-server -- --check`、`scripts/check-layers.ps1` 通过。

### 28.3 M1 尚未完成

- 下载进度未提供 `files.download.status` 查询；下载会话仍只在内存中，关闭 workspace/空闲 10 分钟回收时不发布 `cancelled` 事件；`files.download.finish` 可提前结束部分范围下载并记录 `transferred`，不要求读完文件。
- 进度节流间隔、进度日志配额仍为固定常量，无 server CLI/配置开关；长操作取消（搜索/Git 同步执行）仍未做。
- 服务端回收站语义、错误细分仍未做。
- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`。
- Git：diff/log/branches 仍走系统 Git，gix diff/log 尚未替换；merge/rebase/cherry-pick/resolve-continue 等复杂写操作未接入；push 的凭据交互、超时与进度流未建模。
- 事件队列满时对不可合并事件直接丢弃新事件并累计滞后计数，暂无其他 topic 的合并/压缩策略。
> `files.download.status` 与空闲回收 `cancelled` 事件已在 §29 第十六阶段完成；`files.download.finish` 可提前结束部分范围下载仍保留。

## 29. M1 第十六阶段落地记录（2026-12-19）

范围：补齐下载会话的 `files.download.status` 查询，并让空闲回收的传输会话发布取消事件。由并行分支 `feat/download-status-idle-cancel` 实现后合入 `develop`。

### 29.1 新增与调整

- **`cob-server-protocol`**：
  - 新增方法 `METHOD_FILES_DOWNLOAD_STATUS = "files.download.status"`、`DownloadStatusParams { download_id }` 与 `DownloadStatusResult { download_id, workspace_id, path, transferred, size, chunk_size }`；`transferred` 为该会话累计返回字节数，`size` 为打开时固定的文件大小，`chunk_size` 为 `MAX_FILE_CHUNK_BYTES`。
- **`cob-server-core`**：
  - `transfer::download_status` 每次查询刷新 `last_used` 并返回当前快照；未知或已结束的 `download_id` 返回 `not_found`。
  - `Transfers::cleanup_expired(now, idle_timeout)` 改为返回被移除的 `ExpiredTransfers`（上传/下载会话）；`Core::with_transfer_idle_timeout(Duration)` 覆盖空闲超时（默认仍为 `TRANSFER_IDLE_TIMEOUT = 10 min`）。
  - 新增统一的 `cleanup_expired_transfers`：在释放 `transfers` 锁后为被回收会话发布 `files.upload.progress` / `files.download.progress` 的 `cancelled` 事件（`state = cancelled`，携带已接收/已传输字节与大小）；会话在锁内移除，因此同一会话只发一次；对应 workspace 已关闭时沿用既有发布路径静默忽略，关闭 workspace 主动丢弃会话仍不发事件。
  - 所有上传/下载 RPC 入口先执行空闲清理；新增 `files.download.status` 分发与处理。
- **`cob-server-client`**：
  - 新增 `Client::download_status(download_id)`。
- **测试**：
  - `cob-server-core` 39 个（新增 `download_status_reports_progress_and_refreshes_idle_timer` 覆盖累计进度、刷新空闲计时、未知/已结束会话；新增 `idle_transfer_cleanup_publishes_cancel_events_once` 覆盖上传/下载空闲取消事件只发一次及关闭 workspace 不发事件）。
  - `cob-server-protocol` 13 个（新增 `DownloadStatusParams`/`DownloadStatusResult` 往返与方法名断言）、`cob-server-client` 2 个、`cobdeck-server` 单元 14 个、`ssh_attach` 2 个、`stdio` 14 个（新增 `download_status_over_stdio` 端到端查询、累计与结束后 `not_found`）。

### 29.2 测试

- `cargo test -p cob-server-protocol -p cob-server-client -p cob-server-core`、`cargo test -p cobdeck-server`、`cargo fmt -p cob-server-protocol -p cob-server-client -p cob-server-core -p cobdeck-server -- --check`、`scripts/check-layers.ps1` 通过。
- 已知既有偶发失败：`workspace::tests::git_write_publishes_event_immediately_and_refreshes_status` 在并行测试负载下偶发失败，单独重跑与后续全量运行通过；待后续稳定化（与第十六阶段改动无关）。

### 29.3 M1 尚未完成

- 桌面端 Backend 尚未切换到 server：桌面 Files/GIT 面板及 diff 仍走现有 Local/SFTP/remote exec 路径；桌面打包尚未内置各目标 server 二进制，也未在远程窗口流程中调用 `ensure_server` + `open_stdio_stream`（适配层第一切片已在 §30 合入，UI/Backend 切换仍待做）。
- 进度节流间隔与进度日志配额仍为固定常量，无 server CLI/配置开关；`files.download.finish` 仍可提前结束部分范围下载并记录 `transferred`。
- 文件搜索/长 Git 查询仍同步执行，取消只取消客户端等待；服务端回收站语义与更细错误码未做。
- Git：diff/log/branches 已由 §31 切到 gix 主路径（保留系统 Git fallback）；merge/rebase/cherry-pick/resolve 等复杂写操作与 push 凭据/超时/进度流未建模。
- 事件队列满时不可合并事件的丢弃/滞后计数、其他 topic 的日志配额与合并、`started`/终态容量隔离仍未做。

## 30. M1 第十七阶段落地记录（2026-12-19）

范围：在桌面端新增 server-backed 文件适配层第一切片（不切换 `Backend` 枚举与 UI，不新增用户可见字符串）。由并行分支 `feat/desktop-server-backend` 实现后合入 `develop`。

### 30.1 新增与调整

- **`apps/desktop/Cargo.toml` / `Cargo.lock`**：增加 `cob-server-protocol`、`cob-server-client`、`cob-server-bootstrap` 依赖。
- **`apps/desktop/src/main.rs`**：挂载 `server_backend` 模块（暂以 `#[allow(dead_code)]` 等待 UI 接入）。
- **新增 `apps/desktop/src/server_backend.rs`**：
  - `ServerFs { client: Arc<Client>, workspace: WorkspaceInfo }`：支持复用已有 `Arc<Client>` 打开 workspace（`open`）、接管已打开的 `WorkspaceInfo`（`from_workspace`），以及通过 `ensure_server` + `open_stdio_stream` + `Client::connect` 建立连接的 `open_via_ssh`；提供 `workspace()` / `root()`。
  - 按现有 `Backend` 风格在桌面 Tokio runtime 上返回 `FsReply`：`list`、`stat`、`exists`、`read_file`、`read_bytes`、`write_file_encoded`（encoding/eol/expected_etag/force）、`create_file`、`create_dir`、`rename`、`copy`、`delete`（服务端无回收站，忽略 `_trash` 并返回 `DeleteOutcome::Permanent`）。
  - 协议 DTO ↔ `cob_fs` 类型转换：`FileKind`/`EntryKind`、编码、换行、`FileListing`/`Entry`（返回路径经 `remote_abs_path`）、`FileContent`（`root: None`，避免把服务端路径当本地路径做 containment/图片解析）、base64 `FileBytes` 解码、`WriteResult`。
  - 错误映射到 `FsError`：按服务端错误消息恢复 `NotFound`/`Exists`/`NotEmpty`/`IsDirectory`/`BadPath`/`TooLarge` 的路径，解析 `Conflict` 的 `current_etag`/`mtime`/`size`，`ClientError`/`BootstrapError` 映射为 `FsError::Io`。
- **测试**：`server_backend` 模块内 13 个单元测试（类型转换、错误映射，以及基于 `tokio::io::duplex` 脚本化协议服务端的完整 client 往返，逐 RPC 校验参数与响应）。

### 30.2 测试

- `cargo test -p cobdeck server_backend`：13 passed / 0 failed。
- `cargo fmt -p cobdeck -- --check`：改动文件无格式差异（仅剩 `apps/desktop/src/backend.rs:410/668` 的既有差异）；`scripts/check-layers.ps1` 通过。
- `cargo test -p cobdeck` 另有 5 个既有测试失败，已在未改动相关代码的 `develop` 基线上复现确认与本切片无关：
  `app::deferred_restore_tests::{a_finished_connection_does_not_steal_focus_from_another_control, an_open_overlay_keeps_focus_when_a_connection_finishes, retrying_an_error_placeholder_focuses_the_terminal_when_connected}` 与
  `terminal_pane::tests::{enter_reconnect_accepts_lost_focus_after_the_old_view_is_dropped, dead_control_retry_requests_host_reconnect_and_cancel_returns_to_retry}`。

### 30.3 M1 尚未完成

- `Backend` 枚举、Files/GIT 面板、diff 与远程窗口流程尚未切到 `ServerFs`；`server_backend` 模块目前为 `#[allow(dead_code)]`。
- 尚未封装 `files.search`/`files.find`、Git RPC、事件订阅（`events.subscribe`/`events.since`）、分块上传/下载与连接关闭/重连生命周期。
- `open_via_ssh` 尚无自动化测试覆盖，也未接入远程窗口流程；打包尚未内置各目标平台的 server 二进制。
- 5 个既有桌面 focus/reconnect 测试失败与 `apps/desktop/src/backend.rs` 的既有 rustfmt 差异待后续修复。

## 31. M1 第十八阶段落地记录（2026-12-19）

范围：把 `git.diff`/`git.log`/`git.branches` 的主路径从系统 Git 换成 gix，保留系统 Git fallback 与统一结果模型；协议与 `workspace.rs` 分发签名不变。由并行分支 `feat/git-gix-queries` 实现后合入 `develop`。

### 31.1 新增与调整

- **`crates/cob-server-core/src/git.rs`**：
  - 新增 `gix_diff`、`gix_log`、`gix_branches` 作为主路径；原 `cob-git` 实现保留为 `diff_with_git`、`log_with_git`、`branches_with_git` fallback。gix 无法处理（非仓库、异常布局等）时回退系统 Git；非法路径等 `InvalidParams` 直接返回错误；非仓库映射为 `NotARepository`。
  - `diff`：gix 读取 HEAD / index / worktree 内容；staged 比较 HEAD↔index，unstaged 比较 index↔worktree；未跟踪文件、重命名 `orig_path`、子目录 workspace、2 MiB 上限截断与 binary 判定保持不变；统一 patch 文本复用 `cob_git::FileDiff::build` 与 `unified_patch`，与系统 Git 结果对齐。
  - `log`：gix rev-walk 按提交时间倒序，字段与 `git log --format=%h%x09%an%x09%ad%x09%s --date=short` 对齐，`limit` 仍限制在 `1..=100`。
  - `branches`：gix 遍历本地与远程跟踪引用，保持 `%(refname:short)` 语义（`refs/remotes/<remote>/HEAD` 缩短为 `<remote>`）、`current`、`upstream`、`ahead`/`behind` 与排序。
- **测试**：`cob-server-core` 在合入第十六阶段后共 45 个（新增 6 个 gix 测试：worktree/index/rename diff 与系统 Git 逐项比对、binary/truncated、log 顺序/字段/limit、branches upstream 分歧与 remote HEAD、子目录 workspace 与非法路径、非仓库错误）；`cob-git` 74 个保持通过。

### 31.2 测试

- `cargo test -p cob-server-protocol -p cob-server-client -p cob-server-core -p cob-git`（13 / 2 / 45 / 74 passed）、`cargo test -p cobdeck-server`（单元 14、`ssh_attach` 2、`stdio` 14）、`cargo fmt -p cob-server-core -- --check`、`scripts/check-layers.ps1` 通过。

### 31.3 M1 尚未完成

- gix 与 Git CLI 在 filters/LFS/submodule/异常仓库上的行为差异尚缺兼容测试；log 同时间提交的遍历顺序与签名/标签等细节未与所有 Git 配置组合验证。
- merge/rebase/cherry-pick/abort/continue/resolve 等复杂写操作仍未接入；push 的凭据交互、超时与进度流未建模。
- 长 Git 查询仍同步执行，协议 `Cancel` 只取消客户端等待，不中止服务端执行。

## 32. M1 第十九阶段落地记录（2026-12-19）

范围：并行交付桌面端适配层第二切片、桌面端焦点/回连测试修复、传输进度配置化与 CLI 开关及 flaky 测试稳定化；经集成分支 `integration/m1-wave-1`（提交 `9c2f6f5`、`14f05ae`、`ee8c6eb`）合入 `develop`，另以 `b1593a1` 修复 `cob-search` 既有 rustfmt 差异。

### 32.1 新增与调整

- **桌面端 `apps/desktop/src/server_backend.rs`（T4，`feat/desktop-server-adapter-2`）**：
  - 新增 `find_names`（`files.find`）与 `search_content`（`files.search`）：把桌面 `SearchOptions` 映射为协议 `SearchOptionsParams`，将 `FilesFindResult`/`FilesSearchResult` 转为 `NameSearchResult`/`RemoteContentResult`（保留 `truncated`、`timed_out` 与命中字段）；支持客户端截止时间（`request_with_timeout`）与协作式 `Cancellation` 轮询，超时/取消返回空结果。
  - 新增 Git 只读 RPC 封装：`git_status`、`git_diff(path, orig_path, staged)`、`git_log(limit)`、`git_show(revision)`、`git_branches`，走现有 request 通道并返回协议结果类型（`GitStatusResult` 等），错误映射沿用 `FsError`。
  - 模块注释明确限制：当前 `cob-server-client` 无公开逐请求取消接口，服务端同步执行，取消仅停止本地等待，迟到响应由客户端丢弃。
  - 测试：新增 6 个（模块内共 19 个）；脚本化 `tokio::io::duplex` 服务端覆盖 method 名、参数序列化、响应解析、错误映射，以及搜索超时/取消返回空结果。
- **桌面端焦点/回连测试与格式（T5，`fix/desktop-focus-reconnect-tests`）**：
  - `app.rs` 的 `deferred_restore_tests` 改用 `wait_for_shell_requests`（只等待服务端收到 shell 请求，不 `run_until_parked` 驱动连接结果），并新增断言确认占位面板处于未连接状态；3 个失败用例恢复通过。
  - `terminal_pane.rs` 回连测试去除等待循环中的 `run_until_parked`，用 `cx.executor().advance_clock(60ms)` 释放 `set_visible(true)` 调度的旧 view 刷新帧，并断言焦点句柄与已连接终端不 arm `focus_on_ready`；2 个失败用例恢复通过。
  - 修复 `apps/desktop/src/backend.rs` 既有 2 处 rustfmt 差异。
- **`cob-server-core` / `cobdeck-server`（T6，`feat/server-transfer-config`）**：
  - `Core::with_transfer_progress_log_limit(usize)` 覆盖每 workspace 的传输进度日志配额；`0` 回退默认 `TRANSFER_PROGRESS_LOG_LIMIT = 32`；`WorkspaceState::append_events`/`trim_progress_log` 使用配置值，上传与下载共享配额，满日志保护与非进度事件语义不变。
  - 新增 CLI 开关并与现有 `--heartbeat-ms` 风格一致：`--upload-progress-ms N`、`--download-progress-ms N`（允许 `0` 表示每个推进 chunk 都发，默认 100）、`--transfer-progress-log-limit N`（必须 > 0）；更新 `--help`/模块注释，`serve_stdio` 构造 `Core` 并传入 `Connection::with_core`。
  - 稳定化 `workspace::tests::git_write_publishes_event_immediately_and_refreshes_status`：写入前订阅事件并等待该写入的 watcher `files.changed` 批次落定再记录 `generation_before`；断言即时 `git.changed` 的 `generation > generation_before`，状态查询 `generation >= payload.generation`（允许 watcher 随后因 `.git/index` 发布元数据批次）且暂存结果正确。
  - 测试：`cob-server-core` 新增 1 个（自定义配额、0 回退默认、上传/下载共享配额、满日志保护、混合满日志）；`cobdeck-server` 新增 3 个单元参数解析测试（共 3 个）与 1 个 `stdio` 端到端测试（共 15 个）。
- **格式修复**：`crates/cob-search/src/lib.rs` 与 `plan.rs` 的 4 处既有 rustfmt 差异已修正，`cargo fmt --all -- --check` 通过。

### 32.2 测试

- 集成门禁（`integration/m1-wave-1 @ ee8c6eb`）：`cargo test --workspace` 1177 passed / 0 failed（7 ignored）；`scripts/check-layers.ps1` 通过；`cargo fmt --all -- --check` 在 `b1593a1` 后通过；release/package 未跑。
- 切片测试：`cargo test -p cobdeck server_backend` 19 passed；`cargo test -p cobdeck` 通过（含 5 个修复用例）；`cargo test -p cob-server-core -p cob-server-protocol -p cobdeck-server` 通过。

### 32.3 M1 尚未完成

- 桌面端 `Backend` 枚举、Files/GIT 面板、diff（`diff_pane.rs`）与远程窗口流程尚未切换到 `ServerFs`；`server_backend` 新方法尚未接入 UI，模块仍为 `#[allow(dead_code)]`；Git 只读结果尚未转换为 app 旧模型。
- 事件订阅（`events.subscribe`/`events.since`）与连接关闭/重连生命周期、分块上传/下载适配层、`open_via_ssh` 自动化测试与远程窗口接入、打包内置各目标 server 二进制仍未做。
- 搜索超时/取消仅客户端语义，服务端仍同步执行；协议无逐请求取消能力。
- `with_transfer_progress_log_limit` 对 `> EVENT_LOG_LIMIT` 的值不做截断（受日志总容量约束）；`transfer.rs` 未改动，进度节流间隔配置沿用既有构造器；长操作取消（搜索/Git）、服务端回收站语义、错误细分仍未做。
- gix 与 Git CLI 在 filters/LFS/submodule/异常仓库上的兼容测试、Git 复杂写操作、push 凭据/超时/进度流仍未覆盖。
- 事件队列满时不可合并事件的丢弃/滞后计数、其他 topic 的日志配额与合并、`started`/终态容量隔离仍未做。

## 33. M1 第二十阶段落地记录（2026-12-19）

范围：并行交付桌面端适配层第三切片（事件订阅与分块传输）、gix/Git CLI 兼容测试与修复、传输生命周期事件日志配额隔离与 CLI 开关、客户端下载断点续传；经集成分支 `integration/m1-wave-2`（提交 `720c264`、`925db6a`、`46e31b9`、`af9e0dd`）合入 `develop`。`34dce0b` 已将 `cob-worker-delivery`/`cob-integration` 两份 skill 提交入库。

### 33.1 新增与调整

- **桌面端 `apps/desktop/src/server_backend.rs`（T7，`feat/desktop-server-adapter-3`）**：
  - 事件订阅：新增 `ServerFs::subscribe_events(topics)`（空列表=全部）、`unsubscribe_events`、`events_since` 与 `EventSubscription` 句柄（`workspace_id`/`generation`/`topics`/`last_seq`、`recv`/`try_recv`/`unsubscribe`）；先注册 `event_receiver` 再发送 `events.subscribe`，避免漏收首个推送事件；错误按现有 `ClientError -> FsError` 风格映射。订阅为连接级共享，drop 不隐式退订。
  - 分块上传 `upload_bytes`：按 `files.upload.begin` 返回的 `chunk_size` 分块调用 `files.upload.chunk`，支持进度回调与 `Cancellation`；取消/失败调用 `files.upload.cancel` 清理会话；结果复用既有 `WriteResult` 转换。
  - 分块下载 `download_bytes`：基于 `files.download.begin/chunk/finish/cancel` 按修订范围下载，返回 `FsFileBytes`，支持进度回调与取消，失败/取消调用 `files.download.cancel`；校验 `chunk.offset`/eof/空 chunk，避免死循环。
  - 测试：新增 5 个（模块内共 24 个）；脚本化 duplex 服务端覆盖 `events.subscribe/unsubscribe/since`、上传/下载分块参数序列化、进度回调、取消路径确实发送 cancel RPC、错误映射，并保留第一/二切片既有测试。
- **`crates/cob-server-core/src/git.rs`（T8，`test/git-gix-compat`）**：
  - 补 11 个仓库级兼容测试：`.gitattributes` text/eol、filter/LFS pointer、submodule gitlink、unborn/detached HEAD、linked worktree、特殊路径（空格/Unicode/控制字符）、非法/损坏仓库、等时间戳 merge 的 log 顺序、log limit 边界（1/100/101）、status 路径转义与条目排序。
  - 修复 gix 主路径差异：`discover_gix_repo` 处理无法打开的 `.git` 标记并回退系统 Git（不向上误发现父仓库）；detached 分支名对齐 `(detached)`；status 条目改为已跟踪在前、未跟踪在后，`ignored` 排序对齐 CLI；log 改为带显式队列序的按提交时间遍历以稳定等时间戳顺序；路径输出按 Git `core.quotePath` 规则转义。
- **`crates/cob-server-core/src/workspace.rs` / `apps/server/src/main.rs` / `apps/server/tests/stdio.rs`（T9，`feat/server-transfer-lifecycle-log`）**：
  - 新增 `TRANSFER_LIFECYCLE_LOG_LIMIT = 64`（上传/下载共享）与 `Core::with_transfer_lifecycle_log_limit(usize)`（`0` 回退默认；大值受 `EVENT_LOG_LIMIT` 约束）；`WorkspaceState` 保存独立进度/生命周期配额，进度与生命周期淘汰统一走 `trim_transfer_log`。
  - 满日志隔离：插入进度快照时优先淘汰最旧进度快照，无则只广播不保留；插入生命周期事件时优先淘汰最旧保留生命周期事件，无则只广播不保留。普通事件不再被任何传输事件挤出保留日志；普通事件满日志中的传输事件仍分配 `seq` 并实时广播（`events.since` best-effort 语义保持）。
  - CLI 新增 `--transfer-lifecycle-log-limit N`（必须 > 0，默认 64）并传入 Core；更新 `--help`/模块注释与参数解析断言。
  - 测试：`cob-server-core` 新增 1 个（默认值、自定义配额、上传/下载共享、终态覆盖进度、满日志仅普通事件、混合满日志、`0` 回退）；`stdio` 新增 1 个端到端用例（共 16 个）。
- **`crates/cob-server-client/src/lib.rs`（T10，`feat/client-download-resume`）**：
  - 新增 `Client::resume_download(download_id, partial)` 与 `ResumedDownload { workspace_id, path, size, bytes }`：查询 `files.download.status`，要求 `partial.len() <= size`，从 `partial.len()` 偏移按 `chunk_size` 续传缺失范围，校验 `chunk.offset`、空 chunk、越界与提前 eof；分片/协议错误保持会话打开（不 `finish`/`cancel`），成功后 `download_finish`。`etag`/`mtime` 不在 status 中，需调用方保留 `download_begin` 结果。
  - `download_bytes` 与 `resume_download` 共用 `decode_download_chunk`，既有失败取消语义不变。
  - 测试：新增 8 个脚本化 duplex 用例（非空/空 partial、零字节文件、超长 partial、chunk 错误后再次续传成功、空 chunk 不推进、非法 base64、offset 不匹配），保留既有握手测试。

### 33.2 测试

- 集成门禁（`integration/m1-wave-2 @ af9e0dd`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（集成者报告 passed / 0 failed）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：`cargo test -p cobdeck server_backend` 24 passed；`cargo test -p cob-server-core`、`cargo test -p cob-server-client`、`cargo test -p cobdeck-server` 通过。

### 33.3 M1 尚未完成

- 桌面端 `Backend` 枚举、Files/GIT 面板、diff 与远程窗口流程尚未切换到 `ServerFs`；`server_backend` 新方法尚未接入 UI，模块仍为 `#[allow(dead_code)]`；Git 只读结果尚未转换为 app 模型。
- 服务端事件订阅/`unsubscribe` 为连接级共享；重连、断线后重新订阅与 `events.since` 衔接、T7 下载适配接入 T10 续传（`partial` 仅校验长度、目标不含 etag/mtime）、`open_via_ssh` 自动化测试与远程窗口接入、打包内置各目标 server 二进制仍未做。
- 搜索/长 Git 查询仍阻塞连接线程，协议 `Cancel` 仅取消客户端等待；服务端取消与后台任务化仍未做。
- 传输会话仍仅在内存中，服务重启即丢失；`download.finish` 可提前结束部分范围下载；其他高频 topic（如 `files.changed`）的日志配额/合并策略未做。
- gix 兼容测试尚未覆盖 hooks、真实 LFS 过滤进程与所有异常仓库配置；Git 复杂写操作、push 凭据/超时/进度流仍未建模。

## 34. M1 第二十一阶段落地记录（2026-12-20）

范围：并行交付桌面 `Backend::Server` 变体与全量委托、服务端 Git 协议结果到 `cob_git` 模型转换、`ServerFs` Git 写操作封装与搜索超时对齐、服务端搜索/文件名搜索协作式取消；经集成分支 `integration/m1-wave-3`（提交 `d3c37b7`、`86a4f62`、`504c7b1`、`441fcfb`、`081cfbf`）合入 `develop`。

### 34.1 新增与调整

- **桌面端 `apps/desktop/src/backend.rs` / `app.rs` / `diff_pane.rs`（T11，`feat/desktop-backend-server-variant`）**：
  - `Backend` 新增 `Server(ServerFs)` 分支：`is_remote()` 对 `Remote`/`Server` 均为 `true`；`remote()` 仍只返回 SFTP `RemoteFs`（`Server` 返回 `None`，注释说明需要 `SshControl`/remote exec 的调用方应区分）；新增 `server() -> Option<&ServerFs>` 访问器与 `Backend::connect_server(control, root, home, version, server_binary, expected_target)`（复用 `ServerFs::open_via_ssh` + `ClientIdentity::default()`）。
  - 全量委托 `list`、`read_file`、`read_remote_image`（`ServerFs::read_bytes` 的 bytes/etag）、`write_file_encoded`、`stat`、`exists`、`find_names`、`search_content`、`create_file`、`create_dir`、`rename`、`copy`、`delete`；`can_recycle` 返回 `false`、`restore_trash` 返回 `FsError::Unsupported`，与 `Remote` 语义一致。
  - `app.rs` 搜索任务与 `diff_pane.rs` `load` 的 `Backend` 匹配以 `Backend::Remote(_) | Backend::Server(_)` 合并分支，不复制逻辑、不新增文案。
  - 测试：`backend.rs` 共 8 个通过（新增 2 个脚本化 duplex 用例：`is_remote`/`remote`/`server`/`can_recycle`/`restore_trash` 语义，以及 `exists` 与 `read_remote_image` 转发及参数/结果转换）。
- **桌面端 `apps/desktop/src/server_git.rs`（T12，`feat/desktop-server-git-models`）**：
  - 新增纯转换模块（`main.rs` 声明 `mod server_git`）：`status_from_protocol(GitStatusResult) -> GitStatus`（`operation` 映射 `merge`/`rebase`/`cherry-pick`/`revert`，空串与未知值回退 `None`；`root` 转 `PathBuf`；文件全字段、`ignored`、`error`）、`commits_from_protocol(GitLogResult) -> Vec<GitCommit>`、`commit_detail_from_protocol(GitShowResult) -> CommitDetail`（`truncated` 由调用方先行处理）、`branches_from_protocol(GitBranchesResult) -> Vec<GitBranch>`；复用 `cob_git` 既有模型，不新增平行类型。
  - 测试：新增 8 个，覆盖全字段映射、非仓库、各 `operation` 取值与未知值、重命名/非 UTF-8/C-quoted 路径透传、commit/branch 保序与 upstream/ahead/behind、show 多行 message/patch。
- **桌面端 `apps/desktop/src/server_backend.rs`（T13，`feat/desktop-server-adapter-git-writes`）**：
  - 新增 Git 写 RPC 薄封装：`git_stage`/`git_unstage(paths, all)`、`git_discard(paths, staged)`、`git_commit(message, amend, all, sign_off, no_verify, allow_empty)`、`git_push`、`git_branch_create`/`git_branch_switch(name)`、`git_branch_delete(name, force)`，复用既有 request 通道、协议参数类型与 `FsError` 映射，`idempotency_key` 传 `None`。
  - `find_names`/`search_content` 将调用方 `timeout` 写入 `options.timeout_ms`（与 Local/SFTP 后端一致），服务端按该预算执行，客户端超时仍返回空结果并标记 `timed_out`。
  - 测试：模块内共 27 个通过（新增 3 个：stage/unstage/discard、commit/push/分支写操作、写错误映射），保留第一至三切片既有测试。
- **`crates/cob-server-core` / `apps/server`（T14，`feat/server-search-cancel`）**：
  - Core 新增 `Core::call_cancellable(method, params, Option<&Cancellation>)`（`call` 等价于 `None`）：仅 `files.search`/`files.find` 将 token 传入 `cob_search::search_cancellable`/`find_files_cancellable`，预取消或遍历中取消返回 `ErrorCode::Cancelled`（即使 walker 已得到结果也以取消优先）；其他方法行为不变。
  - Server 新增线程安全 `CancelRegistry`（`active: id -> Cancellation`、`early: 提前到达的 id`）：`serve_stdio` 的 stdin 读取线程解码到 `ClientMessage::Cancel { id }` 时立即调用 `cancel(id)` 翻转活动 token 或记录 early，不等待主循环；`Connection::handle_request` 对 `files.search`/`files.find` 先 `register` 再调用 `call_cancellable`，结束后 `finish`；普通请求与 `Cancel` 消息处理后也 `finish` 清理 early，未知/已完成 id 不滞留（`441fcfb` 修正）。
  - 测试：`cob-server-core` 新增预取消、遍历中取消优先于成功结果、`call_cancellable` 仅对搜索生效等用例（集成者报告 62 passed）；`apps/server/src/lib.rs` 新增 `CancelRegistry` 共享/一次性翻转单测（`cobdeck-server` 共 16+3+2 个通过）；`apps/server/tests/stdio.rs` 新增端到端用例（共 17 个）：握手后连续写入 `files.search`/`files.find` 请求与 `Cancel`，断言返回 `cancelled`、连接继续可用且不取消时仍返回命中。

### 34.2 测试

- 集成门禁（`integration/m1-wave-3 @ 081cfbf`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（集成者报告 passed / 0 failed）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：`cargo test -p cobdeck server_git` 8 passed；`cargo test -p cobdeck server_backend` 27 passed；`cargo test -p cob-server-core` 62 passed；`cargo test -p cobdeck-server` 16+3+2+17 passed。

### 34.3 M1 尚未完成

- `Backend::connect_server` 尚未接入 `app.rs` 远程窗口流程（`connect_remote_backend` 仍建 SFTP `RemoteFs`）；`diff_pane.rs` 的 `Server` 分支暂走 `load_remote_*`，`remote()` 为 `None` 时显示既有“缺少 SFTP 后端”错误，服务端 diff 渲染需后续接入 `ServerFs::git_diff`/`git_show`；`server_git.rs` 与 Git 写封装尚未接入 GIT 面板；桌面端 server 模块仍为 `#[allow(dead_code)]`。
- 打包内置各目标平台（Linux musl / macOS）server 二进制与远程窗口安装/升级流程仍未做；服务端事件订阅重连生命周期、T7 下载接入 T10 续传仍未做。
- 服务端取消仅覆盖 `files.search`/`files.find`，长 Git 查询仍同步不可取消；搜索仍在连接线程执行（无后台任务化），返回/取消前阻塞其他请求与心跳；`CancelRegistry` 为每连接实例，取消语义依赖同连接读取线程。
- 传输会话仍仅在内存中；`files.delete` 服务端回收站语义与细分错误码、Git 复杂写操作、push 凭据/超时/进度流、hooks/真实 LFS 进程兼容测试仍未做。

## 35. M1 第二十二阶段落地记录（2026-12-20）

范围：并行交付桌面 diff 面板接入 `Backend::Server`、下载适配接入断点续传与进度观测、GIT 面板接入 Server 后端读写、服务端搜索后台线程执行与异步响应；经集成分支 `integration/m1-wave-4`（提交 `e8fd6b4`、`bd1a00a`、`7bd8b20`、`815cb12`）合入 `develop`。

### 35.1 新增与调整

- **桌面端 `apps/desktop/src/diff_pane.rs`（T15，`feat/desktop-server-diff`）**：
  - 拆分 `Backend::Server(fs)` 分支，新增 `load_server_diff`（`fs.git_diff`：空文本→`Empty`、binary→`Binary`、truncated→`Truncated`，其余复用 `remote_patch_document`/`patch_is_binary`）、`load_server_commit`（`fs.git_show`，截断→`Truncated`，否则经 `server_git::commit_detail_from_protocol` 与 `commit_document`）、`read_server_comparison_file`/`load_server_comparison`（`fs.read_bytes`，`TooLarge` 映射为不可比较，复用 `comparison_read_error`/`FileDiff::compare`/`diff_document`）；`Backend::Remote` 分支保持原逻辑。
  - 测试：新增 4 个脚本化 duplex 用例（diff 文档映射、commit 元数据与截断、comparison 字节与 `TooLarge`/错误映射、Remote 仍要求 SFTP 后端）。
- **桌面端 `apps/desktop/src/server_backend.rs` / `crates/cob-server-client/src/lib.rs`（T16，`feat/desktop-download-resume`）**：
  - Client 新增 `resume_download_with_progress(download_id, partial, progress)`：保持既有长度/分片/越界/eof 校验与错误不关闭会话语义，`progress(transferred, size)` 在部分前缀之外每个推进分片后回调；`resume_download` 委托同一实现，不新增 `cob-fs` 依赖。
  - `ServerFs` 新增 `begin_download(path)`（返回 `DownloadBeginResult`，保留 `download_id`/`workspace_id`/`path`/`size`/`chunk_size`/`etag`/`mtime`）、`resume_download(session, partial, cancel, progress)`（预取消返回 `transfer_cancelled` 且不发请求；先报 `(partial.len(), size)` 再逐分片；成功后带回 begin 的 `etag`/`mtime`；协议/传输/分片校验错误及 `wait_for_request` 取消均不关闭会话以便重试）、`download_cancel(download_id)`；`download_bytes` 行为与既有测试保留。
  - 测试：client 新增 4 个用例（逐分片进度、空 partial 从首片开始、错误后重试保留会话、校验错误不回调进度）；`server_backend` 新增 5 个脚本化用例（进度与元数据保留、预取消不发请求、中途取消保留会话、错误后重试、`download_cancel` 释放会话）。
- **桌面端 `apps/desktop/src/app.rs`（T17，`feat/desktop-server-git-wiring`）**：
  - 新增 `server_git_info(status, log) -> GitInfo`：复用 `server_git::{status_from_protocol, commits_from_protocol}` 与 `GitInfo::from_status`；非仓库清空面板、协议错误保留面板并显示消息、log 失败保留 status 无 commits、保留 status warning。
  - `refresh_remote_git` 检测 `Backend::server()` 走 `refresh_server_git`（`git_status` + `git_log(GIT_LOG_LIMIT)`，保留 generation/workspace/host 守卫）；`stage_all`/`unstage_all`/`toggle_git_files`/`discard_git_now`/`commit_git`/`commit_remote_git` 增加 Server 分支，经 `spawn_server_git_op`/`commit_server_git` 调用 `ServerFs::git_stage`/`git_unstage`/`git_discard`/`git_commit`/`git_push` 并复用通知与刷新流程；新增 `git_discard_paths` 去重合并重命名源；Remote/Local 行为保持不变；未改远程窗口连接与分支 UI。
  - 测试：新增 7 个用例（状态/日志映射、非仓库、status 错误、not-a-repository 错误、log 错误、status warning、discard 路径去重）。
- **`apps/server`（T18，`feat/server-background-search`）**：
  - `files.search`/`files.find` 从连接线程移到独立 worker 线程：`spawn_search` 先 `CancelRegistry::register` 再在 worker 中执行 `Core::call_cancellable`，完成后 `registry.finish(id)` 发送结果；`Connection` 以 `PendingSearch{id, receiver}` 跟踪，`on_message`/`on_tick` 经 `drain_completed_searches` 在主循环写出响应（stdout 仍单写者），`next_tick_in` 存在待处理搜索时限制为 `SEARCH_POLL_INTERVAL`（10ms）；新增 `CancelRegistry::discard_early` 供 `Cancel` 帧清理未知/已完成 id 的 early 记录且不影响在途搜索；`run_blocking` 无 selector，按原顺序等待 pending 完成后继续读取；`main.rs` 更新限制注释。
  - 测试：既有 T14 单测改为异步 drain 后按 id 断言（未弱化）；`apps/server/src/lib.rs` 新增 3 个用例（`Core: Send + Sync`、搜索后台执行期间 health/ping 正常响应、并发搜索按各自 id 写出）；`apps/server/tests/stdio.rs` 新增 1 个端到端用例（长搜索期间 health 先返回、取消返回 `cancelled`、后续搜索仍可用）。

### 35.2 测试

- 集成门禁（`integration/m1-wave-4 @ 815cb12`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（集成者报告 0 failed）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：`cobdeck` 新增 `diff_pane` 4、`server_backend` 5、`app::server_git_tests` 7；`cob-server-client` 新增 4；`cobdeck-server` 新增 3 单测 + 1 stdio e2e。

### 35.3 M1 尚未完成

- `Backend::connect_server` 仍未接入 `app.rs` 远程窗口流程（`connect_remote_backend` 仍建 SFTP `RemoteFs`）；打包内置各目标平台（Linux musl / macOS）server 二进制与远程窗口安装/升级流程仍未做。
- 服务端事件订阅重连生命周期与桌面事件消费者（FILES/GIT 自动刷新）仍未做；T16 的续传与进度 API 尚无桌面传输 UI 调用方；桌面 server 模块整体实例化前仍为未接线状态。
- 长 Git 只读查询仍同步阻塞连接线程且不可取消；`files.delete` 回收站语义、`files.restore_trash` 与细分错误码仍未做。
- 传输会话仍仅在内存中；`download.finish` 范围语义待定；Git 复杂写操作、push 凭据/超时/进度流、hooks/真实 LFS 进程兼容测试仍未做。

## 36. M1 第二十三阶段落地记录（2026-12-20）

范围：并行交付远程窗口接入随包 server 资产选择与 SFTP 回退、服务端 `files.delete` 回收站语义与 `files.restore_trash`、服务端只读 Git 查询后台线程执行与取消响应；经集成分支 `integration/m1-wave-5`（提交 `5afe7e5`、`fb73355`、`e4afdda`；集成时基于 `develop 7519c55` 重放，原集成头 `1800575`）合入 `develop`。

### 36.1 新增与调整

- **桌面端 `apps/desktop/src/remote_server.rs` / `app.rs` / `main.rs` / `scripts/build.ps1`（T19，`feat/desktop-remote-server-cutover`）**：
  - 新增 `remote_server` 模块：资产根为 `<exe>/server`（可用 `COBDECK_SERVER_ASSETS_DIR` 非空覆盖），资产路径 `<root>/<target.rust_target()>/cobdeck-server`；`ServerAssetError` 区分根不可用/缺失/空文件/不可读并报告检查路径；`select_backend(probe, load_asset)` 在 `probe_target` 失败或资产缺失/无效时选 `BackendPlan::Sftp{reason}`（记录日志），探测成功且资产可读时选 `BackendPlan::Server{target, binary}`；`connect_backend(control, root, home)` 用 `SshServerTransport` 探测目标后走 `Backend::connect_remote` 或 `Backend::connect_server(control, root, home, cob_brand::VERSION, &binary, Some(target))`，一旦选中 server 路径则 bootstrap/握手失败直接返回，不静默回退。
  - `app.rs::connect_remote_backend` 改为在进程 runtime 调用 `remote_server::connect_backend`（带入 `remote.home`）；`main.rs` 声明模块；`scripts/build.ps1 -Package` 在存在 `apps/desktop/resources/server` 时复制到发行目录 `server/`。
  - 测试：新增 `remote_server` 9 个用例（资产根覆盖与空覆盖回退、按目标读取与目录隔离、缺失/空/不可读错误路径、探测失败回退 SFTP 且不查资产、资产缺失回退 SFTP、有资产选择 Server）。
- **`crates/cob-server-protocol/src/lib.rs` / `crates/cob-server-core/src/{files.rs,workspace.rs}` / `apps/desktop/src/{server_backend.rs,backend.rs}` / `apps/server/tests/stdio.rs`（T20，`feat/server-delete-trash-restore`）**：
  - 协议：`DeleteFileParams` 新增 `trash: bool`（serde 默认 `false`）；新增 `DeleteFileResult { ok, recycled }`（`ok`/`recycled`/`permanent`/`failed` 构造）；新增 `METHOD_FILES_RESTORE_TRASH = "files.restore_trash"` 与 `RestoreTrashParams { workspace_id, path }`，返回 `OperationResult`。
  - Core：`files::delete` 在 `trash = true` 时调用 `LocalFs::delete_to_trash` 并把 `DeleteOutcome::Recycled` 映射到 `recycled`，回收站不可用则报错且保留原文件（不静默永久删除）；新增 `files::restore_trash` 经 `LocalFs::restore_from_trash`；`workspace.rs` 分发 `files.restore_trash` 并同步 `invalidate_git_status`。
  - 桌面：`ServerFs::delete` 传递 `trash` 并映射 `DeleteFileResult`（`ok = false` 视为错误，`recycled` 映射 `DeleteOutcome`）；新增 `ServerFs::restore_trash`；`Backend::can_recycle()` 对 `Server` 返回 `true`、`Backend::restore_trash` 对 `Server` 委托 `ServerFs`（`Remote`/SFTP 保持 `Unsupported`）；`apps/server/tests/stdio.rs` 仅做 `DeleteFileResult` 编译适配并新增断言。
  - 测试：`cob-server-protocol` 新增默认 `trash = false` 与显式 `true` 反序列化等用例（共 13 个）；`files.rs` 新增回收站删除保留原件/往返恢复/缺失恢复 3 个用例（共 9 个）；`workspace.rs` 新增 `files_delete_and_restore_trash_dispatch_and_validate_params`（共 28 个）；`server_backend` 新增 `restore_trash_requests_operation_and_maps_errors` 并更新 `delete` 测试（共 33 个）；`backend` 将 `server_backend_is_remote_without_sftp_or_trash_restore` 改为 `server_backend_is_remote_and_uses_server_trash` 并新增协议记录断言（共 8 个）。
- **`apps/server/src/lib.rs` / `main.rs`（T21，`feat/server-background-git`）**：
  - `PendingSearch` 泛化为 `PendingJob`/`PendingJobs`（`JobKind` 区分搜索与 Git 查询），沿用搜索的后台线程 + 主循环单写者 stdout 模型；`git.status`/`git.diff`/`git.log`/`git.show`/`git.branches` 经 `spawn_git_query` 在 worker 线程执行 `Core::call`，先检查 `CancelRegistry` 是否已取消（预取消直接回 `ErrorCode::Cancelled` 且不执行查询）；`Cancel { id }` 命中在途 Git 查询时主循环立即写出 `cancelled` 并将任务移出 pending，迟到结果被丢弃不会产生第二个响应，`finish` 清理注册表无泄漏；Git 写操作与其他 RPC 保持同步。
  - 测试：`apps/server/src/lib.rs` 新增 4 个用例（`pending_git_cancel_writes_once_and_ignores_late_results`、`connection_cancels_pending_git_query_while_health_and_ping_are_answered`、`precancelled_git_query_returns_cancelled_without_running`、`git_status_and_log_run_in_background_and_serve_health`），其余搜索用例保留。

### 36.2 测试

- 集成门禁（`integration/m1-wave-5 @ e4afdda`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（集成者报告 66 个测试目标全 ok、0 failed）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：`cobdeck` 新增 `remote_server` 9 个用例；`cob-server-protocol` 13 个、`cob-server-core` `files` 9 个与 `workspace` 28 个、`server_backend` 33 个、`backend` 8 个；`cobdeck-server` 单测 19 个。

### 36.3 M1 尚未完成

- 打包内置 Linux musl x86_64/aarch64 与 macOS x86_64/aarch64 的 `cobdeck-server` 二进制仍是外部阻塞（本机仅有 Windows GNU 目标）；`-Package` 复制 `resources/server` 的路径已接入但真实资产、真实 SSH 主机上的探测/上传权限/端到端连接尚未实测。
- 服务端事件订阅重连生命周期与桌面事件消费者（FILES/GIT 自动刷新）仍未做；`ServerFs::begin_download`/`resume_download`/`download_cancel` 尚无桌面传输 UI 调用方；桌面回收站/恢复 UI（删除确认、撤销、回收站不可用提示与双语 i18n）尚未接入 T20 的后端能力。
- Git 只读查询取消在 Core 中无中断钩子：取消即刻响应并丢弃迟到结果，但 worker 仍运行到查询结束；Git 写操作与其他 RPC 仍同步；`files.search`/Git 查询并发 worker 线程数未设上限。
- 传输会话仍仅在内存中；`download.finish` 范围语义待定；Git 复杂写操作、push 凭据/超时/进度流、hooks/真实 LFS 进程兼容测试仍未做。

## 37. M1 第二十四阶段落地记录（2026-12-20）

范围：并行交付桌面 Server 后端事件订阅自动刷新与回收站删除弹窗修正、服务端回收站与 Git 只读查询取消的 stdio 端到端用例；经集成分支 `integration/m1-wave-6`（提交 `37ea8c3`、`2e68a40`、`fa85328`；基于 `develop c69af4c`）合入 `develop`。

### 37.1 新增与调整

- **桌面端 `apps/desktop/src/server_events.rs`（新增） / `app.rs` / `main.rs`（T26，`feat/desktop-server-events`）**：
  - 新增纯逻辑模块 `server_events`（`main.rs` 声明）：`SERVER_EVENT_TOPICS` 显式订阅 `files.changed`/`git.changed`/`events.lagged`；`ServerEventGuard` 记录 `workspace_id`/`host_generation`/任务代际，`guard_is_current` 校验可见性、主机代际、活动工作区与代际；`ServerEventCursor`（`on_event`/`on_backfill`/`on_backfill_error`）维护 `generation`/`last_seq`，将 `files.changed` 映射为 `ServerEventAction::Files{tree_paths, overflow, git_changed}`、`git.changed` 映射 `Git`、`events.lagged` 映射按 `last_seq` 的 `Backfill`；`events.since` 回放逐条产出动作并推进游标，`reset`/generation 过旧/坏记录退化为 `Reset`（全量刷新），外工作区/重复序号/未知/畸形事件忽略；被丢弃的 lag 通知序号不推进已应用游标，回补失败时按 `dropped_seq` 推进游标。
  - `app.rs` 新增 `start_server_events`/`stop_server_events`/`clear_server_events_state`/`apply_server_event_action`：在 Server 后端就绪/激活时先 `subscribe_events` 成功再发起 `reload_files` + `refresh_git_async`（无列目录到订阅的丢失窗口）；循环以 `tokio::select!` 在停止信号与 `EventSubscription::recv` 间切换，停止/离开/重连时调用 `unsubscribe(Vec::new())`；动作复用 `reload_watched_dirs`（经 `loaded_dirs_for_watch` 计算受影响目录，`overflow` 重载全部已加载目录）与 `refresh_git_async`；`events.lagged` 经 `events_since` 回补或 `ReloadAll`（`reload_files` + `refresh_git_async`）；通道关闭时清理状态以便重连重新订阅；停止/重启覆盖 `switch_host`/`disconnect_host`/`close_all_on_host` 等路径，守卫丢弃迟到结果。
  - 删除确认弹窗：新增 `DeleteDialogMode::from_capabilities(remote, can_recycle)` 与 `offers_trash()`；`confirm_delete_dialog` 改为按能力选择文案与按钮——`can_recycle` 为真走“移到回收站”（Server 后端不再被误判为无回收站远程），否则按 `remote` 区分 SFTP 永久删除与本地回收站不可用提示；永久删除按钮与撤销路径保持原行为。
  - 测试：`server_events.rs` 新增 14 个用例（主题列表、`files.changed` 树路径与 git 标志、overflow 全量重载、无动作推进、`git.changed`、`events.lagged` 回补位置、外工作区/旧 generation 忽略、重复/未知/畸形忽略、回补逐条应用与推进、reset/旧 generation 全量刷新、外工作区回补不推进、坏记录退化 reset、回补失败推进游标、守卫四条件）；`app.rs` 新增 2 个弹窗决策矩阵用例。
- **`apps/server/tests/stdio.rs`（T27，`test/server-stdio-closure`）**：
  - `files_delete_to_trash_and_restore_over_stdio`：真实进程内验证永久删除返回 `ok && !recycled`；`trash: true` 时宿主回收站可用则 `ok && recycled`、原路径消失、`files.restore_trash` 恢复内容且再次恢复返回 `not_found`；回收站不可用则返回 `Unsupported` 且原文件保留；恢复从未回收路径返回 `not_found` 且连接随后 `health` 可用。
  - `long_git_status_cancel_and_followup_over_stdio`：用 60×50 文件并全部改脏 + 未跟踪文件的临时仓库夹具，在同一次写入中按流序发送 `git.status` 请求与其 `Cancel` 帧，断言返回 `cancelled`；未知 id 取消不影响连接；随后正常 `git.status`（含修改/未跟踪条目）与 `git.log` 返回有效结果；流中无迟到第二次响应，`Goodbye` 正常退出。
  - 早期设计决策：不修改 `apps/server/src/lib.rs` 的 `discard_early`；先于 `Request` 帧的 `Cancel` 按未知 id no-op 处理，early 取消记录仅覆盖请求已在前、读取线程先于主循环注册的竞态（lib 层 `precancelled_git_query_returns_cancelled_without_running` 已覆盖），stdio 用例按流序请求后取消验证。

### 37.2 测试

- 集成门禁（`integration/m1-wave-6 @ fa85328`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（集成者报告 66 个测试目标、0 失败）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：`cobdeck` 新增 `server_events` 14 个与弹窗决策 2 个用例；`cobdeck-server` `tests/stdio.rs` 新增 2 个端到端用例，共 20 个。

### 37.3 M1 尚未完成

- 打包内置 Linux musl x86_64/aarch64 与 macOS x86_64/aarch64 的 `cobdeck-server` 二进制仍是外部阻塞（本机仅有 Windows GNU 目标）；真实 SSH 主机上的探测、上传权限、端到端连接与 `-Package` 打包尚未实测。
- 桌面传输/下载续传 UI 调用方（`ServerFs::begin_download`/`resume_download`/`download_cancel`）尚未接入。
- 回收站不可用（`Unsupported`）分支在真实主机未触发，仅单测/静态覆盖；Server 事件自动刷新未在真实窗口 + 真实 SSH 主机实机验证，仅纯逻辑与脚本化/端到端测试覆盖。
- 传输会话仍仅在内存中；`download.finish` 范围语义待定；Git 只读查询取消在 Core 中无中断钩子（worker 仍运行到查询结束）；Git 写操作与其他 RPC 仍同步；Git 复杂写操作、push 凭据/超时/进度流、hooks/真实 LFS 进程兼容测试仍未做。

## 38. M2 第一阶段落地记录（2026-12-20）

范围：M2 第一波（协议契约与帧快照/增量纯模型、投影会话句柄、持久守护进程与 stdio 桥接、服务端本地会话宿主）；经集成分支 `integration/m2-wave-1`（重放后提交 `f9977a9`、`9e576a3`、`f682eaf`、`0f9627f`；基于 `develop a44caf2`）合入 `develop`。

### 38.1 新增与调整

- **`crates/cob-term-core/src/projection.rs`（新增） / `lib.rs`（T22，`feat/server-session-protocol`）**：
  - 新增纯帧投影模型 `FrameData`/`CellData`/`StyleData`（覆盖 `Frame`/`FrameCell`/`Style` 全部字段与缓存标记，`from_frame`/`into_frame` 无损往返）；`FrameDelta`（`CellUpdate` 与可选元数据字段）提供 `diff(before, after)`（列/行变化返回 `None` 要求完整快照）、`has_changes()`、`apply(&self, &mut Frame)`（校验 `from_generation`、索引/维度与字段长度，错误 `FrameDeltaError`，成功后推进 generation）。不解析 ANSI、不创建第二份 `Terminal`。
  - 测试 7 个：真实终端输出全字段往返、增量只报变化单元与字段、元数据/清空时间戳更新、连续真实帧增量 apply 等价、resize 需快照、非法 generation/索引/维度拒绝。
- **`crates/cob-server-protocol/src/session.rs`（新增） / `lib.rs` / `Cargo.toml`（T22）**：
  - 定义 `CAPABILITY_SESSION`/`CAPABILITY_TERMINAL`，`session.create/list/attach/detach/close/input/resize/ack/set_palette` 与 `terminal.snapshot` 方法常量，`terminal.delta`/`session.event` topic；`negotiate_capabilities(server, client)`（空 client 保持全部服务端能力，非空按服务端顺序交集去重，忽略未知）。
  - 会话/事件/输入/调色板 DTO：`SessionInfo`、`SessionCreateParams`/`Result`、`SessionListResult`、`SessionAttachParams`/`SessionAttachMode`/`SessionAttachResult`、`SessionDetachParams`/`SessionCloseParams`/`SessionResizeParams`/`SessionAckParams`、`TerminalDeltaEnvelope`、`TerminalSnapshotParams`/`Result`、`SessionInput`（bytes/pointer/text/paste，含 base64 helper）、`SessionSetPaletteParams`/`TerminalPalette`/`TerminalRgb`、`SessionEventEnvelope`/`SessionEventDto`。
  - 帧 wire DTO：`TerminalFrame`/`TerminalCell`/`TerminalStyle`/`TerminalCursor`/`TerminalModes`/`TerminalHyperlink`/`TerminalTimestamp`、`TerminalFrameDelta`/`TerminalCellUpdate`，与 `cob_term_core::{Frame, FrameDelta}` 无损双向转换（时间戳精确到秒+纳秒）。
  - 测试 9 个：常量名、capability 协商、DTO 往返与默认值、输入 tagged/base64 校验、调色板无损、事件 tag、帧 wire 全字段与时间戳精度、增量 wire 往返并应用、时间戳边界。
- **`crates/cob-session/src/projection.rs`（新增） / `actor.rs` / `lib.rs`（T23，`feat/session-projection-handle`）**：
  - 新增 `spawn_projection(label) -> (SessionHandle, ProjectionPeer)`，复用 `SessionHandle`/`FrameSink`/`SessionEvents`/meta/search/process_activity 槽位，不创建 `Terminal`/PTY/reader/watcher 线程；`ProjectionPeer` 提供 `publish_frame`（latest-wins、相同画面抑制、唤醒）、`publish_meta`、`publish_search`、`emit_event`、`exit`，并暴露 `commands: tokio::sync::mpsc::Receiver<ProjectionCommand>`（容量 256，有界保序，覆盖 Write/WritePointer/WriteText/Paste/Resize/HoldPty/HoldResize/SetCellSize/Scroll/Search/Focus/SetAgent/MarkSeen/SetPalette/SetLineTimestamps/SetFrameInterval/SetVisible/Kill）。
  - 仅 crate 内放宽 `FrameSink::publish`、`Command`、`COMMAND_CAPACITY` 可见性；`SessionHandle` Drop 仍向 peer 发送 Kill。
  - 测试 9 个：Send+Sync、初始 identity/label meta、latest-wins 与相同画面抑制、meta/search/事件注入、命令按序转发、背压不丢命令、带外槽位可用、drop 发送 Kill、peer 断开不 panic。
- **`apps/server/src/transport.rs`（新增） / `main.rs` / `lib.rs` / `Cargo.toml` / `tests/transport.rs`（T24，`feat/server-persistent-transport`）**：
  - 抽出共享连接驱动 `drive_connection`（reader 线程提前取消、单写者输出、心跳/事件/后台任务循环），`--stdio` 改为复用；新增 `--daemon`（独占 `ServerLock`，共享 `Arc<Core>`，本地私有端点：Unix `run/server.sock` 0600 / Windows `\\.\pipe\cobdeck-server-<hash>` 命名管道，每连接独立 `Connection` 与线程）与 `--attach`（stdio↔IPC 字节桥，端点缺失时启动分离 daemon，EOF 半关闭不关闭 daemon）。参数解析/usage 保留并覆盖新模式。
  - 测试：`apps/server/tests/transport.rs` 6 个端到端用例（握手/排空关闭、workspace 跨附着保留与 daemon PID 不变、并发连接共享 Core、第二个 daemon AlreadyRunning、attach 自动拉起并按精确 PID 清理、桥 EOF 后 daemon 存活可重 attach）；`main.rs` 新增 2 个参数/usage 用例。
- **`crates/cob-server-core/src/sessions.rs`（新增） / `workspace.rs` / `lib.rs` / `Cargo.toml`（T25，`feat/server-session-host`）**：
  - 新增 `SessionHost`（`create/list/get/close/len/is_empty`，`SessionHostError::{Spawn,NotFound}`）：复用 `cob_session::spawn_local`，持锁不 spawn，`list` 按 id 升序并保留已退出会话，`close` 移除后显式 `kill()`（外部 Arc 仍存在也终止）；`Core` 增加 `sessions` 字段与 `sessions()` 访问器。
  - 测试 6 个：Send+Sync、创建注册 id/label、短进程退出码保留、未知 id NotFound、外部 Arc 下 close 终止、Core 接入。

### 38.2 测试

- 集成门禁（`integration/m2-wave-1` 重放到 `c69af4c` 后 @ `854b5fa`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（集成者报告 1304 passed / 0 failed / 7 ignored）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 同一组补丁逐提交 patch-id 一致、无冲突重放到 `a44caf2` 后快进合入（`f9977a9`、`9e576a3`、`f682eaf`、`0f9627f`）；重放新增的 `a44caf2` 基线来自已通过 §37 门禁的 M1 第六波与文档提交，文件与 M2 不重叠，未重复运行全量门禁。
- 切片测试：`cob-term-core` 新增 7 个、`cob-server-protocol` 新增 9 个、`cob-session` 新增 9 个、`cobdeck-server` 新增 6 个端到端与 2 个参数用例、`cob-server-core` 新增 6 个。

### 38.3 M2 尚未完成

- `apps/server` 尚未把 `session.*`/`terminal.*` RPC 接到 `SessionHost` 与 `Core`：`session.create/list/attach/detach/close/input/resize/ack/set_palette`、`terminal.snapshot`、`terminal.delta`/`session.event` 推送、按 `seq` 的增量保留窗口/ack 裁剪与 attach 的快照/恢复决策均未接线；`cob-server-client` 尚未提供会话客户端 API 与 attached 事件消费流。
- 桌面端尚未接入投影会话：`terminal_pane.rs` 仍走本地 `spawn_local`/SSH `open_shell`，未使用 `spawn_projection`/ServerSession 适配；远程会话 attach/detach、快照+增量渲染、显式 resize 与固定几何显示变换（普通 pane 变化不改逻辑 grid）、断线恢复验收（编号 token 测试等）未做。
- 桌面关闭/重启/断网不影响远端会话与 Agent、daemon 生命周期的真实主机端到端验证未做；`--daemon`/命名管道仅在本机 Windows 测试，Unix socket 分支未验证；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制仍为外部阻塞。
- T24 已知限制：Windows `--attach` 桥 EOF 后有 100ms 静默排空窗口，可能截断更慢的在途响应；`ERROR_PIPE_BUSY` 被视为端点缺失可能瞬时多拉起一个因 AlreadyRunning 立即退出的 daemon。
- `SessionHost::close`/`kill` 后 `exit_code` 未由 `cob-session` 填充（既有行为），客户端需按 close/`session.event`（Exited）语义处理。

## 39. M2 第二阶段落地记录（2026-12-20）

范围：M2 第二波（服务端会话权威 RPC/推送、客户端会话 API 与 AttachedSession、cob-term-gpui 手动 resize 策略、远程启动切 `--attach`）；经集成分支 `integration/m2-wave-2`（提交 `34c919d`、`26cc5fd`、`5b79698`、`6804442`；基于 `develop 680cae3`）合入 `develop`。

### 39.1 新增与调整

- **`crates/cob-server-protocol/src/session.rs`（T28，`feat/server-session-rpc`）**：新增 `TOPIC_TERMINAL_SNAPSHOT="terminal.snapshot"` 与 `TerminalSnapshotEnvelope { session_id, generation, seq, snapshot }`，并更新模块文档说明维度变化用快照推送而非增量；新增协议测试。
- **`crates/cob-server-core/src/sessions.rs` / `Cargo.toml` / `lib.rs`（T28）**：`SessionHost` 升级为会话权威：`DELTA_RETENTION_LIMIT`/`SESSION_PUSH_QUEUE_LIMIT`（默认 256，支持 `with_delta_retention_limit`/`with_push_queue_limit`）、`SessionPushKind::{Delta,Snapshot,Event}`、`SessionPush`/`SessionPushDrain`/`SessionStream`；监视线程消费帧与 `SessionEvent`，维护 generation/seq、`FrameDelta::diff` 增量、保留窗口与 ack 裁剪；维度变化/新 generation 推送新快照，元数据/生命周期事件映射 `SessionEventDto`；提供 `create_session/list_sessions/session_info/attach/snapshot/try_snapshot/ack/input/resize/set_palette/session_stream/session_stream_with_wake`（保留 T25 的 `create/list/get/close/len/is_empty`），队列满时在 `SessionPushDrain.lagged` 回报并按需重同步；测试保留原 6 个并新增帧序列/generation/resize 快照、resume 与 ack 裁窗、元数据变化、推送流及队列溢出告警等用例。
- **`apps/server/src/lib.rs` / `tests/session.rs`（T28）**：`ServerConfig` 能力加入 `session`/`terminal`，`Hello` 用 `negotiate_capabilities` 协商；`Connection` 维护 `attached_sessions` 与 `SessionStream`，接通 `session.create/list/attach/detach/close/input/resize/ack/set_palette` 与 `terminal.snapshot` RPC，`poll_session_pushes` 写出 `terminal.delta`/`terminal.snapshot`/`session.event`，缺号/队列滞后通过新快照重同步（`resync_session`）；新增 stdio 端到端 `stdio_session_rpcs_and_delta_push` 与 lib 内 RPC、resize 快照生成、跨连接事件、连接断开后会话存活可重 attach、推送缺号重同步、非法参数/不存在会话等用例。
- **`crates/cob-session/src/shell.rs`（T28 附带修复，超出原任务书清单）**：Windows 默认 shell 解析跳过 WindowsApps 下的 App Execution Aliases（reparse point），并在 `SessionConfig.label` 非空时保留配置 label；用于让服务端本地会话在 Windows 能正常 spawn 并保持会话标签。
- **`crates/cob-server-client/src/session.rs`（新增）/ `lib.rs` / `Cargo.toml` / `Cargo.lock`（T29，`feat/client-session-api`）**：新增 `Client` typed 方法（`session_create/list/attach/detach/close/input/resize/ack/set_palette`、`terminal_snapshot`）与 `attach_session`；新增 `AttachedSession`（基于 attach snapshot/resume deltas 重建 mirror `Frame`，校验 session_id、generation、严格递增 seq，按序应用 `FrameDelta`，产出 `SessionUpdate::{Delta{seq}, Event(SessionEventDto)}`，连接关闭时结束接收、事件接收器关闭）；`lib.rs` 新增脚本化测试覆盖 RPC 参数/解码、snapshot/resume 回放、非法 attach 结果、sequence gap、generation 变化、畸形 payload、连接关闭与 Send。**已知缺口**：`AttachedSession` 尚未消费 `TOPIC_TERMINAL_SNAPSHOT` 推送，服务端维度变化或队列溢出重同步会触发 sequence gap 错误，需要后续任务补齐。
- **`crates/cob-term-gpui/src/resize.rs`（新增）/ `lib.rs`（T30，`feat/terminal-projection-resize`）**：新增 `ResizePolicy::{Auto,Manual}` 与纯逻辑 `ResizeState`（`auto_resize`/`explicit_resize`/`set_policy`/`metrics_changed`）；`TerminalView` 增加 `resize_policy`/`set_resize_policy`/`resize_session`，`Auto` 保持既有 pane 跟随行为，`Manual` 下 `apply_bounds` 不再发送 `resize`/`resize_initial`、不改已发送逻辑尺寸、不清空输入行 anchor；`resize_session` 显式发送有序 resize 并清 anchor；新增 5 个纯逻辑测试（Auto/Manual、幂等、metrics 变化、切回 Auto 重同步）。
- **`crates/cob-server-bootstrap/src/lib.rs`（T31，`feat/bootstrap-persistent-attach`）**：`launch_stdio_command` 从 `--stdio` 改为 `--attach`，SSH exec stdio 桥接持久 daemon；更新注释与命令构建测试（断言 `--attach` 且不含 `--stdio`），保留路径 shell_quote。

### 39.2 测试

- 集成门禁（`integration/m2-wave-2 @ 6804442`，基于 `develop 680cae3`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：T28 在 protocol/core/server lib 与 `apps/server/tests/session.rs` 增加会话协议/权威/推送/RPC 端到端用例；T29 新增 9 个 client 脚本化测试；T30 新增 5 个 resize 策略测试；T31 更新命令构建断言。报告未给出精确 passed 计数。
- 清理：集成后按 `cob-worktree-cleanup` 以 `reference=integration/m2-wave-2` 清理 T22/T23/T25/T26/T27/T28/T29/T30/T31 与旧 I6/I7，保留 I8（受保护）、T24（分支未合入）与 reports 目录；保留本地分支；D: 剩余约 227G。
- 流程备注：本波 worker/integrator 的 `.claude` 技能更新尚未提交到基线，导致 T28/T29 未按新约定写 `.done`、自动监控失效；已在本阶段后提交技能更新，下一波 worktree 将继承。

### 39.3 M2 尚未完成

- `AttachedSession` 未处理 `terminal.snapshot` 推送：服务端在维度变化/推送队列丢包时发送快照，客户端当前会报 sequence gap 并要求 re-attach；下一波需补上快照重同步（重置 mirror frame/generation/seq）与测试。
- 桌面端尚未接入 ServerSession 投影：`terminal_pane.rs` 仍走本地 `spawn_local`/SSH `open_shell`，未使用 `AttachedSession`/`spawn_projection`/`ProjectionPeer`；远程 attach/detach、重连快照+resume、ack、输入/调色板命令转发、显式 resize 与固定几何策略、`session.event`（Exited/Clipboard/Bell/Meta）及编号 token 端到端验收未做。
- 桌面关闭/重启/断网不影响远端会话与 Agent 的真实主机端到端验证未做；`--attach`/daemon 已在本机 Windows 测试，Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产为外部阻塞。
- 与任务书清单/API 的已知偏差：T28 额外修改 `crates/cob-session/src/shell.rs`；T29 新增 `cob-server-client/Cargo.toml` 依赖 `cob-term-core`；T30 使用 `ResizePolicy`（而非任务书的 `SessionResizePolicy`）并把 `resize_session` 返回 `bool`（零尺寸忽略而非 clamp），新模块为 `resize.rs`；后续桌面接入需按实际 API 调用。
- 历史 T24 遗留 worktree 保留（branch 未判定合入），待后续确认/清理。

## 40. M2 第三阶段落地记录（2026-12-20）

范围：M2 第三波（`AttachedSession` 消费 `terminal.snapshot` 推送重同步、桌面端服务端会话投影适配模块、真实 daemon/attach 会话生命周期端到端验收测试）；经集成分支 `integration/m2-wave-3`（提交 `f3e3238`、`12ab298`、`9e49e96`；基于 `develop 265420a`）合入 `develop`。

### 40.1 新增与调整

- **`crates/cob-server-client/src/session.rs` / `lib.rs`（T32，`feat/client-snapshot-resync`）**：`AttachedSession::recv` 消费 `TOPIC_TERMINAL_SNAPSHOT`（`TerminalSnapshotEnvelope`），忽略他会话、旧 generation 及同 generation 且 `seq <= 当前` 的陈旧快照；其余快照原子替换 mirror `Frame` 并更新 generation/seq，返回新变体 `SessionUpdate::Snapshot { generation, seq }`，后续 delta 从 `seq + 1` 继续；无快照的新 generation delta、sequence gap 与畸形 payload 仍报协议错误；更新 `AttachedSession`/`SessionUpdate` 文档。新增 5 个测试（跨 generation 快照重同步并继续应用 delta、忽略陈旧快照、同 generation 更高 seq 快照重同步、忽略他会话快照、畸形快照 payload），既有测试保留（该 crate 共 28 个测试通过）。
- **`apps/desktop/src/server_session.rs`（新增） / `main.rs`（T33，`feat/desktop-server-session-adapter`）**：新增桌面端服务端会话投影适配模块，`main.rs` 仅添加 `#[allow(dead_code)] mod server_session;`（尚未接入 UI）。`spawn_server_session(client, session_id, label, resume)` 调用 `spawn_projection` 并在 `crate::runtime::runtime()` 启动驱动，驱动仅持 `Weak<SessionHandle>`，不阻止 handle Drop→`Kill`；attach（快照或 `SessionResume` 续传）后发布初始帧，随后把 `AttachedSession` 的非事件更新（含通配兼容 T32 的 `SessionUpdate::Snapshot`）发布到 `ProjectionPeer`、维护 `resume_state`（frame/generation/seq）并在发布后 `session.ack`；`session.event` 映射 `Exited`（更新 meta status/exit_code 并以 `ServerSessionEnd::Exited{code}` 结束）、`Error`、`Clipboard`、`Bell`、`Meta`（title 与 `report_cwd`）；`ProjectionCommand` 按序 await 映射为 `session.input`（bytes/pointer/text/paste）、`session.resize`（零尺寸忽略）、`session.set_palette`、`Kill`→`session.detach`（远端会话存活）或 close 状态结束；本地 UI 命令忽略并在模块文档列出；`ServerSessionControl` 提供 `wait()`、`resume_state()` 与 `close()`（`session.close` 成功后以 `Closed` 结束）。新增 7 个脚本化 `duplex` 服务端测试（快照 attach 帧/ack/事件、resume 重放、出站命令顺序、drop→detach、close、Exited、attach 失败）。
- **`apps/server/tests/common/mod.rs`（新增） / `transport.rs` / `session_lifecycle.rs`（新增）（T34，`test/server-daemon-session-e2e`）**：将 `transport.rs` 的 daemon/attach 共享测试 helper（daemon 启动、lock PID、端点等待、精确 PID 清理等）原样抽取到 `common/mod.rs`，既有 6 个 transport 测试与断言不变；新增真实 `--daemon`/`--attach` 会话生命周期端到端测试：编号 token A 经 `session.input` 输出并出现在 attach mirror 帧，客户端断开后 daemon PID 不变且会话仍在 `session.list`，新连接 reattach/resume 保留 token A 并继续输出 token B，显式 `session.resize(100, 30)` 触发 `terminal.snapshot` 推送且新快照保留 token B，ack/detach（会话保留、可再 attach 输出 token C）/close（列表移除）语义正确，测试结束仅按精确 child PID 清理（不按进程名杀进程）。

### 40.2 测试

- 集成门禁（`integration/m2-wave-3 @ 9e49e96`，基于 `develop 265420a`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（69 个测试目标全 ok，含新增 5+7+1 个用例）；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：T32 `cargo test -p cob-server-client -- --test-threads=4` 28/0（新增 5）；T33 `cargo test -p cobdeck server_session -- --test-threads=2` 7/0（新增 7）；T34 `cargo test -p cobdeck-server --test transport --test session_lifecycle -- --test-threads=2` 7/0（新增 1）。
- 清理：集成后按 `cob-worktree-cleanup` 以 `reference=integration/m2-wave-3` 清理 T32/T33/T34 与旧 I8-integration（PATCH_EQ/MERGED 且工作区干净），保留 I9（protect）、T24（分支仍有未合入提交）与 reports 目录；保留本地分支；D: 剩余约 235G。

### 40.3 M2 尚未完成

- 桌面端尚未接入 ServerSession 投影：`server_session.rs` 适配层已就绪但未接入 `terminal_pane.rs`/`app.rs`（仍为 `#[allow(dead_code)]`）；Remote 窗口需从 `ServerFs`/远程连接取得共享 `Arc<Client>`（当前 `ServerFs::client` 私有，需提供访问器或由远程窗口持有），实现远程 pane 的会话创建/附着/恢复、`TerminalView` 设 `ResizePolicy::Manual`、显式 resize、detach/close 语义、断线后按 `resume_state()` 用新 Client 重新 `spawn_server_session`；`session.event` 与编号 token 尚未在真实桌面窗口 + 真实主机上验收。
- 桌面关闭/重启/断网不影响远端会话与 Agent 的真实主机端到端验证未做；`--attach`/daemon 已在本机 Windows 测试（含 §40 编号 token 端到端用例），Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产为外部阻塞。
- 历史 T24 遗留 worktree 保留（branch 未判定合入），待后续确认/清理。

## 41. M2 第四阶段落地记录（2026-12-21）

范围：M2 第四波（桌面端远程终端 pane 接入服务端权威投影会话）；经集成分支 `integration/m2-wave-4`（提交 `177debc`，cherry-pick 自 worker `e852327`；基于 `develop 524ef68`）合入 `develop`。

### 41.1 新增与调整

- **`apps/desktop/src/server_backend.rs`（T35，`feat/desktop-server-session-wiring`）**：`ServerFs::client()` 暴露工作区共享的 `Arc<Client>`；抽出 `ServerFs::handshake_client`（`ensure_server` + `open_stdio_stream` + `Client::connect`）供 `open_via_ssh` 与断线重连共用，不复制握手/启动逻辑；新增 1 个测试断言克隆的 `ServerFs` 共享同一协议 Client。
- **`apps/desktop/src/remote_server.rs`（T35）**：新增 `has_server_asset_in`/`server_assets_possible`，远程 pane 在无可用 server 资产时直接走 SFTP shell 而不等待 backend；`ConnectBackendError::{Server,Sftp}` 区分失败计划（server 计划失败不再静默回退新会话）；抽 `probe_plan` 共享探测/资产选择；新增 `connect_server_client(control, home)` 为断线重连建立新握手 Client；新增 1 个资产探测测试。
- **`apps/desktop/src/server_session.rs`（T35）**：新增运行时 `ServerSessionRegistry`/`ServerSessionScope`/`ServerSessionKey`/`ServerSessionRecord`，按 workspace+pane 保存 session_id/label/resume（不写 layouts）；`ServerSessionControl::mark_closing` 并在 `close()` RPC 前标记 closing、失败回滚，避免并发 drop 误走 detach；测试 harness 抽为 `#[cfg(test)] pub(crate) mod test_support` 并支持 `session.create` 与 `disconnect`，既有 7 个测试断言不变。
- **`apps/desktop/src/terminal_pane.rs`（T35）**：`Transport` 新增 `PendingRemote`/`Server`，`new_remote_pending` 在 backend 解析前保持占位，`new_server`/`attach_server_backend` 以共享 Client `session.create` + `spawn_server_session` 启动投影会话，`attach_sftp_backend` 保留 `open_shell` 回退；服务端会话视图设 `ResizePolicy::Manual`，`resize_server_session` 经 `TerminalView::resize_session` 显式发 `session.resize`（幂等、零尺寸忽略），普通关闭/drop 只 `session.detach`，`close_server_session` 显式 `session.close`；处理 `ServerSessionEnd::{Exited{code},Detached,Closed,Disconnected}` 与 `session.event`（Meta/Clipboard/Bell/Error），断线后保留 resume_state 并经新 Client resume attach；新增 5 个 GPUI 测试（Manual 几何/有序输入/事件、kill detach、显式 close、disconnect 新 Client resume、pending 回退 SFTP），既有远程测试保留。
- **`apps/desktop/src/app.rs` / `main.rs`（T35）**：新增 `RemotePaneContext`/`RemotePaneBackend` 统一远程 pane 传输决策；`connect_remote_backend` 解析为 Server 后把共享 Client 分发给 pending pane、解析为 SFTP 后沿用旧 shell；backend 失败展示错误并允许 `PaneEvent::BackendRetryRequested` 重试；`HostState`/`DeckApp` 持 `ServerSessionRegistry` 并在主机切换/重连前 `capture_server_session_states`；`close_session_pane` 让侧栏“关闭会话”对服务端 pane 显式 `session.close`；新建 tab/split/deferred restore/layout restore 均改走 `RemotePaneContext`；`main.rs` 移除 `server_session` 的 `#[allow(dead_code)]`。

### 41.2 测试

- 集成门禁（`integration/m2-wave-4 @ 177debc`，基于 `develop 524ef68`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：T35 报告 `cargo test -p cobdeck server_session -- --test-threads=2` 8/0（过滤命中 `server_session` 模块 7 个既有测试 + `terminal_pane` 中 1 个以 `server_session` 命名的新测试）、`cargo test -p cobdeck terminal_pane -- --test-threads=2` 11/0（新增 5）、`cargo test -p cobdeck server_backend -- --test-threads=2` 37/0（新增 1）、`cargo test -p cobdeck -- --test-threads=2` 372/0；`remote_server` 新增 1 个测试随全包用例运行。
- 清理：集成后按 `cob-worktree-cleanup` 以 `reference=integration/m2-wave-4` 清理 T35-desktop-server-session-wiring（补丁等价）与 I9-integration（已并入），保留 T24-server-daemon（分支仍有未合入提交）、I10-integration（受保护）与 reports 目录；保留本地分支。

### 41.3 M2 尚未完成

- 真实桌面窗口 + 真实 SSH 主机的端到端验收未做：桌面关闭/重启/断网不影响远端会话与 Agent 的编号 token 实测仍需真实 SSH 主机与交互式桌面（本机仅用脚本化 Client/TestSshServer GPUI 测试与 `apps/server` 真实 daemon/attach 测试覆盖）。
- `resize_server_session` 以窄范围 `#[cfg_attr(not(test), allow(dead_code))]` 保留为显式 resize API，未新增桌面 UI 控件；侧栏“关闭会话”对服务端 pane 直接 `session.close` 并移除 pane，跳过运行中终端确认；普通关闭写入 registry 的 resume 记录尚无重附着/回收策略。
- session_id/resume 状态仅存于进程内 `ServerSessionRegistry`，未持久化到 `layouts.json`：跨桌面进程重启重新附着既有远端会话未实现（重启后新 pane 新建会话，旧会话仍在 daemon 存活）。
- 外部阻塞/未验证：Windows `--daemon`/`--attach` 已本机测试，Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供；daemon 重启恢复/长期会话持久化不在当前范围。

## 42. M2 第五阶段落地记录（2026-12-22）

范围：M2 第五波（桌面重启重附着：持久化远端服务端会话身份并在重启恢复时以 Snapshot 模式重新 attach、陈旧记录回退与 registry 清理）；经集成分支 `integration/m2-wave-5`（提交 `20fdad7`，cherry-pick 自 worker `fa7c8d7`；基于 `develop 5f83da5`）合入 `develop`。

### 42.1 新增与调整

- **`apps/desktop/src/layout_store.rs` / `legacy_migration.rs`（T36，`feat/desktop-session-reattach`）**：新增 `ServerSessionIdentity { session_id, label }`；`PaneRecord` 增加可选 `server_session` 字段（`serde(default, skip_serializing_if = "Option::is_none")`，保持 `LAYOUT_SCHEMA_VERSION = 1`，旧布局缺字段加载为 `None`），构造器默认 `None`；新增 `with_server_session`/`set_server_session`/`clear_server_session`/`server_session()`。只持久化会话身份，不写入 Frame/generation/seq。`legacy_migration.rs` 的 `PaneRecord` 字面量补 `server_session: None`（追加授权，仅此一行）。新增 2 个测试：身份往返且不含 frame/generation、旧 JSON 无字段加载为 None。
- **`apps/desktop/src/server_session.rs`（T36）**：新增 `ServerSessionRecord::from_identity`（`resume: None`，快照模式）；`ServerSessionRegistry::put_if_absent`/`remove_workspace`、`ServerSessionScope::seed`（不覆盖已有较新运行时记录）；`ControlShared.attach_not_found` 记录初始 `session.attach` 的 `ErrorCode::NotFound` 失败并在 `ServerSessionControl::attach_not_found()` 暴露；测试 harness 抽出 `start_server_scripted` 并新增 `start_server_with_attach_script`，既有 NotFound 测试补充 `attach_not_found` 断言。
- **`apps/desktop/src/terminal_pane.rs`（T36）**：新增 `PaneEvent::ServerSessionChanged` 与 `TerminalPane::server_session_identity()`；`clear_server_session_record` 在确实存在记录时清 registry 并发出事件；`Exited`/`Closed`/`close_server_session` 清除身份，普通 `Disconnected` 保留身份与运行时 resume；初始 attach 返回 NotFound 且存在身份时清除记录并仅自动新建一次替代会话（`server_not_found_fallback_used` 防循环），其它错误保留原状；创建/替换身份成功时发出 `ServerSessionChanged`。新增 3 个 GPUI 测试（恢复身份以 Snapshot attach 且不调用 `session.create`、陈旧 NotFound 仅重建一次、Exited 清除持久化身份），并强化既有 close 测试断言。
- **`apps/desktop/src/app.rs`（T36）**：`persist_layouts` 把 live 远端 terminal pane 的会话身份写入 `PaneRecord`；`kill_all_sessions` 在 detach/kill 前先 `persist_layouts`，使正常关闭窗口保留可重附着身份；`restore_space_layout`/`master_record_restore` 用 `PaneRecord.server_session` 以 workspace+pane 为键 `seed` registry（`put_if_absent`）；订阅 `PaneEvent::ServerSessionChanged` 延迟持久化布局；`close_tabs_now`/`close_pane_now`/`split_pane` 失败回滚/工作区移除时清理 registry 记录（含 `remove_workspace`）。

### 42.2 测试

- 低配 Linux 环境无法编译/测试（2 vCPU/1.8GB，libghostty-vt 仅 vendored x86_64-windows-gnu 静态库，无 pwsh），本波按用户约定未运行 cargo 编译/测试：`cargo test --workspace`、`scripts/check-layers.ps1`、release/package 均未运行，需在 Windows 侧构建验证。
- 已做静态检查：T36 改动文件 `cargo fmt` 检查通过；`cargo fmt --all -- --check` 仅剩未触碰的基线 `apps/desktop/src/pane_dock.rs` 既有格式差异；`git diff --check` 通过；集成者审查确认复用既有 registry/scope/record 与 attach 流程、无重复实现、无持久化帧状态、断言仅增强未弱化、文件均在白名单内。
- 切片测试：新增 5 个测试（`layout_store.rs` 2 个、`terminal_pane.rs` 3 个）与既有测试断言强化，尚未在 Windows 运行。
- 清理：本波未执行 `cob-worktree-cleanup`，保留 `T36-desktop-session-reattach` 与 `I11-integration` worktree，待 Windows 构建验证后（可能返工）再清理。

### 42.3 M2 尚未完成

- Windows 构建与测试验证：本波改动与新增测试尚未编译运行，需在 Windows 执行 `cargo fmt --all -- --check`（并处理基线 `pane_dock.rs` 格式差异）、`cargo test --workspace`、`scripts/check-layers.ps1`。
- 真实桌面窗口 + 真实 SSH 主机的端到端验收未做：桌面关闭/重启/断网不影响远端会话与 Agent 的编号 token 实测仍需真实 SSH 主机与交互式桌面（本机仅用脚本化 Client/TestSshServer GPUI 测试与 `apps/server` 真实 daemon/attach 测试覆盖）。
- `resize_server_session` 仍以窄范围 API 保留，未新增桌面 UI 控件；侧栏“关闭会话”对服务端 pane 直接 `session.close` 并移除 pane，跳过运行中终端确认。普通关闭/删除 pane 只 detach，远端会话在 daemon 继续存活，孤儿会话的查询/回收策略待定。
- 外部阻塞/未验证：Windows `--daemon`/`--attach` 已在本机历史 Windows 阶段测试，Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供；daemon 重启恢复/长期会话持久化不在当前范围。

## 43. M2 第六阶段落地记录（2026-12-22）

范围：M2 第六波（第五波 Windows 构建/测试验证与最小修复；本地控制面纯协议 crate `cob-control-protocol` 首切片）；经集成分支 `integration/m2-wave-6`（提交 `ae7e1e3`、`291b51b`；基于 `develop be9c988`）合入 `develop`。

### 43.1 新增与调整

- **`apps/desktop/src/terminal_pane.rs` / `pane_dock.rs`（T37，`fix/desktop-session-reattach-verify`）**：修正第五波陈旧会话 NotFound 回退分支引用不存在的字段，改用既有 `server_not_found_fallback_used`（第五波在低配 Linux 未编译，此为唯一编译错误）；`pane_dock.rs` 仅对基线既有标题按钮测试块做 rustfmt 格式整理，断言与行为不变。第五波新增 5 个测试在 Windows 下全部通过（`cobdeck` 386/0）。
- **`crates/cob-control-protocol/`（新增，T38，`feat/control-protocol`）**：新增纯协议 crate（仅依赖 `serde`/`serde_json`，无 GPUI/Tokio/业务 crate 依赖），定义本地控制面 NDJSON 契约：请求/响应/事件信封（`type` 标签，请求含 id）、11 个控制命令（whoami/list/split/new-tab/rename-pane/rename-tab/send/capture/wait/kill/focus）的参数与结果 DTO、snake_case `AgentStatus` 纯枚举、稳定错误码（invalid_request/not_found/permission_denied/unsupported/timeout/internal），并在模块文档固化待办 7 的权限边界与不暴露项（返回 `unsupported`）；提供纯 std `BufRead`/`Write` 的 NDJSON 编解码（单行编码、空行跳过策略、`MAX_LINE_LEN` 超长行拒绝并排空、io/EOF/非法 JSON/类型不匹配错误区分）。根 `Cargo.toml` 增加 member，`Cargo.lock` 新增包并同步既有 5 个 workspace 包版本条目 0.2.4→0.2.5。

### 43.2 测试

- 集成门禁（`integration/m2-wave-6 @ 291b51b`，基于 `develop be9c988`）：`cargo fmt --all -- --check` 通过；`pwsh -File scripts/test.ps1`（`cargo test --workspace` + 层检查）通过（71 个测试二进制全部 ok、0 失败）；`scripts/check-layers.ps1` 单独复跑通过；release/package 未跑（本波不涉及发布）。
- 切片测试：T37 `cargo test -p cobdeck -- --test-threads=2` 386/0（含第五波新增 5 个测试，无新增）；T38 `cargo test -p cob-control-protocol -- --test-threads=4` 22/0（新增 22 个确定性用例）。
- 清理：集成后按 `cob-worktree-cleanup` 以 `reference=integration/m2-wave-6` 清理 T37-verify-wave5、T38-control-protocol（补丁等价、工作区干净）；保留 T24-server-daemon（分支未合入）、I10-integration（历史遗留集成 worktree）与 reports 目录；保留本地分支；D 盘剩余约 206G。

### 43.3 M2 尚未完成

- M2 代码切片已齐，但 §7 验收项“桌面关闭/重启/断网不影响远端会话与 Agent”的真实桌面窗口 + 真实 SSH 主机端到端验收仍未做（外部阻塞，需要真实 SSH 主机与交互式桌面；本机以脚本化 Client/TestSshServer GPUI 测试与真实 daemon/attach 编号 token 测试覆盖）。
- 待产品确认：桌面显式 resize 的 UI 入口（`resize_server_session` 目前仅窄范围 API）；侧栏“关闭会话”对服务端 pane 直接 `session.close` 的语义；普通关闭/删除 pane 仅 detach 留下的孤儿远端会话查询/回收策略。
- 外部阻塞/未验证：Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供。
- `cob-control-protocol` 仅为协议契约（待办 7 首切片），尚未接入桌面本地控制面、`cobdeck ctl` CLI、MCP server 或 tmux shim。

## 44. M2 第七阶段落地记录（2026-12-22）

范围：按产品确认收口 M2 会话生命周期：显式关闭语义、工作区关闭/空闲回收、服务端空闲兜底回收（不新增桌面显式 resize UI）。

### 44.1 产品确认与行为约定

- **显式 resize**：选择 A，保持现状，不新增桌面 UI 入口；`resize_server_session` 继续作为窄范围 API/测试保留，服务端 pane 保持 `ResizePolicy::Manual`（权威网格不随窗格变化）。
- **侧栏“关闭会话”**：对会话行弹出二次确认对话框（`关闭会话` / `结束会话`）；确认后显式结束会话（服务端 pane 发送 `session.close`，本地/SSH pane 直接关闭），不再跳过确认。
- **删除/关闭 pane 与关闭 tab**：视为用户显式结束会话，服务端 pane 在 `close_pane_now`/`close_tabs_now` 中先 `close_server_session`（`session.close`）再 `kill`，不是 detach；延迟/待恢复远端 pane 记录中的会话身份也通过新 Client 异步 `session.close`。
- **关闭工作区**：侧栏工作区右键菜单新增 `关闭工作区` / `打开工作区`（`cob-workspace` 的 `Workspace` 新增持久化 `closed` 与 `last_opened_at` 字段，向后兼容）；关闭时持久化布局身份、`kill` 各 pane（服务端会话只 `session.detach`）并保留 registry resume 记录与布局，当前工作区关闭后自动切到下一个打开的工作区；至少保留一个打开的工作区，有未保存编辑时拒绝关闭。`删除工作区…` 仍永久移除布局与工作区，并显式 `session.close` 其会话（含延迟记录）；多主机窗口的 `close_all_on_host` 同样显式结束会话。窗口关闭/意外崩溃仅 detach；窗口关闭前与窗口获得焦点/切换主机/重连前刷新当前工作区的 `last_opened_at`，使活跃工作区不会因长时间未点击而被误回收。
- **空闲回收**：默认 7 天，设置页“连接”新增“工作区会话保留”下拉（1/3/7/14/30 天，`prefs.json` `workspace_session_idle_days`）；工作区超过阈值未打开时在下次打开/激活时回收其远端会话：清除 `layouts.json` 中对应 `server_session` 身份、移除 registry 记录、结束仍存活的后台 pane（若仍驻留内存）、通过布局/运行期记录的会话身份异步 `session.close` 旧会话，只恢复布局；被回收工作区的终端 pane 以新会话重新附着/创建，并弹出通知说明已回收数量与天数。

### 44.2 服务端兜底（双保险）

- **`cob-server-protocol::session::SessionInfo`**：新增可选/默认字段 `created_at`、`attached`、`last_active_at`、`detached_since`（旧客户端/旧服务端缺字段按默认值兼容，未提升 `PROTOCOL_VERSION`）。
- **`cob-server-core::SessionHost`**：记录每会话 attach 引用计数、创建/最近活动/脱离时间（`mark_attached`/`mark_detached`/`touch`，input/resize/ack 刷新活动时间）；新增 `reap_idle_detached(now, ttl)` 关闭并终止空闲超过 TTL 的 detached 会话（含孤儿会话），`ttl=0` 禁用。
- **`apps/server`**：`ServerConfig` 新增 `session_idle_ttl_secs`（默认 7 天，`--session-idle-ttl-seconds N` CLI 也可设为 0 禁用）；`Connection` 在 attach/detach/连接 Drop 时同步 `SessionHost` 附件计数，daemon 启动独立 `session-reaper` 线程按 `min(60s, ttl/4)` 周期回收；`--attach` 转发 TTL 参数给新启动的 daemon。
- **bootstrap/桌面**：`cob-server-bootstrap` 新增 `launch_stdio_command_with_ttl`/`open_stdio_stream_with_ttl`；桌面 `ServerFs::handshake_client` 把当前 `prefs::workspace_session_ttl_secs()` 传给远端 `--attach`，使服务端兜底 TTL 与设置一致（已有 daemon 以启动时的 TTL 为准）。

### 44.3 测试与验证

- `cargo fmt --all -- --check` 通过；`pwsh -File scripts/test.ps1`（`cargo test --workspace` + `scripts/check-layers.ps1`）通过。
- 新增/强化用例：`cob-server-core` 附件状态与空闲回收（`attachment_state_and_idle_reaper_track_detached_sessions`）；`apps/server` 连接存活/脱离后 `session.list` 的 `attached`/`detached_since`（扩展 `session_outlives_its_connection_and_can_be_attached_again`）；`cob-workspace` 关闭状态与 `last_opened_at` 往返及 `touch_opened` 保持关闭状态；既有 `cobdeck` `terminal_pane` 的 detach/close/Manual resize/恢复测试全部通过（386/0）。

### 44.4 尚未完成/限制

- 空闲回收在“打开/激活工作区”时惰性执行；仍驻留内存的后台工作区若超过阈值但一直未被打开，在下次激活时回收（服务端 TTL 只回收 detached 会话，不回收仍保持 attach 的后台工作区）。
- 回收工作区的终端 pane 仍遵循既有远程布局恢复的延迟占位策略：通知立即弹出，点击对应终端 pane 时才以新会话创建（不重新 attach 旧会话）。
- 真实桌面窗口 + 真实 SSH 主机的端到端验收（关闭/重启/断网/一周空闲回收）仍待交互式主机环境；`last_opened_at` 语义为最后一次激活/窗口焦点/关闭时间，时钟基于本机系统时间。

## 45. M3 第一阶段落地记录（2026-12-22）

范围：M3 第一波（服务端 Agent 权威状态协议/`AgentHost` 与结构化的 OSC 7501 rev 0.4 状态模型）；经集成分支 `integration/m3-wave-1`（提交 `fe2761e`、`010399f`、集成修正 `64402a7`，并与同期 `develop 46dcdf6` 合并为 `71b5bcd`；基于 `develop f60e1c1`）合入 `develop`。

### 45.1 新增与调整

- **`crates/cob-server-protocol/src/agent.rs` / `lib.rs`（T39，`feat/server-agents`，合入 `fe2761e`）**：新增 Agent 协议常量与 DTO：`CAPABILITY_AGENT = "agent"`、`agent.list`/`agent.snapshot`/`agent.respond`、`TOPIC_AGENT_CHANGED = "agent.changed"`；`AgentStatusDto`（starting/unknown/working/thinking/waiting/blocked/idle/exited/error）、`AgentIdentity`、`PendingInteraction { id, kind, prompt, created_seq }`、`AgentSnapshot`（session_id/seq/status/agent/title/task/cwd/exit_code/running/pending）、`AgentChangedEnvelope` 等；`agent.respond` 复用既有 `SessionInput` 编码。新增 4 个协议测试。
- **`crates/cob-server-core/src/agents.rs`（新增，T39）**：`AgentHost` 按 `SessionId` 维护权威快照、待处理交互队列、单调 seq 与有界 `AgentStream` 推送；复用 `SessionHost`/`SessionHandle::meta()` 与 `cob-agent::SessionStatus`，未知/无 Agent 会话保持 `agent = None` 的终端投影；待处理交互提供 `report_pending`/`clear_pending`/`resolve_pending` 公共 API（结构化解析接线留后续波次）；`with_state_dir` 以 `cob-persist::write_atomic` 原子写入 `state/agents/<session_id>.json` 并在会话关闭时删除，不把旧文件复活为 live 会话。`sessions.rs` 最小钩子注册/移除会话并转发元数据变化，`input` 与 `respond_agent` 共用有序写入 helper、`touch()` 刷新活动时间；`Core` 增加 `agents()`/`with_agents_dir`，`workspace.rs` 接线 `agent.respond`。新增 11 个测试。
- **`apps/server/src/lib.rs` / `main.rs`（T39）**：`ServerConfig` 声明 `agent` capability；`Connection` 处理 `agent.list`/`agent.snapshot`/`agent.respond`，首次 agent RPC 后建立 `AgentStream` 并在 `poll_events` 以单项写入者写出 `agent.changed`（分帧/seq/connection wake）；`build_core` 传入 `layout.agents_dir()`（覆盖 `--stdio`/`--daemon`）。新增 4 个连接层测试。
- **`crates/cob-agent/src/program_status.rs`（新增）/`status.rs` / `lib.rs` / `Cargo.toml`（T40，`feat/agent-program-status`，合入 `010399f`）**：实现 OSC 7501 Program Status Protocol rev 0.4 解析与 `Records`（`Report`/`Clear`/`Query`、`ProgramState`/`Kind`/`Record`、4096 字节与 key/app/id/层数/段长/title/msg/256 记录上限、严格 base64/UTF-8/控制字符/state/kind/progress 校验、按 id 分层与级联 clear、prompt 保留 done/error、seen、reset、淘汰、`REPLY` 常量）；`status.rs` 规范解析优先并保留旧 JSON 方言及 8 秒 TTL，`StatusTracker` 按“已归属 Agent 的 live 规范记录 > 可见 blocker 覆盖非 blocked > 清单 > 启发式”判定，未归属 Agent 仅记录不产生徽标/状态/latch，`done` 对齐 `finished_unread`，OSC 9;4 root 兜底并在规范报告后停用、`ESC c` 后恢复，诊断区分 `ProgramStatus` 并去抖；`SessionMeta` 暴露 `program_status`/`pending_interactions` 纯快照；`lib.rs` 导出新类型。
- **`crates/cob-session/src/actor.rs`（T40）**：`feed` 后经既有有序写路径写回 OSC 7501 `?` 查询应答（先于后续 parser 如 DA1 应答），保持单写者不丢字节/不重排；`cob-agent` 的 `Cargo.toml` 增加 `base64 = "0.22"`（`Cargo.lock` 既有版本）。新增 `cob-agent` 24 个测试与 `cob-session` 2 个测试（共 146/0、78/0）。
- **集成修正**：`crates/cob-server-core/src/agents.rs` 测试夹具补全 T40 新增的 `SessionMeta` 字段（`64402a7`）；随后合并同期 `develop 46dcdf6`（含 `5e5db2f` 会话显式关闭/空闲回收与 `4a77f70` Claude ask 对话框检测），在 `apps/server/src/main.rs` 与 `crates/cob-server-core/src/sessions.rs` 保留双方语义（`71b5bcd`）。

### 45.2 测试

- 集成门禁（`integration/m3-wave-1 @ 71b5bcd`，基于 `develop 46dcdf6`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过；`scripts/check-layers.ps1` 通过；release/package 未跑。
- 切片测试：T39 `cargo test -p cob-server-protocol` 26/0（新增 4）、`cob-server-core` 89/0（新增 11）、`cobdeck-server` 69/0（lib 34，新增 4）；T40 `cargo test -p cob-agent -- --test-threads=4` 146/0（新增 24）、`cob-session` 78/0（新增 2）；fmt/layers 各自通过。
- 清理：集成后按 `cob-worktree-cleanup` 以 `reference=integration/m3-wave-1` 清理 T39-server-agents、T40-agent-program-status（补丁等价、工作区干净、无活跃构建）；保留 I13-integration、T24-server-daemon（未合入）、I10/I12-integration（历史集成）与 reports；保留本地分支，未用 `--force`。

### 45.3 M3 尚未完成

- **结构化记录接线**：T40 的 `program_status`/`pending_interactions` 规范记录尚未接入 T39 `AgentHost`（当前待处理交互仅经 `AgentHost` 公共 API 上报/清除/解析；`agent.changed` 快照尚未反映规范记录），需后续波次在 server 侧按 session 同步并接入 `agent.respond`。
- **桌面/客户端接线**：`cob-server-client` 尚无 typed `agent.*` API/订阅消费，桌面端远程 pane 仍只消费 `session.*` 终端投影与本地 `SessionMeta`，未消费服务端 Agent 快照/`agent.changed`，重连后的 Agent 快照与待处理队列恢复尚未在客户端/桌面落地。
- **测试深度**：`agent.respond` 服务端测试以空文本断言解析/推送，未直接断言实际 PTY 写入字节（写路径与 `session.input` 共用 helper）；真实 Agent 上报（Claude Code/Codex/OpenCode）与未知 Agent 终端投影回归需在真实环境验证。
- **P2/产品项**：OSC 7501 P2（有 live 规范报告时降低屏幕采样、Explain/UI 多记录展示）未做；`done`/`finished_unread` 与 UI 粒度的产品确认仍开放；真实桌面窗口 + 真实 SSH 主机端到端验收（外部阻塞）未做。
- 外部阻塞：Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供；不承诺 server/整机重启恢复运行中 Agent（§8 非目标）。

## 46. M3 第二阶段落地记录（2026-12-23）

范围：M3 第二波（服务端 `AgentHost` 接入 T40 规范待处理交互与 `agent.respond` 实际 PTY 写入断言；`cob-server-client` typed `agent.*` API 与 `agent.changed` 订阅消费）；经集成分支 `integration/m3-wave-2`（提交 `e55fdbc`、`f251155`、集成修正 `5478016`；重放后基于 `develop fd1d38b`，原始基线 `4847419`）合入 `develop`。

### 46.1 新增与调整

- **`crates/cob-server-core/src/agents.rs`（T41，`feat/server-agent-canonical`，合入 `e55fdbc`）**：`AgentHost` 新增内部 `AgentSessionState`（快照 + `PendingSource::{Canonical,Manual}` 来源 + `suppressed` 抑制表）；在 `register_session`/`sync_session` 将 `SessionMeta::pending_interactions` 对账进 `AgentSnapshot.pending`：映射 `id`（含 root 空 id）、`kind`（`Kind::label()`，缺省回退 `"blocked"`）、`prompt`（`msg` → `title` → 空串）；保留既有规范条目的队列位置与 `created_seq`、原地更新 kind/prompt、追加新条目、撤回消失条目；单次 sync 新发现条目共享本次递增后的 `seq` 为 `created_seq`；可观察变化只递增一次 `seq`、持久化一次并发布一次完整快照，无变化不 bump/持久化/推送。规范来源与手动 `report_pending` 来源隔离（手动占有的 id 不被 meta 更新/撤回，同 id 不重复）；`resolve_pending`/`clear_pending` 规范条目后按 `(id, kind, prompt)` 抑制未变化 meta 的复活，直到该条目从 meta 消失或内容变化。`report_pending`/`clear_pending`/`resolve_pending` 公共 API 与既有 seq 语义、`state/agents` 持久化（含 pending）保留。新增 6 个 `agents.rs` 测试（规范映射与 root id、幂等与单次 bump、手动/规范隔离、抑制不复活、agent None 撤回、持久化含 pending）。
- **`crates/cob-server-core/src/sessions.rs`（T41，合入 `e55fdbc`）**：新增 `respond_agent_writes_reply_to_pty_and_rejects_unknown_ids` 端到端测试：用真实本地回显 shell（Windows `cmd.exe` / 非 Windows `/bin/sh`）注入规范 pending 后，`respond_agent` 经既有有序写入路径发送唯一 token，并等待终端帧可见文本回显该 token（证明实际 PTY 写入字节）；未知 id、已解析 id、经显式 `sync_session` 撤回的规范 id 均返回 `NotFound` 且不推进 `last_input_ms`、不写字节。
- **`crates/cob-server-client/src/agent.rs` / `lib.rs`（T42，`feat/client-agents`，合入 `f251155`）**：新增 `Client::agent_list`/`agent_snapshot`/`agent_respond` typed 封装（复用 `request`/`request_typed`/`decode_result` 与协议错误透传）及 `AgentWatch`/`Client::watch_agent`：先注册 `event_receiver` 再请求完整 `agent.snapshot` 基线（含 pending），避免紧随响应的推送丢失；`recv()` 只消费本 session 的 `agent.changed`，忽略其它 topic/会话与 `seq <= current` 的陈旧/重复推送，接受跳号完整快照（服务端 lag 补发语义），校验 `envelope.session_id`/`snapshot.session_id`/`snapshot.seq` 一致性，畸形 payload 返回 `ClientError::Malformed`（消息含 `agent.changed`），连接关闭返回 `ClientError::Closed`；重连重新 `watch_agent` 以完整基线快照（含 pending）恢复。新增 9 个客户端测试（RPC wire/typed 解码与错误透传、基线与紧随推送不丢失、过滤/陈旧 seq、跳号快照、畸形/不一致 envelope、关闭、重连 pending、`AgentWatch: Send`）。
- **集成修正（`5478016`）**：将 T42 `agent.rs` 与既有 `session.rs` 重复的 `decode_payload`/`protocol_violation` 提取到 `crates/cob-server-client/src/lib.rs` 为 `pub(crate)` 共享 helper，两处复用；无行为变化。
- **范围说明**：本波未改 `cob-server-protocol`（`AgentSnapshot` 暂无独立 `program_status` 多记录字段，状态与 pending 经既有字段反映）、未改 `cob-agent`/`cob-session`/桌面端；`apps/server/src/lib.rs` 未改（核心层已用真实 `SessionHost`/`AgentHost` 覆盖）。

### 46.2 测试

- 集成门禁（`integration/m3-wave-2`，重放前 `6e03f8a` 在 `develop 4847419` 上执行，重放仅把基线加到你提交的技能 commit `fd1d38b`、Rust 源码无差异，最终合入 `develop` 的集成分支为 `5478016`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（门禁复用主仓库 `target/` 依赖缓存）；`scripts/check-layers.ps1` 通过（环境无 `pwsh`，改用 `powershell.exe -File` 执行）；release/package 未跑。
- 切片测试：T41 `cargo test -p cob-server-core -- --test-threads=4` 97/0（新增 7）、`cobdeck-server` 69/0；T42 `cargo test -p cob-server-client -- --test-threads=4` 37/0（新增 9）；fmt/layers 各自通过。
- 清理：集成后按 `cob-worktree-cleanup`（`reference=integration/m3-wave-2`、`protect=I14-integration`）删除已完成 `T41-agent-canonical`、`T42-client-agents`（补丁等价、工作区干净）；保留 `I14-integration`、主仓库、外部 codex worktree、只读 `.worktrees/reports` 及本地分支，未用 `--force`。

### 46.3 M3 尚未完成

- **桌面端接线**：`apps/desktop` 远程 pane 尚未消费服务端 Agent 快照/`agent.changed`/`agent.respond`（`AgentWatch` 已就绪）；待接入远程 pane 状态/待处理队列与断线重连恢复（未知 Agent 保持终端投影），并确认待处理交互 UI 粒度。
- **服务端快照字段**：`AgentSnapshot` 当前仅经 `status`/`pending` 反映规范上报，尚无独立 `program_status` 多记录字段；`apps/server` 连接层未直接构造规范 `SessionMeta` 测试（核心层已覆盖 `AgentHost` 对账、推送与 `agent.respond` 写入）。
- **真实环境**：真实 Agent（Claude Code/Codex/OpenCode）OSC 7501 上报/查询应答实测、P2 屏幕采样降频与 Explain/UI 多记录展示、真实桌面窗口 + 真实 SSH 主机端到端验收（外部阻塞）未做。
- 外部阻塞：Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供；不承诺 server/整机重启恢复运行中 Agent（§8 非目标）。

## 47. M3 第三阶段落地记录（2026-12-24）

范围：M3 第三波（服务端 `AgentSnapshot` 独立 `program_status` 多记录字段；桌面端服务端权威会话适配器消费 `AgentWatch`、折叠快照进投影 `SessionMeta`、重连恢复与 `agent.respond` 回复 API）；经集成分支 `integration/m3-wave-3`（提交 `ba64520`、`1e55622`、审查文档小修 `1472c6a`；基于 `develop fbcf28c`）合入 `develop`。

### 47.1 新增与调整

- **`crates/cob-server-protocol/src/agent.rs`（T43，`feat/server-agent-program-status`，合入 `ba64520`）**：新增 `ProgramStateDto`（idle/working/done/blocked/error）与 `ProgramStatusRecord`（`id` 保留根记录空串；`state`；可选 `kind`/`progress`/`app`/`title`/`msg` 缺省省略）；`AgentSnapshot` 新增 `program_status: Vec<ProgramStatusRecord>`（`serde(default, skip_serializing_if = "Vec::is_empty")`，旧 payload 兼容、空时不序列化）；模块文档同步说明快照包含规范记录。新增 3 个协议测试。
- **`crates/cob-server-core/src/agents.rs`（T43，合入 `ba64520`）**：`snapshot_from_meta` 经 `program_status_records` 按 `SessionMeta::program_status` 首次上报顺序映射（state/kind 用 `label()`，可选字段原样；无 Agent/无记录为空）；纳入快照相等性后仅 `program_status` 变化也由 `sync_session` 单次推进 seq、持久化一次并发布完整快照，无变化 no-op；pending 对账语义未改。新增 3 个核心测试。
- **`crates/cob-server-client/src/lib.rs`（T43，合入 `ba64520`）**：测试夹具补新字段；新增 1 个测试覆盖 `agent.snapshot` 与 `agent.changed`/`watch_agent` 解码保留 `program_status`，typed API 行为不变。
- **`apps/desktop/src/server_session.rs`（T44，`feat/desktop-server-agent`，合入 `1e55622`）**：服务端 welcome 声明 `agent` capability 时，驱动以独立 Tokio 任务消费 `cob-server-client::AgentWatch`（有界队列 + 停止信号），把基线与 `agent.changed` 快照经 `apply_agent_snapshot` 折叠进投影 `SessionMeta`：`AgentStatusDto` 映射 `SessionStatus`，`AgentIdentity` 复用 `resolve_registry`/`AgentRef`（未知 id 回退 `DEFAULT_AGENT_COLOR`，保留 name/version），同步 `task`/`exit_code`，`pending` 顺序映射为 `SessionMeta::pending_interactions`（kind 标签映射 `cob_agent::Kind`，`msg=prompt`）；`agent=None` 时清空 Agent 与 pending 保持终端投影；`title`/`cwd` 仍由既有 `session.event` 处理；无 capability 跳过 watch 不发 `agent.*`，watch 初始化/流错误仅降级日志不中断终端会话；重连由新 `spawn_server_session` 的 watch 基线恢复快照与 pending。
- **`apps/desktop/src/server_session.rs`（T44，合入 `1e55622`）**：新增 `ServerSessionControl::respond_interaction` 转发 `agent.respond`，校验返回快照 `session_id`，closing/closed 返回 `ClientError::Closed`；本波无待处理交互 UI，暂按既有先例 `#[cfg_attr(not(test), allow(dead_code))]` 保留供后续 UI 接线。测试 `test_support` 扩展脚本 server 支持 `agent.snapshot`/`agent.respond`/`agent.changed`，新增 11 个测试（`cobdeck` `server_session` 23/0）。
- **集成审查修正（`1472c6a`）**：仅注释——T43 协议与 `sync_session` 文档中 `program_status` 与无 Agent 描述对齐，无行为变化。

### 47.2 测试

- 集成门禁（`integration/m3-wave-3 @ 1472c6a`，基于 `develop fbcf28c`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（71 个测试单元 0 failed，复用主仓库 `target`）；`powershell.exe -File scripts/check-layers.ps1` 通过（环境无 `pwsh`）；release/package 未跑（本波不涉及）。
- 切片测试：T43 `cob-server-protocol` 29/0（新增 3）、`cob-server-core` 100/0（新增 3）、`cob-server-client` 38/0（新增 1）、`cobdeck-server` 69/0；T44 `cargo test -p cobdeck server_session -- --test-threads=2` 23/0（新增 11）；各自 fmt/layers 通过。
- 清理：集成后按 `cob-worktree-cleanup`（`reference=integration/m3-wave-3`、`protect=I15-integration`）删除已完成 `T43-agent-program-status`、`T44-desktop-agent-wire`（补丁等价、干净、无活跃构建）；保留 `I15-integration`、`I14-integration`（旧集成 worktree，MERGED 且干净）、主仓库、外部 codex worktree、`reports` 与本地分支，未用 `--force`。

### 47.3 M3 尚未完成

- **桌面端待处理交互 UI**：`respond_interaction` 与 `SessionMeta.pending_interactions` 已就绪但待产品确认 UI 粒度后接线；当前桌面无实际待处理交互展示/回复入口，`program_status` 独立多记录字段也尚未接入桌面投影/展示。
- **产品确认**：`done`/`finished_unread` 与服务端 `AgentSnapshot` 的映射及 UI 粒度仍开放（协议快照当前不含 `finished_unread`，投影侧未映射）。
- **真实环境**：真实 Agent（Claude Code/Codex/OpenCode）OSC 7501 上报/查询应答实测、P2 屏幕采样降频与 Explain/UI 多记录展示、真实桌面窗口 + 真实 SSH 主机端到端验收（外部阻塞）未做。
- **验证说明**：T43 报告提到 `cobdeck-server` 首次并行运行时两例既有搜索取消测试在共享负载下失败、重跑通过；集成门禁未复现，若后续复现先单独重跑确认既有 flaky。
- 外部阻塞：Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供；不承诺 server/整机重启恢复运行中 Agent（§8 非目标）。

## 48. M3 第四阶段落地记录（2026-12-24）

范围：M3 第四波（服务端 `finished_unread` 与 `agent.seen` 确认 RPC；桌面端终端 pane 底部 Agent 交互条与 `program_status` 多记录展示；`MetaKey` 纳入 pending/program_status）；经集成分支 `integration/m3-wave-4`（提交 `2aeb74a`、`936a74f`、集成小修 `22db3c3`；基于 `develop 687879d`）合入 `develop`。

### 48.1 新增与调整

- **`crates/cob-server-protocol/src/agent.rs`（T45，`feat/server-finished-unread`，合入 `2aeb74a`）**：`AgentSnapshot` 新增 `#[serde(default)] pub finished_unread: bool`（旧 payload 缺省 false）；新增 `METHOD_AGENT_SEEN = "agent.seen"`（参数复用 `AgentSnapshotParams`，结果复用 `OperationResult`，确认清除会话完成未读 latch，变化经 `agent.changed` 推送，未知会话 `not_found`）；模块文档同步。新增 1 个协议测试。
- **`crates/cob-server-core/src/agents.rs` / `sessions.rs`（T45，合入 `2aeb74a`）**：`AgentHost::snapshot_from_meta` 映射 `meta.finished_unread`（纳入相等性，仅其变化单次 seq bump/持久化/发布）；`SessionHost::mark_seen(id)` 复用 `hosted()` 校验会话并调用 `handle.mark_seen()`（未知会话 `NotFound`）。新增 2 个核心测试。
- **`apps/server/src/lib.rs` / `crates/cob-server-client`（T45，合入 `2aeb74a`）**：`Connection` 分发 `agent.seen`（`AgentSnapshotParams` 解析、`ensure_agent_stream`、调用 `SessionHost::mark_seen` 返回 `OperationResult::ok()`，畸形参数 `invalid_params`、未知会话 `not_found`）；`Client::agent_seen` typed 封装（错误透传）。新增 1 个连接层测试并扩展客户端 wire/错误测试。
- **`apps/desktop/src/server_session.rs`（T45，合入 `2aeb74a`）**：`apply_agent_snapshot` 映射 `finished_unread` 与 `program_status`（DTO→`cob_agent::ProgramRecord`，保留顺序/根空 id/可选字段；`agent=None` 清空 agent/pending/program_status 保持终端投影）；抽取共享 `supports_agent`/`interaction_kind` helper；`ProjectionCommand::MarkSeen` 在声明 `agent` capability 且当前 `finished_unread` 为真时转发 `agent.seen`（Closed 走 `rpc_end`，其他错误记录后继续，否则 no-op）。新增 4 个测试（`cobdeck` `server_session` 27/0）。
- **`apps/desktop/src/ui/agent_prompt.rs`（新增）/ `ui/mod.rs` / `terminal_pane.rs` / `locales/ui.yml`（T46，`feat/desktop-agent-prompt-ui`，合入 `936a74f`）**：仅 attached server pane 且有 `pending_interactions` 或 `program_status` 时在终端底部显示紧凑交互条——待处理交互显示 kind + 提示（`msg`→`title`→回退）、多条上/下切换与计数、单行输入 + 发送（trim 后默认补 `\r`，已有 `\r` 不重复，空不提交）经既有 `ServerSessionControl::respond_interaction` 在 runtime 异步发送、发送中/失败文案（保留输入）与防重复提交、Enter 不泄漏终端、Escape 归还焦点；`program_status` 最多 4 行（root 本地化标签/标题回退/进度/状态语义色）与本地化 "+N" 剩余；与既有 `remote_ended` 重连条上下排列不互相覆盖；全部新文案经 i18n 中英文补全。新增 8 个纯模型测试与 1 个 GPUI 渲染+Enter 发送测试（`cobdeck` `terminal_pane` 16/0、`agent_prompt` 8/0、`i18n` 2/0）。
- **`crates/cob-term-gpui/src/lib.rs`（T46 返工，合入 `936a74f`）**：`MetaKey` 纳入 `pending_interactions` 与 `program_status`（仍只比较 agent/status/title/finished_unread 等可见子集，不含 bytes/activity），仅队列或规范记录变化也会发布 `TerminalViewEvent::MetaChanged`；新增确定性单测覆盖增删/字段/顺序与无变化计数（`cob-term-gpui` 74/0）。
- **集成审查小修（`22db3c3`）**：移除 `respond_interaction` 已过时的 `#[cfg_attr(not(test), allow(dead_code))]` 并更新注释，无行为变化。T45/T46 协同已确认：T45 投影 `finished_unread`/`program_status`，T46 的 `MetaKey` 触发 `MetaChanged` 刷新交互条。

### 48.2 测试

- 集成门禁（`integration/m3-wave-4 @ 22db3c3`，基于 `develop 687879d`）：`cargo fmt --all -- --check` 通过；`cargo test --workspace` 通过（71 个 test result ok，无失败，复用主仓库 `target`）；`powershell.exe -File scripts/check-layers.ps1` 通过（环境无 `pwsh`）；release/package 未跑（本波不涉及）。
- 切片测试：T45 `cob-server-protocol` 30/0（新增 1）、`cob-server-core` 102/0（新增 2）、`cob-server-client` 38/0（扩展既有）、`cobdeck-server` 70/0（新增 1）、`cobdeck` `server_session` 27/0（新增 4）；T46 `cob-term-gpui` 74/0（新增 1）、`cobdeck` `terminal_pane` 16/0（新增 1）、`agent_prompt` 8/0（新增 8）、`i18n` 2/0；各自 fmt/layers 通过。
- 清理：集成后按 `cob-worktree-cleanup`（`reference=integration/m3-wave-4`、`protect=I16-integration`）删除已完成 `T45-finished-unread`、`T46-agent-prompt-ui`（补丁等价且干净）及旧 `I14-integration`、`I15-integration`（已合入且干净）；保留主仓库、外部 codex worktree、`I16-integration`、`reports` 与本地分支，未用 `--force`。
- 验证说明：首次后台 `--no-run` 因会话空闲内存紧张被系统停止，重跑增量完成；共享 target 出现 T45 路径的 vendor 提示但结果不受影响。

### 48.3 M3 尚未完成

- **交互条 UI 已回退（2026-12-25）**：产品确认 Agent CLI 自带交互，不需要桌面底部交互条/`program_status` 多记录展示；提交 `00c2aa5` 回退 T46 的 `ui/agent_prompt.rs`、`terminal_pane.rs` 集成、i18n 条目与 `cob-term-gpui::MetaKey` 扩展（`respond_interaction` 恢复为带 `#[cfg_attr(not(test), allow(dead_code))]` 的 typed API）。服务端 `finished_unread`/`agent.seen` 与桌面 `server_session.rs` 的 `finished_unread`/`program_status` 投影保留（状态点与快照数据）。
- **真实环境**：真实 Agent（Claude Code/Codex/OpenCode）OSC 7501 上报/查询应答实测、P2 屏幕采样降频与 Explain/UI 多记录展示、真实桌面窗口 + 真实 SSH 主机端到端验收（外部阻塞）未做。
- **已知 flaky**：T43/T45 提到 `cobdeck-server` 少数既有搜索/长搜索取消测试在并发共享负载下偶发失败、单独与全量重跑通过，集成门禁未复现；若复现先单独重跑确认。
- 外部阻塞：Unix socket 分支未实测；libghostty-vt 仍只有 Windows GNU 预编译静态库，Linux/macOS `cobdeck-server` 二进制资产仍由外部构建/CI 提供；不承诺 server/整机重启恢复运行中 Agent（§8 非目标）。

## 49. 远端会话层级目标模型：SessionManager / Session / Workspace / Tab / Pane / Agent（2026-12-25 确定）

> 状态：**默认 Session 首版已实现，待真实远端联调**。替代 §13.1 的旧布局边界。命名 Session 与选择弹窗留待后续。

首版沿用协议 v1，新增 `tree` capability。连接用 `tree.attach` 选择 `default`，用 `workspace.open` 打开或重新附着工作区。`tree.update` 按工作区版本提交布局，冲突时重新读取快照。`tree.changed` 向同 Session 的客户端推送最新快照，分离工作区只返回元数据。另有 `tree.detachWorkspace`、`tree.renameWorkspace` 和 `tree.retention`。原 `session.*` 保留为终端 RPC。

布局原子写入 server 的 `sessions_dir()/default.json`。运行中的终端编号只在当前 daemon 内有效。工作区从分离时起计时，Session 从最后一个连接断开时起计时，两者共用保留天数（默认 7 天）。远端桌面先读取服务器布局，本地布局仅作缓存。遇到未保存编辑器时暂缓替换该工作区，避免丢失编辑内容。

### 49.1 层级与职责

参考 Herdr 的 `Session → Workspace → Tab → Pane → Agent` 层级；CobDeck 以 **Workspace 为最顶层业务单元**（没有 Herdr 中位于 Workspace 之上的持久 Session 分组），一个 user session 下包含多个 Workspace：

```text
cobdeck-server（每 Linux 用户一个 daemon，~/.cobdeck，单实例锁）
  └─ SessionManager：按 SSH 认证用户路由到该用户的 Session，管理其全部 Session 生命周期
       └─ Session（首版仅一个默认 Session；后续可创建命名 Session）
            └─ Workspace（root、名称、attached/detached、last_active、Tab 树）
                 └─ Tab（顺序、标题、split 树与比例、active pane）
                      └─ Pane（终端、编辑器、Diff 及后续新增类型统一建模）
                           └─ Agent（沿用 AgentHost，按 Pane 归属）
```

- **SessionManager**：位于 server 端、按 Linux 用户隔离（每用户独立的 `~/.cobdeck` 与私有端点）；SSH 连接以用户身份认证后进入 server 协议，manager 根据该用户决定连接的 Session。首版只有默认 Session；后续支持新建命名 Session 与选择。
- **Session**：顶层持久单元，持有 Workspace 列表与布局树；client 的 attach 单位是 Session。
- **Workspace**：root、名称、`attached`/`detached` 状态、`last_active_at`，以及其下 Tab 树和 workspace 运行态（文件 watcher、事件日志等）。
- **Tab**：顺序、标题、递归 split 树（含比例）与 active pane。
- **Pane**：**所有 pane 类型统一建模并纳入 server 布局树**——终端 pane、编辑器 pane、diff pane，以及后续新增的 pane 类型。终端 pane 关联其权威终端会话（现有 `SessionHost` 的 PTY/VT/scrollback/进程）；编辑器、diff 等 pane 至少保存类型、位置、标题、文件路径/操作身份等服务端布局与生命周期所需状态。
- **Agent**：继续挂在 pane 上（现有 `AgentHost` 按终端会话维护快照/待处理/`program_status`/`finished_unread`）。

### 49.2 布局权威与 client 边界

- **Tab/Pane 布局由 server 持有与持久化**，不再由 client 本地 `layouts.json` 作为归属来源：workspace、tab、pane 树、tab 标题与顺序、split 比例、active pane、pane 类型与身份全部归 Session；布局变更经 server RPC 执行并广播给同一 Session 的其他 client。
- Layout（Session → Workspace → Tab → Pane 树与身份）落盘保存在 server 状态目录，仅占磁盘、不占运行资源；运行中的 PTY/VT/进程仍只保内存。
- Client 只负责渲染、输入/IME、主题、字体、侧栏宽度等本地显示偏好，以及把 Session 快照/增量投影到 UI；`layouts.json` 退化为缓存或移除。
- 现有协议中的 `session.*` 实际是 **pane 级终端会话**，引入顶层 Session 后需要下沉/改名（如 `pane.*` / `terminal.*`）以消除命名冲突；具体命名与 `protocol_version` 迁移在实现波次确定。

### 49.3 attach / detach 与 UI 可见性

- Client 启动流程：SSH 以 user 身份连接服务器 → 连接 server → SessionManager 按 user 路由到默认 Session（存在多个命名 Session 时由 UI 弹窗选择，默认选中默认 Session，回车直接打开）→ client attach 该 Session → 返回 Session 快照并显示到 UI。
- UI 中 detach 一个 Workspace（类似当前“关闭工作区”）：server 将其标记为 `detached`。其下进程、终端会话、Agent 继续在 server 运行，但 **detached 的 Workspace 不 attach，其 tab/pane 内容与终端画面在 UI 中完全不显示**（下次 client 连接时只对 attached 的 Workspace 建立附着并返回内容）；manager 保留其 Workspace 元数据与布局文件，仅提供可重新打开的入口，只有用户再次打开该 Workspace 时才重新 attach 并恢复显示其 tab/pane 布局与存活终端内容。
- 同用户多个 client 默认共享同一个默认 Session：布局与 workspace attach/detach 状态是 Session 级权威状态，由 server 广播同步；任一 client detach 对共享该 Session 的其他 client 同样生效。
- 支持在同一用户下新建命名 Session；后续连接时若存在多个 Session，弹出选择框（默认默认 Session，回车打开）；首版只有一个默认 Session，但协议与 manager 按多 Session 设计。

### 49.4 回收与 server 生命周期

1. **Workspace 回收**：回收 **detached 且超过 N 天未激活** 的 Workspace；N 由设置配置并保存在 server 侧，默认 **7 天**。attached 但长期无输入的 Workspace 不回收。回收动作 = 关闭（终止）该 Workspace 下运行的程序/终端会话/Agent 并释放运行态；**布局文件保留在磁盘**，不占运行性能。
2. **Session 回收**：若一个 Session 长时间无人激活，同样需要回收（关闭其全部运行中程序、释放 Session 运行时），阈值与配置方式在实现时确定（与设置项统一存储于 server）。回收后布局文件仍保留，后续重连可恢复布局。
3. **空转自动退出**：当没有任何 Session 保留（全部 Session 已回收/关闭）时，server 自动关闭退出，等待下一次用户连接时按需重新启动并创建 Session（复用现有 `--attach` 在端点缺失时拉起 daemon 的机制）。
4. 重连/恢复：从 server 持久化的布局文件恢复 Session → Workspace → Tab → Pane 树；已回收的终端 pane 不恢复原进程（程序已关闭），按新会话/占位规则重新启动；仍存活的终端 pane 以快照 re-attach。
5. 桌面端现有 `workspace_session_idle_days` 懒回收与 server 现有 pane 级 `reap_idle_detached` 应合并收敛到 SessionManager 的 Workspace/Session 级规则，避免两套 TTL 语义冲突；`prefs.json` 的保留天数设置改为同步到 server 侧存储。

### 49.5 与现状（M2/M3）的差距与可复用部分

可复用：每用户 `~/.cobdeck` 单实例 daemon、SSH `--attach` stdio 桥与 `cob-server-bootstrap`、`SessionHost`（PTY/VT/scrollback/快照/增量/ack/附件计数）、`AgentHost`、workspace 运行态（root/watcher/事件日志）、`cob-server-client` 的 typed API 与重连 resume。

需要新增/改造：

- server 增加 SessionManager 与顶层 Session 实体（含 Session 快照/选择/创建/命名/回收）；现有已打开 workspace 从全局 `Core` 改为归属到 Session。
- Workspace/Tab/Pane 树与全部 pane 类型的建模、布局 RPC、布局变更事件广播、布局文件持久化；`layouts.json` 与 `PaneRecord.server_session` 归属映射退场。
- Workspace 级 `attached`/`detached` 状态与 attach/detach RPC；Session 快照按 attached 过滤。
- Workspace TTL（detached 且 N 天，默认 7，server 存储可配）与 Session 无激活回收、空 Session 自动退出。
- 多 client 共享 Session 的布局/状态同步；多 Session 选择弹窗（默认 Session + Enter）。
- 现有 pane 级 `session.*` 命名迁移与协议版本处理。
- 编辑器/diff 等非终端 pane 纳入 server 树后的具体状态字段与生命周期语义在任务书中细化。

## 50. M4 第一波落地记录（2026-12-25）

范围：M4 第一波（服务端 host 级 RPC 与 `agent.discover` typed client；桌面移除远端 Git SSH exec 路径，远端 Git 面板/写操作/提交/diff 只走 server 后端）；经集成分支 `integration/m4-wave-1`（提交 `8c9d7dd`、`9fc7897`、集成注释小修 `fcd8801`；基于 `develop 1c390cf`）合入 `develop`。

### 50.1 新增与调整

- **`crates/cob-server-protocol/src/host.rs`（新增）/ `lib.rs` / `agent.rs`（T47，`feat/server-host-rpc`，合入 `8c9d7dd`）**：新增 `CAPABILITY_HOST = "host"` 与 `host.info`/`host.list_dirs`/`host.canonical_dir` 常量及 DTO（`HostInfoResult`、`HostPathParams`、`HostDirEntry`、`HostListDirsResult`、`HostDirResult`）；`agent.rs` 新增 `METHOD_AGENT_DISCOVER = "agent.discover"`、`AgentDiscoveryResult`/`AgentDiscoveryEntry`/`AgentHealthDto`（ok/missing/probe_failed，可选字段缺省省略）；模块文档与协议测试补齐。
- **`crates/cob-server-core/src/host.rs`（新增）/ `lib.rs` / `workspace.rs`（T47，合入 `8c9d7dd`）**：实现 `host_info`（`with_home_dir` 覆盖；默认 `HOME`→当前目录）、`canonical_dir`/`list_dirs`（绝对路径且无 NUL、canonicalize、仅直接子目录、不跟随符号链接、大小写不敏感排序+精确 tie-break、上限 2000；错误复用既有 `ErrorCode`）与 `discover_agents`（复用 `cob_agent::discover_local`/`resolve_registry`，保持 registry 顺序）；`Core::dispatch` 支持四个方法；core 不新增 `dirs` 依赖、`Cargo.lock` 无改动。
- **`apps/server/src/lib.rs` / `main.rs`（T47，合入 `8c9d7dd`）**：`ServerConfig::new()` capabilities 增加 `CAPABILITY_HOST`；`server_host_home()` 解析 `HOME`→`dirs::home_dir()`→当前目录并在 `build_core`/`Connection::new` 注入 `Core::with_home_dir`；`Connection` 分发 host RPC，`agent.discover` 通过新增 `JobKind::AgentDiscovery` 在后台 worker 执行（不阻塞心跳，Cancel 语义对齐只读查询）。新增/扩展连接层与 main 测试。
- **`crates/cob-server-client/src/host.rs`（新增）/ `lib.rs` / `agent.rs`（T47，合入 `8c9d7dd`）**：新增 typed `host_info`/`host_list_dirs`/`host_canonical_dir`/`agent_discover`，复用既有 `request`/`request_typed`/`decode_result` 与错误透传；新增 scripted 测试覆盖往返、协议错误透传与畸形结果。
- **`apps/desktop/src/app.rs` / `diff_pane.rs` / `locales/ui.yml`（T48，`feat/desktop-git-server-only`，合入 `9fc7897`）**：删除 `refresh_remote_git`/`remote_git_commands`/`commit_remote_git`/`remote_discard_commands` 与 diff_pane 全部远端 Git SSH exec 加载/取文件助手（`load_remote_*`/`exec_remote_git`/`remote_git_failure` 等），远端 Git 面板、暂存/取消暂存/丢弃/提交与 diff 只走 `Backend::Server`；SFTP `Backend::Remote` 回退不启动远端 Git 命令（面板不刷新、变更操作日志早退、提交与 diff 返回本地化错误「远程 Git 需要 server 后端」）；新增该中英文 i18n 条目，替换 1 个远端 diff 测试并移除被删路径专用 2 个单测。
- **集成修正（`fcd8801`）**：仅 `apps/server/src/lib.rs` 注释补充 `agent.discover` 到取消语义说明，无行为变化。

### 50.2 测试

- 集成门禁（`integration/m4-wave-1 @ fcd8801`，基于 `develop 1c390cf`）：`cargo fmt --all -- --check` 通过；`CARGO_TARGET_DIR=D:/workspace/cob-deck/target CARGO_BUILD_JOBS=8 cargo test --workspace --no-run` 与 `cargo test --workspace` 通过（71 个 test result ok）；`powershell.exe -File scripts/check-layers.ps1` 通过（环境无 `pwsh`）；release/package 未跑。
- 切片测试：T47 `cob-server-protocol` 33/0（新增 3）、`cob-server-core` 107/0（新增 5）、`cob-server-client` 41/0（新增 3）、`cobdeck-server` 76/0（新增 6）；T48 `cobdeck` 411/0（替换 1、删除 2）；各自 fmt/layers 通过。
- 清理：集成后按 `cob-worktree-cleanup`（`reference=integration/m4-wave-1`、`protect=I17-integration`）删除 `T47-server-host-rpc`、`T48-desktop-git-server-only` 与已合入的 `I16-integration`；保留主仓库、外部 codex worktree、`I17-integration`、`reports` 与本地分支，未用 `--force`。

### 50.3 M4 尚未完成

- **桌面剩余 remote SFTP/exec 路径**：目录选择器（`cob_remote::list_remote_dirs`）、工作区根校验（`cob_remote::canonical_remote_dir`）、登录 home 探测（`remote::connect` 的 `pwd` exec）与远端 Agent 扫描（`scan_remote_agents` 的 `command -v` exec）尚未接线到 T47 新增的 `host.*`/`agent.discover` RPC；SFTP 工作区文件后端 `Backend::Remote`/`RemoteFs`、diff SFTP 路径、普通 SSH 终端回退（`TerminalPane::new_remote`/`from_remote_session`/`pending_shell`）与 `cob-remote` 文件操作仍存在，待后续波次清理。
- **本地与远程共享**：本地 workspace 仍走 `LocalFs`/本地 Git/本地终端，尚未按 §12/§49 收敛到同一 core 接口；后续切片需在清理回退后评估进程内本地 host。
- **验证说明**：T47 权限拒绝路径未单测；真实 SSH 主机/真实 Agent 环境验证仍为外部阻塞（同 §45–§48）；T48 在 SFTP 回退下 GIT 面板为空/写操作早退属清理期过渡行为。

## 51. M4 第二波（2026-12-25，工作区变更）

- 桌面登录先通过 SFTP realpath 定位部署目录，握手后以 `host.info` 返回的 home 为准。需要匹配的 Server 资产，部署失败会中止登录。
- 目录建议与根校验使用 `host.list_dirs`、`host.canonical_dir`。Agent 扫描按 registry id 映射 `agent.discover` 的安装状态、路径、版本及探测健康状态。
- 登录连接供工作区 `ServerFs::open` 复用。两个仅模拟 SSH shell 的重连测试显式提供测试 home，未覆盖部署或 Server 重连。
- 待验收：真实主机部署、断网恢复、多工作区事件隔离、真实 Agent 探测。仍需清理旧 SFTP 文件与 diff 路径、普通 SSH 终端及旧测试依赖，推进 §49 会话树与本地 core 统一。

## 52. M4 第三波（2026-12-25，工作区变更）

- 桌面文件后端仅保留 Local 和 Server。远端搜索、Diff、工作区外文件探测和读写均走 Server。外部文件以父目录打开工作区，文件操作只传相对路径。
- 登录使用 `connect_control`，不请求 PTY。终端等待工作区就绪后创建或恢复 Server 会话，连接失败显示错误并允许重试。删除普通 shell 回退、旧进程轮询和依赖普通 shell 的测试。
- 桌面已移除 `cob-remote` 依赖。独立库和 SSH shell API 仍保留，部署前仍用 SFTP 定位 home 和传输资产。
- 本轮验证范围为本地测试。真实部署、断网恢复、多工作区隔离及 §49 会话树与本地 core 统一仍待推进。


## 53. M4 默认 Session 与第一批集成（2026-12-25）

- `ba01d46` 落地 §49 默认会话树，协议 v1 沿用终端 `session.*`。远端布局由 server 持久化，分离后只返回元数据。
- 桌面按工作区串联乐观保存，冲突使后续依赖旧版本的保存失效。编辑器有未保存内容时延迟应用远端变更。服务端保留重命名后的工作区名称。
- 新增并发更新、TTL 隔离、重启恢复以及双客户端通过同一 daemon 接收布局和分离广播的测试。
- 四目标构建入口为 `.github/workflows/server-assets.yml` 和 `scripts/build-server.sh`。解包合并产物后执行 `scripts/build.ps1 -Release -Package -ServerAssetsDir <目录>` 或 `scripts/installer.ps1 -Build -ServerAssetsDir <目录>`。默认依次查找 `apps/desktop/resources/server` 与 `target/server-assets`。两种打包都会校验每个存在目标的文件头、架构和 SHA256SUMS，并安装到 `server\<target>\cobdeck-server`；缺失目标给出警告。

## 54. 第二批集成与本地边界（2026-12-25）

- `Backend::Local` 使用 core 的 `NativeWorkspace`，本地同步文件操作沿用 LocalFs，监听和事件合批复用 core。两种搜索均由 Backend 返回异步结果，保留本地超时。Git 和 Diff 共用 core 查询及写入逻辑，本地提交详情保留完整补丁。
- 本地终端按 pane 持有进程内 SessionHost，通过 `create_embedded` 注册会话和 Agent。GPUI 独占帧唤醒和事件接收，元数据变化、退出和错误通知驱动 Agent 同步。关闭或重启时释放旧会话。本地直接使用 SessionHandle 的输入、自动 resize 和滚动历史，远端继续使用投影与手动 resize。
- 本地没有引入 RPC 序列化、独立 daemon 或远端共享布局语义。部署目录探测移入 bootstrap，分层检查覆盖桌面直接调用旧远端路径的情况。独立 cob-remote 库仍保留。

## 55. 第三批文档和回归检查（2026-12-25）

- [Server API](SERVER-API.md) 按协议列出调用入口、方法、推送和类型。[UI 交互](UI-INTERACTION.md) 记录工作区、面板、文件和布局交互。
- 增加本地 Git 写入、超过 2 MB 的提交详情、后台搜索及嵌入式终端事件消费测试。外部环境验收项见 §10。
- Windows GNU 验证通过。cargo test --workspace --no-fail-fast 共 71 组结果，1552 项通过，0 项失败，8 项按配置跳过（真实 SSH、Agent TUI 和本地压力测试）。cargo fmt、分层脚本、git diff --check、三份文档的相对链接检查均通过。未执行四平台 CI 和发布打包。

## 56. 文件事件回放配额（2026-12-26）

- 工作区日志满时，新增 `files.changed` 超过 224 条后优先淘汰最旧文件事件，纯文件流仍可占满 256 条。保留 watcher 合批和实时推送语义。
- 记录最近淘汰的文件序号，包含文件的回放请求跨越缺口时返回 reset。回放游标与记录在同一日志锁内读取。
- Windows GNU 下 `cargo test -p cob-server-core` 通过 115 项，含文件突发、Git 回放与缺口边界回归测试。

## 57. 远端 Git 写入后台执行（2026-12-26）

- 八个 Git 写 RPC 进入同一 Core 的有界 FIFO。一个工作线程串行执行，最多 32 条等待，满载返回 `conflict`。这保证多连接写入按入队顺序执行，慢推送也会延迟其他仓库的写入。保留原有仓库锁、本地调用路径和成功后的缓存失效与事件发布。
- 取消或断连移除尚未执行的请求并释放队列容量。工作线程接手后保留真实结果。文件和 Git 分别串行处理带幂等键的请求，共享结果缓存锁仅用于查找和更新。
- 回归覆盖跨连接队列满载、取消、断连、失败后继续、执行中取消和单次回复。stdio 测试用临时仓库 pre-commit 钩子阻塞提交，待同连接 ping 与 health 均返回后才放行。
- Windows GNU 运行 `cargo test -p cobdeck-server -p cob-server-core --no-fail-fast`。基于 `391f354` 隔离验证 §56–57 通过 196 项，共享工作区通过 203 项。首次隔离测试发现会话关闭测试误取首个事件，改为等待 Exited 并保留原有会话和退出码断言后全套通过。未验证 Linux、macOS 和真实 SSH。

## 58. 只读 Git 查询协作取消（2026-12-26）

- B 轮未提交文件包括 `apps/server/src/{lib,transport}.rs`、`crates/cob-server-core/src/{workspace,git}.rs` 和 docs 下的本计划、SERVER-API.md、SERVER-WORK-SESSIONS.md。与其他轮次共享部分文件。
- 五个查询复用请求信号。取消或断连可中断 gix 状态扫描，在历史、引用、提交计数遍历和 diff 分步处理时停止，并跳过后续回退。已进入的系统 Git（含 show）、仓库发现、单次 I/O、差异计算、补丁生成和序列化仍需等当前调用返回。连接立即回复取消并丢弃迟到结果，旧任务退出不会清除复用同一 ID 的新请求。
- 临时仓库测试在历史遍历中同步触发取消，验证线程退出和标志释放。另覆盖预取消、回调清理、单次回复、ID 复用和 stdio 取消后的后续请求。
- Windows GNU 加载 `scripts/env.ps1` 后运行 `cargo test -p cobdeck-server -p cob-server-core`，200 项通过。`cargo fmt --all -- --check` 和 `git diff --check` 通过。Linux、macOS 和真实 SSH 未验证。下一项为 C 轮文件传输恢复。

## 59. 文件传输恢复（2026-12-26）

- 启用 Session 存储的服务在 sessions/transfers 保存传输记录和上传暂存文件。上传数据同步后原子更新记录，重启按工作区 ID 和规范根目录匹配，校验已确认前缀、截断未确认尾部并重建摘要。空闲期限计入停机时间，启动清理失效记录和孤立暂存。无存储的 Core 继续使用内存。
- 下载恢复重新打开文件核对 etag，版本不符时旧 ID 失效。finish 复核版本，允许部分范围，客户端负责全量校验。旧请求格式不变。上传状态新增可选 prefix_sha1，新客户端可检测已上传前缀变化，未上传部分需要调用方保证一致。跨进程恢复使用原 ID，幂等响应缓存不持久化。
- C 轮未提交文件为 `crates/cob-fs/src/transfer.rs`、`crates/cob-server-core/src/{workspace.rs,transfer.rs,transfer/store.rs}`、`crates/cob-server-{protocol,client}/src/lib.rs`、客户端 Cargo.toml、Cargo.lock、`apps/server/tests/stdio.rs` 和三份 Server 文档。与其他轮次共享部分文件。
- Windows GNU 使用 `scripts/env.ps1`。默认并发下 Agent PTY 快照断言失败一次，改用 `cargo test -j 2 -p cob-server-core -p cob-fs -p cob-server-client -p cob-server-protocol -p cobdeck-server --no-fail-fast -- --test-threads=4` 重跑，336 项通过。`cargo fmt --all -- --check` 和 `git diff --check` 通过。重启通过重建 Core 和模拟未确认尾部验证，兼容性覆盖旧请求与缺少摘要的响应。未实测旧版二进制、断电、Linux、macOS 或真实 SSH。续传 UI 另排，V4 可复测中断恢复。D 已有 §60 记录，下一项 E。

## 60. Git push 凭据、进度与结果确认（2026-12-26）

- 复用 §57 写队列。服务端调用一次 `git -c push.autoSetupRemote=true push --progress`，由主机 Git 选择目标并处理首次跟踪。保留无键调用。为带键调用增加 `git.push.status` 轮询，断线重连同一 daemon 可确认执行结果。状态只保留最近 256 条，写成功幂等缓存独立淘汰。
- 使用服务端 credential helper、AskPass 或 SSH agent，关闭终端提示。只输出固定阶段与分类错误。鉴权失败允许修复后重试，连接建立失败标记可重试，拒绝推送返回冲突。120 秒超时仅终止本次 Git 子进程，外部助手可能继续运行。结果未知时先核对远端引用。协议细节见 [Server API](SERVER-API.md)。
- Windows GNU 临时仓库验证了模拟 AskPass、含测试口令的错误脱敏、阶段解析、超时、失败重试、成功幂等回放、阻塞期间断开和新连接查询，并比较裸仓库分支与本地 HEAD。未实测外部 HTTPS/SSH 托管、系统凭据管理器、Linux/macOS。未增加桌面凭据窗口或进度 UI。
- 验证使用 `scripts/env.ps1`，将 TEMP、TMP、TMPDIR 指向工作区根下的独立测试目录。`cargo test -p cobdeck-server -p cob-server-core -p cob-server-protocol --no-fail-fast -- --test-threads=3` 共 236 项通过，日志见 `target/d-verify.log`。早期运行各出现一次文件搜索和单实例锁断言失败，最终复测均通过。`cargo fmt --all -- --check` 与 `git diff --check` 通过。
- 未提交文件涉及 `crates/cob-server-core/src/{lib,push,workspace}.rs`、`crates/cob-server-protocol/src/lib.rs`、`apps/server/{src/lib,tests/stdio}.rs` 及三份 Server 文档。下一项为 E 轮复杂 Git 写操作。

## 61. Git 合并、变基与拣选（2026-12-26）

- E 轮共用 §57 写队列、仓库锁与成功幂等回放。新增 `git.merge`、`git.rebase`、`git.cherry_pick`，均支持 start、continue、abort。启动时解析单个提交，恢复前校验操作类型。Git 返回冲突时发布变更事件，客户端重读状态、编辑并用 `git.stage` 暂存。参数和恢复边界见 [Server API](SERVER-API.md)。
- 临时仓库逐项检查成功、重放、冲突、暂存解决、继续、中止后 HEAD 和工作树。另测 linked worktree 的 pre-merge-commit 拒绝与中止，以及安装 Git LFS 时拣选本地对象后的指针和工作树内容。
- 范围限服务端。未实测 Linux/macOS、远端 LFS、签名和交互式 hooks。未新增桌面 UI。未提交文件为 `crates/cob-server-core/src/{git,workspace}.rs`、`crates/cob-server-protocol/src/lib.rs` 和三份 Server 文档。下一项按会话表核对 F 轮进展。

- Windows GNU 初测 5 项失败，其中 LFS 记录了 MSYS `sh.exe` 创建对象被拒绝。使用独立临时目录并确认 Git 可启动 shell 后，两轮三包回归各 239 项通过，0 失败，见 `target/e-recheck.log` 和 `target/e-script.log`。Git 跟踪确认执行了 `pre-merge-commit` 和 `git-lfs filter-process`。未修改测试断言或服务端逻辑。
- 新增 `scripts/test-server.ps1`。在允许 Git 启动子进程的 Windows 环境运行 `powershell -NoProfile -File .\scripts\test-server.ps1`，预检 Git shell 和 LFS，使用 `target/server-test-$PID`，执行 `cargo test -p cobdeck-server -p cob-server-core -p cob-server-protocol --no-fail-fast -- --test-threads=3`。`cargo fmt -p cob-server-core -p cob-server-protocol -- --check` 和相关文件的 `git diff --check` 通过。

## 62. 本地 Agent 控制服务（2026-12-26）

- F 轮未提交，涉及 `apps/desktop/Cargo.toml`、`Cargo.lock`、桌面端 `src/main.rs`、`src/control/mod.rs`、`src/app.rs`、`src/app/control.rs`、`src/terminal_pane.rs` 和两份计划文档。G 轮并行修改部分相同文件。
- 每个桌面进程监听 `127.0.0.1:0`，在状态目录生成 `control-<pid>-<uuid>.json`，含 version、endpoint、admin_token。服务释放时删除本实例文件，异常退出可能残留。Unix 创建模式 0600，Windows 继承状态目录 ACL。可读此文件的同用户进程拥有管理员权限，不能用 pane token 隔离有权读取状态目录的程序。
- 每连接一行 NDJSON，外层为 `{"caller":"<pane_id>","token":"<token>","request":{"type":"request","id":1,"command":"whoami"}}`，可选外层 `workspace_id` 仅用于校验。响应为协议 Response 信封。管理员也必须指定唯一 caller。仅本地 shell 注入 §10 第 8 项的四个变量，重启换发 token，退出或失效后拒绝。
- GPUI 主线程通过窗口弱引用实时查布局，按 caller 所在工作区返回 tab 和本地终端元数据。跨区、身份不匹配和歧义返回 `permission_denied`，管理员指定远端 pane 返回 `unsupported`。无效凭据不透露远端 pane 是否存在。

- Windows GNU 下加载 `scripts/env.ps1`，将 `COBDECK_STATE_DIR` 指向独立的 `target/f-state-$PID`，执行 `cargo test -p cobdeck control --no-fail-fast`，1 项通过，399 项被过滤，见 `target/f-test.log`。初次测试因 GPUI 确定性调度器拒绝真实 I/O 线程唤醒而失败，启用测试执行器的 `allow_parking()` 后通过。覆盖真实回环 TCP、发现、非活动工作区查找、标签变化、跨区拒绝、重启撤销及模拟远端拒绝。F 涉及的 Rust 文件通过 `rustfmt --edition 2024 --config skip_children=true --check`，`git diff --check` 通过。未验证双窗口实机、真实 SSH、Linux 和 macOS。下一项 G 继续验证协作命令。

## 63. CLI 与本地多 Agent 协作（2026-12-26）

- G 轮已接入 F 的窗口路由，未提交。改动位于根 Cargo.toml、Cargo.lock、`crates/cob-control-cli/`、`apps/desktop/Cargo.toml`、桌面端 `src/main.rs`、`src/app.rs`、`src/control/mod.rs`、`src/app/control.rs`、`src/app/collaboration.rs`、`src/terminal_pane.rs` 和两份计划文档。部分文件与 F 共享。
- `cobdeck ctl` 在桌面初始化前处理 11 个命令。pane 使用 §62 注入的环境变量，外部调用使用 `cobdeck ctl --discovery <文件> --caller <pane_id> list`，两种身份不可混用。只连接回环地址，输出 NDJSON Response。成功退出码 0，服务或连接错误 1，参数错误 2。
- 命令示例为 `split --direction column --ratio 0.5 --no-focus`、`new-tab --title worker --cwd <目录> --cmd <命令>`、`rename-pane --pane <id> --title worker`、`rename-tab --tab <id> --title build`、`send --pane <id> "echo ready"`、`capture --pane <id>`、`wait --pane <id> --pattern ready --timeout-ms 5000`、`focus`、`kill --pane <id>`。send 默认追加回车，可传 --no-enter。wait 三选一，另有 --exit 和 --agent-idle。
- 服务在 GPUI 主线程核对所有窗口，只有唯一匹配且通过身份和工作区校验后才执行命令。每窗口按实体记录自建 pane 和 tab，list 展示归属。读取、发送、分屏、焦点和终止限自身及直接自建 pane。可改当前 tab 或自建 tab 的标题。创建记录不持久化。
- whoami 和 list 可以查询调用方所在的非活动本地工作区，其余命令限活动本地工作区。wait 由 Tokio 每隔最多 40 ms 重新投递检查，逐次校验身份和实时布局，断开即停止等待。读写分别限时 5 秒，每次窗口响应限时 3 秒。默认等待 30 秒，agent-idle 需要检测到 Agent 且先观察到忙碌再空闲。

- Windows GNU 验证。运行 `cargo test --offline --target-dir target/g-cli -p cob-control-cli -p cob-control-protocol`，6 项 CLI 和 22 项协议测试通过。加载 `scripts/env.ps1`，将 COBDECK_STATE_DIR 指向 `target/g-ctl-isolated`，运行 `cargo test --offline -p cobdeck collaboration_isolated_local_panes -- --test-threads=1`，隔离 GPUI 测试 1 项通过（日志 `target/g-test.log`）。测试直接调用窗口接口，核对分屏、发送字节数、读取返回类型、未知目标拒绝和焦点恢复。等待条件使用模拟状态和文本验证，未断言真实 shell 回显。

- 加载项目环境后 `cargo check --offline -p cobdeck` 通过，保留 5 条未使用代码警告（待 F 路由接入）。G 涉及的 Rust 文件格式检查和 `git diff --check` 通过。

- 2026-12-26 与 F 联调完成，未提交。F 的唯一窗口路由和等待调度已接入 `DeckApp::collaborate`：九个协作命令先经 `control_snapshot` 鉴权并取实时布局，`wait` 在 `control` 的 40 ms 重投递循环中逐次重新鉴权，断连即停。`cargo check --offline -p cobdeck` 不再有未使用代码警告。
- 联调修复：gpui-base Dock 的 `Panel::set_active` 在每个单面板分组首次显示时触发，原 `DockPanePanel::set_active` 将其当作焦点切换回调 `dock_pane_activated`，覆盖布局的 active pane，导致 `split --no-focus` 后活动窗格变成新分屏。移除该回调，`set_active` 只同步终端可见性；面板点击仍走 `dock_pane_activate`、编辑器/Diff 的鼠标捕获和终端的 `Activated` 事件。涉及 `apps/desktop/src/pane_dock.rs` 和 `apps/desktop/src/app.rs`。
- Windows GNU 验证：加载 `scripts/env.ps1`，TEMP/TMP/TMPDIR 和 `COBDECK_STATE_DIR` 指向 `target` 下独立目录。`cargo test --offline -p cob-control-cli -p cob-control-protocol` 28 项通过（CLI 6、协议 22）；`cargo test --offline -p cobdeck` 399 项通过、1 项忽略（日志 `target/g-full-test.log`），含 `collaboration_isolated_local_panes` 的真实 shell 回显、越权拒绝、超时、分屏与新建标签 `--no-focus` 及焦点恢复。`cargo fmt --all -- --check`、`git diff --check`、`.\scripts\check-layers.ps1` 通过。未验证真实双窗口、真实 Agent（`--agent-idle` 仍用模拟状态）、Linux 和 macOS。下一项 H 按 §64 复核实际调用后决定排期，或先穿插 V1–V4。

## 64. 协作扩展评估（2026-12-26）

已复核 §61–63 的工作区实现。F、G 已提供本地控制服务和 ctl，MCP server 按 §10 第 8 项决定不做。H 完成设计评估，以下三项按需求独立排期，不新增运行时功能。建议先用 V3 收集真实 Agent 需求，能直接用 ctl 的客户端优先试点技能安装。

### tmux 兼容子集

已核对 [CLI](../crates/cob-control-cli/src/lib.rs)、[目标校验](../crates/cob-control-cli/src/dispatch.rs) 和 [桌面执行](../apps/desktop/src/app/collaboration.rs)。适配器需解析 ctl 的 JSON 响应，不能把整个响应直接输出给客户端。list 可见不等于可操作，目标必须唯一、可控且为自身或直接创建的 pane。省略目标时指向调用方，失效的显式目标不得省略。子 Agent 需要回写父 pane 时会被拒绝，建议由父级等待并读取结果。

先收集目标 Agent 及版本在隔离环境中实际执行的参数、退出码和所需输出格式，脱敏后作为回归样例。只有必须按 tmux 方式调用的客户端才启用适配。仅在用户选定的本地 pane 前置 PATH、设置 TMUX 和 TMUX_PANE，已有 tmux 环境保持原样。按调用方维护 %编号到稳定 pane_id 的映射，每次重新检查权限，失效编号不能指向新 pane。

| 候选调用 | 控制命令与验收边界 |
|---|---|
| split-window | 用 split --direction row 或 column 映射方向，后台创建加 --no-focus，验证左右、上下、焦点及返回的新编号。首版不接受 shell 命令串 |
| list-panes | List 仅输出授权范围，先支持样例需要的编号格式，验证多窗口不串号 |
| send-keys | Send 只接收字面文本和显式末尾 Enter，无 Enter 时必须传 --no-enter。验证空格、中文和只发送一次 |
| capture-pane -p | capture 经 control_text 读取最新帧可见文本，验证换行和空屏，拒绝历史范围 |

先解析完整参数再执行。未知格式、组合键、命令链和越权目标均返回非零，诊断走 stderr，不转交系统 tmux。若客户端依赖真实 socket 或历史缓冲，暂停该客户端的兼容承诺。

### 技能和指令安装

优先验证能直接使用 ctl 的客户端。先确定一个客户端版本、项目级加载目录及其对项目指令的信任方式。建议由用户主动预览并安装随包提供的版本化模板，仅说明命令、权限和超时处理，禁止写入凭据、端点或固定 pane 编号。首版仅管理独立文件，需合并共享指令文件的客户端暂缓。

限制写入选定项目，拒绝链接或目录联接越界。首次安装不得覆盖同名文件，按清单记录相对路径、版本和内容摘要。同版重装无变化，升级仅替换未修改的受管文件，卸载保留用户修改。用临时项目验证冲突、只读目录、写入中断回滚和卸载，再用目标 Agent 验证模板可发现且能执行 whoami。

### 远端控制授权与协议

先确认需求是本地 Agent 操作已连接的远端 pane，还是远端 Agent 主动发起控制。建议仅评估前者的只读试点。后者需要独立的远端身份签发与撤销设计。沿用 [Server API](SERVER-API.md) 的 SSH 通道，禁止转发桌面 token、管理员凭据或开放反向控制端口。SSH 登录用户可启动 shell，控制授权仅约束该接口。

1. 桌面验证调用方 token，实时核对窗口和工作区。用户明确授予指定调用方对指定远端 Session 和 pane 的操作集合，默认拒绝。读取屏幕单独授权。
2. 建议协商 control.v1 能力，缺失时返回 unsupported。由服务端向当前已附着连接签发短期授权句柄，绑定连接、工作区、Session、pane 实例和操作集合。桌面保留句柄，按调用方隔离。每次请求携带请求 ID、句柄、目标和操作，服务端复核归属及有效期，拒绝客户端自行声明的权限。
3. 先验证受限 List。Capture 需先确认可见帧来源和大小限制，禁止用原始 PTY 回放替代。Send、Split、Kill 暂不开放。撤权、分离、断线或实例替换即失效，重连重新授权。日志只记操作、脱敏标识和结果。
4. 用隔离 daemon 验证旧版本降级、跨连接复用、跨工作区访问、未授权读取、过期、撤销和重连后旧句柄拒绝。失败不得泄露目标内容或回退到直接终端输入。

### 验证和交接

本轮复跑 cargo test -p cob-control-protocol -p cob-control-cli --offline --quiet，协议 22 项、CLI 6 项全部通过。git diff --check -- docs 通过。桌面集成结果见 §63，本轮未重跑。H 仅更新 docs/COBDECK-SERVER-PLAN.md 和 docs/SERVER-WORK-SESSIONS.md，未提交。各平台真实 Agent、tmux 适配、安装及远端授权均未实测。下一项建议 V3，其他 V1–V4 验收可独立推进。

## 65. M4 与 V1–V4 验收（2026-12-27）

本轮以 `dc3c25e` 为基线，改动未提交。A–G 和 H 的评估记录已随 `ec609d6`、`3dc6554` 落地。保留 §10 第 9 项和 §64 的后续范围。

### 实现与结果

- **M4**。桌面 `app.rs`、`app/session_tree.rs`、`terminal_pane.rs` 先等待部署，首次获取客户端后先订阅 `tree.attach`，再按布局打开工作区和附着可见终端。部署或握手失败时由 `cob-server-bootstrap` 打开普通 SSH 终端。重试不会替换已有 SSH 窗格。工作区权限错误只显示错误并允许重试。文件、搜索和 Git 仍经 Server。脚本检查桌面不直接调用 SSH 操作。
- **V1**。启动和探测隔离登录输出，启动标记有 64 KiB 和 15 秒限制。SFTP 关闭完成后检查暂存程序的 SHA-256 和 `--info`，原子安装后复核摘要。两份 Linux musl 发布程序在 Windows 交叉构建，核对 ELF 架构、无 INTERP 和 SHA-256。Linux x86_64 专用 SSH 主机验证了目录不可写、重试、首次部署、兼容复用和不兼容替换。无换行登录输出有模拟 SSH 覆盖。四目标工作流扩展了触发路径和 daemon 测试，打包前检查文件头和摘要。
- **V2**。真实 SSH 客户端检查旧 revision 冲突、断线期间的有序编号输出、工作区隔离、分离重开和空转退出。两个 GPUI 测试窗口通过独立登录共享同一 PTY，验证输出及标签同步，双方关窗后用空白状态重开仍恢复相同 ID。daemon 重启只保留布局，不保留旧终端 ID。
- **V3**。`cob-agent` 修正 Windows npm 的命令后缀优先级、批处理路径和引号。Windows 上 Codex 0.180.0 和 Claude Code 2.1.358 均已识别，启动时状态为 Idle，未观察到 OSC。Linux Claude Code 2.1.347 上报 Blocked 和一条 OSC 7501 记录，新客户端读回状态并以 Escape 响应待处理交互，`agent.seen` 后检查未读为假。另用独立脚本在真实 PTY 上逐字节核对 7501 查询应答。空闲观察窗口内 daemon 3 秒消耗 1 个时钟节拍，时钟频率 100 Hz，约占单核 0.33%。这是进程整体短时样本，不足以拆分屏幕采样开销，P2 保持现有频率。
- **V4**。`cob-fs`、`cob-server-core`、`cob-server-protocol` 与桌面 `server_backend.rs` 传递权限、非目录和版本冲突详情。Linux 实测回收站不可用时保留原件，可用时删除、同名恢复拒绝和撤销均通过。修复 daemon 的短空转 TTL 误删仍有效的传输记录，重启后按原 ID 完成上传和下载并核对内容。工作区显式关闭或分离过期仍清理记录。

### 复验

在 Windows GNU 项目环境中加载 `scripts/env.ps1`，将临时目录和 `COBDECK_STATE_DIR` 指向 `target` 下独立目录。全工作区 `cargo test --workspace --offline --locked --no-fail-fast -- --test-threads=3` 通过 1587 项，失败 0 项，按配置忽略 12 项。实机用例单独运行。`cargo fmt --all -- --check`、`scripts/check-layers.ps1`、`scripts/test-server-assets.ps1` 和 `git diff --check` 均通过。

实机用例默认忽略。SSH 测试通过运行环境传入 `COBDECK_REAL_SSH_HOST`、`COBDECK_REAL_SSH_USER`、`COBDECK_REAL_SSH_PASSWORD`、`COBDECK_REAL_SSH_KNOWN_HOSTS` 和 `COBDECK_REAL_SSH_BINARY`。端口变量为 `COBDECK_REAL_SSH_PORT`，默认 22。使用专用 Linux 非 root 账户、已验证的主机密钥文件和本地匹配的 Server 二进制。需要 `mktemp` 和 `flock`。只在新建的隔离目录部署，等待测试 daemon 释放锁后清理该目录。设置 `COBDECK_REAL_SSH_CLAUDE=1` 才启动远端 Claude，测试只对当前交互发送 Escape。单独设置 `COBDECK_TEST_AGENT` 为已安装的本机 CLI 名称以运行本地用例。

```sh
cargo test --locked -p cobdeck-server --test ssh_attach -- --ignored --exact isolated_ssh_acceptance --nocapture
cargo test --locked -p cobdeck --bin cobdeck -- --ignored --exact app::ssh_acceptance::isolated_ssh_windows --nocapture
cargo test --locked -p cobdeck-server --test session -- --ignored --exact installed_agent_discovery_and_attribution --nocapture
```

未验证 Linux aarch64 原生运行、macOS 两个目标、Windows 四目标发布包及原生桌面进程完整重启。OpenCode 未安装。未向真实 Agent 提交任务，完成后由未读转已读仍由状态机和终端测试覆盖。

## 66. 本地 Server 接入（2026-12-29）

桌面本地窗口由 `LocalHost` 管理独立子进程，SSH 窗口仍连接远端 daemon。两者通过 `cob-server-client` 使用相同的文件、搜索、Git、Chat、终端投影、Agent 事件和默认 Session 树。桌面负责窗口投影、输入、编辑缓冲、界面偏好及连接生命周期。工作区运行时位于 server，桌面已移除对 `cob-server-core` 的直接依赖。具体决策、数据回退和验收进度见 [本地迁移记录](LOCAL-SERVER-MIGRATION.md)，协议见 [Server API](SERVER-API.md)。
