# cobdeck-v1

CobDeck 1.0 的第一版实现：**真实**的本地终端工作区，界面全部由 gpui-kit 组件搭建，数据来自现有的 `cob-*` crate，不再使用 demo 的 mock 数据。

它和 `apps/desktop`（0.x）并存：0.x 继续作为当前发布版本，1.0 在这个 crate 里独立演进。分支 `feat/1.0-gpui-kit`。

## 运行

```powershell
.\scripts\v1-dev.ps1                 # 增量编译并启动（状态写到 target\v1-state）
.\scripts\v1-dev.ps1 -BuildOnly      # 只编译
.\scripts\v1-dev.ps1 -Release        # release 编译并启动
.\scripts\v1-dev.ps1 -NoBuild        # 启动上一次的二进制
.\scripts\v1-dev.ps1 -StateDir D:\tmp\v1  # 指定 1.0 状态目录
```

也可以直接运行 `target\debug\cobdeck-v1.exe`。状态目录默认是
`%APPDATA%\cobdeck-v1`，可用 `COBDECK_V1_STATE_DIR` 覆盖；它和 0.x 的
`.cobdeck` 完全隔离，不会改写现有安装的 `state.json` / `settings.json`。

## 第一版已经实现

| 区域 | 实现 |
|------|------|
| 终端 | 真实本地 PTY（`cob-session`），每个标签一个 shell；不可变 `Frame` 渲染（`cob-terminal-ui`）；窗口/面板尺寸变化会重新测量并 reflow |
| 输入 | 普通按键、方向键/功能键、IME 提交（走 `ElementInputHandler`）、Ctrl+Shift+V 粘贴、滚轮回滚 / alternate-screen 滚轮 |
| 工作区 | 本地目录列表，新建（输入路径）、切换、持久化到 `workspaces.json` |
| 标签页 | 新建 / 关闭 / 切换；关闭标签会结束对应 shell；进程退出后可“重新启动” |
| FILES | 真实文件树（`cob-fs`），目录懒加载、展开状态保留、点击文件用 gpui-kit `Editor` 打开 |
| SEARCH | 按文件名模糊查找（后台线程 + 取消/代际保护），点击结果打开文件 |
| GIT | 真实 `cob-git` 状态：分支、ahead/behind、改动列表、“暂存全部”、刷新 |
| 编辑器 | gpui-kit `Editor`（`EditorState` 只读模式）：行号、软换行、选区、查找、右键菜单；`syntect` 语法着色（≤64 KiB） |
| 命令面板 | gpui-kit `Input` + 可过滤命令列表，Enter 执行、Esc 关闭 |
| 设置 | gpui-kit `Settings`：深/浅主题、终端字号、界面字号；修改立即保存并应用到已打开的终端 |
| 状态栏 | 分支、工作区、标签数、终端/agent 状态 |
| 快捷键 | `Ctrl+Shift+P` 命令面板、`Ctrl+Shift+T` 新标签、`Ctrl+Shift+W` 关标签、`Ctrl+Shift+E` 右侧面板、`Ctrl+Shift+B` 侧栏、`Ctrl+Shift+O` 设置、`Ctrl+Shift+R` 刷新 |

## 组件

标题栏 `TitleBar`；侧栏 `Sidebar` / `SidebarHeader` / `SidebarGroup` / `SidebarMenu` / `SidebarMenuItem` / `SidebarFooter` / `SidebarToggleButton`；标签栏 `TabBar` / `Tab`；文件树 `Tree` / `TreeState` / `TreeItem`；列表行 `ListItem`；输入框 `Input` / `InputState`；编辑器 `Editor` / `EditorState`；按钮 `Button`；设置 `Settings` / `SettingPage` / `SettingGroup` / `SettingItem` / `SettingField`；状态栏 `StatusBar`；图标 `gpui_kit::assets::AllAssets`。

## 结构

```text
apps/desktop-v1
  src/main.rs          入口：初始化 gpui-kit、主题、快捷键、窗口
  src/app.rs           工作区 / 标签 / dock / 命令面板 / 设置 / 状态栏
  src/terminal_pane.rs 一个真实 shell：帧消费、按键、IME、滚轮、resize
  src/editor.rs        文件标签：gpui-kit `Editor` / `EditorState`（只读）
  src/palette.rs       终端 ANSI 调色板（chrome 颜色来自 gpui-kit 主题）
  src/prefs.rs         1.0 状态目录与偏好持久化
crates/cob-terminal-ui
  TerminalElement      从 apps/desktop 提取的共享终端渲染器（0.x 与 1.0 共用）
```

## 验证记录（2026-12-02）

- 窗口以 `COBDECK_V1_STATE_DIR=target\v1-state` 启动，当前目录自动成为工作区；
- 终端里执行 `echo abc123`，输出与 PowerShell 提示符正确绘制；
- FILES 中点击 `apps` 后真实列出 `desktop` / `desktop-v1` / `kit-demo`；
- 点击文件会新建编辑器标签（验证了 `Cargo.lock`、`Cargo.toml`、`CLAUDE.md`），标签数随之变化；
- `apps/desktop/src/main.rs` 等 ≤64 KiB 的源文件显示 syntect 语法着色；71 KB 的 `app.rs` 只显示文本（已知限制）；
- Git 面板显示真实分支 `feat/1.0-gpui-kit` 与改动数量。

## 尚未实现（明确的第一版边界）

- SSH / 远程窗口、多主机、端口转发；
- 分屏与 `cob-layout` 布局拖拽；
- 可编辑编辑器、diff、查找、热退备份；
- 文件内容搜索（目前只有文件名）；
- Git 提交输入框、hunk 暂存、discard；
- 工作区删除 / 分组 / 重命名、标签与会话持久化；
- 终端选区/复制、鼠标上报、滚动条、链接、终端内搜索；
- 毛玻璃背景、`FrameBudget` 降级、reduced-motion；
- 中英文切换（第一版文案为中文）；
- **>64 KiB 文件暂不显示语法着色**：gpui-kit 的 syntect 后端对超过 64 KiB 的文档走后台解析，只读编辑器不会在解析完成后重排着色；P1 修复（编辑路径或自定义同步 highlighter）。

这些是 1.0 后续阶段的工作，不影响第一版的“真实终端 + 真实工作区”闭环。阶段计划、组件对照与逐项验收标准见 [`docs/1.0-REFACTOR.md`](../../docs/1.0-REFACTOR.md)。
