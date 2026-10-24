# T05 · 触摸、键盘、响应式与可访问性

- **优先级**：P1
- **依赖**：无
- **建议并行**：第一波，Agent E
- **主要文件**：`src/styles.css`、`src/components/TabStrip.tsx`、`src/components/TerminalPane.tsx`、`src/components/Menu.tsx`、`src/components/Sidebar.tsx`
- **共享文件**：`styles.css`（新增前缀 class，不要大改旧样式）

## 背景

上一版为了界面干净，把 tab 的编辑/关闭按钮和窗格的 `...` 都移到了右键菜单。这带来一个明确回归：

- 触摸屏没有右键；
- 只用键盘的用户无法稳定打开 tab/窗格菜单；
- 小屏幕下侧栏、右侧 dock、分屏空间不足；
- 很多图标按钮只有 `title`，没有 `aria-label` / 可见焦点。

## 目标

在不恢复常驻「编辑/关闭/...」按钮的前提下，让所有操作可达：

1. **触摸**：
   - tab 长按（约 500ms）打开同一右键菜单；
   - 窗格标题长按打开窗格菜单；
   - 触摸设备上可显示一个仅在触摸时出现的「更多」热区（不是桌面常驻按钮）；
   - 菜单项足够大（至少 40px 高）。
2. **键盘**：
   - `F2` 重命名当前 tab / 当前窗格（按焦点或 active pane）；
   - `Shift+F10` / 菜单键打开上下文菜单；
   - `Escape` 关闭菜单并把焦点还给原元素；
   - 菜单支持上下键 + Enter。
3. **响应式**：
   - `<900px` 时侧栏默认折叠成 rail；
   - 右侧 dock 在小屏变成覆盖层或可关闭；
   - 编辑器全屏在窄屏默认全宽；
   - tab 横向滚动，不换行。
4. **可访问性**：
   - 所有 icon-only 按钮加 `aria-label`；
   - 菜单使用 `role="menu"` / `menuitem`，焦点陷阱不锁死整个页面；
   - 状态点不只靠颜色，旁边有文字或 `aria-label`；
   - 焦点轮廓可见，支持 `prefers-reduced-motion`。

## 不做

- 不做完整移动端 App；
- 不引入组件库；
- 不恢复桌面端常驻的 tab 关闭/编辑按钮（保持上一轮设计）；
- 不改终端交互模型。

## 验收标准

- [ ] 手机尺寸（375×812）下可以重命名/关闭 tab、重命名/关闭窗格；
- [ ] 长按不会触发浏览器选择文本或终端粘贴菜单冲突；
- [ ] 只用键盘可以完成：切换 tab、打开菜单、重命名、关闭；
- [ ] 菜单打开后焦点在菜单内，Esc 关闭后焦点返回；
- [ ] 侧栏/dock/编辑器在 375/768/1280 三个宽度下不重叠；
- [ ] `prefers-reduced-motion` 下动画关闭；
- [ ] axe 或人工检查无严重 contrast/name 问题；
- [ ] `pnpm typecheck`、`pnpm build` 通过。

## 测试

- Playwright：
  - `hasTouch: true` 上下文，长按 tab 打开菜单；
  - 键盘 `F2` 重命名；
  - 375px 截图检查布局；
  - `Shift+F10` 打开菜单。
- 手动：Windows 触摸板/触屏（如果有）、浏览器缩放 200%。

## 风险

- 长按与终端文本选择冲突：只在 tab/窗格标题区域启用长按，不在 xterm 内容区。
- 触摸「更多」热区可能影响视觉；默认只在 `@media (pointer: coarse)` 显示。
- 不要用 `onContextMenu` 的 `preventDefault` 阻塞浏览器无障碍菜单。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T05-touch-a11y.md。
当前 tab/窗格的编辑/关闭/重命名只在右键菜单里，触摸和键盘不可达；不要恢复桌面端常驻按钮。
实现长按菜单、F2/Shift+F10、菜单键盘导航、焦点返回；小屏侧栏/dock/编辑器响应式；补 aria-label 和 reduced-motion。
用 Playwright 的 hasTouch 上下文验证长按，375px 截图检查布局。
运行 typecheck/build，并给出人工无障碍检查结果。
```
