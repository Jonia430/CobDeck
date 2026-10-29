# VS Code 对齐待办事项

更新于 2026-10-29。产品需求见 [PRD.md](PRD.md)，已确认的产品意图与架构取舍见 [PRODUCT.md](PRODUCT.md)；本文只记录实现待办，不改变 PRD 的产品目标。设计与已完成进度见 [VSCODE-PARITY.md](VSCODE-PARITY.md)。

## 2026-10-29 已修复

- 编辑器与 shell 之间的分界线在 Git diff 视图下可以拖动：拖动监听移到根视图，编辑器 panel 固定宽度并补 `min_w(0)`。
- 弹窗点击穿透：所有全屏 modal、右键菜单和全屏编辑器加 `occlude()`；添加工作区输入框不再被底层终端抢焦点。
- `run.ps1`：`apps/desktop` 增加 `default-run`，并在 `build.ps1 -Run` 显式 `--bin cobdeck`。
- GIT 变更列表改用 `uniform_list`，只渲染可见行；扁平化行模型按 revision 缓存，拖动/缩放时不再每帧重建数千行。

## P0：跨层基础

- [ ] `FilesService`：统一 Local/Remote 的 list/stat/read/write 与 create/rename/delete/copy。
  - 保持 `cob-explorer` 纯模型，不引入 async trait。
  - 本地同步 I/O 与远程 async SFTP 通过 desktop 层枚举分派。
  - 迁移 FILES、搜索、编辑器保存后，删除 app.rs 中分散的 `LocalFs`/`RemoteFs` 分支。
- [ ] 拆分 `apps/desktop/src/app.rs`：先机械移动（FILES、GIT、editor、settings、SSH），每步保持编译和测试通过。
- [x] Settings 模型补充 `scm.*`/`explorer.*` 选项：
  - `untrackedChanges`、`confirmDelete`、`autoReveal`
  - 排序、隐藏文件、exclude 的 UI 持久化
  - 远程 exclude 策略（settings exclude 已应用到远程 list；`.gitignore` 仍只在本地解析，因为 SFTP 不读取 ignore 文件）。

## P1：Explorer / FILES

- [x] 同名移动冲突确认弹窗；区分覆盖 / 取消 / 自动改名。
- [x] 远程目录复制：`RemoteFs::copy` 递归复制目录，符号链接跳过。
- [x] 远程非空目录删除：`RemoteFs::delete` 支持递归删除。
- [x] 远程文件变化刷新：窗口重新获得焦点时刷新远程树与 Git；操作后定向刷新。
- [x] 树内排序/过滤 UI（排序循环按钮、隐藏文件开关、文件名过滤框）。
- [x] Reveal in Explorer：`ExplorerState::reveal` + 自动展开祖先；`explorer.autoReveal` 可开关。
- [ ] 文件嵌套（file nesting）与自定义 badge 规则。
- [ ] 大仓库实测：100k 文件滚动帧率、展开耗时、选择批量操作的响应（性能基线与虚拟化见 P6）。
- [ ] 系统剪贴板（Windows CF_HDROP）：支持从 CobDeck 复制文件到 Explorer/其他应用。
- [ ] 回收站删除链路真实窗口验收：自动化进程里 `trash` crate 未生成回收站条目；需在 CobDeck GUI 中删除→检查回收站→Ctrl+Z 还原。

## P2：SCM / Git

- [x] SCM Action Button 真正接入 Commit / Commit & Push / Sync / Continue 动作。
- [x] 提交消息校验：空消息、长度/首行提示、smart commit、amend、signoff、Ctrl+Enter。
- [x] Quick Diff：编辑器 gutter 显示 added/modified/deleted 标记，点击标记打开 diff。
- [x] 分支管理：创建/删除/切换、upstream 显示、publish/sync；远程通过 `git -C` 执行。
- [x] 冲突处理：Merge 组打开文件、接受 ours/theirs、暂存即标记解决。
- [ ] 多仓库/多根 workspace。
- [ ] stash / worktree / timeline（stash 已实现，worktree/timeline 未做）。
- [ ] Git 装饰 tooltip、目录聚合颜色与更细的状态优先级。
- [x] 未跟踪文件 discard 的回收站/永久删除策略与确认（本地走回收站并可 Ctrl+Z；远程走 `git clean`）。

## P3：Search

- [x] search-specific include/exclude（与 FILES exclude 分离）。
- [x] 结果按文件分组、每文件命中计数、折叠。
- [x] `F4` / `Shift+F4` 下一个/上一个命中。
- [x] replace undo：Replace All 记录每个文件的原内容/编码/EOL，可在结果栏撤销。
- [x] 远程 Replace / Replace All：SFTP 读改写，保留远程 etag 冲突检测。
- [x] preserve case（`AB`），支持 `\u/\l/\U/\L` 与 `$1..$99`。
- [x] context lines、multiline、maxResults 设置；远程 context lines 明确降级（grep 输出无法区分上下文行）。
- [x] 搜索历史与最近查询 UI。
- [ ] Search Editor 或“在编辑器中打开结果”（可选）。

## P4：Editor

- [x] hot exit：dirty buffer 备份到 `backups/<workspace>.json`，下次启动恢复为 dirty。
- [x] 编码检测（UTF-8 BOM / UTF-16LE/BE），保存时保持原编码、BOM 与 EOL。
- [x] preview tab：单击预览、双击固定；`editor.previewTabs` 默认关闭以保持现有习惯。
- [x] 外部修改检测：干净文件自动 reload，dirty 文件显示 Reload / Keep / Overwrite，删除后 orphan。
- [x] 按 workspace 恢复 open editors / active file / 光标位置（`workspace-state.json`）。
- [x] find/replace 的 preserve case（`AB`）与 regex capture 替换。
- [ ] 大文件/长行/图片的视口渲染与性能边界（统一行模型与虚拟化见 P6）。
- [ ] diff 编辑器的 staged 侧 undo、错误恢复与冲突提示。

## P5：验证与文档

- [ ] GUI 冒烟：FILES 虚拟化拖放、内联输入 IME、搜索替换、Open Editors、目录 Git 装饰。
- [x] 远程 e2e：SFTP 测试覆盖递归复制、递归删除、编码/EOL 往返与 etag 冲突。
- [x] `cargo clippy --workspace --all-targets`：已补装 clippy 组件并运行；无 error，剩余为既有风格 warning。
- [x] 更新 README 的已知限制；macOS 回收站 restore 在 `LocalFs::restore_from_trash` 返回明确的 Unsupported，README 已写明。

## P6：渲染性能与渲染架构

- [ ] 统一编辑器内容行模型并虚拟化：
  - 普通编辑器目前按行构建（`take(5000)`），拖动/滚动时仍会重建大量行元素；改为扁平行模型 + `uniform_list`/视口渲染，保留光标、行号、find 高亮和 IME。
  - Git diff 目前一次性构建所有 hunk 行与 gap（`render_diff_body`）；把 diff 行、展开的 gap 行扁平化为统一行模型并虚拟化，同时把 `diff_focus_hunk` 和滚动定位迁移到扁平索引。
  - SEARCH 结果目前非虚拟化（最多 `maxResults` 行）；分组树扁平化后使用 `uniform_list`。
  - GIT 主列表已虚拟化并缓存行模型；如 branch/graph/stash 数量继续增长，也纳入同一行模型。
- [ ] 渲染隔离：把编辑器内容、GIT/SEARCH 面板等重内容放进独立 Entity view，宽度变化只触发布局而不是整棵根视图重建；避免拖动分界线时重跑所有面板的构建逻辑。
- [ ] 帧预算与回归基线：在 debug 构建中记录 render/layout/paint 耗时；为 2k+ Git 变更、10k diff 行、100k 文件树、20k 搜索结果建立手工或脚本基准，目标是拖动/滚动 60fps。
- [ ] 大文件/长行视口：普通编辑器超过 5000 行、超长行、图片查看器的渲染边界、降级提示与内存上限。
- [ ] 真实窗口自动化冒烟：把本次诊断用的 PowerShell 截图/点击/输入/拖动流程产品化为 `scripts/` 下的 smoke 脚本，覆盖 modal 输入、分界线拖动、GIT/SEARCH 和 diff。

## P7：PRD 产品缺口（原生 + SSH）

架构决策见 [PRODUCT.md](PRODUCT.md) 第 3 节：放弃的是带 VT/快照/WebSocket 的自研 Linux Server，以及浏览器、REST、服务端 Agent 托管、跨设备同步。远端 Linux 仍通过 SSH 作为运行环境。终端质量（DEC 2026 / reflow）见 P8，不并入 Explorer/SCM 对齐。

- [ ] **文件路径拖拽到终端/Agent 输入区**（PRD P2，参考产品缺失、需自研）：当前只有右键“插入路径”写入终端；FILES 拖拽用于移动/复制文件，不是把路径交给 Agent。
- [ ] **Agent 状态粒度**：确认是否需要工具调用历史、token 消耗、等待确认明细；当前只有 OSC 7501/133 + 启发式状态。
- [ ] **独立 Agent 对话/输入 pane**：确认终端 tab/pane 是否已满足 PRD 的“对话交互区”，还是需要专用输入区。
- [ ] 文件内容全屏：已支持（PRD P2 已完成），保留验收。
- [ ] 本地布局/会话恢复：已支持 `layouts.json` / `workspace-state.json`；跨设备同步按已确认架构不做。

## P8：终端质量（Ghostty 对照，非 VS Code 对齐）

产品结论见 [PRODUCT.md](PRODUCT.md) 第 3.1 节：单 VT 留在原生进程；不恢复 Linux headless 终端。实现对照 Ghostty（IO 独占写网格、渲染只快照、列宽 reflow、DEC 2026），细节见 [RESIZE.md](RESIZE.md)。

- [ ] **DEC 2026 synchronized output**：解析 `CSI ? 2026 h/l`；同步期间不发布半帧，结束后发完整 `Frame`。Claude Code 等会用它避免高速重绘撕裂。
- [ ] **soft-wrap reflow**：对照 Ghostty 的列宽 reflow；保证连续拖动时 soft-wrap 行重折且内容不重复。评估 `alacritty_terminal` 是否足够，或需要补 wrap 元数据。
- [ ] **ConPTY vs SSH 语义**：Windows 本地 ConPTY 自带屏缓冲，resize 不应从 scrollback 回拉行（Ghostty `resize_pull_scrollback = false`）；SSH 到 Linux 的真 PTY 可以 reflow scrollback。两边行为要分开测。
- [ ] **回归**：在现有「编号 token 恰好一次」之外，增加 TUI/Agent 类序列（CUP + DECSTBM 状态栏 + 高速输出）与连续列宽变化；不断言与 Ghostty 像素级一致，断言不丢、不重复、同步块不拆帧。
