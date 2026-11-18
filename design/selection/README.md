# 列表选中态：去掉左侧「月牙」，改成中性平涂

> 现在工作区行、会话行选中时左边那道 2px 的强调色弧，是 `kit::row` 的
> **2px accent 左边框被 4px 圆角切出来**的，不是刻意的设计。去掉它，选中改用中性填充：
> 平涂、无边框、颜色不再借用强调色。一次改 `kit::row`，侧栏和 FILES/GIT/SEARCH/SSH 选择器
> 一起变。

![现在 vs 改后](fig1-selection.png)

---

## 1. 问题在哪

`apps/desktop/src/ui/kit/row.rs` 的选中态是三件事叠出来的：

| 现在 | 值 | 观感 |
|---|---|---|
| 左边框 | `border_l(2px)`，选中时 `theme.accent` | 2px 的边被 4px 圆角切成一段弧——就是那个「月牙」 |
| 底色 | `theme.selected` = `mix(panel, accent, 0.18)` | 青绿色洗底，和状态点抢同一套色相 |
| 字重 | `MEDIUM` | 没问题，保留 |

两个副作用：

1. 2px 边框在 26px 行高 + 4px 圆角上，两端各被吃掉 4px，看起来像贴了一片不完整的月牙；
2. 强调色同时表示「选中」「在跑」「焦点」「主按钮」，同一屏里出现三四次同色，反而谁都不突出。

## 2. 方案 A（推荐）：中性平涂，无左标记

| | 改后 |
|---|---|
| 选中底色 | `theme.hover_strong` = `mix(panel, text, 0.105)` ≈ `#272e39` |
| 左边框 | **删除**（`SELECTION_BAR` 常量、`border_l`、透明占位一起删） |
| 悬停 | `theme.hover`（0.055）不变 |
| 文字 | 选中 `theme.text`，未选中 `theme.text_secondary`；字重 `MEDIUM` 保留 |
| 几何 | 行高 26、圆角 4、左右内缩 4、内边距 10 —— 全都不动 |

为什么这样更「现代」：

- 选中是**位置**信息，用亮度表达就够了；强调色留给状态点、焦点环和主按钮，一屏里不会到处是青色。
- 平涂 + 小圆角是 VS Code / Zed / Linear 这一代列表的通用做法，没有渐变、没有发光、没有左侧装饰条。
- `hover_strong` 本来就是「更强的悬停」那一档，一个持续存在的选中行用它语义正好，也不需要新增主题 token。

对比度：选中底 `#272e39` 上的正文 `#e4e9f0` ≈ 11:1；未选中行（`panel` 底）与选中行之间是 10.5% 的白度差，
鼠标停在相邻行（`hover` 5.5%）时，选中仍然更亮一档，不会读成「另一行只是被 hover 了」。

## 3. 备选 B：保留色相，去掉边框

如果舍不得那点青色：底色换成 `theme.accent_bg_dim` = `mix(panel, accent, 0.08)`，同样**不加**左边框。

- 好处：仍和中性灰的 hover 拉开色相；
- 代价：侧栏一屏里「青色洗底 + 青色状态点 + 青色胶囊」还是三层同色，这也是当前观感偏「重」的原因之一。

**建议 A**；B 只作为「如果觉得全灰太素」的备选，而且要在深浅两个主题上各看一眼。

## 4. 影响面

`kit::row` 是唯一实现，FILES / GIT / SEARCH / SSH 选择器 / 侧栏工作区 / 会话列表全部共用：

- 改了以后**所有列表一起变**，这正是不想要「侧栏一个样子、文件树另一个样子」的做法；
- **不动**：编辑器 tab 的 active（`kit::tabs`，仍用 `theme.selected`）、图标栏的 active
  （`kit::button`）、find / 终端里的命中高亮——它们不是「列表行」，语义不同；
- 键盘光标：`RowProps` 目前没有独立的 cursor 态，之后加的话直接复用这个选中视觉，不需要第二套样式。

## 5. 实现（一个文件）

`apps/desktop/src/ui/kit/row.rs`：

1. 删掉 `SELECTION_BAR` 常量、`bar` 变量、`.border_l(...)` / `.border_color(...)`；
2. 选中分支的 `.bg(rgb(selected))` 改成 `.bg(rgb(theme.hover_strong))`（或方案 B 的
   `theme.accent_bg_dim`）；
3. 更新文件头注释（「selection is an accent wash」那句要改）；
4. 其他文件不动：`theme.selected` 仍被 tabs / 图标栏 / find 使用，语义不变。

测试：`cargo test --workspace`（`interaction_styling_lives_in_kit` 扫的是 `app/**` 里的
`.hover(`/`cursor_pointer()`，改动在 kit 内部，不受影响）。

## 6. 验收

- [ ] 侧栏：选中工作区行 / 选中会话行都是平涂，左侧没有弧线、没有色条；
- [ ] 鼠标在相邻行上悬停时，仍能一眼分出「选中」和「悬停」；
- [ ] FILES / GIT / SEARCH / SSH 选择器的选中行与侧栏一致；
- [ ] 深色、浅色两个主题各扫一遍（浅色下 `hover_strong` 是可读的灰，不会糊成一片）；
- [ ] 强调色只剩：状态点、待处理胶囊、焦点环、主按钮。
