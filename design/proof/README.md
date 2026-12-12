# 校样 / Proof

CobDeck 的一套明暗双主题，加一张按真实尺寸做的界面样张。

- **Paper**：纸、墨、蓝铅笔（位置）、朱砂（破坏）。暖白纸面、近黑墨色、1px 线、2/3px 圆角。
- **Ink**：同一张纸的夜版。暖黑（不是蓝黑）、骨白字、同一支蓝铅笔。

![Paper](preview-paper.png)
![Ink](preview-ink.png)

| 文件 | 用途 |
|---|---|
| [`index.html`](index.html) | 可交互样张：PAPER / INK 切换、命令面板。`?theme=ink`、`?palette=1` 可直接打开某个状态 |
| [`proof.toml`](../../crates/cob-theme/themes/proof.toml) | 亮色主题，已作为内置主题编进 `cob-theme` |
| [`ink.toml`](../../crates/cob-theme/themes/ink.toml) | 暗色主题，已作为内置主题编进 `cob-theme` |

---

## 1. 先看方法：主题系统到底管什么

读的是 `crates/cob-theme` + `apps/desktop/src/theme.rs` + `docs/THEMING.md`。结论压缩成四句：

1. **主题是数据**：`foundation` 七个必填色 → `derive_palette()` 用一个 `mix()` 算出 40 多个槽位；`semantic` 五个色、`components` 39 个槽可以逐项覆盖；`metrics` 只有五项（两个圆角、描边、终端内缩、滚动条）；`terminal` 的 16 色 ANSI 可以整体接管。
2. **内核不认识主题**：`cob-term-core` / `cob-session` 只收 `Palette`，`ThemeSnapshot` 是渲染层的一次性快照，`revision` 变化才推给终端 actor。
3. **交互样式只在 kit**：行、按钮、弹层、标签页都只有一份实现，feature 传语义（`RowState`、`Tone`），不传颜色。
4. **主题管不到的地方**：行高（26 / 22 / 18）、字号（14 / 12）、字距、字体族（只有终端字体可换）、阴影曲线（`ui/material.rs` 固定）。所以"好看"不能靠主题换字体、换尺寸，只能靠颜色分工、底色分层、1px 线和留白。

### 检查中发现的三件事

**(a) 亮色主题的两个派生方向是反的。**
`editor_bg = mix(bg, panel, .75)`（[lib.rs:224](../../crates/cob-theme/src/lib.rs)）和 `tab_inactive_bg = mix(panel, bg, .55)`（[lib.rs:233](../../crates/cob-theme/src/lib.rs)）都是"朝 `bg` 混"。在暗色里 `bg` 更暗，所以编辑器和未选中 tab 会退后；到了纸面上 `bg` 更亮，编辑器反而比面板更暗（像挖下去的洞），未选中 tab 比 tab 栏更亮（比选中的还抢眼）。`proof.toml` 用三个 component 覆盖修正（[proof.toml:25-36](../../crates/cob-theme/themes/proof.toml)）。这是派生规则默认按暗色写造成的，值得在 `derive.rs` 里按 `scheme` 分叉。

**(b) 显式 ANSI 会顺手改掉语义色和 diff。**
`doc.rs` 在解析时用显式 `[terminal].ansi` 的第 1–6 项作为 `base_ansi`，`semantic.success` 省略时取其中的绿，diff 底色再由 success/danger 混出来。也就是说：换终端的绿，diff 的绿会跟着变。设计主题时要知道这条耦合。

**(c) 排版不在主题里。**
样张里"WORKSPACE / FILES"这类小标签用了 10px + 0.14em 字距，这是它比现在的应用更"印刷"的主要原因；应用里是 12px、零字距。要 1:1 落地，得在 `ui/kit/` 加一个 label 样式（约 3 行），不是在主题里加字段。

---

## 2. 为什么默认界面有"AI 味"

不是紫色渐变。CobDeck 的默认（P8：`#0a0e14` 蓝黑 + `#5eead4` 玉青 + 5/8px 圆角 + 磨砂浮层）已经避开了玻璃拟态那一套，但它仍然是**这一代 AI 工具的统一制服**：蓝黑底、薄荷青、圆角盒子、用阴影和模糊做层级。Cursor / Warp / Linear / Raycast 都在这个区间里。

真正的"AI 味"是**没有做决定**：

- accent 一色多用：选中、焦点、主按钮、链接、成功、品牌，全是一个青绿色，颜色不承担语义；
- 层级靠圆角、阴影、低密度，而不是靠规则线、底色和字重；
- 每个区域都是一个圆角盒子，盒子之间靠描边和留白分开，界面像"组件拼起来的"。

## 3. 反向的做法

参照物从产品外面找：**印刷校样**。这个应用本来就是读、改、比对文本的，校样是它最自然的工作隐喻。

规则只有五条：

1. **只有两笔颜色有工作**：蓝铅笔 = 你在这里（选中、焦点、当前、光标）；朱砂 = 这一下会删东西（错误、破坏性动作、未跟踪文件）。其余全部是纸和墨。
2. **不做装饰**：没有渐变、发光、玻璃、圆角卡片；浮层只有一枚柔和的投影（`material.rs` 本来就只允许这一处）。
3. **层级用底色和线**：纸（`bg`）→ 纸板（`panel`）→ 墨面（`editor_bg`），一条 1px 线就是边界；选中是 2px 左边条 + 一层冷灰，不是圆角胶囊。
4. **圆角收到 2/3px**，接近裁切过的纸；按钮、输入框、弹层用同一组半径。
5. **字体不动**：应用只随包一个等宽字体，那就用字号、字重、大小写和字距做层级，不假装能换字体。

## 4. 样张里什么是真的

- 窗口 1400×860，尺寸取自代码：标题栏 30、状态栏 26、rail 46、行高 26、编辑器行高 18、侧栏 240、dock 276。
- 样张里的每一个颜色都由页面里的 JS 用和 `derive_palette` 一样的公式从 foundation 算出来，再叠加 TOML 里的覆盖项——所以样张和主题文件不会漂移。
- 两个主题已经作为**纯数据内置主题**编进二进制（`BUILTIN_SOURCES`，没有 `Theme` 枚举变体），`cob-theme` 单测全绿；Proof 的 text/bg 对比度 15.4、muted 5.0、accent/panel 6.1，Ink 分别是 14.1 / 5.5 / 7.9。
- 为了容纳纯数据内置主题，`every_builtin_toml_resolves` 从“数量必须等于 `Theme::ALL`”放宽成“旧的 9 个 key 都在 + id 唯一”；可读性单测改成遍历 `builtins()`，所以这 11 个内置主题都被同一组门槛检查。

**主题能直接做到的**：全部颜色（含 ANSI、diff、选中、tab）、圆角、1px 描边、终端内缩、滚动条宽度。

**需要两三行代码的**（样张里有、应用里暂时没有）：

1. 小标签 10px + 字距（现在 12px、零字距）；
2. rail 激活项的 2px 内条（如果现在用的是整块底色）；
3. 状态栏左侧的 4px 实心点（标记当前会话存活）。

内置主题已经落在 `crates/cob-theme/themes/` 并在 `BUILTIN_SOURCES` 注册；这个目录只剩样张和说明，不再保留主题副本，避免两份文件漂移。

## 5. 在应用里看

不用复制文件：Settings → THEME，**BUILT-IN** 分组里直接选 **Proof** 或 **Ink**。它们是 `ThemeId` 里的 `"proof"` / `"ink"`，和 `cobdeck`、`tokyo-night` 一样会被写进 `settings.json`。

## 6. 已知取舍

- 亮色终端不是所有人都能长时间看；纸色偏暖，低对比屏幕上会更黄。
- 亮色主题的 ANSI 白（`#b3ada0`）对比度只有 1.98:1，只适合铺底；正文一律用墨色（ANSI 0/8），主题文件里没有假装它可读。
- Ink 的 diff 底色压到了 9% 左右：默认 15% 在暖黑上偏重，像圣诞树。
- 样张是 HTML，不是 GPUI 渲染；像素级的字距、行高和真实窗口会有 1px 级差异。
