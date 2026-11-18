# CobDeck 编辑器 / Git diff 右侧抽屉方案（v1）

> **这是 v1（25% 右侧抽屉）方案，已被 2026-11-18 23:51 的修订更新为 v4。**
> 主方案见 [README.md](README.md)（编辑器覆盖 pane 右侧 3/4，左侧留终端条）；
> 本文保留用于对比 25% 抽屉、覆盖 dock 的做法。

![分层总览](fig1-layers.png)

> 示意图由 [`mock.py`](mock.py) 生成（SVG → PNG），尺寸与配色取自应用真实的
> metrics（标题栏 30 / 顶栏 34 / 侧栏 248 / dock 288 / rail 46）和默认 `cobdeck`
> 主题，**不是应用截图**。本文只谈设计，不含代码改动；确认后再按 §13 实施。

四条需求对应的结论：

| 需求 | 设计回应 |
|---|---|
| 编辑器 / diff 展开时不再挤压 pane | 从布局列改成**浮层抽屉**：抽屉宽度不参与布局，pane 的布局宽度不变，终端 PTY 列数不变，不 reflow |
| 分层显示，编辑器 / diff 在上一层 | L1 底座（workspace/session + pane + dock 面板）/ L2 抽屉 / L3 rail；抽屉盖在底座上，自己带投影和左圆角 |
| 从右侧展开到软件的 1/4，带动画 | 抽屉宽 = 窗口 25%（1720 → 430px），从 rail 后面滑入，140ms；关闭 120ms |
| 点底层收起 | 抽屉外盖一层透明命中层：点底座只收起，不穿透；rail 与标题栏始终可点 |

---

## 1. 判断标准

1. **终端是主界面。** 打开文件、打开 diff、收起抽屉，都不能改变 pane 的布局宽度，
   不能让 PTY resize、不能让终端 reflow。这是本次唯一不能让步的目标。
2. **分层要一眼看懂。** 底座、抽屉、rail 三层在同一屏里能被看出来：投影、圆角、
   一条 1px 边，以及 rail 的「编辑」高亮，而不是靠文字说明。
3. **关闭成本要低。** 点底座任意处、点 rail、点头部 `»` 都能收起；收起 ≠ 关闭标签，
   未保存缓冲区、打开标签、光标位置都不受影响。
4. **不新造视觉语言。** 颜色全部来自现有 `ThemeSnapshot`（`editor_bg`、`panel`、`border`、
   `accent`、`shadow`），控件沿用现有编辑器 tab / 元数据行 / diff 头部，动效沿用
   `[motion]`；不新增主题 key、不改 JSON Schema。
5. **文件操作仍是一步。** 从 FILES/GIT/SEARCH 点文件、diff、图片，抽屉立刻滑入；
   抽屉里的 tab 条和 `▾` 已打开文件菜单仍可一键切换。

非目标：不改 diff 的逐 hunk 操作与编辑能力，不改终端契约，不动 SSH/多主机逻辑，
不引入新的编辑器功能（LSP、多光标等）。

---

## 2. 现状：编辑器是一列布局

当前窗口（1720×1000）的横向链是：

```text
标题栏 30
├ 侧栏 248
├ 1px 缝
├ 内容列
│  ├ 标签栏 34
│  └ pane well（当前 1136 宽）
├ 编辑器 580（可拖，写 settings.editor_width）
├ 1px 缝
├ dock 面板 288
└ rail 46
```

对应代码：

- 编辑器面板在 [`apps/desktop/src/app.rs`](../../apps/desktop/src/app.rs) 的 `Render` 里作为
  一个 flex 子项插在内容列和 dock 之间（`editor_panel`，约
  [`app.rs:3629`](../../apps/desktop/src/app.rs#L3629) / [`app.rs:3801`](../../apps/desktop/src/app.rs#L3801)）；
  面板本身在 [`app/editor/mod.rs`](../../apps/desktop/src/app/editor/mod.rs#L1626) 的
  `render_editor_panel`。
- 宽度来自 [`app/settings.rs`](../../apps/desktop/src/app/settings.rs#L274) 的
  `editor_panel_width`，默认 580，拖分隔条写回 `settings.json`。
- diff 也在这个列里渲染，和普通编辑器共用同一个宽度；并排 diff 的两侧由
  [`app/editor/diff.rs`](../../apps/desktop/src/app/editor/diff.rs#L1549) 的
  `render_diff_body` 平分。

问题不是「编辑器不好看」，而是**它占的是布局宽度**：

1. 打开文件 → pane 从 1136 变成 555，终端重新测量、PTY resize、reflow；如果正在
   输出（agent 流式输出、构建日志），用户会看到内容重排。
2. 从 GIT 直接打开 diff 时，如果编辑器还没展开，这一列要再出现一次，pane 同样被挤；
   已展开时 diff 只能在同一个 580px 列里并排，两侧各约 270px，1200 宽的窗口里已经难读。
3. 拖编辑器分隔条时，每移动一像素都触发一次终端 resize；文档里也把这条写成了
   已知行为（[`docs/USAGE.md`](../../docs/USAGE.md#L11-L13)）。
4. dock 也被连带挤压：`dock_width_max` 还把编辑器宽度从上限里减掉
   （[`app/settings.rs`](../../apps/desktop/src/app/settings.rs#L280)）。

本次要保留 VSCode 式的「终端为主 + 右侧工具」心智能，但把编辑器和 diff 从
**布局列**改成**浮层**。这是有意偏离
[`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md#L127-L141) 里「VSCode 式纵向分栏」
那一条：分栏是手段，终端不被挤压才是目标。

---

## 3. 分层模型

```text
z 高
├──────────────────────────────────────────────────────────────┐
│ L3  rail 46px：编辑 / 文件 / 搜索 / Git / 设置                 │  永远可点
├───────────────────────────────────────────────────┬──────────┤
│ L2  编辑器 / diff 抽屉 430px（25%）                │ rail 46  │  左圆角 + 1px 边 + 左投影
│     tab 条 + 元数据行 + 正文（现有渲染）            │          │  右缘停在 rail 左侧
├───────────────────────────────────────────────────┴──────────┤
│ L1  底座：侧栏（workspace/session）+ 标签栏 + pane + dock 面板  │  布局宽度不变
│     （dock 面板被抽屉完全盖住，但它仍占原来的布局宽度）          │
└──────────────────────────────────────────────────────────────┘
```

关键点：

- **抽屉右缘 = rail 左缘**，不是窗口右缘。rail 是唯一常驻的右侧 chrome，也是
  「回到文件树 / 回到编辑」的开关；抽屉不盖它，因此切换层永远只要一次点击。
- **dock 面板不参与重排。** 抽屉盖住它（288px 全盖），但它仍按原宽度占位；
  这样打开抽屉不会让 pane 变宽或变窄。
- **抽屉 + rail 视觉上就是右侧 1/4 多一点点**：430 + 46 = 476（27.7%），其中
  编辑器本体严格 430（25%）。
- **没有遮罩（scrim）。** 底座仍然完整可见、可读；层级靠投影、圆角、1px 边和
  rail 的高亮区分。对代理监控场景来说，把终端压暗没有收益。

![现状与方案对比](fig2-before-after.png)

---

## 4. 几何

### 4.1 尺寸

| 量 | 值 | 说明 |
|---|---|---|
| 窗口 | 1720 × 1000 | 设计图尺 |
| 标题栏 | 30 | `TITLEBAR_HEIGHT` |
| 顶栏 | 34 | `TOP_BAR_HEIGHT`，抽屉 tab 条同高 |
| 侧栏 | 248 | `settings.sidebar_width` 默认值 |
| dock 面板 | 288 | `settings.dock_width` 默认值 |
| rail | 46 | `DOCK_RAIL_WIDTH` |
| 抽屉宽 | **430 = 25%** | `w = min(max(0.25 × 1720, 360), 0.4 × 1720)` |
| 抽屉右缘 | 1674 | `1720 − 46` |
| 抽屉左缘 | 1244 | `1674 − 430` |
| pane 布局宽 | 1136 | `1720 − 248 − 1 − (1 + 288 + 46)` |
| 抽屉盖住 pane | 141 | `1244 … 1385`（dock 打开时） |
| 抽屉盖住 dock | 288 | 1386 … 1674，完全盖住 |
| pane 可见宽 | 995 | `1136 − 141` |
| 并排 diff 每侧 | ≈190px ≈ 25 列 | `(430 − 24 中缝 − 两侧 gutter) / 2`，12px 等宽字体 |

### 4.2 宽度公式

```text
drawer_w(viewport) = min( max(0.25 * viewport, 360), 0.4 * viewport )
```

- 1720 → 430（25%）
- 1280 → 360（28%）
- 800 → 320（40%，下限压到 0.4 倍，保证底座仍露出来）
- 4K/超宽 → 25%，不设 560 的固定上限；拖宽是 P2

0.4 倍是「底座至少留一点」的保护：抽屉是浮层，不能把左半边全吃掉。
窗口最小宽度是 760（`MIN_WINDOW_WIDTH`），此时 0.4 倍 = 304，仍大于 dock 面板
288，所以 dock 在最小窗口下也能被完整盖住，不会露出可误点的半截。

### 4.3 垂直

- 顶部从标题栏下沿（y = 30）开始，底部到窗口下沿；不盖标题栏，窗口按钮、
  ←/→ 历史按钮始终可用。
- 左侧 12px 圆角（`rounded_l`），右侧直角，与 rail 的 1px 左边线贴合。
- 抽屉内部：tab 条 34 + 元数据行（现有 `py_1` 行） + 正文，全部沿用
  `render_editor` 的现有结构，不重排内容。

### 4.4 与 pane 的关系

**抽屉开、关都不改变 pane 的布局宽度。** 终端仍然按 1136 宽渲染，抽屉只把右侧
141px 盖住；pane 的 `TerminalView` 不会收到新的 resize，PTY 列数不变，也不会有
reflow。代价是终端最右侧约 17 列被盖住；这是「不 reflow」的必然取舍，用户点一下
底座就能看全。

dock 显示/隐藏仍然会改变 pane 宽度（和今天一样，是布局变化）；但抽屉打开时
rail 的 FILES/SEARCH/GIT 会先收起抽屉再切面板，所以不会在抽屉下面偷偷 resize。

---

## 5. 交互

### 5.1 打开

| 触发 | 行为 |
|---|---|
| FILES / GIT / SEARCH 里点文件、图片、diff、commit/stash diff | 打开（或切到）标签，抽屉从右下滑入，焦点进编辑器 |
| 点已打开的同一文件 | 切到该标签并重新展开抽屉（不重新读盘） |
| 命令面板 quick open / 跳转 | 同上 |
| 目录树拖文件到终端 | 不打开抽屉（保持现有插入路径行为） |

打开动作统一收口到一个 `reveal_editor_drawer()`，由用户可见的 open 路径调用；
**启动恢复不调用**（见 §8）。

### 5.2 收起

| 触发 | 行为 |
|---|---|
| 点底座任意处（侧栏、标签栏、pane 可见区） | 只收起，不穿透；焦点回当前 pane |
| 点 rail 的 FILES / SEARCH / GIT | 收起抽屉，显示对应 dock 面板（不是 toggle off） |
| 点 rail 的「编辑」 | 打开 / 收起切换 |
| 点抽屉头部 `»` | 收起 |
| 关闭最后一个标签 / 关闭全部 | 抽屉消失（和今天关闭最后标签一致），焦点回终端 |
| 切换 workspace / 切换 host | 收起；新 workspace 不自动弹抽屉 |
| 进入全屏 | 抽屉让位给全屏覆盖层；`editor_drawer_open` 保持 |
| 退出全屏（Esc 或按钮） | 回到抽屉，焦点回编辑器 |

**点底座不穿透**是刻意选择：终端里可能是 agent 的确认框（“1. Yes / 2. No”），
点一下收起如果是穿透的，会直接把选项点掉。抽屉不是 modal（键盘、rail、标题栏
仍然活着），但鼠标的第一次点击只负责收起。

可选（P3）：如果实际用下来觉得切 workspace 两步太慢，可以只让**侧栏**点击穿透、
pane 区域仍然只收起；这需要单独确认，见 §14。

### 5.3 rail 作为「层切换器」

- rail 顶部新增一个 **编辑** 按钮（`✎`），只在有打开文件时出现：
  - 抽屉打开：高亮（accent 底 + accent 字）；
  - 有未保存 buffer：右上角 5px 红点；
  - 点击：打开 / 收起。
- FILES / SEARCH / GIT 在抽屉打开时**不显示 active**（被盖住的面板不该假装在前台）；
  点击它们 = 收起抽屉 + 显示对应面板。
- 底部仍然只有 ⚙ 设置，不新增 SSH 按钮（沿用 2026-11-18 的产品决定）。

### 5.4 焦点与键盘

- 打开：焦点进编辑器；沿用现有 `focus_editor_pending`。
- 收起：焦点回当前活动 pane；如果是从编辑器里按 `»` 收起，也是一样。
- 抽屉不是 modal：不加入 `KeyboardOwner`，全局快捷键（命令面板、设置等）
  和终端快捷键仍然按焦点路由。
- **Esc 保持现状**：编辑器聚焦时 `Esc` 仍是「先清选区 → 再关标签」，
  全屏时退出全屏（[`app/editor/mod.rs`](../../apps/desktop/src/app/editor/mod.rs#L1077)、
  [`app/keys.rs`](../../apps/desktop/src/app/keys.rs#L643)）。不把 Esc 改成收起，
  避免「关标签」这个唯一的键盘路径被拿走；收起用点击 / rail / `»`。
  如果确实想 Esc 收起，需要同时加 `Ctrl+W` 关标签，见 §14。
- 抽屉打开时 focus 在编辑器，FILES 的键盘语义（`files_focus`）自然失效；
  收起后如果需要 FILES 键盘操作，点 rail 文件即可。

### 5.5 文件切换成本（取舍）

抽屉盖住 FILES，所以「编辑 A → 点 FILES 里的 B」是两步：

1. 点底座 / rail 文件收起抽屉；
2. 点 B。

以下路径仍然是 1 步：抽屉里的 tab 条、`▾` 已打开文件菜单、命令面板 quick open、
标题栏 ←/→ 历史。实际使用里「同时开很多文件来回切」比「不断从树里开新文件」更常见，
所以这个成本可接受；如果不可接受，备选方案 B（§11）把 dock 留在抽屉左边。

### 5.6 窄抽屉里的 diff

并排 diff 在 430px 下每侧约 25 列，能看结构、能逐 hunk revert，但读长行需要
横向滚动。P1 保持现状，并保留两个逃生口：

- 头部 **全屏**：diff 覆盖整个内容区（现有行为）；
- P2 的左缘拖宽（§13）。

P2 再补「窄宽度自动单列（unified）」：复用现有 `git show` 单列只读视图的思路，
在抽屉 < 620px 时把并排切成单列，增加 `并排 / 单列` 切换；是否默认单列需要
单独拍板（§14）。

---

## 6. 视觉

| 元素 | 处理 |
|---|---|
| 抽屉面 | `editor_bg`（毛玻璃开启时走现有 `glass_surface_bg`），不新增颜色 |
| 左缘 | 1px `border`；左上/左下 12px 圆角（`rounded_l(px(12.0))`） |
| 投影 | 向左的两层阴影，颜色来自 `theme.shadow(alpha)`：宽 24px + 近 6px；软件渲染退化为一层 8px |
| 头部 | 现有 tab 条（34px）+ 元数据行；tab 条右端新增 `»` 收起按钮（tooltip「收起」） |
| 元数据行 | 沿用现有 `Rust · 12.4 KB · UTF-8 · LF · 未保存` + 全屏 + ×；不新增第二行标题 |
| 底座 | 不加暗色遮罩；只靠抽屉的左投影和 1px 边分层，终端保持可读 |
| rail | 新增「编辑」按钮，active 用 `accent_bg` + `accent`；未保存红点用 `danger` |
| 毛玻璃 | 抽屉面沿用编辑器现有的 `glass_surface_bg(editor_bg)`，和 pane well 同色；阴影仍然不透明 |
| 浅色主题 | 投影由 `theme.shadow()` 派生，不写死黑色；1px 边和 12px 圆角在浅色下同样成立 |

投影建议放在 [`ui/material.rs`](../../apps/desktop/src/ui/material.rs)：

```text
drawer_shadow(theme) =
  [ BoxShadow { color: theme.shadow(0x46), offset: (-10, 0), blur: 28, spread: 0 },
    BoxShadow { color: theme.shadow(0x30), offset: (-1, 0),  blur: 6,  spread: 0 } ]
软件渲染：一条 offset (-4, 0)、blur 8 的短阴影
```

> 现有 `elevation()` 的阴影是向下的（y offset）；抽屉是侧向浮层，所以单独加一个
> `drawer_shadow`，而不是复用 `Elevation::Floating` 的偏移。

---

## 7. 动效

![滑入动效](fig3-motion.png)

| 方向 | 时长 | 缓动 | 做法 |
|---|---|---|---|
| 打开 | 140ms（`[motion].duration_ms`） | ease-out quint | 抽屉 `relative().left()` 从 `+width` 到 `0`，在外层裁剪容器里被 rail 挡住，看起来从 rail 后滑出 |
| 关闭 | 120ms | ease-out | 反向滑出；用一个 `closing` 阶段 + `gpui::Timer` 在动画结束后卸载 |
| 拖动调宽（P2） | 0 | — | 不带动画，和终端 splitter 一样实时跟手 |

约束：

- 只动抽屉容器，**编辑器 / diff 的内容、终端、tab 条、列表全部零动效**；
  原 `ui/motion.rs` 的「只给小浮层」约定扩到「右侧抽屉」一项，仍然只在该文件实现。
- 沿用 [`CobDeckApp::enter_animation()`](../../apps/desktop/src/app.rs#L3143)：
  主题关闭 motion、`reduced_motion()`、软件渲染、帧预算 P95 > 8ms 时直接出现/消失。
- 关闭动画期间如果用户又打开文件：取消 closing、递增 ticket，重新滑入。
- 打开动画期间抽屉已经可以交互（点 tab、滚正文），不阻塞。

实现要点：外层是一个 `absolute` 裁剪容器（`top: 30, bottom: 0, left: 0,
right: 46`、`overflow_hidden`、`justify_end`），抽屉在里面做 `relative().left(px(offset))`；
这样动画永远不会盖住 rail，也不会在窗口右边缘出现半截。

---

## 8. 状态与持久化

| 状态 | 位置 | 规则 |
|---|---|---|
| 抽屉开/关 | `CobDeckApp::editor_drawer_open: bool` | 运行时状态，不写盘 |
| closing 阶段 | `editor_drawer_closing: bool` + ticket | 仅动画期间存在 |
| 抽屉宽度 | P1 固定 25%；P2 加 `settings.editor_drawer_ratio`（0.18–0.45，默认 0.25） | 与窗口宽度成比例，窗口缩放时保持比例 |
| 打开的文件 | 现有 `editors` / `active_editor` / `workspace-state.json` | 不变 |
| 启动恢复 | 恢复标签和光标，但 `editor_drawer_open = false` | 终端优先，不主动弹抽屉 |
| 切换 workspace | 收起抽屉；新 workspace 不自动弹 | 和「点侧栏 = 点底座」一致 |
| 多主机 handover | 新窗口默认收起 | 标签、光标、缓冲随状态搬走；抽屉状态不跨窗口 |
| 全屏 | `editor_fullscreen` 保持 | 抽屉隐藏，退出全屏回来 |

旧的 `settings.editor_width`（默认 580）在 P1 不再驱动抽屉；保留字段解析，
避免旧 `settings.json` 报错。P2 增加 `editor_drawer_ratio` 后，旧字段彻底废弃；
是否在 P2 做一次迁移（把非默认的 `editor_width` 换成比例）见 §14。

---

## 9. 实现落点

只列落点，不改代码。

### 9.1 布局与渲染

- [`app.rs`](../../apps/desktop/src/app.rs#L3801)：把 `editor_panel` 从横向链里拿掉，
  改为 root 级遮挡层：`row → drawer → fullscreen → dialogs`，保证 z 顺序。
- 新增 `render_editor_drawer`（替换 `render_editor_panel`）：
  - 外层裁剪容器：`absolute().top(TITLEBAR_HEIGHT).bottom(0).left(0).right(DOCK_RAIL_WIDTH)`，
    `overflow_hidden` + `justify_end`；
  - 抽屉：宽度 `editor_drawer_width(viewport)`、`rounded_l(12)`、`border_l_1`、
    `shadow(drawer_shadow(theme))`、`occlude()`，内部 `render_editor` 原样复用；
  - 打开/关闭的两条 `with_animation` 分支。
- 透明命中层（放在 shell row 的最后，宽 = 抽屉左缘）：
  `absolute().top_0().left_0().w(px(drawer_left)).h_full().occlude()
  .on_mouse_down(Left, collapse_editor_drawer)`。它不覆盖 rail，也不覆盖标题栏。
- `sync_pane_visibility` 不需要改：抽屉没有盖住整个 pane，terminal 继续出帧。
- `git_panel_visible` 在抽屉打开时可以视为「面板被盖住」：不刷新 Git；收起抽屉
  且 dock tab 是 GIT 时调用一次 `refresh_git_visible_async`。
- dock 面板 body 在抽屉完全盖住时可以跳过构建（保留 rail 与占位宽度），
  和 `covering_modal` 的省绘制思路一致；FILES/GIT/SEARCH 的模型状态不丢。

### 9.2 打开 / 收起 / 宽度

- `open_service_path`、`open_diff`、`open_commit`、`open_stash`、`replace_active_file`
  等用户可见的 open 路径调用 `reveal_editor_drawer(cx)`；
  启动恢复路径不调用。
- `collapse_editor_drawer(cx)`：收起并把 `focus_pending` 设到活动 pane；所有入口
  （命中层、rail、头部 `»`）一致，避免键盘停在一个已经卸载的编辑器 handle 上。
- [`app/settings.rs`](../../apps/desktop/src/app/settings.rs#L258)：删除
  `editor_width_max` / `editor_panel_width`，新增 `editor_drawer_width`；
  `dock_width_max` 不再减编辑器宽度（抽屉不占布局）。
- 删除 root 上的 `EditorResizeDrag` 处理（P1 无拖宽）；P2 恢复时按
  `right = viewport − DOCK_RAIL_WIDTH` 重算。

### 9.3 rail

- [`app/dock.rs`](../../apps/desktop/src/app/dock.rs#L181)：`rail_button` 上方插入
  编辑按钮（条件：`!editors.is_empty()`），active = `editor_drawer_open`，
  红点 = 任一 buffer dirty；
- `toggle_dock_tab` / `show_dock_tab` 在抽屉打开时先收起抽屉，再显示对应面板
  （不是 toggle-off，避免点 FILES 把面板关掉）；`toggle_dock_visible` 在抽屉打开时
  只收起抽屉，不改 dock 的显隐（否则会一次做两件事）；
- 抽屉打开时 FILES/SEARCH/GIT 的 active 计算加上 `&& !editor_drawer_open`。

### 9.4 动效与材质

- [`ui/motion.rs`](../../apps/desktop/src/ui/motion.rs)：若现有 `rise_in`/`fade_in`
  不够，新增一个 `slide_in_right` 辅助（仍然只读 `MotionSpec` + 闸门）。
- [`ui/material.rs`](../../apps/desktop/src/ui/material.rs)：新增 `drawer_shadow`，
  颜色只走 `theme.shadow`。

### 9.5 测试与文档

- 新纯函数 `editor_drawer_width(viewport)` 的单测：1720/1280/800/4K，以及
  `0.4 × viewport` 的下限；
- `dock_width_max` 现有单测同步更新（若采用「不再减编辑器」）；
- 手动验收见 §12；
- 文档更新：
  - [`docs/USAGE.md`](../../docs/USAGE.md#L11-L13) 第 11–13 行（现在的「编辑器在终端与
    FILES 之间展开」要改成抽屉）；
  - [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md#L127-L141) 的 UI 布局段；
  - [`CLAUDE.md`](../../CLAUDE.md) 的「Motion lives only…」与「Desktop state model /
    panels」两处，把抽屉作为唯一例外写清楚；
  - 若 P2 加 `editor_drawer_ratio`，`settings.json` 的说明和默认值测试一起更新。

---

## 10. 取舍与风险

### 10.1 抽屉盖住 dock（已选的代价）

- **好处**：右侧 1/4 完整归编辑器，视觉上真正「上一层」；pane 布局宽度不变。
- **代价**：从 FILES 换文件变成两步（收起 → 点）；FILES 的键盘操作在抽屉打开时不可用。
- **缓解**：抽屉 tab 条、`▾` 已打开文件菜单、命令面板 quick open、rail「编辑」切换；
  如果实测不可接受，切到备选 B（dock 留在抽屉左侧）。

### 10.2 点击不穿透

- **好处**：不会误触终端里 agent 的确认框；点击语义单一（只收起）。
- **代价**：抽屉打开时不能直接点终端；侧栏切 workspace 也要两步。
- **可选**：只让侧栏穿透（§14），pane 区域保持 consume。

### 10.3 diff 在 430px 下偏窄

- **好处**：不改 diff 代码，P1 风险最低；全屏和 P2 拖宽都能救。
- **代价**：长行要横向滚动；并排两侧各约 25 列。
- **后续**：P2 单列 unified，或打开 diff 时临时加宽（不推荐，破坏 25% 约定）。

### 10.4 终端右缘被盖住

- 抽屉打开时，pane 最右侧 141px（dock 打开）或 430px（dock 收起）被盖住，
  **但 PTY 宽度不变**。这是「不 reflow」的必然结果。被盖住的部分包括 pane 的
  竖向滚动条；滚轮仍可滚动，点一下底座即可看全。

### 10.5 动效约定被扩大

- 原约定是「terminal/editor/diff/list/dialog 零动效」。抽屉是**容器**动效，
  内容仍然零动效；仍然只在 `ui/motion.rs` 实现、受三个闸门控制。
  实施时同步更新 `CLAUDE.md`，避免下一个人以为可以随便加动画。

### 10.6 性能

- 抽屉和今天的编辑器面板是同一套渲染；新增成本只有：
  - 左投影（两层模糊矩形，软件渲染退化为 8px 单层）；
  - 一个透明命中层（无背景、无监听以外的绘制）；
  - 打开/关闭 140ms 的容器动画。
- dock body 在完全被盖住时跳过构建，抵消一部分成本。

### 10.7 其他

- 毛玻璃开启时，抽屉与 pane well 同用 `editor_bg` 内容平面；不要给抽屉再叠第二层
  半透明，否则文字对比度会掉。
- 多窗口：抽屉状态是窗口级，不跨窗口同步；handover 后新窗口默认收起。
- 最小窗口：`0.4 × viewport` 的下限保证底座至少露出一截；如果窗口再窄，
  建议用户用全屏编辑器。

---

## 11. 备选方案

| 方案 | 做法 | 优点 | 缺点 | 结论 |
|---|---|---|---|---|
| **A（推荐）** | 抽屉盖住 dock + pane 右缘，rail 留在最右 | 最符合「右侧 1/4 / 分层」；文件树成本可控 | 换文件两步；FILES 被盖 | 采用 |
| B | 抽屉右缘停在 dock 左侧（dock 始终可见） | 换文件仍是一步；FILES 键盘可用 | 右侧变成 dock + 抽屉两列，视觉上不是「1/4 抽屉」；抽屉 + dock 约占 44% | 如果实测两步太烦再切 |
| C | 从底部升起（bottom sheet） | 宽 diff 更舒服 | 与「从右侧展开」的需求不符；终端上下被切 | 不采用 |
| D | 保留分栏，只给宽度变化加动画 | 改动最小 | 还是挤压 pane，动画期间持续 reflow，正好是用户要解决的问题 | 不采用 |

---

## 12. 验收清单

### 12.1 布局与终端

- [ ] 1720×1000：抽屉 430，右缘 1674，rail 46 完整可见；pane 可见 995。
- [ ] 1280 / 800 宽：抽屉按公式收缩，底座至少露出一截。
- [ ] 打开/关闭抽屉，PTY 列数不变（可在 shell 里 `stty size` 前后对比），
      不出现终端 reflow、不丢输出；SSH pane 同样。
- [ ] dock 显示/隐藏仍按现有逻辑改 pane 宽度（这是布局变化），但抽屉本身不改。
- [ ] fullscreen 进入/退出后回到抽屉，尺寸和滚动位置不变。

### 12.2 交互

- [ ] 点侧栏、标签栏、pane 可见区：收起且不把点击传给下层。
- [ ] 点 rail 文件/搜索/Git：收起抽屉并显示对应面板（不是关掉面板）。
- [ ] 点 rail 编辑：打开/收起；有未保存时红点可见。
- [ ] 点抽屉头部 `»`：收起；tab 条、`▾`、正文交互正常。
- [ ] 打开文件、diff、图片、commit/stash diff：都从右滑入并聚焦编辑器。
- [ ] 关闭最后一个标签：抽屉消失，焦点回终端。
- [ ] 切换 workspace/host：收起；启动恢复不自动弹。
- [ ] Esc 行为与现状一致（清选区 → 关标签 / 退出全屏）。

### 12.3 视觉与动效

- [ ] 左缘 12px 圆角、1px 边、左投影；投影不越过 rail，不出现半截。
- [ ] 浅色主题下 1px 边与投影可见；毛玻璃开/关都不出现双层面板。
- [ ] reduced-motion / 软件渲染 / 帧预算超限：直接出现和消失。
- [ ] 抽屉内容（编辑器、diff、Markdown 预览、图片）没有任何自身动画。

### 12.4 键盘与焦点

- [ ] 打开后直接输入；`Ctrl+S`、`Ctrl+F`、IME、撤销/重做正常。
- [ ] 收起后焦点在活动 pane，终端可输入。
- [ ] 命令面板、设置、对话框仍然盖在抽屉之上；`modal_is_open` 行为不变。

### 12.5 代码与文档

- [ ] `cargo test --workspace` 绿；新宽度函数有单测。
- [ ] `cargo clippy --workspace --all-targets` 无新增告警。
- [ ] USAGE / ARCHITECTURE / CLAUDE.md 已更新；无新增颜色字面量、无新主题 key。

---

## 13. 分期

| 阶段 | 内容 | 风险 |
|---|---|---|
| **P1** | 抽屉浮层 + 固定 25% + 命中层 + rail 编辑按钮 + 打开/关闭动效 + 文档/测试 | 低；核心需求一次到位 |
| **P2** | 左缘拖宽 + `editor_drawer_ratio` 持久化；窄宽度单列 diff；侧栏点击是否穿透 | 中；主要是 diff 单列的取舍 |
| P3 | 记住每个 workspace 的抽屉开/关（默认仍关）、Esc 语义 | 低 |

P1 不做拖宽是刻意的：先验证「浮层 + 点底座收起」的手感，再决定要不要把宽度交回用户。

---

## 14. 待拍板

1. **dock 处理**：A 盖住 dock（推荐，符合 1/4）/ B 抽屉停在 dock 左侧（换文件一步）。
2. **点底座**：只收起、不穿透（推荐，防误触 TUI）/ 穿透并同时生效（侧栏可能更顺手）。
3. **diff 窄宽度**：P1 保持并排 + 全屏（推荐）/ P1 就做单列 unified。
4. **Esc**：保持现状「清选区 → 关标签」（推荐）/ 改成收起抽屉（需同时加 `Ctrl+W` 关标签）。
5. **rail 编辑按钮**：新增（推荐，抽屉收起后的一步回编辑常驻入口）/ 改用标题栏文件 chip。

我的建议是 **A + 不穿透 + P1 并排 + Esc 不变 + rail 编辑按钮**；这组选择对现有行为
改动最小，同时完整满足「右侧 1/4、分层、点底层收起、有动画」四条。
