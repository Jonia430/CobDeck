# CobDeck

> 原生、GPU 加速的终端工作台：本地 shell，或直接 SSH 到远程 Linux 上的 AI Agent。每个会话只有一个终端状态机，AI 输出再快、窗口随便拖，也不会重复或错乱。

产品目标见 [docs/PRD.md](docs/PRD.md)，已确认的产品意图与架构取舍见 [docs/PRODUCT.md](docs/PRODUCT.md)。

![CobDeck overview](docs/overview.png)

## 特性

- 单一原生 Rust 进程，无 Node、浏览器或 WebView 运行时；
- 本地 PTY 与 SSH 共用同一套终端内核；一个窗口只属于本地或远程（不混用），远程窗口绑定一台主机，多主机窗口默认开启；
- tabs、递归分屏、文件树、编辑器、全文搜索、Git 与 Agent 状态。

## 技术栈

| 层 | 现在 | 说明 |
| --- | --- | --- |
| 语言 | Rust 2024 | 单一原生进程 |
| UI | [gpui-fast](https://gpui.rs) 0.1.19 | Zed GPUI 的 fork（Longbridge 维护）；Windows 走 Direct3D 11 / DirectWrite |
| 终端内核 | `libghostty-vt`（默认）/ `alacritty_terminal` 0.26（回退） | VT 解析、网格、scrollback、**resize reflow**；无 vendored 库的目标或 `-Alacritty` 构建回退 alacritty |
| 本地 PTY | `portable-pty` 0.9 | Windows ConPTY / Unix PTY |
| SSH | `russh` 0.64（ring） | 纯 Rust SSH，PTY + shell + resize；known_hosts 校验 |
| 异步 | Tokio | SSH 连接与通道任务 |

## 终端模型

- **一个会话一个 actor 线程**，只有它持有 VT 状态；UI 只接收**完整快照帧**，从不解析 ANSI、从不重放字节；
- resize 和输出进入**同一个有序队列**：先消化已到达的输出，再对网格做 reflow，最后通知 PTY/SSH；
- 帧发布是 latest-wins，快速输出时中间帧可以丢弃，但字节永远不会被丢弃或重放。

详见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)、[docs/RESIZE.md](docs/RESIZE.md)；主题边界见 [docs/THEMING.md](docs/THEMING.md)；gpui-fast 的采用原因、验证与回滚见 [docs/GPUI-FAST.md](docs/GPUI-FAST.md)。

## 构建与运行

Windows 推荐 Rust GNU（无需 Visual Studio）：

```powershell
# Rust GNU 工具链
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu

# MinGW-w64 GCC + binutils（MSYS2）
C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils

# 构建并运行
.\scripts\build.ps1 -Run
```

脚本会准备 MinGW 环境、`TEMP`、`libktmw32.a` 和构建期的 GPUI shader 编译器；日常改代码用 `scripts/dev.ps1`。MSVC、签名与手动命令见 [docs/BUILD.md](docs/BUILD.md)。

### 发布给其他电脑

```powershell
.\scripts\build.ps1 -Release
# target\release\cobdeck.exe：单文件，可直接复制运行

.\scripts\build.ps1 -Release -Package
# target\dist\CobDeck-win64-<版本号>\ 和同名 .zip
```

release 在构建时把 GPUI 的 HLSL 编译成字节码嵌入 exe，只导入 Windows 10/11 自带的系统 DLL，不需要安装 VC++ 运行库、.NET、WebView2 或 MinGW 运行时；可选依赖只有 `git.exe`（GIT 面板）和系统自带的 PowerShell/CMD。`-Package` 会检查导入表并生成带说明文件的便携目录/ZIP。

### Linux / macOS

```bash
cargo run -p cobdeck
```

Linux 需要 X11/Wayland 开发库与显卡驱动；环境细节与小内存机器的编译参数见 [docs/BUILD.md](docs/BUILD.md)。

### 测试

```bash
cargo test --workspace
```

reflow / flood 回归测试验证每次 resize 后每个编号恰好出现一次；测试分类与发布构建见 [docs/BUILD.md](docs/BUILD.md)。

## 使用

完整功能与快捷键见 [docs/USAGE.md](docs/USAGE.md)。常用入口：

- 启动恢复上次窗口/工作区；`+` 或 `Ctrl+B c` 新建 tab，`Ctrl+B %` / `"` 左右/上下分屏；
- 工作区 `+` 菜单、空白处右键或命令面板的 **SSH 连接…**，连接后新开绑定该主机的远程窗口；
- 右侧 **FILES / SEARCH / GIT** 跟随活动窗格，本地与远程一致；编辑器自动保存，支持 Markdown 预览、查找替换、并排 diff 与图片查看；
- Agent 状态来自进程归属、可热重载的 TOML 屏幕清单与 OSC 7501/133，不采集 token 或工具调用历史；
- `Ctrl+,` 打开设置：语言、主题、终端/界面字号、快捷键与 Agent。

## 当前边界

完整列表见 [docs/LIMITATIONS.md](docs/LIMITATIONS.md)：编辑器选择等编辑细节、远程布局不会逐窗格恢复、非 Windows 平台的密码保存、ProxyJump 与 `Match` 块、远程 `.gitignore`、安装包与自动更新。

## 路线图

近期执行清单以 [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md) 的 P0–P8 为准；长期路线：

1. **编辑器体验**：鼠标 / Shift 选择的完善与自动滚动；Markdown 预览与编辑器组件复用的评估见 [docs/GPUI-KIT.md](docs/GPUI-KIT.md)。
2. **工作台细节**：可视化 known_hosts、OneKey 管理、更多 Agent 元数据。
3. **远程增强**：ProxyJump、多跳、端口转发。
4. **发布**：Windows 安装包、Linux 包、自动更新、CI 矩阵。
5. **终端内核**：`libghostty-vt` 已是默认内核，alacritty 作为回退，后续跟进上游版本（见 [docs/LIBGHOSTTY-VT-TODO.md](docs/LIBGHOSTTY-VT-TODO.md)）。

## License

MIT，见 [LICENSE](LICENSE)。
