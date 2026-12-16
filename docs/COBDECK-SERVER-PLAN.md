# CobDeck Server 长期方案（草案）

> 状态：**方向记录，尚未实现**（2026-12-16）。  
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
- 升级不在运行中的二进制上原地覆盖，而是上传新文件名、校验、启动新版本，再完成会话/状态交接和旧版本退出。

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

## 4. 职责边界

| 层 | 负责 | 不负责 |
| --- | --- | --- |
| 桌面端 | 窗口、渲染、输入/IME、主题、本地偏好、连接与升级 UX | 远端工作区状态、远端进程生命周期 |
| SSH 层 | 认证、加密传输、上传/启动 server、必要时承载字节通道 | 文件、Git、终端、Agent 等业务语义 |
| `cobdeck-server` | 工作区文件与事件、Git/gix、PTY、会话、Agent 状态和任务、搜索与探测 | 桌面端视觉和本地设置 |

原则：

- 每个领域只有一个权威状态来源，不能桌面端和 server 各维护一份 watcher 或 Git 状态。
- 桌面端看到的是 server 提供的类型化快照和增量，不直接解释底层命令输出。
- 本地工作区在长期可以复用同一核心接口；第一阶段先以远程 server 为目标，不强求马上拆出本地 daemon。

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
2. **升级时的运行中会话**：旧 server 上的 PTY/Agent 如何交接给新版本，需要明确是排空、双版本并存还是只允许空闲升级。
3. **安全问题**：上传文件的校验、`~/.cobdeck` 权限、SSH 复用、避免任意远程命令执行面。
4. **状态一致性**：server 重启、协议断线、重复请求、事件乱序和缓存失效。
5. **`gix` 与 Git CLI 行为差异**：必须用仓库级兼容测试覆盖 hooks、filters、LFS、submodule 和异常仓库。
6. **资源控制**：大量 PTY、文件 watcher、Agent 和 diff 任务下的内存、文件描述符和日志上限。

## 10. 下一步

实现前优先确定四件事：

1. 协议消息模型和编码方式；
2. `cobdeck-server` 的构建目标矩阵与上传/校验流程；
3. 首个迁移域先做“文件 + Git”还是先做“PTY + 会话”；
4. 单实例、版本升级和会话恢复的边界。

建议第一个落地切片先完成 **bootstrap + health + 文件/Git 只读能力**，用它验证版本上传、协议和重连骨架；随后再迁 PTY/会话和 Agent 生命周期。
