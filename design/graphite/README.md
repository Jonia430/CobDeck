# Graphite / 现代化暗色主题

一套中性、低彩度的暗色主题：石墨底、单一靛蓝信号色、四级底色、发丝线；chrome 默认是毛玻璃，**由系统决定用什么方式实现**，低端机在设置里一键关掉即可。
不改变布局与行为，只动 `[foundation]` / `[components]` / `[metrics]` / `[motion]` 和 `[material]` 这类显示数据。取值本身与 Windows 版本无关。

| 文件 | 用途 |
|---|---|
| `themes/graphite.toml` | 唯一主题。`[material] window_alpha = 0.72` 只是"我要毛玻璃"，怎么实现由应用按系统选 |

预览：无截图，装好后在 Settings → THEME 里切换即可（主题目录自动重载）。

## 1. 一个主题，毛玻璃按系统自适应

以前的做法是"Win10 给实心主题、Win11 给毛玻璃主题"，把平台差异塞进了配色。现在 `[material]` 只表达**意图**，实现放在 `apps/desktop/src/backdrop.rs`：

| 系统 | 实现 | 代价 |
|---|---|---|
| Windows 11 22H2+（build ≥ 22621） | DWM system backdrop：`DWMWA_SYSTEMBACKDROP_TYPE` + `DWMWA_USE_IMMERSIVE_DARK_MODE` + `DwmExtendFrameIntoClientArea(-1)`；WinUI / Tauri 用的就是这条 | 系统材质，DWM 自己维护 |
| Windows 10 1809+（build ≥ 17763） | 旧的 accent policy（`ACCENT_ENABLE_ACRYLICBLURBEHIND`，即 GPUI 原本的实现） | DWM/WARP 每帧模糊，机械盘/核显上可能掉帧 |
| macOS | GPUI 的 `NSVisualEffectView` vibrancy | 系统合成 |
| 更老的 Windows / Linux | 无 backdrop，窗口实心 | — |

应用启动时读一次 build 号（`RtlGetVersion`）决定走哪条；Win11 的 DWM 调用如果被系统拒绝（远程会话、合成被禁用），会自动退回 accent policy。`backdrop_active` 记录的是**实际生效**的结果，没生效时 chrome 自动画成实心，不会出现"开着毛玻璃却是透明的桌面"。

- `window_alpha` 只是 chrome（标题栏/侧栏/dock/rail/状态栏）的透出比例：0.72 大约是一层雾，0.60 是亮壁纸下正文还能读的极限。
- 终端和编辑器永远保持不透明；`毛玻璃终端` 打开时 pane 也半透明，但有 `Material::MIN_PANE_ALPHA = 0.86` 的下限，所以 pane 的透明度不受 0.72 影响。
- 全屏 TUI（vim/htop）和显式 SGR 背景色仍是实心。
- `毛玻璃窗口` 开关是总开关：关掉后所有主题强制实心（Win10 掉帧时的逃生口）。想更透就把 `window_alpha` 调到 0.65 / 0.60，再打开一次 Settings 即可，不用重启。

> 验证（2026-11-16，本机 Win11 25H2 build 26200 + Intel UHD）：日志出现 `backdrop: DWM system backdrop on`；同一窗口关掉 **毛玻璃窗口** 后截图对比，侧栏/标题栏平均亮度从约 (40,48,59) 降到 (19,22,28)，且放大后能看到壁纸被模糊成连续色块而不是桌面图标——说明系统 backdrop 真的在合成，不是"透明但什么都没画"。

## 2. 主题管得到 / 管不到的东西

| 能改（TOML） | 改不了（写死在代码里） |
|---|---|
| 40+ 个颜色槽（`foundation` 派生 + `components` 逐个覆盖） | 行高（26/22/18）、字号、字距 |
| 终端 16 色 ANSI、光标、前景/背景 | UI 字体：固定 `Segoe UI`（Windows 自带，无需装） |
| `meta.font_family`：**只有终端字体**可换 | 阴影曲线、浮层的 95% 不透明度与顶部高光 |
| 圆角 `radius_sm/radius_md`、`border_width` | 按钮/行/悬浮面板的层级结构 |
| 终端内缩 `terminal_padding`、滚动条宽 `scrollbar_width` | hover→pressed 的颜色过渡（GPUI 0.2.2 没有可驱动的状态机） |
| `[motion]`：命令面板/菜单的入场（`enabled` / `duration_ms` / `easing`） | 终端、编辑器、diff、列表的动效（刻意不做） |
| `[material]`：chrome 半透明 | 应用内浮层的 backdrop blur（GPUI 只能模糊窗口后的桌面） |

所以"更现代"在这个应用里只能靠四件事：**分层、颜色分工、发丝线、留白**。Graphite 就是按这四条写的。

## 3. 关键取值与理由

```toml
# 四级底色，每级只差一点（相邻对比度 1.06 / 1.08 / 1.11），叠起来才有"面"
bg = "#0a0b0e"        # 窗口底：中性近黑，不带蓝调
panel = "#101318"     # chrome：标题栏/侧栏/dock/rail/状态栏
panel_alt = "#171b21" # 抬起的 chrome：当前 tab、hover 的标题
surface = "#20242c"   # 输入类内嵌井
editor_bg = "#0c0e12" # 内容面：比 bg 亮一点，读作"一张纸"而不是"挖了个洞"

accent = "#7b8cff"    # 只给"当前"：选中/焦点/光标
selected = "#212840"  # 选中是 accent 洗色，hover 是中性提亮，两者相距 33
border_soft = "#1b1f26"  # 发丝线几乎不可见
separator = "#15181e"    # 更弱，只分隔同级区域

radius_sm = 6.0       # 按钮/输入框
radius_md = 10.0      # 卡片/对话框/命令面板
terminal_padding = 10.0  # 终端内缩，14px 字号下不贴边
scrollbar_width = 10.0   # 100% DPI 下仍能抓住
[motion] enabled = true, duration_ms = 160, easing = "spring"
```

可读性（用 `derive_palette` 的同一套 `mix()` 算过）：text/bg **16.2**、muted/bg **7.5**、muted/editor_bg **7.3**、accent/panel **6.2**、text/editor_bg **15.9**；都高于内置主题单测的门槛（text ≥ 4.0、muted ≥ 2.2、selection 与 hover 距离 > 24）。

## 4. 两条派生规则造成的坑（写别的新主题时会遇到）

1. **显式 `[terminal].ansi` 会连带改语义色**：`doc.rs` 拿显式 ANSI 的 1–6 项当 `base_ansi`，`semantic.success` 省略时取其中的绿，diff 的绿底再由 success 混出来。所以这里显式写了 `[semantic] success`，否则换终端绿会顺手改掉 diff。
2. **浅色主题的 `editor_bg` / `tab_inactive_bg` 派生方向是反的**：两者都朝 `bg` 混，暗色里"退后"，纸面配色里就变成"凹陷/抢眼"。`crates/cob-theme/themes/proof.toml` 用三个 `[components]` 覆盖修正——做亮色主题时必须照做。
3. `[syntax]` 默认 keyword 与 function 都取 accent（一个代码块三个靛蓝），这里把它们拆开：keyword 靛蓝、function 蓝、type 青、constant 紫。

## 5. 装进应用

```powershell
# 状态目录默认就在 exe 旁边：仓库里跑 dev.ps1 时是这个
copy design/graphite/themes/*.toml "target/debug/.cobdeck/themes/"

# 装好的 release 版本则是 <安装目录>/.cobdeck/themes/
# （只有程序目录不可写、例如装在 Program Files 时才回退 %APPDATA%\cobdeck\themes）
```

然后 Settings（`Ctrl+,`）→ 主题 → 选 **Graphite**。主题目录只在打开设置页时按目录指纹重载，不需要重启；下拉右侧的文件夹按钮能直接打开目录。
不想动真实目录时，用 `COBDECK_THEME_DIR=design/graphite/themes` 启动即可对比。

同一个设置页里还有三件和主题无关、但同样影响"现代感"的事：**字号**（14 是默认，13 在 125% 缩放下更紧凑）、**毛玻璃终端**（低端机/无独显时建议关）、以及 `settings.json` 里的 `sidebar_width` / `dock_width`（默认 248/288，收窄 20px 界面立刻紧凑）。

## 6. 主题目录在哪

2026-11-16 起，state 目录**默认就是 exe 旁的 `.cobdeck`**（优先级：`COBDECK_STATE_DIR` → exe 旁的 `.cobdeck` → `%APPDATA%\cobdeck` → 当前目录的 `.cobdeck`）。仓库里跑 `dev.ps1` 就是 `target\debug\.cobdeck\`，装好的版本是 `<安装目录>\.cobdeck\`；只有程序目录不可写（例如装在 `Program Files`）才回到 `%APPDATA%\cobdeck`。第一次切到这个目录时会把已有的 `%APPDATA%\cobdeck` 数据导入一次，布局与会话不会丢。

于是主题永远只跟着 state 目录走：`<state>\themes\`。判断当前窗口用的是哪一个：

```powershell
echo $env:COBDECK_STATE_DIR
Get-Item "$env:APPDATA\cobdeck\settings.json", "target\debug\.cobdeck\settings.json" |
  Select-Object FullName, LastWriteTime    # 最近被写过的那份就是它
```

把主题放进那个目录后，打开一次 Settings 就会重载（目录指纹只在打开设置页时比较），不需要重启。

## 7. 想换口味

只改一行 `[semantic] accent` 就能换整张脸的信号色，其余 40 多个槽位（选中、焦点环、光标、accent 底、accent 边框）会一起跟着走：

| accent | 观感 |
|---|---|
| `#7b8cff`（默认） | 靛蓝紫，接近 Linear/Raycast 的当下审美 |
| `#5eead4` | 薄荷青，就是内置 CobDeck 的味道 |
| `#f2b06b` | 暖琥珀，配中性灰最"桌面软件" |
| `#7cc4ff` | 天蓝，最不容易过时，也最像 Windows 自带 UI |

不建议再往霓虹/紫粉方向调：中性底色已经被压到接近黑，饱和色一旦超过 6.5 的对比度就会开始抢正文。
