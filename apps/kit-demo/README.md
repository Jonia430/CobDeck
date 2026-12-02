# cobdeck-kit-demo

1.0 UI 原型：用 gpui-kit（`gpui-base` / `gpui-component`）现有组件拼出 CobDeck 主界面，用于 KIT-5 的效果评估。

这是一个**视觉 demo**，数据全部是 mock：没有 PTY/SSH、没有编辑器与 diff、没有真实文件与 Git 操作。它只验证「全部使用组件库」时的观感与交互方式，`apps/desktop` 不受影响。

## 运行

Windows GNU 需要仓库的构建环境（MinGW / `CC` / `DLLTOOL`）：

```powershell
powershell -ExecutionPolicy Bypass -Command ". ./scripts/env.ps1; cargo run -p cobdeck-kit-demo"
```

推荐使用专用脚本；它复用仓库的 MinGW / `CC` / `DLLTOOL` / `TEMP` 环境：

```powershell
.\scripts\kit-dev.ps1              # 增量编译并启动
.\scripts\kit-dev.ps1 -BuildOnly   # 只编译，不打开窗口
.\scripts\kit-dev.ps1 -Release     # release 编译并启动
.\scripts\kit-dev.ps1 -NoBuild     # 直接启动上一次的二进制
.\scripts\kit-dev.ps1 -Watch       # 保存后重新编译并启动（需 cargo-watch）
```

默认产物是 `target\debug\cobdeck-kit-demo.exe`，release 产物是
`target\release\cobdeck-kit-demo.exe`。

## 覆盖的组件

| 区域 | 组件 |
|------|------|
| 标题栏 | `TitleBar`（品牌 + 原生窗口按钮） |
| 工作区侧栏 | `Sidebar` / `SidebarHeader` / `SidebarGroup` / `SidebarMenu` / `SidebarMenuItem` / `SidebarFooter` / `SidebarToggleButton` |
| 标签栏 | `TabBar`（folder 变体）+ `Button` |
| 终端区 | 自绘 mock 终端内容（等宽字体 + ANSI 风格配色） |
| FILES | `Tree` / `TreeState` / `TreeItem` + `ListItem` |
| SEARCH | `Input` / `InputState` + 结果行 |
| GIT | 虚拟化 `List` / `ListState` / `ListDelegate` |
| 状态栏 | `StatusBar` |
| 命令面板 / 设置 | 应用视图内的绝对定位浮层：`Input`、`Button`、`Settings` / `SettingPage` / `SettingGroup` / `SettingItem`、`SettingField::{switch,dropdown,number_input}` |
| 主题 | `Theme::change(ThemeMode::Light | Dark)` |

## 实测注意点（2026-12-02）

- **版本**：`gpui-kit 0.11` 依赖 `gpui-fast ^0.1.19`，与仓库的 `=0.1.19` pin 一致；`0.12` 要求 `0.1.20`，暂不可用。
- **Root 弹层**：最小探针 `src/bin/dialog_probe.rs`（`cargo run -p cobdeck-kit-demo --bin dialog_probe`）在默认窗口选项 / `TitleBar::window_options()` / 明暗主题下都能正常显示 `open_dialog` 和含 `Settings` 的对话框，说明组件本身可用。demo 最初「`has_active_dialog == true` 但不可见」的现象无法在探针中复现，不能归因于 gpui-fast 不兼容；demo 使用应用内浮层只是不依赖该路径。
- **TitleBar 点击**：Windows 上 `TitleBar` 的子元素落在非客户区，按钮收不到客户端点击。1.0 决定**不在标题栏放应用按钮**，标题栏只保留品牌与系统窗口控制，因此不构成阻塞；需要按钮时放在客户端区域（demo 放在标签栏右侧）。
- **图标**：必须注册 `gpui_kit::assets::AllAssets`。默认 `Assets` 只含组件默认子集，`Command` / `Sun` / `Server` / `Bot` 等全量图标会不可见。
- **Settings**：只有 `Settings` 是可渲染入口，`SettingPage` / `SettingGroup` 的 render 是 crate 内部；页面数据走 `SettingField` + 一个 `Global` 状态。`Settings` 必须放在 Dialog / 浮层 / 页面里，不能单独挂。
- **Tab**：设置 `.icon()` 后 `label` 不会渲染（0.11 的实现二选一），需要图标 + 文字时用 `.prefix(Icon)`。

详细背景见 `docs/GPUI-KIT.md` 的 KIT-5。
