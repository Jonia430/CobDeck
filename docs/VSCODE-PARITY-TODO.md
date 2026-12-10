# VS Code 对齐待办事项

更新于 2026-11-11。产品需求见 [PRD.md](PRD.md)，已确认的产品意图与架构取舍见 [PRODUCT.md](PRODUCT.md)；本文只记录实现待办，不改变 PRD 的产品目标。设计与已完成进度见 [VSCODE-PARITY.md](VSCODE-PARITY.md)。

> **优先级（2026-10-30 调整）**：**阶段一 = VS Code 对齐（功能 + 渲染性能）**，按下方 A1–A5 顺序推进；**阶段二 = shell / 终端 / Agent 打磨**（P3 真实 UI 验证、P7 剩余、P8）。Agent 归属、SSH 远端探测和诊断入口已完成并冻结，不在阶段一继续扩展。
>
> **2026-10-31 收口**：A1 已验收，A2 除多仓库/多根 workspace 外已完成；多仓库/多根、Search Editor、Entity 级渲染隔离均按产品决定**不做**。A3 的 diff 撤销与大文件/长行/图片边界已完成。
>
> **2026-10-31 阶段二启动**：shell / 终端 / Agent 打磨按下方 S1–S7 顺序推进，S1（真实 Agent UI 验证）优先；S1 的 Claude Code 部分已完成，其余 agent 待安装后继续。
>
> **2026-11-04 阶段一收口**：真实窗口帧预算基准与自动化冒烟已完成（见下方 2026-11-04 条目），阶段一全部结束；期间修复了 SEARCH 面板本地结果被硬截断为 100 条的缺陷。
>
> **2026-11-06 阶段二 Agent 范围收口**：Agent 支持只对齐 Herdr 内置的 6 个（Claude Code / Codex / Gemini / OpenCode / Cursor / Amp，均已实现），**不再扩展**。S1 剩余项只在这五个 CLI 装上后核对，不作为收口阻塞；S2 的额外屏幕区域不实现；S3（aider / crush / goose 等）不做；S4（BusyBox `ps`、容器内 sshd）已完成合成覆盖（见下方 2026-11-06 条目）。
>
> **2026-11-06 S7 完成**：SFTP 拖拽上传/下载已实现（Windows 优先）：拖入落到悬停目录、同名覆盖/跳过确认、流式进度与取消、拖出经本地暂存后交给 Windows 拖放；实现与测试见“已完成：SFTP 拖拽上传/下载”。
>
> **2026-11-07 S7 撤销（产品决定）**：拖拽上传/下载、`TRANSFERS` 传输条、`drag_out.rs`、`transfer.rs`、`app/transfers.rs` 与 `ExternalPaths` 拖入路径全部移除；Windows 资源管理器不接受第三方虚拟文件组，而预暂存方案无法用于大文件，继续投入只会增加复杂度。**右键 Download 也在同日移除**（改用另存为对话框后仍出现崩溃/权限问题，决定不再提供任何用户级传输入口）。保留 SFTP 浏览/编辑保存与 Git/搜索，以及应用内拖拽（终端路径插入、树内移动/复制）。下方 S7 与 2026-11-07 两节仅作历史记录。
>
> **2026-11-07 代码评审收口**：`CODE-REVIEW-2026-11-01.md` §9.7 的剩余 P1 已全部处理并提交（逐条落地、测试与接受理由见该文档 §9.22）。当前代码侧不再有评审遗留；剩余工作只有需外部环境/独立排期的四类：真实 Agent UI（其余 5 个 CLI 未安装）、真实 BusyBox/容器主机、干净 VM 兼容性与安装包、THEMING 外观系统（独立计划，见 `docs/THEMING.md`）。

## 2026-10-29 已修复

- 编辑器与 shell 之间的分界线在 Git diff 视图下可以拖动：拖动监听移到根视图，编辑器 panel 固定宽度并补 `min_w(0)`。
- 弹窗点击穿透：所有全屏 modal、右键菜单和全屏编辑器加 `occlude()`；添加工作区输入框不再被底层终端抢焦点。
- `run.ps1`：`apps/desktop` 增加 `default-run`，并在 `build.ps1 -Run` 显式 `--bin cobdeck`。
- GIT 变更列表改用 `uniform_list`，只渲染可见行；扁平化行模型按 revision 缓存，拖动/缩放时不再每帧重建数千行。
- DEC 2026 同步输出：`vte 0.15` 负责缓冲同步块；session actor 的 tick 补上 150ms 超时刷新，程序卡在同步块中不会冻结输出。
- 文件路径拖拽到终端：FILES/GIT 行可拖到任意终端 pane，插入按目标 shell 引用的绝对路径；拖拽不移动/复制文件。
- P8 回归：soft-wrap 连续列宽、同步状态栏 + CUP、DECSTBM 滚动区、SSH/ConPTY resize 均有测试。
- Agent 状态：按 Herdr 的屏幕清单模型实现 `cob-agent::detect`（Claude Code / Codex），actor 每 100ms 读取可见屏幕；确认不做 token/工具历史，终端即交互区。
- 本地 pane 的 Agent 归属：`cob-agent::process` 进程树匹配 + `cob-session` 监听线程（Windows Toolhelp/命令行，Linux `/proc`）；进程是唯一归属来源，输入命令不参与，agent 进程退出后清除徽标；详见 [AGENT-STATUS.md](AGENT-STATUS.md)。
- SSH pane 的 Agent 归属：`SshControl::probe_agent` 用 exec 通道的 `echo $$` + `ps` 定位连接 sshd 的整棵进程树，复用同一套匹配规则；探测失败保持现有徽标，pane 关闭后监听自动停止。
- 状态诊断：`SessionMeta.diagnostics`（命中规则、`visible_*`、集成上报年龄、判定层）+ 命令面板 **Explain agent state** 只读弹窗，对应 Herdr 的 `agent explain`。

## 2026-10-30 已完成

- FILES 系统剪贴板：本地复制写入 Windows `CF_HDROP`（`DROPFILES` 头部 + UTF-16 双 NUL 列表），可直接粘贴到资源管理器/其他应用；剪切与 SSH 远程路径仍走应用内剪贴板。`apps/desktop/src/clipboard.rs` 带 DROPFILES 布局单测和一个手动剪贴板回环测试。
- FILES 文件嵌套与自定义 badge：`explorer.file_nesting` + `explorer.file_nesting_patterns`（`${capture}`、逗号分隔子模式、多级嵌套、默认 VS Code 规则）把相关文件收进父文件；`explorer.badges` 用 glob 定义角标文字/颜色。模型在 `cob-explorer`（`glob.rs` / `nesting.rs`），嵌套是可见行的纯投影，树本身仍保存真实路径，因此选择、拖放、Reveal、过滤都复用原有逻辑；Settings 新增两个开关。
- Git 装饰收口（A2.1）：冲突改用 `!`，不再与未跟踪的 `U` 混淆（`GitFile.kind` 现在正确区分 untracked / conflict / ignored）；FILES badge 悬停显示状态、已暂存/未暂存、重命名来源和路径；目录聚合按 `! > D > M > T > R > C > A > U > I` 取最严重状态，颜色向面板混合表示“继承来的”状态，tooltip 给出各状态计数。
- Worktree / Timeline 移除（2026-10-30，产品决定）：这两个区是 VS Code 对齐阶段加的，PRD/PRODUCT 只要求 Git 变更查看与暂存/提交，实际使用频率低。已删除 GIT 面板的 WORKTREES 与 TIMELINE 分区、相关状态/快捷键/异步刷新，以及 `cob-git` 的 `GitWorktree`、`parse_worktrees`、`worktrees/add_worktree/remove_worktree`、`file_log` 和对应测试。GIT 面板保留变更/暂存、提交、分支和提交历史。
- 优先级调整：阶段一先做 VS Code 对齐（A1–A5），shell/终端/Agent 打磨移到阶段二。
- `app.rs` 机械拆分完成：新增 `src/app/` 子模块（FILES、SCM、SEARCH、editor、settings、SSH、workspaces、dock、shell、modals、keys、context_menu、panes、palette），`app.rs` 22,308 → 4,172 行；子模块通过 `use super::*` 共享父模块类型，跨模块方法为 `pub(super)`，行为不变，每步构建通过、最终测试全绿。
- 编辑器渲染虚拟化（A4 第一项）：普通编辑器不再每帧构建最多 5000 个行元素，改为 `EditorLineIndex`（每行字节范围 + 最大列数）+ `uniform_list`，只渲染可见行；行高 18px、padding 仍在列表内，因此 `editor_line_column` 的点击映射不变；滚动由独立的 `UniformListScrollHandle` 承载，光标 reveal 与打开文件回顶走 `scroll_to_item`。行索引按 `(path, version)` 缓存，切换/重载文件时清空。
- diff 与 SEARCH 虚拟化（A4 第二、三项）：diff 把 hunk 行、gap 切换行、展开上下文行扁平化为 18px 的 `DiffListRow`，`render_diff_body` 改用 `uniform_list`，`diff_focus_hunk` 迁移到扁平索引；SEARCH 把分组头、命中行、上下文行扁平化为 22px 的 `SearchListRow` 并使用 `uniform_list`。两者都只构造可见行，并新增扁平模型的单元测试。
- 帧预算（A4 第五项，构造阶段）：`FrameBudget` 统计根视图 `render` 构造耗时，debug 构建每 300 帧写一次 `log::debug!` 摘要（`RUST_LOG=debug`）。layout/paint 不在 GPUI 公开 API 内，未覆盖。
- 渲染隔离（A4 第四项）：完成数据层隔离（虚拟化 + 行索引缓存）；Entity 级隔离（把面板放进独立 view）2026-10-31 评估后在 GPUI 0.2.2 上不可行，决定不做，证据见 P6。

## 2026-10-31 已完成

- A5 GUI 冒烟（真实窗口）：FILES 虚拟化拖放（树内移动到目录、拖到终端插入带引号的绝对路径）、内联新建的 IME 组合输入（拼音候选提交为中文文件名并创建成功）、SEARCH Replace All 与一步撤销、Open Editors（计数、切换、dirty 圆点、Ctrl+S 保存）、目录 Git 装饰（`M` 字母与汇总 tooltip）均通过。截图证据在 `target/a5/`（构建产物目录，不入库）。
- 修复 Replace All 崩溃（A5 冒烟发现）：替换后 `reload_open_files` 用 `OpenFile::from_content` 重建缓冲，version 归零，虚拟化编辑器仍拿旧文本的 `EditorLineIndex` 切片，`start byte index 31 is out of bounds for string of length 30` 直接 panic。现在 `EditorLineIndex` 保存原文本字节长度，`fits()` 拒绝长度不匹配的缓存；`reload_open_files`、外部修改 reload 和 workspace 切换都会清空缓存；新增 `editor_line_index_rejects_a_shorter_reloaded_buffer` 单测。
- 回收站删除安全化（A5 验收发现，2026-10-31 二次修订）：`trash` 5.x 在 Windows 用 `IFileOperation` 并屏蔽全部 UI，无法回收时会静默永久删除——自动化会话（Low 完整性，不能写 `$Recycle.Bin`）里删除文件既没有回收站条目也没有提示。第一版改成 `SHFileOperationW`（`FOF_ALLOWUNDO | FOF_SILENT | FOF_WANTNUKEWARNING`），虽然不会再静默，但会在 CobDeck 确认框之后再弹一个系统“确实要永久删除吗”，而且 `windows_trash` 用 `spawn().join()` 从 UI 线程等结果，弹框期间主窗口一直“未响应”。现在：`LocalFs::can_recycle` 预先探测 `$Recycle.Bin\<SID>` 能否写入，删除对话框据此承诺“移到回收站”或明确提示“永久删除且无法撤销”；Shell 调用改为 `FOF_SILENT | FOF_NOCONFIRMATION | FOF_ALLOWUNDO`（不弹任何系统框），`delete_to_trash` 用回收站 `$I` 元数据确认结果并返回 `DeleteOutcome`，只有 `Recycled` 才记 `Ctrl+Z`；删除在工作线程执行，UI 只等 channel。新增 `the_recycle_probe_names_the_token_sid_folder` 与 `delete_reports_what_happened_to_the_entry` 单测。
- diff 撤销与错误恢复（A3 第一项）：hunk 还原成功后记录其前向 patch，diff 头部出现 **撤销还原**，`Ctrl+Z` 也可触发；本地/远程、工作区/暂存区四个路径都通过 `git apply`（必要时 `--cached`）恢复，`cob-git` 新增 `apply_worktree_patch` / `apply_index_patch` 及往返单测。还原失败时错误横幅提供 **重新加载**；`git apply` 冲突/过期错误统一提示“改动已无法应用，请重新加载”。`load_diff` 失败不再让 tab 永久停在 `busy`，而是把错误落到该 diff 视图；有未解决冲突的文件禁止按 hunk 丢弃，提示先解决冲突。还原最后一个 hunk 后 diff 保留为“没有文本更改”状态，以便撤销。
- 大文件 / 长行 / 图片边界（A3 第二项）：编辑器行索引上限从 5,000 提到 100,000 行，超出时在顶部显示“仅显示前 N / M 行”，不再静默丢掉尾部；单行按 4,000 列裁切并加省略号，`max_columns` 同步封顶，避免压缩/混淆文件把一行铺成数百万像素。图片查看器在交给 GPUI 解码前读取文件头：PNG/JPEG/GIF/BMP/WEBP 像素数超过 3,200 万或文件超过 32 MB 时拒绝预览并提示用外部程序打开，防止解压炸弹耗尽内存；其余格式只按文件大小限制。新增 `app/image_info.rs` 纯探测函数与 5 个单测。
- stash 内容查看：点击 GIT 面板的储藏行打开只读统一 diff（与提交历史同样的 `git show` 视图）；本地走 `cob-git::stash_diff`（`--include-untracked`，旧版 Git 自动降级），远程走 `git -C ... stash show`。apply / pop / drop 按钮各自阻止事件冒泡，避免顺带打开 diff。新增 `stash_diff_shows_tracked_and_untracked_changes` 单测。
- 帧预算基准入口：`FrameBudget` 现在在 release 构建里也能通过 `COBDECK_FRAME_BUDGET=1`（配合 `RUST_LOG=debug`）输出构造耗时摘要，供真实窗口 60fps 基准使用；仍只覆盖构造阶段。
- 编辑器标签栏（2026-10-31）：标签右键菜单按 VS Code 补齐——**关闭标签 / 关闭其他 / 关闭右侧 / 关闭左侧 / 关闭已保存 / 全部关闭**，以及 **复制路径 / 复制相对路径 / 在文件树中显示 / 固定预览标签**（按路径定位，关闭前自动落盘，保存失败会保留该标签；diff 标签解析到其源文件，远程路径使用远端根，commit 等生成视图禁用路径操作）；移除 FILES 顶部 OPEN EDITORS 列表和“全部保存 / 全部关闭”入口（默认 350ms 自动保存已覆盖保存需求）；标签行改为横向滚动容器，鼠标滚轮上下滚动即左右移动标签，最右侧 `▾` 打开已打开文件列表（dirty 圆点、当前项打勾），点击直接切换并自动滚动到该标签。关闭范围是纯函数 `editor_close_targets`，带单测。
- S1 真实 Agent UI 验证（Claude Code 部分，2026-10-31）：新增 opt-in 采集器 `crates/cob-session/tests/agent_ui_capture.rs`，在 ConPTY 中启动 PowerShell → `claude`，按场景驱动键盘并记录可见屏幕 + `SessionMeta` 判定层 + `detect()` 结果（产物在 `crates/cob-session/target/agent-ui/`，不入库；`COBDECK_AGENT_UI_CAPTURE=1 cargo test -p cob-session --test agent_ui_capture -- --ignored --nocapture`）。实测 Claude Code 2.1.316 后修正三处：审批框按工具措辞（“Do you want to create …?”）改用 `permission_prompt`（原先只靠 `amend_hint` 兜底）、首启目录信任对话框新增 `workspace_trust`、`/btw` 覆盖层改为整屏匹配的 `Skip` 规则（短答案不再卡 Working，长答案不再提前 Idle）。新增 4 个合成屏幕测试；证据与逐场景结论见 [AGENT-STATUS.md](AGENT-STATUS.md)。Codex / Gemini / OpenCode / Cursor / Amp 未安装，仍未实测。
- S5 决定（2026-10-31）：ConPTY 与 SSH 继续共用同一 VT 语义，接受与 Ghostty 的已知偏差（`alacritty_terminal 0.26` 无 `resize_pull_scrollback` 开关），当时决定不 patch/vendor 依赖；2026-11-17 的唯一例外是 vendor 顶部折行锚定修复（[PATCHES.md](../vendor/alacritty_terminal/PATCHES.md)），no-pull 仍未 patch。原因与 resize 测试契约见 [RESIZE.md](RESIZE.md)。S2 经 S1 结论确认暂不需要新增 `prompt_box_body` / prompt marker / `osc_progress` 区域（S1 只发现 `/btw` 的区域近似问题，已用整屏规则修正）。
- `cargo test --workspace`：350 通过、0 失败、3 ignored（2026-10-31，含 S1 新增的 4 个屏幕规则单测与 1 个 opt-in 采集器）。
- 阶段一收口（2026-10-31）：A1 已验收；A2 的多仓库/多根 workspace、A3 的 Search Editor、A4 的 Entity 级渲染隔离均决定不做；A3 的 diff 撤销与大文件/长行/图片边界已完成；阶段一的功能与验证项均已完成。

## 2026-11-04 已完成

- 真实窗口帧预算基准（P6 收口）：新增 `scripts\bench-fixture.ps1`（10 万文件树、2001 个 Git 变更、10,000 行 diff、20,000 条搜索命中）、`scripts\ui.ps1`（DPI-aware 窗口驱动）和 `scripts\smoke.ps1`（每阶段独立状态目录、截图、解析 `frame budget`）。release 构建在 1615×909 逻辑窗口 / 150% DPI 下的元素树构造耗时（FilesService 重构后复测）：文件树 0.31 ms（max 1.34）、GIT 2001 变更 0.12 ms（max 2.10）、SEARCH 20000 命中 0.12 ms（max 2.37）、10k 行 diff 0.17 ms（max 2.18），全部远低于 16.7 ms；截图与报告在 `target\smoke\`（构建产物，不入库）。该计时只覆盖元素构造，GPUI 的 layout/paint 不在应用内。
- 修复 SEARCH 面板本地结果被硬截断为 100 条：`start_local_file_search` 现在只在 FILES 快捷搜索时截断，SEARCH 面板按 `search.max_results` 返回（与远程 grep 一致）；新增 `local_search_limit` 单测，真实窗口验证显示 `20000 results · 200 files`。
- `COBDECK_STATE_DIR` 现在同时决定应用状态目录、日志和 panic 文件（此前只传给子 shell），自动化运行不再读写用户配置；`smoke.ps1 -Scenario smoke` 可在小仓库上跑功能冒烟。

## 2026-11-05 已完成

- S6 FilesService 收敛（搜索 / 替换 / 文件操作）：
  - `FilesService` 新增 `find_names`、`search`、`replace_one`、`replace_all`、`restore_replacements`、`copy`、`upload`、`exists`、`paste`、`restore_from_trash`；`FsReply::resolve` 让同一段异步逻辑同时服务本地 `Ready` 与远程 `Pending`。
  - SEARCH 面板、命令面板 `?` 内容搜索与普通文件名搜索不再各自实现 walker / grep；`start_file_search` 只消费 `ServiceSearch`，本地名称+内容与远程 `find`/`grep` 输出形状一致。
  - 复制/移动统一 `FilesService::paste`：冲突探测、`name copy` 命名、本地回收站覆盖与 undo 顺序、远程 rename-aside + 失败回滚都在服务内；`app/files.rs` 不再保留两套粘贴实现。
  - 拖入上传本地走 `std::fs::copy`（流式），远程走 SFTP；新增 `LocalFs::write_bytes` 与远程 `write_file` 对齐。
  - 工作区恢复读取与 hot-exit 合并改走 `FilesService`（启动恢复仍是本地同步路径，远程条目由 pane 重连恢复）。
  - 回归测试：`fs_service` 新增 10 条（搜索、行/字节替换、Replace One/All 撤销、复制命名、移动冲突、Keep Both、上传），`cob-fs` 新增原始字节写入测试。
- S6 收尾（剩余直连后端调用全部走服务）：
  - 远程下载改为 `FilesService::download`：目标目录取本机 Downloads（`dirs::download_dir()`，回退 home），用 `create_new` 打开，并发下不会覆盖同名文件；此前把远程 workspace 根当本地目录，会写到 `<盘符>:\home\user\...`。
  - `reveal_local_path` 的逐层展开改走 `FilesService::list`（本地 `Ready`，远程 `Pending` 同一段代码）。
  - 文件 undo 改走 `trash` / `rename` / `restore_from_trash`；`trash` 单独保留同步入口，因为 undo 在 UI 线程执行，而 `delete` 对本地走工作线程。
  - 编辑器 diff 的远端工作区读取改走新增的 `FilesService::read_raw`（原始字节 + etag/mtime/size/编码/EOL），不再直接调 `RemoteFs::read_file`；`RemoteFs::connect` 仅作为“活动 pane 尚无 SFTP 句柄”时给 diff 建通道的兜底。
  - 回归测试：`fs_service` 新增 2 条（本地下载拒绝且不落盘、本地服务无远端句柄）；`cargo test -p cobdeck` 173 通过、0 失败。
- `cargo test --workspace` 全绿（cobdeck 169 通过、0 失败；cob-fs 16、cob-search、cob-explorer 等全部通过；本机 Linux 下 `cfg(windows)` 用例不计入）。`cargo fmt --all -- --check` 通过；clippy 无新增 warning（既有风格 warning 未动）。
- S6 收尾后的基线：`cargo test --workspace` 550 通过、4 失败，4 条全是本机环境问题（包目录被拒绝创建测试目录的 `cob-agent` pathext 与 `cob-session` actor/process 用例），不涉及本次改动；`cargo fmt --all -- --check` 通过，`cargo clippy -p cobdeck --all-targets` 在改动文件上无 warning。
- 真实主机验证（Alibaba Cloud Linux 8 / `5.10.134` / OpenSSH + procps-ng 3.3.15，密码认证）：
  - `crates/cob-ssh/tests/remote_probe_e2e.rs` 全通过：空基线为 `Snapshot(None)`，临时改名的 `claude` 进程被 `Direct` 归属（pid 与名称正确），退出后徽标清除，临时文件由测试自己删除。
  - 新增 opt-in 的 `cobdeck::fs_service::remote_e2e`：在真实主机 `/tmp` 下建临时工作区，依次跑 create/write/read、Quick Open 名称搜索、`grep -n` 内容搜索、Replace All、上传、下载、复制、移动、递归删除，全部通过（本机与远端两边都清理）。命令与环境变量见 `CLAUDE.md` 的 Tests 段。
  - 验证中发现并修复一个真实缺陷：远程窗口的 **`Ctrl+P` 文件名搜索永远为空**——`FilesService::find_names` 的远程分支直接返回空表（注释也写着“只服务本地”），而命令面板不加 `?` 时只走这条路。现在远程复用 Matches 计划的 `find` 列表并返回按相关度排序的名字，回归由 `remote_e2e` 的 `find_names` 断言覆盖。
  - **待测**：远程窗口的 GUI 冒烟（点工作区 `+` 菜单的 SSH 连接 → 登录表单 → 远程窗口 → FILES 粘贴/上传、SEARCH 替换、编辑器保存）尚未做；本次只验证到 SSH/探测层与服务层。窗口自动化在本机受中文 IME 干扰（`scripts\ui.ps1 -Action type` 的 ASCII 会被候选字替换），且表单还需要真实点击与“Trust a new host key”复选框，建议人工跑一遍或先关 IME 再扩 `smoke.ps1`。
- 修复 Windows 本地 pane 的 Agent 归属与状态显示（用户报告“设置显示 claude 已安装，但 pane 不显示 Agent”）：
  - `cob-session` 的监听线程此前把 `scan` 的 `Ok(None)` 同时当作“shell 消失”和“没有 agent”，pane 打开约 2.25 秒内没有 agent 就停止轮询，之后启动的 `claude` 永远不会被发现。现在 `ScanOutcome::{ShellMissing, Agents}` 只允许 shell 真正消失时结束监听；新增 `watcher_keeps_polling_until_an_agent_starts_later`（shell 空转超过 3 个轮询周期后再启动 agent）。
  - `TerminalView` 只通知自身，根视图不会因 `SessionEvent::Meta` 重绘，侧栏 Agent 列表/徽标会停留在旧状态（Agent 退出后仍显示）。现在可见字段（agent / 状态 / 标题）变化时发出 `TerminalViewEvent::MetaChanged`，应用订阅后 `cx.notify()`；本地、恢复、远程三种 pane 共用同一订阅。
  - 验证：用独立 `COBDECK_STATE_DIR` 启动真实 exe，pane 先空转 5 秒再启动 `claude.exe`，侧栏在无任何交互下出现 “Claude Code” 徽标，退出后恢复 “no agents”；`cargo test --workspace` 555 通过、0 失败。

## 2026-11-01 已完成

- 侧栏 Agent 监控与按工作区显示终端（产品决定）：默认只列出 `meta.agent` 有值的会话；工作区标题右键 **显示终端** 开关按工作区持久化到 `state.json`（`show_terminals`，旧文件缺字段按 `false`）。Agent 行标题优先使用 Agent 发布的会话主题（去掉 `✳` / `◐` / `⠋` 等状态符号），没有主题时显示 Agent 名称，不再显示 `Windows PowerShell`；标题是主题时行尾附带 Agent 徽标。
- Tab 默认标题编号：本地/SSH 新 tab 统一取当前工作区最小的空闲正整数（`1`、`2`、`3`…），不再使用 pane 的 shell 名；新 tab 对话框输入的名字仍优先。纯函数 `next_numbered_title` 带单测。
- Agent 归属改为**只认进程**（用户反馈：空服务器输入 `claude` 出现假会话）：删除输入行解析（`LineEditor`、`is_agent_exit`）和“命令兜底”；`recognize_command` 只用于解析进程命令行里的 shell 包装。本地监听线程和 SSH 探测都会在“没有 agent”时上报并清除现有徽标；探测 `Unavailable` 时不回退到输入命令，该 pane 暂时没有 Agent 归属。新增 `a_typed_agent_command_does_not_create_an_agent` 与 `the_process_probe_is_the_only_attribution_source` 两个 actor 测试；macOS 本地没有进程枚举，因此本地 pane 不再显示 Agent（SSH pane 不受影响）。
- SSH 探测支持 fish 登录 shell：`PS_COMMAND` 改为 `sh -c '…'`，`identify_agent_from_ps` 从探测 shell 向上最多 4 层找根：优先按进程名识别 `sshd` / `sshd-session` / `dropbear` 且要求有其他子进程，名称不可用时退回“除探测分支外还有交互 shell 兄弟”的判断；交互 shell 用 `-fish` / `-bash` / `-zsh` 等名称识别，`sftp-server` 等非 shell 兄弟会被忽略，登录程序是 tmux/screen 时也能找到根。新增合成测试 `remote_probe_supports_a_fish_login_shell_through_the_sh_wrapper`、`remote_probe_finds_the_sshd_root_without_a_shell_sibling`。主机仍需 `sh` 与可用的 `ps`。
- `cargo test --workspace`：369 通过、0 失败、3 ignored。

## 执行顺序（2026-10-30）

阶段一的目标是让文件 / Git / 编辑器 / 搜索达到 VS Code 对齐的功能与性能下限；shell、终端质量和 Agent 状态打磨统一放到阶段二。

### 阶段一：VS Code 对齐

1. **A1 FILES 功能收口**
   - [x] Windows `CF_HDROP` 系统剪贴板：FILES 复制本地文件后可粘贴到资源管理器/其他应用；
   - [x] file nesting 与自定义 badge 规则；
   - [x] 回收站删除的真实窗口验收、100k 文件滚动/展开实测（2026-10-31 验收通过）。
2. **A2 SCM / Git 功能收口**
   - [x] Git 装饰 tooltip、目录聚合颜色、更细的状态优先级；
   - [x] worktree / timeline（已按产品决定于 2026-10-30 移除，见“已完成”）；
   - [x] ~~多仓库 / 多根 workspace~~：2026-10-31 产品决定**不做**。单根 workspace 是 PRD 的工作单位；多根需要改 `cob-workspace` 模型、FILES/搜索/编辑器路径作用域和 `git` 状态，收益不足以支撑。
3. **A3 Editor / diff 功能边界**
   - [x] diff 编辑器 staged 侧 undo、错误恢复与冲突提示（2026-10-31，见“已完成”）；
   - [x] 大文件 / 超长行 / 图片查看器的视口渲染、降级与内存上限（2026-10-31，见“已完成”）；
   - [x] ~~Search Editor~~：2026-10-31 决定不做。现有 SEARCH 面板已经覆盖“结果列表 + 点击打开源文件编辑”，完整版需要多文件写回与冲突处理，只读汇总版使用频率不足以证明维护成本。
4. **A4 渲染性能（P6）**
   - 前置：`app.rs` 机械拆分（P0 第二项）——已完成（2026-10-30）；
   - 编辑器行模型统一 + 虚拟化（已完成）→ diff 行模型扁平化 + 虚拟化（已完成）→ SEARCH 结果虚拟化（已完成）→ 渲染隔离（数据层已完成，Entity 级评估后不做）→ 帧预算基线（构造阶段已接入）。
5. **A5 验证收口**
   - GUI 冒烟：FILES 虚拟化拖放、内联输入 IME、搜索替换、Open Editors、目录 Git 装饰——已完成（2026-10-31），期间修复 Replace All 的行索引越界崩溃；
   - 回收站验收（2026-10-31 通过）：删除对话框只问一次——`can_recycle` 探测 `$Recycle.Bin\<SID>` 可写时承诺“移到回收站”，不可写时直接提示“永久删除且无法撤销”，Shell 不再弹第二个框；Low 完整性会话走 `Permanent` 分支并跳过 `Ctrl+Z`，普通权限窗口的“删除→检查回收站→Ctrl+Z 还原”已人工验证；
   - **2026-11-06 修订**：探测只用于对话框措辞，不再决定是否永久删除。删除一律先交给 Shell（`SHFileOperationW` + `FOF_ALLOWUNDO`）；探测不可写时附加 `FOF_WANTNUKEWARNING`，由 Windows 在真正永久删除前再确认。`TrashPrompt::Silent` 的调用方（撤销、Git 丢弃、测试）在回收站不可写时直接失败、文件保留，绝不静默销毁；`newest_recycle_entry` 在 `$Recycle.Bin` 根目录不可列举时回退到当前用户自己的 SID 文件夹；`can_recycle` 在卷已有回收站根目录时会补建缺失的 per-user 文件夹。
   - `cargo test --workspace` 全绿（2026-10-31：346 通过、2 ignored）。

### 阶段二：shell / 终端 / Agent 打磨（阶段一完成后再排）

阶段一已收口（2026-11-04 补齐真实窗口基准）。阶段二按以下顺序推进，每项完成时保持 `cargo test --workspace` 全绿并更新 [AGENT-STATUS.md](AGENT-STATUS.md) 的验证记录：

1. **S1 真实 Agent UI 验证（P3，最高优先级）**：先 Claude Code，再 Codex，再 Gemini / OpenCode / Cursor / Amp（**仅这 6 个，范围已冻结**）。逐项核对审批框、transcript viewer、窄窗口换行、`/btw`、启动与退出清徽标；用命令面板 **Explain agent state** 观察命中规则、可见证据和判定层。误报/漏报固化为 `cob-agent::detect` 的合成屏幕测试，并记录到 AGENT-STATUS.md。
   - Claude Code（2.1.316）已完成（2026-10-31）：采集器、逐场景结论与三处规则修正见 [AGENT-STATUS.md](AGENT-STATUS.md)。其余五个 agent 待安装后沿用 `agent_ui_capture.rs` 逐项核对；未安装时不另找替代品，也不影响阶段二其余项收口。
2. **S2 屏幕清单缺失区域（P4，由 S1 结论驱动）**：`osc_progress`（OSC 9;4）、`prompt_box_body`、`after_last_prompt_marker` / `before_current_prompt_marker`、`last_non_empty_above_prompt_box`。目前用 `whole_recent` / `bottom_non_empty_lines` 近似；只有 S1 证明近似会误判时才实现，避免为对齐而过度设计。
   - 2026-10-31：S1 只发现 `/btw` 的 `bottom_non_empty_lines` 近似问题，已改用整屏匹配修正；暂无证据表明需要新增这些区域，保持不实现。
   - 2026-11-06：随 Agent 范围冻结，**决定不实现**。真要实现需要让 `cob-term` 帧快照额外暴露 OSC 9;4 进度与提示符行范围，改动终端内核换不来可验证的收益；若将来真实误判出现，先在 `detect.rs` 里加合成用例，再按需打开。
3. **S3 更多 agent 清单（P4，2026-11-06 取消）**：原计划的 aider / crush / goose 不做。Agent 支持只覆盖 Herdr 内置的 6 个，不新增清单；这条只保留为决策记录。
4. **S4 远端边缘环境（2026-11-06 完成合成覆盖）**：BusyBox `ps`（字段/列差异）、容器内 sshd（进程树布局不同）、fish 登录 shell（`$$` 不可用）。产物是 `identify_agent_from_ps` 的合成输入测试、`probe_agent` 的安全降级，以及可选的真实主机 e2e。
   - 2026-11-01 完成 fish：探测命令改为 `sh -c '…'`，从探测 shell 向上走最多 4 层找到同时拥有交互 shell 兄弟的 sshd 根；合成测试覆盖 `fish -c sh -c …` 与非 shell 兄弟。
   - 2026-11-06 完成 BusyBox / 容器：`ps` 命令链改为全程宽输出（`-ww` / `-w`，避免无 TTY 时 80 列截断），去掉 BusyBox 语义不同的 `-e`；`probe_root` 遇到 sshd 命名的祖先就停止，不再爬到监听器（容器里 `sshd -D` 常是 PID 1，会串到其他会话）；BusyBox applet 登录 shell（`busybox sh` / `ash` / `hush`）纳入识别。真实 BusyBox/容器主机仍未实测（见下方 2026-11-06 条目）。
5. **S5 ConPTY vs SSH 语义（P8，决策项）**：默认按“接受与 Ghostty 的已知偏差”收口并写清文档；只有出现明确用户影响时才 patch/vendor `alacritty_terminal` 暴露 `resize_pull_scrollback`。
   - 2026-10-31 决定：接受已知偏差，不 fork/patch 依赖；原因、现状与 resize 测试契约见 [RESIZE.md](RESIZE.md)。出现明确用户影响时再评估。2026-11-17：因为“首个 pane 首行随尺寸变化”出现明确用户影响，已 vendor 并只修顶部折行锚定（`vendor/alacritty_terminal/PATCHES.md`）；no-pull 语义仍未 patch。
6. **S6 支撑：FilesService 统一 Local/Remote（P0）**：统一 list/stat/read/write 与 create/rename/delete/copy，迁移 FILES、搜索、编辑器保存，删除分散的 `LocalFs`/`RemoteFs` 分支。它是 S7 的前置。2026-11-04 已完成后端门面、FILES 树/渲染与编辑器打开/保存；2026-11-05 完成搜索/替换引擎、Quick Open 名称搜索、工作区恢复读取、复制/移动冲突流程与上传。剩余直连后端调用（下载、本地 reveal、本地文件 undo、diff 读取）已于同日全部走服务，见下方“2026-11-05 已完成”。
7. **S7 SFTP 拖拽上传/下载（2026-11-06 完成，2026-11-07 撤销）**：Windows 资源管理器不接受第三方虚拟文件组，预暂存又无法用于大文件，产品决定移除整个拖拽传输功能；保留右键 Download。历史实现与测试见本文“已完成：SFTP 拖拽上传/下载”。

穿插验证项（不阻塞阶段二功能）：真实窗口帧预算已由 `scripts\smoke.ps1` 自动化（2026-11-04），100k 文件大仓库的批量选择响应仍需人工实测。

## P0：跨层基础

- [x] `FilesService`：统一 Local/Remote 的 list/stat/read/write 与 create/rename/delete/copy。
  - 保持 `cob-explorer` 纯模型，不引入 async trait。
  - 本地同步 I/O 与远程 async SFTP 通过 desktop 层枚举分派。
  - 迁移 FILES、搜索、编辑器保存后，删除 app.rs 中分散的 `LocalFs`/`RemoteFs` 分支。
  - **2026-11-04 进度（部分完成）**：新增 `apps/desktop/src/fs_service.rs`（`FilesService::{Local,Remote}` + `FsReply::{Ready,Pending}`，远程结果/错误映射为 `cob-fs` 类型），list/read/write/create/create_dir/rename/delete 已归一；FILES 的本地/远程树合并为一个 `TreeState` + 单个 `tree_scroll`，`render_files`/`sync_tree`/`reload_tree`/`refresh_tree_dir`/`toggle_dir` 单一路径；内联新建/重命名、删除对话框、编辑器打开（`open_at` + `OpenFile::from_service`）与保存/两处 reload 都走服务；本地删除仍在工作线程执行（服务内分派）。
  - **2026-11-05 进度（S6 清单完成）**：`find_names` / `search` / `replace_one` / `replace_all` / `restore_replacements` 把本地 walker、远程 grep、Replace 与 Quick Open 名称搜索收进服务；`paste` 统一复制/移动的冲突探测、`name copy` 命名、覆盖策略（本地回收站、远程 rename-aside）与 undo 顺序；`upload` 统一本地流式复制与 SFTP 上传；`exists` / `copy` / `restore_from_trash` 补进门面；工作区恢复读取与 hot-exit 合并改走服务。`LocalFs::write_bytes` 让本地原始字节写入与远程对齐。
  - **2026-11-05 收尾完成**：`download_remote_file` 改走 `FilesService::download`（下载到本机 Downloads，`create_new` 防覆盖）；`reveal_local_path` 走 `list`；文件 undo 走 `trash` / `rename` / `restore_from_trash`；编辑器 diff 的远端读取走新增的 `read_raw`（原始字节 + etag/编码/EOL）。仅剩 `RemoteFs::connect` 作为“活动 pane 尚无 SFTP 句柄”时给 diff 建通道的兜底。
- [x] 拆分 `apps/desktop/src/app.rs`：先机械移动（FILES、GIT、editor、settings、SSH），每步保持编译和测试通过。
  - 2026-10-30 完成：拆成 `src/app/` 下 15 个子模块（files、scm、search、editor、settings、ssh、workspaces、dock、shell、modals、keys、context_menu、panes、palette，加原有 connections），`app.rs` 从 22,308 行降到 4,172 行；每步 `cargo build` 通过，最终 `cargo fmt` 干净、`cargo test --workspace` 334 通过。
- [x] Settings 模型补充 `scm.*`/`explorer.*` 选项：
  - `untrackedChanges`、`confirmDelete`、`autoReveal`
  - 排序、隐藏文件、exclude 的 UI 持久化
  - 远程 exclude 策略（settings exclude 已应用到远程 list；`.gitignore` 仍只在本地解析，因为 SFTP 不读取 ignore 文件）。

## P1：Explorer / FILES

- [ ] [FILES 路径索引方案](FILE-INDEX-PLAN.md)：第一阶段已实现稀疏已加载目录索引、最近祖先刷新、事件批次兜底和单工作区 watcher 生命周期（2026-12-10）；完整 `NodeId` 节点图、完整索引的冷建时间预算与取消、1k / 10 万 / 100 万基准仍待完成。当前 watcher 不扫描全仓，也不读取 Git ignore 来隐藏路径。
- [x] 同名移动冲突确认弹窗；区分覆盖 / 取消 / 自动改名。
- [x] 远程目录复制：`RemoteFs::copy` 递归复制目录，符号链接跳过（2026-11-01：复制/移动/删除都不再跟随末级符号链接；以链接本身作为复制源会明确报错，而不是静默复制目标内容）。
- [x] 远程非空目录删除：`RemoteFs::delete` 支持递归删除。
- [x] 远程文件变化刷新：窗口重新获得焦点时刷新远程树与 Git；操作后定向刷新。
- [x] 树内排序/隐藏文件切换（2026-10-30 调整：树上的过滤行整体移除，排序循环和隐藏文件开关移入文件区右键菜单；内容搜索只在 SEARCH 视图）。
- [x] Reveal in Explorer：`ExplorerState::reveal` + 自动展开祖先；`explorer.autoReveal` 可开关。
- [x] 文件嵌套（file nesting）与自定义 badge 规则：见 2026-10-30 已完成条目；设置项为 `explorer.file_nesting` / `file_nesting_expand` / `file_nesting_patterns` / `badges`。
- [ ] 大仓库实测：100k 文件滚动帧率、展开耗时、选择批量操作的响应（性能基线与虚拟化见 P6）。2026-11-04 已覆盖滚动/展开帧预算（`scripts\smoke.ps1`），批量选择仍待实测。
- [x] 系统剪贴板（Windows CF_HDROP）：本地 FILES 复制（`Ctrl+C` / 右键 Copy）写入 `CF_HDROP`，可从 CobDeck 粘贴到 Explorer/其他应用；剪切与远程文件保持应用内剪贴板。DROPFILES 布局有单测，真实剪贴板回环用 `cargo test -p cobdeck system_clipboard -- --ignored` 手动验证（会替换剪贴板）。
- [x] 回收站删除链路真实窗口验收（2026-10-31）：删除前用 `LocalFs::can_recycle` 判断，Low 完整性下对话框说明“永久删除且无法撤销”；普通权限窗口的“删除→检查回收站→Ctrl+Z 还原”已验收。

## P2：SCM / Git

- [x] SCM Action Button 曾接入 Commit / Commit & Push / Sync / Continue；2026-10-30 按产品决定移除（与提交按钮重复），Sync / Publish / Continue 并入提交下拉菜单。
- [x] 提交消息校验：空消息、长度/首行提示、smart commit、amend、signoff、Ctrl+Enter。
- [x] Quick Diff：编辑器 gutter 显示 added/modified/deleted 标记，点击标记打开 diff。
- [x] 分支管理：创建/删除/切换、upstream 显示、publish/sync；远程通过 `git -C` 执行。
- [x] 冲突处理：Merge 组打开文件、接受 ours/theirs、暂存即标记解决。
- [x] ~~多仓库/多根 workspace~~：2026-10-31 决定不做（见 A2 说明）。
- [x] stash：已实现；已暂存侧的 undo 已随 2026-10-31 的 diff 撤销还原完成（`git apply --cached` 恢复，见 A3 条目）。
- [x] ~~worktree / timeline~~：2026-10-30 按产品决定移除（PRD 不要求，实际使用频率低），GIT 面板只保留变更/暂存、提交、分支和提交历史。
- [x] Git 装饰 tooltip、目录聚合颜色与更细的状态优先级：见 2026-10-30 已完成条目。
- [x] 未跟踪文件 discard 的回收站/永久删除策略与确认（本地走回收站并可 Ctrl+Z；远程走 `git clean`）。

## P3：Search

- [x] search-specific include/exclude（与 FILES exclude 分离）。
- [x] 结果按文件分组、每文件命中计数、折叠。
- [x] `F4` / `Shift+F4` 下一个/上一个命中。
- [x] replace undo：Replace All 记录每个文件的原内容/编码/EOL，可在结果栏撤销。
- [x] 远程 Replace / Replace All：SFTP 读改写，保留远程 etag 冲突检测（2026-11-01：Replace All 先用 `grep -RIl` 枚举工作区内全部匹配文件，不再受面板结果条数限制；完成后重载受影响的已打开远程编辑器，脏缓冲区标记冲突）。
- [x] preserve case（`AB`），支持 `\u/\l/\U/\L` 与 `$1..$99`。
- [x] context lines、multiline、maxResults 设置；远程 context lines 明确降级（grep 输出无法区分上下文行）。
- [x] ~~搜索历史与最近查询 UI~~：2026-11-01 移除，搜索框为空时不再显示历史。
- [x] ~~Search Editor / “在编辑器中打开结果”~~：2026-10-31 决定不做（现有 SEARCH 视图已覆盖结果浏览与打开文件编辑）。

## P4：Editor

- [x] hot exit：dirty buffer 备份到 `backups/<workspace>.json`，下次启动恢复为 dirty（2026-11-01：覆盖活动与所有 stash 的工作区；写入改为临时文件 + fsync + rename；删除工作区时删除其备份；关闭仍有未保存文件的工作区会被拒绝）。
- [x] 编码检测（UTF-8 BOM / UTF-16LE/BE），保存时保持原编码、BOM 与 EOL。
- [x] preview tab：**已移除**（2026-11-12 产品决定）；单击直接打开普通标签，`editor.previewTabs` 设置删除。
- [x] 外部修改检测：干净文件自动 reload，dirty 文件显示 Reload / Keep / Overwrite，删除后 orphan。
- [x] 按 workspace 恢复 open editors / active file / 光标位置（`workspace-state.json`）。
- [x] find/replace 的 preserve case（`AB`）与 regex capture 替换。
- [x] 大文件/长行/图片的视口渲染与性能边界（2026-10-31：编辑器 100k 行上限 + 截断提示、单行 4,000 列裁切、图片 32 MB/32 MP 预览上限）。
- [x] diff 编辑器的 staged 侧 undo、错误恢复与冲突提示（2026-10-31）。
- [x] diff 内联逐块暂存/取消暂存（2026-11-28，需求 SC-2）：diff 中间分割线的还原箭头下方增加紧凑 `+`/`−`（按 VS Code 的操作条位置），`FileDiff::patch_for_hunk` + `cob-git::apply_index_hunk_patch`（本地）/`cob_gitcmd::apply`（SSH）写索引；冲突文件、比较视图不显示该按钮；Hunk 弹窗入口与 `HunkView` 模型整体删除。
- [x] 按文件格式语法高亮（需求 ED-4，2026-11-28 已完成）：零依赖的按行扫描器，覆盖 Rust / Python / Shell / C 家族 / JSON / TOML / SQL / Markdown；后续可选的 tree-sitter / GPUI Kit highlighter 升级见 [GPUI-KIT.md](GPUI-KIT.md) 的 KIT-2。

## P5：验证与文档

- [x] GUI 冒烟：FILES 虚拟化拖放、内联输入 IME、搜索替换、Open Editors、目录 Git 装饰（2026-10-31）。
- [x] 远程 e2e：SFTP 测试覆盖递归复制、递归删除、编码/EOL 往返与 etag 冲突。
- [x] `cargo clippy --workspace --all-targets`：已补装 clippy 组件并运行；无 error，剩余为既有风格 warning。
- [x] 更新已知限制（现位于 `docs/LIMITATIONS.md`）；macOS 回收站 restore 在 `LocalFs::restore_from_trash` 返回明确的 Unsupported，已写明。

## P6：渲染性能与渲染架构

- [x] 统一编辑器内容行模型并虚拟化：
  - [x] 普通编辑器：`EditorLineIndex` 扁平行模型 + `uniform_list` 视口渲染，保留光标、行号、find 高亮、IME、点击定位和水平滚动。行索引按 `(path, version)` 缓存，缩放窗口不再重扫缓冲区；切换/重载文件时清空缓存。行上限已由 5,000 提升到 100,000 并带截断提示（2026-10-31，见 A3 条目）。
  - [x] Git diff：`DiffListRow` 把 hunk 行、gap 切换行和展开的上下文行扁平化为统一 18px 行模型，`render_diff_body` 改用 `uniform_list` 只渲染可见行；`diff_focus_hunk` 与滚动定位迁移到扁平索引（2026-10-30）。
  - [x] SEARCH：分组头、命中行和上下文行扁平化为统一 22px 行模型，结果列表改用 `uniform_list`；折叠文件只影响扁平模型，不构造元素（2026-10-30）。
  - [x] GIT 主列表已虚拟化并缓存行模型；如 branch/graph/stash 数量继续增长，也纳入同一行模型。
- [x] 渲染隔离（2026-10-31 收口）：数据层隔离已完成；Entity 级隔离经评估在 GPUI 0.2.2 上不可行，决定不做。
  - [x] 数据层隔离（2026-10-30）：编辑器/ diff / SEARCH 全部虚拟化，编辑器行索引缓存；宽度变化时只重建可见行，不再构造全部行元素。
  - [x] ~~Entity 级隔离~~（2026-10-31 评估，决定不做）：GPUI 0.2.2 的 `AnyView` 只在 `!window.refreshing` 时复用子视图的 prepaint，而父视图渲染子视图时恰好处于 `refreshing`；同时 `Window::mark_view_dirty` 会把子视图的所有祖先一并标脏。拖动分界线会修改根视图的宽度状态并 notify 根视图，因此所有可见面板必然重建，拆成子 Entity 无法达到“宽度变化只触发布局”的目标。每帧构造已经由数据层虚拟化限制在可见行，除非升级 GPUI，否则只保留真实窗口基准，不再做这项重构。
- [x] 帧预算与回归基线：
  - [x] 构造阶段计时（2026-10-30，2026-10-31 扩展）：`FrameBudget` 统计根视图 `render` 的元素构造耗时，每 300 帧输出一次 `log::debug!` 摘要（`RUST_LOG=debug` 查看）；release 构建设置 `COBDECK_FRAME_BUDGET=1` 也会启用，便于做真实窗口基准。GPUI 未公开 layout/paint 计时，因此只覆盖构造阶段。
  - [x] 真实窗口 60fps 基准（2026-11-04）：`scripts\smoke.ps1` 在 release 构建下实测 100k 文件树、2001 个 Git 变更、10k 行 diff、20000 条搜索结果；元素构造平均 0.12–0.31 ms、最差 2.37 ms，均低于 16.7 ms。只覆盖构造阶段。
- [x] 大文件/长行视口：普通编辑器 100k 行上限（超出显示提示，不再静默截断）、单行 4,000 列裁切、图片查看器 32 MB/32 MP 解码上限与降级提示（2026-10-31）。
- [x] 真实窗口自动化冒烟（2026-11-04）：`scripts\ui.ps1`（wait/shot/click/type/scroll/drag）+ `scripts\smoke.ps1`（每阶段独立状态目录、截图、`frame budget` 报告）；目前覆盖启动、GIT、SEARCH 和 diff 打开/滚动。
- [x] 交互延迟（2026-11-06 记录并修复）：pane / tab 激活的 Git 刷新改为后台线程 + generation（实测 453 ms → 1.14 ms），分支/日志/储藏只在 GIT 面板可见时取；`persist_layouts` 改为 250 ms 去抖，退出与删除工作区时同步 flush（不再每次布局变更都在 UI 线程 `fsync`）；终端 paint 计时实测平均 0.52 ms / 最大 3.20 ms。**2026-11-11 补**：终端逐行 `ShapedLine` 缓存（`TerminalPaintCache`，按 cells 比较、只 shape 变化行）已落地，见 [PERF-AUDIT](PERF-AUDIT-2026-11-10.md) P1-01 第三步。见 [CODE-REVIEW-2026-11-01.md](CODE-REVIEW-2026-11-01.md) §9.21 的 `PERF-01 ~ 03`。

## P7：PRD 产品缺口（原生 + SSH）

架构决策见 [PRODUCT.md](PRODUCT.md) 第 3 节：放弃的是带 VT/快照/WebSocket 的自研 Linux Server，以及浏览器、REST、服务端 Agent 托管、跨设备同步。远端 Linux 仍通过 SSH 作为运行环境。终端质量（DEC 2026 / reflow）见 P8，不并入 Explorer/SCM 对齐。

> 阶段二再排：本条目的剩余项不阻塞阶段一；已完成项保持不动。

- [x] **文件路径拖拽到终端/Agent 输入区**（PRD P2，参考产品缺失、需自研）：FILES/GIT 拖拽到任意终端 pane 即把绝对路径插入该 shell 的输入行，多选按空格分隔并带尾部空格；SSH pane 用 POSIX 引号、远程路径拼远程根，本地 pane 用绝对路径和平台引号；拖拽只传路径，不移动/复制文件。`insert_dropped_paths` + `dropped_path_line` 有单测。
- [x] **Agent 状态粒度**（已确认 2026-10-29；2026-11-01 改为只认进程）：**不做 token/工具调用历史**。归属只来自本地进程树或 SSH 远端 `ps` 探测，输入命令不产生 Agent；`cob-agent::detect` 屏幕清单（Claude Code / Codex / Gemini / OpenCode / Cursor / Amp，规则含 working/blocked/idle 与 `visible_*` 证据）和 OSC 7501 集成上报负责状态；可见审批 UI 覆盖非 blocked 的集成状态，Working→普通 idle 有 3 次观察的防抖。测试覆盖规则匹配、优先级、可见阻塞覆盖集成上报。
- [x] **独立 Agent 对话/输入 pane**（已确认 2026-10-29）：**不需要**。终端 tab/分屏 + 每 pane 独立 PTY 即 PRD 的“对话交互区”；P7 的路径拖拽落点就是终端 pane。
- [x] **本地 pane 的进程归属**（P1，2026-10-29；2026-11-01 收口）：Windows ConPTY 没有 Unix 前台进程组（Herdr 的 Windows beta 也明确不支持），改为扫描 pane shell 的后代进程：直接可执行名、`node`/`bun`/python 脚本宿主（包路径/脚本名）、`sh -c`/`cmd /c`/`powershell -Command` 包装；最深的匹配胜出。独立监听线程每 750ms 扫描，**进程是唯一归属来源，输入命令不参与**；agent 进程退出后徽标清除。Windows 用 Toolhelp + `ProcessCommandLineInformation`，Linux 用 `/proc`；macOS 暂未枚举本地进程，本地 pane 不显示 Agent（SSH pane 仍由远端探测归属）。纯规则在 `cob-agent::process`，平台枚举在 `cob-session::process`；测试覆盖包装链、误报、监听线程与 actor 端到端。
- [x] **SSH 远端进程归属**（P2，2026-10-29）：`SshControl::probe_agent` 在 exec 通道执行 `echo $$; ps -axo/-eo/-A -o …`，用 exec shell 的父进程（连接 sshd）作为根，交互 shell 是它的另一个子进程；`cob-agent::identify_agent_from_ps` 复用本地匹配规则，`Unavailable` 不清除徽标。桌面每 2 秒探测一次，pane 关闭后由 `Weak` 自动停止。详见 [AGENT-STATUS.md](AGENT-STATUS.md) P2。
- [x] **状态诊断入口**（P3，2026-10-29）：`SessionMeta.diagnostics` 暴露屏幕清单与否、命中规则、`visible_*`、集成上报状态/年龄和判定层；命令面板新增 **Explain agent state** 只读弹窗，展示 agent 来源（builtin/user/process）与上述证据。
- [x] **真实 SSH 主机验证**（P3，2026-10-29）：Alibaba Cloud Linux 8 + OpenSSH + procps-ng 3.3.15 上验证了 `Snapshot(None)` 基线、改名 `claude` 进程的 `Direct` 归属和退出后清除；固化为 `crates/cob-ssh/tests/remote_probe_e2e.rs`（opt-in，凭据只从环境变量读取）。fish 已由 `sh -c` 包装 + 合成快照覆盖（2026-11-01）；BusyBox/容器已由合成输入覆盖（2026-11-06），真实 BusyBox/容器主机仍未实测。
- [x] **真实 Agent UI 验证（Claude Code 部分）**（P3，2026-10-31）：Claude Code 2.1.316 逐条核对审批框、transcript viewer、窄窗口换行、`/btw`、启动与退出清徽标；修正 `permission_prompt`、新增 `workspace_trust`、把 `/btw` 改为 `Skip`，并固化 4 个合成屏幕测试。证据见 [AGENT-STATUS.md](AGENT-STATUS.md)。
- **真实 Agent UI 验证（其余 agent）**：未做。Codex / Gemini / OpenCode / Cursor / Amp 仍未实测（当前开发机未安装），沿用 `agent_ui_capture.rs` 的采集流程，范围仅这五个（Herdr 内置集合）。逐项清单与证据只维护在 [AGENT-STATUS.md](AGENT-STATUS.md) P3，本文件不再重复复选框。
- [x] **更多 agent 的屏幕清单**（2026-11-06 定为不做）：当前内置 Claude Code / Codex / Gemini / OpenCode / Cursor / Amp 已覆盖 Herdr 的内置集合；`aider`/`crush`/`goose` 等继续走通用启发式，不再新增清单。`osc_progress` 区域和 `prompt_box_body`/prompt marker 区域同样决定不实现（见 S2）。
- [x] 文件内容全屏：已支持（PRD P2 已完成），保留验收。
- [x] 本地布局/会话恢复：已支持 `layouts.json` / `workspace-state.json`，保留验收；跨设备同步按已确认架构不做。

## P8：终端质量（Ghostty 对照，非 VS Code 对齐）

产品结论见 [PRODUCT.md](PRODUCT.md) 第 3.1 节：单 VT 留在原生进程；不恢复 Linux headless 终端。实现对照 Ghostty（IO 独占写网格、渲染只快照、列宽 reflow、DEC 2026），细节见 [RESIZE.md](RESIZE.md)。

> 阶段二再排：终端质量不阻塞阶段一的 VS Code 对齐。

- [x] **DEC 2026 synchronized output**：`vte 0.15` 本身会在 `CSI ? 2026 h/l` 之间缓冲字节，网格不会出现半帧；本次补齐宿主侧超时（`Terminal::flush_sync_if_expired` 由 actor tick 调用，等价于 alacritty event loop 的 `stop_sync`），并在会话结束时冲刷残余同步块，避免程序不发 `l` 时输出永久滞留。测试覆盖完整块、跨 `feed` 拆分与超时冲刷。
- [x] **soft-wrap reflow**：`alacritty_terminal` 的列宽 reflow 足够保留内容；新增 `soft_wrapped_content_survives_continuous_column_changes`，用 16 条 70 字符长行穿过 9 组宽度（8–90 列），每步断言拼接后的内容与原始内容完全一致。2026-11-17 补：vendor alacritty 0.26 并修正顶部折行锚定（[PATCHES.md](../vendor/alacritty_terminal/PATCHES.md)），`shrinking_keeps_the_current_prompt_start_visible` 覆盖连续列宽变化，断言 prompt 开头始终在实时视口、光标跟随内容且内容恰好一次；`reveal_does_not_insert_blank_scrollback_lines` 与 `reveal_refuses_to_clamp_the_cursor_onto_text` 覆盖 scrollback 与光标边界。
- [x] **ConPTY vs SSH 语义（2026-10-31 决定接受已知偏差）**：调查结论（2026-10-29）：`alacritty_terminal 0.26` 的 `Grid::grow_lines` 在增行时总是从 history 回拉（`from_history = min(history_size, lines_added)`），`Config` 没有 `resize_pull_scrollback` 开关，`Term::resize` 也不暴露该策略。因此在当时的“不 fork/不 patch 依赖”约束下无法实现 ConPTY 的 no-pull 语义；当前本地与 SSH 共用同一 VT 行为；actor 侧已用 `stream_resize_keeps_output_ordered_and_updates_dimensions`（SSH）和 `conpty_resize_updates_dimensions_and_keeps_the_prompt`（Windows 本地 ConPTY，缩/放后 prompt 不丢）验证 resize 与输出同队列、尺寸正确。按 S5 决定：接受与 Ghostty 的 no-pull 已知偏差（[RESIZE.md](RESIZE.md) 已写明），不 patch no-pull；2026-11-17 的 vendor 仅修顶部锚定，不改变这条结论。
- [x] **回归**：在现有「编号 token 恰好一次」之外，新增 `synchronized_status_repaint_and_flood_survive_resizes`（同步块/CUP 状态栏 + 8 组宽度 + 每轮 60 行输出，token 恰好一次、同步块不提前上屏）与 `tui_scroll_region_output_never_duplicates`（DECSTBM 滚动区 + 状态栏 + 连续列宽，断言不重复）；不断言与 Ghostty 像素级一致。
- [x] **Split hold / Grid & PTY settled（2026-11-05，2026-11-17 补齐）**：普通窗口 resize 时 actor 把 Resize 合并成每 tick 只应用最新值，PTY 在尺寸稳定 150ms 后同步一次；分割线拖动时 `begin_split_drag`/`end_split_drag` 同时挂起 grid 和 PTY，松手只应用最终尺寸，避免当前 prompt 在中间宽度持续 reflow。每次 `Command::Resize` 都刷新 hold 计时（长拖动不会在 2s 后失效），没有新 resize 时仍由 `HOLD_TIMEOUT` 兜底自释放；PTY resize 后由 `note_pty_resize`/`settle_post_resize_repaint` 在程序 repaint 安静后做一次顶部可见性修复，hold 期间不执行。宽度钳制 ≥20 列；新增 `rapid_resizes_coalesce_and_sync_the_pty_only_once`、`hold_pty_pauses_sync_until_release`、`hold_resize_applies_only_the_final_grid_size`、`hold_resize_releases_itself_after_the_timeout`、`settle_repairs_after_the_repaint_quiet_window`、`settled_pty_size_is_clamped_to_a_usable_minimum_width`；`TerminalView` 的尺寸探针改经 `Arc<Mutex>` 交接给 `render`，不再在 paint 中重入实体。取舍与 Ghostty 对比见 [RESIZE.md](RESIZE.md)。2026-11-06 修正：`Window::refresh` 在 paint 中是空操作（`not_drawing()` 为假），探针结果改为用 `window.defer` 在绘制结束后立即应用，否则 resize 要等下一次无关重绘，见 [CODE-REVIEW-2026-11-01.md](CODE-REVIEW-2026-11-01.md) §9.21。

## 已移除：SFTP 拖拽上传/下载（2026-10-30 记录，2026-11-06 实现，2026-11-07 撤销；以下为历史记录）

目标与边界见 [PRODUCT.md](PRODUCT.md) 3.2。

- [x] 本地文件/文件夹拖到远程 FILES 的**指定目录**上传：远程树的 `on_drag_move::<ExternalPaths>` 按行高与滚动偏移定位指针下的行并高亮，行上的 `on_drop::<ExternalPaths>` 用该行目录（文件行取父目录）作为目标；树外仍用当前选中的远程目录；
- [x] 远程文件/文件夹拖出应用窗口，到资源管理器/桌面/任意文件夹：拖过窗口边界时先把选中内容流式下载到 `%TEMP%/<slug>-drag/` 的独立暂存目录（每项一个子目录，避免同名冲突），再用 shell 数据对象 + `IDropSource` + `DoDragDrop` 交给 Windows，实际落点由操作系统决定；
- [x] 重名/覆盖确认：上传前异步检查目标名，存在时弹出 **覆盖 / 跳过已有 / 取消**；覆盖按文件替换（目录按文件合并），跳过保留整个同名目录/文件；上传时单个文件失败只标记该项，其余继续；拖出下载改为整批：任一文件失败就取消这次拖出并把错误留在传输行，避免把缺文件的集合交给资源管理器；断线/权限错误显示在传输行；暂存目录在投放后 30 分钟删除，启动时清理超过 24 小时的遗留目录；
- [x] 进度/取消：FILES 顶部传输条按项显示进度与 ✕；`RemoteFs::upload_stream` / `download_stream` 每 64 KiB 报告进度并检查取消，上传写远端临时文件后 rename，取消/失败不留下半成品；拖出下载在松开鼠标或 `Esc` 时取消；
- [x] 复用现有 SSH/SFTP 与 Windows OLE 拖放 / `CF_HDROP`，不新增组件或服务端（新增 `windows` crate 依赖仅用于 `IDropSource` 与 `DoDragDrop`）；
- [x] Windows 优先；macOS/Linux 的拖出方案仍未实现（`drag_out` 返回显式错误，拖入上传与右键下载不受影响）。

> 测试：`cob-remote` 的 `sftp_e2e` 覆盖流式上传/下载、进度、取消清理、覆盖替换与 `list_all`；`transfer` 模块覆盖队列、取消、驱逐、落点与冲突判定；`drag_out` 覆盖暂存目录清理与真实 shell 数据对象的 `CF_HDROP` 查询；新增 opt-in 的 `cobdeck transfers::remote_e2e` 在真实主机上跑递归上传（Skip/Overwrite）、staging 下载文件+目录和取消清理。
>
> 真实主机验证（2026-11-07，Alibaba Cloud Linux 8 / OpenSSH / procps-ng 3.3.15）：`remote_probe_e2e`、`fs_service::remote_e2e` 与 `transfers::remote_e2e` 全部通过；真实窗口连上该主机并打开远程 FILES，拖出链路触发到 `DoDragDrop`（staging 下载完成、shell 数据对象可以渲染 `CF_HDROP`）。但自动化会话运行在受限令牌下（不能写 `%TEMP%`；OLE 投放被 UIPI 拒绝，目标返回 effect=0），"松手后落到资源管理器/桌面"和"从资源管理器拖入 FILES"仍需在普通桌面会话人工验收——这是测试沙箱的限制，不是传输代码路径失败。
>
> 注：以上拖拽传输模块与 `transfers::remote_e2e` 测试已随 2026-11-07 的 S7 撤销一并删除，本节仅保留历史记录。

## 待排期：兼容性测试（2026-11-03 记录，未实现）

人工用**干净虚拟机**验证打包产物能否启动，不能只在开发机上验证：

- [ ] Windows 10 22H2 x64 干净 VM（未装 Rust/Cargo、没有 `target/` 和 Cargo registry）：解压 `target\dist\CobDeck-win64.zip`，直接运行 `CobDeck.exe`，启动到主窗口并打开一个本地 shell；
- [ ] Windows 11 x64 干净 VM：同上；
- [ ] 只用系统默认组件（不装 Git、不装 PowerShell 7、不装额外字体）启动，记录哪些功能降级；
- [ ] 100% / 125% / 150% 缩放和 1080p / 4K 下首屏不超出屏幕；
- [ ] 至少一台无 3D 加速或使用 WARP 的 VM 尝试启动，确认失败信息可读；
- [ ] 失败时记录 Windows 版本、显卡/VM 类型、日志（`<安装目录>\.cobdeck\cobdeck.log`；安装目录不可写时 `%LOCALAPPDATA%\cobdeck\cobdeck.log`），结论回写到 `docs/LIMITATIONS.md`。

> 当前状态：release 已改为 `debug-assertions=false`，GPUI 的 HLSL 在构建时嵌入 exe；`scripts/build.ps1 -Release -Package` 会生成单文件便携包并检查导入表。兼容性验收仍需在干净 VM 上实际跑一遍；exe 默认未签名，SmartScreen 可能提示。

## 待排期：Windows 安装程序（Inno Setup，2026-11-03 记录，未实现）

目标：用 Inno Setup 做一个**一键安装、装完即可启动**的 Windows 安装包，而不是发 zip 让用户手动解压、建快捷方式。

- [x] 先完成可分发 release：`debug-assertions=false`，GPUI shader 在构建时嵌入 exe；安装包不依赖 `C:\Users\<构建用户>\.cargo\...` 的 HLSL 路径；`scripts/build.ps1 -Release -Package` 已生成单文件便携包并验证导入表；
- [ ] 新增 `installer/cobdeck.iss` 与 `scripts/installer.ps1`：从 `target\release` 取 `cobdeck.exe`，输出 `CobDeck-Setup-<version>-x64.exe`；
- [ ] 安装位置与权限：默认按用户安装到 `%LOCALAPPDATA%\Programs\CobDeck`（无需管理员），或提供 per-machine `Program Files` 选项；安装目录保持可写，不能让配置回退失败；
- [ ] 一键依赖检查：Windows 10 22H2+ / Windows 11 x64；检测系统 DirectX 11、DirectWrite、ICU、`d3dcompiler_47.dll`，缺失时给出明确提示并中止；**当前构建没有 VC++/.NET/WebView2/MinGW 运行库依赖，不需要额外 redistributable**；
- [ ] 可选依赖：检测 `git.exe`（本地 Git 面板需要，未安装时安装包只提示、不静默捆绑）；SSH 使用内置 russh，不需要 OpenSSH 客户端；Nerd Font 已嵌入 exe；
- [ ] 快捷方式与系统集成：开始菜单、桌面快捷方式、卸载入口、`App Paths`、应用图标、版本号；安装/卸载时关闭正在运行的 CobDeck；
- [ ] 升级与卸载：同一 `AppId` 支持覆盖升级；默认保留 `<安装目录>\.cobdeck`（state 目录就在 exe 旁）与 `%APPDATA%\cobdeck` 配置，卸载时提供“删除配置/缓存”可选勾选；
- [ ] 签名：先签 `cobdeck.exe`，再签安装包；自签名只用于开发，正式分发用 CA 证书；记录 SmartScreen 仍可能提示；
- [ ] 文档与许可证：安装包内附 `LICENSE`、字体第三方许可证，README 增加安装/卸载说明；
- [ ] 验收：在干净 Windows 10 22H2 和 Windows 11 x64 VM 上执行安装 → 首次启动到主窗口 → 打开本地 shell → 卸载；与「兼容性测试」待办共用测试记录。

## 2026-11-06 已完成：同 tab 内 pane 拖拽交换

同一个 tab 内把一个 pane 拖到另一个 pane 上松开，两个 pane 的**布局位置互换**；两边的 shell 会话、滚动历史和 Agent 状态都不重启，只是换到对方的位置。

- [x] 拖拽入口：按住窗格标题行的空白处（窗格名称与 zoom / 分屏 / 关闭按钮保留原有交互）移动即开始拖动，光标变成抓取手势；原 pane 留在原地，跟着鼠标的是它的半透明影子 `PaneDragGhost`（同形态标题条 + 提示文字）。负载类型 `PaneDrag` 与 FILES/GIT 的 `FileDrag` 不同，两种拖动互不触发，拖文件到终端仍是“插入路径”；
- [x] 目标命中：每个 pane 在 `on_drag_move::<PaneDrag>` 里用自身 bounds 判断指针是否在自己上面（纯函数 `pane_is_drag_target`），同 tab 且不是自己才算目标；命中时目标 pane 标题条换成强调色，终端底部显示 **松开可交换位置 / Release to swap**。拖到自己、拖出窗格区域、拖到其他 tab 都不高亮也不交换；
- [x] 数据层：松手走 `on_drop::<PaneDrag>` → `drop_pane_drag` → `cob-layout::Layout::swap_panes(tab_id, a, b)`（复用已有实现与 `swap_and_ratio` 单测），视图层不改 split 树；`PaneRuntime`、会话和滚动历史按 pane id 保持不变；
- [x] 交换后：`persist_layouts(cx)` 防抖落盘；焦点跟随被拖动的 pane；终端由现有尺寸探针按新 bounds 重新发布 grid resize（PTY 仍走 150 ms quiet 合并）；
- [x] zoom：处于 zoom 时其他 pane 不可见，无法成为目标，需先还原 zoom 再拖；zoom 状态本身不参与交换；
- [x] 收尾：提示是否显示由 `cx.has_active_drag()` 把关，在分隔条（`occlude()`）上松手这类收不到 drop 的情况不会留下常驻提示；
- [x] 测试：新增 `a_pane_drag_targets_only_another_pane_of_the_same_tab`、`a_pane_drop_swaps_two_distinct_panes_of_one_tab`；真实两窗格窗口拖动验收正常；
- [x] 跨 tab 移动 pane：2026-11-07 产品决定**不做**（同 tab 交换已覆盖整理布局的需求；跨 tab 需要迁移会话归属与重写布局模型，收益不足）。

## 2026-11-07 历史：远程拖出尝试（已随 S7 一起撤销）

旧实现把整个远程文件先下载到 `%TEMP%\<slug>-drag\`，下载完成前不启动拖放，而且要求一直按住鼠标；5.3G 的 ISO 无法在按住期间下载完，松手即取消并清理，表现为“拖出去没有开始下载”。随后尝试的虚拟文件组（`FileGroupDescriptorW` + `FileContents`）在真实 Explorer/桌面拖放中仍不落地：Explorer 只探测 `CF_HDROP`，虚拟格式被拒绝，而 `DoDragDrop` 返回后“落点在窗口外”的判断依赖过期的鼠标位置，兜底下载没有触发。现在远程拖出不再经过 OLE：

- [x] 按住鼠标期间只跟踪指针：`on_drag_move` 离开窗口时记录待处理选区（`drag_out_pending`），不读取元数据、不创建 TRANSFERS 行；拖回窗口即清空，所以不会留下“准备中”的进度条；
- [x] 窗口外松开左键由 `on_mouse_up_out` 触发（GPUI 在按下时已捕获鼠标）：先用 `GetCursorPos` + `WindowFromPoint` 判断落点是否属于本进程（其它 CobDeck 窗口不下载），再用 `IShellWindows` 取光标下的 Explorer 文件夹（桌面走 Desktop），识别不到则弹原生目录选择框；
- [x] 确认目标目录后才创建下载行并枚举元数据（`stat` + 递归 `list_all`，上限 20,000 项），随后按 `folder\sub\file` 结构流式下载；目录先建、文件用 `create_new` 写入，已存在按单项失败报告，不覆盖；
- [x] 本地文件拖出仍走 shell `CF_HDROP` 绝对路径；FILES/GIT 拖动影子保持不变；
- [x] 删除虚拟文件数据对象、`RemoteReadStream`/`open_read_stream` 及其 OLE 依赖；保留启动时清理旧 staging 目录的 `prune`；
- [x] 测试：`windows_names_replace_characters_the_shell_cannot_create`、`a_file_url_becomes_a_local_folder_path`、`the_shell_data_object_exposes_cf_hdrop`；`transfers::remote_e2e` 改为校验下载清单与本地落盘内容；`an_explorer_window_maps_to_its_folder`（ignored，需要打开 `D:\iso`；自动化会话里 ShellWindows 返回 E_ACCESSDENIED，普通会话可跑）；
- ~~**待人工验收**：真实 Explorer/桌面拖放单文件、多文件、目录树与大文件（5.3G），确认落点、进度、取消与断线表现。~~ 该功能连同整条拖出链路已于 2026-11-07 随 S7 撤销，验收对象不复存在；此条仅作历史记录，不再是待办。

## 2026-11-06 已完成：S4 远端边缘环境（BusyBox `ps` / 容器内 sshd）

真实 BusyBox 主机和容器环境仍然没有，本轮用合成快照把已知的布局差异和危险路径固化，暂不改协议或依赖。

- [x] 宽输出：`PS_COMMAND` 的每条降级命令都带 `-ww` / `-w`。exec 通道没有 TTY，procps 和 BusyBox 默认按 80 列截断 `args`，`node …/node_modules/@anthropic-ai/claude-code/cli.js` 这类长路径会被切掉，直接导致漏判。命令链为 procps/BSD `-ww -axo` → BusyBox 兼容 `-w -A -o` → BusyBox 默认全进程 `-w -o` → 无宽输出 `-A -o`；
- [x] 去掉 `-e` 形式：BusyBox 的 `-e` 是「显示环境变量」，会把 `KEY=value` 混进命令行，环境里恰好出现 `…/claude` 时可能误判成 agent 包装；
- [x] 根节点上界：`probe_root` 走到 **sshd 命名的祖先就停**，不再越过连接进程继续爬到监听器。容器里 `sshd -D` 常是 PID 1，监听器的其他子进程属于别的会话；旧逻辑在连接进程没有可见兄弟时会把别人的 agent 算到本 pane。现在这种情况下返回 `Unavailable`（保留现有徽标，不清除）；
- [x] BusyBox 登录 shell：`is_shell_process` 接受 BusyBox applet（`busybox sh` / `ash` / `hush` / `yash` 等），但不接受 `busybox httpd` 这类非 shell applet；
- [x] 合成测试（`cob-agent::process`）：`remote_probe_parses_a_busybox_snapshot`、`remote_probe_recognizes_a_busybox_applet_login_shell`、`a_busybox_non_shell_applet_does_not_anchor_the_root`、`a_busybox_default_ps_without_ppid_is_unavailable`、`a_container_sshd_as_pid_one_does_not_widen_the_root`、`a_renamed_container_root_is_found_through_its_shell_sibling`、`a_container_namespace_boundary_is_unavailable`、`the_probe_never_climbs_from_the_connection_to_the_listener`；
- [x] SSH e2e 的合成服务器改为按列名（`pid,ppid,args`）识别探测命令，不再绑定某一条 `ps` 参数，后续调整命令链不会误伤测试；
- [x] 验证：`cargo test -p cob-agent` 88 通过、0 失败；`scripts/test.ps1 -Package cob-ssh` 9 通过、0 失败（1 个真实主机 e2e 仍为 ignored）；`cargo test --workspace` 全绿、`cargo fmt --all -- --check` 通过，改动文件的 clippy 无新增 warning；
- [ ] 真实 BusyBox 主机 / 容器内 sshd 的实机验证仍缺环境，未排期；有环境时优先跑 `crates/cob-ssh/tests/remote_probe_e2e.rs` 同款流程。

## 2026-11-26 已完成：csh 登录包装壳下的 quick-open / 分屏 cwd

内部主机的登录壳是 `csh -c csh` 包装，真实交互 shell（`-sh`）在包装壳下一层；旧逻辑取“sshd 的第一个直接 shell 子进程”，拿到停在登录目录的包装壳，导致 quick-open / 分屏打开 `~`，空闲 pane 关闭时还会误弹“运行中的程序将被终止”。详见 `docs/REMOTE-QUICK-OPEN-CSH-FIX.md`。

- [x] `PS_COMMAND` 首选 `ps -ww -axo pid,ppid,pgid,sid,tpgid,tty,args`，其次 BSD 拼写 `sess`/`command`，再按原命令链降级为 `pid,ppid,args`；扩展行解析进 `ProcessEntry::terminal`，以 TTY token 区分新旧格式；
- [x] 新增共享选择器 `interactive_shell_pid`：取 pane 分支的终端 TPGID → 定位该前台进程组（组长已退出时取组内任一成员）→ 沿 PPID 向上选同 TTY、同会话的最近 shell；`interactive_shell_pid_from_ps` 与关闭守卫 `observe_processes_from_ps` 共用；
- [x] 前台命令/管道仍解析到启动它的 shell；多个终端分支返回 `None`（不猜）；`ps` 没有进程组列时回退到原树形规则（bash/zsh/fish 主机行为不变）；
- [x] 合成测试（`cob-agent::process`）：`foreground_columns_keep_a_direct_bash_shell`、`foreground_group_selects_the_shell_behind_a_csh_wrapper`、`foreground_command_resolves_to_the_shell_that_started_it`、`foreground_pipeline_resolves_through_its_process_group`、`foreground_group_survives_the_group_leader_exiting`、`interactive_shell_pid_falls_back_without_foreground_columns`、`foreground_columns_reject_ambiguous_terminal_branches`；
- [x] 真实夹具 `crates/cob-ssh/tests/csh_wrapper_e2e.rs`（ignored，需本机 `cobcsh` 账号）：修复前三红、修复后三绿；
- [x] 验证：`cargo test -p cob-agent` 108 通过；`cargo test -p cob-ssh` 通过；`cargo test -p cob-session` 仅 `only_powershell_is_recognised` 在 Linux 失败（Windows 路径语义，改动前即如此）；
- [ ] 桌面版 GUI 人工验证（本机无显示）与删除夹具账号待完成。

## 2026-11-06 已完成：LIMITATIONS 第一批（远程搜索上下文 / 远程 `.gitignore` / 剪贴板剪切）

从 [LIMITATIONS.md](LIMITATIONS.md) 挑出可改、可测、不依赖真机的条目修复。

- [x] 终端搜索覆盖 scrollback：`cob_term::Terminal::search` 在 actor 线程扫描 history + 可视屏幕，返回 `SearchMatch { line, start_col, end_col }`（grid 坐标，宽字符按首列）；`SessionHandle::search` 走 `Command::Search`，结果放在 handle 的 `SearchSnapshot` 里，`SessionEvent::Search` 只做唤醒；`TerminalView` 把 grid 行按 frame 的 `display_offset` 换算成可视区 Selection，跳转时自动滚动（已在视口内则不动），输出滚动导致行号失效时最多每 250 ms 重新扫描一次。测试：`search_reaches_scrollback_and_reports_columns`、`search_columns_skip_wide_character_spacers`、`search_caps_results_and_ignores_an_empty_query`、`scrollback_search_runs_on_the_actor_and_reports_history_lines`、`a_search_match_maps_through_the_scroll_offset`、`a_search_match_scrolls_into_view_only_when_needed`；
- [x] 远程搜索 context lines：`SearchPlan` 仅在 SEARCH 面板的 Matches 模式加 `grep -C n`（n = `context_lines`，上限 20，与本地一致）；解析 `./path-line-text` 上下文行和 `--` 分组，两个命中之间的上下文同时归属两者的 before/after，与本地 walker 一致；`RemoteContentHit` 增加前后上下文，经 `remote_content_hit` 进入 `SearchHit`。测试：`remote_matches_request_and_attach_context_lines`、`context_and_separator_lines_are_not_hits`；
- [x] 远程 FILES 应用 `.gitignore`（后来已撤销）：`RemoteFs::list` 曾读取工作区根到当前目录链上的每个 `.gitignore` 与根 `.git/info/exclude` 并匹配；现在 FILES 完全不读忽略文件（本地与远程一致），只由搜索/快速打开使用。远程**搜索**仍不读 `.gitignore`。
- [x] 剪贴板剪切到资源管理器：本地 FILES 的 `Ctrl+X` 与右键 Cut 现在除 `CF_HDROP` 外写入私有格式 `Preferred DropEffect = DROPEFFECT_MOVE`，从资源管理器/桌面粘贴时移动文件；复制路径不变，SSH 远程路径仍只在应用内。手动验收：`cargo test -p cobdeck system_clipboard -- --ignored`（会替换系统剪贴板）；
- [x] 界面提示本地化：应用自己生成的错误/提示（Git 面板、SEARCH、命令面板、编辑器、SSH 表单、工作区对话框、自定义 Agent 弹窗、最近工作区标题）全部改走 `tr`；仅 Git/SSH/文件系统后端直接返回的错误文本可能仍为英文（已在 LIMITATIONS 写明）；
- [x] 验证：`cargo test -p cob-term` 32 通过、`cargo test -p cob-session --lib` 40 通过、`cargo test -p cob-search` 25 通过、`cargo test -p cob-remote` 8 通过、`cargo test -p cobdeck` 188 通过、`cargo fmt --all -- --check` 通过。

## 2026-11-08 已完成：主题快照 P2 与帧预算复测

- [x] `docs/THEMING.md` P2：`CobDeckApp.theme: Arc<ThemeSnapshot>`，`apply_theme` 唯一入口，801 处 `theme::*` 改为快照字段，全局颜色访问器删除；详见该文档 P2 各条。
- [x] 帧预算复测（release，1615×909 逻辑窗口 / 150% DPI，每阶段 300 帧，元素树构造）：文件树 0.11–0.13 ms、GIT 2001 变更 0.12–0.13、SEARCH 20000 命中 0.12–0.13、10k 行 diff 0.17，均不高于 2026-11-04 基线（0.31 / 0.12 / 0.12 / 0.17）；最差单帧 8.12 ms（文件树首轮，次轮 2.49），低于 16.7 ms 预算。报告与截图在 `target\smoke\`。
- 记录一次偶发：首轮 bench 的 search 阶段出现 4 s 超时、0 结果、0 帧；随后三次复跑均为 `20000 results · 200 files`，`cob_search::search` 直接扫同一 fixture 约 0.14 s，判定为冷 I/O，与主题改动无关。

## 2026-11-08 已完成：主题 P3 行模型去色与语法 token

- [x] `docs/THEMING.md` P3：`Tone`/`tone_color` 进入 `cob-theme`；`FileBadge` 只存 `tone + inherited`；`git_tone`/`status_tone` 纯函数；目录聚合的 `blend` 移到 paint；`FileRowsKey` 不再含主题（行模型与主题解耦，切换只重绘）；`[syntax]` token 由 `cob-theme` 解析出完整颜色，新增 `apps/desktop/src/syntax.rs` 供 Markdown fenced code 与 diff 文本着色。
- [x] 缓存键审计：`FileRowsKey`/`SearchRowsCache`/`DiffView.rows_revision`/`PreviewCache`/`editor_lines_cache` 均不含颜色；唯一例外 `ui/text_field.rs` 的 `LineCacheKey.color` 是该次 shaping 实际使用的绘制色（还随聚焦状态变化），保留原值。
- [x] 新增单测：`syntax::tests`（9 个，含“字符串里的注释符不算注释”“Rust 生命周期不是字符串”“span 有序不重叠且落在字符边界”）、`a_theme_switch_does_not_invalidate_the_file_rows_model`、`cob-theme` 的 tone 解析与“省略的 syntax token 从调色板派生”。
- [x] 验证：`cargo test -p cob-theme` 17 通过、`cargo test -p cobdeck` 187 通过；`cargo test --workspace` 680 通过 / 0 失败（跳过一个属于并行进行中的命令历史改动的 `terminal_view` 输入镜像测试，与本主题工作无关）；`cargo fmt --all -- --check` 通过。

## 2026-11-08 已完成：主题 P4 皮肤（度量与终端样式）

- [x] `docs/THEMING.md` P4：`UiMetrics` 五项（`radius_sm/md`、`border_width`、`terminal_padding`、`scrollbar_width`）进入快照并在按钮、对话框卡片、终端三处试点；`TerminalStyle` + `TerminalView::apply_style` 成为主题变更进入 pane 的唯一路径（palette 变化才推 actor，度量变化让下一帧重测网格）；`LIST_ROW_HEIGHT`/`SEARCH_ROW_HEIGHT`/`EDITOR_LINE_HEIGHT` 统一行高；主题 `font_family` 解析失败时回退内置 Nerd Font 并在设置页提示。
- [x] 行为修正：终端 pane 创建时立即应用当前主题的 palette（此前只有改主题时才推送，启动后的首批 pane 依赖 actor 默认调色板）。
- [x] 新增单测：`grid_size_reserves_the_theme_padding`、`a_style_change_is_split_into_palette_and_metrics`、`the_style_reads_metrics_from_the_snapshot`、`a_theme_can_tune_every_layout_metric`。
- [x] 验证：`cargo test -p cob-theme` 18 通过、`cargo test -p cobdeck` 198 通过、`cargo test --workspace -- --test-threads=1` 692 通过 / 0 失败、`cargo fmt --all -- --check` 通过。（并行跑工作区时 `cob-session` 的 PowerShell 用例偶尔报 `CreateProcessW` os error 1920——WindowsApps 的 `pwsh.exe` 执行别名在并发创建时解析失败，串行重跑均通过，与本阶段改动无关。）

## 2026-11-08 已完成：主题 P5 组件基座（`ui/kit`）

- [x] `docs/THEMING.md` P5-1…P5-8：新增 `apps/desktop/src/ui/kit/`（`row`/`button`/`overlay`/`tabs`/`surface`），只读 `ThemeSnapshot` 与 `Tone`；FILES/SCM/SEARCH/CONNECTIONS/SETTINGS/编辑器/对话框/工具栏/状态栏/dock rail/标题栏全部改走 kit 的 `row`、`button`、`icon_button`、`toolbar_button`、`tab_close`、`toggle`、`backdrop` 等入口。
- [x] 键盘语义统一：`kit::RowKey`/`classify_key`/`RowNav`/`RowTransition` 一处实现；FILES、GIT、SEARCH、SSH 选择列表都调用同一个 `RowNav`（Enter/Space 激活、方向键、Home/End、Menu 键、Left/Right 折叠），Shift+方向键在 FILES/GIT 做范围选择。新增列表焦点句柄（`git_focus`/`search_focus`/`ssh_picker_focus`），`capture_key` 只在对应面板可见且获得焦点时分派。
- [x] 视觉统一：列表行高来自 `kit::ROW_HEIGHT`（24）/`kit::COMPACT_ROW_HEIGHT`（22）；对话框/菜单卡片、按钮变体、遮罩与 tab 关闭按钮都只有一份实现；设置页与 SSH 表单的 `[x]/[ ]` 文本开关换成同一个 `kit::toggle` 胶囊开关。
- [x] 审计测试 `interaction_styling_lives_in_kit`：扫描 `src/app.rs` 与 `src/app/**/*.rs`，`.hover(` / `cursor_pointer()` / `theme::selected` 匹配数为 0（无允许清单）。
- [x] 键盘一致性单测：`every_list_shares_the_same_key_behaviour`（四类列表同一按键脚本产生相同 transition 序列）、`keys_map_to_one_shared_semantics`、`navigation_clamps_at_both_ends`、`row_nav_moves_then_activates_the_same_row`。
- [x] 验证：`cargo test -p cobdeck` 204 通过（3 ignored）；`cargo test --workspace -- --test-threads=1` 699 通过 / 0 失败；`cargo fmt --all -- --check` 通过；`scripts/check-layers.ps1` OK；`cargo clippy -p cobdeck --all-targets` 对新增/改动文件无告警（其余为既有 crate 的更严格 lint）。

## 2026-11-08 已完成：主题 P1-7 设置页收尾

- [x] 主题下拉按 `ThemeId::is_user()` 分为 **BUILT-IN** 与 **USER** 两组，共用 `theme_option_row`；用户组为空时提示把 `.toml` 放进主题目录。
- [x] 新增 **Open themes folder**：自动创建目录后经 `platform::open_directory`（explorer/open/xdg-open）打开；目录来自 `theme::directory()`。
- [x] 错误 banner 可展开：`theme::diagnostics()` 取代只返回计数的 `problems()`，详情逐条显示 `路径: 原因`，支持一键 **Copy**（同时完成 P7-3）。
- [x] 验证：`cargo test -p cobdeck` 通过（新增 `diagnostics_are_empty_until_a_theme_directory_is_configured`），`cargo test --workspace -- --test-threads=1` 700 通过 / 0 失败；`cargo fmt --all -- --check` 通过；`cargo clippy -p cobdeck --all-targets` 对改动文件无告警。

## 2026-11-08 已完成：主题 P6 动效/材质与 P7 作者体验

- [x] P6-1：`[motion]`（`enabled`/`duration_ms`/`easing`）进入 `cob-theme` 与 `ThemeSnapshot`；`ui/motion.rs` 提供 `animation`/`fade_in`/`rise_in` 与 `reduced_motion()`。GPUI 0.2.2 只有挂载时播放的 `with_animation`，因此只做入场；`spring` 映射为 quintic settle（GPUI 要求 easing 输出在 `0..=1`）。
- [x] P6-2：`ui/material.rs` 两级 elevation（`BoxShadow`，颜色由 `ThemeSnapshot::shadow` 从主题背景推导）用于 `kit::card`/`menu_surface`/`palette`；浮动面板 95% 不透明 + 竖向渐变 + 顶部 1px 高光；所有 `TextField` 聚焦时加 accent 半透明的 spread-only 光圈。渐变描边因需要额外包装层而决定不做，毛玻璃噪点需要自绘 shader。
- [x] P6-4：命令面板 `rise_in`，右键菜单与设置页两个下拉 `fade_in`；终端、编辑器、diff、列表、对话框零动效。
- [x] P6-5：`FrameBudget` 增加 300 帧样本窗与最近秩 P95，超过 8 ms 自动 `motion_degraded`（粘滞 + 一次 `warn` + 重绘）；跟随 Windows `SPI_GETCLIENTAREAANIMATION`，可用 `COBDECK_REDUCE_MOTION` 强制关闭。
- [x] P7-1：`docs/theme.schema.json`（JSON Schema 2020-12，覆盖全部 section 与 `[motion]`）；`cob-theme` 单测 `the_published_json_schema_matches_the_parser_keys` 对照解析器 key 清单。
- [x] P7-2：`docs/THEMING.md` 新增 §11 写主题教程与 §12 加 kit 组件步骤。
- [x] P7-4：打开设置页按目录指纹（文件名 + mtime + 长度 + 目录 mtime）自动重载；`COBDECK_THEME_DIR` 覆盖主题目录（自动化/截图）。
- [x] P6-6：新增 `scripts/motion-spike.ps1`，release 真窗口连续开合命令面板 60 次，采样 1200 帧：avg 0.09 ms / P95 0.11 ms / max 1.19 ms，未触发 8 ms 闸门；Tab 指示条与毛玻璃结论为不投入（理由见 THEMING §7）。`scripts/smoke.ps1` 同步解析新日志格式（含 P95）并在报告增加 P95 列。
- [x] 验证：`cargo test -p cob-theme` 23 通过；`cargo test -p cobdeck` 212 通过（3 ignored）；`cargo test --workspace -- --test-threads=1` 712 通过 / 0 失败；`cargo fmt --all -- --check` 通过；`scripts/check-layers.ps1` OK；`cargo clippy -p cobdeck -p cob-theme --all-targets` 对改动文件无告警。

## 当前剩余待办（2026-11-11 复核）

代码评审遗留已收口，以下按“外部环境 / 独立计划 / 已接受限制”列出剩余项。各项只在最具体的位置维护复选框（本节或指向的明细处），其余位置只做索引。

**需要外部环境或人工验收**（带 → 的条目只做索引，复选框在指向的明细处）

- [ ] 远程窗口 GUI 冒烟：FILES 粘贴/上传、SEARCH 替换、编辑器保存（服务层与 e2e 已通过）。
- 干净 Windows 10 22H2 / 11 x64 VM 兼容性测试（6 项，含缩放、4K、WARP）→ 「待排期：兼容性测试」。
- Inno Setup 安装包（9 项：安装位置、依赖检查、快捷方式、升级卸载、签名、许可证、VM 验收）→ 「待排期：Windows 安装程序」。
- 100k 文件仓库的批量选择响应实测（滚动/展开帧预算已自动化）→ P1「大仓库实测」。
- 真实 Agent UI 核对：Codex / Gemini / OpenCode / Cursor / Amp（开发机未安装，范围已冻结为这 5 个）→ [AGENT-STATUS.md](AGENT-STATUS.md) P3。
- 真实 BusyBox 主机 / 容器内 sshd 的实机验证（合成测试已覆盖）→ 上文「2026-11-06 已完成：S4 远端边缘环境」条目。

**独立计划**
- [ ] 远程文件监听服务端化：连接后探测 `inotifywait` / `fswatch`，用一个长连接 exec 通道监听工作区并把变化推给编辑器；没有工具时回退到当前的客户端轮询。目标是去掉 2 秒延迟和周期 SFTP 流量（VS Code Remote / Zed remote server 的做法）。当前保底实现见 `app/editor/remote_watch.rs` 与 `LIMITATIONS.md`。
- [ ] 无 GPU 性能审计剩余项：**P1-14**（拖动编辑器分割线掉帧，待测量）、**P2-16**（cells 分配复用）、8 条 P2（P2-15 已标接受），另有 P0-03 的三项图片查看器后续；P1-08 与 P2-01/02/03/04/20/21 已完成。活跃清单与建议顺序见 [`PERF-AUDIT-2026-11-10.md`](PERF-AUDIT-2026-11-10.md) §11，人工验证见 [`PERF-VERIFY.md`](PERF-VERIFY.md)（171 项待勾）。
- [ ] `docs/THEMING.md` P0–P7：主题扩展、`cob-theme`、`ThemeSnapshot`、`ui/kit`、动效与文档（§9 还有 5 个未完成条目，全部是人工验收：12 个示例主题目检、自定义主题/热重载、smoke 帧预算、关闭外观、关闭主题；P9/P10 另有 3 条后续：Win10 Acrylic 按 build 自动关闭、浮层 backdrop blur、真实窗口目检）。P0–P5 与 P1-7、P7 全部完成（2026-11-08：`cob-theme`/TOML/用户目录、`ThemeSnapshot`、`Tone` 行模型、`UiMetrics`/`TerminalStyle`、`ui/kit`、`[motion]`/`ui/motion`/`ui/material`、JSON Schema、作者教程、目录指纹自动重载与 `COBDECK_THEME_DIR`）。P6-3（滚动条淡出/惯性）经产品决定不做（成本高、收益低，且终端必须零动效）；剩余人工项见 `THEMING.md` §9 与 P9/P10。

**已接受的限制（不再作为待办跟踪）**
- 远程删除永久、无回收站；SSH 窗口暂不支持 stash 界面。
- keyboard-interactive 一次性验证码无输入 UI（`~/.ssh/config` 与 Agent 已支持）。
- 远程搜索不读取 `.gitignore`（FILES 现在也不读取；只有本地搜索/快速打开使用忽略文件）。
- GIT-15 远程 non-UTF-8 路径不可表示（SFTP 文件名为 UTF-8 字符串）。
- `render_diff_row` / `render_editor` 元素树复用（GPUI 结构性成本，测量后接受）；Markdown 预览已改为按块虚拟化，不再属于此项。
- 多仓库/多根 workspace、Search Editor、Entity 级渲染隔离（产品决定不做）。
- 跨 tab 移动 pane（产品决定不做；同 tab 内交换已支持）。
