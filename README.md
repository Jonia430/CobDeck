# CobDeck

> 原生、GPU 加速的终端工作台：本地 shell，或直接 SSH 到远程 Linux 上的 AI Agent。每个会话只有一个终端状态机，AI 输出再快、窗口随便拖，也不会重复或错乱。

产品目标见 [docs/PRD.md](docs/PRD.md)，产品意图与架构取舍见 [docs/PRODUCT.md](docs/PRODUCT.md)。

![CobDeck](docs/overview.png)

## 特性

- **终端**：单一原生 Rust 进程，无 Node、浏览器或 WebView；每个会话只有一个 `Terminal`，UI 只渲染完整快照帧，输出与 resize 同队列，帧可丢、字节不丢。
- **工作区**：tabs、递归分屏、窗格缩放/交换；左侧工作区与会话列表，支持分组、拖拽排序与状态灯。
- **SSH**：本地与远程永不混用；SSH 打开远程窗口，多主机窗口默认开启，也可把主机移到新窗口而不中断会话。
- **编辑与文件**：FILES / SEARCH / GIT 跟随工作区后端；编辑器抽屉、语法着色、自动保存、Markdown 预览、行内 diff 暂存。
- **Agent**：按进程树归属，状态来自可热重载的 TOML 屏幕清单与 OSC 7501/133，不采集 token 或工具调用历史。
- **外观**：默认 Dusk，内置 12 套主题；Windows 毛玻璃；中英双语。

## 技术栈

| 层 | 现在 |
| --- | --- |
| UI | gpui-fast 0.1.19（Zed GPUI fork） |
| 终端内核 | libghostty-vt（默认；alacritty 仅作临时迁移回退） |
| PTY / SSH | portable-pty 0.9 / russh 0.64 |
| 异步 | Tokio |

## 终端模型

- 一个会话一个 actor 线程，只有它持有 VT 状态；UI 只接收完整快照帧，从不解析 ANSI、从不重放字节；
- resize 和输出进入同一个有序队列：先消化已到达的输出，再 reflow，最后通知 PTY/SSH；
- 帧发布 latest-wins，中间帧可丢，字节不丢不重放。

详见 [架构](docs/ARCHITECTURE.md)、[resize](docs/RESIZE.md)。

## 构建与运行

Windows 推荐 Rust GNU：

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils
.\scripts\build.ps1 -Run      # 或 scripts\dev.ps1
```

发布 0.2.0（gpui-kit 壳）：`.\scripts\build.ps1 -Release -Package`，产物在 `target\dist\CobDeck-win64-0.2.0.zip`；平台支持矩阵、Ghostty 原生库要求与完整依赖见 [docs/BUILD.md](docs/BUILD.md)。

测试：`cargo test --workspace`（`scripts/test.ps1` 还会跑 crate 边界检查）。

## 源码仓库

- [GitHub 仓库](https://github.com/Jonia430/CobDeck)
- [Gitee 仓库](https://gitee.com/jonia430/cob-deck)

设置页的“检查更新”可以从 GitHub 或 Gitee 检索最新版本，并可在两种更新源之间切换。

## 使用

完整功能与快捷键见 [docs/USAGE.md](docs/USAGE.md)：`Ctrl+B c` 新建 tab，`Ctrl+B %` / `Ctrl+B "` 分屏，`Ctrl+Shift+P` 命令面板，`Ctrl+,` 设置；SSH 入口在工作区 `+` 菜单、空白处右键和命令面板。

## 当前边界

完整列表见 [docs/LIMITATIONS.md](docs/LIMITATIONS.md)：编辑器选择仍较基础；远程 tab/分屏布局和 pane 目录会恢复（目录来自周期探测，可能滞后几秒）；ProxyJump / `Match` 未支持；SSH 不支持 SSH Agent；远程删除不可恢复；SFTP 批量上传/下载入口已移除。

## 路线图

见 [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md)；下一步包括编辑器选择、ProxyJump / 端口转发、持久会话（[docs/SESSION-SERVER.md](docs/SESSION-SERVER.md)）、Linux 包与自动更新。FILES 路径索引与超大仓库策略见 [docs/FILE-INDEX-PLAN.md](docs/FILE-INDEX-PLAN.md)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/USAGE.md](docs/USAGE.md) | 完整功能、快捷键与鼠标行为 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | crate 边界、会话数据流、SSH 与线程模型 |
| [docs/BUILD.md](docs/BUILD.md) | 依赖、脚本、测试、签名与发布 |
| [docs/AGENT-STATUS.md](docs/AGENT-STATUS.md) | 进程归属、远程探测与状态判定 |
| [docs/LIMITATIONS.md](docs/LIMITATIONS.md) | 已知限制与未实现项 |

## License

MIT，见 [LICENSE](LICENSE)。
