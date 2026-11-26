# CobDeck

> 原生、GPU 加速的终端工作台：本地 shell，或直接 SSH 到远程 Linux 上的 AI Agent。每个会话只有一个终端状态机，AI 输出再快、窗口随便拖，也不会重复或错乱。

产品目标见 [docs/PRD.md](docs/PRD.md)，已确认的产品意图与架构取舍见 [docs/PRODUCT.md](docs/PRODUCT.md)。

![CobDeck overview](docs/overview.png)

## 特性

- 单一原生 Rust 进程，无 Node、浏览器或 WebView 运行时；
- 本地 PTY 与 SSH 共用同一套终端内核；一个窗口只属于本地或远程（不混用），远程窗口默认绑定一台主机，开启多主机窗口后可以同时持有几台；
- tabs、递归分屏、文件树、编辑器、全文搜索、Git 与 Agent 状态；
- 终端核心单写者 actor：UI 只消费完整帧快照，resize 有序 reflow，字节不丢失、不重放。

## 技术栈

| 层 | 现在 | 说明 |
| --- | --- | --- |
| 语言 | Rust 2024 | 单一原生进程，无 Node、无浏览器运行时 |
| UI | [GPUI](https://gpui.rs) 0.2.2 | GPU 渲染（Windows 走 Direct3D 11 / DirectWrite），原生窗口、键盘与 IME 基础 |
| 终端内核 | `alacritty_terminal` 0.26 | VT 解析、网格、scrollback、**resize reflow** |
| 本地 PTY | `portable-pty` 0.9 | Windows ConPTY / Unix PTY |
| SSH | `russh` 0.64（ring） | 纯 Rust SSH，PTY + shell + resize；known_hosts 校验 |
| 异步 | Tokio | SSH 连接与通道任务 |
| 测试 | `cargo test` | 终端 reflow / 快速输出 + resize 压测；SSH 端到端回环 |

## 终端模型

- **一个会话一个 actor 线程**，只有它持有 VT 状态；
- UI 只接收**完整快照帧**，从不解析 ANSI、从不重放字节；
- resize 和输出进入**同一个有序队列**：先消化已到达的输出，再对网格做 reflow，最后通知 PTY/SSH；
- 帧发布是 latest-wins，快速输出时中间帧可以被丢弃，但字节永远不会被丢弃或重放。

详见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 与 [docs/RESIZE.md](docs/RESIZE.md)；主题与显示层的边界、自定义主题方案见 [docs/THEMING.md](docs/THEMING.md)。

## 目录结构

```text
CobDeck/
├── apps/desktop/   # 原生应用入口与全部 UI
├── crates/         # 终端、会话、SSH、文件、Git、搜索等独立 crate
├── docs/           # 产品、架构、构建、使用与限制
├── scripts/        # Windows 构建/运行/测试/签名脚本
└── Cargo.toml      # workspace
```

crate 之间的职责边界见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。GUI 框架使用 `gpui-fast`（0.1.19）：采用原因、验证状态、官方版本的备份分支与回滚步骤见 [docs/GPUI-FAST.md](docs/GPUI-FAST.md)。

## 构建与运行

### Windows（推荐：Rust GNU，无需 Visual Studio）

1. 安装 Rust GNU 工具链：

   ```powershell
   rustup toolchain install stable-x86_64-pc-windows-gnu
   rustup default stable-x86_64-pc-windows-gnu
   ```

2. 安装 MinGW-w64 GCC + binutils（MSYS2）：

   ```powershell
   C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils
   ```

3. 构建并运行：

   ```powershell
   .\scripts\build.ps1 -Run
   ```

脚本会准备 MinGW 环境、`TEMP`、`libktmw32.a` 和构建期的 GPUI shader 编译器；`-Release` 构建单文件 release，日常改代码用 `scripts/dev.ps1`。MSVC、签名、手动命令与完整测试方式见 [docs/BUILD.md](docs/BUILD.md)。

### 发布给其他电脑

```powershell
.\scripts\build.ps1 -Release
# target\release\cobdeck.exe：单文件，可直接复制运行

.\scripts\build.ps1 -Release -Package
# target\dist\CobDeck-win64-<版本号>\ 和 CobDeck-win64-<版本号>.zip
```

release 在构建时就把 GPUI 的 HLSL 编译成字节码嵌入 exe，不再读取构建机的 Cargo registry；exe 只导入 Windows 10/11 自带的系统 DLL，不需要安装 VC++ 运行库、.NET、WebView2 或 MinGW 运行时。`-Package` 会检查导入表并生成带说明文件的便携目录/ZIP。可选依赖只有 `git.exe`（GIT 面板）和系统自带的 PowerShell/CMD（本地 shell）。

### Linux / macOS

```bash
cargo run -p cobdeck
```

Linux 需要 X11/Wayland 开发库与显卡驱动；环境细节与小内存机器的编译参数见 [docs/BUILD.md](docs/BUILD.md)。

## 使用

完整功能与快捷键见 [docs/USAGE.md](docs/USAGE.md)。常用入口：

- 启动后恢复上次窗口/工作区；`+` 或 `Ctrl+B c` 新建 tab，`Ctrl+B %` / `"` 左右/上下分屏；
- 工作区 `+` 菜单 / 空白处右键的 **SSH 连接…**（或命令面板）连接远程主机，连接后新开一个绑定该主机的远程窗口；
- 右侧 **FILES / SEARCH / GIT** 跟随活动窗格，在本地与远程之间切换；
- 编辑器自动保存，支持 Markdown 预览、查找替换、并排 diff 与图片查看；
- Agent 状态来自进程归属、可热重载的 TOML 屏幕清单与 OSC 7501/133，不采集 token 或工具调用历史；
- `Ctrl+,` 打开设置：语言、主题、终端字号、界面字号、快捷键与 Agent。

## 验证

```bash
cargo test --workspace
```

终端核心的 reflow / flood 回归测试会验证每次 resize 后每个编号恰好出现一次；测试分类、单测命令与发布构建见 [docs/BUILD.md](docs/BUILD.md)。

## 当前边界

完整列表见 [docs/LIMITATIONS.md](docs/LIMITATIONS.md)。主要包括：IME 预编辑、远程布局逐窗格恢复、非 Windows 平台的密码保存、ProxyJump / `~/.ssh/config`、远程 `.gitignore`、安装包与自动更新。

## 路线图

> 近期执行清单以 [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md) 的 P0–P8 为准；下面是更长期的产品路线图。

1. **P1 终端体验**：IME、字体缩放、可配置快捷键、编辑器选择与自动滚动。
2. **P2 工作台细节**：可视化 known_hosts、OneKey 管理、更多 Agent 元数据。
3. **P3 远程增强**：ProxyJump、多跳、端口转发。
4. **P4 发布**：Windows 安装包、Linux 包、自动更新、CI 矩阵。
5. **可选内核升级**：把 `alacritty_terminal` 换成 Ghostty 的 `libghostty-vt`（Windows 预编译静态库不需要 Zig），可行性、收益、风险与分阶段计划见 [docs/LIBGHOSTTY-VT.md](docs/LIBGHOSTTY-VT.md)。

## License

MIT，见 [LICENSE](LICENSE)。
