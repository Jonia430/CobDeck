# gpui-kit 复用评估（待办）

更新于 2026-11-28。**本文是计划，尚未接入任何 gpui-kit 依赖。** 状态约定沿用 [REQUIREMENTS-2026-11-27.md](REQUIREMENTS-2026-11-27.md)：`待确认` / `待办` / `进行中` / `已完成` / `不实施` / `待讨论`。

结论先行：

- **Markdown 预览可以直接换**（KIT-1，唯一低风险高收益项）。
- **编辑器语法高亮已有扫描器实现**（ED-4，2026-11-28）；跨行状态或 LSP 成为瓶颈时，再只借 highlighter（KIT-2），不动 buffer / undo / cursor。
- **编辑器整体迁移可做但属于立项评估**（KIT-3），换的是模型，不是控件。
- **diff、dock/layout、FILES/SCM/SEARCH 行、文本框不替换**（KIT-4）。

## 一、当前状况

- 仓库没有 `gpui-kit` / `gpui-base` / `gpui-component` 依赖；GPUI 只有 `gpui-fast` 0.1.19（`apps/desktop/Cargo.toml`）。
- 自建组件：`apps/desktop/src/ui/kit/`（row / button / select / slider / splitter / tabs / surface / overlay / fill）与 `ui/text_field.rs`、`ui/motion.rs`、`ui/material.rs`、`ui/status_mark.rs`。
- 编辑器：`app/editor/*` + `editor_model.rs` + `editor_drawer.rs` 约 9,800 行；`OpenFile` 有 30 多个字段（`editor_model.rs`），保存走 `fs_service`/`RemoteFs`（临时文件 + rename + etag 复核），另有热退备份、`workspace-state.json` 光标恢复、外部改动检测、`saving`/`close_after_save`。
- 编辑器已有按行扫描的语法着色（ED-4，2026-11-28）：`syntax.rs` 覆盖 Rust / Python / Shell / C 家族 / JSON / TOML / SQL / Markdown；编辑器只扫描可见行，`merge_editor_highlights` 把 token 前景色与查找/选区背景合成有序不重叠区间。没有跨行状态（块注释、多行字符串不延续），也没有增量缓存。
- Markdown 预览：`markdown.rs`（1,268 行），手写解析 + `PreviewCache` + 虚拟化 `gpui::list`；覆盖标题、段落/内联、列表、引用、围栏代码、表格；图片渲染为 alt 文本；链接用 `InteractiveText` + `link_offsets` 前缀和定位。
- diff：`app/editor/diff.rs`（3,139 行），可编辑右侧、共享横向滚动、折叠 gap、行内 hunk revert / 暂存，接 `cob-git` / `RemoteGit`。

## 二、兼容性事实（2026-11-28 核对）

- GPUI Kit 由 longbridge 维护（`github.com/longbridge/gpui-kit`），与 `gpui-fast` 同组织；分层为 `gpui-kit`（入口）→ `gpui-base`（无样式行为/基础设施）+ `gpui-component`（60+ 带皮肤组件）+ `gpui-kit-assets`。
- `gpui-base 0.11.0` / `gpui-component 0.11.0` 同时支持两种引擎：默认 `gpui-pre`（Zed 官方 GPUI 快照），**关闭默认特性并开启 `gpui-fast` 时只链接 `gpui-fast`**：

  ```toml
  gpui-base = { version = "0.11", default-features = false, features = ["gpui-fast"] }
  gpui-component = { version = "0.11", default-features = false, features = ["gpui-fast"] }
  ```

- 依赖要求 `gpui-fast ^0.1.19`，与本仓库的 `=0.1.19` pin 一致；这意味着 **gpui-fast 升级必须等 gpui-kit 同步发版**，不能单方面跟进。
- 组件依赖其全局 Theme（`ActiveTheme`）与 assets；接入时必须完成初始化，并把 `cob_theme::ThemeSnapshot` / `Tone` 映射过去。毛玻璃的半透明填充（`glass()` / `kit::fill`）是 CobDeck 自己的语义，需要在映射层保留，不能假设组件库主题能表达。
- 许可：`gpui-base` / `gpui-component` 为 Apache-2.0，本仓库为 MIT；可以消费，但需保留许可与 NOTICE（是否新增 `THIRD-PARTY-NOTICES` 在 KIT-1 落地时决定）。
- 依赖面：`gpui-component` 正常依赖包含 rust-i18n、ropey、resvg、lsp-types、markdown、notify 等；tree-sitter / syntect 为可选特性，会显著增加编译时间与体积。

## 三、逐项结论

| 对象 | 结论 | 依据 |
|------|------|------|
| Markdown 预览 | **直接替换**（KIT-1） | 只读、自包含、不参与保存与 diff；`gpui_base::text::TextView::markdown` 已覆盖 markdown/html、表格、代码块、选择 |
| 编辑器语法高亮 | **已有扫描器；升级为可选**（KIT-2） | ED-4 已用零依赖扫描器落地；只有跨行状态 / 语言覆盖成为问题时，才借 highlighter 产出 token，保留现有行渲染与 `OpenFile` |
| 编辑器整体 | **可嵌入，需迁移模型**（KIT-3，待确认） | `EditorState`（rope + undo + 选区 + LSP）接管缓冲区，现有 `OpenFile` 状态机与保存链路要桥接 |
| Diff | **不替换**（KIT-4） | gpui-kit 的 diff 自述为 "Readonly, virtualized patch display"，没有 hunk 暂存与可编辑右侧 |
| Dock / layout | **不替换** | `cob-layout` + 拖拽/交换 + 撤销是产品资产，换掉等于重做工作区 |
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

- **状态**：待办（P2）。
- **范围**：只替换 `render_markdown_preview` 的渲染层；`OpenFile`、保存、diff、查找不变。
- **做法**：
  1. 引入 `gpui-base`（`default-features = false, features = ["gpui-fast"]`），完成组件库初始化；
  2. 用 `TextView::markdown` 替换 `markdown::render_block` 与 `PreviewCache`；
  3. 主题：把 `ThemeSnapshot` 的正文、弱化、代码、链接、表格边框映射到 TextView 样式；代码块 token 颜色接 `theme.syntax()`；
  4. 链接点击接回 `reveal_open_path`（`apps/desktop/src/app/editor/mod.rs`）；
  5. 删除或保留 `PreviewCache` 视后者性能而定：若 TextView 自带缓存，删掉我们按 `(tab id, version, length)` 的解析缓存。
- **验收**：
  - 现有 `markdown.rs` 单测覆盖的语法（标题、强调、列表、引用、围栏代码、表格、链接、alt 文本）逐项对照；图片行为明确（当前为 alt 文本）；
  - 链接点击、相对路径、远程文件链接与现状一致；
  - 512 KiB 上限、虚拟化滚动、两种主题（含毛玻璃）截图对比，帧成本不高于现状；
  - `cargo test --workspace` 与 `check-layers` 全绿。
- **风险**：TextView 的排版/选择行为与手写块渲染不同；组件库自带 i18n / assets 的额外依赖；主题映射不完整会导致浅色主题可读性下降。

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
- **终端渲染**：`Frame` 快照与 `cob-term` 契约，与组件库无关。

## 五、风险与依赖

- **版本联动**：gpui-kit 要求 `gpui-fast ^0.1.19`，与 `=0.1.19` 的 pin 互相牵制；升级 GPUI 需要 gpui-kit 先发版。
- **构建成本**：组件库依赖多、特性多；tree-sitter / syntect 会让编译时间明显上升。KIT-1 只引 `gpui-base` 可把增量控制在较小范围。
- **主题双轨**：在 `ThemeSnapshot` 与 gpui-kit Theme 之间做映射期间，两套 token 可能漂移；需要一条"主题改动必须同步映射"的检查（至少单测或截图基线）。
- **许可**：Apache-2.0 代码引入 MIT 仓库需保留许可与 NOTICE，发布包中加入第三方声明。
- **回退**：KIT-1 / KIT-2 都应能通过 feature flag 或单点替换回退，不改变状态文件与用户数据。

## 六、何时重新评估

- 我们在编辑器/预览上新增的能力与 gpui-kit 已有实现重叠时；
- gpui-kit 开始提供终端/工作区级别的能力，且与 `PRODUCT.md` 的 agent 工作流一致时；
- gpui-fast 升级受阻，或 gpui-kit 与 gpui-fast 版本不再同步时；
- KIT-1 落地后实测收益明显低于预期（依赖与主题桥成本高于收益）。
