# 需求清单（2026-11-27）

来源：`tmp/新需求.txt`（用户 2026-11-27 提出，共 9 组 19 项）。本文按模块整理、给出代码现状、验收标准与实施优先级，作为后续开发与进度跟踪的单一清单。

2026-11-28 追加：UI 组件复用评估（KIT-1–KIT-4，是否引入 longbridge 的 GPUI Kit）。完整评估、兼容性事实与逐项结论见 [GPUI-KIT.md](GPUI-KIT.md)，本文只记待办与状态。

2026-11-28 追加：工作区分组与会话视图（GRP-1–GRP-4、SES-1，来源 `tmp/session_manage.txt`）。

2026-12-01 追加：KIT-5（1.0 版本 UI 层全面改用 gpui-kit 现有组件重构，待办）。

状态约定：`待确认` / `待办` / `进行中` / `已完成` / `不实施` / `待讨论`。

## 总览与优先级

优先级按「用户可见收益 ÷ 改动风险」排序，并考虑依赖关系（光标几何类需求合并处理）。

| ID | 模块 | 需求 | 难度 | 优先级 | 状态 |
|----|------|------|------|--------|------|
| TX-1 | 文案 | 新建 tab 去掉提示小字 | 极小 | P0 | 已完成 |
| TX-2 | 文案 | 删除文件弹窗去掉多余问句 | 极小 | P0 | 不实施 |
| GL-3 | 毛玻璃 | 关闭毛玻璃时去掉滑块下的小字提示 | 极小 | P0 | 已完成 |
| ST-1 | 设置页 | 字体下拉框去掉 √、修复长字体名显示 | 小 | P0 | 已完成 |
| SC-1 | Git | 已删除文件用删除线标记 | 小 | P0 | 已完成 |
| WS-1 | 工作区 | 状态优先级：已完成待查看 > 工作中 | 小 | P0 | 已完成 |
| ED-1 | 编辑器 | 三击选中整行 | 小 | P0 | 已完成 |
| FS-1 | FILES | 应用内文件操作后自动刷新 | 小 | P0 | 已完成 |
| ED-2 | 编辑器 | 光标不再挤动行内文字 | 小 | P1 | 已完成 |
| ED-6 | 编辑器 | 鼠标点击定位光标准确（与 ED-2 同批） | 中 | P1 | 已完成 |
| ED-5 | 编辑器 | 偶发「无法删除」bug（IME 标记闸门） | 中 | P1 | 已完成 |
| GL-2 | 毛玻璃 | 非毛玻璃下终端选中态不可见 | 中 | P1 | 已完成 |
| SH-1 | SSH | 会话区显示 pane 标题而非 user@IP | 小-中 | P1 | 已完成（待 SSH 复核） |
| PN-1 | Pane | 标题后显示当前路径（可开关，默认关） | 中 | P1 | 不实施 |
| SC-2 | Git | 去掉 Hunk 弹窗，diff 内联「+」暂存 | 中 | P1 | 已完成（待 SSH 复核） |
| GL-1 | 毛玻璃 | Win10 虚拟机中 FILES 悬浮态卡顿 | 中-大 | P2 | 已测量（master 未复现，待复测） |
| ED-3 | 编辑器 | 缩进参考竖线 | 中 | P2 | 已完成 |
| ED-4 | 编辑器 | 按文件格式语法高亮 | 大 | P2 | 已完成 |
| VT-1 | 终端内核 | 是否删除 alacritty 回退内核、只保留 libghostty-vt | 大 | P2 | 待讨论 |
| KIT-1 | UI 组件 | Markdown 预览改用 gpui-kit `TextView` | 中 | P2 | 已完成 |
| KIT-2 | UI 组件 | 语法着色升级（tree-sitter / gpui-kit highlighter，可选） | 中-大 | P3 | 待确认 |
| KIT-3 | UI 组件 | 编辑器整体迁移 `EditorState` 评估 | 大 | P3 | 待确认 |
| KIT-4 | UI 组件 | diff / dock / 行组件 / text field 不采用 gpui-kit | — | — | 不实施 |
| KIT-5 | UI 组件 | 1.0 版本 UI 层全面使用 gpui-kit 现有组件重构 | 大 | P2 | 待办 |
| GRP-1 | 工作区 | 分组模型、顺序与持久化（按主机） | 中-大 | P2 | 已完成 |
| GRP-2 | 工作区 | 空白处 / 主机行右键「新建分组」 | 小 | P2 | 已完成 |
| GRP-3 | 工作区 | 工作区拖入分组、组内排序、组间排序 | 中 | P2 | 已完成 |
| GRP-4 | 工作区 | 分组行右键「解散分组」 | 小 | P2 | 已完成 |
| SES-1 | 会话区 | 右键空白显示该主机全部会话 | 中 | P2 | 已完成 |

实施批次建议：

- **批次 1（低风险快赢，1 天内）✅ 2026-11-27 已完成**：TX-1、GL-3、ST-1、SC-1、WS-1、ED-1（见文末「批次 1 实施记录」）；TX-2 经用户决定保留原文，未实施；FS-1 的 watcher 计时改动已回退，应用内操作自动刷新路径复核通过（含 SSH，未改代码）。
- **批次 2（编辑器光标几何）✅ 2026-11-28 已完成**：ED-2 + ED-6（同一套坐标），随后 ED-5（见文末「批次 2 实施记录」）。
- **批次 3（交互与外观）✅ 2026-11-28 完成**：GL-2（真实窗口验证通过）、SH-1、SC-2（本地真实窗口验证通过，SSH 与冲突场景待复核）；PN-1 经用户决定整个去掉。
- **批次 4（需要设计决策或环境实测）✅ 2026-11-28**：ED-3、ED-4 完成并在真实窗口验证；GL-1 在 master/本 VM 实测未复现（详见「批次 4 实施记录」），待用户在 0.1.16+ 构建复测。
- **批次 5（待讨论，产品/构建策略）**：VT-1（是否删除 alacritty 回退内核）。
- **批次 6（后续 UI 组件复用，2026-11-28 追加）**：KIT-1（Markdown 预览）✅ 2026-11-29 完成 → KIT-2（语法着色升级，ED-4 扫描器之后的可选项，待确认）→ KIT-3（编辑器迁移立项评估，待确认）；KIT-4 在 0.x 现状下明确不做；KIT-5（1.0 UI 层全面改用 gpui-kit）2026-12-01 记入待办，待立项。顺序按「收益 ÷ 改动风险」排，KIT-1 是唯一低风险项。
- **批次 7（工作区分组与会话视图，2026-11-28 追加）✅ 2026-11-28**：GRP-1（存储形状 B：显式 `sidebar_order` + 组内成员表）→ GRP-2/GRP-4 → GRP-3 → SES-1，见文末「批次 7 实施记录」。

---

## 一、编辑器

### ED-1 三击选中整行

- **现状**：`editor_mouse_down`（`apps/desktop/src/app/editor/mod.rs:989`）只区分 `click_count >= 2`（双击选标识符）和单击；`ClickEvent` 已带 `click_count`，三击目前落入双击分支。
- **改动**：`>= 3` 时选中 `line_range(&file.text, offset)` 的整行（含行尾换行，与 VS Code 一致），`selection_anchor = start`、`cursor = end`；双击、单击分支保持不变。
- **验收**：连续点击同一行三次，整行高亮；三击后按 Backspace 删除整行；在空行与末行上同样生效。
- **状态**：已完成（2026-11-27）。`ui.ps1` 每次调用都需要启动 PowerShell，无法在系统双击窗口期内完成三次独立调用，所以真实窗口的三击没有截图；依据是 `line_range_includes_the_trailing_newline` 单测与该分支的代码审查。后续手工点一次即可确认。

### ED-2 光标挤动后续文字

- **现状**：`editor_line_element`（`editor/mod.rs:1600` 附近）把激活行拆成 `before` / 光标 / `after` 三个子元素，光标是行内的 `div().w(px(2.0))`。光标只要落在行内，光标之后的文字就整体右移 2px；也正是 ED-6 点击偏移的来源之一。
- **改动**：光标改为**绝对定位覆盖层**：行容器 `relative`，文字按完整行一次绘制，光标 `absolute` 于 `left = gutter + padding + column × editor_char_width`，不参与布局。列出光标在行首/行尾/中文/制表符时的定位。
- **风险**：行内 `flex` 布局与 `min_row_width`、横向滚动、`clipped`（长行截断）的配合；改完需截图对比行宽。
- **验收**：移动光标到任意位置，行内文字像素位置不变（截图 diff 为空）；与 ED-6 一起验证点击后光标命中位置。
- **状态**：已完成（2026-11-28）。各位置的光标定位（`editor_cell_width` 按单元格计，宽字符 2 格）：
  - 行首：`left = 0`，落在行内文字起点，与旧版一致；
  - 行尾：`left = 整行单元格数 × 字宽`，空行时为 0（覆盖层不占布局，空行也能画出来）；
  - 中文：每个宽字符按 2 格累计，光标落在字形边界而不是「字符序号 × 字宽」；
  - 制表符：编辑器不展开 Tab，制表符由字体排成一个字形，因此按 1 格计（与旧版和点击换算一致）；
  - 截断：超长行被 `clamp_editor_line` 裁剪后，光标若落在可见部分之外，画在可见文字末尾（与省略号重叠），与点击换算的上限一致。
  - 实现后的文字只按整行 shaping 一次，光标位置不再影响任何字形位置（旧版在光标处断开 shaping，跨断点的字距本身也会变）。
  - 真实窗口验证：同一行在光标位于行首与行中时逐列比较像素，只有两处光标柱的列不同、没有任何文字像素位移（详见「批次 2 实施记录」）。

### ED-3 缩进参考竖线

- **现状**：编辑器为虚拟化 `uniform_list`，每行由 `editor_line_element` 自绘，目前无任何缩进参考线；Tab 键插入两个空格（`insert_at_caret(file, "  ")`）。
- **改动**：按当前行首个非空白字符之前的空格数，绘制 `n` 条 1px 竖线（颜色用新增的 `Tone::…` 或复用 `theme.border`，不得写死色值）。竖线作为行内容的兄弟层绘制，避免影响命中测试。
- **决策（2026-11-28）**：固定按 2 空格一级（正是编辑器 Tab 键插入的宽度），不探测 `rustfmt.toml` / `.editorconfig`。
- **验收**：多级缩进文件竖线对齐；主题切换颜色跟随；滚动与横向滚动时不错位；不影响点击定位与选中。
- **状态**：已完成（2026-11-28）。实现：
  1. `indent_guide_levels`（`app/editor/mod.rs`，纯函数）：每 2 个前导空格一级；只数空格（编辑器不展开 Tab，制表符按一个字形绘制，不算缩进级别）；上限 30 级，避免病态行产生上千个元素。
  2. 每级一条 1px 竖线，`absolute` 定位在 `level × 2 × editor_char_width`，与文字同容器、作为光标覆盖层的兄弟层绘制：不参与布局，也不进入命中测试；颜色用 `theme.border_soft`（随主题切换），高度取行高。
  3. 只在虚拟列表的可见行上构建，与语法着色同一层；滚动/横向滚动时随行移动，点击换算与选区仍走 `editor_point_to_line_column` 的单元格坐标，二者互不影响。
  4. Git diff 是独立行渲染器（`app/editor/diff.rs`，不走 `editor_line_element`），同步补上：`diff_indent_guides` 复用 `indent_guide_levels`，把竖线放在上下文行与改动行两侧各自的 `left(-h_scroll)` 滚动容器里，左侧（旧）与右侧（新/工作区）都显示，横向滚动与文字一起移动。
  - 单测：`indent_guides_follow_each_two_space_level`（0/1/2/3/5 个空格、Tab、1000 空格截到 30）。
  - 真实窗口（150% DPI，`target/verify-b4/`）：`syntax.rs` 的 `enum Lang` 成员行（4 空格）显示两条对齐竖线（`indent-crop.png`）；另外在 GIT 面板打开的并排 diff 两侧同样显示（见实施记录）。

### ED-4 按文件格式语法高亮

- **现状**：编辑器一律 `text_secondary` 单色（`editor_line_element`），唯一着色来自查找高亮与选区；`src/syntax.rs`（501 行）只是一个轻量扫描器，仅服务 Markdown 代码块与 diff 文本，不作用于编辑器主缓冲区。
- **改动方向（需决策）**：
  1. **扩展 `src/syntax.rs`**：按扩展名选 tokenizer，逐行产出 `(Range, HighlightStyle)`，直接接入既有的 `highlight` 列表（与查找高亮相同的通道）。零新依赖，但只能覆盖少数语言（Rust/JSON/TOML/Markdown/JS）且无跨行上下文（注释块、多行字符串会错）。
  2. **引入 tree-sitter 或 syntect**：能力完整，但增加依赖与二进制体积，且需要增量解析缓存（按 `(tab id, version)` 缓存 token，参考现有 `markdown::PreviewCache` 的做法）。
- **决策（2026-11-28）**：采用方向 1，零新依赖。首批覆盖 Rust / JSON / TOML / Markdown / SQL；已有的 Python / Shell / C 家族按扩展名自动生效。观察效果后再决定是否换 tree-sitter。
- **验收**：打开 `.rs` / `.json` / `.md` 文件，关键字、字符串、注释着色；查找高亮与选区在着色之上仍可见；5000 行文件滚动不掉帧。
- **状态**：已完成（2026-11-28）。实现：
  1. `syntax.rs` 增加 `Lang::Sql` / `Lang::Markdown`：SQL 大小写不敏感地匹配关键字/类型（`SELECT`/`select`），`--` 注释、单引号字符串；类型表单独存放（`text`/`date` 等不污染其它语言）；Markdown 按行识别标题（`#`…`######` → Keyword）、代码围栏（Comment）、引用标记（Comment）与行内代码（String）；TOML 的 `[table]` / `[[array]]` 行整行按 Type 着色。
  2. 编辑器 `editor_line_element` 按 `Lang::from_path(file.path)` 逐行扫描可见切片，token 只产出前景色；`merge_editor_highlights` 把 token 与查找命中、选区的背景 run 在每个边界处切开，合成 `StyledText` 要求的有序不重叠区间（查找命中的背景、当前命中的文字色优先）。
  3. 没有缓存：扫描只发生在 `uniform_list` 已构建的可见行上，单行 O(n)，5000 行缓冲的滚动成本与原绘制相同；无跨行状态（块注释、多行字符串不延续），这是不引入 parser 的取舍。
  - 单测：`syntax::tests` 新增 SQL（大小写、类型、`--`、单引号、表名后空格 `(` 不算函数）、TOML 表头、Markdown 标题/围栏/引用/行内代码；`syntax_colours_are_split_around_background_runs`（token 被背景 run 切分、只给一份输入时原样返回、相邻同样式合并）。
  - 真实窗口（150% DPI，`target/verify-b4/`）：`syntax.rs` 中 `pub`/`use`/`fn`/`let` 为关键字色、`Range`/`SyntaxToken` 为类型色、`//!`/`///` 为注释色（`editor-crop.png`）；`README.md` 的标题与行内代码着色（`readme2.png`）。
  - 未做：跨行块注释/多行字符串、语义级着色（tree-sitter）；大文件 5000 行滚动未单独压测（扫描只针对可见行，成本与原有 shaping 同量级）。

### ED-5 偶发「无法删除」

- **现状（已定位的强嫌疑）**：`editor_key`（`editor/mod.rs:1097`）第一段就是
  ```rust
  if self.editor_ime_marked.is_some() { return; }
  ```
  即只要存在 IME 组合标记，**Backspace / Delete / Enter / 方向键全部被丢弃**。`editor_ime_marked` 只在 `unmark_text`、`replace_text_in_range`、`replace_and_mark_text_in_range` 三处被清空（`app.rs:3838-3896`），**切换文件、关闭 tab、外部重载（`apply_reloaded_from_disk`）都不会清**，一次残留标记即可让删除键长期失效。这正是 CLAUDE.md「IME 组合不得作为按键闸门」记录的那类回归（2026-11-25 终端修复的同一模式）。
- **改动**：
  1. 删除 `editor_key` 顶部的标记闸门。IME 持有的键本来就到不了应用（参见 CLAUDE.md IME 一节），留在该处的只有「`prefer_character_input` 的字符输入」需要跳过。
  2. 标记的生命周期跟随「活动文件」：切换/关闭/重载时清空 `editor_ime_marked`；与 `platform::ime_composition_generation` 对齐，避免 `WM_IME_ENDCOMPOSITION` 迟到时状态滞留。
  3. 补测试：模拟「标记存在 → 按 Backspace」必须删除；「标记存在 → 切换 tab → 按 Backspace」必须删除。
- **验收**：中文输入法组合中/组合取消后，Backspace、Delete、Enter、方向键均正常；跨 tab 切换后同样正常；连续输入 100 次组合无失效。
- **状态**：已完成（2026-11-28）。实际实现比原方案更进一步：
  1. 删除 `editor_key` 顶部的标记闸门；只保留「`prefer_character_input` 的字符输入跳过」（该键的文字经 WM_CHAR 到达，在这里处理会重复应用一次）。
  2. 标记改为 `EditorImeMark { tab, version, range }`（`app.rs`）：每次读取都要求 `tab`/`version` 与当前活动文件一致，否则丢弃。切换 tab、关闭 tab、外部重载、或两次组合更新之间发生任何编辑，标记都会自动失效——既清掉了闸门，也堵住了「把旧 buffer 的字节区间套用到新 buffer」这类更严重的隐患。`replace_and_mark_text_in_range` 只在替换成功后按新版本记录标记。
  3. 键处理逻辑抽成纯函数 `apply_editor_text_key`（`editor/mod.rs`），让「组合取消后 Backspace/Delete/Enter/方向键仍生效」可测试：`editing_keys_never_depend_on_an_ime_mark`、`an_ime_mark_from_another_buffer_state_is_ignored`。
  - 真实窗口：组合输入本身无法脚本化（需要真实 IME 与候选窗），因此以单测 + 代码审查为依据；同时在真实窗口验证了点击定位后的普通输入与 Backspace（截图见「批次 2 实施记录」）。

### ED-6 鼠标点击定位不准

- **现状**：点击换算 `editor_line_column(local_x, local_y, editor_char_width, line_height, padding, gutter)`（`editor/mod.rs:965`、`1052`）。
  - 行内有 2px 光标位移（ED-2），换算未计入 → 光标在行中间时，后面每一列偏移 2px；
  - `editor_char_width` 是「参考字符宽度」（`refresh_editor_metrics`，`editor/mod.rs:1524`），若代码字体被设为比例字体或字体回退产生非等宽字形，列宽就不再均匀；
  - `EDITOR_PADDING` / `EDITOR_GUTTER` 走 `ui_px()` 往返取整，在小字号下有亚像素误差。
- **改动**：ED-2 完成后按 `column × char_width` 与行内覆盖层共用同一套坐标；对比例字体要么在度量时取实际最大字宽，要么在设置中标注「建议等宽」并接受误差（当前设置页已有提示文案）。必要时对中文（双宽）字符按 2 列计算。
- **验收**：单击行首、行尾、行中、中英文混合处，光标都落在点击处 ±0 字符内；100% / 125% / 150% DPI 下一致；行滚动到一半时仍准确。
- **状态**：已完成（2026-11-28）。共用坐标：
  - `editor_char_cells` / `editor_cell_width`（`app.rs`）：按单元格累计宽度，东亚宽字符（CJK、全角、emoji 等）记 2 格。
  - `editor_column_at_x`：从行文字与单元格宽度反解最近的字符边界，行尾之后取行末；`editor_line_at_y` 负责行号。
  - 绘制端用 `editor_cell_width(前缀) × editor_char_width` 定位光标覆盖层；命中端 `editor_point_to_line_column` 用同一组函数，二者不会漂移。
  - 比例字体仍是近似：字宽取代码字体 “M” 的推进宽度，设置页已有「建议等宽字体」提示；`editor_char_width` 也在窗口 rem 变化时重新测量，DPI 与界面字号都走逻辑像素，不存在按缩放因子再除一次的问题。
  - 真实窗口（150% DPI）：点击中英混排行（`中文测试 mixed 中文 text`）的 `text` 前，光标落在同一位置（单元格累计 20，旧算法按字符序号算成第 20 个字符、越过行尾）；点击空行落在行首；`≤0` 的坏参数一律钳到行首。

---

## 二、Git 管理

### SC-1 已删除文件用删除线

- **现状**：FILES/SCM 行由 `app/scm.rs` 构建，行内容走 `kit::row`；`D` 标记来自 Git 状态徽标，文件名为普通文本。
- **改动**：`git_file_row` 中 `file.label == "D"` 时给文件名文本加 `line_through()`（gpui-fast `Styled::line_through()`）。删除线是文本样式而非交互态，加在行内容的子文本上，不破坏 `interaction_styling_lives_in_kit`。重命名仍显示新路径、原名在 tooltip 中（未新增「旧名 → 新名」行，维持现状）。
- **验收**：已删除文件在 GIT 面板显示删除线，`D` 徽标保留；浅色/深色主题下均可读。
- **状态**：已完成（2026-11-27）。真实窗口验证：临时 `git add` 一个文件后从工作区删除（`AD` 状态），GIT 面板「已暂存的更改」中文件名显示删除线、`D` 徽标保留（`target/verify/12-git*.png`）；探针已 `git rm --cached` 清理，索引恢复干净。

### SC-2 去掉 Hunk 弹窗，改为 diff 内联暂存

- **现状**：点击文件行右侧的 Hunk 按钮会打开弹窗（`open_hunks`，`app/scm.rs:2468`，模型 `HunkView`），弹窗中逐个 hunk 应用。diff 视图（`app/editor/diff.rs`）已有 `DiffListRow::{Line, GapToggle, Context}` 模型与 `rows_revision` 缓存。
- **改动**：
  1. 删除 Hunk 弹窗入口与 `HunkView` 弹窗渲染（保留 `apply_hunk` 背后的 pure 命令构造，便于测试）。
  2. ~~在 `DiffListRow` 中新增 hunk 边界行，在 diff 视图的每个变更块之间渲染一行「＋ 暂存此块」。~~ 最终实现（用户要求，2026-11-28）：不新增行，在中间分割线的还原箭头下方放一个紧凑 `+`/`−`，见状态。
  3. 该行计入 `rows_revision` 依赖的模型，滚动/命中测试按统一行高处理。
- **验收**：本地与 SSH 工作区都能在 diff 中逐块暂存；暂存后 diff 行刷新、SCM 段同步变化；冲突文件不显示该行；Hunk 弹窗入口完全移除。
- **状态**：已完成（2026-11-28，本地真实窗口验证；SSH 与冲突场景待复核）。改动：
  1. 入口：diff 中间分割线（24px 栏）内、还原箭头 `→` 的正下方一个紧凑的 `+`（已暂存 diff 为 `−`），无文字说明；`diff_lane_action` 统一生成两个按钮，同一行内上下堆叠（各占半行高），只有其中一个时占满整行。不新增列表行，`DiffListRow`/`diff_list_rows` 与行缓存保持不变。
  2. 显示条件：`diff_shows_hunk_actions` = 非比较视图、有 hunk、当前文件未被 `git status` 标记为冲突；按钮只出现在每个 hunk 的 `first_change_row`（与还原箭头同一行）。
  3. 应用：`diff_apply_hunk` 用 `FileDiff::patch_for_hunk` 取补丁，本地 `GitRepo::apply_index_hunk_patch`（新增，`--cached` + 可选 `--reverse`），SSH 走 `cob_gitcmd::apply(...).shell(shq)` + `exec_with_stdin`；成功后 `refresh_git` + `load_diff` 重载同一 diff。
  4. 文件夹行（2026-11-28 补）：GIT 树的分区文件夹与文件行一样带 `+`（暂存目录下全部变更）/ `−`（已暂存分区取消暂存），走 `git_paths_under_directory` + `git_stage_many`/`git_unstage_many`；`↺`（丢弃整个目录的改动）与文件行一致：更改分区为 `+`/`↺`，已暂存分区为 `−`/`↺`（Merge 分区只有 `+`）。确认框显示目录前缀与「丢弃这些修改？」，已暂存目录的丢弃会先取消暂存再恢复到 HEAD。
  5. 删除：SCM 行 ▤ 按钮、`GitRowIds.hunks`、`open_hunks`/`apply_hunk`、`HunkView`/`HunkPreview`/`HUNK_PREVIEW_LINES`、`hunk_modal`、`hunk_scroll`/`hunks`/`hunk_selection`、`KeyboardOwner::Hunks`（含 scrim/优先级/计数 24→23 测试）、`keys.rs` 的 hunk 分支与相关 import。
  - 单测：`cargo test -p cobdeck --bins` 341 通过；`cargo test -p cob-git` 66 通过（新增 `a_file_diff_hunk_round_trips_through_the_index`：`patch_for_hunk` 正向暂存、反向取消）；`cargo fmt --check` 干净；`check-layers` OK。
  - 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例 + `target/verify-sc2/repo` 临时仓库）：未暂存 diff 的中间栏显示 `→` 下方 `+`（`09-lane-diff-crop.png`），点击后 `git status` 从 ` M` 变 `M `、diff tab 关闭、SCM 变为「已暂存的更改」；已暂存 diff 中间栏显示 `−`（`11-lane-staged-diff-crop.png`），点击后恢复 ` M`；SCM 行悬停只剩 `+`/`↺`，▤ 已移除；文件夹行 `+` 把 `sub/` 下两个文件一起暂存（`12-folder-plus.png`、`14-folder-expanded-crop.png`），已暂存分区的文件夹 `−` 把它们一起取消暂存（`15-folder-staged.png`）；未暂存分区的文件夹 `↺` 弹出「丢弃这些修改？/ sub/」，确认后两个文件都恢复到 HEAD、工作树干净（`18-folder-discard.png`、`21-discard-dialog.png`、`22-after-discard.png`）。
  - 未验证：SSH 工作区（无可用测试主机）；合并冲突文件不显示按钮（需构造冲突仓库，代码路径与 `diff_revert_hunk` 共用 `diff_path_conflicted` 守卫）。
---

## 三、冗余提示

### TX-1 新建 tab 提示小字

- **现状**：新建 tab 的内联命名输入框带有说明文字与「标签名称」占位。
- **改动**：删除说明段落与「标签名称」字段标签，只保留标题、输入框与「取消 / 创建」；Enter 创建、Esc 取消行为不变。
- **验收**：新建 tab 后只出现一个可输入的光标框，无小字；中英文界面均无残留字符串。
- **状态**：已完成（2026-11-27）。真实窗口点击标签栏 `+` 打开对话框确认：只剩「新建标签」标题、输入框与按钮（`target/verify/08-newtab.png`）。

### TX-2 删除文件确认弹窗

- **现状**：确认弹窗正文为「确定删除选中的 xx 吗」式问句，标题已说明动作。
- **改动（原方案）**：删除问句正文，保留标题、不可撤销/回收站提示与「删除 / 取消」按钮。
- **状态**：**不实施（2026-11-28，用户决定保留问句正文）**。原改动已回滚，`file_dialog_modal` 维持单文件/多文件问句。

---

## 四、毛玻璃与窗口材质

### GL-1 Win10 虚拟机中 FILES 悬浮态卡顿

- **现状**：毛玻璃 + 背景模糊开启时，FILES 行的悬浮态在 Win10 VM（WARP 软件渲染）中明显卡顿。悬浮/选中填充来自 `kit::fill`，毛玻璃开启时 `theme.glass()` 为 `Some`，同一状态被绘制成半透明 wash，即**每帧整窗合成**（参见 CLAUDE.md「毛玻璃」一节与 `docs/PERF-NO-GPU-2026-11-12.md`）。
- **可能方向**：悬浮态在软件渲染下改用不透明/预乘色而非半透明 wash；或对 hover 态限制重绘区域（状态标记类组件已有 `StatusMotion` 单实体重绘的先例）。
- **前置**：需要先在 Win10 VM 上复现并采集 `COBDECK_FORCE_SOFTWARE=1 COBDECK_FRAME_BUDGET=1` 的帧预算数据，确认卡顿来自合成还是行重建。
- **验收**：目标环境中 FILES 行悬停 P95 帧耗时 ≤ 8ms；关闭模糊时无变化。
- **实测（2026-11-28，master/0.1.16，即本 Win10 VM，150% DPI，WARP + `COBDECK_FORCE_SOFTWARE=1`，毛玻璃窗口开）：**
  - 同一窗口连续 15 s 在 FILES 行间移动指针（`SetCursorPos` 与 `mouse_event` 两种方式都试过，含 500 ms 慢速逐行跨越）：进程 CPU 增量 **0 ms**，`COBDECK_FRAME_TRACE` 只增加 1 帧。也就是说，在当前构建里悬停变化本身几乎不触发重绘，不存在「每次悬停一次整窗 WARP 光栅」的复现路径；悬浮高亮只在下一次其它原因的重绘（聚焦/截图/输出）时按当时的指针位置补画。
  - 真正发生重绘时：`frame trace` 的元素构建 37–61 µs（远低于 8 ms），UI 线程单帧 CPU 0–15.6 ms；穷尽的重绘成本仍是整窗 WARP 合成（历史实测紧凑窗 ~84 ms、2400×1370 ~208 ms，见 `docs/PERF-NO-GPU-2026-11-12.md`），应用层无法按行消掉。
  - 结论：GL-1 描述的现象在 master 上**无法复现**；它可能来自 0.1.15 打包版（早于 gpui-fast 换核/部分输入重绘修复）。没有足够证据支撑「软件渲染下把 hover 改成不透明填充」这类改变观感的改动，故本轮不改代码。
- **状态**：已测量，待用户用 0.1.16+ 构建复测；若新构建仍卡，需要用户侧提供「连续鼠标移动 + 毛玻璃开/关」的录屏或按 `docs/PERF-VERIFY.md` 采集 `frame budget`/`frame trace`，再决定是否做不透明 hover 或限制重绘区域。

### GL-2 非毛玻璃下终端选中态不可见

- **现状**：终端单元格颜色在 `cob-term` 内解析，选中背景使用主题 `selection_bg`（`cob-theme/src/lib.rs:107`），是 `mix(panel, accent, 0.30)`。毛玻璃关闭后窗口背景为透明/纯色，选中色与背景对比不足，用户以为无法选中。
- **改动**：在非毛玻璃（`theme.glass() == None` 或 `window_blur` 关闭）时提高选中对比：要么 `selection_bg` 随材质切换（主题快照层面），要么终端渲染对选中区做不透明度补偿。注意 CLAUDE.md 要求：终端单元格颜色由 `cob-term` 解析，`TerminalView::apply_style` / `Command::SetPalette` 是唯一入口，不能在 UI 里重绘。
- **验收**：关闭毛玻璃（含关闭模糊）后，终端拖选内容清晰可辨；浅色与深色主题各验证一次；毛玻璃开启时不回退。
- **纠偏（2026-11-28）**：终端选中色此前**没有**使用主题：`palette_bg`（`ui/terminal.rs`）写死 `0x364F6B`，且拆成三个两位十六进制数绕过了 `no_colour_literals_outside_theme` 的扫描。`theme.selection_bg` 只被编辑器和 diff 使用。
- **状态**：已完成（2026-11-28），真实窗口验证通过。改动：
  1. `cob-theme::UiPalette::selection_fill(frosted)`：毛玻璃表面用主题值；不透明表面把 `selection_bg` 往 `accent` 再混 35%，作为「无半透明层托底」时的对比补偿。终端与编辑器共用同一个派生函数。
  2. 终端：`TerminalStyle` 新增 `selection_bg`，由 `terminal_style()` 按 `pane_surface().is_some() && window_blur` 计算；`TerminalElement` 用它替换硬编码色，`StyleChange` 增加 paint-only 的 `selection` 标记。`window_blur` 开关现在会调用 `apply_terminal_style`，否则切换模糊后颜色不刷新。
  3. 编辑器/diff：`ThemeSnapshot` 增加按窗口记录的 `selection_opaque`（无毛玻璃编辑面，或关闭模糊时为真），`theme.selection()` 返回对应的填充色；`selection_highlight`、删除行尾标记与 diff 的新行标记全部改走它。
  4. 仍然遵守架构约束：选中高亮是 UI overlay，不是单元格颜色；`Command::SetPalette` 未被新增用途，`cob-term` 不感知 selection。
  5. 顺带修了一个启动时序缺陷：第一次 `apply_terminal_style` 早于平台背景材质生效，`backdrop_active` 尚为 false，导致 `pane_surface()` 与选中色一直按「不透明」计算且不再重推。`sync_window_material` 现在返回材质结果是否变化，`render` 用 `cx.defer` 在帧末重推一次终端样式（不在 render 中直接更新子视图）。
  - 单测：`cargo test -p cobdeck --bins` 341 通过；`cargo test -p cob-theme` 28 通过（新增 `a_solid_surface_strengthens_the_selection_towards_the_accent` 与 `selection_fill_stays_visible_on_the_terminal_background`）；`cargo fmt --all -- --check` 干净；clippy 维持 604 条既有基线。
  - 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例，150% DPI，`target/verify-gl2/`；`terminal_selection = keep-only` 以便截图保留选区）：
    - 深色（Dusk）不透明：选区 `#6B5C97`，窗格 `#0B0A11`（`07-material-off.png`）；
    - 深色毛玻璃：选区回落到主题值 `#433A5F`，窗格 `#17161F`（`06-frosted-fixed.png`），未回退；
    - 浅色（One Light）不透明：选区 `#97B3F1`，窗格 `#FAFAFA`，文字可读（`08-light-material-off.png`）；
    - 编辑器选区：浅色不透明下同为 `#97B3F1`（`11-editor-selection.png`）。

### GL-3 关闭毛玻璃时的小字提示

- **现状**：关闭毛玻璃后，窗口不透明度滑块下显示「请先开启毛玻璃窗口」。
- **改动**：删除该提示小字（滑块保持禁用或恢复可用按既有逻辑），不新增替代文案。平台不支持毛玻璃、或主题缺 `[material]` 段时的两条提示保留（它们表达的是用户无法从行内推断的原因）。
- **验收**：两种材质状态下，滑块下方均无小字；中英文界面一致。
- **状态**：已完成（2026-11-27）。真实窗口关闭「毛玻璃窗口」后截图确认：不透明度滑块禁用、下方无任何提示（`target/verify/05-frost-off.png`）。

---

## 五、Pane

### PN-1 Pane 标题后显示当前路径

- **需求**：Pane 标题后追加当前工作目录，设置项可开关，**默认关闭**。
- **现状**：标题栏由 `render_pane_header` 一类函数绘制；本地会话的实时目录从 `SessionHandle::current_dir()` 取（Windows PEB / Linux `/proc`，macOS 返回 `None`）；远程 pane 的 `PaneRuntime.cwd` 是创建时的目录，实时目录只有 `SshControl::probe_shell_cwd` 能探测（开销大，不能每帧调用）。
- **改动**：
  1. `AppSettings` 新增 `pane_show_cwd`（默认 `false`），写入 `settings.json`，并加入 Settings → 终端 的开关。
  2. 标题栏按可用性显示：本地 pane 用 `current_dir()`，在会话 tick/标题变化时刷新（不要每帧读取）；远程 pane 暂用 `PaneRuntime.cwd`（创建/分裂时已知），标注为「远程实时路径待定」。
  3. 路径过长时中间省略（保留盘符/根与末级目录），hover 显示完整路径。
- **决策点**：远程 pane 是否值得周期性 `probe_shell_cwd`（建议：只在 Split 时探测，标题栏显示该值；实时跟随留作后续）。
- **验收**：开关开启后本地 pane 标题显示路径并随 `cd` 更新；关闭后完全隐藏；远程 pane 不出现空白或闪烁；宿主切换、工作区切换后路径正确。
- **状态**：**不实施（2026-11-28，用户决定整个去掉）**。远程实时路径需要周期性 `probe_shell_cwd`，用户明确「如果麻烦就去掉」，并选择连同本地部分一起放弃。未改任何代码，未新增设置字段。

---

## 六、设置页

### ST-1 字体下拉框

- **现状**：`settings_menu_option`（`app/settings.rs:459`）在选中行末尾追加一个独立的 `✓` 子元素；标签 div 为 `flex_1` 但没有截断样式，长字体名会换行并溢出 30px 行高（截图：`docs/font-picker-2026-11-27.png`，「ANIME VISION - MB_EN REGULAR」换行后盖住相邻行）。
- **改动**：
  1. 删除 `✓` 子元素，选中态只用文字颜色（`accent`）与选中底色表达。
  2. 标签加 `whitespace_nowrap` + 截断省略，保证单行；hover 用 tooltip 显示完整字体名。
  3. 顺带核对截图中选中行的浅色文字/底色对比（选中色在浅色语境下可读性不足），必要时改用 `kit::fill::selected` 的标准前景色。
- **验收**：最长字体名单行显示并以省略号截断；选中项无 `√`；鼠标悬停可看到全名；中英文界面行高一致。
- **状态**：已完成（2026-11-27，2026-11-28 补漏）。改动在 `settings_menu_option`：去掉 `✓` 子元素；标签加 `overflow_hidden + whitespace_nowrap + text_ellipsis`；长标签（半角宽度 > 24）在整行上加 tooltip（`tooltip` 要求元素有 id，因此挂在 `kit::row` 返回的行元素上，而不是标签 div）。真实窗口截图：菜单内长名单行省略（`target/verify/03-font-menu.png`），悬停显示全名 `ANIME VISION - MB_EN REGULAR`（`target/verify/04-font-tooltip.png`）。
- **补漏**：主题下拉框使用独立的 `theme_option_row`（带色板与深/浅色标记），第一轮未覆盖，选中行仍显示 `✓`；已同步移除，选中态仍由 accent 文字色与选中底色表达。当前运行的调试实例（2026-11-27 21:50 的二进制）不含此补丁，需重新构建后生效。
- **统一基类（2026-11-28）**：新增 `kit::select_option` + `kit::SelectOption`（`apps/desktop/src/ui/kit/select.rs`）作为所有下拉选项行的唯一实现：高度、悬停/选中填充、单行截断、选中 accent 色、可选的 leading/trailing 附件与长标签 tooltip 都在基类里。`settings_menu_option`、`theme_option_row`、SSH OneKey 选项全部改为调用它，以后改下拉样式只需改一处。注意：未选项文字统一为 `theme.text`（字体菜单原为 `text_secondary`，略有提亮），选中行改用 `kit::fill::selected` 的 wash。

---

## 七、工作区

### WS-1 状态优先级

- **现状**：优先级在 `StatusTally::tone`（`app.rs:1446`）与 `tab_indicator`（`app/shell.rs:45`）两处：`红色（等待输入/阻塞/错误） > 黄色（工作中） > 绿色（已完成待查看） > 灰色`（注释见 `shell.rs:347`）。
- **需求**：已完成待查看应高于工作中，即 `红色 > 绿色 > 黄色 > 灰色`（红色仍最高）。
- **改动**：两处分支互换，并同步更新 `shell.rs` 的优先级注释、`app.rs` 中 `tab_indicator`/`StatusTally` 的单元测试（`app.rs:5930` 起）与相关文档描述。
- **已确认**：多个 pane 同时处于不同状态时，工作区汇总沿用同一顺序（`StatusTally` 计数后取最高档）；红色（等待输入/阻塞/错误）仍最高。
- **验收**：工作区里有一个「已完成待查看」、另一个「工作中」时，工作区状态点为绿色；两者都有时红色优先；所有单元测试更新并通过。
- **状态**：已完成（2026-11-27）。`StatusTally::tone`（`app.rs`）、`tab_indicator`（`app/shell.rs`）分支互换；绿色标记固定为 steady——只有黄色工作态允许闪烁，避免绿色点随兄弟 pane 的 Work 闪烁。注释与断言更新：`tab_indicator_ranks_attention_over_finished_over_working`、`workspace_status_aggregation_prefers_the_worst_status`（新增「finished + working → 仍为 Success」用例），`cargo test -p cobdeck` 338 通过。

---

## 八、FILES

### FS-1 应用内文件操作后自动刷新 FILES

- **澄清后的需求（2026-11-28）**：只需要 **CobDeck 自己的新建 / 删除 / 重命名 / 移动** 之后 FILES 树自动刷新；从文件管理器、`cp`、命令行构建等 **外部** 变动不要求即时刷新，手动刷新可以接受。
- **现状**：应用内操作本来就在服务回调完成后刷新树：
  - 删除：`commit_file_dialog` → `finish_delete`，对每个父目录调用 `refresh_tree_dir`（根目录则 `reload_tree`）；
  - 内联新建/新建文件夹/重命名：`apply_inline_file_result` → `refresh_tree_dir(parent)` 并选中新路径；
  - 粘贴/移动：`run_paste` 成功后刷新目标目录与来源目录（本地额外 `reload_tree`）；拖拽移动走 `handle_file_drop` → `paste_clipboard` → 同一条 `run_paste`；
  - 撤销：`apply_file_undo` → `refresh_local_inline_parent`；
  - 外部变动仍由 200ms 合并的本地 watcher 处理（远程无 watcher），这不是本需求的一部分。
- **2026-11-27 的改动已回退（2026-11-28）**：当时把 watcher 合并窗口改成 40ms 静默 + 200ms 上限 + 64 路径批量阈值，解决的是"外部变动多快出现"，与本次澄清的需求不是同一件事；用户确认外部变动可手动刷新后，回退到原来的固定 200ms 合并，避免无必要的节奏变化。
- **验收**：在 FILES 面板中新建文件/文件夹、删除、重命名、拖拽或粘贴移动后，树立即出现结果且新路径被选中；外部工具改动不要求即时出现。
- **SSH 场景复核（2026-11-28）**：远程与本地走同一套 `TreeState` 与刷新函数；`RemoteFs` 的克隆共享同一条 `SshControl`，`list` 是实时 `readdir`（无缓存），因此应用内的删除/新建/重命名/移动在 SSH 下同样会自动刷新。真正的 SSH 差异是**没有 watcher**：在 SSH 终端里执行 `rm`/`touch`/`cp`，或服务器上其他程序改文件，都属于外部变动，只能手动刷新——符合澄清后的需求。另有设计边界：刷新只重列树中已加载的目录，且结果在树 generation 变化（如切换工作区）时被丢弃。
- **拖拽移动（2026-11-28 补）**：FILES 的长按拖拽走 `handle_file_drop` → `paste_clipboard` → `run_paste`，与粘贴/移动共用同一条完成回调，因此同样会自动刷新目标目录与来源目录。修了两个 SSH 问题：
  1. **时序**：拖到折叠目录时 `handle_file_drop` 先异步 `toggle_dir` 展开，SFTP 下移动可能先完成，`refresh_tree_dir` 的 `loaded` 守卫会让刷新被跳过，屏幕停在移动前的列表。目标/来源目录刷新改为 `refresh_tree_dir_force`，不再依赖加载状态与两次异步请求的先后。
  2. **根目录来源**：远程分支的来源目录循环跳过了空路径 `""`（工作区根目录），而本地分支还有 `reload_tree` 兜底。结果是"从根目录拖文件进子目录"时根目录不刷新，同一个文件在源、目标两处同时显示。远程分支现在对空路径也刷新（`refresh_tree_dir_force("")` → `reload_tree`），只与目标目录相同的情况才去重。
  3. **刷新顺序**：补上根目录刷新后又出现"目标目录不刷新"。原因是 `reload_tree` 会递增 `tree.generation`，而 `apply_dir_refresh` 会丢弃 generation 已变化的结果——目标目录的刷新先发出，随后根目录的 `reload_tree` 把它作废。现在把目标与来源目录去重后统一处理：只要其中含根目录就先 `reload_tree` 一次，再逐个强制重列非空目录，保证所有目录刷新都基于新的 generation。
- **状态**：已完成（2026-11-28）。应用内路径（删除/新建/重命名/粘贴/拖拽）复核完成；watcher 计时改动已回退。

---

## 九、SSH

### SH-1 会话区显示 pane 标题而非 user@IP

- **现状**：SSH pane 创建时标题取 `self.unique_title(handle.label())`（`app/remote.rs:725`），SSH 会话的 `label()` 为 `user@host`；侧栏会话行直接显示 `pane.title`（`collect_sidebar_sessions`，`app.rs:2111`）。因此开启「显示终端」后，会话区每行都是 `user@IP`。
- **改动**：SSH pane 的默认标题改用 shell/tab 名（与本地一致，例如 `bash`、`PowerShell`；`is_generated_pane_title` 的判重逻辑复用），或侧栏回退顺序改为「Agent 标题 → pane 标题 → 标签标题」。宿主信息仍由窗口标题与宿主行表达，不丢失。
- **注意**：`unique_title` 负责跨 pane 去重编号（`bash #2`），改标题后去重逻辑需一起回归；SSH 的 `probe_agent` 依赖每 pane 独立会话，本次不改连接模型。
- **验收**：SSH 窗口开启「显示终端」后，会话区显示 shell/agent 标题；多个同名 shell 正确编号；本地窗口表现不变。
- **状态**：已实现（2026-11-28），待 SSH 环境验证。改动：
  1. 新增 `CobDeckApp::remote_shell_title()`（`app/remote.rs`）：取当前宿主连接时探测到的 `remote.shell`，为空时回退 `"ssh"`。
  2. `build_remote_pane` 的默认标题从 `handle.label()`（`user@host`）改为 `remote_shell_title()`，仍走 `unique_title` 去重（`bash`、`bash #2`）。
  3. `pane_header_label` 的 SSH 生成标题基串同步改为 shell 名，否则 `bash #2` 会被判成用户改名而让头部与侧栏分叉；用户在 pane 上的重命名仍优先。
  4. 侧栏 `collect_sidebar_sessions` 无需改动：无 agent 时直接显示 `pane.title`，现在就是 shell 名；持久化的 `StoredPane.title` 也随之改善。宿主信息仍由窗口标题（`CobDeck — user@host`）与宿主行表达。
  - 单测：`cargo test -p cobdeck --bins` 341 通过（`is_generated_pane_title` 的既有用例覆盖 ` #n` 判定）；`cargo fmt --check` 干净。
  - 真实窗口未验证：本机没有可用的 SSH 测试主机，`probe_remote_shell` 需要实际登录后才能拿到 shell 名。

---

## 十、终端内核（待讨论）

### VT-1 是否删除 alacritty 回退内核

- **2026-12-09 进展（步骤 1–4）**：正式支持矩阵收敛为 Windows GNU x64；`cob-term` / `cob-session` 已把 Ghostty 设为 Cargo 默认，裸 cargo 与脚本一致；缺库时 `build.rs` 直接失败，Windows GNU CI 锁定 vendored 库和核心回归；`COBDECK_TERM_BACKEND=alacritty` 仅保留给删除前的迁移验证。
- **迁移前现状**：Windows GNU x64 链接 vendored libghostty-vt 1.0.1（`vt-ghostty` 是默认 feature），性能和内存是当初换核的理由，日常开发跑的也是它。alacritty 原先是构建期静默兜底，现仅在显式 `COBDECK_TERM_BACKEND=alacritty` 时用于迁移验证：
  - `crates/cob-term/build.rs` 只对 `x86_64-pc-windows-gnu` 提供 vendored 库；MSVC、Linux、macOS 打开默认 feature 时链不上，打一条 warning 后回退 `alacritty_terminal`，构建不失败。开发者可用 `COBDECK_GHOSTTY_LIB_DIR` 指向自己（Zig）编出来的库改用 ghostty。
  - `scripts/build.ps1 -Alacritty` / `scripts/test.ps1 -Alacritty` 是 Windows 上的显式回退开关。
  - Settings → About 通过 `cob_term::GHOSTTY_BACKEND` 报告实际链接的内核（不能读 `cfg!(feature = "vt-ghostty")`）。
  - 代码量：alacritty 实现 `crates/cob-term/src/terminal.rs` 约 1370 行（含它自己的 reflow/flood 回归测试）；ghostty 侧 `crates/cob-term/src/ghostty/` 约 2790 行。
- **要讨论的**：是否把「只保留 ghostty」定为产品方向，删掉回退内核。
- **若确认删除，范围**：
  1. 删除 `crates/cob-term/src/terminal.rs`、`alacritty_terminal` 依赖与 vendored 副本；
  2. 删除 `build.rs` 的回退分支、`vt-ghostty` feature 的 cfg 管道，`GHOSTTY_BACKEND` 的 3 处引用（About、`cob-session` 的 ConPTY resize 测试分支、`cob-term/src/lib.rs` 常量）一并收敛；
  3. `scripts/*.ps1` 去掉 `-Alacritty`；CLAUDE.md、`docs/LIMITATIONS.md`、`docs/LIBGHOSTTY-VT*.md`、`docs/ARCHITECTURE.md` 同步；
  4. 双内核的对照回归测试（reflow/flood）只剩一套。
- **代价（关键决策点）**：删除后，没有 vendored 库的目标**构建直接失败**，而不是「能跑但慢」。Linux/macOS/MSVC 的开发者必须自备 libghostty-vt（提供一个 Zig 构建脚本或 CI 产物是前置条件）；如果还要求这些平台开箱即用，就需要先补上仓库内的构建/分发方案，VT-1 才能落地。
- **验收（若实施）**：`cargo test --workspace` 在 Windows GNU 全绿；`-Alacritty` 开关、`alacritty_terminal` 依赖与相关文档引用清零；README/BUILD 明确各平台如何取得 libghostty-vt。

---

## 十一、UI 组件复用（gpui-kit 评估，2026-11-28 追加）

背景：longbridge 的 GPUI Kit（`gpui-base` + `gpui-component`，60+ 组件）0.11 明确支持 `gpui-fast` 0.1.19，与仓库当前 pin 一致，因此「直接复用组件库」不再是引擎不兼容的问题，而是主题隔离、IME、性能契约与模型所有权的问题。完整对照、兼容性事实与验收见 [GPUI-KIT.md](GPUI-KIT.md)。

### KIT-1 Markdown 预览改用 gpui-kit TextView

- **现状**：`markdown.rs`（1,268 行）手写解析 + `PreviewCache` + 虚拟化列表；图片只渲染 alt 文本；链接靠 `link_offsets` 前缀和定位。
- **改动**：用 `gpui_base::text::TextView::markdown` 替换渲染层；主题从 `ThemeSnapshot` 映射，链接点击接回 `reveal_open_path`；`PreviewCache` 视其自带缓存决定去留。
- **验收**：现有 Markdown 单测语法逐项对照；链接与远程相对路径；512 KiB 上限与虚拟化滚动；两种主题（含毛玻璃）截图对比；帧成本不高于现状。
- **状态**：已完成（2026-11-29）。实现与验收见 [GPUI-KIT.md](GPUI-KIT.md) §四与本文「批次 9 实施记录」。要点：新增 `gpui-base 0.11.0`（`default-features = false, features = ["gpui-fast"]`），`markdown.rs` 缩为 472 行桥接层（尺寸上限、主题映射、按 `theme.revision` 缓存的围栏代码高亮、图片转 alt 文本），删除 `preview_list` 等三个字段；`TextView` 自带解析缓存与虚拟化。附带发现：`gpui-base` 会强制 `gpui-fast` 使用 `windows-manifest-provided-by-host`，清单改由被链接进来的 `gpui-pre` 提供（不能再自己嵌一份，否则资源重复）。

### KIT-2 语法着色升级（tree-sitter / gpui-kit highlighter，可选）

- **现状**：ED-4 已于 2026-11-28 用零依赖的按行扫描器落地（Rust / Python / Shell / C 家族 / JSON / TOML / SQL / Markdown），没有跨行状态与增量缓存。
- **改动**：只在扫描器上限成为问题时，借 `gpui_component::highlighter`（`LanguageRegistry` + 可选 tree-sitter 语言包）或 `syntect` 特性产出 token 范围，喂给现有 `HighlightStyle` 通道；保留行渲染、光标覆盖层与行索引缓存。
- **验收**：跨行注释与多行字符串正确；语言覆盖与 LSP 需求；大文件帧预算不退化。
- **状态**：待确认（P3）。触发条件与做法见 [GPUI-KIT.md](GPUI-KIT.md)。

### KIT-3 编辑器整体迁移 EditorState（立项评估）

- **收益**：tree-sitter 高亮、LSP 诊断/补全/hover、成熟的 undo 与大文件处理。
- **代价**：`OpenFile` 的 buffer / undo / cursor 所有权迁移，并双向同步保存、外部重载、diff 的 `working_text` 与光标持久化；适配层本身就是新的编辑器核心。
- **验收清单（立项前写清）**：远程保存 / etag 冲突 / 外部改动 / 热退备份 / 光标恢复 / diff 右侧回写 / 查找 / 滚动条 Git 标记 / IME / 快捷键所有权 / 编辑器抽屉与列宽 / 帧预算。
- **状态**：待确认。只有 KIT-1 落地或 KIT-2 的触发条件成立后再评估。

### KIT-4 明确不采用

- diff：gpui-kit 的 diff 是只读 patch 展示，没有可编辑右侧与 hunk 暂存。
- dock / layout：`cob-layout` 与 pane 拖拽是产品资产。
- FILES / SCM / SEARCH 行：revision 缓存、prepaint 命中与 `kit::fill` 玻璃规则。
- 文本框：IME 规则与 `ui/text_field.rs` 强绑定。
- 状态：不实施。

### KIT-5 1.0 UI 层全面改用 gpui-kit 组件（待办）

- **需求原文（2026-12-01，用户提出）**：「1.0版本重构，UI层面全面使用gpui-kit现有组件进行重构」。
- **范围**：1.0 版本把 UI 层的自建控件与逐模块手写的交互样式迁到 gpui-kit（`gpui-base` / `gpui-component`）现有组件；`ui/kit`、`ui/text_field.rs` 等自建层届时作为适配/桥接逐步收敛或退役。
- **与 KIT-4 的关系**：KIT-4 的「不实施」清单（diff / dock-layout / FILES·SCM·SEARCH 行 / 文本框 / 终端渲染）是 0.x 现状下的取舍，KIT-5 落地前需重新立项评估，不默认推翻；复核项与风险见 [GPUI-KIT.md](GPUI-KIT.md) §四 KIT-5。
- **前置条件**：主题双轨映射（`ThemeSnapshot` / `Tone` ↔ gpui-kit Theme）、毛玻璃 `kit::fill`、IME 与光标几何、revision 缓存 / prepaint / 虚拟化等性能契约、键盘所有权与 `rem_scope::dialog`、动效 `FrameBudget`；另有 Apache-2.0 NOTICE 与 gpui-fast 版本联动。
- **验收（立项后细化）**：功能与观感不回退；主题（含毛玻璃、浅色）一致；终端、编辑器、列表的帧预算不退化；`cargo test --workspace` 与 `check-layers` 全绿。
- **状态**：进行中。2026-12-02 已在 `feat/1.0-gpui-kit` 落地 P0（`apps/desktop-v1` 第一版真实工作区，见 [GPUI-KIT.md](GPUI-KIT.md) KIT-5-v1）；阶段、组件对照、待办与验收标准见 [1.0-REFACTOR.md](1.0-REFACTOR.md)。

## 十二、工作区分组与会话视图（2026-11-28 追加）

需求原文（`tmp/session_manage.txt`）：

1. 当前 workspace 区域需要支持分组（group）；右键空白处增加右键菜单「新建 group」；multi-hosts 模式下会区分 IP，可右键 IP 行显示右键菜单，补充「新建分组」选项；workspace 可拖动至对应分组中。
2. Group 行支持右键菜单：「解散分组」。
3. session 区域当前是按照工作区进行区分的；可右键空白处显示该主机下全部的 session。

### GRP-1 分组的模型、顺序与持久化

- **现状**：`WorkspaceSet`（`crates/cob-workspace/src/lib.rs:163`）只有扁平 `workspaces: Vec<Workspace>` + `active_workspace` + `next_id`；列表顺序就是 Vec 顺序（`move_workspace`，`:391`）；`save_merging`（`:571`）按 baseline 做跨窗口合并。每个主机一份 `state.json`（本地窗口一份，远程在 `remote/<user>@<host>-<port>/` 下），分组必须随主机存储，放进 `WorkspaceSet` 才能跟着主机切换与后台写入。
- **改动方向（需决策）**：
  - A：`Workspace.group: Option<String>` + `WorkspaceSet.groups: Vec<WorkspaceGroup { id, name, collapsed }>`；组在列表中的位置由首个成员决定。
  - B（推荐）：`WorkspaceSet.sidebar_order: Vec<SidebarNode>`，`SidebarNode = Workspace(id) | Group(id)`，组自己保存有序成员；UI 直接消费，拖拽与组间排序不需要从成员位置反推。
  - 两种都要 `#[serde(default)]` 兼容旧 `state.json`，`next_id` 与工作区共用；`save_merging` 要合并组的新增/删除/成员与顺序，不能整块覆盖另一个窗口的组；补并发合并单测。
- **验收**：旧 `state.json` 打开行为不变；分组、组内顺序、折叠状态重启后保持；两个窗口并发新建/移动组互不吞掉；不同远程主机之间分组互不可见。
- **决策（2026-11-28）**：采用 B。`WorkspaceSet` 新增 `groups: Vec<WorkspaceGroup { id, name, collapsed, members }>` 与 `sidebar_order: Vec<SidebarNode>`（`Workspace{id} | Group{id}`），组 id 为 `g<n>`，与工作区共用 `next_id`。组自身保存有序成员，UI 不再从行位置反推成员；`workspaces: Vec` 在每次编辑后按分组展开顺序重排（`sync_workspace_order`），既有按 `workspaces()` 取汇总/键盘顺序的代码无需感知分组。
- **状态**：已完成（2026-11-28）。实现：
  1. 迁移与不变量：`sidebar_order`/`groups` 均 `#[serde(default)]`，旧文件加载后由 `normalize_sidebar` 把所有工作区补成顶层节点（顺序不变）；每个工作区在树中只出现一次，组内重复/缺失 id 被丢弃，空组保留。`load` / `load_remote` 在裁剪工作区后重新归一化。
  2. 编辑 API：`create_group` / `rename_group` / `set_group_collapsed` / `dissolve_group` / `move_group`（组间排序，2026-11-28 补充）/ `move_workspace`（目标所在容器内插入，可跨组）/ `move_workspace_into_group`（追加）/ `move_workspace_to_top_level`（拖到空白，落在未分组块末尾，2026-11-28 起未分组工作区固定排在所有组之上）。移动是否真的改变了顺序由树的自签名比较，重复落点不写盘。
  3. 并发合并：`save_merging` 按 baseline 合并组的增删、重命名、折叠与成员；另一窗口在 baseline 之后加进同一组的成员会保留。`sidebar_order` 只在「双方共享部分」的签名变化时才重排，另一窗口新增的行保留在末尾。单测覆盖：分组/成员/折叠重启保持、解散位置、跨容器移动、旧文件、并发合并。
  - 每台主机各自一份 `state.json`，分组随主机存储；不同远程主机之间天然互不可见。
  4. 状态文件版本升到 2（2026-11-28）：`STATE_VERSION` 由 1 改为 2。旧版程序只认识版本 1，读到版本 2 会按既有规则把文件改名成 `state.json.broken-<时间戳>` 并重新开始，而不是“不认识 `groups` 就静默丢弃再回写”。版本 1 的文件仍可直接加载（无分组）。单测 `a_saved_file_declares_the_current_state_version` 同时覆盖“写出版本 2 + 组/顺序字段”和“版本 1 文件可读”。
  5. 空工作区列表不再吞分组（2026-11-28）：`load_or_default` 对“可读但没有工作区”的文件在原集合上补兜底工作区（保留 `groups`/`sidebar_order`），并以补之前的快照为 baseline 立即写回一次；否则兜底工作区会被窗口基线当作未变化、永远写不进文件，导致每次启动都丢分组。单测 `a_file_with_groups_but_no_workspaces_keeps_its_groups_and_saves_the_fallback`。

### GRP-2 新建分组入口

- **现状**：工作区列表空白处的右键菜单是 `ContextMenuTarget::WorkspaceArea`（`apps/desktop/src/app.rs:1262`），当前只有「新建工作区…」「新建窗口」「SSH 连接…」（`app/context_menu.rs`）；主机/IP 行右键是 `ContextMenuTarget::Host`，当前只有「新建工作区…」「断开连接」「关闭全部…」「移到新窗口…」。主机行只在 `host_summaries()` 多于一个时绘制。
- **改动**：
  - `WorkspaceArea` 增加「新建分组」：本地窗口建在顶层；多主机窗口建在当前活动主机下。
  - `Host` 菜单增加「新建分组」：建在该 IP 对应主机下。
  - 默认名「Group N」（英文，中英文界面一致，2026-11-28 用户要求），创建后立即进入重命名（复用 `begin_rename` / `RenameTarget`，新增 `GroupName`）；空组允许存在。
- **验收**：本地空白处可建组；多主机右键 IP 行可为该主机建组；另一个主机看不到该组；重命名/取消行为明确。
- **状态**：已完成（2026-11-28）。实现：`ContextMenuTarget::WorkspaceArea` 增加「新建分组」（本地或当前活动主机）；`ContextMenuTarget::Host` 增加「新建分组」（该 IP）。两条入口都走 `create_group_on_host(host, ..)`，默认名「Group N」（英文，不随界面语言变化），创建后立即打开重命名框（`RenameTarget::GroupName`，标题「分组名称」）；取消保留默认名，空组允许存在。写入按主机路由：活动主机走窗口的合并基线，后台主机直接写自己的 `state.json`。
  - 未验证：多主机窗口的主机行菜单（本机无 SSH 测试主机）；与空白处入口共用同一 `create_group_on_host`。
- **补充（2026-11-28，SSH 验证后用户要求）**：分组行右键菜单增加「新建工作区…」，从该入口创建的 workspace 直接成为该组成员。
  - `request_new_workspace_in_group(host, group, ..)`：本地窗口/活动已连接主机打开现有添加工作区对话框，并在 `pending_workspace_group` 记下 `(host, group)`；后台已连接主机先 `switch_host`；未连接主机把分组带进 `HostRequest::NewWorkspace { group }`，重连成功后再打开对话框并恢复标记。
  - 创建完成的三条路径（本地 `commit_workspace`、最近列表 `open_local_workspace`、远程 `adopt_remote_workspace`）在切换工作区前调用 `attach_new_workspace_to_group`，把新 workspace 移入组并写盘；取消对话框（Esc / 取消按钮 / 选择 SSH 最近项）清除标记，普通入口不会误用。

### GRP-3 工作区拖入分组

- **现状**：工作区行拖动走 `SidebarDragItem`（`app.rs:1744`）与 `SidebarDropTarget::Workspace`（`app.rs:1781`），落到 `move_workspace_on_host`（`app/hosts.rs:155`）/ `WorkspaceSet::move_workspace`；插入线由 `sidebar_insertion_line` 绘制。
- **改动**：
  - 新增 `SidebarDropTarget::Group { host, id, after_target }`（组间排序）与组内插入目标；拖到组行 = 追加到组，拖到组内工作区 = 组内排序，拖到空白 = 移回顶层。
  - 组行不可拖（除非后续需求）；跨主机拖拽拒绝，各主机的工作区列表本来就独立。
  - 继续使用 `SidebarDragItem`，不新增第二种工作区 payload；拖拽提示只在 `cx.has_active_drag()` 时绘制。
- **验收**：拖入/拖出/组内排序/跨组移动/重启保持；不能误触发会话或文件拖拽；插入线、键盘导航与折叠状态一致。
- **状态**：已完成（2026-11-28）。实现：
  1. `SidebarDropTarget::Group { host, id }`：拖到组行 = 追加到该组；拖到组内工作区行 = 在该容器内前后插入（`WorkspaceSet::move_workspace` 现在按目标所在容器落点，可跨组/进出组）；拖到列表空白 = 移到顶层末尾（滚动容器自身的 `on_drop`，组缩进条与行本身各自消费自己的落点，避免误判为空白）。
  2. 仍用唯一的工作区拖拽 payload `SidebarDragItem::Workspace`，不新增类型；跨主机拖拽在 UI 层被拒绝（各主机列表独立）。组行不可拖（按原方案）。
  3. 折叠组隐藏成员，`sidebar_rows()` 同步隐藏，键盘上下与插入提示和绘制顺序一致；折叠侧栏（rail）仍按扁平圆点显示，不引入分组标记（原待确认问题 13 的建议）。
  4. 组内缩进（2026-11-28 用户反馈修正）：`GROUP_MEMBER_INDENT` = 组行左内边距 8 + 展开三角 12 + 行间距 8 − 工作区行左内边距 10 = 18 px，使成员的状态灯与名称和组行**逐像素对齐**；这三个数字提成常量（`WORKSPACE_ROW_PADDING_LEFT`、`GROUP_ROW_PADDING_LEFT`、`GROUP_DISCLOSURE_WIDTH`、`ROW_GAP`），组行与工作区行共用，避免以后单边调整导致错位。
  - 计数列（2026-11-29 用户反馈）：工作区行的计数放在固定宽 18 px、居中的槽位里，组行此前没有槽位，数字比成员行右移约 6–9 物理像素，纵向看不成一列。现在两边共用 `CobDeckApp::count_slot`（18 px、`items_center` + `justify_center`），分组行与成员行的数字落在同一竖直列上。
  5. 组间排序（2026-11-28，SSH 验证后用户要求）：组行可拖动（`SidebarDragItem::Group`），拖到另一个组行的上/下半区按 `GroupOrder` 落点重排（`WorkspaceSet::move_group`）；拖到工作区/主机/会话行不产生落点，悬停这些行会清掉残留的插入线。跨主机仍拒绝。
  6. 未分组工作区统一在最上方（2026-11-28，用户要求）：`normalize_sidebar` 的固定顺序是「所有未分组 workspace → 所有组」，组内成员不参与顶层；拖出到空白（`move_workspace_to_top_level`）落在未分组块的末尾（第一个组之前），不是整表末尾。旧 `state.json` 里交错的行在加载时归一化。
- **真实窗口验证**：见「批次 7 实施记录」。

### GRP-4 分组行右键「解散分组」

- **现状**：分组行不存在；工作区行右键菜单有显示终端/标签/关闭（`app/context_menu.rs:213`）。
- **改动**：新增 `ContextMenuTarget::Group { host, id }`，菜单至少包含「解散分组」（可加「重命名分组」）；解散 = 成员按当前顺序回到顶层（保持组原来的位置），删除组本身，不删除任何工作区；是否需要二次确认待定（无数据损失，建议不弹）。
- **验收**：解散后工作区一个不少、顺序稳定；空组解散直接消失；另一个窗口的同一主机同步。
- **状态**：已完成（2026-11-28）。`ContextMenuTarget::Group { host, id }` 提供「重命名分组」「解散分组」；解散把成员按当前顺序放回组原来的位置并删除组，不删除任何工作区，因此不弹二次确认（决策同建议）。空组解散直接消失。

### SES-1 会话区右键空白显示该主机全部会话

- **现状**：`SESSIONS` 区（`app/shell.rs:1593`）只显示活动工作区的会话：`active_workspace_sessions()`（`app.rs:2736`）→ `collect_sidebar_sessions`；`SidebarSession` 已带 `workspace_id`。会话行有右键菜单（`ContextMenuTarget::Session`），空白处没有菜单。
- **改动**：新增 `ContextMenuTarget::SessionArea { host }`，菜单项在「显示全部会话」与「仅当前工作区」之间切换；全量模式汇总该主机所有工作区的活动 pane（活动工作区 + `spaces`），每行标出所属工作区；后台主机没有活动 pane，不参与。
- **验收**：多工作区时能看到全部会话并区分归属；状态灯、Agent 徽标、未读绿点与现在一致；切换模式不改变任何终端布局；关闭/激活其他工作区的会话行为明确。
- **决策（2026-11-28）**：运行时开关、不持久化（每次启动回到当前工作区）；「全部会话」= **全部 Agent 会话**（终端 pane 不在其中，由各工作区自己的「显示终端」控制）；平铺显示、每行尾部标注所属工作区；跨工作区行左键直接切换，不提供右键菜单。
- **状态**：已完成（2026-11-28）。实现：
  1. `CobDeckApp.sessions_show_all`（运行时字段，默认 false）。`sidebar_sessions(all)` 在活动工作区的行之后，按侧栏顺序追加 `spaces` 中每个暂存工作区的 **Agent 会话**（`collect_sidebar_sessions` 统一以 `show_terminals = false` 调用；普通终端 pane 即使该工作区开了「显示终端」也不进入全量视图）。后台主机没有活动 pane，不参与。
  2. 会话区空白处右键 → `ContextMenuTarget::SessionArea`，菜单项在「显示全部会话 / 仅显示当前工作区」之间切换；会话行自己的右键照旧（行内 `stop_propagation`），不影响原菜单。
  3. 全量模式下每行尾部显示所属工作区名（dim、64 px 截断），tooltip 增加工作区名；行点击先切工作区再激活 tab/pane，状态灯、Agent 徽标、未读绿点与列表一致。
  4. 行为边界（用户 2026-11-28 澄清）：全量视图 = 全部 Agent 会话，终端 pane 另由各工作区自己的「显示终端」控制，不在此视图；其他工作区的行**没有右键菜单**（行内消费右键事件，不落到会话区空白菜单），左键点击直接切换并激活；全量模式不参与会话拖拽排序（会话行不挂拖拽/落点）。折叠侧栏（rail）仍只显示当前工作区。
  5. 空状态：全量模式下列表为空且存在 pane 时保持安静（Agent 监控视图的既有规则）；没有任何 pane 时提示「该主机还没有会话。」。

## 待确认问题

1. ~~**WS-1**：红色是否仍最高？~~ 已确认：是，只把绿色提到黄色之上（2026-11-27）。
2. ~~**ED-2**：位移在用户侧观感为 1px，代码中是 2px 光标占位，与 DPI 缩放有关；修复以「文字不位移」为准即可。~~ 已按「文字不位移」完成（2026-11-28）：2px 逻辑宽度在 150% 下是 3 设备像素，看起来约 2px；现在光标不参与布局，文字不再位移。
3. **GL-1**：优化范围仅 Win10 虚拟机，还是所有软件渲染（WARP/`COBDECK_FORCE_SOFTWARE`）环境？——2026-11-28：先搁置；master 上尚未复现（见上），复现后按「所有软件渲染环境」统一处理，不做仅 Win10 的分支。
4. ~~**ED-4**：语法高亮首批语言？~~ 已确认（2026-11-28）：Rust / JSON / TOML / Markdown / SQL，另有既有的 Python / Shell / C 家族。
5. ~~**PN-1**：远程 pane 的路径是否必须实时跟随 `cd`？~~ 已决定整个需求不实施（2026-11-28）。
6. **VT-1**：是否删除 alacritty 回退内核、只保留 libghostty-vt？取决于跨平台构建策略（见上）。
7. **KIT-2**：是否接受继续引入 Apache-2.0 的 GPUI Kit（KIT-1 于 2026-11-29 落地即接受了 `gpui-base` 及其依赖与版本联动；`gpui-component` / tree-sitter 仍未引入）？触发条件仍是扫描器上限成为实际问题。
8. **KIT-3**：编辑器迁移是否按 [GPUI-KIT.md](GPUI-KIT.md) 的验收清单正式立项？
9. ~~**GRP-1**：分组存储选 A（成员字段）还是 B（显式 `sidebar_order` 节点）？~~ 已决定（2026-11-28）：B，见 GRP-1 决策。
10. ~~**GRP-2/GRP-4**：新组默认名与重命名时机；空组是否保留；「解散分组」是否需要二次确认。~~ 已决定（2026-11-28）：默认「分组 N」并立即进入重命名；空组保留；解散不弹确认（无数据损失）。
11. ~~**GRP-3**：是否允许跨主机拖动工作区？~~ 已决定（2026-11-28）：拒绝，各主机列表独立。
12. ~~**SES-1**：「全部会话」是运行时开关还是持久化设置；按工作区分组显示还是平铺；能否直接关闭/激活其他工作区的会话。~~ 已决定（2026-11-28）：运行时开关（不持久化）；平铺并标注工作区；其他工作区的行只做激活/跳转，不直接关闭。
13. ~~**折叠侧边栏**是否需要分组标记？~~ 已决定（2026-11-28）：保持现状的扁平圆点，不引入分组标记。
14. **KIT-5**：1.0 UI 全面改用 gpui-kit 的范围与迁移顺序；KIT-4 的不采用清单中哪些在 1.0 重新评估、哪些维持不采用？

## 批次 1 实施记录（2026-11-27）

代码改动（7 项，均不涉及新依赖；TX-2 已回滚，FS-1 的 watcher 改动已回退、只保留拖拽/移动后的 force 刷新）：

| 项 | 文件 | 要点 |
|----|------|------|
| TX-1 | `apps/desktop/src/app/modals.rs` | 新建标签对话框删除说明与字段标签 |
| GL-3 | `apps/desktop/src/app/settings.rs` | 不透明度滑块不再显示「请先开启毛玻璃窗口」，保留平台/主题两条提示 |
| ST-1 | `apps/desktop/src/app/settings.rs` | 菜单项去掉 `✓`；标签单行省略；长标签整行 tooltip；2026-11-28 补齐主题下拉框的 `✓` |
| SC-1 | `apps/desktop/src/app/scm.rs` | 删除状态文件名 `line_through()` |
| WS-1 | `apps/desktop/src/app.rs`、`apps/desktop/src/app/shell.rs` | 优先级改为 红 > 绿 > 黄 > 灰；绿色固定 steady；测试与注释同步 |
| ED-1 | `apps/desktop/src/app/editor/mod.rs` | `click_count >= 3` 选中整行（含换行） |
| FS-1 | `apps/desktop/src/app/files.rs` | 拖拽/粘贴移动完成后，目标与来源目录去重并强制重列；远程分支不跳过空路径来源；含根目录时先 `reload_tree` 再重列子目录（修复 SSH 的折叠目录时序、根目录不刷新、以及根目录 reload 作废目标刷新三个问题） |

验证：

- `cargo test -p cobdeck --bin cobdeck`：338 passed、0 failed、3 ignored；`cargo fmt --all -- --check` 干净；改动区域无新增 clippy 警告（仓库既有警告基线未动）。
- 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例，硬件渲染、150% DPI）截图：设置页字体菜单/悬停（`target/verify/03-font-menu.png`、`04-font-tooltip.png`）、关闭毛玻璃后的不透明度行（`05-frost-off.png`）、新建标签对话框（`08-newtab.png`）、GIT 删除线（`12-git-crop.png`）。
- 未做真实窗口验证：ED-1 三击（脚本无法在双击窗口期内完成三次调用）。
- 验证截图与隔离状态在 `target/verify/`、`target/verify-state/`，属构建产物，不进仓库。

## 批次 2 实施记录（2026-11-28）

代码改动（3 项，无新依赖）：

| 项 | 文件 | 要点 |
|----|------|------|
| ED-2 | `apps/desktop/src/app/editor/mod.rs` | 激活行整行一次 shaping，光标改为 `relative` 容器内的 `absolute` 覆盖层，不参与布局；删除只服务于旧拆分行绘制的 `find::clip` |
| ED-6 | `apps/desktop/src/app.rs`、`app/editor/mod.rs` | `editor_line_column` 换成分层的 `editor_line_at_y` / `editor_char_cells` / `editor_cell_width` / `editor_column_at_x`；宽字符按 2 格；鼠标按下与拖选共用 `editor_point_to_line_column`，与绘制端同一套坐标 |
| ED-5 | `apps/desktop/src/app.rs`、`app/editor/mod.rs` | 删除 `editor_key` 的 IME 标记闸门（只保留 `prefer_character_input` 跳过）；`editor_ime_marked` 改为带 `tab`/`version` 的 `EditorImeMark`，读取时校验；键处理抽成纯函数 `apply_editor_text_key` 以便测试 |

验证：

- `cargo test -p cobdeck --bins`：341 passed、0 failed、3 ignored（批次 1 为 338，新增 3 项：宽字符/最近边界、IME 标记失效、组合取消后的编辑键）。`cargo fmt --all -- --check` 干净；改动文件无新增 clippy 警告（仓库既有 604 条基线未动）。
- 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例，硬件渲染、150% DPI，`target/verify-b2/`）：
  - ED-2：同一行（`0123456789 ABCDEFGHIJ`）分别在光标位于行首附近与行中时截图，逐列比较文字区域：只有两处光标柱所在列不同（x=716、x=874），没有任何文字像素位移（`06-caret0.png` / `07-caret-mid.png`，比较脚本 `diffcols.ps1`）。
  - ED-6：点击中英混排行 `中文测试 mixed 中文 text` 的 `text` 前，光标落在可见位置（单元格累计 20 = 中+文+测+试 8 格 + `mixed` 5 格 + 两个空格 2 格 + 中+文 4 格 + 空格 1 格），旧算法会按第 20 个字符越过行尾（`10-cjk-click.png` / `10-zoom.png`）；点击空行落在行首（`09-emptyline.png`）。
  - ED-5：真实窗口点击定位后输入 `XY` 再按两次 Backspace，文字恢复原样（`12-typed.png`、`13-backspaced.png`，放大图 `12-zoom.png`、`13-zoom.png`）；组合输入本身需要真实 IME 与候选窗，未脚本化，依据是上表两个单测。
- `cargo test --workspace`：全绿，`check-layers` OK（`cob-session` 57、`cobdeck` 341）。顺带修复了 `cob-session` 的 `conpty_resize_updates_dimensions_and_keeps_the_prompt`（见下）。
- **附带修复（2026-11-28，`crates/cob-session/src/actor.rs`）**：该用例在 ghostty 分支断言「提示符起点必须进入回滚区」，但这只在本机 shell 屏幕上已有内容、缩列时确实发生滚屏时才成立；`pwsh -NoLogo` 的干净提示符缩到 12 列只是就地换行，`history_size == 0` 是正确结果（文字没有丢）。现在改为与 alacritty 分支同一语义：起点仍在首行即可；不在首行时才要求 `history_size > 0` 并能上滚找回。`cargo test -p cob-session --features vt-ghostty --lib`（连跑 3 次）与 `scripts/test.ps1 -Alacritty -Package cob-session` 均通过。
- 验证截图与隔离状态在 `target/verify-b2/`，属构建产物，不进仓库。

## 批次 4 实施记录（2026-11-28）

代码改动（2 项，无新依赖；GL-1 只做了实测，未改代码）：

| 项 | 文件 | 要点 |
|----|------|------|
| ED-3 | `apps/desktop/src/app/editor/mod.rs`、`app/editor/diff.rs` | `indent_guide_levels` 纯函数（2 空格一级、Tab 不计、上限 30）；编辑器每级 1px `absolute` 竖线，颜色 `theme.border_soft`，不参与布局/命中测试；Git diff 的独立行渲染器通过 `diff_indent_guides` 复用同一层级，放在两侧的横向滚动容器内 |
| ED-4 | `apps/desktop/src/syntax.rs`、`apps/desktop/src/app/editor/mod.rs` | 新增 `Lang::Sql`（大小写不敏感关键字/类型、`--` 注释、单引号字符串）与 `Lang::Markdown`（标题/围栏/引用/行内代码）、TOML 表头着色；编辑器逐行扫描可见行，`merge_editor_highlights` 合并 token 前景色与查找/选区背景，保证 `StyledText` 区间有序不重叠 |

验证：

- `cargo test -p cobdeck --bins`：**346 passed、0 failed、3 ignored**（批次 3 为 341，新增 5 项：SQL、TOML 表头、Markdown、缩进级别、高亮合并）；`cargo fmt --all -- --check` 干净；`cargo check -p cobdeck --all-targets` 无新增警告。
- 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例，150% DPI，WARP，`target/verify-b4/`）：
  - ED-4：`apps/desktop/src/syntax.rs` 打开后 `pub/use/fn/let` 为关键字色、`Range/SyntaxToken` 为类型色、`//!`/`///` 为注释色（`editor-syntax3.png`，放大 `editor-crop.png`）；`README.md` 标题与行内代码着色（`readme2.png`）。
  - ED-3：`enum Lang` 成员行（4 空格）显示两条对齐竖线，颜色随主题（`indent-crop.png`）；GIT 面板打开的 `syntax.rs` 并排 diff 中，两侧同样显示——16 空格缩进的字符串列表出现 8 条等距竖线，随横向滚动与文字一起移动（`diff-start.png`、放大 `diff-guides2.png`）。diff 是独立行渲染器，原先确实没有竖线，本轮 `diff_indent_guides` 已补齐。
  - GL-1：同一实例上连续 15 s 悬停 FILES 行，进程 CPU 0 ms、仅 1 帧；重绘时元素构建 37–61 µs、UI CPU 0–15.6 ms（详见上文 GL-1 实测）。
- 验证期间**未触碰用户正在运行的打包版主进程**：测量实例是把 debug 二进制复制成 `target/verify-b4/cobdeck-verify-b4.exe` 后用独立 `COBDECK_STATE_DIR` 启动，关闭前核对进程路径只结束该 PID。
- 验证截图与隔离状态在 `target/verify-b4/`，属构建产物，不进仓库。

## 批次 7 实施记录（2026-11-28）

代码改动（4 项，无新依赖）：

| 项 | 文件 | 要点 |
|----|------|------|
| GRP-1 | `crates/cob-workspace/src/lib.rs` | `WorkspaceGroup`、`SidebarNode`、`WorkspaceSet.sidebar_order/groups`；`normalize_sidebar`/`sync_workspace_order` 维护「每个工作区只出现一次」与扁平顺序；`create_group`/`rename_group`/`set_group_collapsed`/`dissolve_group`/`move_workspace_into_group`/`move_workspace_to_top_level`，`move_workspace` 改为按目标容器落点；`save_merging` 按 baseline 合并组与顺序，保留另一窗口新增的组和成员 |
| GRP-2 | `apps/desktop/src/app/context_menu.rs`、`app/workspaces.rs`、`app/modals.rs` | `WorkspaceArea`/`Host` 菜单增加「新建分组」；`create_group_on_host` 默认「分组 N」并打开 `RenameTarget::GroupName` 重命名框；活动主机与后台主机分别走合并/直写 |
| GRP-3 | `apps/desktop/src/app/shell.rs`、`app/hosts.rs`、`app.rs` | `SidebarDropTarget::Group`；组行/空白落点；`workspace_node_rows` 缩进绘制；`push_workspace_nodes` 同步键盘行；`workspace_nodes` 生成 `WorkspaceNode` 并聚合组状态（红 > 绿 > 黄 > 灰） |
| GRP-4 | `apps/desktop/src/app/context_menu.rs`、`app/shell.rs` | `ContextMenuTarget::Group` 菜单「重命名分组 / 解散分组」；组行 = 展开三角 + 状态点 + 名称 + 待处理数（无待处理时为成员数） |

验证：

- `cargo test -p cob-workspace`：25 通过（新增 5：分组顺序/折叠重启、解散位置、跨容器移动、旧 state 文件、并发合并保留另一窗口的组）。
- `cargo test -p cobdeck --bins`：**347 通过、0 failed、3 ignored**（批次 4 为 346，新增 `workspace_nodes_keep_group_order_and_aggregate_the_worst_tone`）。
- `cargo test --workspace`（`scripts/test.ps1`）全绿，`check-layers: OK`；`cargo fmt --all -- --check` 干净；clippy 601 条（原基线 604，改动文件无新增）。
- 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例，150% DPI，`target/verify-grp/`）：
  - 空白处右键「新建分组」→ 创建「分组 1」并弹出重命名框（`03-rename.png`），改名 Frontend 后落盘（`05-renamed.png`）；
  - 把 alpha 拖到 Frontend 行 → 进入组内并缩进，组计数变 1（`06-dragged.png`）；再拖到列表空白 → 回到顶层末尾、组计数归 0（`07-top-level.png`）；再次拖入（这次落点取行中心）成功；
  - 点击组行折叠：三角变 ▸、成员隐藏、`collapsed: true` 落盘（`09-collapsed.png`）；
  - 组行右键「解散分组」：组消失，三个工作区一个不少、alpha 回到组原来的位置（`11-dissolved.png`）；
  - 重启：手工写入含两个组（一个带成员、一个空组已折叠）的 `state.json`，窗口按保存的顺序绘制、成员在组内、空组保持折叠（`12-reloaded.png`）；组行右键「重命名分组」预填当前名（`13-rename-menu.png`）。
  - 测量实例以 `cobdeck-verify-grp.exe` + 独立状态目录启动，按精确 PID 关闭，未触碰正在运行的打包版主进程。
- 第二轮修正（2026-11-28，用户反馈）：
  - 默认组名改为英文 `Group N`（不再用「分组 N」），中英文界面一致（`target/verify-grp2/03-created.png`，中文界面下新建后 `state.json` 中为 `Group 1`）；
  - 组内缩进改为对齐：成员状态灯与组行状态灯、成员名与组名逐像素对齐（`target/verify-grp2/04-member.png`、放大 `04-crop.png`）。
- 第三轮（2026-11-28，用户反馈「重启后分组丢失」）：
  - 复现结论（部分正确）：工作区列表非空时持久化正常，调试版「建组 → 拖入 → 结束进程 → 重开」后组与成员都在（`target/verify-grp3/restart.png`）。
  - 当时看到的一部分原因是安装目录里的旧程序 `D:\NiceTools\CobDeck\cobdeck.exe`（2026-11-27 构建，不含分组），状态目录 `D:\NiceTools\CobDeck\.cobdeck` 与调试版的 `target\debug\.cobdeck` 不同。但第四轮证明还有真实缺陷。
  - 加固：`STATE_VERSION` 升到 2。混用旧版程序时，旧程序会把新状态文件备份为 `state.json.broken-*` 并重新开始，而不是静默删掉分组再回写；新增 `a_saved_file_declares_the_current_state_version` 单测。`cargo test -p cob-workspace` 26 通过。
- 第四轮（2026-11-28，用户反馈 `scripts\dev.ps1` 起的调试版仍丢分组）——找到了真实缺陷：
  - 现象：`target\debug\.cobdeck\state.json` 变成 `workspaces: []` + 分组，且每次启动分组都不显示、再建的分组下次又不见。
  - 根因 1：`WorkspaceSet::load_or_default` 在文件可读但**工作区列表为空**时整个换成全新的默认集合，文件里的 `groups`/`sidebar_order` 被丢弃——启动即丢分组。
  - 根因 2：它随后补的兜底工作区包含在窗口的 `workspaces_baseline` 里，`save_merging` 把它当作“未变化”，永远不写进 `workspaces: []` 的文件；下次启动又走一遍，循环丢分组。
  - 修复：`load_or_default` 对“可读但空”的文件改为在**原集合上追加**兜底工作区（保留分组），并用追加前的快照作 baseline 立即 `save_merging` 一次，让兜底工作区落盘。新增单测 `a_file_with_groups_but_no_workspaces_keeps_its_groups_and_saves_the_fallback`；`cargo test -p cob-workspace` 27 通过。
  - 真实窗口（`target\verify-grp4\`，直接复制用户那份损坏的 `state.json`）：启动后两个分组和兜底工作区同时显示（`01-start.png`），状态文件变成 `groups + w6`；把工作区拖入分组后重启，组与成员保持（`02-restart.png`）。
- 第五轮（2026-11-28，用户在 SSH 场景验证分组持久化正常后提出的三项优化）：
  1. **分组菜单「新建工作区…」**：`ContextMenuTarget::Group` 增加该项；`request_new_workspace_in_group` 打开添加工作区对话框并记录 `pending_workspace_group = (host, group)`。本地、最近列表、远程三条创建路径在切换工作区前调用 `attach_new_workspace_to_group` 把新 workspace 移入组；取消（Esc / 取消按钮 / SSH 最近项）清标记。未连接主机的分组通过 `HostRequest::NewWorkspace { group }` 跨重连保留意图。
  2. **组间拖动排序**：组行新增 `SidebarDragItem::Group` 与 `SidebarDropTarget::GroupOrder { host, id, after_target }`，落到另一组行的上/下半区调用 `WorkspaceSet::move_group`（`move_group_on_host` 按主机写盘），组行用与工作区行相同的 `sidebar_insertion_line` 画横线。拖到工作区/主机/会话行没有落点；只有**指针确实在这些行内**时才清除残留的组插入线（见下）。
  - 修正（2026-11-28，用户反馈“组交换时没有横线”）：GPUI 的 `on_drag_move` 监听器对**上一帧注册过的所有元素**都会触发，不只是指针下的元素。最初把“清除组插入线”写成无条件执行，任何工作区/主机/会话行都会在组行设置预览后立刻清掉它，横线永不显示。现在所有“清除别人的预览”都以 `event.bounds.contains(position)` 为前提（`over_target` 守卫），组行自己的清除只针对自己的 id。同一套 `sidebar_insertion_line` + `SidebarDropTarget` 机制被工作区/会话/组三处复用；tab 条是横向排列，所以用左右边缘的竖线，语义一致。
  3. **未分组工作区固定在最上方**：`normalize_sidebar` 的输出固定为「全部未分组 workspace → 全部组」，旧文件/交错顺序在加载时归一化；拖到空白的 `move_workspace_to_top_level` 落在未分组块末尾（第一个组之前）。组内成员不参与顶层排序。
  - 代码位置：`crates/cob-workspace/src/lib.rs`（顺序不变量、`move_group`、`move_workspace_to_top_level`）、`app/hosts.rs`（`request_new_workspace_in_group`、`HostRequest::NewWorkspace { group }`）、`app/workspaces.rs`（`move_group_on_host`、`attach_new_workspace_to_group`、`clear_pending_workspace_group`）、`app/shell.rs`（组行拖动/落点/插入线）、`app/context_menu.rs`（菜单项）。
  - 单测：新增 `ungrouped_workspaces_sort_above_every_group`、`groups_reorder_among_themselves_beneath_the_workspaces`、`moving_a_workspace_out_of_a_group_joins_the_ungrouped_block`；`cargo test -p cob-workspace` 30 通过，`cargo test --workspace` + `check-layers` 全绿，`cargo fmt --check` 干净，改动文件无新增 clippy 警告。
  - 真实窗口：本轮未再启动额外实例做交互复核（启动命令被用户中断），菜单/拖动/新建成员三处仅有代码与单测覆盖，待下次窗口验证时补截图。
- 未验证：多主机窗口的主机行「新建分组」、后台主机写入（本机无 SSH 测试主机）；与已测路径共用 `create_group_on_host`/`update_workspaces_on_host`。
- 验证截图与隔离状态在 `target/verify-grp/`，属构建产物，不进仓库。

## 批次 8 实施记录（2026-11-28，SES-1）

| 文件 | 要点 |
|------|------|
| `apps/desktop/src/app.rs` | `sessions_show_all` 运行时字段；`sidebar_sessions(all)` 汇总活动工作区 + `spaces` 的 **Agent 会话**（一律 `show_terminals = false`；其他工作区的行 `active = false`）；`ContextMenuTarget::Session` 增加 `workspace_id`，新增 `SessionArea` |
| `apps/desktop/src/app/shell.rs` | 会话区空白右键打开范围菜单；全量模式行尾显示工作区名、tooltip 附带工作区；该模式下不挂会话拖拽/落点；其他工作区的行消费右键且不弹菜单；空状态按模式区分 |
| `apps/desktop/src/app/context_menu.rs` | 范围切换菜单项；会话行菜单只在活动工作区存在（其他工作区的行返回空菜单，双重保险） |

验证：

- `cargo test --workspace`（`scripts/test.ps1`）全绿，`check-layers: OK`；`cargo fmt --check` 干净；改动文件无新增 clippy 警告。
- 真实窗口（隔离 `COBDECK_STATE_DIR` 的 debug 实例，150% DPI，`target/verify-ses1/`、`target/verify-ses2/`）：
  - 两个工作区、都开启「显示终端」并切换过一次（`one` 暂存、`two` 活动）：会话区空白右键显示「显示全部会话」（`03/05-menu*.png`）；开启后两个工作区的普通终端**都不出现**，列表保持安静（`target/verify-ses2/02-all-no-agents.png`），证明全量视图只收 Agent 会话；
  - 在每个工作区的 pane 里启动 `claude.exe`（复制自 `cmd.exe`，进程名触发 Agent 归属）：两行 `Claude Code` 并列，行尾分别为 `two` / `one`（`04-agent-rows2.png`）；
  - 右键其他工作区的行不弹任何菜单，也不落到空白菜单（`05-no-menu.png`）；左键点击该行直接切到对应工作区并激活 pane，列表仍保留两行、活动行在前（`06-click-switch.png`）；
  - 再次右键空白，菜单变为「仅显示当前工作区」，点击后回到单行；开启全量后结束进程重启，列表回到当前工作区单行，证明开关不持久化（`target/verify-ses1/10..12`）。
- 未验证：多主机窗口内的「该主机全部会话」（本机无 SSH 测试主机；实现只读当前活动主机的 `spaces`，后台主机不参与，符合设计）。
- 验证截图与隔离状态在 `target/verify-ses1/`，属构建产物，不进仓库。

## 批次 9 实施记录（2026-11-29，KIT-1）

| 文件 | 要点 |
|------|------|
| `Cargo.toml`、`apps/desktop/Cargo.toml`、`Cargo.lock` | 新增 `gpui-base = { version = "0.11", default-features = false, features = ["gpui-fast"] }`；锁文件只新增依赖（`gpui-base`、`markdown`、`html5ever`、`ropey`、`lsp-types`、`jiff` 等），没有升级既有包，`libc` 仍是 0.2.189 |
| `apps/desktop/src/main.rs` | 首个窗口前 `gpui_base::init(cx)` |
| `apps/desktop/src/markdown.rs` | 1,268 行 → 472 行：`TextView::markdown` 负责解析/布局/虚拟化/选择；保留 512 KiB 上限与 `Nothing to preview`；`preview_style` 映射 `ThemeSnapshot`，`install_base_theme` 同步组件库全局 Theme（滚动条）；`code_block_ranges` 把逐行扫描结果平移到整块偏移；`PreviewCache` 按 `(tab, version, len)` 缓存改写后的源码、按 `theme.revision` 缓存代码高亮 `Arc`；`images_to_alt_text` 在代码之外把图片换成 alt 文本 |
| `apps/desktop/src/app.rs` | 删除 `preview_list`/`preview_list_len`/`preview_list_key` 与 `ListState`/`ListAlignment` 导入；`markdown_cache` 保留 |
| `apps/desktop/src/app/editor/mod.rs` | `render_markdown_preview` 改为调用 `markdown::render_preview`；删除 `sync_preview_list` 与 `list`/`ListOffset` 导入；切换预览不再手动滚动列表 |

验证：

- `cargo test -p cobdeck --bins`：338 通过、0 failed、3 ignored（新增 8 个预览单测）；`cargo fmt --all -- --check` 干净；`cargo clippy -p cobdeck --bins` 600 条（基线 601，新文件无警告）。
- `cargo test --workspace` + `check-layers`：全绿。`cob-session::powershell_uses_readline_chords_and_a_writable_history` 在并行测试时偶发 `CreateProcessW ... error 1920`（WindowsApps 的 pwsh 别名启动失败），单独重跑通过，与本改动无关。
- 真实窗口：本会话的工具环境无法创建 GUI 进程（`Start-Process` 与 `cmd /c start` 连 `notepad.exe` 都会挂起且进程不存在），所以自动化截图未做；**用户于 2026-11-29 在真实窗口复核，Markdown 渲染正常**。构建产物已确认：可执行文件内仍有 `PerMonitorV2` 与 `Microsoft.Windows.Common-Controls` 清单（由链接进来的 `gpui-pre` 提供），`gpui-pre` 的 manifest 与链接行为见 [GPUI-KIT.md](GPUI-KIT.md) §二。

## 相关文档

- `docs/PERF-NO-GPU-2026-11-12.md`、`docs/PERF-VERIFY.md` — 软件渲染帧成本与人工验证清单（GL-1）。
- `docs/VSCODE-PARITY-TODO.md` — 编辑器/SCM 的既有差距清单（ED-3、ED-4、SC-2 与其条目有重叠，落地时同步勾销）。
- `docs/THEMING.md` — 颜色与 `Tone` 的模型（ED-3、GL-2、ST-1 依赖）。
- `docs/GPUI-KIT.md` — GPUI Kit（gpui-base / gpui-component）复用评估：兼容性事实、逐项结论、KIT-1–KIT-3 的验收与风险。
