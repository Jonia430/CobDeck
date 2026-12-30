# CobDeck 桌面交互与状态

本文按用户动作记录默认 Session 首版。源码路径以 [apps/desktop/src](../apps/desktop/src/) 为根，函数名可直接检索。表中记录现有菜单和限制，包括仍需统一的地方。迁移 UI 时，先按目标计算动作和可用性，每个界面只维护一份有序菜单，不能执行的动作置灰。

## 1. 窗口、主机、工作区

### 打开和切换

1. 在「新建工作区」选择本机或 SSH 服务器。切换选择或取消时保留当前工作区。最近打开默认显示全部主机，也可只看所选主机。点击记录按账号和目录定位工作区。本地可选文件夹或输入目录。远端输入框用 `host.list_dirs` 提供目录建议，用 `host.canonical_dir` 校验根目录。裸 `~` 和 `~/` 以 Server 报告的 home 展开。校验失败保留输入并提示错误。
2. 同一主机下已有的根目录复用工作区。激活时切换当前 Space，恢复该工作区的活动标签、窗格及焦点，按需启动终端和文件读取。切换主机或工作区时取消旧搜索，文件监听事件按工作区和代次过滤，避免旧结果覆盖新面板。
3. 侧栏可拖动工作区调整顺序、移入分组或移回顶层。折叠主机隐藏所属工作区，折叠分组保留组内顺序。移到新窗口要转移工作区的显示归属，清理原窗口对应停靠状态。
4. 关闭工作区前检查未保存编辑器，有修改时要求先保存或关闭。没有远端树时至少保留一个打开的可见工作区。关闭前写布局，远端调用 `tree.detachWorkspace`，其他连接到同一默认 Session 的客户端也会收到变更。最后一个远端工作区分离后可处于无活动工作区状态。重新打开通过 `workspace.open` 恢复。
5. 删除工作区需要确认。移除桌面登记和布局缓存，清理可定位的终端会话及延迟加载的会话编号。工作目录中的文件保留。当前 `remove_workspace_now` 没有服务端永久删除树节点的 RPC，同一远端记录仍可能随快照重新出现。

入口见 [app/workspace_picker.rs](../apps/desktop/src/app/workspace_picker.rs) 的 `open_add_workspace`、`open_workspace_path` 和 [app.rs](../apps/desktop/src/app.rs) 的 `activate_workspace`、`close_workspace`、`request_remove_workspace`、`remove_workspace_now`、`pop_out_workspace`。

### 侧栏菜单和会话列表

| 目标 | 现有操作与条件 |
|---|---|
| 工作区空白区域 | 新建工作区、新建分组，与工作区标题栏 `+` 共用菜单 |
| 主机行 | 新建工作区、新建分组、重新连接、断开连接、关闭所有工作区、移动到新窗口。操作按主机 ID 路由。本机禁用断开连接 |
| 分组行 | 重命名分组、在组内新建工作区、解散分组 |
| 工作区行 | 显示终端、重命名、新建分组并移入、移入其他已有分组、移出分组、移动到新窗口、打开或关闭工作区、删除工作区。当前分组不列为移入目标，已入组才显示移出。移动到新窗口和删除都要求可见工作区数大于一 |
| 会话区域设置 | 显示终端、显示主机全部会话。前者纳入普通终端，后者扩大到当前主机的工作区 |
| 会话行 | 关闭会话，显式确认后结束目标终端 |

会话行用工作区 ID 和窗格 ID 定位。点击会话会跳到所属工作区、标签和窗格；默认排序支持拖动，优先级排序按状态指示灯排列。Agent 状态来自会话元数据，远端通过 AgentWatch 更新。完成未读标志由查看动作触发确认。交互回复留在终端里的 Agent CLI。

核对 `workspace_area_menu`、`session_workspace_ids`、`activate_session_pane`、`close_session_pane`、`sync_workspace_session_orders` 和 [server_session.rs](../apps/desktop/src/server_session.rs)。

### SSH 连接与保存的主机

- 在「新建工作区」的主机下拉菜单中选已存主机，或通过「添加 SSH 服务器…」输入主机、端口、用户，选择密码、密钥及可选口令或一键登录。端口解析失败回落到 22。信任新主机选项控制是否接纳未知主机密钥。可返回编辑表单，删除已存记录需确认。
- 同一账号的握手排队。连接使用 `connect_control`，30 秒连接超时，不申请 shell PTY。bootstrap 在 6 秒内通过 `pwd -P` 解析登录目录。登录成功后，同主机工作区共享一次 Server 部署和握手。
- 新窗格和保存过的终端都先等待 Server。首次连接先读取默认会话树，再按服务端布局打开工作区、恢复可见窗格。部署或握手失败时，激活的窗格才会打开普通 SSH 终端。文件和 Git 仍需 Server。Server 已连接但拒绝工作区时，窗格显示错误并提供重试。
- 普通 SSH 终端无法跨断线恢复。重试成功时保留已打开或正在连接的 SSH 窗格和已有输入，保存的 Server 会话标识也会保留。关闭回退窗格后，再激活工作区可重新接入服务端布局。
- 成功登录后按主机、端口和用户更新记录，按更新时间降序展示，同时间按主机、用户排序。编辑通过回填表单再连接完成，改变身份字段可能产生另一条记录。忘记登录记录只处理保存的数据。可用的系统秘密存储负责保护密码和密钥口令，当前 Windows 使用 DPAPI；不可用时跳过保存。界面与日志应避免输出秘密。
- 同一 SSH 账号的工作区共用连接。断线后重连，使用新客户端重建订阅与会话投影。恢复失败时保留错误或重连入口。

入口见 `app.rs` 的 `open_ssh_form`、`fill_saved_ssh`、`connect_ssh`、`request_forget_saved_ssh`，以及 [connections.rs](../apps/desktop/src/connections.rs)、[remote.rs](../apps/desktop/src/remote.rs)、[remote_server.rs](../apps/desktop/src/remote_server.rs)。

## 2. Panel、标签和窗格

### 布局与拖放

| 用户操作 | 结果 |
|---|---|
| 新建终端 | 默认标签名使用最小空闲编号，新标签放在同类标签之后。点击标签恢复其活动窗格，前后切换可首尾循环 |
| 在标签栏拖动 | 目标插入线显示放置位置，依拖动方向放在目标前后，拖到尾部可移到末端 |
| 把另一标签拖入当前布局 | 在当前工作区按窗格矩形命中目标，找不到直接命中时取最近中心，按最近边缘显示左、右、上、下停靠预览。缩放时以可见窗格为目标；来源等于当前标签或已不存在时拒绝 |
| 拖动窗格标题 | 在停靠区按目标分区重新排列。拖到标签栏可拆成独立标签，单窗格来源保留原标签名，多窗格来源取窗格标题。这里的跨区移动限于当前布局，不提供跨主机迁移 |
| 向右或向下分屏 | 创建终端并更新递归分屏树，拖分隔条改变比例。同轴连续分屏可以平铺渲染。最大化窗格暂时隐藏兄弟窗格，还原后沿用原布局 |
| 关闭窗格或标签 | 先检查编辑器修改和运行中的终端，按风险确认，取消时保留原布局。显式关闭远端终端结束对应服务端会话。退出应用先保存布局，再脱离远端投影 |

标签菜单按顺序为新建终端、重命名、关闭标签、关闭左侧、关闭右侧、全部关闭、关闭所有文件。重命名需要有效目标，左右关闭要求对应侧有标签，全部关闭要求有标签，关闭所有文件要求存在已打开文件。核对 `app.rs` 中 `active_target` 及 `close_tabs_left/right`，菜单动作以活动目标为准。

窗格菜单依次提供重命名、显示行时间、向右分屏、向下分屏、打开工作区、切换窗格缩放、关闭窗格。打开工作区依赖终端报告可用绝对目录。当前 `populate` 在延迟连接占位窗格省略行时间、分屏和打开工作区，缩放项受 `include_zoom` 控制。此处及侧栏分组动态项仍存在按上下文省略的行为，迁移时需要对照统一菜单约束检查。

源码见 [pane_dock.rs](../apps/desktop/src/pane_dock.rs) 的 `populate`、`attach_pane_drag`，以及 `app.rs` 的 `compute_tab_layout_drop`、`drop_tab_into_pane`、`detach_pane_into_new_tab`、`split_pane`、`activate_pane`、`focus_active_tab`、`close_risk_for_tabs`。

### 终端生命周期

本地终端在桌面进程内管理，恢复布局时重新启动。远端等工作区后端就绪后再创建或附着；恢复时非活动终端可先显示占位，点击再连接。运行时重连用会话编号和续传状态请求增量，缺少基线时读快照。桌面重启从持久布局恢复身份；过期编号返回 NotFound 时清理旧引用并仅尝试一次新建。布局文件不能恢复已结束的 OS 进程。

默认远端 Session 的工作区分离后保留元数据并隐藏布局。工作区从分离开始计时，整个 Session 从最后一个连接断开开始计时。默认保留 7 天，回收释放运行态并保留磁盘布局。终端编号仅在当前 daemon 内有效。参见 [terminal_pane.rs](../apps/desktop/src/terminal_pane.rs)、`server_session.rs`、[服务端回收入口](../crates/cob-server-core/src/workspace.rs) 的 `reap_sessions`。

### 常用默认键位

| 动作 | 键位 |
|---|---|
| 命令面板、设置 | Ctrl+Shift+P、Ctrl+, |
| 新建、关闭、上一个、下一个标签 | Ctrl+Shift+T、Ctrl+Shift+W、Ctrl+←、Ctrl+→ |
| 向右、向下分屏，关闭窗格 | Ctrl+Shift+→、Ctrl+Shift+↓、Ctrl+Shift+X |
| 上一、下一窗格，切换最大化 | Ctrl+Alt+←、Ctrl+Alt+→、Ctrl+M |
| 从窗格打开工作区、显示行时间 | Ctrl+Shift+O、Ctrl+Alt+T |
| 侧栏、工具区、刷新 | Ctrl+Shift+B、Ctrl+Shift+E、Ctrl+Shift+R |
| 保存、Markdown 预览 | Ctrl+S、Ctrl+Shift+V |
| 终端复制、粘贴 | Ctrl+Shift+C、Ctrl+V |

按焦点和当前设置派发。键位默认值、旧配置迁移和状态路径见 [prefs.rs](../apps/desktop/src/prefs.rs)。

## 3. Files、搜索、编辑与 Git

### 文件树和右键菜单

展开目录按需加载子项。单选、多选及范围选择保留路径集合。右击已选项使用当前选择，右击未选项只操作命中项，根行与空白区域以工作区为目标。新建和粘贴的目的地取命中目录、文件的父目录或工作区根。

| 菜单顺序 | 可用条件 |
|---|---|
| 新建文件、新建目录 | 使用上述目标目录 |
| 剪切、复制 | 有非根目标；多选显示数量 |
| 粘贴 | 内部剪贴板非空，工作区 ID 与本地或远端类型匹配 |
| 对比选中 | 有有效的双文件选择，右击未选中项时禁用 |
| 重命名 | 恰好一个非根目标 |
| 复制路径、复制相对路径 | 绝对路径支持根或单项；相对路径要求单个非根目标 |
| 打开文件位置 | 仅本地根或单项 |
| 删除 | 至少一个非根目标 |
| 刷新、显示隐藏文件 | 刷新目标目录或整树，隐藏文件开关显示当前勾选状态 |

复制遇重名尝试 copy、copy 2 等候选名，剪切移动遇冲突应报错。重命名和删除后同步选择及受影响的路径。删除前按后端回收能力选择确认文案。移入回收站可凭记录撤销，永久删除无法撤销。请求回收而后端返回 Unsupported 时保留文件，不自动改为永久删除。

核对 [tool_panel.rs](../apps/desktop/src/tool_panel.rs) 的 `FilesMenuContext::menu`、`comparison_paths_for_target`、`file_path_copy_enabled`，以及 `app.rs` 的 `unique_copy_destination`、`confirm_delete_dialog`、`undo_file_op` 和 [file_ops.rs](../apps/desktop/src/file_ops.rs)。

### 搜索、预览和编辑器

- 文件名搜索和内容搜索分别构造选项，输入变化后延迟发起。内容搜索默认遵循 Git 忽略规则。新查询清除旧结果，取消或切换工作区后丢弃过期结果。点击命中项打开文件并定位相应位置。
- 文件和差异预览按类型复用可替换的单窗格标签。固定后保留，未固定预览不写入持久布局。图片和 Markdown 有独立查看或预览路径。远端编辑器和差异在等待后端时保留原始类型及路径。
- 保存携带原始版本信息和编码。自动保存支持关闭、延迟、焦点变化、窗口失焦。只读、保存中、内容未变或已冲突时跳过自动保存。外部变更与本地修改冲突时保留编辑内容，用户可重新加载或明确强制写入。保存失败时不能按成功路径完成关闭。
- Git 面板支持列表与树形、刷新文件树与 Git、查看状态、提交历史与差异、暂存、取消暂存、丢弃、提交和推送。丢弃远端重命名时还需保护原路径。取消请求不保证已开始的 Git 操作回滚，按后续刷新确认仓库状态。

核对 `app.rs` 的 `run_search`、`apply_search_result`、`place_file_tab`、`save_active_editor`，以及 [search_model.rs](../apps/desktop/src/search_model.rs)、[editor.rs](../apps/desktop/src/editor.rs) 的 `finish_save`、[diff_pane.rs](../apps/desktop/src/diff_pane.rs)、[backend/git.rs](../apps/desktop/src/backend/git.rs)。

### 本地和远端的边界

[backend.rs](../apps/desktop/src/backend.rs) 暴露 Local 与 Server 两条路径。本地 NativeWorkspace 在进程内访问文件与 Git。远端 [server_backend.rs](../apps/desktop/src/server_backend.rs) 通过客户端请求 Server，工作区内操作传相对路径，外部文件以父目录打开工作区。文件与 Git 变更通过 [server_events.rs](../apps/desktop/src/server_events.rs) 推送，丢失事件时回补或全量刷新。SFTP 仅用于部署环节，桌面没有独立 SFTP 工作区菜单。

## 4. 持久化与恢复顺序

| 存储 | 恢复语义 |
|---|---|
| `last-session.json` | 记录窗口主机顺序与活动主机。兼容旧版 `local` 与 `remote`。优先恢复活动主机，其他 SSH 主机按需连接 |
| `ssh-sessions.json` | SSH 历史和受保护的认证数据，独立于窗口模式 |
| `workspaces.json` | 当前作用域工作区、分组、顺序、关闭和激活状态。远端按主机身份隔离 |
| `recents.json` | 按主机保存最近十条目录及访问时间。历史记录缺失时从现有列表初始化。全局列表按时间合并。忘记记录不删除工作区 |
| `layouts.json` | 保存标签顺序、活动项、分屏比例、窗格类型及恢复身份。本地按此恢复，远端以服务端布局为准。损坏时可重建默认布局，工作区清单保持独立 |
| Server 的 `sessions_dir()/default.json` | 默认 Session 的共享工作区树和保留配置。持久化布局与运行中终端分开 |
| `prefs.json` | 主题、快捷键、自动保存、会话保留天数等偏好 |

启动先恢复窗口及主机，再定位相应工作区。远端通过 `tree.attach` 获取快照，按根目录映射客户端工作区。布局按工作区版本提交，冲突后使该工作区被拒的后续写入失效并重新获取快照。收到其他客户端的布局变更时，如本机有未保存编辑器则暂缓替换，在保存或放弃修改后重新拉取。避免把未保存文本当成可跨客户端复制的布局数据。

入口见 [last_session.rs](../apps/desktop/src/last_session.rs)、[layout_store.rs](../apps/desktop/src/layout_store.rs)、[app/session_tree.rs](../apps/desktop/src/app/session_tree.rs) 的 `drive`、`project_tree`，以及 `app.rs` 的 `load_recent_workspaces_for_scope`、`persisted_layout_without_preview_tabs`。
