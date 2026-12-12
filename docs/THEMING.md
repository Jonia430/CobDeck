# 主题系统设计与待办

更新于 2026-11-11（P11 主题统一：内置主题/用户主题概念取消，12 个示例 TOML 首次启动写入 `themes/`，`Theme` 枚举与 Rust `CATALOG` 删除；`[material]` 与 **毛玻璃终端** 开关见 P9/P10；Proof / Ink / Dusk 为纯数据示例主题；P6-3 滚动按产品决定不做，剩余仅人工验收）。目标：把**显示层**从**内核**里彻底剥离，让主题成为可外部编辑、可热加载的显示数据；让同类组件只有一份交互实现；改主题/改外观只改显示效果，不改终端/会话/行模型/文件/Git 的任何行为。

相关：[ARCHITECTURE.md](ARCHITECTURE.md)（会话数据流与 `SetPalette` 契约）、[CODE-REVIEW-2026-11-01.md](CODE-REVIEW-2026-11-01.md)（P0-17 主题调色板到不了终端单元格的修复记录）。

## 1. 目标与非目标

### 定位：内核轻，外观后置

当前实现是**轻量原生**路线：单进程、无 Node/WebView/Electron/Tauri 运行时，release 是一个约 41 MB 的单 exe（含内嵌字体与预编译 shader）。内核（VT、会话 actor、PTY/SSH、文件、Git）只负责功能，**外观不在任何正确性路径上**。

因此确立三条不可退让的约束：

1. **外观可后置**：不投入外观优化时，应用必须完整可用（默认主题即可）；
2. **外观可替换**：换主题、换皮肤、加动效只改显示层，不得要求改内核，也不得改变交互语义；
3. **外观可关闭**：关闭主题/动效（回退默认、减少动效）不影响任何会话、文件、Git 行为。

换句话说：**功能与外观是两个可独立演进的层**，本方案（P0–P4）先解决“换皮不改逻辑”，P5 解决“同类组件只有一份交互实现”，P6 才是“前端级观感”。

### 目标

1. **内核零主题依赖**：`cob-term-core` / `cob-session` / `cob-ssh` / `cob-git` 不认识 `Theme`，只认纯数据 `Palette`。这条现在成立，后续不得破坏。
2. **主题是数据不是代码**：新增一个主题 = 放一个 `themes/*.toml`，不改代码、不发版。
3. **显示层是 `(state, theme)` 的函数**：渲染只读快照，不读全局可变状态；同一个状态配不同主题，只应产生不同像素。
4. **主题只覆盖显示**：颜色、字体、安全子集内的度量、语法色。不参与布局语义、会话判定、Git 判定、键位。
5. **失败安全**：坏主题回退到第一个可用主题并给出可读错误；目录里一个主题都没有时，首次启动会补回示例文件，绝不黑屏、崩溃或静默回退。
6. **交互实现唯一**：同类组件（列表行、按钮、弹层、输入框）只有一份 hover/选中/焦点/键盘实现，feature 只传语义 props（见 §5.5、P5）。

### 非目标（本期不做）

- CSS / 脚本化皮肤、动画、阴影（GPUI 0.2.2 未暴露或代价过高）；
- 在线主题市场、主题订阅；
- 每个 pane 独立主题（进程级即可，P2 保留窗口级能力）；
- 主题改变终端解析、键位、布局算法；
- 直接导入 VS Code 的 `*-color-theme.json`（token 模型不同，记入后续可能）。

## 2. 现状审计（2026-11-06）

### 2.1 已经成立的部分

- **内核侧**：`FrameCell` 直接携带解析后的 `Rgb`（[frame.rs](../crates/cob-term-core/src/frame.rs:31)），颜色在 `Terminal::frame()` 里按当前 `Palette` 解析进 cell（[terminal.rs](../crates/cob-term-core/src/terminal.rs:302)）。UI 只画快照，不重涂单元格。
- **入口唯一**：主题切换走 `SessionHandle::set_palette` → `Command::SetPalette` → actor 重解析并重发帧（[actor.rs](../crates/cob-session/src/actor.rs:185)、[terminal.rs](../crates/cob-term-core/src/terminal.rs:124)）。只动颜色，不动字节/网格。
- **UI 单入口**：`apps/desktop/src` 内 801 处 `theme::*` 调用，`theme.rs` 之外 **0 处** `rgb(0x…)` 颜色字面量，所有颜色经 `rgba(hex)` 进 GPUI。
- **12 个示例主题文件**（`crates/cob-theme/themes/*.toml`，编译进二进制，首次启动写入 `<state>/themes/`）+ 对比度/终端可读性单测。2026-11-11 起不再有“内置主题/用户主题”之分：`Theme` 枚举和 Rust `CATALOG` 已删除，所有主题都按目录里的 `.toml` 加载，示例文件可以直接编辑或删除。

### 2.2 缺口（本方案要解决）

| # | 缺口 | 证据 | 影响 |
|---|---|---|---|
| G1 | 主题是封闭枚举，新增要改代码发版 | `enum Theme` [cob-config/lib.rs:26](../crates/cob-config/src/lib.rs:26)；未知 key 静默回退默认 [lib.rs:179](../crates/cob-config/src/lib.rs:179) | 无法让用户或设计者自己加主题 |
| G2 | 只有 18 个可调输入，其余 40+ 槽位由 `mix()` 写死推导 | `ThemeSpec::palette()` [theme.rs:49](../apps/desktop/src/theme.rs:49) | 无法精确指定 diff 底色、选中色、tab 色、overlay |
| G3 | 全局单例 `LazyLock<RwLock<ActiveTheme>>` | [theme.rs:474](../apps/desktop/src/theme.rs:474) | 每帧数百次加锁读；无法 hover 预览、快照测试、按窗口定主题 |
| G4 | 行模型把颜色烘进缓存 | `FileBadge.color` [app.rs:978](../apps/desktop/src/app.rs:978)、`git_label_color` [app.rs:2558](../apps/desktop/src/app.rs:2558)、`FileRowsKey.theme` [app.rs:1001](../apps/desktop/src/app.rs:1001) | 主题一变必须重建模型——**显示反向耦合进逻辑** |
| G5 | 主题只覆盖颜色 | `TerminalElement` 的字体/字号与 palette 分开传入 [terminal.rs](../apps/desktop/src/ui/terminal.rs:35) | 圆角、密度、终端内边距、光标、语法色无法主题化 |
| G6 | 同类组件交互重复实现 | 105 处 `.hover(`、139 处 `.cursor_pointer()`；FILES/GIT/SEARCH/SETTINGS/CONNECTIONS 各有一套行渲染 | 改一次外观/交互要改 N 处，容易不一致，长期变成屎山（§5.5、P5） |

## 3. 目标架构

```text
cob-term-core / cob-session / cob-ssh / cob-git          只认 Palette（纯数据）
        ▲  Command::SetPalette（唯一入口，保持不变）
        │
cob-theme（新增，纯 crate，无 gpui）
        ThemeDoc(TOML) ──parse/validate──► Theme ──resolve──► ThemeSnapshot
                                                          ├─ Palette       (UiPalette + terminal::Palette)
                                                          ├─ UiMetrics     (圆角/内边距/滚动条…)
                                                          ├─ SyntaxColors  (预留)
                                                          └─ TerminalStyle (palette + 字体 + 度量)
        ▲
apps/desktop   渲染层：只读 ThemeSnapshot，不写颜色字面量，不再有全局单例
```

依赖方向（新增约束）：

- `cob-theme` → `cob-term-core`（复用 `Rgb` / `Palette`）、`serde`、`toml`；**不依赖** `gpui`、`cob-config`、`cob-session`。
- `cob-config` → `cob-brand`（只为了共享的 `ThemeId` 类型）。
- `apps/desktop` → `cob-theme` + `cob-config`。
- `cob-term-core` / `cob-session` / `cob-ssh` / `cob-git` **不得**依赖 `cob-theme`。

数据流：`themes/*.toml` → `ThemeDoc`（解析 + 校验）→ `Theme`（已解析的颜色）→ `ThemeSnapshot`（派生完成、可直接绘制）→ 渲染层读快照 + 向各 pane 推 `palette`。

## 4. 主题模型

### 4.1 三层 token

| 层 | 字段（沿用现有 `UiPalette` 命名，迁移成本最低） | 是否可被主题直接写 | 缺省来源 |
|---|---|---|---|
| foundation | `bg` `panel` `panel_alt` `surface` `border` `text` `muted` | 是（必填 7 个） | 无，缺一即报错 |
| semantic | `accent` `danger` `warn` `info` `success` `selection_bg` `hover` | 是（可选） | 从 foundation `mix()` 派生 |
| component | `editor_bg` `input_bg` `hover_strong` `selected` `tab_active_bg` `tab_inactive_bg` `border_soft/strong` `separator` `text_secondary` `faint` `dim` `disabled` `accent_*` `danger_*` `warn_bg` `success_text` `diff_*` `overlay` | 是（可选，优先级最高） | 从 foundation + semantic 派生 |

规则：

- 组件只能引用**本身所在层的 token**；feature 专属颜色（如 diff）必须落成 component token，不得在组件里现算。
- 派生顺序：显式值 > semantic 派生 > foundation 派生。任一 component 值都可单独覆盖，覆盖后不再参与派生。
- 现有 `mix()` 的 light/dark 经验值原样保留（[theme.rs:57-127](../apps/desktop/src/theme.rs:57)），确保示例主题视觉不回退。

### 4.2 主题文件格式（TOML，`schema = 1`）

```toml
schema = 1

[meta]
name = "Aurora"
scheme = "dark"                # dark | light
author = "you"
extends = "cobdeck"            # 可选：以同目录的另一个主题文件为基底，再覆盖下面的字段
font_family = "CaskaydiaMono Nerd Font Mono"   # 可选；未注册则告警并回退

[foundation]
bg = "#0b0e14"
panel = "#11151c"
panel_alt = "#0e1218"
surface = "#161c25"
border = "#1f2733"
text = "#d7dde7"
muted = "#8a94a6"

[semantic]
accent = "#7ad7ff"
danger = "#ff6b81"
warn = "#f2c14e"
info = "#7aa2f7"
# success 省略时取 ANSI green

[components]
# 只写想改的，其余自动派生
selection_bg = "#1d3a52"
diff_added_bg = "#12261a"
diff_removed_bg = "#2a1518"

[terminal]
# ANSI 0–15，顺序固定；省略时由 foundation/semantic 派生
ansi = ["#151a20", "#ff6b81", "#8bd49c", "#f2c14e", "#7aa2f7", "#bb9af7", "#7dcfff", "#c8d0da",
        "#4a5566", "#ff8787", "#a9e6b8", "#f2d29b", "#9ab8ff", "#d0b5ff", "#a4e8f0", "#e6edf3"]
cursor = "#7ad7ff"
background = "#0b0e14"         # 省略则等于 foundation.bg
foreground = "#d7dde7"         # 省略则等于 foundation.text

[metrics]
radius_sm = 5.0                # 控件（按钮、输入框）
radius_md = 8.0                # 卡片、对话框、弹出菜单
border_width = 1.0             # 描边宽度
terminal_padding = 6.0         # 终端首个单元格到面板边的内缩
scrollbar_width = 8.0          # 滚动条悬停/拖动宽度与命中带

[syntax]                       # 只用于 Markdown 代码块与 diff 文本
keyword = "#bb9af7"            # 省略取 semantic.accent
string = "#8bd49c"             # 省略取 ANSI 2（green）
comment = "#5c6773"            # 省略取 foundation.muted
number = "#f2c14e"             # 省略取 ANSI 3（yellow）
function = "#7aa2f7"           # 省略取 ANSI 4（blue）
type = "#7dcfff"               # 省略取 ANSI 6（cyan）
constant = "#bb9af7"           # 省略取 ANSI 5（magenta）
invalid = "#ff6b81"            # 省略取 semantic.danger

[material]                     # 可选：请求半透明窗口（Windows Acrylic / macOS vibrancy）
window_alpha = 0.78            # 0.2–1.0；只影响 chrome，编辑器/终端保持不透明
```

`material` 是**主题声明**，不是主题能单独实现的效果：颜色仍然只有 `#rrggbb`，alpha 只在这一段里；应用还要有支持的平台（Windows/macOS）并且设置里的 **毛玻璃窗口** 开关为开。所有示例主题都声明了该段；省略它的主题保持实心，`extends` 会继承父主题的 `[material]`。

`syntax` 的每个 token 都**必有一个解析后的颜色**：省略的 token 由调色板派生（见上表），解析层不保留 `None`。这样 Markdown 预览与 diff 文本永远有颜色可画，用户只想改一个 token 时也只写那一行。

### 4.3 校验规则

| 级别 | 规则 | 处理 |
|---|---|---|
| 错误 | `schema` 不支持；`meta.name` / `meta.scheme` / 7 个 foundation 缺失；颜色格式非法；`ansi` 长度 ≠ 16；`extends` 循环 | 该文件不加载，记入错误列表 |
| 告警 | 未知字段 / 未知 section | 加载成功，设置页显示告警 |
| 告警 | `text/bg` 对比度 < 4.0，`muted/bg` < 2.2，light 主题 ANSI black 太浅 | 加载成功并标注，不阻止（设计自由优先） |
| 一致性 | `material.window_alpha` 超出 0.2–1.0 | 钳制到边界，加载成功 |
| 一致性 | `terminal.background` 未显式指定时必须等于 `foundation.bg`，`foreground` 同理 | 现有单测 [theme.rs:615](../apps/desktop/src/theme.rs:615) 改为“未覆盖时相等” |

解析失败只影响该文件：其余主题正常加载，当前主题若失效则回退到第一个可用主题（默认是 `dusk`）并保留用户原 key（不静默改写 `settings.json`）。目录里一个主题都没有时，启动会补回示例文件；只删掉某几个主题时不会补回。

### 4.4 标识与向后兼容

- `ThemeId(String)` 就是主题文件的 stem：`themes/dracula.toml` → `"dracula"`。旧的 `"file:<stem>"` 写法在读取时自动剥掉前缀。
- 旧设置里的 `"hive"` / 旧产品 slug 迁移到默认主题；未知 id **保留原字符串**，这样用户恢复主题文件后立即生效。
- 所有主题（包括随程序附带的 12 个示例）都走同一条加载路径。`Theme` 枚举、`Theme::ALL`、`CATALOG`、`spec()`、`builtin_data()` 已删除；新增主题只需要往 `themes/` 放一个 `.toml`，示例文件同样可以改、可以删。

## 5. 显示层改造

### 5.1 去掉全局单例（P2）

- 新增 `ThemeSnapshot { palette, metrics, syntax, terminal, revision }`，全局只保留 `RwLock<Arc<ThemeSnapshot>>`；渲染方 `snapshot()` 拿到 `Arc` 克隆，一帧内所有颜色/度量都来自同一份快照。
- `CobDeckApp` 持有 `theme: Arc<ThemeSnapshot>`，`apply_theme(cx)` 作为唯一入口：构建快照 → `revision += 1` → 推 palette 到所有 pane → `cx.notify()`。现有 `select_theme` + `repaint_theme` 合并进它（[settings.rs:334](../apps/desktop/src/app/settings.rs:334)、[settings.rs:388](../apps/desktop/src/app/settings.rs:388)）。
- 迁移期保留 `theme::bg()` 宏访问器作为 shim（内部读快照），按模块替换为 `let p = &self.theme.palette; rgba(p.bg)`。P2 完成后删除 `accessors!` 与 `ActiveTheme`。
- 多窗口：主题仍是进程级（`settings.json` 共享），但快照可按窗口传入，为将来的窗口级主题留口。

### 5.2 模型去色（P3）

| 现在 | 改为 |
|---|---|
| `FileBadge { color: u32 }` [app.rs:978](../apps/desktop/src/app.rs:978) | `FileBadge { tone: Tone, inherited: bool }`，`Tone::Custom(u32)` 仅承载 `settings.explorer.badges[].color` 这类用户数据 |
| `git_label_color(label) -> u32` [app.rs:2558](../apps/desktop/src/app.rs:2558) | 纯函数 `git_tone(label) -> Tone`；颜色在 paint 时用 `theme.tone(tone)` 解析 |
| `git_badge` 里的 `blend(…, theme::panel(), 0.35)` [files.rs:2435](../apps/desktop/src/app/files.rs:2435) | 模型只存 `(tone, inherited: bool)`，混合在 paint 时做 |
| `FileRowsKey.theme: Theme` [app.rs:1007](../apps/desktop/src/app.rs:1007) | 键里**不再有**主题：行模型只存 tone，主题切换只重绘不重建 |
| `status_color(status)` [app.rs:2504](../apps/desktop/src/app.rs:2504) | `status_tone(status) -> Tone`，paint 时解析 |

`agent_tag: Option<(String, u32)>`（Agent 品牌色）与 `explorer.badges[].color`（用户配置色）是**允许的例外**：前者来自 `cob-agent` 目录而非主题，后者是用户数据；在本文档与代码注释里标注。用户配置色进入 `FileBadge` 时包成 `Tone::Custom(rgb)`，模型里同样不出现裸 u32 字段。

审计范围：所有 `RefCell<Option<…>>` / revision 缓存（`FileRowsKey`、`SearchRowsCache`、`DiffListRow`、`PreviewCache`、`shaped_lines`）都要确认缓存键不含颜色；含颜色的键统一改为 `theme_revision`。2026-11-08 实测结论：除 `ui/text_field.rs` 的 `LineCacheKey.color`（该次 shaping 的真实绘制色，随聚焦状态而非仅主题变化）外，其余键都不含颜色，见 P3-4。

### 5.3 终端样式（P4）

- 保持内核接口不变：**actor 只接收 `Palette`**（`Command::SetPalette`）。
- 显示层新增 `TerminalStyle { palette, font_family, font_size, padding, scrollbar_width, frosted_panes }`，由 `TerminalView::apply_style` 一次性应用：`palette` 变了才推给 `SessionHandle`，字体/字号/内缩/滚动条变了才让缓存失效并重测网格；`frosted_panes` 只触发重绘（默认背景格透明），不推 palette、不重测网格。光标色本来就在 `Palette` 里，所以“文字变色、光标还是旧色”的中间帧不存在。
- 优先级：`settings.font_size`（显式用户选择，只作用于终端）> 主题 `font_size`（若将来加入）> 内置默认。设置页的“终端字号”是终端字号的唯一入口；“界面字号”是另一个设置（`settings.ui_font_size`），只改窗口的 rem 基准，缩放侧栏、列表、编辑器和 diff，不影响终端。对话框和弹出层用 `ui::rem_scope::dialog` 固定在参考字号绘制（卡片是固定像素几何，放大会拥挤，设置页也会在调字号时抖动）。
- 主题的 `font_family` 由应用解析（要查 text system），`TerminalStyle` 只接收解析后的 family；未安装时的回退与提示只在设置页出现一次。

### 5.4 度量与命中测试的硬约束

编辑行高 18px、搜索/SCM 行高 22px、终端 cell 尺寸都参与**点击/滚动命中计算**，目前分散在各处。任何进主题的度量必须满足：

1. **单一来源**：绘制与命中测试读同一个值（终端已有 `metrics()`，[terminal_view.rs:610](../apps/desktop/src/ui/terminal_view.rs:610) 与 [terminal.rs:53](../apps/desktop/src/ui/terminal.rs:53) 共用 `grid_size`）。
2. **缓存键包含度量修订号**：目前唯一依赖度量的缓存是终端的 `last_size` / `painted_bounds`，由 `apply_style` 在度量变化时失效；`uniform_list` 的行高由 GPUI 量第一个 item 得出、行索引没有缓存，等 P5 引入主题化行高时再补修订号。
3. P4 只开放安全子集（圆角、内边距、滚动条宽度、终端 padding、字体族）；行高由 P5 的 kit 统一来源（2026-11-08 落地：`kit::ROW_HEIGHT = 24`、`kit::COMPACT_ROW_HEIGHT = 22`，列表行与虚拟列表占位共用），把行高/密度做成主题可调项留到 P6。

### 5.5 组件基座（kit）与交互一致性（P5）

主题解决“颜色从哪来”，但不解决**同一个交互被写了几遍**。当前实测：

- 105 处 `.hover(…)`、139 处 `.cursor_pointer()`、13 处 `bg(theme::selected())` 分散在 `app/` 的各个 feature 模块；
- FILES / SCM / SEARCH / SETTINGS / CONNECTIONS 各自维护自己的行渲染函数（`FileListRow`、`GitPanelRow`、`SearchListRow`、设置项行、连接行），hover、选中、键盘激活、右键菜单各写一套；
- 结果是：改一次交互或加一次动效要改 N 处，且很容易出现“FILES 行能键盘操作、GIT 行不能”这类不一致。
- **2026-11-08 已收编**：上述重复实现全部迁入 `ui/kit/`，`app/**` 中的 `.hover(` / `cursor_pointer()` 为 0，由 `interaction_styling_lives_in_kit` 守住；四类列表共用 `kit::RowNav` 键盘语义（见 P5 清单）。

正面先例已经存在：`ui/text_field.rs`（1628 行）是全应用所有输入框的**唯一**实现，`ui/tooltip.rs`、`ui/terminal.rs` 同理。kit 就是把这种“一个东西只有一份实现”的模式推广到所有交互组件。

#### 原则（进 code review checklist）

1. **一个交互只实现一次**：hover / pressed / focused / selected / disabled 的状态与视觉由 kit 计算，feature 只传语义 props。
2. **相似组件共用同一实现，不复制**。Rust 没有类继承，等价做法是「单一基础类型 + props 枚举 + 共享状态机」：对外表现为“同类组件同一个入口”，差异只能通过 props 表达。**禁止**复制出第二个行渲染函数。
3. **feature 模块不写颜色和交互样式**：不出现 `.hover(`、`.cursor_pointer()`、选中背景、focus ring；这些只允许出现在 `ui/kit/`。
4. **键盘语义统一**：Enter/Space 激活、方向键移动、Home/End、右键菜单键、Esc 关闭——在 kit 里实现一次，所有使用处自动一致。
5. **外观与结构分离**：kit 只读 `ThemeSnapshot`（Palette + Metrics），feature 不传颜色；需要状态色时传 `Tone`，不传 hex。

#### 第一批 kit 组件（按现有重复度排序）

| 组件 | 收编的现有重复实现 |
|---|---|
| `Row`（列表行） | FILES 树行、GIT 用户/文件夹行、SEARCH 结果/分组/文件/上下文行、连接列表行、设置项行 |
| `Button` / `IconButton` | 工具栏、对话框、侧栏、dock rail 的按钮（各自写 hover/按下） |
| `Toggle` / `Checkbox` | 设置页各开关 |
| `Overlay` | 对话框、右键菜单、命令面板、SSH 表单（遮罩、Esc、点击外部、焦点） |
| `Tabs` | 编辑器标签栏、设置页标签 |
| `Surface` / `Panel` | 侧栏、dock、编辑器面板的容器与描边/圆角/阴影 |
| `Tooltip` | 已有，收编进 kit |
| `TextField` | 已有唯一实现，保持不动，只改为从快照取色 |
| `ScrollArea` | 滚动条、淡出、惯性（惯性留 P6） |

#### `Row` 的 props 草案

```rust
pub struct RowProps {
    pub id: ElementId,
    pub depth: usize,
    pub leading: Option<Leading>,   // icon / git badge / status dot
    pub title: SharedString,
    pub subtitle: Option<SharedString>,
    pub trailing: Option<AnyElement>,
    pub state: RowState,            // selected / active / disabled / editing
    pub tone: Option<Tone>,         // 状态色，不给 hex
    pub on_click: Option<ClickHandler>,
    pub on_context: Option<ContextHandler>,
    pub drag: Option<FileDrag>,
}

// kit 内部：一个状态机 + 一份视觉，所有列表共用
impl Row {
    fn interaction(window: &Window, props: &RowProps) -> Interaction { /* hover/press/focus */ }
    fn chrome(interaction: Interaction, palette: &Palette) -> Chrome { /* bg/border/text */ }
}
```

feature 只负责：数据（path、label、badge）、点击后做什么、拖拽载荷。**长什么样、怎么响应键盘，不归 feature。**

#### 强制手段

- **审计测试** `interaction_styling_lives_in_kit`（同 P0-2 的源码扫描方式）：`app/**` 里出现 `.hover(` / `.cursor_pointer()` / `theme::selected` 即失败；允许清单随迁移递减，最终归零。
- **PR checklist**：新增列表/按钮/弹层时先问“能不能用 kit”，不能用才扩展 kit 的 props 或新增 kit 组件；不允许在 feature 里复制一份。
- **迁移顺序**：dock/palette/context_menu → FILES/SCM/SEARCH/连接行 → 设置/对话框 → 编辑器工具栏 → 其它。每步一次构建 + 测试。
- **行高度量统一**：kit 内部统一行高/内边距/圆角来源，P4 的 `Metrics` 直接接入（对应 §5.4 的单一来源要求）。

### 5.6 语法色（P3，预留）

`[syntax]` 定义 token（keyword/string/comment/number/function/type/constant/invalid）。2026-11-28 起除 Markdown 代码块与 diff 文本外，编辑器主缓冲区也消费这套 token：按文件扩展名选 `Lang`（Rust/Python/Shell/C 家族/JSON/TOML/SQL/Markdown），逐行扫描可见切片，token 只设前景色；查找高亮与选区的背景经 `merge_editor_highlights` 与 token 合并成有序不重叠的 run。扫描器没有跨行状态（块注释、多行字符串不延续），这是不引入 tree-sitter/syntect 的取舍。缩进参考竖线用 `theme.border_soft`，每 2 个前导空格一条（`indent_guide_levels`），按 1px 绝对定位覆盖层绘制，不参与布局与命中测试；编辑器与 Git diff 两套行渲染共用同一层级函数，diff 的竖线放在各自 `left(-h_scroll)` 的滚动容器里，横向滚动时与文字一起移动。

## 6. 设置与交互

- **Settings → 主题**：一个扁平下拉，列出 `themes/*.toml` 里的全部主题；每行显示名称、明暗与主要 swatch，当前主题用 accent 文字与选中底色标记（2026-11-27 去掉末尾 `✓`，选项行统一走 `kit::select_option`）。主题下拉右侧的“打开主题目录”文件夹按钮已于 2026-11-28 按产品决定移除。
- **毛玻璃窗口**开关：默认关，由用户手动开启；开启后对声明了 `[material]` 的主题生效（全部示例主题都声明；省略该段的主题保持实心）；关闭后所有主题强制实心（性能/可读性逃生口，尤其 Win10）。窗口外观由 `render` 里的 `sync_window_material` 按状态推送，具体实现由 `backdrop.rs` 按系统选择（Win11 DWM system backdrop / Win10 legacy accent / macOS vibrancy），切换不需要重启。平台完全没有合成模糊实现时（目前是 Linux），`backdrop::material_support()` 判定为不可用，设置页把开关置灰并提示“当前环境不支持毛玻璃效果”，不再让用户打开一个永远不会生效的开关。**WARP 软件渲染不再视为不支持**（2026-11-25 起）：模糊由 DWM/窗口服务器合成，不经过 GPUI 光栅化，虚拟机上的观感与 ELYTerminal 一致；代价是软件渲染下每帧都要对整窗做一次模糊/混合，卡顿时由用户自己关掉开关。
- **清透 Acrylic（legacy）**开关：只在 Windows 11 22H2+（`backdrop::backend()` 为 DWM system backdrop）显示，**默认开**。打开后走旧版 `SetWindowCompositionAttribute` + `ACCENT_ENABLE_ACRYLICBLURBEHIND`，tint 只有 1/255，等于只模糊、不着色，观感更接近 ELYTerminal；这个 API 没有激活状态，所以窗口失焦后 blur 仍然在，而 DWM system backdrop 会在窗口失活时被 Windows 换成实色。关掉则回到 DWM system backdrop：GPU 合成、保住 opaque flip path，但失焦会变实。Win10 本来只有 legacy，macOS/Linux 不显示该行。
- **背景模糊**开关（默认开）：关掉后窗口仍然半透明，但不再请求任何合成器模糊（Windows 用 `WindowBackgroundAppearance::Transparent`，macOS 用透明窗口），此时只由 **窗口不透明度** 滑块决定透出多少桌面——对应 ELYTerminal 的 blur 开关。它只在 **毛玻璃窗口** 开启时可用；模糊关闭时 **清透 Acrylic** 行置灰（没有模糊可清）。
- **窗口不透明度**滑块（30%–100%）：默认显示主题的 `[material].window_alpha`；拖动后写入 `settings.json` 的 `window_opacity`（每台机器一份，之后不再跟随主题），旁边的 **主题** 按钮清除覆盖。100% 视为实心并关闭系统背景，与 ELYTerminal 的“满不透明度即不模糊”一致；滑块只在 **毛玻璃窗口** 开启、机器支持背景且当前主题声明 `[material]` 时可用。
- **圆角**（0–24 px，默认 4）：点 `−`/`+` 后写入 `settings.json` 的 `corner_radius`（每台机器一份）；新装和旧版设置文件缺这个键时都从 4 px 开始。覆盖只改两个半径度量：`radius_sm` 取该值，`radius_md` 按主题原有大小半径比例缩放，因此按钮、输入框、列表行、卡片和对话框仍保持设计上的两级圆角，只是整体一起变圆或变方。主题目录里的声明保持不变，切换主题时覆盖继续生效。所有手写 `rounded_sm/md/lg` 已改为读取快照度量，新组件也必须走 `theme.metrics()`，否则不会随这个设置变化。
- **毛玻璃终端**与**毛玻璃编辑器**是两个独立开关：均默认关，只在 **毛玻璃窗口** 生效时有效；毛玻璃窗口关闭或机器不支持背景时两行都置灰、不可点击。终端 pane 的 well 只跟随毛玻璃终端，文件编辑器经典面板和抽屉只跟随毛玻璃编辑器，二者都用 `editor_bg` + **窗口不透明度** 画内容平面；chrome、pane 和编辑器共用同一个 alpha，30%–100% 滑块会同步调整三处；终端默认背景格透明，显式 SGR 背景与全屏 TUI 底色保持不透明；全屏编辑器覆盖实时内容、GPUI 无法模糊应用内背景，因此保持不透明。
- 主题文件仍在 `<state dir>/themes/`，首次启动写入 12 个示例 `.toml`；编辑或新增后重新打开设置页（或展开主题下拉）即自动重扫。**Open themes folder** 按钮已于 2026-11-28 按产品决定移除，设置页不再提供打开目录的入口；需要编辑时直接打开该目录。（历史：该按钮在 Windows 上用独立 OLE 线程调用 `ShellExecuteExW`，避免在 UI 线程重入事件循环触发 “RefCell already borrowed”，见 P8-7。）
- 错误展示：设置页主题区顶部 banner，列出“文件名: 行: 原因”，最多 5 条 + “还有 N 条”。
- 自动重载：打开设置页、或打开主题下拉列表时比较目录指纹（名字 + mtime + 长度，外加目录 mtime），有变化才重扫；不设文件 watch，也不再有 **Reload themes** 按钮（2026-11-09 按产品决定移除）。
- 主题切换序列固定为：`apply_theme` → 所有 pane `set_palette` → `cx.notify()`；禁止组件各自重涂单元格。

## 7. 阶段待办

> 顺序即依赖顺序。P1 可独立交付（用户能写自定义主题，不动 801 处调用点）；P2–P5 是结构调整，每步保持 `cargo test --workspace` 绿；P6 是可选的外观投资，P7 随时可做。

### P0 边界固化（0.5 天，无行为变化）

- [x] **P0-1** 新增 `scripts/check-layers.ps1`：`cargo metadata` + `ConvertFrom-Json`，断言 `cob-term-core` / `cob-session` / `cob-ssh` / `cob-git` 的依赖闭包不含 `cob-theme` 与 `gpui`；在 `scripts/test.ps1` 末尾调用（增量 < 1s）。2026-11-07 完成并实测通过。
- [x] **P0-2** `apps/desktop` 新增单测 `no_colour_literals_outside_theme`：用 `CARGO_MANIFEST_DIR` 遍历 `src`，断言颜色字面量只允许出现在 `theme.rs`。当前代码里颜色字面量是裸十六进制（6/8 位），不是 `rgb(0x` / `hsla(`；测试按实际写法匹配，允许清单写在测试内并注明原因。2026-11-07 完成。
- [x] **P0-3** 更新 [ARCHITECTURE.md](ARCHITECTURE.md) 第 58 行附近，补一句“主题是显示数据，内核只认 `Palette`；扩展见 THEMING.md”。该句已存在，2026-11-07 核对。
- [x] **P0-4** 本文档合入，README / CLAUDE.md 的文档索引加链接。README 与 CLAUDE.md 已链接，2026-11-07 核对。

**验收**：`cargo test --workspace` 绿；`scripts/check-layers.ps1` 通过；故意在 `cob-term-core` 加 `cob-theme` 依赖时脚本失败。

### P1 主题包与运行时加载（2–3 天）

- [x] **P1-1** 新建 `crates/cob-theme`：依赖 `cob-term-core`、`serde`、`toml`、`thiserror` + workspace 的 `log`；暴露 `ThemeDoc`（内部）/ `Theme` / `ThemeData` / `ThemeId` / `load_dir` / `load_all` / `builtins`。2026-11-08 按实际实现改写：`ThemeSnapshot` 属于渲染层（`apps/desktop/src/theme.rs`），刻意留在 crate 外，因为它是“一次主题应用 + revision”的 GPUI 侧概念。
  - 2026-11-07 进度：crate 已建并加入 workspace，`Theme` / `Scheme` / `ThemeSpec` / `UiPalette` / `CATALOG` / 派生规则已迁入，单测随迁通过；`ThemeDoc` / `ThemeId` / `ThemeData` / `load_dir` / `load_all` / `builtins` 已实现，`toml` 已接入。`ThemeSnapshot` 留待 P2。`UiPalette.overlay` 改为 RGB `u32`，由渲染层加 alpha，避免 crate 依赖 `gpui`。
- [x] **P1-2** 把 [theme.rs](../apps/desktop/src/theme.rs) 的 `ThemeSpec`、`palette()` 派生、`mix`、light/dark 规则搬进 `cob-theme`（`resolve.rs` / `derive.rs`），带原样单测。2026-11-07 完成（派生入口为 `derive_palette(PaletteInputs)`，TOML 与内置目录共用同一函数）；`theme.rs` 只保留进程级 `ActiveTheme`、GPUI `Rgba` 转换与访问器。
- [x] **P1-3** 12 个示例主题写成 `crates/cob-theme/themes/*.toml`，以 `include_str!` 编译进二进制，首次启动由 `ensure_examples()` 写入 `themes/`。2026-11-11 起 `Theme` 枚举、`CATALOG`、`spec()`、`builtin_data()` 删除；示例 TOML 与普通文件走同一条加载路径，`example_themes()` 只用于校验示例与测试。
- [x] **P1-4** 目录加载：`<state>/themes/*.toml`（state 目录默认是 exe 旁的 `.cobdeck`，见 §11.1），`load_dir() -> LoadedThemes { themes, errors, warnings }`；跳过非 `.toml`、隐藏文件；单文件失败不影响其他；支持 `extends`（同目录主题文件）与循环检测。2026-11-07 完成。
- [x] **P1-5** `theme.rs` 变薄适配层：`set_theme_id(ThemeId)` 是应用入口，`configure()` 负责播种示例、加载目录并按“默认主题优先 + 名称”排序；目录为空时补回示例。旧的 `spec()` / `CATALOG` 已删除。
- [x] **P1-6** `cob-config`：`AppSettings.theme: ThemeId`，serde 兼容旧 key，未知 key 保留；2026-11-07 完成：`ThemeId` 自带 serde（`hive-deck` / `hive` 映射到默认主题，`file:<stem>` 剥前缀），未知 key 原样保留。
- [x] **P1-7** 设置页：主题列表（2026-11-11 起不再分内置/用户）、Open themes folder、错误 banner。**Open themes folder** 移到主题列表底部，通过 `platform::open_directory` 打开并自动创建目录（该按钮 2026-11-28 按产品决定移除）；banner 显示错误/告警计数，**Details** 展开逐条“路径: 原因”列表，**Copy** 复制全部诊断。**Reload themes** 按产品决定移除（打开设置页或展开主题列表已自动重扫）。
- [x] **P1-8** 单测：12 个示例 TOML 全部解析且 `resolve` 成功；`extends` 继承（含示例文件）与循环检测；`ansi` 长度校验；未知字段只告警；坏文件隔离；旧 `settings.json`（`"theme":"tokyo-night"`、`"file:aurora"`）迁移；播种只执行一次且不覆盖已存在/已删除的文件。
  - 2026-11-07 进度：全部完成。`cob-theme` 覆盖示例解析、extends/循环、ANSI 长度、未知字段告警、坏文件隔离、颜色校验与 `ThemeId` 往返；`cob-config` 覆盖旧 `settings.json` key、未知 key 保留与主题往返。

**验收**：`cargo test -p cob-theme` + workspace 绿；手动放一个自定义主题 → 设置页出现 → 切换后 UI 与终端同时变色 → 改文件后重新打开设置页或展开主题列表生效 → 写坏一个字段只影响该主题且 banner 报错。

### P2 去掉全局单例（3–5 天）

- [x] **P2-1** `ThemeSnapshot` + `snapshot() -> Arc<ThemeSnapshot>`；`revision: u64` 每次应用自增（2026-11-07）。快照持有 `Arc<ThemeData>`，`Deref` 到 `UiPalette`，所以 `self.theme.accent` 直接读调色板；同一主题重复应用时比较 `ThemeData`，数据相同就复用旧快照、不推进 revision，避免每次打开设置页让缓存失效。
- [x] **P2-2** `CobDeckApp.theme: Arc<ThemeSnapshot>`；`apply_theme(cx)` 成为唯一入口（合并 `set_theme` / `repaint_theme` / 字号应用后的重绘路径）（2026-11-07）。`select_theme`、打开设置页、Reload 按钮都走 `apply_theme` / `install_theme`；只有 revision 变化时才把新 ANSI 调色板推给每个 session actor 并重绘。
- [x] **P2-3** 按模块替换 801 处 `theme::*`（2026-11-07）：`shell.rs` → `modals.rs` → `settings.rs` → `editor.rs` → `files.rs` → `scm.rs` → `search.rs` → `ssh.rs`/`remote.rs` → `connections.rs` → `ui/text_field.rs` → `terminal_view.rs` → `markdown.rs` → `app.rs`。方法内读 `self.theme.*`；自由函数（`status_color`、`git_label_color`、`field_label_string`、`seg_button`、`stepper_button`、diff/markdown 渲染链）改为接收 `&ThemeSnapshot`；拖拽 ghost、`TextTooltip`、`FileDragGhost` 持有 `Arc<ThemeSnapshot>`；`TextField`/`TerminalView` 每个 render 取一次 `theme::snapshot()`。
- [x] **P2-4** 删除 `accessors!`、`read()` 上的全部自由访问器和 `terminal_palette`/`overlay`/`bg_overlay`/`data`/`display_name`（2026-11-07）。`theme.rs` 现在只剩：快照、目录加载（`configure`/`reload`/`catalog`/`problems`）、`set_theme_id`/`snapshot`、`blend`/`with_alpha` 和颜色字面量审计测试。`ActiveTheme` 仍作为 `snapshot()` 的进程默认值存在，供尚未接收快照的组件（`TextField`、`TerminalView`）读取。
- [x] **P2-5** 性能对比（2026-11-08）：`scripts/smoke.ps1` 真窗口基准，1615×909 逻辑窗口 / 150% DPI / 每阶段 300 帧。元素树构造耗时（ms，第二列为 2026-11-04 基线）：文件树 0.11–0.13 / 0.31；GIT 2001 变更 0.12–0.13 / 0.12；SEARCH 20000 命中 0.12–0.13 / 0.12；10k 行 diff 0.17 / 0.17。全部不高于基线，最差单帧 8.12 ms（文件树首轮，次轮 2.49），仍不到 16.7 ms 预算的一半。
  首轮 bench 的 search 阶段出现过一次「0 results · timed out」（4 s 超时、0 帧可滚）；随后三次单独复跑都是 20000 results · 200 files、0.12–0.13 ms，直接调用 `cob_search::search` 扫同一 fixture 两种大小写均约 0.14 s。判定为冷 I/O 偶发，与主题改动无关（搜索在 worker 线程，不读主题），记录备查。

**验收**：`grep -rn "theme::" apps/desktop/src` 只剩快照字段访问；切换主题所有面板与终端即时变色；帧预算不回归（P2-5 待实测）。

### P3 模型去色与语法 token（2 天）

- [x] **P3-1** `Tone` 枚举 + `tone_color(&UiPalette, Tone) -> u32` 落在 `cob-theme`（显示数据，无 gpui），`ThemeSnapshot::tone(tone)` 是渲染层入口；`Tone::Custom(u32)` 只给用户数据与 Agent 品牌色。2026-11-08 完成，`cob-theme` 单测覆盖每个 tone 与 Custom 直通。
- [x] **P3-2** `FileBadge { label, tone, inherited, tooltip }`：行模型只存 tone 与“是否目录聚合”，颜色在 paint 时解析。`FileRowsKey` 的 `theme` 字段**整条删除**而不是换成 `theme_revision`——`build_file_rows` 已经一个 `self.theme` 都不读，键里再放主题只会让切换主题白白重建行模型（`grep self.theme files.rs` 在 `build_file_rows`/`git_badge` 区间为空）。2026-11-08 完成。
- [x] **P3-3** `git_label_color(theme, label)` → 纯函数 `git_tone(label) -> Tone`；`status_color` → `status_tone`；目录聚合的 `blend(color, panel, 0.35)` 移到 FILES 行 paint 处，`inherited: true` 记录“继承来的状态”。2026-11-08 完成。
- [x] **P3-4** 缓存键审计（2026-11-08）：`FileRowsKey`（无颜色）、`SearchRowsCache`（`view_revision`）、`DiffView.rows_revision`、`PreviewCache`（tab/version/length）、`editor_lines_cache` 都不含颜色。唯一带颜色的是 `ui/text_field.rs` 的 `LineCacheKey.color`：它是该次 shaping 实际使用的绘制色（空输入且失焦时取 `faint`，否则 `text`），既随主题变化也会因聚焦状态变化，所以保留原始值比换成 `theme_revision` 更准确；主题切换会让它自然失配。
- [x] **P3-5** `[syntax]` 接入（2026-11-08）：`cob-theme` 解析时把省略的 token 从 accent/ANSI 派生（不再保留 `None`）；新增 `apps/desktop/src/syntax.rs`（不是 parser：注释/字符串/数字/关键字/常量/调用/类型，按 `Lang` 家族区分注释符与关键字），Markdown fenced code 按 info string、diff 按文件扩展名决定是否着色。Markdown 与 diff 的颜色全部来自快照；行内 diff 的 changed-span 背景与 token 颜色互不覆盖（`styled_piece` 先按 span 切片再套背景）。
- [x] **P3-6** 单测 `a_theme_switch_does_not_invalidate_the_file_rows_model`（`app/files.rs`）：同一 FILES 输入构造的 `FileRowsKey` 在换主题后相等，并断言两个主题确实把同一 tone 解成不同颜色。2026-11-08 通过。

**验收**：切换主题后 FILES/GIT 徽标颜色正确且不触发模型重建；diff 新增/删除底色随主题变化。

### P4 皮肤：字体与安全度量（2–3 天）

- [x] **P4-1** `UiMetrics` 进快照并在三处试点（2026-11-08）：`radius_sm` → `seg_button`/`stepper_button`，`radius_md` → 确认对话框卡片，`border_width` → 对应控件描边，`terminal_padding`/`scrollbar_width` → 终端（`grid_size` 扣掉两侧内缩，滚动条命中带与悬停宽度取主题值）。`UiMetrics` 现有五项齐全，`cob-theme` 单测 `a_theme_can_tune_every_layout_metric` 覆盖 TOML 覆盖。
- [x] **P4-2** `TerminalStyle { palette, font_family, font_size, padding, scrollbar_width }` + `TerminalView::apply_style`（2026-11-08）。`apply_style` 是唯一调用 `SessionHandle::set_palette` 的地方：调色板变化才推 actor；度量（字体/字号/内缩/滚动条）变化会清掉 `painted_bounds` 并把 `last_size` 归零，下一帧必然重新测网格并发 resize。内核仍然只收 `Palette`。
- [x] **P4-3** 行高单一来源（2026-11-08）：`LIST_ROW_HEIGHT = 24`（FILES/GIT）、`SEARCH_ROW_HEIGHT = 22`、`EDITOR_LINE_HEIGHT = 18`（编辑器、diff 行与 gap 条），声明在 [app.rs](../apps/desktop/src/app.rs) 顶部并替换了各模块的字面量；编辑器的命中测试（`editor_line_column`）本来就与 `EDITOR_LINE_HEIGHT` 共用同一常量。P5 后列表行高改为由 kit 提供（`kit::ROW_HEIGHT`/`kit::COMPACT_ROW_HEIGHT`，`LIST_ROW_HEIGHT` 成为它们的别名，`SEARCH_ROW_HEIGHT` 删除）。`uniform_list` 的行高由 GPUI 量第一个 item 得出、行索引不缓存，所以没有可加 `metrics.revision` 的键；真正依赖度量的缓存是终端的 `last_size`/`painted_bounds`，由 `apply_style` 失效（见 P4-2）。行高本身仍不可主题化，留给 P6。
- [x] **P4-4** 主题字体（2026-11-08）：`resolve_theme_font` 用 `text_system().all_font_names()` 解析 `theme.font_family`；已安装就用作终端字体，未安装则 `log::warn!` 并回退内置 Nerd Font。解析发生在窗口构造时（启动主题）和 `install_theme`（换主题）两处；设置页字号下方显示当前字体，回退时显示“主题字体 "X" 未安装，已回退到 …”的 warn 色提示。
- [x] **P4-5** 单测（2026-11-08）：`grid_size_reserves_the_theme_padding`（内缩改变列/行数，极端内缩仍保 2×1）、`a_style_change_is_split_into_palette_and_metrics`（换色只推 palette、换字体/字号/内缩/滚动条只重测网格、无变化返回 false）、`the_style_reads_metrics_from_the_snapshot`。reflow 断言（“每个 token 恰好出现一次”）在 `cob-term-core` 中仍然通过。

**验收**：改圆角/内边距只影响外观；改字号后终端不串行、点击命中不偏移；帧预算不回归。

### P5 组件基座与交互一致性（3–4 天）

目标：把 §5.5 的“同类组件只有一份实现”落地；这是防止外观工作变成屎山的关键一步。

- [x] **P5-1** 新建 `ui/kit/`（2026-11-08）：`mod.rs` + `surface.rs`（dialog card、menu surface）+ `row.rs` + `button.rs` + `overlay.rs` + `tabs.rs`。kit 只读 `ThemeSnapshot` 与 `cob_theme::Tone`，不含颜色字面量（`no_colour_literals_outside_theme` 继续覆盖），也不引用任何 feature 类型。
- [x] **P5-2** `Row` 基础实现（2026-11-08）：`RowProps`（高度/缩进/内边距/状态/可点/字号）+ `Interaction::from_state` 状态机 + `kit::row` 统一 chrome（选中底、hover 底、cursor、缩进、字号）；键盘语义为 `RowKey` / `classify_key` / `step` / `RowNav`+`RowTransition`（Enter/Space 激活、Home/End、方向键、Menu 键、Expand/Collapse）。FILES 树第一个接入，`handle_files_row_key` 直接用 `RowNav`，Shift+方向键做范围选择。
- [x] **P5-3** 迁移列表行（2026-11-08）：SCM（section/文件/文件夹/分支/提交/储藏行与行内动作）、SEARCH（分组/文件/内容/上下文行）、CONNECTIONS（最近打开行、敏感行内按钮）、SETTINGS（tab、主题选项、各种开关行、Agent 行、快捷键行）全部改走 `kit::row`/`kit::row_action`/`kit::disclosure`/`kit::toggle`；各模块不再有自己的 hover/selected/cursor 代码。
- [x] **P5-4** `Button` / `IconButton` / `Toggle`（2026-11-08）：`kit::button`（Secondary/Primary/Accent/Danger/Ghost × Dialog/Compact）、`field_trigger`、`icon_button`、`toolbar_button`、`window_control_button`、`rail_button`、`option_button`、`icon_toggle`、`toggle`。对话框、设置页、工具栏、状态栏、dock rail、标题栏、编辑器/差异工具栏、SSH 表单统一走这些入口；`toggle` 把设置页与 SSH 表单的 `[x]/[ ]` 文本开关换成同一个胶囊开关。
- [x] **P5-5** `Overlay`（2026-11-08）：`kit::backdrop`（全窗口遮挡 + 可选遮罩）+ `centered`/`top_center`/`hit_layer` + `is_dismiss_key`。全部 13 个对话框/表单/SSH/设置/远程恢复遮罩、命令面板（top_center）与右键菜单（hit_layer）改用同一实现；Esc 仍由 `capture_key` 统一分派，`keyboard_owner()` 的 `ModalSurfaces` 覆盖每个弹层（`show_ssh_picker` 分支改用 `kit::is_dismiss_key`）。
- [x] **P5-6** `Tabs`（2026-11-08）：`kit::editor_tab`/`editor_tab_label`/`zoom_marker` 用于窗口标签栏与编辑器标签；`kit::section_tab` 用于设置页标签；`kit::tab_close` 是两处关闭按钮的唯一实现。
- [x] **P5-7** 审计测试 `interaction_styling_lives_in_kit`（2026-11-08，`app.rs`）：扫描 `src/app.rs` 与 `src/app/**/*.rs`，出现 `.hover(`、`cursor_pointer()` 或 `theme::selected` 即失败；needle 运行时拼接，避免扫描到测试自身。迁移后匹配数为 0，无允许清单。
- [x] **P5-8** 键盘一致性单测（2026-11-08）：`kit::row::tests::every_list_shares_the_same_key_behaviour` 用同一段按键脚本（↓ ↓ Enter ↓ ↑ Menu Space）跑四类列表的 `RowNav` 并断言 transition 序列完全一致；`keys_map_to_one_shared_semantics`、`navigation_clamps_at_both_ends`、`row_nav_moves_then_activates_the_same_row` 覆盖映射与边界。FILES/GIT/SEARCH/SSH 选择列表在真实代码里都调用同一个 `RowNav`。

**验收**：`grep` 结果里 `.hover(` / `cursor_pointer` 只出现在 `ui/kit/`（允许清单为空）；四类列表的行高、hover、选中、focus 视觉一致；键盘操作由同一组测试覆盖；外观关闭（默认主题 + 无动效）时所有交互仍完整可用。

### P6 动效与材质（可选，3–5 天，依赖 P5）

目标：把“前端级丝滑”做到 GPUI 0.2.2 能力范围内，并用数据控制预算（能力矩阵见本轮讨论，不重复展开）。

- [x] **P6-1** `ui/motion.rs`（2026-11-08）：`MotionSpec { enabled, duration_ms, easing }` 作为显示数据加进 `cob-theme`（新 `[motion]` 段，默认 `enabled=true / 140ms / ease-out`），经 `ThemeSnapshot::motion()` 读取；`ui/motion.rs` 把 easing 映射到 GPUI 动画，提供 `fade_in`/`rise_in` 两个入场辅助与 `reduced_motion()`（`COBDECK_REDUCE_MOTION` 或 Windows `SPI_GETCLIENTAREAANIMATION`）。GPUI 0.2.2 的动画是“挂载时播放一次”的 `with_animation`，没有可驱动的 presence/出场状态机，因此本期只做**入场**；出场即卸载，无动画（文档已说明）。`spring` 映射为 quintic settle：GPUI 断言 easing 输出必须在 `0..=1`，无法表达过冲。
- [x] **P6-2** 材质（2026-11-08）：`ui/material.rs` 两级 elevation（`Elevation::{Raised, Floating}`，颜色由 `ThemeSnapshot::shadow` 从主题背景推导，浅色主题不会出现硬黑），`kit::card`/`kit::menu_surface`/`kit::palette` 统一使用；浮动面板是 95% 不透明的 `panel` + 1% 竖向渐变 + 顶部 1px 高光（`frosted_background`/`frosted_highlight`，作为子元素绘制，因为 GPUI 的四边共用一个边框色）；输入框聚焦时加 `focus_ring`（spread-only `BoxShadow`，accent 半透明），两条渲染路径都覆盖。**决定不做**：渐变描边需要“外层渐变 + 1px padding + 内层内容”的包装，所有浮动表面都得改结构，收益不值；毛玻璃噪点需要自绘 shader，超出 GPUI 0.2.2 的公开能力。
- [x] **P6-3** **决定不做**（2026-11-08，产品决定）：滚动条淡出 + 惯性在 GPUI 0.2.2 上没有可动画的滚动偏移接口，列表也没有内建滚动条可淡出；唯一自绘滚动条属于终端，而终端按 P6-4 必须零动效。实现它要从零写一个自定义虚拟滚动容器并接管所有列表的命中测试，成本高、收益低，且可能引入滚动/点击回归，因此不进入本项目。滚动仍保持原生、即时响应；不再作为待办跟踪。
- [x] **P6-4** 小面积动效（2026-11-08）：命令面板用 `rise_in`（淡入 + 6px 上浮），右键菜单与设置页主题下拉用 `fade_in`（绝对定位元素只做透明度，避免 `relative` 覆盖锚点定位）。终端、编辑器、diff 与所有列表保持**零动效**。对话框在 2026-11-08 的外观重设计中扩展为“遮罩淡入 + 卡片淡入”（同一 `MotionSpec`，见 P8-5）；仍不做出场动画——GPUI 0.2.2 的 `with_animation` 只在挂载时播放一次。Toast/Tab 指示条/独立徽标在当前 UI 中不存在，无需处理。
- [x] **P6-5** 帧预算闸门（2026-11-08）：`FrameBudget` 增加 300 帧样本窗，`frame_p95` 取最近秩 P95；每 300 帧比较 `ui::motion::FRAME_BUDGET_MS = 8 ms`，超限且主题/系统允许动效时置 `motion_degraded`（进程内粘滞）、`log::warn!` 并 `cx.notify()` 重绘一帧。减少动效跟随 Windows `SPI_GETCLIENTAREAANIMATION`（`windows-sys` 新增 `Win32_UI_WindowsAndMessaging`），并可用 `COBDECK_REDUCE_MOTION` 强制关闭。单测 `the_frame_gate_uses_the_nearest_rank_p95`。
- [x] **P6-6** 动效 spike（2026-11-08，改为可复现的自动采样，不用录屏）：新增 `scripts/motion-spike.ps1` —— 用 release 构建 + `COBDECK_FRAME_BUDGET=1` + `RUST_LOG=debug` 启动真实窗口，`scripts/ui.ps1` 连续开合命令面板 60 次（每次 220/160 ms），从日志汇总 `FrameBudget` 的 avg/P95/max，并在稳定态截一张 PNG 作为“用户读到的帧”。实跑：**1200 帧采样，avg 0.09 ms，P95 0.11 ms，max 1.19 ms，未触发 8 ms 闸门，无 panic** → 命令面板入场保留，默认 `140ms/ease-out` 不改。Tab 指示条与毛玻璃近似的结论是**不投入**：前者需要测量并动画绝对定位的指示条，tab 增删/滚动时风险高且当前整块底色已足够；后者在 GPUI 0.2.2 没有 backdrop blur，自绘噪点的成本与观感收益不成比例。结论即“三个 spike 各有一个决定”，不再需要 GIF。

**验收**：动画期间帧预算 P95 < 8 ms；无输入延迟回归；reduce-motion 下功能与可读性不变；终端/编辑器区域零动效。

### P7 作者体验（1–2 天，可与 P4/P5 并行）

- [x] **P7-1** `docs/theme.schema.json`（2026-11-08）：JSON Schema 2020-12，覆盖全部已知 key（含新增 `[motion]`）、颜色 `^#[0-9a-fA-F]{6}$`、`[terminal].ansi` 固定 16 项、度量与动效取值域。`cob-theme` 单测 `the_published_json_schema_matches_the_parser_keys` 逐个 section 对照解析器的 key 清单，防止 schema 漂移。编辑器接入方式见 §11.5（Taplo `#:schema` / VS Code Even Better TOML / JetBrains TOML）。
- [x] **P7-2** 本文档新增 §11“写一个主题”与 §12“加一个 kit 组件”（2026-11-08）：目录、最小示例、字段表、热重载、常见错误、明暗主题注意事项；kit 组件按 props → 状态机 → 视觉 → 单测四步给出。验收口径“从零写一个主题生效 ≤ 5 分钟”在 §11 的步骤里可复核。
- [x] **P7-3** 设置页错误明细可展开（文件、行号、原因），支持“复制错误”（2026-11-08 随 P1-7 完成）：`Details` 列出每条 `ThemeError`/`ThemeWarning` 的路径与消息（TOML 解析错误自带行列），`Copy` 写入剪贴板。
- [x] **P7-4** 自动重载与环境变量（2026-11-08）：`theme::reload_if_changed` 在打开设置页时比较目录指纹（每个 `.toml` 的名字 + mtime + 长度，外加目录 mtime），有变化才重扫并重新应用当前主题；未变化时保持 revision，不触发缓存失效。`COBDECK_THEME_DIR`（`cob-brand::THEME_DIR_ENV`）覆盖主题目录，供自动化/截图使用（“Open themes folder” 按钮已于 2026-11-28 移除）。单测 `the_directory_stamp_changes_when_a_theme_file_is_edited`。

**验收**：按文档从零写一个主题到生效 ≤ 5 分钟；坏主题的错误能被定位到文件与行；按文档新增一个 kit 组件无需改 feature 的样式代码。

### P8 外观重设计（2026-11-08，按产品决定）

目标：不改布局与逻辑，只重做颜色、层级、组件状态与浮层动效。改动范围限定在 `cob-theme`、`ui/kit/`、`ui/material.rs`、`ui/motion.rs`、`ui/text_field.rs` 与少量 `app/**` 的静态颜色。

- [x] **P8-1** 默认主题改为“石墨 + 玉青”：`bg #0a0e14 / panel #111823 / panel_alt #172031 / surface #1f2b3d / border #263246 / text #e4e9f0 / muted #8d99aa / accent #5eead4`；`themes/cobdeck.toml` 同步，ANSI 16 色重排。**2026-11-21 起**首次启动的默认主题改为 **Dusk**（`themes/dusk.toml`，`ThemeId::default()` 与主题下拉的 fallback 都跟随 `cob_theme::DEFAULT_THEME`）；CobDeck 主题保留为可选主题，已有 `settings.json` 里的 `theme` 不会被改写。
- [x] **P8-2** `derive_palette` 的层级修复：hover 保持中性（5.5%），**选中改为 accent 18% 混合**（原来两者只差 4%，选中读起来只是“更 hover”）；`editor_bg` 提到接近 panel；`tab_active_bg = panel_alt`；`border_soft`/`separator` 变安静，`border_strong` 更清楚；accent 的 `*_bg`/`*_border` 加深。新增单测 `selection_is_distinct_from_hover`。
- [x] **P8-3** `UiMetrics` 默认值 `radius_sm 5 / radius_md 8`（`docs/theme.schema.json` 与 §4.2 示例同步）。
- [x] **P8-4** kit：行高 24→26、内边距 8→10、行圆角 4、左右 4px 内缩、左侧 2px 透明/accent 指示条（宽度恒定，选中不位移）、选中字重 MEDIUM；Primary 按钮改为实心 accent + `bg` 文字，Secondary 改为描边；tab 激活态加 2px accent 底边；toggle 22×12→26×14。
- [x] **P8-5** 浮层动效：`kit::backdrop` 的遮罩改为子元素并淡入；`kit::fade_body` 包裹对话框卡片淡入（同一 `MotionSpec`，仍受 reduced-motion 与帧预算闸门控制）。13 处对话框接入；命令面板/菜单保持原有 `rise_in`/`fade_in`。
- [x] **P8-6** 视觉验证：真实窗口截图 `target/smoke/jade-clean2.png`（主界面）、`settings.png`（设置）、`palette.png`（命令面板），仅本地验证、不提交；`cargo test -p cobdeck` 212 通过。
- [x] **P8-7** 修复“打开主题目录”不弹窗（2026-11-08）：Windows 上 `platform::open_directory` 从 `Command::new("explorer.exe")` 改为 `ShellExecuteExW`。前者 spawn 成功但窗口不出现；`ShellExecuteW` 在非 STA 线程返回 `SE_ERR_ACCESSDENIED`（5）。Cargo 增加 `Win32_Foundation` 与 `Win32_System_Registry` feature。（该按钮已于 2026-11-28 移除；`platform::open_directory` 仍用于 FILES。）
  - 2026-11-09 补充：`ShellExecuteExW` 直接放在 UI 线程上又会崩溃（panic.log 记录 `gpui::app::async_context.rs:57 RefCell already borrowed`）——该调用会抽 UI 线程的消息队列，导致 GPUI 在 `App` 已被借用时重入。现在 `open_directory` 在独立线程里 `OleInitialize` → `ShellExecuteExW` → `OleUninitialize`，UI 线程只付一次 spawn。同一次改动里移除了冗余的 **Reload themes** 按钮：主题列表展开时也会做目录指纹比较，加完文件直接展开列表即可看到。
- [x] **P8-8** 对话框底栏按钮去块（2026-11-26）：`ButtonSize::Dialog` 的 `Secondary` 去掉 1px 描边，静止态为 `text_secondary` 文本、hover 铺 `hover` 并转 `text`；`Danger` 去掉静止的 `danger_bg` 铺底和描边，静止态为 `danger` 红字、hover 才回收 `danger_bg` 底。实心填色只留给 `Primary`（非危险的确认动作），与 kit 注释「the fill belongs to Primary alone」一致。`Compact` 尺寸不变：SSH 认证方式切换（`seg_button`）仍靠描边成组，编辑器冲突按钮仍是紧凑的 danger 药丸。改在 `ui/kit/button.rs` 一处，所有确认弹窗一起生效。

**未做（明确记录）**：hover/pressed 过渡仍不可做（GPUI 0.2.2 的 `hover` 样式即时生效，没有可驱动的状态机）；对话框出场仍无动画；`docs/overview.png` 仍是旧主题截图，待产品确认后替换。

### P9 窗口材质（2026-11-09）

- [x] `[material]`（`window_alpha`，0.2–1.0）+ `docs/theme.schema.json`；解析时钳制，单测 `material_is_optional_and_clamped` 覆盖“缺段 / 空段 / 调值 / 越界”。
- [x] 内置示例 **Dusk**（`crates/cob-theme/themes/dusk.toml`，`window_alpha = 0.68`）：首次启动会把示例写进主题目录，Settings → Theme → Dusk 就能验证开关。同日补：其余 11 个示例主题也都声明了 `[material]`（深色 0.74–0.80、浅色 0.86–0.88），单测 `every_example_theme_supports_the_frosted_window` 防止再次漏掉。
- [x] `AppSettings.window_material`（默认关，由用户手动开启）+ Settings → General 主题区的 **毛玻璃窗口** 开关；关闭后所有主题强制实心。
- [x] `AppSettings.window_blur`（默认开）+ **背景模糊** 开关：关闭后仍是半透明窗口，但不请求任何合成器模糊，只由 **窗口不透明度** 决定透出多少桌面（对应 ELYTerminal 的 blur 开关）；只在平台没有合成模糊（Linux）或 **毛玻璃窗口** 关闭时置灰，软件渲染下仍可切换。
- [x] `AppSettings.clear_acrylic`（默认开，仅 Win11 22H2+ 显示）+ **清透 Acrylic（legacy）** 开关：Win11 从 DWM system backdrop 切到旧版 `SetWindowCompositionAttribute` acrylic（tint 1/255），更接近 ELYTerminal；`backdrop::apply(window, on, clear, blur)` 同时清掉另一条路径，避免两层 acrylic 叠加；`blur = false` 时不申请任何模糊材质，只保留透明合成。
- [x] `AppSettings.window_opacity`（`Option<f32>`，30%–100%）+ Settings → General 的 **窗口不透明度** 滑块：`None` 跟随主题，拖动后成为每机器覆盖，**主题** 按钮恢复；同一个 alpha 同时用于 chrome、毛玻璃 pane 和毛玻璃编辑器；100% 关闭 backdrop（`glass_active` 走实心）。
- [x] Windows 用 DWM system backdrop / legacy accent policy，macOS 走 `NSVisualEffectView`；窗口外观只在 `render` 的 `sync_window_material` 里按状态推送，切换不重启。
  - 2026-11-16 改：实现从 GPUI 挪到 `apps/desktop/src/backdrop.rs`，按系统自适应——**Win11 22H2+（build ≥ 22621）**用 DWM system backdrop（`DWMWA_SYSTEMBACKDROP_TYPE` + 沉浸式深色 + `DwmExtendFrameIntoClientArea(-1)`，WinUI/Tauri 同款），**Win10 1809+**用 legacy accent policy（GPUI 原实现），DWM 调用被拒时自动退回 legacy；`backdrop_active` 记录实际生效结果，没生效时 chrome 画实心。主题里 `[material]` 只表达意图，不再需要为某个 Windows 版本单独做主题。
  - 2026-11-25 适配 gpui-fast 0.1.19：它的渲染器按 `WindowBackgroundAppearance` 决定清屏色——`Opaque` 清成**白色**，其余清成透明；同时 `Blurred` 已改指 DWM system backdrop（不再是旧版 accent policy）。原来只调 `DwmSetWindowAttribute` 时外观一直是 `Opaque`，白底把 backdrop 整块盖住（关闭**清透 Acrylic** 后全白）。现在任何半透明模式都先让外观不等于 `Opaque`（system backdrop 用 `Blurred`，清透模式用 `Transparent`），**清透 Acrylic** 由 `backdrop.rs` 直接调 `SetWindowCompositionAttribute`（tint 1/255，flags 0）实现；accent 不可用时回退 system backdrop，两者都被拒才报 `false` 让 chrome 画实心。
- [x] 只有 chrome（titlebar / sidebar / dock / rail / statusbar / 工作区 tab 条）默认半透明；终端与编辑器默认保持不透明，**毛玻璃终端** 开启时 pane well 以内容平面色透出背景，**毛玻璃编辑器** 开启时编辑器经典面板和抽屉独立透出背景（终端显式背景格仍不透明，全屏编辑器保持不透明）。根视图在材质启用时透明，材质关闭时仍是不透明 `bg`。区域之间的 **1px 分隔缝**用 `splitter_bg()`（= 终端内容平面色）垫底并画得比布局列宽 1px（编辑器/dock 缝两侧各 1px，侧栏缝只向右 1px），防止分数缩放下 1px 元素后面漏出 1 设备像素的桌面裂缝；可见分隔线由 `ui/kit/splitter` 常驻绘制 1px `border`，悬停时变 `accent`（抓取带 6px），和终端内部 pane 分屏、侧栏 section 分割线共用一套实现。
- [x] chrome 的 1px 横线（标题栏底边、各 top bar 的底边）一律用子元素画（`CobDeckApp::chrome_rule`），不用 `border_b_1` / `border_t_1`：border 会让该元素自己的背景内缩 1 逻辑 px，150% 缩放下 1.5 设备 px 的边只落 1 设备 px，旁边那 1 设备 px 没人画 —— 窗口是透明合成，于是 tab 与 pane 之间出现 1px 的透明缝隙；子元素画法不内缩背景，线只占自己那一行，四条 top bar 的线仍然连成一条。
- [x] 真实窗口验证（2026-11-09，120 DPI，Win11）：开 `window_alpha = 0.72` 时侧栏/dock 能透出桌面，关掉开关后恢复实心；截图 `target/glass-window.png` / `target/glass-off.png`（仅本地）。
  - 2026-11-16 复验（Win11 25H2，Intel UHD）：日志 `cobdeck::backdrop: SystemBackdrop on`；同一窗口关掉 **毛玻璃窗口** 前后截图，侧栏平均亮度 (40,48,59) → (19,22,28)，放大可见壁纸被模糊成连续色块，确认 DWM system backdrop 生效而非半透明空窗。
- [ ] Win10 掉帧：legacy accent policy 在 1803–21H2 掉帧明显，目前靠用户关 **毛玻璃窗口** 开关；仍没有按 build 号自动关闭（只做到"Win11 用更便宜的系统 backdrop"）。
  - 2026-11-23（2026-11-25 撤销）：WARP 软件渲染（`Microsoft Basic Render Driver`）曾被 `backdrop::material_support()` 判定为不支持，**毛玻璃窗口** 开关置灰；该策略把"性能代价"当成了"环境不支持"。
  - 2026-11-25：WARP 不再排除——`material_support()` 只看平台有没有合成实现（`Backdrop::Solid`），`glass_active()` 也不再看 `gpu::is_software()`。DWM 用 WARP 同样能合成 acrylic（ELYTerminal 在同类 Win10 虚拟机上可开启），gpui-fast 的 DirectComposition swapchain 本来就是 premultiplied alpha。软件渲染下每帧整窗模糊/混合的开销仍然存在，改由用户通过 **毛玻璃窗口** 开关关闭。
  - 2026-11-25：移植 ELYTerminal 的 Win10 移动降级：build < 22000 时 `backdrop.rs` 子类化 gpui 的窗口过程，`WM_ENTERSIZEMOVE` 把 accent 切到 `CLEAR`（state 2），`WM_EXITSIZEMOVE` 恢复 `ACRYLIC` 并 `SetWindowPos(SWP_FRAMECHANGED)`。Win10 的 DWM 原本在拖动/缩放时每步重采样 acrylic、窗口落后指针，这一步消除的是拖动卡顿；静止时的合成开销仍需靠"关毛玻璃"或 **背景模糊** 关闭来规避。
- [ ] 应用内浮层的 backdrop blur：GPUI 只能模糊窗口后面的桌面，命令面板仍是 95% 面板 + 顶部高光（`ui/material.rs`）。`design/glide/glass.html` 里“面板后面内容虚化”是 Chromium 能力，不是应用行为。

### P10 内容区材质（2026-11-10）

- [x] `AppSettings.frosted_panes`（默认关）+ Settings → General 的 **毛玻璃终端** 开关；只在 `window_material` 开、当前主题声明 `[material]`、平台支持时生效。切换时通过 `TerminalStyle` 重推所有 pane（含 stash 的 workspace），不重建会话。
- [x] `AppSettings.frosted_editor`（默认关）+ Settings → General 的 **毛玻璃编辑器** 开关，与终端窗格互不影响；经典编辑器面板和抽屉读取同一个编辑器表面判断。
- [x] pane well 与编辑器面板分别使用 `editor_bg`（`mix(bg, panel, 0.75)`）半透明内容平面，alpha 与 chrome 共用窗口不透明度；pane header 只叠加低 alpha 状态色，避免第二层玻璃叠加成实心；全屏编辑器覆盖实时内容且 GPUI 无法模糊应用内背景，保持不透明（编辑器玻璃开启时用不透明 `editor_bg` 匹配色，不跳色）。
- [x] `FrameCell.bg_default` 标记默认背景格：毛玻璃终端下默认格透明，显式 SGR 背景（含 INVERSE）与全屏 TUI 底色仍不透明；`Frame::shows_same_picture` 仍比较整个 `cells`，不会漏掉这一位。
- [x] 单测：`default_background_cells_are_marked`、`user_opacity_is_the_single_alpha_for_every_material_surface`、`a_frosted_pane_paints_only_explicit_cell_backgrounds`、`frosted_panes_round_trips`、`frosted_editor_round_trips`。
- [ ] 真实窗口目检：亮/暗壁纸下的终端与编辑器文字对比度、Markdown 预览、并排 diff、全屏 TUI（vim/htop）、选中与光标；Win10 Acrylic 掉帧仍靠用户关闭开关。

## 8. 风险与对策

| 风险 | 对策 |
|---|---|
| 801 处机械改动引入回归 | 按模块小步提交，每步 `cargo test --workspace`；shim 保证编译期可回退 |
| 去单例后行为差异（预览/多窗口） | 快照按帧不变；预览走“临时快照 + 不落盘”，失败即还原 |
| 度量变化破坏命中测试 | 见 §5.4：单一来源 + 缓存键带修订号；行高不在 P4 开放 |
| 主题文件对比度灾难 | 只告警不阻止，UI 标注“可读性风险”；示例主题保持严格单测 |
| 新增 `toml` 依赖 | 若坚持零新依赖，可改 `serde_json`（`themes/*.json`）；推荐 TOML，便于手写与注释（见 D5） |
| 主题切换掉帧 | 快照构建在 UI 线程但只做颜色数学（微秒级）；文件扫描在 Reload 时一次性完成，目录仅含少量文件 |
| `FileRowsKey` 用 `Theme` 的兼容 | P1 阶段先保留，P3 换 `theme_revision`；两阶段之间不改变语义 |
| 基座迁移期间两套实现并存 | 按模块切换，审计允许清单逐个递减；新代码一律走 kit，不新增旧模式 |
| kit 抽象过度 / props 膨胀 | 只保留已出现 ≥3 次的变体；先用 FILES + SEARCH 两个模块验证再推广 |
| 复制粘贴绕过 kit | `interaction_styling_lives_in_kit` 审计测试 + review checklist；新增列表/按钮/弹层先问“能不能用 kit” |

## 9. 总验收清单

- [x] `cargo test --workspace` 全绿（2026-11-08 P6/P7 后：711 通过 / 0 失败，`--test-threads=1`）。
- [x] `scripts/check-layers.ps1` 通过（2026-11-08）。
- [ ] 手动：12 个示例主题逐个切换，终端 ANSI 0–15、256 色、diff、Markdown、图片查看器、对话框、命令面板均随主题变化；无残留旧色。
- [ ] 手动：自定义主题（含 `extends`）加载、热重载、错误提示、回退默认。
- [ ] `scripts/smoke.ps1` 帧预算与 2026-11-04 基线相比 ≤ 1.05×。
- [x] 交互一致性：FILES / GIT / SEARCH / CONNECTIONS 四类列表的 hover、选中、键盘操作视觉与行为一致；`interaction_styling_lives_in_kit` 允许清单为 0（2026-11-08，四类列表共用 `kit::Row` 与 `RowNav`）。
- [x] 动效 spike 数据（2026-11-08）：`scripts/motion-spike.ps1` 60 次开合、1200 帧样本，命令面板入场 avg 0.09 ms / P95 0.11 ms / max 1.19 ms；`scripts/smoke.ps1` 已同步解析带 P95 的新日志格式并在报告里增加 P95 列。
- [x] 动效闸门：`FrameBudget` P95 ≤ 8 ms 时正常播放；超限自动降级且只记录一次 `warn`；`COBDECK_REDUCE_MOTION=1` 与 Windows 关闭“显示动画”都得到无动效界面，功能不变（2026-11-08，单测 `the_frame_gate_uses_the_nearest_rank_p95`、`a_disabled_or_instant_spec_produces_no_animation`）。
- [x] 外观重设计（2026-11-08）：主界面/设置/命令面板截图见 §7 P8-6；`selection_is_distinct_from_hover`、`palettes_have_readable_contrast` 通过。
- [ ] 关闭外观（默认主题 + 减少动效）后所有功能与交互不变；外观不是任何功能的前置条件。
- [ ] 关闭主题功能（回退默认）不影响任何会话/文件/Git 行为。

## 10. 待确认决策

| ID | 决策 | 建议 |
|---|---|---|
| D1 | 主题作用域：进程级 / 窗口级 | 进程级（与 `settings.json` 一致），P2 保留窗口级能力 |
| D2 | 度量是否进主题、开放范围 | P4 只开圆角/内边距/滚动条/字体；行高由 P5 的 kit 统一，密度进主题留到 P6 |
| D3 | 主题文件能否重名 / 覆盖 | 文件名 stem 就是 id，同一目录内文件系统不允许重名；不再有内置 key 可覆盖 |
| D4 | 本期是否实现编辑器语法高亮 | 不实现，只定义 `[syntax]` token |
| D5 | 主题文件格式：TOML / JSON | TOML（新增 `toml` 依赖，可注释、手写友好） |
| D6 | 未知主题 key 的处理 | 保留字符串不静默改写，解析失败回退默认并提示 |
| D7 | 是否强制所有交互组件走 kit | 强制；允许清单逐步归零，feature 不再自带 hover/选中样式 |
| D8 | feature 是否允许传自定义颜色 | 不允许传 hex；只允许 `Tone`（含用户数据 `Tone::Custom`），主题外无颜色 |

## 11. 写一个主题

### 11.1 目录与生效

1. 主题文件放在 state 目录下的 `themes/`：默认是 **exe 旁的 `.cobdeck\themes\`**（仓库里跑就是 `target\debug\.cobdeck\themes\`），设置项、工作区、SSH 会话也都在这个目录里；程序目录不可写（例如装在 `Program Files`）时才退回 `%APPDATA%\cobdeck\themes\`，设置了 `COBDECK_STATE_DIR` 则用它。第一次切到 exe 旁的目录时，会把已有的 `%APPDATA%\cobdeck` 数据导入一次。目录里已有 12 个示例 `.toml`；设置页没有“打开目录”按钮，需要编辑时自行打开这个路径。
2. 放一个 `my-theme.toml`，文件名（不含扩展名）就是主题 id：`my-theme`。示例文件与自定义文件没有区别，可以直接改、直接删。
3. 打开设置页即可在主题列表里看到新主题；选择后立即生效。设置页已经打开时，直接展开主题列表也会重扫，不需要额外按钮。
4. 改了文件后重新打开设置页或主题列表会自动重扫（名称/mtime/长度或目录 mtime 变化时）。文件监测（watch）不在本期范围。
5. 自动化/截图可以设 `COBDECK_THEME_DIR` 指向任意目录，替代默认目录。

一个坏文件只影响它自己：其余主题照常加载，错误与警告列在主题区下方的 banner 里（可展开、可复制）。若当前选中的主题文件被删除或解析失败，会回退到第一个可用主题（默认 `dusk`）。

### 11.2 最小示例

```toml
schema = 1

[meta]
name = "Aurora"
scheme = "dark"

[foundation]
bg = "#0b0e14"
panel = "#11151c"
panel_alt = "#0e1218"
surface = "#161c25"
border = "#1f2733"
text = "#d7dde7"
muted = "#8a94a6"

[semantic]
accent = "#7ad7ff"
```

`[foundation]` 的 7 个颜色是必填；其余全部可省略（`[semantic]` 省略时从 `panel`/`text` 推导，`[components]` 省略时按同一套规则推导，`[terminal]` 省略时从 foundation 推导 ANSI）。想要“别人的主题但改一点”，用继承：

```toml
schema = 1

[meta]
name = "Tokyo Night Warmer"
scheme = "dark"
extends = "tokyo-night"   # 内置 key，或同目录另一个文件的主名

[foundation]
bg = "#1a1b26"
```

### 11.3 字段表

| 段 | 字段 | 说明 |
|---|---|---|
| 顶层 | `schema` | 固定 `1` |
| `[meta]` | `name`、`scheme` | 必填；`scheme` 为 `dark` / `light` |
| | `key`、`author`、`font_family`、`extends` | 可选；`key` 只是展示字段，主题由文件名识别 |
| `[foundation]` | `bg`、`panel`、`panel_alt`、`surface`、`border`、`text`、`muted` | 必填核心色 |
| `[semantic]` | `accent`、`danger`、`warn`、`info`、`success` | 可选，影响派生色 |
| `[components]` | 39 个槽位（hover/selected/border/accent/diff/overlay…） | 可选，逐槽覆盖；字段名见 schema |
| `[terminal]` | `ansi`（16 项）、`cursor`、`background`、`foreground` | 可选；ANSI 必须恰好 16 项 |
| `[metrics]` | `radius_sm`、`radius_md`、`border_width`、`terminal_padding`、`scrollbar_width` | 可选，有取值域；`terminal_padding` 会改变列/行数 |
| `[motion]` | `enabled`、`duration_ms`（0–2000）、`easing` | 可选；easing 为 `linear`/`ease-in`/`ease-out`/`ease-in-out`/`spring` |
| `[syntax]` | `keyword`、`string`、`comment`、`number`、`function`、`type`、`constant`、`invalid` | 可选，用于 Markdown 代码块与 diff 文本 |
| `[material]` | `window_alpha`（0.2–1.0） | 可选；请求半透明窗口。省略 = 实心（所有示例主题都已声明）。只影响 chrome，编辑器/终端保持不透明 |

颜色只接受 `#rrggbb`，**不接受 alpha**：透明度由渲染层决定（遮罩 80%、浮动面板 95%）。唯一的例外是 `[material].window_alpha`：那是窗口材质的声明，不是颜色。未知 key 不会中断加载，但会在设置页显示警告。

### 11.4 常见错误

| 现象 | 原因 | 处理 |
|---|---|---|
| 主题不出现 | 文件不在 themes 目录 / 扩展名不是 `.toml` / 以 `.` 开头 | 用 “Open themes folder” 确认位置；重新打开设置页 |
| banner 报 `missing 'schema'` | 没有 `schema = 1` | 补上 |
| banner 报 `missing 'foundation.xxx'` | 没写 `extends` 时 7 个核心色必须齐全 | 补齐，或 `extends` 一个已有主题 |
| `expected #rrggbb` | 用了 `#fff`、`rgb(...)` 或带 alpha 的 8 位色 | 改成 6 位十六进制 |
| `terminal.ansi must have 16 entries` | 数组长度不是 16 | 补齐 0–15 |
| `extends target ... was not found` / `extends cycle` | 主名拼错或互相继承 | 检查 key/文件名；不要成环 |
| 主题能选但颜色没变 | 选中的是另一个主题 / 文件解析失败回退默认 | 看 banner 与当前主题名；重新打开设置页或主题列表 |
| 警告 `unknown key 'components.foo'` | 字段名拼错 | 对照 §11.3 或 schema 补全 |

### 11.5 编辑器补全

`docs/theme.schema.json` 是 JSON Schema 2020-12。TOML 没有 `"$schema"` 字段，按编辑器接入：

- **VS Code + Even Better TOML**：在 `settings.json` 里加
  ```json
  {
    "evenBetterToml.schema.associations": {
      "themes/.*\.toml": "file:///D:/workspace/cob-deck/docs/theme.schema.json"
    }
  }
  ```
- **VS Code + Taplo**（或任何支持 Taplo 指令的编辑器）：在主题文件首行写
  ```toml
  #:schema ../docs/theme.schema.json
  ```
  相对路径按文件位置解析。
- **JetBrains TOML 插件**：Settings → Languages & Frameworks → Schemas and DTDs → 添加 `theme.schema.json`，映射到 `*.toml` 或 themes 目录。

### 11.6 明暗主题注意事项

- `scheme` 只是声明，不会自动反色；明暗都由你显式给出的颜色决定。
- 终端 `ansi` 与编辑器 diff 底色最容易在浅色主题下失衡：先用默认派生色看一遍，再逐槽调整 `[components].diff_*` 与 `[terminal].ansi`。
- `muted`/`faint`/`dim` 是三级弱化文字，浅色主题下别让它们接近 `bg`（设置页提示、空状态都靠它们）。
- `overlay` 是遮罩色，渲染时按 80% 透明度使用；浅色主题建议用深色遮罩（默认派生即可）。
- 主题文件有对比度单测（`palettes_have_readable_contrast`），其他主题只告警不阻止；提交示例主题前请保持该测试绿。

## 12. 加一个 kit 组件

`ui/kit/` 是同类交互的唯一实现（§5.5）。新组件按四步走，不要在 feature 里先写一版再迁移。

1. **定语义 props**：feature 能传什么？只允许“状态 + 内容 + 回调”：`RowProps` 式的高度/缩进/选中/可点/字号，`Tone` 式语义色，标签与点击/右键回调。**不允许**传 hex、hover 色或边框宽度。
2. **定状态机**：把交互收敛成 `Interaction`/`RowNav` 这样的纯数据。键盘语义先查 `row::classify_key`；列表导航用 `RowNav`，没有第二种按键映射。需要新语义时扩展这个状态机，而不是在 feature 里 `match key`。
3. **写视觉**：只读 `ThemeSnapshot`（Palette + Metrics + `motion()`）。选中底、hover、禁用、光标、focus 只在这里出现；一个元素最多设置一次 `.hover(..)`（GPUI 会 debug_assert）。高度/圆角/边框取 `theme.metrics()` 或 kit 常量，不写字面量。阴影用 `ui/material::elevation`，入场用 `ui/motion::{fade_in,rise_in}`。
4. **写单测并接入**：纯函数状态机与尺寸计算直接单测；再补一条“使用同一入口”的审计或行为测试（参考 `every_list_shares_the_same_key_behaviour`）。接入后跑：
   ```powershell
   cargo test -p cobdeck
   cargo test --workspace
   cargo clippy -p cobdeck --all-targets
   ```
   `interaction_styling_lives_in_kit` 会在 `app/**` 出现 `.hover(`/`cursor_pointer()`/`theme::selected` 时失败——这正是 feature 不该自己写样式的保险。

评审时先问“能不能用现有 kit”，不能才扩展 props 或新增组件；新增组件必须在 `kit/mod.rs` 导出，并在此节补一行说明。
