# CobDeck desktop

CobDeck 1.0 的第一版实现：**真实**的本地终端工作区，界面全部由 gpui-kit 组件搭建，数据来自现有的 `cob-*` crate，不再使用 demo 的 mock 数据。

从 2026-12-13 起，`apps/desktop` 是仓库唯一的桌面应用实现；0.x 的最后状态保存在 `cobdeck-v0.1` 分支。

## 运行

```powershell
.\scripts\dev.ps1                    # 增量编译并启动（状态写到 target\debug\.cobdeck）
.\scripts\dev.ps1 -Release           # release 编译并启动
.\scripts\dev.ps1 -NoBuild           # 启动上一次的二进制
.\scripts\build.ps1 -Release         # 构建桌面与本地 server
.\scripts\build.ps1 -Release -Package # 构建便携目录和 ZIP
```

直接用 Cargo 时先运行 `cargo build -p cobdeck -p cobdeck-server --bins`。开发版从桌面程序同目录启动 server。便携包与安装版使用 `server/local/<版本>/cobdeck-server.exe` 和对应的 `.sha256`、`conpty.dll`、`OpenConsole.exe`。校验或连接失败时检查版本、包是否完整及状态根下的 `local-server/logs/server.log`。

也可以直接运行 `target\debug\cobdeck.exe`。0.2.0 和 0.1 一样，把状态写到
EXE 同目录的 `.cobdeck`；仓库构建默认是 `target\debug\.cobdeck`。
`COBDECK_STATE_DIR` 可覆盖该位置。

启动时如果检测到 0.1 的 `state.json` 或旧格式 `layouts.json`，`legacy_migration`
会把工作区、终端标签、分屏、活动 pane、终端标题和 cwd 导入 0.2 使用的
`workspaces.json` / `layouts.json`。主题、字体、快捷键等其他 0.1 设置不解析。
旧的工作区与布局 JSON 先备份到
`.cobdeck\legacy-v0.1-backup\`；导入标记存在后不再重复执行。远程主机的
`remote/<user>@<host>-<port>/` 也按同一规则导入。

## 本地与 SSH 工作区

桌面在第一次打开本地工作区时启动独立 server，最后随桌面退出。各窗口用独立 IPC 连接共享该进程。文件、搜索、Git、Chat、终端和 Agent 与 SSH 工作区共用同一套 RPC 与事件订阅。连接中断后桌面会尝试重连，脏编辑器保留原文和保存冲突检查。server 进程退出会结束其 shell。

首次启动时，server 读取旧工作区和布局，备份到 `local-server/state/migration-v1/`。工作区和标签树以 `local-server/state/sessions/default.json` 为准。`local-ui/workspaces.json` 保存侧栏排序、分组与选择，`local-ui/layouts.json` 仅保存 Dock，命令历史沿用 `history/local.json`。回退步骤见 [迁移说明](../../docs/LOCAL-SERVER-MIGRATION.md)。

## 第一版已经实现

| 区域 | 实现 |
|------|------|
| 终端/分屏 | server 持有 PTY 和终端内核；`cob-layout` 递归 pane 树支持左/右/上/下分屏、关闭、拖动分隔条、标题区拖动交换和 zoom；不可变 `Frame` 渲染与终端交互（`cob-term-gpui`） |
| 输入 | 普通按键、方向键/功能键、IME 提交（走 `ElementInputHandler`）、Tab/Shift+Tab 交给 shell 补全、可配置终端控制键（默认 Ctrl+Shift+C 复制、Ctrl+V 粘贴，Ctrl+A/E/U/K/W/R/L/Y 交给 readline/PSReadLine）、命令历史后缀提示（右箭头接受）、滚轮回滚 / alternate-screen 滚轮、FILES 行拖入终端插入绝对路径（本地/SSH 各自引号） |
| 工作区 / 会话 | 本地与 SSH 目录可在同一窗口打开、切换，各主机通过独立的 Session 树持久化；新安装默认打开用户主目录（`~`），不跟随启动目录；右键重命名/删除/分组/移动到新窗口，并可勾选“显示终端”（按工作区持久化）；分组行可展开、新建工作区与解散；只有本地工作区时隐藏主机行。左侧另有 kit `SidebarGroup` 会话区，用 kit `v_resizable` 与工作区区分隔并可上下拖动；工作区可在左侧高度的 10%–90% 之间调整，默认 50%，比例写入 `prefs.json`。会话区默认只显示 Agent session，右键可切换当前工作区/全部会话；标题栏的排序组件在稳定的默认/手动顺序与按状态灯优先级自动排序之间切换，默认顺序下可拖动调整；session 行右键只提供“关闭会话” |
| SSH / 远程 | 从「新建工作区」选择已保存的主机，或添加 SSH 服务器。支持密码、私钥、OneKey 与主机密钥确认。仅在打开工作区时激活目标主机。后台主机保留终端和编辑器，离线主机可通过点击工作区重连。重启后恢复主机顺序和上次活动主机，其余 SSH 主机按需重连。 |
| 最近打开 | 默认展示全部主机，也可以只看弹窗当前选择的主机。范围保存在 `recent_current_host_only`。按项目名、目录或主机搜索，点击记录直接打开对应主机上的目录。每台主机各保留十条，记录带访问时间，旧记录保留原来的相对顺序。 |
| 标签页 | 新建 / 关闭 / 切换 / 重命名；终端标签默认取最低未占用数字（`1`、`2`…，与 0.x 一致），文件标签仍显示文件名；拖动标签换位（复用 KIT `Tab` 的 `on_drag` / `on_drop`，拖到尾部空白移到末尾）；关闭标签会结束对应 shell；本地进程退出后可“重新启动”，SSH 断线时终端显示断线提示，连续按两次 Enter 可用原配置重连 |
| FILES / 右侧面板 | 顶部在 FILES 和 GIT 之间切换。FILES 标题显示项目名，下面直接列出项目内容。点击放大镜可在原位搜索，拖动面板左边缘可调整宽度。 |
| FILES 操作 | 右键新建文件/目录、复制/剪切/粘贴、重命名、复制路径、复制相对路径、打开文件位置（本地）、删除；选中文件或目录支持 `Ctrl+C` / `Ctrl+X` / `Ctrl+V` / `Del`；拖放移动、`Ctrl` 拖放复制；本机优先回收站，远程/不可回收时确认永久删除；最近 20 条操作可撤销；目标下有脏缓冲时拒绝删除/撤销 |
| 工作区搜索 | `Ctrl+Alt+P` 搜文件名，`Ctrl+Shift+F` 搜内容。输入后自动查找，↑ / ↓ 选择，Enter 打开，Esc 清空，再按 Esc 返回文件树。可在快捷键设置中更改入口。 |
| GIT | 真实 `cob-git` 状态：分支、ahead/behind、“已暂存 / 更改”两段、“暂存全部”、 “取消暂存全部”、刷新；提交信息框（Enter 提交）、“提交 / 提交并推送”，失败保留消息；提交图行可点击打开只读提交详情（元数据与完整 patch） |
| 多窗口状态 | 共享树按 revision 提交，冲突时重新拉取快照；“移动到新窗口”交接活的终端与编辑器 |
| diff | 直接使用 gpui-kit `diff::{Diff, DiffState}` 只读组件：原生文件头（名称/状态/+/−）、文件折叠、上下文展开、行选区与复制、键盘滚动；点击 GIT 行打开对应侧。1.0 暂不提供 hunk 暂存/取消暂存/丢弃/撤销（2026-12-04 决定先看原生效果），暂存全部与提交仍在 GIT 面板 |
| Markdown / 图片 | `.md` 标签头部可切换 `TextView` 预览（512 KiB 上限，Markdown 图片仅限工作区内的本地或远程相对路径文件）；工作区图片通过 server 读取；本地与远程图片文件可直接渲染，临时缓存启动时清理；非图片二进制给出提示 |
| 编辑器 | gpui-kit `Editor` / `EditorState` 可编辑：行号、软换行、选区、查找、右键、撤销；`syntect` 语法着色（含 >64 KiB 的后台解析重绘） |
| 保存 | `Ctrl+S`（仅编辑器焦点内）；临时文件 + rename，保留 UTF-8/BOM/UTF-16 LE/BE 与 LF/CRLF/CR；标签显示 `•` 脏标记 |
| 编码检测 | 只按 BOM 识别 UTF-8 BOM、UTF-16 LE/BE；无 BOM 文件按 UTF-8 读取，当前不识别 ANSI/GBK/GB18030 |
| 关闭保护 | 脏标签可取消、不保存丢弃或保存后关闭；原生窗口关闭会扫描当前及后台工作区/主机的脏缓冲，列出文件，只有明确选择“不保存并退出”才关闭 |
| 外部改动 | 切换标签 / 窗口激活时 `stat`；干净缓冲自动重载，脏缓冲给出“重新加载 / 保留编辑”；保存用 etag 复核，冲突给出“重新加载 / 强制保存” |
| 命令面板 | gpui-kit `command::Command` + `CommandState`：查询过滤、方向键选择、Enter 执行、Esc 关闭均由组件处理 |
| 设置 | gpui-kit `Settings`：外观页统一管理多主题（石墨 / 晨雾 / 暮色 / 宣纸 / 纯黑 / 纯白，含界面 token 与终端 ANSI 调色板）、界面语言（中文 / English）、界面/终端字体与界面/终端/代码字号；终端页只保留选中、右键与中键行为。另有全局与终端快捷键录制、Agent 状态动效与完成通知、连接（记住 SSH 会话、工作区会话保留）；修改立即保存并应用到已打开的终端 |
| 多语言 | `rust-i18n` + `locales/ui.yml`（构建时嵌入）：应用文案与 gpui-kit 自带对话框/设置搜索/输入框 placeholder 一起切换；中文源文案即键，未翻译时回退为源文案；`locales_cover_every_ui_string` 防止漏翻 |
| 帧预算 | 根渲染构造耗时按 300 帧统计 P95，超过 8 ms 自动关闭状态点脉动（进程级粘滞）；`COBDECK_FRAME_BUDGET=1` + `RUST_LOG=cobdeck=debug` 输出滚动统计，`COBDECK_FRAME_TRACE=1` 每帧一行 |
| 布局持久化 | server 按工作区保存 tab、分屏、比例、活动 pane、终端 cwd 和编辑器路径，窗口保存 Dock 宽度和可见性 |
| Agent 状态 | 复用 0.x 的 `cob-agent`/`cob-session` 进程探测与 `finished_unread`；标签状态点（红阻塞 > 绿完成未读 > 黄工作脉动 > 灰安静）、后台完成通知、访问工作区即已读；隐藏 pane 不再构建帧；本地与远程均由 server 探测并推送变化 |
| 状态动效 | 900 ms/80 ms 脉动；`COBDECK_FORCE_SOFTWARE` 降到 150 ms 采样；设置分跟随系统 / 始终开启 / 关闭：`COBDECK_REDUCE_MOTION` 总是关闭，Windows“显示动画”只约束“跟随系统”，“始终开启”在关闭系统动画的 Windows Server 上仍脉动；状态点是独立实体，脉动只重绘点 |
| 标题栏 | ELY 风格：左侧品牌与路径；右侧命令面板、左侧栏开关、右侧栏开关、设置，再往右是系统窗口按钮；主题只在设置中切换；标签行的末尾保留新建终端 `+` |
| 右键菜单 | 侧栏头部 `+` 下拉与侧栏空白处右键：新建工作区、新建分组。主机行右键还提供重连、断开、关闭全部与移动到新窗口，本地的断开操作始终禁用；标签栏右键：新建终端、重命名、关闭标签、关闭左侧、关闭右侧、全部关闭、关闭所有文件（保留终端） |
| 快捷键 | `Ctrl+Shift+P` 命令面板、`Ctrl+Shift+T` 新标签、`Ctrl+Shift+W` 关标签、`Ctrl+Shift+E` 右侧面板、`Ctrl+Shift+B` 侧栏、`Ctrl+,` 设置、`Ctrl+Shift+R` 刷新；`Ctrl+Shift+→/↓` 向右/向下分屏、`Ctrl+Shift+X` 关窗格、`Ctrl+M` 最大化/还原窗格、`Ctrl+Shift+O` 打开终端目录工作区、`Ctrl+Alt+Tab` 切换窗格 |

## 工作区搜索

文件名搜索优先显示完整文件名和前缀匹配。默认开启模糊匹配，例如 `smdl` 可以找到 `SearchModel.ts`。全字或正则模式会暂停模糊匹配。内容搜索保留关键词两侧的空格，按文件分组，点击或按 Enter 可选中具体命中位置。输入过程中按 Enter 可以立即发起查询。

本地和 SSH 都在文件所在的主机上运行 `cob-search`。首次按需建立路径清单，搜索内容时再读取文本并生成三字节片段签名。签名用于排除不可能命中的文件，候选项由匹配器复核。SSH 传输查询与结果，远端需运行包含此实现的 `cobdeck-server`。

- 文件监听会使相关缓存失效，当前查询随变更批次更新。点击标题栏刷新可强制重建。无法监听时，每次查询重新读取。
- 每个受监听工作区最多缓存 20 万条路径和 16 MiB 路径文本，超出后改用流式遍历。签名和正文各有 24 MiB 的内存预算。索引不写入磁盘。
- 默认遵守 `.gitignore`、`.ignore`，跳过版本库元数据和常见构建目录。内容搜索跳过二进制文件及超过 1 MiB 的文件。面板最多显示 200 个文件名或 500 处内容命中，内容检索最多检查 25 万个文本文件。结果不完整时会显示截断或超时提示。

可用以下命令复现临时项目的冷启动与热查询对比，以及本机回环 SSH 验证。

```powershell
cargo test -p cob-search profile_workspace -- --ignored --nocapture
cargo test -p cobdeck-server --test ssh_attach indexed_search -- --nocapture
```

## 组件

标题栏 `TitleBar`；侧栏 `Sidebar` / `SidebarHeader` / `SidebarMenu` / `SidebarMenuItem` / `SidebarToggleButton`；标签栏与右侧面板入口 `TabBar` / `Tab`（`segmented`）；文件树 `Tree` / `TreeState` / `TreeItem`；列表行 `ListItem`；输入框 `Input` / `InputState`；编辑器 `Editor` / `EditorState`；命令面板 `command::Command` / `CommandState` / `CommandItem`；确认框 `WindowExt::open_dialog` + `DialogFooter`；按钮 `Button`；设置 `Settings` / `SettingPage` / `SettingGroup` / `SettingItem` / `SettingField`；图标 `gpui_kit::assets::AllAssets`。

日志写到 1.0 状态目录的 `cobdeck.log`（默认 `info` 级别，可用 `RUST_LOG` 覆盖），从不写 0.x 的日志。日志与 `panic.log` 的时间戳固定为北京时间（UTC+08:00），不依赖系统时区。

## 结构

```text
apps/desktop
  src/main.rs          入口：panic 日志、init 日志、gpui-kit、主题、快捷键、窗口
  src/app.rs           工作区 / 标签 / dock / 命令面板 / 关闭保护 / 设置
  src/backend.rs       本地与 SFTP 文件后端的统一入口（list/read/write/stat/find）
  src/remote.rs        SSH 表单数据、连接、登录目录与远程主机身份
  src/connections.rs   已保存 SSH 会话（DPAPI 密文）的读取/写入，供恢复与重连使用
  src/last_session.rs  上次窗口模式（local/remote + 主机列表）的读写（含单测）
  src/runtime.rs       进程级 Tokio 运行时（所有 SSH/SFTP 工作在这里执行）
  src/terminal_pane.rs 一个真实 shell（本地 PTY 或 SSH）：帧消费、按键、IME、滚轮、resize
  src/theme.rs         主题包解析、内嵌目录、gpui-kit Theme 应用与终端调色板
  src/palette.rs       当前主题的终端 Palette / 选区背景（thin adapter）
  themes/*.json        内置主题数据；build.rs 自动嵌入，新增主题不改代码
  src/editor.rs        文件标签：gpui-kit `Editor` / `EditorState` + 保存/冲突/外部改动 + Markdown 预览/图片
  src/editor_model.rs  每个缓冲的磁盘基线：dirty、etag、编码、行尾（纯函数 + 单测）
  src/diff_pane.rs     Git diff 标签：`cob-git::unified_patch` → gpui-kit `Diff` 只读显示
  src/markdown.rs      Markdown 预览桥接：图片重写（仅工作区内本地文件）与纯函数单测
  src/file_ops.rs      FILES 剪贴板、撤销栈、名称/相对路径校验、拖入终端的路径行（纯函数 + 单测）
  src/frame_budget.rs  根渲染耗时滚动窗口与 8 ms 动效降级门槛（纯函数 + 单测）
  src/i18n.rs          rust-i18n 初始化、`tr`/`tr_args`、语言切换与文案覆盖测试
  locales/ui.yml       中英文案表（构建时嵌入）
  src/search_model.rs  本地与 SSH 共用的命中分组、预览和选区模型
  src/tool_panel/search.rs  搜索控件、虚拟列表、折叠与键盘导航
  src/ui/              状态点实体、状态优先级规则与动效降级
  src/layout_store.rs  1.0 layouts.json schema（终端/编辑器/diff）、合并写入与单测
  src/legacy_migration.rs  0.2.0 专用：一次性导入 0.1 工作区与终端布局
  src/tool_panel.rs    工具面板内容快照（FILES/SEARCH/GIT + 右键菜单/拖放/提交框）
  src/prefs.rs         1.0 状态目录与偏好持久化
crates/cob-term-gpui
  renderer.rs          TerminalElement、绘制缓存与不可变 Frame 渲染（0.x 与 1.0 共用）
  interaction.rs       选区文本、URL 命中、滚动条几何与共享状态
  lib.rs               TerminalView 的键盘/IME、搜索、剪贴板与滚动交互
```

## 验证记录（2026-12-03，P1）

真实窗口以 `COBDECK_STATE_DIR=target\v1-p1` 启动，使用 `scripts\ui.ps1` 驱动并截图：

- **dirty**：编辑器内粘贴后标签显示 `notes.txt •`、头部显示“已修改”；保存后消失。“撤销回保存文本即变干净”由 `editor_model` 单测覆盖。
- **保存**：`Ctrl+S` 只写回当前文件；标签失去 `•`，磁盘内容同步。终端内 `Ctrl+S` 不拦截，按键照常进入 shell。
- **编码/行尾**：UTF-8 LF、UTF-8 BOM LF、UTF-8 CRLF 文件编辑保存后 `od -c` 校验前缀与 `\r\n` 不变；UTF-16 LE/BE 由 `editor_model` 单测经 `cob-fs` 往返校验（BOM、字节序、CRLF 保留）。保存失败/etag 过期时原文件不变。
- **关闭保护**：`Ctrl+Shift+W` 与标签 `×` 均弹出 gpui-kit 对话框“未保存的更改”；取消保留缓冲与 `•`，不保存关闭且不写盘；保存则写盘后关闭。
- **窗口关闭保护**：原生关闭仅在存在脏缓冲时拦截；对话框列出最多 5 个未保存文件并显示剩余数量，取消保留窗口，明确选择“不保存并退出”才丢弃。干净窗口直接关闭，后台工作区和后台主机中的编辑器也纳入检查。
- **冲突**：脏缓冲 + 磁盘被外部修改 → `Ctrl+S` 显示“保存冲突”横幅（重新加载 / 强制保存），磁盘未被静默覆盖；强制保存后横幅与 `•` 清除。
- **外部改动**：干净缓冲在切换标签时自动重载磁盘版本；脏缓冲显示“文件已在磁盘上修改”横幅，保留编辑后同一磁盘版本不再重复提示。
- **命令面板**：`Ctrl+Shift+P` 打开 gpui-kit `Command`，方向键选择、Enter 执行（验证了显隐右侧面板）、Esc 先清查询再关闭。
- **大文件**：256 KB 的 `big.rs` 打开后 250 ms 内已全部着色；日志记录首帧 `first paint of big.rs (256714 B) after 1 ms`，后台 syntect 解析完成后自动重绘。
- **主题**：明暗两套主题下编辑器、横幅、对话框与命令面板均正确绘制（截图在 `target\v1-p1`）。

单元测试：`cargo test -p cobdeck` 7 项全绿（dirty/保存基线/编码往返/etag 冲突/磁盘变更分类）；`cargo test --workspace` 全绿（顺带修正了 0.x `diff_gap_and_flat_row_follow_the_flattened_list` 的过期测试夹具，算法未改动）。

## 验证记录（2026-12-03，P2）

真实窗口以 `COBDECK_STATE_DIR=target\v1-p2` 启动：

- **DockArea**：FILES/SEARCH/GIT 由三个 gpui-kit Dock 面板组成，标题栏提供拖拽/折叠控制；截图 `target\v1-p2\startup.png`。
- **右分屏**：快捷键创建第二个真实 shell，pane 标题、活动边框和分隔条正常，截图 `target\v1-p2\split-right.png`。
- **拖动跟手**：分隔条移动时本地网格按新 pane 宽度实时 reflow，PTY 只保持拖动前尺寸；松手后同步最终列/行数。尺寸探针覆盖整个 pane 内容区，resize 在绘制结束后应用。
- **重启恢复**：关闭后使用同一状态目录重启，恢复为两个 pane、`active_pane` 指向右侧 shell，截图 `target\v1-p2\restored.png`；`layouts.json` 同时保存每个 pane 的终端类型和 cwd。
- **重入修复**：连续窗口操作发现工具面板渲染期更新根实体、终端点击事件与容器激活顺序冲突；现已分别改为工作区快照和 `PaneEvent::Activated` + `window.defer`。修复后的连续点击/四向真实窗口回归仍待交互桌面恢复后补做。
- **自动化**：`cargo test -p cobdeck` 12 项全绿；`cargo check -p cobdeck`、`cargo clippy -p cobdeck --no-deps -- -D warnings`、`check-layers.ps1` 通过。
- **workspace 测试环境**：全量编译通过后，`cob-agent` 有 9 个测试因沿用的测试目录 `create_dir_all` 返回 Windows `ACCESS_DENIED` 失败；同一轮其余 101 项通过，失败点不在本次 P2 依赖链。

## 验证记录（2026-12-03，P5 第一段：diff 与预览）

本阶段在无交互桌面的 Linux 环境完成，真实窗口回归待 Windows 补做。

- **diff 数据一致**：显示补丁由 `cob_git::unified_patch` 从 `cob-git::FileDiff` 生成，新增 5 个单测覆盖修改/新增/删除/多 hunk/无改动；`cargo test -p cob-git` 73 项全绿。
- **hunk 操作**：按 2026-12-04 的决定暂不移植；diff 标签只读直用 gpui-kit `Diff`（文件头、折叠、上下文展开、选区复制、键盘滚动），暂存/取消暂存全部与提交仍在 GIT 面板。
- **GIT 面板**：按 staged/unstaged 分成两段，点击行通过 `open_diff` 打开对应侧（已存在则聚焦并刷新）。
- **持久化**：`PaneRecord` 新增可选 `staged` / `orig_path` 与 `PaneKind::Diff`，旧布局文件仍可加载。
- **Markdown/图片/二进制**：预览走 `TextView`，图片重写与“不发起网络请求”由 `markdown.rs` 的纯函数保证（含本地/越界/符号链接/代码块/远程相对路径单测）；远程 Markdown 相对图片在打开时异步通过 SFTP 预取到现有图片缓存，完成一张即刷新预览，失败仍回退 alt 文本；图片文件直接渲染，非图片二进制显示提示。
- **自动化**：`cargo check -p cobdeck`、`cargo clippy -p cobdeck -p cob-git --no-deps -- -D warnings`、`cargo fmt --all -- --check` 通过。
- **环境备注**：本机内存不足以链接 `cobdeck` 的测试二进制（rustc OOM），v1 单测需在 Windows/大内存机器运行；同时给 `cob-git::RawSide` 补了 `#[derive(Debug)]`，使 Linux 下已有的 `#[cfg(unix)]` 权限测试可编译。

## 验证记录（2026-12-04，P4.1 单主机远程窗口）

本环境没有可连接的 SSH 服务器，端到端远程流程需在用户主机补验；以下为代码级与启动级证据。

- **编译/测试**：`cargo clippy -p cobdeck --no-deps -- -D warnings`、`cargo fmt --all -- --check`、`cargo test -p cobdeck`（20 项全绿）、`scripts/check-layers.ps1` 通过。
- **启动**：`COBDECK_STATE_DIR=target\v1-p4` 启动 `cobdeck.exe`，窗口正常打开并写入 `workspaces.json` / `layouts.json`；日志只有 GPUI 的 DXGI 调试提示。
- **已实现**：SSH 表单（密码/信任新主机密钥/known_hosts 回退/别名解析）、多主机共用窗口、按主机隔离状态目录、每 tab 独立 SSH 终端（连接中/失败重试/cd 到工作区）、远程 FILES 懒加载、远程编辑器异步保存与 etag 冲突、远程 GIT 状态/暂存全部/取消暂存、远程文件名搜索。
- **待真实主机验证**：首次连接与 known_hosts、远程终端输入/IME/resize、远程编辑器保存与冲突、GIT 暂存、断线重连、切换工作区后的 SFTP 重试。

## 验证记录（2026-12-04，P6 第一段：Agent 状态面）

本段与 P5 在同一 worktree 并行开发；真实窗口回归待 Windows 补做。代码级证据：

- **复用而非重写**：状态来自 `cob-session::SessionHandle::meta()`（`cob-agent::StatusTracker`），1.0 只读取 `status`/`agent`/`finished_unread`；没有第二套追踪器或屏幕解析。
- **纯规则单测**：`src/ui/status.rs` 覆盖 idle 无未读、完成未读绿色常亮、working 脉动、thinking 常亮、attention 压过 working、完成压过 working、无 agent 全退出为红、工作区无 agent 不显示点；`src/ui/motion.rs` 覆盖脉动采样周期与软件渲染降级。
- **状态面**：标签栏每个标签一个状态点、侧栏工作区行使用同一实体点（状态点实体只有脉动时重绘自身，缺实体时静态颜色兜底）。
- **完成未读/通知**：访问工作区对该工作区的终端 `mark_seen`；可见 pane 在 `on_wake` 与可见性同步中确认；后台完成发通知，可见 pane 不发。
- **降级**：`COBDECK_REDUCE_MOTION` 总是关闭脉动；Windows“显示动画”只约束“跟随系统”模式，设置里选“始终开启”则忽略系统开关，“关闭”保持静止；`COBDECK_FORCE_SOFTWARE` 用 150 ms 采样；隐藏 pane 通过 `SessionHandle::set_visible(false)` 停止构建帧。
- **设置**：新增代码字号、状态动效、完成通知，均写入 `prefs.json`；命令面板新增两个开关命令。
- **右键菜单**：标签栏右键菜单（新建/关闭标签、向右/向下分屏）。

## 验证记录（2026-12-04，P5 第二段：文件操作、工作区管理、内容搜索、Git 提交）

本段与 P6 在同一 worktree 并行开发；真实窗口回归待 Windows 补做。代码级证据：

- **文件操作**：FILES 右键菜单（新建文件/目录、复制、剪切、粘贴、重命名、复制路径、复制相对路径、删除、刷新）；复制路径写入完整路径，复制相对路径写入相对工作区根目录的路径；拖放移动，`Ctrl` 拖放复制；本机优先走系统回收站，回收站不可用时只提供“永久删除”确认，远程删除明确不可撤销。删除/撤销前对目标下的脏缓冲直接拒绝（`dirty_paths_under`）。
- **撤销栈**：每个工作区保留最近 20 条文件操作（重命名、复制、新建、回收站删除），顶部不再显示撤销操作提示。
- **工作区管理**：侧栏按 `sidebar_nodes` 分组渲染；工作区右键菜单提供重命名、删除（确认 + 脏缓冲拒绝 + 至少保留一个）、新建分组并移入、移入/移出分组、移动到新窗口；分组行右键提供重命名、新建工作区、解散。
- **移动到新窗口**：`DeckApp::new_handover` 交接活的 `Space`（终端、编辑器、远程后端与脏缓冲），重建订阅并调用 `sync_pane_visibility`；`workspaces.json` 与 `layouts.json` 改为合并写入，两个窗口不会互相抹掉条目。
- **内容搜索**：SEARCH 面板“文件名 / 内容”切换；本地走 `cob_search::search_cancellable`（查询变化即取消），远程走 `SearchPlan` 的 `grep`；结果落地时按文件分组并缓存，显示文件数/匹配数/截断/超时。
- **Git 提交**：GIT 面板提交信息输入框（Enter 提交）、“提交 / 提交并推送”；本机在 Tokio blocking 池执行，远程经 exec 执行；失败保留消息并显示错误。
- **纯函数单测**：`src/file_ops.rs`（名称校验、路径包含、复制命名）、`src/search_model.rs`（本地/远程命中分组）、`src/layout_store.rs`（合并写入保留其他窗口条目并应用删除）。
- **待真实窗口验证**：右键菜单、拖放、删除确认、撤销、分组操作、内容搜索结果与取消、移动到新窗口的终端交接、Git 提交成功/失败。

## 工作区入口与恢复

- `src/app/workspace_picker.rs` 管理临时主机选择和历史记录。切换下拉选项不会切换当前项目。SSH 认证成功后回到路径选择，只有同一账号可继续打开之前点击的路径。
- `last-session.json` 的 `window` 记录包含 `active` 和有序的 `hosts`，兼容原来的 `local` 与 `remote` 记录。关闭或移出主机后，仍可从新建工作区中再次选取。
- 通过主机或工作区右键菜单「移动到新窗口」分离项目。旧版的独立开窗开关不再生效。

## 验证记录（2026-12-04，P4.2 已保存会话、会话恢复、多主机窗口）

Linux 开发机只做代码修改，未编译；以下为代码级证据，Windows 编译/运行与真实 SSH 主机验收待补。

- **已保存会话**：登录成功后密码经 `cob_secret`（Windows DPAPI）写入 `ssh-sessions.json`，写前重读合并；无 DPAPI 的平台跳过保存。
- **会话恢复**：`last-session.json` 记录 `local` 或 `remote{user,host,port,hosts}`；启动时远程记录打开恢复窗口，用已保存密码重连，成功后替换为远程窗口（沿用主机活动工作区/布局），失败或缺失凭据回退本机窗口并预填 SSH 表单；加载页可取消。
- **多主机窗口**：活动主机状态留在扁平字段，其余主机按 `HostSlot`/`HostState` 换入换出；侧栏多主机时按主机行渲染（活动主机保留分组与完整菜单）；主机右键菜单提供新建工作区/分组、断开、关闭全部、移动到新窗口（均先确认）；`multi_host_window` 开关在设置“连接”页。
- **代际校验**：切主机/断开/关闭全部递增 `host_generation`（并递增 git/search 代际），SFTP 后端、FILES、文件操作、Git 提交的迟到结果被丢弃；后台 pane 停止出帧。
- **移出主机**：`DeckApp::new_host_handover` 交接活的终端/编辑器/SFTP 后端，失败时主机放回原窗口。
- **待 Windows 验证**：编译与 clippy、恢复流程、真实主机连接/断线/重连、多主机切换与移出、无 DPAPI 平台回退。

## 验证记录（2026-12-04，P4.3 远程补全）

- **远程 diff**：staged 使用 `git show HEAD` + `git show :index`，未暂存使用 index + SFTP 工作区文件；统一生成 `FileDiff` 并交给 gpui-kit `Diff`。路径不存在视为新增/删除侧，读取限制 2 MiB。
- **远程恢复**：远程 editor/diff pane 在 SFTP 就绪后恢复；编辑器失败回退同 pane 终端，布局记录在异步读取完成前不会被空状态覆盖。
- **认证**：SSH 表单支持密码、私钥（路径 + 可选口令）和 OneKey；密码登录可同时创建 OneKey。启动恢复和后台主机重连解析同一份保存认证。
- **Agent 状态**：远程 shell 每 2 秒探测远端进程；命中 Agent 后写回进程归属、刷新版本缓存，并同步 shell cwd，供分屏和布局恢复使用。
- **远程图片**：SFTP 图片写入 `<temp>/cobdeck-remote-images`，文件名由路径和 etag 决定；启动清理超过 24 小时的缓存，读取失败时回退为二进制提示。
- **文件夹选择器**：“添加工作区”弹层直接浏览当前远程 SFTP 目录，支持进入子目录、上一级、刷新和“使用此目录”；仍可手动输入绝对路径。
- **自动化**：workspace check、fmt、严格 clippy、48 项 v1 单测、分层检查、3 项 `ssh_e2e` 与 1 项 `sftp_e2e` 通过。
- **验证边界**：仍需真实 SSH 主机验证 known_hosts、私钥口令、OneKey、远程 diff、图片缓存、恢复与断线重连。

## 验证记录（2026-12-04，SSH 入口与连接崩溃修复）

- **SSH 入口**：侧栏头部 `+` 是下拉菜单（新建工作区 / 新建分组 / 连接 SSH…），侧栏工作区列表空白处右键提供同一组动作，命令面板保留；截图验证了菜单展开、新建分组对话框和空白处右键菜单。
- **连接崩溃**：从命令面板连接真实主机时进程以 `0xc0000409` 退出。根因是 `connect_remote_backend` 在 GPUI 的 executor 里直接 `await Backend::connect_remote`；`RemoteFs::connect` 内部的 `tokio::time::timeout` 需要 Tokio reactor，而 GPUI executor 没有，panic 后不可 unwind，直接 abort。现把连接放到 `runtime::runtime()`，结果经 `async_channel` 回传（`app.rs` 的 `connect_remote_backend`）；用保存的会话在启动恢复路径复现，修复后运行 60 s 无 panic。
- **panic 日志**：`main` 安装 panic hook，把消息与 backtrace 追加到状态目录的 `panic.log`（Windows GUI 子系统没有可用的 stderr）。
- **自动化**：`cargo fmt --all -- --check`、`cargo clippy -p cobdeck --no-deps -- -D warnings`、`cargo test -p cobdeck`（48 项）、`check-layers.ps1` 通过。

## 验证记录（2026-12-04，P3 第一段：选区、滚动条、鼠标上报、链接）

- **选区与复制**：拖选、双击选词、三击选行、Shift+点击扩展；选区锚点按 scrollback 行保存，滚动和输出后仍指向同一段文本；`Ctrl+Shift+C` 复制（行尾空白逐行裁掉，宽字符只取一次）。发送按键或滚动历史时清除选区。
- **滚动条**：悬停显示、拖动拇指、点击轨道跳转；拖动离开 pane 后仍跟随指针，直到松开。alternate screen 与鼠标上报程序不显示滚动条。
- **鼠标上报**：按下/拖动/释放/滚轮经 `encode_mouse` 发给程序，覆盖 DECSET 1000/1002/1003；程序上报时不再启动选区。
- **focus events**：DECSET 1004 在点击、键盘焦点变化与窗口激活之间发送一次切换，程序在已聚焦时开启该模式仍会补发 focus-in。
- **链接**：OSC 8 优先，其次行内 `http(s)://`；`Ctrl+点击` 用系统浏览器打开。
- **共享实现**：选区文本、URL 命中、词/行边界、滚动条几何与 `ScrollbarBase` 移入 `cob-term-gpui`，0.x `TerminalView` 改为引用同一份实现。
- **终端内搜索**：`Ctrl+F` 打开搜索条；输入即时搜索（`SessionHandle::search`，上限 2000），`Enter`/`↓` 下一个、`Shift+Enter`/`↑` 上一个、`Esc` 关闭；当前匹配高亮并自动滚入视口，显示 `当前/总数`。搜索期间键盘留在 pane 内，由 pane 自己处理编辑与导航。
- **事件消费**：`Meta` 与 `Search` 不经过帧 wake；pane 改为独立 events task 消费 `SessionHandle::events()`，修复 1.0 收不到搜索与后台元数据事件的问题。
- **点击定位**：在 shell 正在读取的输入行上单击（无拖动、无修饰键）时发送 Left/Right，shell 把光标移到点击列；双击/三击/拖动/鼠标上报程序不触发。
- **光标形状/闪烁**：按 `frame.cursor.shape` 绘制 Block/Underline/Beam，未聚焦 pane 画空心块；程序请求闪烁且 pane 聚焦时按 600 ms 周期重绘，稳定光标不重绘。
- **复制即选**：设置“外观 → 复制即选”开启后，拖选、双击选词、三击选行结束时把文本放入剪贴板；单击仍只定位光标。
- **字体与缩放**：“外观”页统一设置界面字体、终端字体以及界面/终端/代码字号，三者默认均为 14。“终端”页只保留选中、右键与中键行为。终端默认使用随程序内置的 CaskaydiaMono Nerd Font Mono；编辑器、Diff 与 Markdown 代码块也使用同一内置等宽字体。界面字号是正文基准（14 即正文 14px），各层级按 rem 比例缩放；`Ctrl+=`/`Ctrl+-`/`Ctrl+0` 与 `Ctrl+滚轮` 调整终端字号（运行期偏移，不写入设置，与 ELYTerminal 一致）。
- **验证**：`cargo test -p cob-term-gpui`、`cargo test -p cobdeck`（48 项）、0.x 完整测试、`cobdeck` 严格 clippy、`check-layers` 通过；真实窗口在 PowerShell 提示行拖选后出现蓝色选区（`target\v1-p3-smoke\selected3.png`），`Ctrl+F` 输入 `PS` 后显示 `1/1` 且匹配文本高亮（`target\v1-p3-smoke4\crop.png`）。

## 验证记录（2026-12-08，终端 0.1 交互对齐）

- **键盘**：焦点在终端时由 `Terminal` key context 接管 Tab/Shift+Tab，分别发送 `\t` 和 `ESC[Z`，不再触发 Root 的焦点遍历；命令历史保存到 1.0 状态目录，输入前缀出现灰色后缀，右箭头接受当前行的有效建议，其他情况仍交给 shell。
- **控制键**：终端快捷键页可录制 0.1 的复制、粘贴和 readline/PSReadLine 动作；默认保留 1.0 的 `Ctrl+Shift+C/V`，`Ctrl+A/E/U/K/W/R/L/Y` 继续发送对应控制字节。
- **鼠标与选择**：选中动作支持复制并取消、复制并保留、仅保留；右键支持 Paste/CopyOrPaste/ShowMenu/None，中键支持 None/Paste/CopyOrPaste。程序启用鼠标上报时一律转发原始按钮，不执行本地动作。
- **兼容与验证**：旧 `copy_on_select` 迁移为对应三态策略；`cargo test -p cobdeck`（85 项）、`cargo test -p cob-history`（7 项）、`cargo test -p cob-term-core control_keys`、严格 clippy 与 fmt 通过。

## 验证记录（2026-12-11，终端渲染层合并）

- **结构**：`TerminalElement`、绘制缓存、选区/滚动条几何与测试从独立 crate 移入 `cob-term-gpui` 的 `renderer.rs` / `interaction.rs`；crate 根继续提供原有公开名称。
- **适配**：0.x 的 `ui::terminal` 保留原渲染 API，`ui::scrollbar` 改从 `cob-term-gpui` 重导出；1.0 直接使用同一 crate。
- **依赖**：两个 desktop shell 删除直接渲染 crate 依赖；对旧 crate 名做 `cargo tree -i` 反查已无匹配包。
- **自动化**：`cob-term-gpui` 60 项、`cobdeck` 148 项、0.x 306 项测试通过（3 项原有 ignored）；`check-layers`、rustfmt、锁定元数据通过。
- **Clippy 边界**：`cob-term-gpui --no-deps -D warnings` 通过；两个应用 crate 的严格 clippy 仍被本次未触及的既有/并行改动警告阻断。

### 真实窗口回归（2026-12-04）

用隔离状态目录的真实实例 + `target\regression\` 下的输入探针（WM_CHAR 绕过 IME）逐项验证：

- **点击定位**：输入 `echo abcdef` 后在行中间点击并输入 `X`，输出为 `abcdeXf`，光标确实移到点击列。
- **搜索跳转**：生成 7 个匹配，`Ctrl+F` 输入后显示 `1/7`，`Enter` 后变成 `2/7`。
- **复制即选**：开启设置后拖选 `match 1`，剪贴板内容恰好为 `match 1`（测试后恢复原剪贴板）。
- **光标闪烁**：程序发送 DECSCUSR 1 后，250 ms 间隔连拍 4 帧得到交替两种光标状态。
- **鼠标上报**：探针收到 SGR 按下/释放序列 `<1b><5b><3c>0;27;15M` 与 `...m`。
- **alternate screen 滚轮**：探针收到 `ESC[A`（上）与 `ESC[B`（下），即 alternateScroll 行为。
- **缩放**：`Ctrl+=` 两次后提示行字号变大。
- **未验证**：链接的实际打开（会拉起系统浏览器，回归时不执行）；`less` 不可用，alternate screen 用 Python 探针代替。

## 验证记录（2026-12-05，文件拖入终端）

- **投放目标**：整个终端 pane（标题栏与正文）接受 FILES 行的 `FileDrag`；投放时先激活该 pane，再把路径写入 shell，不回车、不移动/复制文件。
- **路径形式**：本地用工作区根拼接绝对路径并按 PowerShell 引号，SSH pane 与所有 POSIX shell 用 POSIX 引号，末尾补一个空格便于继续输入。跨后端投放（本地行 → SSH pane 或反向）拒绝并提示。
- **纯函数**：`file_ops::dropped_path_line` / `shell_kind_for` / `local_shell_kind`，3 个新增单测；`cargo test -p cobdeck` 51 项全绿。
- **真实窗口**：隔离实例从 FILES 把 `package.json` 拖到终端，提示行得到 `'D:\workspace\cob-deck\package.json' `（绝对、带引号、尾随空格、未回车），截图 `target\v1-p3-drop-after.png`。
- **未验证**：远程 pane 投放（无可用 SSH 主机）；链接 `Ctrl+点击` 实际打开。

## 验证记录（2026-12-04，ELY 风格顶栏与右侧面板）

- **顶栏**：标签行只保留标签；命令面板、主题、右侧面板开关、设置移到标题栏，侧栏开关在标题栏最左；新建终端 `+` 保留在标签行末尾；窗口按钮保留 `WindowControlArea`（最小/最大/关闭的系统行为）。`TitleBar` 的整条拖动区在 Windows 上会让子按钮拿到 HTCAPTION、点击被系统吞掉，因此标题栏改为自绘：只有品牌/路径与两块按钮之间的空白承担 `WindowControlArea::Drag`，按钮保持 client 区域；`Window::start_window_move` 在 Windows 是空实现，不能用来拖窗。
- **右侧面板**：DockArea 换成自绘的三个标签 + 左边缘 splitter；省略号菜单与其 Zoom In 一并删除；宽度/可见性仍写入 `layouts.json`。GIT 标签切换已在真实窗口截图验证。
- **真实窗口验证**：按住标题栏中段拖动，窗口从 `829,454` 移到 `529,729`（跟手）；标题栏设置齿轮打开设置、右侧面板开关隐藏面板；标签行末尾 `+` 新建了第二个终端标签。构建、clippy、48 项单测、分层检查通过。
- **gpui-kit 版本**：0.11（依赖 gpui-fast 0.1.19）。0.12.0 已发布但要求 gpui-fast 0.1.20，且其 DockArea 仍绘制同样的省略号菜单；升级需要连同 0.x 与 `cob-term-gpui` 的 `=0.1.19` 一起迁移，作为独立任务处理。

## 验证记录（2026-12-05，P6：FrameBudget 与 i18n）

- **FrameBudget**：`src/frame_budget.rs` 记录每次根渲染的构造耗时，300 帧为一窗；窗口结束时输出 `frame budget: render avg … P95 … max …; frame interval avg …`（debug 或 `COBDECK_FRAME_BUDGET=1`，`RUST_LOG=cobdeck=debug`）。P95 超过 8 ms 时置粘滞 `motion_degraded`，状态点脉动关闭并重绘一次；已关闭动效或系统 reduced-motion 时不再判定。
- **真实窗口（隔离实例 + 400 次滚轮）**：`render avg 0.12 ms, P95 0.13 ms, max 2.72 ms over 300 frames`，与 i18n 前基线（P95 0.14 ms）持平。
- **i18n**：`rust-i18n` 文案表 `locales/ui.yml` 构建时嵌入；中文源文案即键，`tr`/`tr_args` 查询当前 locale，`set_language` 同时切换 gpui-kit 组件文案。共 331 个键（应用文案 + 模板 + 组件文案），`locales_cover_every_ui_string` 扫描源码并在缺英文时失败。
- **真实窗口**：以 `language: en` 的 `prefs.json` 启动，侧栏为 `Workspace`、标题栏设置入口为 `Settings`；打开设置后标题 `Settings`、搜索框 `Search…`、页签 `Appearance / Connect / Agent / Shortcuts` 均为英文，外观页的界面语言下拉显示 `English`；选择 `Chinese` 后整窗立即恢复中文（`工作区 / 设置 / 搜索… / 外观 / 连接 / 快捷键`），`prefs.json` 写回 `"language": "zh-CN"`。截图 `target\v1-p6-i18n-en.png`、`target\v1-p6-i18n-settings2.png`、`target\v1-p6-i18n-zh.png`。
- **自动化**：`cargo test -p cobdeck` 56 项、严格 clippy、`cargo fmt --check`、`check-layers` 通过。

## 验证记录（2026-12-05，远程窗口脏标签关闭崩溃修复）

- **崩溃**：远程窗口中打开/新建文件并输入内容后，点标签页 `×` 进程直接退出。`panic.log` 为 `component window state is missing`，位于 `DeckApp::close_tab` → `WindowExt::has_active_dialog` → `WindowState::read`。
- **原因**：远程窗口、`pop_out_host`、`pop_out_workspace` 用裸 `cx.open_window` 建窗，没有 `gpui_base::Root` 与 gpui-component `WindowState`；只有主窗口用 `gpui_kit::open_window`。脏标签关闭需要 `has_active_dialog`，取不到状态即 panic，而 Windows 窗口过程里的 panic 不可 unwind，进程 abort。
- **修复**：三处建窗统一改为 `gpui_kit::open_window`。
- **真机验证**：真实 SSH 主机（`123.57.46.125`）远程窗口打开 `workspaces/cob-deck/tmp/aaa.txt`，输入 `abc` 后标签显示 `●`；点 `×` 出现“未保存的更改 / 取消 / 不保存 / 保存”，取消保留标签和内容，再次关闭选择不保存后标签关闭、进程存活。
- **自动化**：`cargo test -p cobdeck` 56 项、严格 clippy、`cargo fmt --check`、`check-layers` 通过。
- **远程添加工作区（同日补齐）**：改为 0.x/VS Code 风格的路径建议——输入框默认 `~/`，下方列出子目录；输入 160 ms 防抖后通过窗口控制通道临时打开 SFTP 列出任意绝对路径，点击建议继续进入下一级。添加前用 `canonical_remote_dir` 校验，失败保留对话框并提示。真机验证：`~/` 列出 `/root` 子目录，`~/workspaces/` 列出 `cob-deck`，`/root/nope` 被拒绝，`~/workspaces/cob-deck` 按 Enter 成功新建并激活。

## 验证记录（2026-12-05，SSH 表单可用性与 P4 双账号矩阵）

- **密码可见性**：改为按“状态”绘制——掩码时斜杠眼（`EyeOff`）、明文时睁眼（`Eye`），替换 gpui-kit 自带的“动作”语义切换；entity 组件只重绘按钮，密码与私钥口令共用。
- **用户名首击聚焦**：新开表单第一次点击用户名只点亮外框，键入/粘贴无效；每个字段行改为在 `on_mouse_down` 里显式聚焦自己的 `InputState`，真机验证单击后直接粘贴成功。
- **加入窗口关表单**：并入已有远程窗口成功后 `dismiss_ssh()` 并回到活动标签，表单不再残留。
- **远程图片恢复**：恢复路径补上 `cache_remote_image`，缓存缺失时不再显示“无法预览此图片”。
- **双账号多主机真机验证**（`123.57.46.125`，`root` + `cobcsh`）：两个账号分别登录，root 并入 cobcsh 窗口后两行都显示“已连接”，root 使用自己的 `/root` 工作区与独立状态目录；两个方向切换主机正常，断开的 root 行点击后用保存凭据自动重连。
- **自动化**：`cargo test -p cobdeck` 66 项、strict clippy、`cargo fmt --check`、`check-layers` 通过。

## 验证记录（2026-12-25，官方 gpui 0.3.0 迁移）

- **依赖**：`gpui-kit` 0.11 → 1.1（feature `gpui-fast` → `gpui-pre`），官方 `gpui =0.3.0` 取代 `gpui-fast 0.1.19`；`cob-term-gpui` 直接依赖 `gpui =0.3.0`；`reqwest` 改回标准包；`notify` 统一为 9；`tree-sitter` 对齐到 0.27.2；`bca-tree-sitter-tcl` 升到 2.7.0。
- **适配**：`gpui_kit::open_window` 改为异步 `Task`，主窗口、SSH 新窗口、远程窗口恢复和 host/workspace 弹出窗口都在 `cx.spawn_in` 中处理结果；`fxc-shim` 支持新渲染器的 `/Fo` `.cso` 输出与 `/Od /Zi`；Settings 页面列表成为新的 tab stop，键盘焦点管理跳过它并记录侧栏焦点句柄；MSRV 升到 1.101。
- **自动化**：`cargo check --workspace --all-targets`、`cargo test -p cobdeck`（397 通过 / 0 失败 / 1 忽略）、`cargo fmt --all -- --check`、`scripts/check-layers.ps1` 通过。

## 尚未实现（明确的 1.0 边界）

- 后台主机工作区仍以导航列表显示，尚未提供活动主机同等的分组头和右键菜单；
- 链接 `Ctrl+点击` 实际打开尚未在真实窗口确认（会拉起系统浏览器，自动化回归不执行）；远程 pane 的文件投放需真实 SSH 主机验收；
- 毛玻璃背景（P6 剩余；状态动效的 reduced-motion 与 FrameBudget 降级已接入）；
- 设置“窗口”页签与 0.x 完整对齐；侧栏分组折叠尚未写回 `state.json`。

这些是 1.0 后续阶段的工作。阶段计划、组件对照与逐项验收标准见 [`docs/1.0-REFACTOR.md`](../../docs/1.0-REFACTOR.md)。
