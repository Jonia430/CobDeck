# gpui-kit 复用评估

> **2026-12-25 更新**：桌面壳已升级到 `gpui-kit 1.1` + 官方 `gpui 0.3.0`（feature 名仍为 `gpui-pre`），
> `gpui-fast` 依赖已移除；下文 0.11 / gpui-fast 时期的兼容性核对为历史记录。

更新于 2026-12-03。**KIT-1 已落地**：`gpui-base 0.11.0` 已接入，Markdown 预览改由 `TextView` 渲染；KIT-2/KIT-3 仍是计划；KIT-5 的 1.0 第一版、P1 编辑器闭环与 P2 DockArea/分屏已在 `apps/desktop` 落地。状态约定沿用 [REQUIREMENTS-2026-11-27.md](REQUIREMENTS-2026-11-27.md)：`待确认` / `待办` / `进行中` / `已完成` / `不实施` / `待讨论`。

结论先行：

- **Markdown 预览可以直接换**（KIT-1，唯一低风险高收益项）。
- **编辑器语法高亮已有扫描器实现**（ED-4，2026-11-28）；跨行状态或 LSP 成为瓶颈时，再只借 highlighter（KIT-2），不动 buffer / undo / cursor。
- **编辑器整体迁移可做但属于立项评估**（KIT-3），换的是模型，不是控件。
- **diff、dock/layout、FILES/SCM/SEARCH 行、文本框不替换**（KIT-4，0.x 现状）。
- **1.0 方向（KIT-5，第一版、P1 与 P2 已实现）**：用户 2026-12-01 提出 1.0 版本 UI 层全面改用 gpui-kit 现有组件；2026-12-02 在 `feat/1.0-gpui-kit` 落地 `apps/desktop`，是真实本地终端工作区，不再是 mock demo（见 KIT-5-v1）；2026-12-03 完成 P1 编辑器闭环与 P2 DockArea/终端分屏（见 KIT-5-v1-P1、KIT-5-v1-P2）。

## 一、当前状况

- 仓库在 2026-11-29 前没有 `gpui-kit` / `gpui-base` / `gpui-component` 依赖；KIT-1 落地后 `apps/desktop` 依赖 `gpui-base 0.11.0`（`default-features = false, features = ["gpui-fast"]`），GPUI 仍是 `gpui-fast` 0.1.19。
- 自建组件：`apps/desktop/src/ui/kit/`（row / button / select / slider / splitter / tabs / surface / overlay / fill）与 `ui/text_field.rs`、`ui/motion.rs`、`ui/material.rs`、`ui/status_mark.rs`。
- 编辑器：`app/editor/*` + `editor_model.rs` + `editor_drawer.rs` 约 9,800 行；`OpenFile` 有 30 多个字段（`editor_model.rs`），保存走 `fs_service`/`RemoteFs`（临时文件 + rename + etag 复核），另有热退备份、`workspace-state.json` 光标恢复、外部改动检测、`saving`/`close_after_save`。
- 编辑器已有按行扫描的语法着色（ED-4，2026-11-28）：`syntax.rs` 覆盖 Rust / Python / Shell / C 家族 / JSON / TOML / SQL / Markdown；编辑器只扫描可见行，`merge_editor_highlights` 把 token 前景色与查找/选区背景合成有序不重叠区间。没有跨行状态（块注释、多行字符串不延续），也没有增量缓存。
- Markdown 预览：KIT-1 之前是 `markdown.rs`（1,268 行）的手写解析 + `PreviewCache` + 虚拟化 `gpui::list`；现在是 `TextView`（见 §四 KIT-1 的落地内容）。
- diff：`app/editor/diff.rs`（3,139 行），可编辑右侧、共享横向滚动、折叠 gap、行内 hunk revert / 暂存，接 `cob-git` / `RemoteGit`。

## 二、兼容性事实（2026-11-28 核对，2026-11-29 落地实测修正）

- GPUI Kit 由 longbridge 维护（`github.com/longbridge/gpui-kit`），与 `gpui-fast` 同组织；分层为 `gpui-kit`（入口）→ `gpui-base`（无样式行为/基础设施）+ `gpui-component`（60+ 带皮肤组件）+ `gpui-kit-assets`。
- `gpui-base 0.11.0` / `gpui-component 0.11.0` 同时支持两种引擎：默认 `gpui-pre`（Zed 官方 GPUI 快照），开启 `gpui-fast` 让代码里的 `gpui` 解析到 `gpui-fast`：

  ```toml
  gpui-base = { version = "0.11", default-features = false, features = ["gpui-fast"] }
  gpui-component = { version = "0.11", default-features = false, features = ["gpui-fast"] }
  ```

  **实测修正（2026-11-29）**：`gpui`（`gpui-pre 0.3.14`）在 `gpui-base` 的清单里**不是可选依赖**，所以即使开了 `gpui-fast`，`gpui-pre` 仍会被编译并链接进最终二进制（`libgpui.a`）。`gpui-fast` 只是通过 `extern crate gpui_fast as gpui` 接管名字解析。代价是额外的编译时间（本机首次全量约 2.5 分钟增量）和二进制里一份未使用的引擎。
- **Windows 清单（实测发现）**：`gpui-base` 以 `features = ["windows-manifest-provided-by-host"]` 依赖 `gpui-fast`。Cargo 特性取并集，于是 `gpui-fast` 的 build.rs 不再嵌入 `gpui.manifest.xml`（PerMonitorV2 / common-controls v6 / supportedOS）。程序入口仍在运行时调用 `SetProcessDpiAwarenessContext(PerMonitorV2)`，DPI 不受影响；清单本身由被链接进来的 `gpui-pre` 嵌入（内容相同）。**不要自己在 `cobdeck.rc` 里再嵌一份**——会与 `gpui-pre` 的资源重复，链接报 `duplicate resource: type MANIFEST (ID 24)`。
- 依赖要求 `gpui-fast ^0.1.19`，与本仓库的 `=0.1.19` pin 一致；这意味着 **gpui-fast 升级必须等 gpui-kit 同步发版**，不能单方面跟进。
- 组件依赖其全局 Theme（`ActiveTheme`）与 assets；接入时必须完成初始化，并把 `cob_theme::ThemeSnapshot` / `Tone` 映射过去。毛玻璃的半透明填充（`glass()` / `kit::fill`）是 CobDeck 自己的语义，需要在映射层保留，不能假设组件库主题能表达。
- 许可：`gpui-base` / `gpui-component` 为 Apache-2.0，本仓库为 MIT；可以消费，但需保留许可与 NOTICE（是否新增 `THIRD-PARTY-NOTICES` 在 KIT-1 落地时决定）。
- 依赖面：`gpui-component` 正常依赖包含 rust-i18n、ropey、resvg、lsp-types、markdown、notify 等；tree-sitter / syntect 为可选特性，会显著增加编译时间与体积。

## 三、逐项结论

| 对象 | 结论 | 依据 |
|------|------|------|
| Markdown 预览 | **已替换**（KIT-1，2026-11-29） | 只读、自包含、不参与保存与 diff；`gpui_base::text::TextView::markdown` 已覆盖 markdown/html、表格、代码块、选择 |
| 编辑器语法高亮 | **已有扫描器；升级为可选**（KIT-2） | ED-4 已用零依赖扫描器落地；只有跨行状态 / 语言覆盖成为问题时，才借 highlighter 产出 token，保留现有行渲染与 `OpenFile` |
| 编辑器整体 | **可嵌入，需迁移模型**（KIT-3，待确认） | `EditorState`（rope + undo + 选区 + LSP）接管缓冲区，现有 `OpenFile` 状态机与保存链路要桥接 |
| Diff | **不替换**（KIT-4） | gpui-kit 的 diff 自述为 "Readonly, virtualized patch display"，没有 hunk 暂存与可编辑右侧 |
| Dock / layout | **分层复用** | 工具面板使用 `DockArea`；终端 pane 树、拖拽交换与持久化继续用 `cob-layout`，避免两套布局互相覆盖 |
| FILES/SCM/SEARCH 行 | **不替换** | 行模型按 revision 缓存、prepaint 取命中边界、`kit::fill` 玻璃规则；通用行组件会绕过这些契约 |
| 文本框 | **不替换** | `ui/text_field.rs` 的 IME 规则（composition generation、`WM_IME_ENDCOMPOSITION` 对齐、不拦截终端按键）是回归修复的产物 |
| 叶子控件（日期/颜色选择器、通知、Toast、Popover…） | **按需引入** | 当前没有同类实现，经 `ui/kit` 适配器包装、主题映射后可单独使用 |

### 为什么不整包替换

1. **主题隔离**：颜色唯一来源是 `ThemeSnapshot` / `Tone`，缓存里不得存解析后的 `u32`；`ui/kit` 是交互样式的唯一实现处（`interaction_styling_lives_in_kit` 审计）。带皮肤组件会把第二套主题与 hover 样式带进来。
2. **毛玻璃**：`kit::fill` 把同一状态画成半透明水洗；组件库主题按实色面板设计，`glass()` 这一层需要在映射处单独保留。
3. **IME 与光标几何**：ED-2 / ED-5 / ED-6 修复的是光标不参与布局、宽字符按单元格、IME 标记不拦截按键；换输入内核等于在高风险区重开一局。
4. **性能契约**：行模型 revision 缓存、虚拟化、prepaint 命中、Markdown 分块缓存、diff 行缓存；通用组件默认不是按这些约束设计的。
5. **键盘所有权与动效**：`KeyboardOwner`、`rem_scope::dialog`、`ui/motion.rs` 的 `FrameBudget` 降级都要求 UI 树按我们的规则组装。

## 四、分阶段待办

### KIT-1 Markdown 预览改用 gpui-kit TextView

- **状态**：已完成（2026-11-29，P2）；用户在真实窗口复核，Markdown 渲染正常（自动化截图受工具环境限制未采集）。
- **范围**：只替换 `render_markdown_preview` 的渲染层；`OpenFile`、保存、diff、查找不变。
- **落地内容**：
  1. `apps/desktop/Cargo.toml` 与工作区清单引入 `gpui-base = { version = "0.11", default-features = false, features = ["gpui-fast"] }`；`main` 在首个窗口前调用 `gpui_base::init(cx)`（组件库的 Theme、状态注册表与 reduced-motion 开关）。
  2. `markdown.rs` 从 1,268 行的解析 + 块模型 + 逐块渲染改为约 300 行的桥接层：`TextView::markdown` 负责解析、布局、虚拟化与选择；`PreviewCache` 只剩一个按 `theme.revision` 缓存的围栏代码高亮闭包（`TextView` 只要闭包的 `Arc` 变了就会重扫所有代码块，所以不能每帧新建）。
  3. 主题：`TextViewStyle` 从 `ThemeSnapshot` 映射正文/弱化/链接/选中（走 `theme.selection()`，保留 GL-2 的不透明补偿）/代码背景/边框；标题字号沿用原来的 26/21/18/16/14（`ui::ui_size`）；表格表头用 `panel` 背景、正文用 `text_secondary` 与 `text_xs`；围栏块用 `panel` 背景、`border_soft` 边框、`radius_md` 圆角与代码字体。另外 `install_theme` 调用 `markdown::install_base_theme`，把 foreground/background/border/selection 推进 `gpui_base` 的全局 Theme——`TextView` 自带的滚动条读的是它，否则深色主题上会出现近黑色滑块。
  4. 围栏代码着走原来的零依赖 `syntax::scan_line`：`CodeBlock::lang()` → `Lang::from_hint`，逐行扫描后把每行的字节区间平移到整块的偏移上，未知语言不着色。
  5. 图片：渲染前检查代码块与行内代码之外的 `![alt](url)`（`images_to_alt_text`，纯函数 + 单测）。本地文档里能 canonicalize 到工作区内的相对路径图片保留图片语法，并通过 `TextView::image_source` 交给 GPUI 的图片缓存加载；远程文档的相对路径图片由编辑器在打开后经 SFTP 异步预取到内容寻址临时文件，再进入同一解析器；HTTP、data URL、越界或失效路径仍替换为 alt 文本，既避免空图片框，也不让预览对远程资源发起网络请求。
  6. 512 KiB 上限保留（`preview_source`）；空文档仍显示 `Nothing to preview`；链接沿用 `TextView` 默认的 `App::open_url`（与旧实现相同）；滚动、选择、复制/全选由组件提供。
  7. 删除 `preview_list`/`preview_list_len`/`preview_list_key` 三个字段与 `sync_preview_list`；`CobDeckApp.markdown_cache` 保留为 `PreviewCache`（只剩高亮缓存）。
- **验收结果**：
  - `cargo test -p cobdeck --bins`：338 通过、0 failed、3 ignored（新增 8 个预览单测：alt 文本替换、代码内不替换、未闭合图片、普通链接、大小上限、整块偏移的代码高亮、未知语言、按 tab/version 缓存改写结果）；`cargo fmt --check` 干净；`cargo clippy -p cobdeck --bins` 600 条（基线 601，新增文件无警告）。
  - `cargo test --workspace` + `check-layers`：全绿（`cob-session` 的 `powershell_uses_readline_chords_and_a_writable_history` 在并行跑时偶发 `CreateProcessW` 失败，单独重跑通过，与本改动无关）。
  - 真实窗口：自动化截图未采集（本会话的工具环境无法创建 GUI 进程，连 `notepad.exe` 也启动不了）；用户 2026-11-29 手工复核 Markdown 渲染正常。构建产物已确认 exe 内仍带 PerMonitorV2 / common-controls v6 清单。
- **风险与取舍**：`TextView` 的排版与旧的逐块渲染不同（段落间距、列表缩进、标题下边框；旧版 1-2 级标题有下边框，新版没有）；主题映射不完整时浅色主题可读性可能下降；`gpui-pre` 的编译/链接成本见 §二。另外 `TextView` 的 `ListState` 用 `measure_all` 定位滚动条：**首次显示一份文档时它会测量全部块**（一次性，测量结果按版本缓存），因此 512 KiB 上限下的首帧成本高于旧实现只测可见块的做法；滚动本身仍是虚拟化的。首帧成本尚未实测。

### KIT-2 语法着色升级（tree-sitter / gpui-kit highlighter，可选）

- **状态**：待确认（P3）。ED-4 已于 2026-11-28 用零依赖扫描器落地，本项只在扫描器的上限成为实际问题时评估。
- **触发条件**：跨行语法（块注释、多行字符串、模板字符串）误判，需要覆盖现有 8 类以外的语言，或需要 LSP 诊断/补全。
- **范围**：只替换 token 来源，保留 `editor_line_element` 的行绘制、光标覆盖层、查找高亮、行索引缓存。
- **做法**：使用 `gpui_component::highlighter`（`LanguageRegistry` + 可选 tree-sitter 语言包）或 `syntect` 特性，按 `(tab id, version)` 缓存 token 范围，产出与现在相同的 `(Range, HighlightStyle)` 列表。
- **验收**：ED-4 的验收项；跨行注释与字符串；滚动与横向滚动不错位；大文件帧预算不退化。
- **备注**：若只是补几种语言或修少量误判，继续扩展 `src/syntax.rs` 即可，不引入本依赖。

### KIT-3 编辑器整体迁移 EditorState（立项评估）

- **状态**：待确认（P3）。**只有 KIT-1 落地（依赖成本被证实）或 KIT-2 的触发条件成立后再评估。**
- **收益**：tree-sitter 高亮、LSP 诊断/补全/hover、更成熟的 undo 与大文件处理。
- **代价**：`OpenFile` 的 buffer / undo / cursor 所有权迁移，并写双向同步（加载、保存、外部重载、diff 的 `working_text`、光标持久化）。适配层本身就是新的编辑器核心。
- **立项前必须写清验收清单**：远程保存 / etag 冲突 / 外部改动 / 热退备份 / 光标恢复 / diff 右侧回写 / 查找 / 滚动条 Git 标记 / IME / 快捷键所有权 / 编辑器抽屉与列宽 / 帧预算。
- **停止条件**：任何一项无法在不改变 `fs_service`、`cob-git`、热退与 `workspace-state.json` 语义的前提下通过，就不迁移。

### KIT-4 明确不采用

- **diff**：gpui-kit 的 diff 是只读 patch 展示；我们的 diff 是可编辑右侧 + hunk revert/暂存 + 远程 Git。
- **dock / layout**：`cob-layout` 与 pane 拖拽是产品资产。
- **FILES / SCM / SEARCH 行**：revision 缓存、prepaint 命中、`kit::fill` 玻璃规则。
- **单元格文本输入**：IME 规则与 `ui/text_field.rs` 强绑定。
- **终端渲染**：`Frame` 快照与 `cob-term-core` 契约，与组件库无关。

### KIT-5 1.0 UI 层全面改用 gpui-kit 组件（待办）

- **状态**：待办（2026-12-01，用户提出 1.0 重构方向）。范围、优先级、迁移顺序与验收标准均待立项。
- **需求**：1.0 版本重构时，UI 层全面使用 gpui-kit（`gpui-base` / `gpui-component`）现有组件，替换自建控件与逐模块手写的交互样式。
- **与既有结论的关系**：§三 与 KIT-4 的「不替换」结论按 0.x 现状记录，KIT-5 不默认推翻。立项时逐项复核 diff、dock/layout、FILES/SCM/SEARCH 行、文本框、终端渲染，以及 §二 的主题映射、毛玻璃、IME 与性能契约；任何一项无法在不改变现有产品语义与用户数据的前提下通过，就保留自建实现并在本文写明原因。
- **立项前必须产出**：组件对照清单（每个自建控件 → gpui-kit 组件或保留）、迁移顺序（低风险叶子控件先行）、每阶段验收（主题映射、毛玻璃、IME、帧预算、键盘所有权、`interaction_styling_lives_in_kit` 审计）与回退方案（单点替换或 feature flag，不改变状态文件与用户数据）。

### KIT-5-demo 主界面原型（已完成，2026-12-02）

- **状态**：已完成，随后随原型清理删除。分支 `feat/1.0-gpui-kit` 曾新增独立 crate `apps/kit-demo`（二进制 `cobdeck-kit-demo`），不修改 `apps/desktop`；该 crate 已于 2026-12-15 删除，以下保留历史评估结论。
- **范围**：标题栏 + 工作区侧栏 + 标签栏 + 模拟终端 + 右侧 FILES/SEARCH/GIT + 状态栏 + 命令面板/设置浮层 + 明暗主题切换；数据全部 mock，用于视觉与交互评估。
- **组件**：`Sidebar`、`TabBar`/`Tab`、`Tree`、虚拟化 `List`/`ListDelegate`、`Input`、`StatusBar`、`Settings`/`SettingField`、`Button`、`Notification`，全部来自 `gpui-kit 0.11`。
- **实测结论**：
  1. `gpui-kit 0.11` 与仓库 pin 的 `gpui-fast =0.1.19` 可编译、可运行；`0.12` 需要 `0.1.20`，暂不可用。
  2. 组件库的 Root 弹层：最小探针 `apps/kit-demo/src/bin/dialog_probe.rs` 在默认 `WindowOptions` 与 `TitleBar::window_options()`、明暗两套主题下，`open_dialog` 以及包含 `Settings` 的对话框都正常绘制，说明 gpui-kit 0.11 的 Dialog 在 gpui-fast 0.1.19 下可用。demo 最初观察到「`has_active_dialog == true` 但不可见」，该现象无法在最小探针中复现，属于 demo 会话状态相关，不能归因于引擎不兼容。demo 仍用应用内浮层实现命令面板/设置，只是减少对 Root 弹层的依赖，不代表组件不可用。
  3. Windows 上 `TitleBar` 的子元素处于非客户区，按钮收不到客户端点击。**产品决定：1.0 不在标题栏放应用按钮**，标题栏只保留品牌与系统窗口控制，因此不构成阻塞；需要交互按钮时放在客户端区域（demo 放在标签栏右侧）。
  4. 图标必须注册 `gpui_kit::assets::AllAssets`；默认 `Assets` 只含组件默认子集，`Command`/`Sun`/`Server` 等全量图标不可见。
  5. `Settings` 只暴露整页入口，`SettingPage`/`SettingGroup` 的 render 是 crate 内部；数据用 `SettingField` + `Global`，且必须放在 Dialog/浮层/页面里。
  6. `Tab` 设置 `.icon()` 后 `label` 不渲染（0.11 实现二选一），图标 + 文字需用 `.prefix(Icon)`。
- **未覆盖**：真实 PTY/SSH、编辑器与 diff、Dock 拖拽布局、毛玻璃材质、IME、帧预算。
- **运行**：原型当时通过 `scripts/kit-dev.ps1` 启动；该脚本已随 `apps/kit-demo` 一并删除。

### KIT-5-v1 第一版 CobDeck（已完成，2026-12-02）

- **状态**：已完成第一版。分支 `feat/1.0-gpui-kit` 新增 `apps/desktop`（二进制 `cobdeck`），是一个**真实可用**的本地终端工作区，不再是 mock demo；`apps/kit-demo` 曾用于纯视觉对照，现已删除。
- **复用**：`cob-term-core` / `cob-session` 提供真实 PTY 与不可变帧；`cob-fs` 提供文件树与文件名搜索；`cob-git` 提供状态；`cob-workspace` 提供工作区列表与持久化；`cob-persist` 负责原子写。
- **共享渲染器**：把 `apps/desktop/src/ui/terminal.rs` 提取为独立渲染模块，现由 `crates/cob-term-gpui` 持有（依赖 `cob-term-core` + `gpui-fast`，不含 0.x 的 app 状态）。0.x 的 `ui::terminal` 改为重导出，1.0 的 `TerminalPane` 直接使用同一个 `TerminalElement`；终端绘制只有一份实现。
- **第一版覆盖**：真实本地终端标签、IME 提交与 Ctrl+Shift+V 粘贴、窗口缩放 reflow；本地工作区新建/切换；FILES 懒加载树；SEARCH 文件名模糊查找（后台线程 + 代际取消）；GIT 状态与“暂存全部”；基于 gpui-kit `Editor` 的只读文件标签；命令面板；设置（深浅主题、终端/界面字号）；状态栏；七组快捷键。
- **ui 组件**：`TitleBar`、`Sidebar` 系列、`TabBar`/`Tab`、`Tree`/`TreeState`、`ListItem`、`Input`/`InputState`、`Editor`/`EditorState`、`Button`、`Settings`/`SettingField`、`StatusBar`，全部来自 `gpui-kit 0.11`；图标使用 `AllAssets`。
- **文件查看**：不再手写只读列表，改用 gpui-kit 的 `Editor` / `EditorState`（只读模式），行号、软换行、选区、查找与右键菜单由组件提供；`gpui-kit` 启用 `syntect` feature，≤64 KiB 的文件有语法着色。可编辑 + 保存/脏标记/etag 冲突/关闭保护仍属于后续阶段。
- **已知限制（已在 P1 复核推翻）**：当时判断 gpui-kit 的 syntect 后端对 >64 KiB 文档走后台解析、只读编辑器不会在解析完成后重排着色。P1 实测 256 KB 文件有完整着色，后台解析完成后的 `notify` 会触发重绘（见 KIT-5-v1-P1）。
- **状态目录**：0.2.0 默认写 EXE 旁的 `.cobdeck`（`COBDECK_STATE_DIR` / `COBDECK_STATE_DIR` 可覆盖，`scripts/dev.ps1` 默认写 `target\debug\.cobdeck`）；启动时由独立兼容模块一次性导入 0.1 的工作区与终端布局。
- **实测**：真实窗口中终端执行 `echo abc123` 正确回显；FILES 展开真实目录并列出子项；点击文件打开只读标签（已打开 `Cargo.lock`、`Cargo.toml`、`CLAUDE.md`）；GIT 显示真实分支与改动数。截图见 `target\v1-state`。
- **第一版边界**：无 SSH/远程、无分屏与 `cob-layout`、无可编辑编辑器/diff、无内容搜索、无 Git 提交输入、无工作区删除/分组、无标签与会话持久化、无终端选区/鼠标上报/滚动条、无毛玻璃、无中英文切换。逐项见 `apps/desktop/README.md`。
- **运行**：`.\scripts\dev.ps1`（`-Release` / `-NoBuild` / `-Watch` / `-Alacritty`）。
- **后续计划**：阶段、组件对照、待办与验收标准见 [1.0-REFACTOR.md](1.0-REFACTOR.md)。

### KIT-5-v1-P1 编辑器闭环（已完成，2026-12-03）

- **范围**：`EditorState` 可编辑；dirty 标记；`Ctrl+S` 保存（编码/行尾保留、etag 复核、temp+rename）；脏标签关闭用 gpui-kit `Dialog`；外部改动与保存冲突；命令面板换 `Command` / `CommandState`；>64 KiB syntect 复核。
- **组件实测**：
  1. `EditorState` 可编辑路径正常（`InputEvent::Change` 订阅、`set_value` 重置重载、`set_selected_range` 恢复光标）；标签脏标记由外壳渲染，所以编辑器需要 `EditorEvent::Changed` 通知父视图。
  2. `command::{Command, CommandState}` 可直接放在应用内浮层：查询过滤、方向键、Enter、Esc 全部由组件处理。`on_cancel` 在组件自己的 action dispatch 内同步执行，宿主必须用 `window.defer` 再关闭浮层，避免在更新期间 drop 实体。空结果文案来自组件（当前英文，P6 的 `rust-i18n` 一并切换）。
  3. `WindowExt::open_dialog` + `DialogFooter` 可做三按钮确认；对话框 builder 会重跑，必须捕获已存在的实体/Sender，不能在里面 `cx.new`。
  4. **`KeyBinding` 上下文坑**：第三个参数是 predicate，语法为 `Input && mode == editor`；直接写元素上下文 `key_context("Input mode=editor")` 会在 `bind_keys` 启动时 panic（`unexpected character 'm'`）。
  5. `syntect` >64 KiB：后台解析完成会调用 `apply_highlighter_fold_candidates` 并 `cx.notify()`，编辑器重绘后着色；256 KB 文件 250 ms 内可见颜色，首帧日志 1 ms。
- **验收**：`cargo check --workspace`、`cargo fmt --all --check`、`cobdeck` clippy 无警告、`cargo test -p cobdeck` 7 项、`cargo test -p cob-fs` 53 项、`check-layers` 全部通过；明暗两套真实窗口截图见 `target\v1-p1`。
- **仍未覆盖**：热退备份、远端编辑器保存（P4）；原生窗口关闭的脏缓冲保护已于 2026-12-04 补齐。

### KIT-5-v1-P2 DockArea 与终端分屏（已实现，2026-12-03）

- **范围**：FILES/SEARCH/GIT 迁入 gpui-kit `DockArea`；终端 tab 接入 `cob-layout`，补充四向分屏、关闭、拖动交换、分隔条与 zoom；新增 1.0 独立 `layouts.json`。
- **组件实测**：
  1. `DockSkin::dock_area` + `panel_handle` 可直接承载应用侧 Panel 实体；`add_panel_view` 创建右侧 Dock，`DockSkin` 提供折叠、拖拽和分隔条。
  2. Dock 面板不能在自己的 `render` 中 `WeakEntity::update` 根 shell；gpui-fast 会报 `cannot update DeckApp while it is already being updated`。1.0 改为面板持有工作区快照，用户输入事件才回调根实体。
  3. 终端正文点击也不能在子实体事件链中同步激活父 shell；改为 `PaneEvent::Activated` 后用 `window.defer` 更新 active pane。分隔条 mouse-up 直接使用 listener 的 `this`，禁止在 `cx.listener` 内再 `WeakEntity::update` 同一实体。
  4. `cob-layout` 的分屏新增固定把 pane 加成 second；左/上分屏通过 split 后交换实现，复用现有比例、交换和序列化测试。
- **验收**：`cargo test -p cobdeck` 12 项、`cargo check -p cobdeck`、`cargo clippy -p cobdeck --no-deps -- -D warnings`、`check-layers.ps1` 通过；真实窗口截图验证 DockArea、右分屏与同状态目录重启恢复。最终点击修复后的连续窗口回归待补。
- **数据边界**：`layouts.json` schema v1 与 `workspaces.json` 分离；布局损坏只回退布局，不清工作区列表。

### KIT-5-v1-P6 Agent 状态面与标签右键（进行中，2026-12-04）

- **范围**：标签状态点、状态栏 agent 状态、后台完成通知、状态动效/降级、代码字号与 Agent 设置、标签栏右键菜单；侧栏工作区点复用同一规则。
- **组件实测**：
  1. `Tab::prefix(impl IntoElement)` 可放一个实体化的状态点（`Entity<StatusMarkView>`）再拼图标；点只在自身 `cx.notify()` 时重绘，标签条不随脉动重建。
  2. `menu::{ContextMenuExt, PopupMenu, PopupMenuItem}`：给带 `.id()` 的容器加 `.context_menu(|menu, window, cx| ...)` 即可；builder 每帧可能重跑，回调里只能 clone 已捕获的 `WeakEntity`，不能 `cx.new`。
  3. `StatusBar::left/right` 接受任意 `IntoElement`，活动 pane 的 agent 名称/状态直接拼进去。
  4. `Theme::update` 同时设置 `font_size`（界面 rem 基准）与 `mono_font_size`（编辑器/diff）；两者互不影响，终端字号仍只走 `TerminalStyle`。
  5. `SettingField::switch` 与 `SettingField::render` 可做布尔开关和只读快捷键行；`SettingField::render` 需要显式类型参数（`SettingField::<SharedString>::render`），否则泛型 `T` 无法推断。
- **仍未覆盖**：i18n、`cob-theme` 毛玻璃/主题包适配、`FrameBudget` P95 自动降级。
- **验证边界**：本环境无交互桌面且与 P5 并行开发，真实窗口截图与全部单测需在 Windows 合并后补。

### KIT-X `cob-term-gpui` 可复用终端组件（已完成，2026-12-09）

- **边界**：`cob-term-core` 继续拥有 VT 网格与输入协议，`cob-session` 拥有 PTY/SSH actor；
  `cob-term-gpui` 同时持有不可变 `Frame` 的绘制，以及 GPUI 终端视图的键盘/IME、选区/
  剪贴板、历史建议、搜索、右键请求与滚动交互。
- **适配层**：0.x 的 `ui::terminal_view` 变成重导出，1.0 的 `TerminalPane` 只保留
  本地/SSH 传输、重连、Agent 轮询与 pane 生命周期。两边不再各自维护一套交互实现。
- **主题**：`TerminalStyle::from_gpui_kit` 从 gpui-kit 全局 `Theme` 读取代码字体、
  字号、滚动条与搜索栏颜色；16 色 ANSI palette 仍由主题包显式提供，因为 gpui-kit
  没有终端调色板概念。
- **渲染层合并（2026-12-11）**：原独立绘制 crate 的 `TerminalElement`、绘制缓存、
  选区与滚动条几何及测试已迁入 `cob-term-gpui`；两个 shell 和 CI 都只依赖该 crate。
- **验证**：`cob-term-gpui`、1.0 与 0.x 终端测试通过，分层检查通过。

## 五、风险与依赖

- **版本联动**：gpui-kit 要求 `gpui-fast ^0.1.19`，与 `=0.1.19` 的 pin 互相牵制；升级 GPUI 需要 gpui-kit 先发版。
- **构建成本（KIT-1 实测）**：`gpui-base` 正依赖包含 `markdown`、`html5ever`、`ropey`、`lsp-types`、`jiff`、`schemars` 等；更重的是它把 `gpui-pre 0.3.14` 一并编译并链接。debug 可执行文件从约 811 MB 增至约 1.08 GB（含调试信息），链接时间也相应变长。tree-sitter 仍未引入；`syntect` 在 KIT-5-v1 随 1.0 启用。
- **主题双轨**：在 `ThemeSnapshot` 与 gpui-kit Theme 之间做映射期间，两套 token 可能漂移；需要一条"主题改动必须同步映射"的检查（至少单测或截图基线）。KIT-1 只映射预览用到的颜色，`TextView` 自己的 Theme 只提供表格/代码块的默认排版。
- **许可**：Apache-2.0 代码引入 MIT 仓库需保留许可与 NOTICE，发布包中加入第三方声明。新增 `THIRD-PARTY-NOTICES.md`。
- **回退**：KIT-1 / KIT-2 都应能通过 feature flag 或单点替换回退，不改变状态文件与用户数据。KIT-1 的回退点是 `markdown.rs` 与 `render_markdown_preview`（`git revert` 即可），状态文件没有改动。

## 六、何时重新评估

- 我们在编辑器/预览上新增的能力与 gpui-kit 已有实现重叠时；
- gpui-kit 开始提供终端/工作区级别的能力，且与 `PRODUCT.md` 的 agent 工作流一致时；
- gpui-fast 升级受阻，或 gpui-kit 与 gpui-fast 版本不再同步时；
- KIT-1 落地后实测收益明显低于预期（依赖与主题桥成本高于收益）。
