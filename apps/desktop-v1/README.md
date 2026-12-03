# cobdeck-v1

CobDeck 1.0 的第一版实现：**真实**的本地终端工作区，界面全部由 gpui-kit 组件搭建，数据来自现有的 `cob-*` crate，不再使用 demo 的 mock 数据。

它和 `apps/desktop`（0.x）并存：0.x 继续作为当前发布版本，1.0 在这个 crate 里独立演进。分支 `feat/1.0-gpui-kit`。

## 运行

```powershell
.\scripts\v1-dev.ps1                 # 增量编译并启动（状态写到 target\v1-state）
.\scripts\v1-dev.ps1 -BuildOnly      # 只编译
.\scripts\v1-dev.ps1 -Release        # release 编译并启动
.\scripts\v1-dev.ps1 -NoBuild        # 启动上一次的二进制
.\scripts\v1-dev.ps1 -StateDir D:\tmp\v1  # 指定 1.0 状态目录
```

也可以直接运行 `target\debug\cobdeck-v1.exe`。状态目录默认是
`%APPDATA%\cobdeck-v1`，可用 `COBDECK_V1_STATE_DIR` 覆盖；它和 0.x 的
`.cobdeck` 完全隔离，不会改写现有安装的 `state.json` / `settings.json`。

## 第一版已经实现

| 区域 | 实现 |
|------|------|
| 终端/分屏 | 真实本地 PTY（`cob-session`）；`cob-layout` 递归 pane 树支持左/右/上/下分屏、关闭、拖动分隔条、标题区拖动交换和 zoom；不可变 `Frame` 渲染（`cob-terminal-ui`） |
| 输入 | 普通按键、方向键/功能键、IME 提交（走 `ElementInputHandler`）、Ctrl+Shift+V 粘贴、滚轮回滚 / alternate-screen 滚轮 |
| 工作区 | 本地目录列表，新建（输入路径）、切换、持久化到 `workspaces.json`；远程窗口的目录列表与布局存放在 `remote/<user>@<host>-<port>/` |
| SSH / 远程 | 命令面板 “连接 SSH…”：主机/端口/用户名/密码（掩码）+ 信任新主机密钥；每台主机独立窗口；远程终端（每个 tab 一条 SSH 连接）、远程 FILES、编辑器异步保存/冲突、GIT 状态与暂存、文件名搜索 |
| 标签页 | 新建 / 关闭 / 切换；关闭标签会结束对应 shell；进程退出后可“重新启动” |
| FILES / Dock | FILES/SEARCH/GIT 使用 gpui-kit `DockArea`：可折叠、可调整宽度、重启恢复可见性与宽度；内容仍是真实 `cob-*` 数据 |
| SEARCH | 按文件名模糊查找（后台线程 + 取消/代际保护），点击结果打开文件 |
| GIT | 真实 `cob-git` 状态：分支、ahead/behind、“已暂存 / 更改”两段、“暂存全部”、 “取消暂存全部”、刷新 |
| diff | gpui-kit `diff::{Diff, DiffState}` 只读展示，统一/并排切换；点击 GIT 行打开对应侧；每块的暂存/取消暂存/丢弃由 `cob-git::FileDiff` 驱动，丢弃可撤销；冲突文件禁用 hunk 操作 |
| Markdown / 图片 | `.md` 标签头部可切换 `TextView` 预览（512 KiB 上限，图片仅限工作区内本地文件）；图片直接渲染；非图片二进制给出提示 |
| 编辑器 | gpui-kit `Editor` / `EditorState` 可编辑：行号、软换行、选区、查找、右键、撤销；`syntect` 语法着色（含 >64 KiB 的后台解析重绘） |
| 保存 | `Ctrl+S`（仅编辑器焦点内）；临时文件 + rename，保留 UTF-8/BOM/UTF-16 LE/BE 与 LF/CRLF/CR；标签显示 `•` 脏标记 |
| 关闭保护 | 关闭脏标签弹出 gpui-kit `Dialog`：取消保留、不保存丢弃、保存成功后才关闭 |
| 外部改动 | 切换标签 / 窗口激活时 `stat`；干净缓冲自动重载，脏缓冲给出“重新加载 / 保留编辑”；保存用 etag 复核，冲突给出“重新加载 / 强制保存” |
| 命令面板 | gpui-kit `command::Command` + `CommandState`：查询过滤、方向键选择、Enter 执行、Esc 关闭均由组件处理 |
| 设置 | gpui-kit `Settings`：深/浅主题、终端字号、界面字号；修改立即保存并应用到已打开的终端 |
| 布局持久化 | `layouts.json` 按工作区保存 tab、分屏、比例、活动 pane、终端 cwd、编辑器路径和 Dock 宽度/可见性；损坏布局回退为空布局，不影响 `workspaces.json` |
| 状态栏 | 分支、工作区、标签数、终端/agent 状态 |
| 快捷键 | `Ctrl+Shift+P` 命令面板、`Ctrl+Shift+T` 新标签、`Ctrl+Shift+W` 关标签、`Ctrl+Shift+E` 右侧面板、`Ctrl+Shift+B` 侧栏、`Ctrl+Shift+O` 设置、`Ctrl+Shift+R` 刷新；`Ctrl+Alt+Shift+方向键` 四向分屏、`Ctrl+Alt+Shift+W` 关窗格、`Ctrl+Alt+Tab` 切换窗格 |

## 组件

标题栏 `TitleBar`；侧栏 `Sidebar` / `SidebarHeader` / `SidebarGroup` / `SidebarMenu` / `SidebarMenuItem` / `SidebarFooter` / `SidebarToggleButton`；标签栏 `TabBar` / `Tab`；文件树 `Tree` / `TreeState` / `TreeItem`；列表行 `ListItem`；输入框 `Input` / `InputState`；编辑器 `Editor` / `EditorState`；命令面板 `command::Command` / `CommandState` / `CommandItem`；确认框 `WindowExt::open_dialog` + `DialogFooter`；按钮 `Button`；设置 `Settings` / `SettingPage` / `SettingGroup` / `SettingItem` / `SettingField`；状态栏 `StatusBar`；图标 `gpui_kit::assets::AllAssets`。

日志写到 1.0 状态目录的 `cobdeck-v1.log`（默认 `info` 级别，可用 `RUST_LOG` 覆盖），从不写 0.x 的日志。

## 结构

```text
apps/desktop-v1
  src/main.rs          入口：初始化日志、gpui-kit、主题、快捷键、窗口
  src/app.rs           工作区 / 标签 / dock / 命令面板 / 关闭保护 / 设置 / 状态栏
  src/backend.rs       本地与 SFTP 文件后端的统一入口（list/read/write/stat/find）
  src/remote.rs        SSH 表单数据、连接与登录目录/登录 shell 探测、远程窗口身份
  src/runtime.rs       进程级 Tokio 运行时（所有 SSH/SFTP 工作在这里执行）
  src/terminal_pane.rs 一个真实 shell（本地 PTY 或 SSH）：帧消费、按键、IME、滚轮、resize
  src/editor.rs        文件标签：gpui-kit `Editor` / `EditorState` + 保存/冲突/外部改动 + Markdown 预览/图片
  src/editor_model.rs  每个缓冲的磁盘基线：dirty、etag、编码、行尾（纯函数 + 单测）
  src/diff_pane.rs     Git diff 标签：gpui-kit `Diff` 显示 + `cob-git` hunk 暂存/撤销/丢弃
  src/markdown.rs      Markdown 预览桥接：图片重写（仅工作区内本地文件）与纯函数单测
  src/layout_store.rs  1.0 layouts.json schema（终端/编辑器/diff）、损坏回退与单测
  src/tool_panel.rs    DockArea 工具面板快照（FILES/SEARCH/GIT）
  src/palette.rs       终端 ANSI 调色板（chrome 颜色来自 gpui-kit 主题）
  src/prefs.rs         1.0 状态目录与偏好持久化
crates/cob-terminal-ui
  TerminalElement      从 apps/desktop 提取的共享终端渲染器（0.x 与 1.0 共用）
```

## 验证记录（2026-12-03，P1）

真实窗口以 `COBDECK_V1_STATE_DIR=target\v1-p1` 启动，使用 `scripts\ui.ps1` 驱动并截图：

- **dirty**：编辑器内粘贴后标签显示 `notes.txt •`、头部显示“已修改”；保存后消失。“撤销回保存文本即变干净”由 `editor_model` 单测覆盖。
- **保存**：`Ctrl+S` 只写回当前文件；标签失去 `•`，磁盘内容同步。终端内 `Ctrl+S` 不拦截，按键照常进入 shell。
- **编码/行尾**：UTF-8 LF、UTF-8 BOM LF、UTF-8 CRLF 文件编辑保存后 `od -c` 校验前缀与 `\r\n` 不变；UTF-16 LE/BE 由 `editor_model` 单测经 `cob-fs` 往返校验（BOM、字节序、CRLF 保留）。保存失败/etag 过期时原文件不变。
- **关闭保护**：`Ctrl+Shift+W` 与标签 `×` 均弹出 gpui-kit 对话框“未保存的更改”；取消保留缓冲与 `•`，不保存关闭且不写盘；保存则写盘后关闭。
- **冲突**：脏缓冲 + 磁盘被外部修改 → `Ctrl+S` 显示“保存冲突”横幅（重新加载 / 强制保存），磁盘未被静默覆盖；强制保存后横幅与 `•` 清除。
- **外部改动**：干净缓冲在切换标签时自动重载磁盘版本；脏缓冲显示“文件已在磁盘上修改”横幅，保留编辑后同一磁盘版本不再重复提示。
- **命令面板**：`Ctrl+Shift+P` 打开 gpui-kit `Command`，方向键选择、Enter 执行（验证了显隐右侧面板）、Esc 先清查询再关闭。
- **大文件**：256 KB 的 `big.rs` 打开后 250 ms 内已全部着色；日志记录首帧 `first paint of big.rs (256714 B) after 1 ms`，后台 syntect 解析完成后自动重绘。
- **主题**：明暗两套主题下编辑器、横幅、对话框与命令面板均正确绘制（截图在 `target\v1-p1`）。

单元测试：`cargo test -p cobdeck-v1` 7 项全绿（dirty/保存基线/编码往返/etag 冲突/磁盘变更分类）；`cargo test --workspace` 全绿（顺带修正了 0.x `diff_gap_and_flat_row_follow_the_flattened_list` 的过期测试夹具，算法未改动）。

## 验证记录（2026-12-03，P2）

真实窗口以 `COBDECK_V1_STATE_DIR=target\v1-p2` 启动：

- **DockArea**：FILES/SEARCH/GIT 由三个 gpui-kit Dock 面板组成，标题栏提供拖拽/折叠控制；截图 `target\v1-p2\startup.png`。
- **右分屏**：快捷键创建第二个真实 shell，pane 标题、活动边框和分隔条正常，截图 `target\v1-p2\split-right.png`。
- **拖动跟手**：分隔条移动时本地网格按新 pane 宽度实时 reflow，PTY 只保持拖动前尺寸；松手后同步最终列/行数。尺寸探针覆盖整个 pane 内容区，resize 在绘制结束后应用。
- **重启恢复**：关闭后使用同一状态目录重启，恢复为两个 pane、`active_pane` 指向右侧 shell，截图 `target\v1-p2\restored.png`；`layouts.json` 同时保存每个 pane 的终端类型和 cwd。
- **重入修复**：连续窗口操作发现工具面板渲染期更新根实体、终端点击事件与容器激活顺序冲突；现已分别改为工作区快照和 `PaneEvent::Activated` + `window.defer`。修复后的连续点击/四向真实窗口回归仍待交互桌面恢复后补做。
- **自动化**：`cargo test -p cobdeck-v1` 12 项全绿；`cargo check -p cobdeck-v1`、`cargo clippy -p cobdeck-v1 --no-deps -- -D warnings`、`check-layers.ps1` 通过。
- **workspace 测试环境**：全量编译通过后，`cob-agent` 有 9 个测试因沿用的测试目录 `create_dir_all` 返回 Windows `ACCESS_DENIED` 失败；同一轮其余 101 项通过，失败点不在本次 P2 依赖链。

## 验证记录（2026-12-03，P5 第一段：diff 与预览）

本阶段在无交互桌面的 Linux 环境完成，真实窗口回归待 Windows 补做。

- **diff 数据一致**：显示补丁由 `cob_git::unified_patch` 从 `cob-git::FileDiff` 生成，新增 5 个单测覆盖修改/新增/删除/多 hunk/无改动；`cargo test -p cob-git` 73 项全绿。
- **hunk 操作**：暂存/取消暂存走 `apply_index_hunk_patch`；丢弃走 `revert_worktree_hunk` / `revert_index_hunk`，成功后保留正向补丁供“撤销上一次丢弃”；冲突文件检测来自 `GitRepo::status` 并禁用操作。
- **GIT 面板**：按 staged/unstaged 分成两段，点击行通过 `open_diff` 打开对应侧（已存在则聚焦并刷新）。
- **持久化**：`PaneRecord` 新增可选 `staged` / `orig_path` 与 `PaneKind::Diff`，旧布局文件仍可加载。
- **Markdown/图片/二进制**：预览走 `TextView`，图片重写与“不发起网络请求”由 `markdown.rs` 的纯函数保证（含本地/越界/符号链接/代码块单测）；图片文件直接渲染，非图片二进制显示提示。
- **自动化**：`cargo check -p cobdeck-v1`、`cargo clippy -p cobdeck-v1 -p cob-git --no-deps -- -D warnings`、`cargo fmt --all -- --check` 通过。
- **环境备注**：本机内存不足以链接 `cobdeck-v1` 的测试二进制（rustc OOM），v1 单测需在 Windows/大内存机器运行；同时给 `cob-git::RawSide` 补了 `#[derive(Debug)]`，使 Linux 下已有的 `#[cfg(unix)]` 权限测试可编译。

## 验证记录（2026-12-04，P4.1 单主机远程窗口）

本环境没有可连接的 SSH 服务器，端到端远程流程需在用户主机补验；以下为代码级与启动级证据。

- **编译/测试**：`cargo clippy -p cobdeck-v1 --no-deps -- -D warnings`、`cargo fmt --all -- --check`、`cargo test -p cobdeck-v1`（20 项全绿）、`scripts/check-layers.ps1` 通过。
- **启动**：`COBDECK_V1_STATE_DIR=target\v1-p4` 启动 `cobdeck-v1.exe`，窗口正常打开并写入 `workspaces.json` / `layouts.json`；日志只有 GPUI 的 DXGI 调试提示。
- **已实现**：SSH 表单（密码/信任新主机密钥/known_hosts 回退/别名解析）、每主机独立窗口与状态目录、每 tab 独立 SSH 终端（连接中/失败重试/cd 到工作区）、远程 FILES 懒加载、远程编辑器异步保存与 etag 冲突、远程 GIT 状态/暂存全部/取消暂存、远程文件名搜索。
- **待真实主机验证**：首次连接与 known_hosts、远程终端输入/IME/resize、远程编辑器保存与冲突、GIT 暂存、断线重连、切换工作区后的 SFTP 重试。

## 尚未实现（明确的 1.0 边界）

- 多主机窗口（主机注册表/侧栏主机行/移动主机到新窗口）、`last-session.json` 恢复、已保存 SSH 会话/私钥/OneKey、远程文件夹选择器（P4 剩余）；
- 远程 diff 标签与 hunk 操作、远程内容搜索、远程图片预览、远程文件操作、远程 agent 状态探测（P4 剩余）；
- 文件操作：新建/重命名/复制/删除（回收站/永久删除确认）、拖入移动、撤销栈（P5）；
- 工作区删除、重命名、分组、移动到新窗口（P5）；
- 文件内容搜索（目前只有文件名，P5）；
- Git 提交输入框（P5）；
- 窗口关闭时的脏缓冲保护（P3 之前需补；当前只保护标签/窗格关闭）；
- 终端选区/复制、鼠标上报、滚动条、链接、终端内搜索（P3）；
- 毛玻璃背景、`FrameBudget` 降级、reduced-motion（P6）；
- 中英文切换（P6；第一版界面文案为中文，gpui-kit 自带文案仍为英文）。

这些是 1.0 后续阶段的工作。阶段计划、组件对照与逐项验收标准见 [`docs/1.0-REFACTOR.md`](../../docs/1.0-REFACTOR.md)。
