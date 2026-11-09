# Glide / 现代主题

![Glide](preview.png)

![命令面板](preview-palette.png)

石墨底、一根长春花色信号、7/12px 圆角、180ms 弹簧入场。目标不是复刻某个产品，而是把"前端那种顺滑"拆成主题能控制的部分：低对比的分层、只给"当前"用的强调色、95% 不透明 + 顶部 1px 高光的浮层、成组的圆角。

| 文件 | 用途 |
|---|---|
| [`index.html`](index.html) | 可交互样张；`?palette=1` 直接打开命令面板 |
| [`glass.html`](glass.html) | 浏览器里的 Acrylic 演示（含应用内浮层虚化，这一层应用做不到） |
| [`themes/glide.toml`](themes/glide.toml) | 主题文件；`file:glide`，含 `[material] window_alpha = 0.72` |
| [`preview.png`](preview.png) / [`preview-palette.png`](preview-palette.png) | 整窗预览 |

## 毛玻璃：现在是真窗口行为

![Glide Glass](preview-glass.png)

`[material]` 已经进了主题格式，Glide 声明 `window_alpha = 0.72`；Settings → General 里有 **毛玻璃窗口** 开关（默认开）。实际行为：

- 只有 chrome（titlebar / sidebar / dock / rail / statusbar / 工作区 tab 条）透出系统背景，终端和编辑器保持不透明——正文对比度不依赖壁纸。
- Windows 走 GPUI 的 `WindowBackgroundAppearance::Blurred`（内部 `ACCENT_ENABLE_ACRYLICBLURBEHIND`），macOS 走 `NSVisualEffectView`；Linux 保持实心。切换开关不重启。
- 应用内浮层的 backdrop blur 仍然没有：GPUI 只能模糊窗口后面的桌面，不能模糊自己的内容。所以 `glass.html` 里"命令面板后面内容虚化"仍是浏览器演示，`preview-glass.png` 也不是应用截图。
- Win10 按版本自动关闭还没做（Acrylic 在 1803–21H2 掉帧），先靠开关。

真实窗口截图在 `target/glass-window.png`（开）和 `target/glass-off.png`（关），只做本地验证，不进仓库。

## 先说清楚：主题管不到"丝滑"

这个仓库的动效边界写死在 [THEMING.md](../../docs/THEMING.md) 里（P6、§7 "未做"）：

- **能做**：命令面板、右键菜单、对话框遮罩/卡片的**入场**，由主题的 `[motion]` 控制（`enabled` / `duration_ms` / `easing`）。
- **做不了**：hover / pressed 的颜色过渡（GPUI 0.2.2 的 hover 样式即时生效，没有可驱动的状态机）、对话框出场、tab 指示条滑动、滚动惯性。
- **刻意不做**：终端、编辑器、diff、列表的动效。

所以这个主题把 `[motion]` 设成 `180ms / spring`，这是应用里真实生效的部分；样张里的 hover 过渡和命令面板弹入动画由浏览器演示，不是应用截图。想真的丝滑，得改 GPUI 交互层，不是加主题字段。

## 主题里到底改了什么

```toml
accent = "#8f8fff"    # 长春花：只用于选中 / 焦点 / 当前 / 光标
danger = "#ff6b81"    # 粉红偏冷，和 accent 不撞
radius_sm = 7.0       # 按钮、输入框、rail
radius_md = 12.0      # 工作区行、对话框、命令面板
terminal_padding = 8  # 终端内缩
[motion] 180ms spring
[material] 0.72       # 毛玻璃开关打开时，chrome 的透出比例
```

- `selected`（accent 18% 混合）和 `hover`（中性 5.5%）的 RGB 距离约 33，选中不会读成"更 hover 一点"。
- text/bg 18.0、muted 7.2、accent/panel 6.8，全部高于内置主题的门槛。
- 列表行的 4px 圆角是 `ui/kit/row.rs` 的常量，主题改不了；所以样张里行是 4px，按钮/弹层是 7/12。

## 装进应用看

```powershell
copy design\glide\themes\glide.toml $env:APPDATA\cobdeck\themes\
```

Settings → THEME → USER → **Glide**；**毛玻璃窗口**开关在主题下面，默认开，关掉就回到实心窗口。也可以用 `COBDECK_THEME_DIR` 指向 `design\glide\themes` 做对比。

它还没有注册成内置主题；要的话和 Proof / Ink 一样，在 `BUILTIN_SOURCES` 里加一行就行（再加一个 `key`）。

## 已知取舍

- 比 Proof 更"产品化"，也更接近当下的 devtool 审美；如果不想要这种既视感，可以再往冷灰收、把强调色降一档。
- 只做了暗色。同一套语言做亮色（`Glide Day`）是改 foundation 的事，没做。
- 样张是 HTML，不是 GPUI 渲染；行圆角、hover 过渡和真实窗口会有差异，差异点都列在上面了。
