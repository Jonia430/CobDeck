# CobDeck Server API · v1

## 本地接入与通用扩展

桌面启动 `cobdeck-server --local --state-dir <桌面状态根>`。子进程在 stdout 输出一行 JSON，含 `pid` 和 `endpoint`。父进程核对 PID，保留 stdin 直至退出。每个客户端都通过独立 IPC 连接执行握手，校验应用版本、`runtime.local.v1` 和 `tree`，然后检查健康状态。SSH 仍通过 `--attach` 桥接。两种连接使用相同的帧、事件订阅、`tree.*` 修订号与会话投影。

- `session.create` 可选 `control` 仅限本地 IPC，字段为 `endpoint`（回环地址）、`token`、`pane_id`、`exe`。禁止传入任意环境变量。凭据不写入布局。
- 探测到 `terminal.view.v1` 才调用 `terminal.view`，例如 `{"session_id":"…","action":{"type":"search","query":"cargo","limit":100}}`。动作包括 `scroll`、`scroll_to`、`search`、`copy_range`、`focus`、`cell_size`、`line_timestamps`、`frame_interval`、`hold_pty` 和 `hold_resize`。搜索结果带 generation，范围复制返回可选文本，均只回复请求方。字段见 [session.rs](../crates/cob-server-protocol/src/session.rs)。
- `files.open_parent` 为工作区外文件打开父目录句柄。`git.worktree.create` 使用 `GitBranchParams.name`。`git.show` 的 `allow_large` 可请求更大的提交详情，仍受协议帧上限约束。

## 方法导航

适用于 M4 的默认 Session。换 UI 时，先按下表选择入口，再按方法索引和字段表编解码。文中“在用”表示有当前调用或测试覆盖，“扩展”表示能力可探测、界面可能没有入口。二者均以握手结果为准。协议版本独立于应用版本。

| 操作 | 客户端与桌面入口 | 服务端实现 |
| --- | --- | --- |
| 登录、部署、探测 | [remote_server.rs](../apps/desktop/src/remote_server.rs)、[remote.rs](../apps/desktop/src/remote.rs)、[bootstrap](../crates/cob-server-bootstrap/src/lib.rs) | [main.rs](../apps/server/src/main.rs)、[transport.rs](../apps/server/src/transport.rs)、[host.rs](../crates/cob-server-core/src/host.rs) |
| 文件、搜索、传输、Git、事件 | [ServerFs](../apps/desktop/src/server_backend.rs)、[Backend](../apps/desktop/src/backend.rs)、[diff_pane.rs](../apps/desktop/src/diff_pane.rs)、[app.rs](../apps/desktop/src/app.rs) | [Core::call](../crates/cob-server-core/src/workspace.rs)、[files.rs](../crates/cob-server-core/src/files.rs)、[git.rs](../crates/cob-server-core/src/git.rs)、[search.rs](../crates/cob-server-core/src/search.rs) |
| 用户布局 | [session_tree.rs](../apps/desktop/src/app/session_tree.rs)、[layout_store.rs](../apps/desktop/src/layout_store.rs) | [SessionState](../crates/cob-server-core/src/manager.rs)、Core |
| 终端、Agent | [terminal_pane.rs](../apps/desktop/src/terminal_pane.rs)、[server_session.rs](../apps/desktop/src/server_session.rs) | [SessionHost](../crates/cob-server-core/src/sessions.rs)、[AgentHost](../crates/cob-server-core/src/agents.rs) |

## SSH 连接与会话保留

桌面端用登录用户的 SSH 控制连接执行 `pwd -P`，确定部署目录。`probe_target` 识别 Linux musl 或 macOS 的 x86_64 / aarch64。客户端探测 `~/.cobdeck/cobdeck-server-v<客户端版本>` 的 `--info`，核对版本、协议和平台。旧开发包可能与新包同版本却缺少 `runtime.split.v1`。此时如果有本地资源，客户端会比对 SHA-256，按需更换文件。

安装使用 `server/<target>/cobdeck-server`。SFTP 上传到唯一临时文件后先核对 SHA-256 和 `--info`，通过后原子替换，再复核目标文件的 SHA-256。登录输出在起始标记前被过滤，启动流等待上限为 15 秒、64 KiB。

支持 `runtime.split.v1` 时，同一 SSH 登录下有两个独立的 exec 通道，使用同一份可执行文件。每个进程有自己的锁、IPC 端点和状态目录。信任边界是 SSH 和登录用户的本地端点。工作区路径检查不能限制有权启动 Shell 的调用方。

| 进程 | 启动桥接参数 | 目录 | 负责的内容 |
| --- | --- | --- | --- |
| Session Host | `--attach-session-host` | `~/.cobdeck/host-v1` | 终端 PTY、Agent、Chat、工作区 ID 和布局。握手能力为 `runtime.sessionHost.v1` |
| 业务 Server | `--attach-service` | `~/.cobdeck/service` | 文件、搜索、Git、传输和文件事件。握手能力为 `runtime.service.v1` |

[客户端路由](../crates/cob-server-client/src/runtime.rs)将 `workspace.open` 交给 Session Host 分配 ID，再通过 `service.bindWorkspace` 把 ID 和规范路径绑定到业务 Server。更换业务 Server 时会重新绑定已打开的工作区，桌面重新订阅文件事件。终端和 Chat 仍使用原来的通道。断线后，Chat 面板用稳定的历史 ID 找回原有进程。另一个活跃连接不能消费该面板的消息或答复审批。

### 设置里的重新上传

1. 上传图标调用[更新流程](../apps/desktop/src/remote_server/runtime.rs)。上传或校验失败时保留现有进程。只有 SSH 可用时也能上传，然后重新部署。
2. 软更新先等待当前业务请求完成，再调用 `service.stop`。有其他业务连接、Git 写操作或未结束的传输时拒绝停止。新业务 Server 通过握手和健康检查后接回工作区。软更新不会结束 Session Host，两个进程的版本可以不同。
3. 如果接入失败，优先恢复先前的业务 Server。跨版本回退使用原版本文件，同版本回退依赖文件系统支持硬链接并成功保留 `service/last-good-server`。
4. 软更新失败才进入硬更新流程。`sessionHost.status` 返回进程 ID、连接数、运行中终端 ID 和 Chat 实例。无任务时自动继续，有任务时先列出影响范围并要求确认。客户端复核文件、连接和任务，并验证新业务 Server 能启动。`sessionHost.stop` 在唯一连接和任务快照仍相符时才通过持有的句柄结束托管会话。独立启动的外部进程不在清理范围内。
5. 旧版 `--attach` 单进程及其原有持久化目录保持独立。已由旧版持有的 PTY 无法在线迁移。直接 `--stdio` 仍可用于独立进程测试。

本地可运行 `cargo test -p cobdeck-server --test split_runtime` 验证真实进程。可选的 `isolated_ssh_session_host_update` 使用已信任的 SSH 配置和专属临时目录，验证上传失败、软更新、回退和硬更新。

## 协议握手

[Client::connect](../crates/cob-server-client/src/lib.rs) 接收异步流，命令子进程可用 `connect_command`。协议为 UTF-8 NDJSON，每行一帧，最大 16 MiB。桌面首次接入先用 `tree.attach` 同步布局，再按需 `workspace.open`，避免本地缓存重新打开服务端已分离的工作区。以下请求需依次等待 welcome 和 response，连接内请求 id 用 u64，不能重复使用尚未完成的 id。

```jsonl
{"type":"hello","protocol_version":1,"client_version":"ui-dev","capabilities":[]}
{"type":"request","id":1,"method":"host.info","params":{}}
{"type":"request","id":2,"method":"tree.attach","params":{"session_id":"default"}}
```

- welcome 返回 `protocol_version, server_version, platform, capabilities, heartbeat_interval_ms`。当前能力为 `health, echo, workspace, files, git, events, search, session, terminal, agent, chat, chat.account_usage, host, tree`。用 `Client::welcome` 核对。首帧版本不匹配应更换兼容资产。
- response 携带 `id` 和 `result` 或 `error`。连接级 error 携带 `error`。event 携带 `topic, seq, payload`。双向 ping / pong 回显 id，goodbye 结束连接。客户端用 `ping`、`close`、`is_closed` 管理。订阅推送先取 `event_receiver()`，再发起订阅或读取快照。
- 通用入口为 `request`、`request_typed<P,R>`、`request_with_timeout`。cancel 携带原请求 id，仅针对已登记任务。搜索和只读 Git 查询支持协作取消。Agent 探测可能继续执行并丢弃迟到结果。超时或断线后先查询状态，尤其避免重放终端输入、提交、推送和删除。具体分发见 [Connection](../apps/server/src/lib.rs)。
- 对仍在等待的 `git.status`、`git.diff`、`git.log`、`git.show`、`git.branches`，连接收到取消后立即回复一次 `cancelled`，丢弃迟到结果。断连也通知后台任务停止。gix 状态扫描使用中断标志，历史、引用和领先落后计数在遍历中检查取消，diff 在读取两侧和构建补丁之间检查，取消后跳过后续回退。已进入的系统 Git 调用（包括 show 和回退路径）、仓库发现、单次文件或对象读取、差异计算、补丁生成及序列化不能强制打断。收到回复时后台可能仍在完成当前步骤。
- 失败按 ProtocolError.code 分支。格式、握手和能力错误检查客户端版本与字段。权限或路径错误提示用户。冲突先读最新 etag 或 revision。心跳失败后重新握手，重建订阅，重新附着会话。完整错误码见字段表。
- 无权访问或只读文件系统返回 `permission_denied`，要求目录却遇到普通文件返回 `not_a_directory`。文件版本冲突返回 `conflict`，可携带 `file_revision` 表示磁盘当前版本。旧版 v1 响应可缺少该字段。客户端应重新读取并比较内容，不能按 `retryable` 自动强制覆盖。

远端 Git 写入（暂存、取消暂存、丢弃、提交、推送、创建/切换/删除分支）按进入同一 Core 队列的顺序串行执行，跨连接、跨仓库共享一个工作线程，最多另有 32 条等待。队列已满时新请求立即返回 `conflict`，本次请求未执行。排队中收到 cancel 会移除请求并返回 `cancelled`。连接销毁时清理其排队请求。工作线程接手后，取消不会中止写入，连接仍在时返回实际结果。超时或断线后应先核实仓库和远端状态。

对 DTO 含 idempotency_key 的文件写入、创建、改名、复制、删除、上传 begin/chunk/finish 和 Git 写操作，重试应使用原方法、相同参数和同一个键。键长 1–200 字节，不含控制字符。Core 缓存 256 个成功结果，超出缓存或重启后无法保证去重。

## RPC 索引

表中 `{}` 表示可传空对象，`Value` 表示 JSON 值，其他类型名对应下方字段表。客户端专用方法通常将点换为下划线，文件、Git 和搜索可直接按表使用 request_typed。

### 主机、工作区与布局

[Host 客户端](../crates/cob-server-client/src/host.rs) 提供 host_info、host_list_dirs、host_canonical_dir。登录后的 home 以 host.info 为准。目录请求使用绝对路径，list_dirs 只列直接子目录，限制 2000 项。workspace.open 以规范化根目录复用工作区。外部文件可用父目录打开工作区，再使用相对文件名。

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| health | {} | HealthResult |
| echo | Value | Value |
| host.info | {} | HostInfoResult |
| host.list_dirs | HostPathParams | HostListDirsResult |
| host.canonical_dir | HostPathParams | HostDirResult |
| workspace.open | OpenWorkspaceParams | WorkspaceInfo |
| workspace.list | {} | ListWorkspacesResult |
| workspace.close | CloseWorkspaceParams | CloseWorkspaceResult |
| tree.attach | TreeAttach | SessionSnapshot |
| tree.update | TreeUpdate | u64 |
| tree.renameWorkspace | TreeRename | bool |
| tree.detachWorkspace | CloseWorkspaceParams | bool |
| tree.retention | TreeRetention | bool |

树为 v1 扩展。Client 的 attach_tree、update_tree、rename_tree_workspace、detach_workspace、set_tree_retention 对应上述五项。仅支持 default。树级 session_id 表示用户 Session，session.* 使用的 session_id 则指单个终端。workspace.list 返回运行时注册表，UI 可见性取 tree.attach 中的 attached。分离后只推送工作区元数据，重新 workspace.open 恢复布局。关闭无布局工作区可释放运行时。

tree.update 提交完整工作区布局和该工作区 expected_revision，返回新工作区版本。叶节点与 panes 一一对应，终端引用需存活且唯一。删除引用可能关闭终端。冲突后废弃依赖旧版本的排队保存并重新取快照。桌面遇到未保存编辑器暂缓替换。服务端持久化 default.json，清除仅当前 daemon 有效的终端编号。工作区从分离、用户 Session 从最后连接断开计时，默认 7 天，tree.retention 要求正整数。回收时终止运行态，保留布局，最后一个 Session 过期可使 daemon 退出。客户端重启可重附着，daemon 重启需重建进程。

### 文件与搜索

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| files.list | ListFilesParams | FileListing |
| files.stat | FilePathParams | FileEntry |
| files.read | FilePathParams | FileContent |
| files.read_bytes | FilePathParams | FileBytes |
| files.write | WriteFileParams | FileWriteResult |
| files.create | CreateFileParams | FileEntry |
| files.rename | TransferFileParams | OperationResult |
| files.copy | TransferFileParams | OperationResult |
| files.delete | DeleteFileParams | DeleteFileResult |
| files.restore_trash | RestoreTrashParams | OperationResult |
| files.search | FilesSearchParams | FilesSearchResult |
| files.find | FilesFindParams | FilesFindResult |

使用工作区相对路径。files.read_bytes 内联上限 8 MiB，文本预览须检查 truncated。文本编辑保留 encoding、eol 和读入时 etag，保存传 expected_etag，仅在用户确认覆盖后用 force。回收不可用会返回 unsupported，不能静默改成永久删除。确认 recycled 为真后，撤销时传原 workspace_id 和 path。恢复遇到同名目标返回 `already_exists`，不覆盖现有文件。macOS 当前不支持通过 RPC 恢复。search 搜内容，find 找文件。options.limit 为 0 时不限匹配数量，另受文件数与时间预算约束，默认遵守 gitignore。

### 分块传输

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| files.upload.begin | UploadBeginParams | UploadBeginResult |
| files.upload.chunk | UploadChunkParams | UploadProgress |
| files.upload.status | UploadStatusParams | UploadStatusResult |
| files.upload.finish | UploadFinishParams | FileWriteResult |
| files.upload.cancel | UploadCancelParams | OperationResult |
| files.download.begin | DownloadBeginParams | DownloadBeginResult |
| files.download.chunk | DownloadChunkParams | FileChunk |
| files.download.status | DownloadStatusParams | DownloadStatusResult |
| files.download.finish | DownloadFinishParams | OperationResult |
| files.download.cancel | DownloadCancelParams | OperationResult |

Client 使用 upload_begin 等同名后缀方法，也有 upload_bytes、resume_upload、download_bytes、resume_download、resume_download_with_progress。分块最多 4 MiB，上传最多 4 GiB。传输按字节偏移，二进制数据使用 Base64。上传 begin 可在同一进程内用相同 idempotency_key 与参数重试。finish 核对声明长度并原子替换，cancel 清理临时状态。

使用同一状态目录重启服务后，客户端保留原传输 ID 并先查 status。上传从 received 继续。files.upload.status 的可选 prefix_sha1 是已接收前缀的 SHA-1 小写十六进制摘要。Client.resume_upload 收到该字段时校验前缀和声明长度，变化时返回 Conflict。旧服务端缺少该字段时沿用原有偏移检查。客户端需自行确认尚未上传的内容仍属于原文件。

下载保留 begin 返回的版本和本地连续前缀，从前缀长度继续。transferred 累计所有返回字节，可能包含重复范围，不能当作续传偏移。默认空闲 10 分钟（含停机时间）后过期。daemon 因会话空转而退出时，已附着工作区的未过期传输仍可在同一状态目录恢复。工作区关闭、过期、上传暂存损坏或重启时下载版本变化会使旧 ID 失效，收到 NotFound 后应重新 begin，丢弃旧下载前缀。

files.download.finish 保留范围下载语义，允许空范围、跳读和重复读取。服务端重新校验源文件版本，变化时返回 Conflict，可用 cancel 释放会话。成功只确认版本一致并结束会话，完整下载仍由客户端校验偏移和总长度。RPC 参数不变。

### Git

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| git.status | GitStatusParams | GitStatusResult |
| git.diff | GitDiffParams | GitDiffResult |
| git.log | GitLogParams | GitLogResult |
| git.show | GitShowParams | GitShowResult |
| git.branches | GitBranchesParams | GitBranchesResult |
| git.stage | GitPathsParams | OperationResult |
| git.unstage | GitPathsParams | OperationResult |
| git.discard | GitDiscardParams | OperationResult |
| git.commit | GitCommitParams | GitCommitResult |
| git.merge | GitIntegrationParams | OperationResult |
| git.rebase | GitIntegrationParams | OperationResult |
| git.cherry_pick | GitIntegrationParams | OperationResult |
| git.push | GitPushParams | OperationResult |
| git.push.status | GitPushParams（键必填） | GitPushStatus |
| git.branch.create | GitBranchParams | OperationResult |
| git.branch.switch | GitBranchParams | OperationResult |
| git.branch.delete | GitBranchDeleteParams | OperationResult |

只读查询复用 gix 等仓库实现，必要时调用系统 Git。patch 上限 2 MiB，留意截断字段。重命名保留原路径。写操作后重读状态。

**合并、变基与拣选**

- 三个方法均传 `workspace_id`、`action` 和可选的 `idempotency_key`。每一步用独立的键。旧服务端可能返回 `unknown_method`。
- `action=start` 必须提供 `target`，如 `topic` 或提交 ID。服务端解析为单个提交后执行。merge 合入当前分支，rebase 将当前分支变基到该提交，cherry_pick 拣选该提交。沿用主机 Git 的 hooks 和过滤器，关闭交互编辑。
- 返回 `conflict` 时先读 `git.status`。若 `operation` 为对应的 `merge`、`rebase` 或 `cherry-pick`，可编辑冲突文件并用 `git.stage` 暂存，再调用原方法传 `action=continue`，或用 `action=abort` 中止。这两步省略 `target`。变基可能多次暂停。若没有进行中的操作，检查工作树、钩子和主机配置后再试。
- 失败不缓存，断连后先核实 HEAD 与操作状态。中止作用于该工作树中当前同类操作，未绑定发起连接。暂不支持交互式变基、跳过提交或指定合并提交的主线父节点。

**Git 推送与重连**

- `git.push` 仍接受无键请求。需要进度和重连确认时，调用前保存唯一的 `idempotency_key`，用同一 `workspace_id` 和键轮询 `git.push.status`。旧服务端可能返回 `unknown_method`。
- `GitPushStatus` 包含 `phase: String` 和 `error: ProtocolError | null`。阶段可能跳过，依次可见 `connecting`、`enumerating`、`counting`、`compressing`、`writing`、`remote`。终态为 `succeeded`、`failed` 或 `unknown`。同一 daemon 保留最近 256 条带键执行记录。尚未执行、排队取消、淘汰或重启后可能返回 `not_found`，不能据此推断远端未更新。
- 使用服务端 Git 的 credential helper、AskPass 或 SSH agent。关闭终端输入，不通过 RPC 传密码、令牌或凭据提示。Git 子进程输出不写入服务端日志。鉴权失败返回 `permission_denied`，修复主机凭据后可用原键重试。分支拒绝返回 `conflict`。连接建立失败可按 `retryable` 退避重试。成功沿用写操作幂等缓存。
- 开始执行后断连不会撤销推送。单次 Git 进程限时 120 秒，超时或结果不明时返回 `internal`，状态为 `unknown`，不自动重试。成功表示 Git 已确认当次操作。若结果缺失或不明，先在主机上用 `git ls-remote <推送目标> refs/heads/<分支>` 核对预期提交，再决定是否重试。

### 终端与 Agent

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| session.create | SessionCreateParams | SessionCreateResult |
| session.list | {} | SessionListResult |
| session.attach | SessionAttachParams | SessionAttachResult |
| session.detach | SessionDetachParams | OperationResult |
| session.close | SessionCloseParams | OperationResult |
| session.input | SessionInputParams | OperationResult |
| session.resize | SessionResizeParams | OperationResult |
| session.ack | SessionAckParams | OperationResult |
| session.set_palette | SessionSetPaletteParams | OperationResult |
| terminal.snapshot | TerminalSnapshotParams | TerminalSnapshotResult |
| agent.discover | {} | AgentDiscoveryResult |
| agent.list | {} | AgentListResult |
| agent.snapshot | AgentSnapshotParams | AgentSnapshot |
| agent.respond | AgentRespondParams | AgentRespondResult |
| agent.seen | AgentSnapshotParams | OperationResult |
| agent.chat | ChatRequest | ChatReply |

[终端客户端](../crates/cob-server-client/src/session.rs) 提供 `session_*` 和 terminal_snapshot，以及 attach_session 返回的 AttachedSession。用 recv 处理更新，渲染 frame 后按已应用 seq 确认。重连传 generation、last_acked_seq，代次不符、缺少基线或超出保留窗口时以完整快照恢复。默认最多保留 256 个增量，尺寸改变可开启新代次。远端视图使用显式 resize，detach 保留 PTY，close 终止。SessionInput 按 kind 分为 bytes / pointer（data 为 Base64）和 text / paste（text 为字符串）。

[Agent 客户端](../crates/cob-server-client/src/agent.rs) 提供 `agent_*` 和 watch_agent。AgentWatch 先取得基线，再按终端 id 和 seq 接受更新。discover 按注册表检查安装状态。未知 Agent 仍可使用终端。program_status 允许多条记录，pending 按 interaction_id 回复，respond 使用有序 PTY 输入，已处理或未知交互不会重复写入。seen 清除 finished_unread。桌面交互由 Agent CLI 负责，respond 是扩展接口。

### Chat 会话和 Codex 额度

[Chat 协议](../crates/cob-server-protocol/src/chat.rs) 使用 `workspace_id` 和客户端生成的 `handle` 标识连接。服务端声明 `chat` 后，客户端依次使用 `open`、`send`、`read`、`close`。每次响应都可能包含事件，客户端需要处理 `events` 并检查 `closed`。

仅当服务端同时声明 `chat.account_usage` 时，才向已打开的 Codex 会话发送以下请求。将示例中的工作区和连接标识替换为实际值。

```json
{"workspace_id":"ws1","handle":"chat1","action":{"action":"send","input":{"type":"account_usage"}}}
```

服务端复用该会话的 Codex app-server，通过 `account/read` 判断登录方式，ChatGPT 登录时再查询 `account/rateLimits/read`。这两个请求不创建对话回合。结果以 `account_usage` 事件返回，可能需要后续 `read` 才能收到。普通 `usage` 事件仍表示该线程的 Token 用量。

- `usage.plan` 为套餐，`usage.windows` 包含周期分钟数 `minutes`、剩余百分比 `remaining_percent`、可选的 Unix 秒级重置时间 `resets_at`。`usage.credits` 为额外点数余额或 `unlimited`。缺少额度数据时不要假定额度耗尽。
- `usage.issue` 为空表示请求成功。其余值为 `api_key`、`signed_out`、`unsupported`、`timed_out` 或 `unavailable`。额度查询失败时仍可显示已读到的套餐并继续对话。账户邮箱、凭据和原始 RPC 错误不会随事件返回。

### 工作区订阅与全部推送

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| events.subscribe | SubscribeEventsParams | SubscribeEventsResult |
| events.unsubscribe | UnsubscribeEventsParams | UnsubscribeEventsResult |
| events.since | EventsSinceParams | EventsSinceResult |

每个工作区最多保留 256 条回放记录。日志满且新增 files.changed 后该主题超过 224 条时，优先淘汰最旧的文件事件。只订阅 Git 的客户端仍可回放保留的 Git 事件。若请求包含文件事件且 after_seq 早于已淘汰的最新文件事件，服务端返回 reset=true 和空事件列表。实时推送不受此配额影响。

Client 使用 subscribe_events、unsubscribe_events 或带 _topics 后缀的方法。空 topics 订阅全部或取消该工作区全部订阅。按工作区分别保存最后应用的 seq。lagged 后用 events.since(after_seq) 回补，reset 时重列目录并重查 Git。不同工作区、树、终端和 Agent 的序号分别维护。

| topic | payload | 处理 |
| --- | --- | --- |
| files.changed | FilesChangedPayload | 刷新变更路径，overflow 时重载已打开目录 |
| git.changed | GitChangedPayload | 刷新 Git 状态 |
| files.upload.progress | UploadProgressEvent | 按上传 id 更新进度 |
| files.download.progress | DownloadProgressEvent | 按下载 id 更新进度 |
| events.lagged | EventsLaggedPayload | 回补丢失事件 |
| tree.changed | SessionSnapshot | tree.attach 后按整树 revision 接受完整视图 |
| terminal.delta | TerminalDeltaEnvelope | 附着后按代次和连续序号应用 |
| terminal.snapshot | TerminalSnapshotEnvelope | 覆盖基线，恢复同步 |
| session.event | SessionEventEnvelope | 按 type 处理 exited、error、clipboard、bell、meta |
| agent.changed | AgentChangedEnvelope | 较新的完整快照允许跳号 |

## DTO 字段表

下列类型取自协议源码。Option 允许缺值，Vec 为数组，Value 为任意 JSON 值。具体省略字段与默认值见对应 serde 注解。布局内嵌 [cob-layout](../crates/cob-layout/src/lib.rs) 的 Layout，含 tabs、active_tab。各 tab 保存 id、title、root、active_pane、zoomed_pane。root 递归使用 leaf（pane_id）或 split（split_id、direction、ratio、first、second）。

### [通用、工作区、文件、传输、Git 和事件](../crates/cob-server-protocol/src/lib.rs)

| 类型 | 字段及类型或枚举值 |
| --- | --- |
| `PlatformInfo` | `os: String`, `arch: String` |
| `ServerInfo` | `server_version: String`, `protocol_version: u32`, `platform: PlatformInfo`, `capabilities: Vec<String>` |
| `ProtocolError` | `code: ErrorCode`, `message: String`, `retryable: Option<bool>`, `file_revision: Option<FileRevision>` |
| `FileRevision` | `current_etag: String`, `mtime: u64`, `size: u64` |
| `ErrorCode` | `malformed_frame`, `frame_too_large`, `unsupported_protocol`, `handshake_required`, `already_initialized`, `unknown_method`, `invalid_params`, `cancelled`, `already_running`, `heartbeat_timeout`, `not_found`, `already_exists`, `conflict`, `is_directory`, `not_a_directory`, `not_empty`, `too_large`, `permission_denied`, `unsupported`, `not_a_repository`, `internal` |
| `HealthResult` | `status: String`, `server_version: String`, `protocol_version: u32`, `platform: PlatformInfo`, `uptime_ms: u64` |
| `OpenWorkspaceParams` | `root: String` |
| `WorkspaceInfo` | `id: String`, `root: String`, `name: String`, `generation: u64` |
| `ListWorkspacesResult` | `workspaces: Vec<WorkspaceInfo>` |
| `CloseWorkspaceParams` | `workspace_id: String` |
| `CloseWorkspaceResult` | `closed: bool` |
| `FileKind` | `file`, `dir`, `symlink`, `other` |
| `FileEntry` | `name: String`, `path: String`, `kind: FileKind`, `size: Option<u64>`, `mtime: Option<u64>`, `has_children: bool` |
| `FileListing` | `workspace_id: String`, `path: String`, `entries: Vec<FileEntry>`, `truncated: bool` |
| `ListFilesParams` | `workspace_id: String`, `path: String`, `show_hidden: bool` |
| `FilePathParams` | `workspace_id: String`, `path: String` |
| `TextEncoding` | `utf8`, `utf8-bom`, `utf16-le`, `utf16-be` |
| `LineEnding` | `lf`, `crlf`, `cr` |
| `FileContent` | `workspace_id: String`, `path: String`, `etag: String`, `mtime: u64`, `size: u64`, `language: String`, `binary: bool`, `image: bool`, `truncated: bool`, `line_count: usize`, `encoding: TextEncoding`, `eol: LineEnding`, `text: String` |
| `FileBytes` | `workspace_id: String`, `path: String`, `etag: String`, `mtime: u64`, `size: u64`, `data: String` |
| `UploadBeginParams` | `workspace_id: String`, `path: String`, `size: Option<u64>`, `expected_etag: Option<String>`, `force: bool`, `idempotency_key: Option<String>` |
| `UploadBeginResult` | `upload_id: String`, `workspace_id: String`, `path: String`, `chunk_size: u32`, `size: Option<u64>` |
| `UploadChunkParams` | `upload_id: String`, `offset: u64`, `data: String`, `idempotency_key: Option<String>` |
| `UploadProgress` | `upload_id: String`, `received: u64` |
| `UploadStatusParams` | `upload_id: String` |
| `UploadStatusResult` | `upload_id: String`, `workspace_id: String`, `path: String`, `received: u64`, `chunk_size: u32`, `size: Option<u64>` |
| `UploadFinishParams` | `upload_id: String`, `idempotency_key: Option<String>` |
| `UploadCancelParams` | `upload_id: String` |
| `UploadEventState` | `started`, `progress`, `completed`, `cancelled` |
| `UploadProgressEvent` | `workspace_id: String`, `upload_id: String`, `path: String`, `state: UploadEventState`, `received: u64`, `size: Option<u64>` |
| `DownloadBeginParams` | `workspace_id: String`, `path: String` |
| `DownloadBeginResult` | `download_id: String`, `workspace_id: String`, `path: String`, `size: u64`, `mtime: u64`, `etag: String`, `chunk_size: u32` |
| `DownloadChunkParams` | `download_id: String`, `offset: u64`, `length: u32` |
| `FileChunk` | `download_id: String`, `offset: u64`, `data: String`, `eof: bool` |
| `DownloadStatusParams` | `download_id: String` |
| `DownloadStatusResult` | `download_id: String`, `workspace_id: String`, `path: String`, `transferred: u64`, `size: u64`, `chunk_size: u32` |
| `DownloadFinishParams` | `download_id: String` |
| `DownloadCancelParams` | `download_id: String` |
| `DownloadEventState` | `started`, `progress`, `completed`, `cancelled` |
| `DownloadProgressEvent` | `workspace_id: String`, `download_id: String`, `path: String`, `state: DownloadEventState`, `transferred: u64`, `size: u64` |
| `WriteFileParams` | `workspace_id: String`, `path: String`, `text: String`, `encoding: Option<TextEncoding>`, `eol: Option<LineEnding>`, `expected_etag: Option<String>`, `force: bool`, `idempotency_key: Option<String>` |
| `FileWriteResult` | `workspace_id: String`, `path: String`, `etag: String`, `mtime: u64`, `size: u64`, `line_count: usize` |
| `CreateKind` | `file`, `dir` |
| `CreateFileParams` | `workspace_id: String`, `path: String`, `kind: CreateKind`, `idempotency_key: Option<String>` |
| `TransferFileParams` | `workspace_id: String`, `from: String`, `to: String`, `idempotency_key: Option<String>` |
| `DeleteFileParams` | `workspace_id: String`, `path: String`, `recursive: bool`, `trash: bool`, `idempotency_key: Option<String>` |
| `DeleteFileResult` | `ok: bool`, `recycled: bool` |
| `RestoreTrashParams` | `workspace_id: String`, `path: String` |
| `OperationResult` | `ok: bool` |
| `SearchOptionsParams` | `case_sensitive: bool`, `regex: bool`, `whole_word: bool`, `smart_case: bool`, `hidden: bool`, `limit: usize`, `timeout_ms: u64`, `max_files: usize`, `exclude: Vec<String>`, `include: Vec<String>`, `preserve_case: bool`, `context_lines: usize`, `multiline: bool`, `use_gitignore: bool` |
| `FilesSearchParams` | `workspace_id: String`, `query: String`, `options: SearchOptionsParams` |
| `FilesFindParams` | `workspace_id: String`, `query: String`, `options: SearchOptionsParams` |
| `FileSearchHit` | `path: String`, `line: usize`, `column: usize`, `preview: String`, `match_start: usize`, `match_len: usize`, `start: usize`, `end: usize`, `context_before: Vec<String>`, `context_after: Vec<String>` |
| `FilesSearchResult` | `workspace_id: String`, `hits: Vec<FileSearchHit>`, `truncated: bool`, `timed_out: bool`, `files_scanned: usize`, `files_skipped: usize`, `elapsed_ms: u64` |
| `FileFindHit` | `path: String`, `name: String`, `kind: FileKind`, `score: i32` |
| `FilesFindResult` | `workspace_id: String`, `hits: Vec<FileFindHit>`, `truncated: bool`, `timed_out: bool` |
| `GitStatusParams` | `workspace_id: String` |
| `GitFileEntry` | `path: String`, `orig_path: Option<String>`, `index: char`, `worktree: char`, `staged: bool`, `unstaged: bool`, `kind: String`, `label: String` |
| `GitStatusResult` | `workspace_id: String`, `generation: u64`, `is_repo: bool`, `root: String`, `branch: String`, `upstream: Option<String>`, `ahead: u32`, `behind: u32`, `operation: String`, `files: Vec<GitFileEntry>`, `ignored: Vec<String>`, `error: Option<String>` |
| `GitDiffParams` | `workspace_id: String`, `path: String`, `orig_path: Option<String>`, `staged: bool` |
| `GitDiffResult` | `workspace_id: String`, `generation: u64`, `path: String`, `staged: bool`, `text: String`, `binary: bool`, `truncated: bool` |
| `GitLogParams` | `workspace_id: String`, `limit: u32` |
| `GitCommitEntry` | `hash: String`, `author: String`, `date: String`, `subject: String` |
| `GitLogResult` | `workspace_id: String`, `generation: u64`, `commits: Vec<GitCommitEntry>` |
| `GitShowParams` | `workspace_id: String`, `revision: String` |
| `GitShowResult` | `workspace_id: String`, `generation: u64`, `hash: String`, `author: String`, `date: String`, `message: String`, `patch: String`, `truncated: bool` |
| `GitBranchesParams` | `workspace_id: String` |
| `GitBranchEntry` | `name: String`, `current: bool`, `upstream: Option<String>`, `ahead: u32`, `behind: u32` |
| `GitBranchesResult` | `workspace_id: String`, `generation: u64`, `branches: Vec<GitBranchEntry>` |
| `GitPathsParams` | `workspace_id: String`, `paths: Vec<String>`, `all: bool`, `idempotency_key: Option<String>` |
| `GitDiscardParams` | `workspace_id: String`, `paths: Vec<String>`, `staged: bool`, `idempotency_key: Option<String>` |
| `GitCommitParams` | `workspace_id: String`, `message: String`, `amend: bool`, `all: bool`, `sign_off: bool`, `no_verify: bool`, `allow_empty: bool`, `idempotency_key: Option<String>` |
| `GitCommitResult` | `workspace_id: String`, `hash: String` |
| `GitPushParams` | `workspace_id: String`, `idempotency_key: Option<String>` |
| `GitBranchParams` | `workspace_id: String`, `name: String`, `idempotency_key: Option<String>` |
| `GitBranchDeleteParams` | `workspace_id: String`, `name: String`, `force: bool`, `idempotency_key: Option<String>` |
| `SubscribeEventsParams` | `workspace_id: String`, `topics: Vec<String>` |
| `SubscribeEventsResult` | `workspace_id: String`, `generation: u64`, `seq: u64` |
| `UnsubscribeEventsParams` | `workspace_id: String`, `topics: Vec<String>` |
| `UnsubscribeEventsResult` | `workspace_id: String`, `unsubscribed: bool`, `removed_topics: Vec<String>` |
| `EventsSinceParams` | `workspace_id: String`, `after_seq: u64`, `topics: Vec<String>` |
| `EventRecord` | `topic: String`, `seq: u64`, `payload: Value` |
| `EventsSinceResult` | `workspace_id: String`, `generation: u64`, `seq: u64`, `events: Vec<EventRecord>`, `reset: bool` |
| `FilesChangedPayload` | `workspace_id: String`, `generation: u64`, `paths: Vec<String>`, `tree_paths: Vec<String>`, `overflow: bool`, `git_changed: bool` |
| `GitChangedPayload` | `workspace_id: String`, `generation: u64` |
| `EventsLaggedPayload` | `workspace_id: String`, `dropped: u64`, `seq: u64` |

### [主机](../crates/cob-server-protocol/src/host.rs)

| 类型 | 字段及类型或枚举值 |
| --- | --- |
| `HostInfoResult` | `home: String` |
| `HostPathParams` | `path: String` |
| `HostDirEntry` | `name: String`, `path: String` |
| `HostListDirsResult` | `path: String`, `dirs: Vec<HostDirEntry>` |
| `HostDirResult` | `path: String` |

### [布局树](../crates/cob-server-protocol/src/tree.rs)

| 类型 | 字段及类型或枚举值 |
| --- | --- |
| `TreeRename` | `workspace_id: String`, `name: String` |
| `SessionSnapshot` | `session_id: String`, `revision: u64`, `idle_days: u32`, `workspaces: Vec<WorkspaceSnapshot>` |
| `WorkspaceSnapshot` | `id: String`, `root: String`, `name: String`, `attached: bool`, `last_active_at: u64`, `revision: u64`, `layout: Option<WorkspaceLayout>` |
| `TreeAttach` | `session_id: String` |
| `TreeUpdate` | `workspace_id: String`, `expected_revision: u64`, `layout: WorkspaceLayout` |
| `TreeRetention` | `idle_days: u32` |
| `PaneKind` | `terminal`, `editor`, `diff` |
| `ServerSessionIdentity` | `session_id: String`, `label: String` |
| `PaneRecord` | `kind: PaneKind`, `title: String`, `path: Option<String>`, `cwd: Option<String>`, `staged: Option<bool>`, `orig_path: Option<String>`, `comparison: bool`, `commit: Option<String>`, `external: bool`, `show_line_timestamps: bool`, `server_session: Option<ServerSessionIdentity>` |
| `WorkspaceLayout` | `layout: Layout`, `panes: BTreeMap<String, PaneRecord>` |

### [终端与帧](../crates/cob-server-protocol/src/session.rs)

| 类型 | 字段及类型或枚举值 |
| --- | --- |
| `SessionInfo` | `session_id: String`, `label: String`, `title: String`, `cwd: Option<String>`, `shell_pid: Option<u32>`, `cols: u16`, `rows: u16`, `running: bool`, `exit_code: Option<i32>`, `created_at: u64`, `attached: bool`, `last_active_at: u64`, `detached_since: Option<u64>` |
| `SessionCreateParams` | `cwd: Option<String>`, `label: Option<String>`, `cols: u16`, `rows: u16`, `scrollback: Option<usize>` |
| `SessionCreateResult` | `session: SessionInfo` |
| `SessionListResult` | `sessions: Vec<SessionInfo>` |
| `SessionAttachParams` | `session_id: String`, `last_acked_seq: Option<u64>`, `generation: Option<u64>` |
| `SessionAttachMode` | `snapshot`, `resume` |
| `SessionAttachResult` | `session: SessionInfo`, `mode: SessionAttachMode`, `snapshot: Option<TerminalFrame>`, `seq: u64`, `generation: u64`, `deltas: Vec<TerminalDeltaEnvelope>` |
| `TerminalDeltaEnvelope` | `session_id: String`, `generation: u64`, `seq: u64`, `delta: TerminalFrameDelta` |
| `SessionDetachParams` | `session_id: String` |
| `SessionCloseParams` | `session_id: String` |
| `SessionResizeParams` | `session_id: String`, `cols: u16`, `rows: u16` |
| `SessionAckParams` | `session_id: String`, `seq: u64` |
| `TerminalSnapshotParams` | `session_id: String` |
| `TerminalSnapshotResult` | `snapshot: TerminalFrame`, `seq: u64`, `generation: u64` |
| `TerminalSnapshotEnvelope` | `session_id: String`, `generation: u64`, `seq: u64`, `snapshot: TerminalFrame` |
| `SessionInput` | `bytes { data: String }`, `pointer { data: String }`, `text { text: String }`, `paste { text: String }` |
| `SessionInputParams` | `session_id: String`, `input: SessionInput` |
| `TerminalRgb` | `r: u8`, `g: u8`, `b: u8` |
| `TerminalPalette` | `ansi: [TerminalRgb; 16]`, `foreground: TerminalRgb`, `background: TerminalRgb`, `cursor: TerminalRgb`, `bright_foreground: TerminalRgb`, `dim_foreground: TerminalRgb`, `dim_background: TerminalRgb` |
| `SessionSetPaletteParams` | `session_id: String`, `palette: TerminalPalette` |
| `SessionEventEnvelope` | `session_id: String`, `event: SessionEventDto` |
| `SessionEventDto` | `exited { code: Option<i32> }`, `error { message: String }`, `clipboard { text: String }`, `bell`, `meta { title: String, cwd: Option<String> }` |
| `TerminalTimestamp` | `secs: i64`, `nanos: u32` |
| `TerminalCursorShape` | `block`, `underline`, `beam` |
| `TerminalCursor` | `col: u16`, `row: u16`, `shape: TerminalCursorShape`, `blinking: bool`, `visible: bool` |
| `TerminalMouseMode` | `off`, `click`, `drag`, `motion` |
| `TerminalModes` | `app_cursor: bool`, `bracketed_paste: bool`, `mouse_mode: TerminalMouseMode`, `sgr_mouse: bool`, `alternate_screen: bool`, `show_cursor: bool`, `focus_events: bool`, `kitty_keyboard: u8`, `win32_input: bool` |
| `TerminalStyle` | `bold: bool`, `italic: bool`, `underline: bool`, `underline_color: Option<TerminalRgb>`, `underline_color_cached: bool`, `strikeout: bool` |
| `TerminalCell` | `ch: char`, `zero: String`, `fg: TerminalRgb`, `bg: TerminalRgb`, `fg_cached: bool`, `bg_cached: bool`, `bg_default: bool`, `style: TerminalStyle`, `wide: bool`, `spacer: bool` |
| `TerminalHyperlink` | `index: u32`, `uri: String` |
| `TerminalFrame` | `cols: u16`, `rows: u16`, `cells: Vec<TerminalCell>`, `wrapped_rows: Vec<bool>`, `cursor: TerminalCursor`, `display_offset: usize`, `history_size: usize`, `modes: TerminalModes`, `generation: u64`, `hyperlinks: Vec<TerminalHyperlink>`, `row_timestamps: Vec<Option<TerminalTimestamp>>` |
| `TerminalCellUpdate` | `index: usize`, `cell: TerminalCell` |
| `TerminalFrameDelta` | `from_generation: u64`, `to_generation: u64`, `cells: Vec<TerminalCellUpdate>`, `wrapped_rows: Option<Vec<bool>>`, `cursor: Option<TerminalCursor>`, `display_offset: Option<usize>`, `history_size: Option<usize>`, `modes: Option<TerminalModes>`, `hyperlinks: Option<Vec<TerminalHyperlink>>`, `row_timestamps: Option<Vec<Option<TerminalTimestamp>>>` |

### [Agent](../crates/cob-server-protocol/src/agent.rs)

| 类型 | 字段及类型或枚举值 |
| --- | --- |
| `AgentStatusDto` | `starting`, `unknown`, `working`, `thinking`, `waiting`, `blocked`, `idle`, `exited`, `error` |
| `ProgramStateDto` | `idle`, `working`, `done`, `blocked`, `error` |
| `ProgramStatusRecord` | `id: String`, `state: ProgramStateDto`, `kind: Option<String>`, `progress: Option<u8>`, `app: Option<String>`, `title: Option<String>`, `msg: Option<String>` |
| `AgentIdentity` | `id: String`, `name: Option<String>`, `version: Option<String>` |
| `PendingInteraction` | `id: String`, `kind: String`, `prompt: String`, `created_seq: u64` |
| `AgentSnapshot` | `session_id: String`, `seq: u64`, `status: AgentStatusDto`, `agent: Option<AgentIdentity>`, `title: Option<String>`, `task: Option<String>`, `cwd: Option<String>`, `exit_code: Option<i32>`, `running: bool`, `finished_unread: bool`, `pending: Vec<PendingInteraction>`, `program_status: Vec<ProgramStatusRecord>` |
| `AgentListResult` | `agents: Vec<AgentSnapshot>` |
| `AgentHealthDto` | `ok`, `missing`, `probe_failed` |
| `AgentDiscoveryEntry` | `id: String`, `installed: bool`, `path: Option<String>`, `version: Option<String>`, `health: AgentHealthDto` |
| `AgentDiscoveryResult` | `agents: Vec<AgentDiscoveryEntry>` |
| `AgentSnapshotParams` | `session_id: String` |
| `AgentRespondParams` | `session_id: String`, `interaction_id: String`, `input: SessionInput` |
| `AgentRespondResult` | `snapshot: AgentSnapshot` |
| `AgentChangedEnvelope` | `session_id: String`, `seq: u64`, `snapshot: AgentSnapshot` |
