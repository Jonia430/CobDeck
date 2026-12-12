# 1.0 主题包

每个 `*.json` 是一个内置主题，`apps/desktop-v1/build.rs` 在构建时把它们全部嵌入，
因此**新增主题只需要加一个数据文件**，不用改代码。解析、校验和应用在
`src/theme.rs`。

## 结构

```json
{
  "id": "dawn",
  "name": "Dawn",
  "name_zh": "晨雾",
  "order": 10,
  "chrome": { "...gpui-kit ThemeConfig..." },
  "terminal": { "...终端调色板..." }
}
```

- `id`：持久化在 `prefs.json` 的稳定标识，不能重复。
- `name` / `name_zh`：英文与中文显示名；主题名是数据，不走 `locales/ui.yml`。
- `order`：目录顺序，数字越小越靠前；新安装的默认主题由 `src/theme.rs` 的
  `DEFAULT_THEME_ID` 决定，目前是 `dawn`（晨雾）。
- `icon`（可选）：FILES 树里文件/文件夹图标的颜色；不写则跟随 `primary`。
  主色很亮（如霓虹绿）时用它指定一个更沉的强调色。
- `chrome`：gpui-kit `ThemeConfig`。`mode` 为 `dark` 或 `light`；`colors` 使用
  gpui-kit 的点号键（如 `sidebar.background`、`tab.active.foreground`）。
- `terminal`：`ansi` 必须正好 16 项；`foreground`、`background`、`cursor`、
  `dim_foreground`、`selection` 必填，`dim_background` 可选（默认同
  `background`）。终端色必须是 6 位不透明十六进制，选择背景会直接画到网格上。

## 新增主题

1. 复制一个现有 JSON，改 `id`、名称、`order` 和颜色。
2. `chrome.colors` 至少覆盖测试
   `theme::tests::every_theme_defines_the_tokens_the_shell_paints` 列出的键，否则组件会回退到
   gpui-kit 的默认中性色。
3. 重新构建后，应用会自动出现在设置页和标题栏的循环切换里。

`theme::tests` 还会检查文字对比度（正文 ≥ 7、弱化文字与主按钮 ≥ 3）、ANSI 是否
16 色、id 是否唯一。新增主题导致测试失败时，先改数据，不要放宽测试。
