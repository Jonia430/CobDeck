<div align="center">
  <img src="docs/icon.png" width="96" alt="CobDeck Logo">

  <h1>CobDeck</h1>

  <p><strong>用 GPUI 打造的原生终端工作台，专为 Agent CLI 设计</strong></p>

  <p>简体中文 · <a href="README.en.md">English</a></p>

  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-2ea44f.svg" alt="License: MIT"></a>
    <img src="https://img.shields.io/badge/Rust-native-ce422b.svg" alt="Rust">
    <img src="https://img.shields.io/badge/GPUI-0.11-6f42c1.svg" alt="GPUI">
    <img src="https://img.shields.io/badge/libghostty--vt-1.0.1-2ea44f.svg" alt="libghostty-vt">
    <img src="https://img.shields.io/badge/SSH%20%2F%20SFTP-native-0969da.svg" alt="SSH / SFTP">
  </p>

  <p>
    <a href="#核心优势">核心优势</a> ·
    <a href="#终端模型">终端模型</a> ·
    <a href="#技术栈">技术栈</a> ·
    <a href="#构建与运行">构建与运行</a> ·
    <a href="#使用">使用</a> ·
    <a href="#文档">文档</a>
  </p>
</div>

一个窗口管理多个工作区，支持 Agent 状态跟踪、终端分屏、文件与 Git 管理，并可切换到 SSH 模式连接多台远程主机。

本地通过 PTY 运行，远程通过 SSH 直连；文件、Git、搜索、编辑器和 Agent 检测在远程与本地保持一致，无需部署服务端。产品定位与架构取舍见 [docs/PRODUCT.md](docs/PRODUCT.md)，最初的需求梳理见 [docs/PRD.md](docs/PRD.md)（历史文档）。

<p align="center">
  <a href="docs/overview.png">
    <img src="docs/overview.png" width="100%" alt="CobDeck 界面概览">
  </a>
</p>

## 核心优势

- **轻量原生**：单一 Rust 进程，无 Node、Electron、浏览器或 WebView；GPU 加速，终端内核为 libghostty-vt。
- **Agent 对话与终端**　点击标签栏的机器人图标新建对话，可在窗格右上角分屏、打开 CLI 或关闭当前窗格。在「设置 → Agent → 默认对话 Agent」中指定新对话使用的程序，默认按列表顺序选择当前主机上首个已安装且支持对话的 Agent。
- **稳定的终端输出**　每个终端会话使用一个 `Terminal`，界面只渲染完整快照帧。输出、输入和窗口缩放事件在同一队列中依次处理。
- **Agent 状态追踪**：按进程树归属识别 Agent，结合屏幕清单与 OSC 判断工作、等待确认、空闲、出错等状态并显示状态灯；内置适配 Claude Code、Codex、Gemini CLI、OpenCode、Cursor Agent、Amp 等，可注册自定义 Agent。
- **多工作区与分屏**：tabs、递归分屏、窗格缩放与交换、侧栏分组与拖拽排序；布局与会话可随工作区恢复。FILES / GIT 中的文件可直接拖入终端，将路径插入 shell 或 Agent 输入行。
- **多 SSH 连接**：原生 SSH / SFTP，支持多主机窗口同时连接多台远程 Linux 主机；本地与远程窗口严格分离，known_hosts 校验，凭据经 DPAPI 加密保存。
- **文件编辑与预览**　编辑器支持语法着色、自动保存、查找替换和 Markdown 预览（`Ctrl+Shift+V`）。
- **Git 分栏对比**　在 GIT 的「更改」中打开文本文件，可直接编辑右栏工作区文件，点击折叠行查看上下文。保存后，中间的 `+` 暂存该块，`−` 确认后丢弃该块。在已暂存视图，`−` 取消暂存。「提交」旁的下拉菜单提供抓取、快进拉取、推送、储藏和工作树操作。
- **外观**　新安装默认使用深色「潮汐」，已有的主题选择会保留。到「设置 → 外观 → 主题」可预览 14 套工作区配色，也可切换到浅色「海盐」。支持中英双语界面。[查看实机截图](design/tide/README.md)

## 终端模型

- 一个会话一个 actor 线程，独占 VT 状态；UI 只消费完整快照帧，不解析 ANSI、不重放字节。
- 输出与 resize 共用一个有序队列：先处理已到达输出，再 reflow，最后通知 PTY / SSH。
- 帧发布 latest-wins，中间帧可丢；字节不丢、不重放。详见 [架构](docs/ARCHITECTURE.md)、[resize](docs/RESIZE.md)。

## 技术栈

| 层 | 实现 |
| --- | --- |
| UI | gpui-kit 1.1 / 官方 gpui 0.3.0 |
| 终端内核 | libghostty-vt 1.0.1 |
| PTY / SSH | portable-pty 0.9 / russh 0.64 |
| 异步 | Tokio |

## 构建与运行

Windows 推荐 Rust GNU：

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils
.\scripts\build.ps1 -Run      # 或 scripts\dev.ps1
```

发布 0.2.3：`.\scripts\build.ps1 -Release -Package`，产物为 `target\dist\CobDeck-win64-0.2.3.zip`。依赖与平台要求见 [docs/BUILD.md](docs/BUILD.md)。

测试：`cargo test --workspace`；`scripts/test.ps1` 还会执行 crate 边界检查。

## 使用

`Ctrl+B c` 新建 tab，`Ctrl+B %` / `Ctrl+B "` 分屏，`Ctrl+Shift+P` 命令面板，`Ctrl+,` 设置。SSH 入口位于工作区 `+` 菜单、空白处右键及命令面板。完整功能与快捷键见 [docs/USAGE.md](docs/USAGE.md)。

仓库地址：[GitHub](https://github.com/Jonia430/CobDeck) · [Gitee](https://gitee.com/jonia430/cob-deck)。设置页可从两个更新源检查更新并切换。

## 已知边界

ProxyJump、编辑器选择较基础；远程 pane 目录来自周期探测，可能滞后几秒；远程删除不可恢复。完整列表见 [docs/LIMITATIONS.md](docs/LIMITATIONS.md)。

## 路线图

见 [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md)，包括编辑器选择、ProxyJump / 端口转发、持久会话（[docs/SESSION-SERVER.md](docs/SESSION-SERVER.md)）、Linux 包与自动更新。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/USAGE.md](docs/USAGE.md) | 功能、快捷键与鼠标行为 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | crate 边界、数据流与线程模型 |
| [docs/BUILD.md](docs/BUILD.md) | 依赖、构建、测试与发布 |
| [docs/AGENT-STATUS.md](docs/AGENT-STATUS.md) | Agent 进程归属与状态判定 |
| [docs/LIMITATIONS.md](docs/LIMITATIONS.md) | 已知限制 |

## License

MIT，见 [LICENSE](LICENSE)。
