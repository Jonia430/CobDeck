# CobDeck 编辑器 / Git diff：对齐 pane tab + 左侧底层暗化（v4）

![v4 分层示意](fig4-pane-overlay.png)

> **v4 修订（2026-11-18 23:51）**：在 v3 的「编辑器盖 pane 右侧、左侧留终端条」上再改两点：
>
> 1. **高度**：编辑器顶部从 64 提到 **30（标题栏下沿）**，自己的 tab 行与 pane 的
>    tab 行对齐；高度 936 → **970**。
> 2. **左侧底层**：sidebar + 终端条 + 左侧 tab 段统一 **30% 暗化 + 编辑器左投影**，
>    表示它们处于底层、不可操作；点击左侧只收起编辑器（不穿透、不切 workspace）。
>
> v1 的 25% 右侧抽屉保留在 [`README-v1-drawer.md`](README-v1-drawer.md) 供对比。

---

## 0. 结论

| 区域 | v4 处理 |
|---|---|
| 编辑器 / diff | 顶 = 标题栏下沿 30；tab 行 30–64 与 pane tab 对齐；宽 955、高 970；左缘 430、右缘贴 FILES |
| 左侧 sidebar | 与终端条一起被 **30% 暗化 + 投影**；点击只收起，不切 workspace |
| 左侧终端条 | 181px 可见；终端仍在跑，但被暗化；点击只收起 |
| 左侧 tab 段 | 181px 的终端 tab 行也在暗化层下；编辑器的 tab 行与它对齐 |
| 右侧 FILES + rail | **不变**，保持高亮、可点；点文件一步换内容 |
| 终端 PTY | 布局宽度仍 1136，不 resize、不 reflow |
| 标题栏 | 不变，保持高亮；窗口按钮可用 |

一句话：**编辑器顶到标题栏下沿、和 pane 的 tab 对齐；左侧整块（工作区/会话 + 终端条）
压暗并加投影，表示它在底层，点一下只把编辑器收起；右侧文件树照常。**

---

## 1. 判断标准

1. **pane 布局不变。** 打开/关闭编辑器不改变 pane 宽度，PTY 列数不变，不 reflow。
2. **高度够。** 编辑器顶与 pane 的 tab 行对齐（30–64），不再从 tab 行下面才开始；
   多出的 34px 给 diff 正文。
3. **底层要看得出来。** 左侧 sidebar、终端条、左侧 tab 段是底层：30% 暗化 + 编辑器
   左投影；右侧 FILES/rail/编辑器/标题栏保持高亮。
4. **点击语义单一。** 点左侧 = 只收起（不穿透、不切 workspace、不误点 TUI）；
   换文件走右侧 FILES（一步）。
5. **不新造视觉语言。** 暗化用主题的 overlay 色，投影用 `theme.shadow`；不新增主题 key、
   不新增宽度设置。

非目标：不改 diff 的 hunk 操作，不改终端契约，不动 SSH/多主机。

---

## 2. 版本关系

| 版本 | 做法 | 问题 / 结论 |
|---|---|---|
| v1 | 25% 右侧抽屉，盖住 FILES | 换文件两步；430 下 diff 太窄 |
| v2 | 覆盖整块 pane | 终端全遮住，不符合红框 |
| v3 | 盖 pane 右侧，左侧留终端条；顶部 64 | 高度矮 34；左侧没有底层感 |
| **v4** | v3 + 顶部 30（对齐 tab）+ 左侧 30% 暗化 + 投影 + 只收起 | 本版 |

---

## 3. 几何

### 3.1 数字（1720×1000，默认 sidebar 248 / dock 288 / rail 46）

| 量 | 值 | 说明 |
|---|---|---|
| 编辑器顶 | **30** | 标题栏下沿；与 pane tab 行对齐 |
| 编辑器 tab 行 | 30–64 | 与 pane 的 tab 行同一 y；右侧 pane tab 被盖住，左侧 181 的 tab 段在暗化层下 |
| 编辑器高 | **970** | 30 → 1000；比 v3 多 34 |
| 编辑器左缘 | 430 | 窗口 25% |
| 编辑器右缘 | 1385 | FILES 左侧 1px 缝 |
| 编辑器宽 | **955** | pane well 的约 84% |
| 左侧底层 | 0–430 | sidebar 248 + 1px 缝 + 终端条 181 |
| 终端条 | **181** | 红框左侧；pane 的约 16% |
| 暗化层 | 0–430 × 30–1000 | 30% overlay + 编辑器左投影 |
| pane 布局宽 | 1136 | PTY 列数不变 |
| FILES | 288 | 不变 |
| rail | 46 | 不变 |
| 并排 diff 每侧 | ≈ 440 | 955 宽下 |

> 1/4 的口径：当前按**红框位置（窗口左侧 25%）**取，终端条 181。若按 **pane 宽度 1/4**，
> 终端条 284、编辑器 852、左缘 533；只改一个比例常量，见 §9。

### 3.2 规则

```text
left_visible  = max(0.25 * viewport, sidebar_total + MIN_STRIP)  // sidebar_total 含 1px 缝
strip         = left_visible − sidebar_total
editor_left   = left_visible
editor_right  = DOCK_RAIL_WIDTH + (show_dock ? dock_width + SPLITTER_WIDTH : 0)
editor_width  = viewport − editor_left − editor_right
editor_top    = TITLEBAR_HEIGHT          // 30，不再 + TOP_BAR
editor_height = viewport_height − editor_top
```

- 默认：430 / 181 / 955 × 970。
- sidebar 收起：0–430 全是终端条，编辑器仍从 430 开始。
- dock 收起：编辑器右缘到 rail 左侧，宽度增加。
- 窗口最小 760：sidebar + dock 都开时编辑器只剩 100–200px；建议先收起 dock/sidebar
  或用全屏。这是布局下限，不是编辑器引入的。

### 3.3 顶部对齐

- 编辑器顶 = 30，自己的 tab 行（34px）正好落在 pane tab 行（30–64）上；
- 编辑器只覆盖 pane tab 行的右侧 955；左侧 181 的终端 tab 段仍露出，但在暗化层下
  （不可点、不可说？见 §4.2），和编辑器 tab 行并排对齐；
- 编辑器正文从 64 开始（tab 行下沿），比 v3 多 34px。

---

## 4. 交互

### 4.1 打开

| 触发 | 行为 |
|---|---|
| FILES / GIT / SEARCH 点文件、图片、diff、commit/stash diff | 打开（或切到）标签；编辑器从 FILES 后面滑入，焦点进编辑器 |
| 点已打开的同一文件 | 切到该标签；编辑器保持/重新展开 |
| 命令面板 quick open / 跳转 | 同上 |
| rail「编辑」按钮（已收起时） | 重新展开当前活动文件 |
| 目录树拖文件到终端 | 不打开编辑器（保持插入路径行为） |

### 4.2 收起

| 触发 | 行为 |
|---|---|
| 点左侧任意处（sidebar / 终端条 / 左侧 tab 段） | **只收起**，不穿透、不切 workspace/session；焦点回当前 pane |
| 点编辑器头部 `»` | 收起，焦点回当前 pane |
| 点 rail「编辑」 | 收起 / 展开切换 |
| 关闭最后一个标签 / 关闭全部 | 编辑器消失，焦点回终端 |
| 切换 workspace / host | 必须先收起；收起后 sidebar 才恢复可点（v4 左侧是底层） |
| 进入全屏 | 编辑器让位给全屏覆盖层；退出后回来 |
| 启动恢复 | 恢复标签和光标，但编辑器默认收起 |

- **左侧整块是命中层**：30% 暗化 + 编辑器投影，点击只收起；sidebar 的行、终端条、
  左侧 tab 段都不响应点击。这就是「底层不可点击」的语义。
- **FILES / rail / 标题栏 / 编辑器** 不受影响：FILES 点文件一步换内容，rail 切面板，
  标题栏窗口按钮照常。
- 终端条是活的（终端继续出帧），只是被暗化；点它不是操作终端，而是收起。

### 4.3 FILES 完全保留

- FILES/GIT/SEARCH 的面板、滚动位置、选中行、键盘焦点都不变；
- 编辑器打开时点另一个文件，直接换内容，不收起；
- 点 GIT 文件直接开 diff；
- rail FILES/SEARCH/GIT 仍按现有逻辑切换；
- rail「编辑」按钮 active = 编辑器打开，红点 = 有未保存 buffer。

### 4.4 终端

- pane 布局宽度保持 1136：打开/关闭编辑器不触发 resize、不 reflow；
- pane 继续出帧：左侧终端条是活的，agent 输出、prompt 继续刷新，只是被 30% 暗化；
- 编辑器盖住的右侧 955px 仍在绘制，属于 overdraw；见 §10.2；
- 侧栏 session 状态、agent 徽标照常更新。

### 4.5 焦点与键盘

- 打开：焦点进编辑器。
- 收起：焦点回当前活动 pane。
- 编辑器不是 modal：不加入 `KeyboardOwner`；命令面板、设置、全局快捷键照常。
- **Esc 保持现状**：编辑器聚焦时仍是「清选区 → 关标签」，全屏时退出全屏
  （[`app/editor/mod.rs`](../../apps/desktop/src/app/editor/mod.rs#L1077) /
  [`app/keys.rs`](../../apps/desktop/src/app/keys.rs#L643)）。收起用左侧 / `»` / rail；
  如果希望 Esc 也收起，需同时加 `Ctrl+W` 关标签，见 §12。

---

## 5. 视觉

| 元素 | 处理 |
|---|---|
| 左侧底层 | 0–430 × 30–1000 盖一层 `theme.overlay` 的 30% 透明；再叠编辑器左投影 |
| 投影 | `theme.shadow`：宽 24 + 近 6；软件渲染 8；只落在左侧接缝附近 |
| 编辑器面 | `editor_bg`（毛玻璃开启时 `glass_surface_bg`） |
| 编辑器左缘 | 1px `border`；左上/左下 12px 圆角；右缘贴 FILES 的 1px 缝 |
| 编辑器顶 | 30；上边就是标题栏下沿；不额外画线 |
| 左侧 tab 段 | 与编辑器 tab 行同高（30–64），在暗化层下；不再单独加边框 |
| FILES / rail / 标题栏 | 保持原亮度、原交互；不做暗化 |
| 遮罩范围 | 只暗化左侧底层，不暗化 FILES、rail、标题栏；不使用全窗 scrim |
| rail | 新增「编辑」按钮，active `accent_bg` + `accent`；未保存红点 `danger` |

暗化色从主题来：`ThemeSnapshot` 需要一个 `overlay_at(alpha)`（或内部 `with_alpha(palette.overlay, alpha)`）
返回 30% 的 overlay 色；不新增主题 key，不写死黑色。浅色主题下同样是柔和的深色暗化。

---

## 6. 动效

| 方向 | 时长 | 做法 |
|---|---|---|
| 打开 | 140ms | 编辑器从 FILES 后面滑入；左侧暗化层同步淡入（同一个 `enter_animation()`） |
| 关闭 | 120ms | 编辑器反向滑出；暗化层同步淡出；结束后卸载 |
| 拖 sidebar/dock | 0 | 不带动画；编辑器宽度实时跟随布局 |

- 只动容器和暗化层透明度；编辑器 / diff / 终端内容零动效。
- 沿用 [`CobDeckApp::enter_animation()`](../../apps/desktop/src/app.rs#L3143)：
  主题 motion、`reduced_motion()`、软件渲染、帧预算 P95 > 8ms 时直接出现/消失。
- 打开动画期间左侧已经被暗化层盖住，点击可以直接收起；关闭动画期间如果再点文件，
  取消 closing、递增 ticket，重新滑入。

---

## 7. 状态与持久化

| 状态 | 位置 | 规则 |
|---|---|---|
| 编辑器开/关 | `CobDeckApp::editor_overlay_open: bool` | 运行时状态，不写盘 |
| closing 阶段 | `editor_overlay_closing: bool` + ticket | 仅动画期间 |
| 左侧比例 | 常量 `EDITOR_OVERLAY_LEFT_RATIO = 0.25` | P1 固定；P2 可加设置 |
| 暗化透明度 | 常量 30% | P1 固定；可随后续主题/目检微调 |
| 打开的文件 | 现有 `editors` / `workspace-state.json` | 不变 |
| 启动恢复 | 恢复标签和光标，`editor_overlay_open = false` | 终端优先 |
| 切换 workspace | 必须先收起（左侧底层不可点） | 收起后 sidebar 才可用 |
| 多主机 handover | 新窗口默认收起 | 标签/光标/缓冲随状态搬走 |
| 全屏 | `editor_fullscreen` 保持 | 编辑器隐藏，退出后回来 |

旧的 `settings.editor_width` 保留解析但不再驱动布局；P1 不新增宽度设置。

---

## 8. 实现落点

### 8.1 布局

- [`app.rs`](../../apps/desktop/src/app.rs#L3801)：把 `editor_panel` 从横向链里拿掉；
  在 root 的 row 之后、fullscreen 之前插入：
  - **左侧命中/暗化层**（root 级）：`left = 0`、`right = viewport − editor_left`、
    `top = TITLEBAR_HEIGHT`、`bottom = 0`；背景 `overlay_at(0x4d)`；`.occlude()`；
    `on_click` → `collapse_editor_overlay`；不接收其他交互；
  - **编辑器裁剪容器**（root 级）：`left = 0`（给投影留空间）、`right = 上述 right`、
    `top = TITLEBAR_HEIGHT`、`bottom = 0`、`overflow_hidden` + `justify_end`；
    抽屉 `relative().left(px(offset))` 做滑入；面板 `width = 955`、`rounded_l(12)`、
    `border_l_1`、`shadow(drawer_shadow(theme))`、`occlude()`，内部 `render_editor` 原样复用；
  - 打开/关闭两条 `with_animation` 分支；暗化层用 `fade_in` 同步。
- **不要**改 `sync_pane_visibility`：终端条是活的，pane 必须继续出帧。
- dock 面板始终可见，不能按 v1 的「被盖住」逻辑跳过构建。
- `covering_modal` 时可以不构建编辑器/暗化层（和今天的编辑器面板一样）。

### 8.2 打开 / 收起

- `open_service_path`、`open_diff`、`open_commit`、`open_stash`、`replace_active_file`
  等用户可见 open 路径调用 `reveal_editor_overlay(cx)`；启动恢复不调用。
- `collapse_editor_overlay(cx)`：`editor_overlay_open = false`；不清 `editors`；
  焦点回活动 pane。
- 左侧命中层只收起；**不要**再给 sidebar / tab 条挂 `on_click` 收起（它们已被命中层
  盖住，v3 的「收起 + 执行」在 v4 取消）。
- 关闭最后一个标签：`editor_overlay_open = false`，焦点回终端。

### 8.3 rail / dock

- [`app/dock.rs`](../../apps/desktop/src/app/dock.rs#L181)：rail 顶部插入编辑器按钮
  （条件 `!editors.is_empty()`），active = `editor_overlay_open`，红点 = dirty；
- FILES/SEARCH/GIT 的 active 逻辑**不改**（dock 一直可见、可点）；
- `toggle_dock_tab` / `toggle_dock_visible` **不**收起编辑器；
- `dock_width_max` 不再减编辑器宽度（编辑器不占布局）。

### 8.4 设置 / 测试 / 文档

- 删除 `editor_width_max` / `editor_panel_width`；`settings.editor_width` 保留解析但不用；
- 新纯函数 `editor_overlay_bounds(viewport, sidebar, dock) -> (editor_left, strip,
  editor_width, editor_top, editor_height)` 单测：1720、1280、760、sidebar/dock 关闭、
  sidebar 很宽；
- `sync_pane_visibility` 保持原样（写一条注释说明 v4 有意不隐藏 pane）；
- 手动验收见 §11；
- 文档：[`docs/USAGE.md`](../../docs/USAGE.md#L11-L13) 第 11–13 行、
  [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md#L127-L141) UI 布局段、
  [`CLAUDE.md`](../../CLAUDE.md) 的 Motion 与 Desktop state model；
- 无新增颜色字面量、无主题 key（只加 `overlay_at` 访问器）。

---

## 9. 比例：窗口 1/4 vs pane 1/4

| 口径 | 终端条 | 编辑器左缘 | 编辑器宽 | 并排 diff 每侧 | 评价 |
|---|---|---|---|---|---|
| **窗口 1/4（当前）** | 181 | 430 | 955 | ≈ 440 | 与红框位置一致；终端条约 21 列 |
| pane 1/4 | 284 | 533 | 852 | ≈ 390 | 终端条约 33 列，编辑器窄 103 |

两种只差一个比例常量；暗化、投影、交互完全一样。

---

## 10. 取舍与风险

### 10.1 终端条被暗化

- 30% 暗化后仍能看见 prompt、agent 输出的左半，但对比度下降；
- 如果觉得太暗，20–25% 仍能表达层级；太亮又会像可操作的前台。P1 先 30%，目检后微调。

### 10.2 overdraw

- 终端继续按 1136 全宽绘制，编辑器盖住 955px；GPU 通常没问题，软件渲染多付这部分。
- P2 可评估给 pane 加「只裁剪绘制、不改布局宽度」的 clip，或降低终端条刷新；P1 先不做。

### 10.3 左侧不可点击

- v4 的左侧是命中层：点它只收起，不切 workspace/session；要切工作区必须先收起。
- 这是用户明确要的「底层不可点击」；代价是切工作区多一步，但视觉层级更清楚。

### 10.4 顶部对齐

- 编辑器覆盖 pane tab 行的右侧 955；左侧 181 的终端 tab 段仍露出，但在暗化层下；
  它和编辑器 tab 行同一 y，视觉上对齐。
- 如果希望连左侧 tab 段也一起遮掉（只留终端内容），需要把编辑器左缘做成阶梯形，
  不推荐；当前是直边 + 暗化。

### 10.5 动效约定

- 只给容器滑动 + 暗化层淡入；内容零动效；仍只在 `ui/motion.rs` 实现、受三个闸门控制；
  实施时同步更新 `CLAUDE.md`。

---

## 11. 验收

- [ ] 1720×1000：编辑器顶 30、高 970、左缘 430、宽 955；tab 行 30–64 与 pane tab 对齐。
- [ ] 左侧 0–430 有 30% 暗化 + 编辑器左投影；sidebar、终端条、左侧 tab 段都不可点。
- [ ] 点左侧任意处只收起；不切 workspace、不把点击送给终端（agent 确认框不被误点）。
- [ ] FILES 288 + rail 46 不变且高亮；点文件一步换内容；GIT 文件直接开 diff。
- [ ] 终端条在编辑期间继续刷新；pane 布局宽 1136、PTY 列数不变、不 reflow。
- [ ] rail 编辑按钮：打开/收起；未保存红点；FILES/SEARCH/GIT 仍正常切换。
- [ ] `»` 收起；关闭最后一个标签；全屏进入/退出；启动恢复不自动弹。
- [ ] 切 workspace/host 必须先收起；多主机 handover 收起。
- [ ] reduced-motion / 软件渲染 / 帧预算超限：直接出现；暗化层与编辑器同步。
- [ ] 浅色主题、毛玻璃开/关：30% overlay 暗化可见、文字可读；无新增颜色。
- [ ] `cargo test --workspace` 绿；新 bounds / 比例单测；USAGE/ARCHITECTURE/CLAUDE.md 更新。

---

## 12. 待拍板

1. **1/4 的口径**：窗口左侧 1/4（终端条 181，和红框位置一致，推荐）/ pane 宽度 1/4
   （终端条 284，编辑器 852）。
2. **暗化强度**：30%（推荐，底层感明显）/ 20–25%（终端条更清楚）。
3. **Esc**：保持现状「清选区 → 关标签」（推荐）/ 改成收起编辑器（需加 `Ctrl+W` 关标签）。

我的建议：**窗口 1/4（181）+ 30% 暗化 + 左侧只收起 + Esc 不变**。
这版 OK 的话我就按 v4 开始改代码；目前仍只动了设计文件。
