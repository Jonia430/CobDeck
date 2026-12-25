# 本地运行 gpui-kit 官方 Gallery

> **2026-12-25 更新**：CobDeck 已迁移到 `gpui-kit 1.1` + 官方 `gpui 0.3.0`；下文按
> `gpui-kit 0.11` / `gpui-fast` 记录的上游提交与 feature 命令仅供历史参考。

gpui-kit 的官方组件示例是一个原生桌面应用，入口是上游仓库的 `crates/story`。
运行后会直接打开标题为 **GPUI Component** 的窗口，不提供 localhost 或网页地址。

本仓库曾包含 CobDeck 自己拼的视觉 demo `apps/kit-demo`，它已于 2026-12-15 删除；下文仅说明如何运行上游官方 gallery。

## 推荐方式：Windows MSVC

这是 Windows 上最省事、最接近上游维护状态的构建方式。先安装：

- Rust stable MSVC 工具链；
- Visual Studio Build Tools 的“使用 C++ 的桌面开发”工作负载；
- Windows 10/11 SDK。

然后在 PowerShell 中执行：

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc

git clone https://github.com/longbridge/gpui-kit.git D:\workspace\gpui-kit
Set-Location D:\workspace\gpui-kit

# 与 gpui-kit 0.11.0 发布包对应的上游提交
git checkout e97fe438129c5e4ccab504f2e6fafd9a4e396bba
rustup override set stable-x86_64-pc-windows-msvc

# 官方 gallery；首次构建需要较长时间
cargo run --locked -p gpui-component-story
```

工作区根目录的默认成员就是 story，因此在上游仓库根目录执行 `cargo run` 也等价。

构建 release 版本：

```powershell
cargo build --locked --release -p gpui-component-story
.\target\release\gpui-component-story.exe
```

## 可选：使用 GPUI Fast

官方默认 feature 是 `tree-sitter`。如果要和 CobDeck 1.0 使用同一条 GPUI Fast 后端，
可以跳过 tree-sitter 语言包：

```powershell
cargo run --locked -p gpui-component-story `
  --no-default-features --features gpui-fast
```

需要编辑器语法高亮与完整官方默认能力时，使用不带参数的默认命令。

## 直接打开指定 Story

story 二进制接受一个可选的 story 名称。例如：

```powershell
cargo run --locked -p gpui-component-story -- button
```

名称来自 `crates/story/src/stories/` 中注册的 story。日常浏览组件时直接启动
gallery，再从左侧组件列表中选择更直观。

## 独立示例

官方仓库还提供可以单独运行的示例：

```powershell
cargo run --locked -p example-dock
cargo run --locked -p example-markdown
cargo run --locked -p example-html
cargo run --locked -p example-editor
cargo run --locked -p hello_world
cargo run --locked -p system_monitor
cargo run --locked -p window_title
```

## Windows GNU 工具链

只有必须继续使用 `x86_64-pc-windows-gnu` 时，才按本节处理。上游工作区的
`.cargo/config.toml` 主要提供 MSVC 配置；GNU 构建还需要 MinGW、`dlltool`、
可写的临时目录以及正确的 linker。

可以复用 CobDeck 仓库现有的 Windows 构建环境：

```powershell
. D:\workspace\cob-deck\scripts\env.ps1
$env:RUSTFLAGS = '-C linker=rust-lld'
$env:GPUI_FXC_PATH = 'D:\workspace\cob-deck\target\tools\fxc.exe'
Set-Location D:\workspace\gpui-kit

cargo run --locked -p gpui-component-story `
  --no-default-features --features gpui-fast
```

已知坑：

- `dlltool.exe: program not found`：PATH 中没有 MinGW，或 `DLLTOOL` 未设置。
- `Cannot create temporary file in ...\Temp`：把 `TEMP`、`TMP`、`TMPDIR` 改到项目内可写目录。
- `undefined symbol: nanosleep64`：`aws-lc` 使用了 MinGW pthread 接口，但 Rust GNU
  self-contained 库没有提供该符号。不要简单追加 `-lwinpthread`，它会与已有的
  `libpthread.a` 产生重复符号。此类环境优先切回 MSVC。
- 程序在进入 `main` 前以 `0xC0000142` 退出，且官方 `hello_world` 也同样失败：
  说明是本机官方工作区的工具链/CRT 链接组合问题，不是 gallery 组件问题。
  先切换 MSVC，再继续排查。

## 磁盘与目录建议

gpui-kit workspace 的 debug 依赖和多个 feature 组合会产生大量文件。建议：

- 把 clone 放在 `D:\workspace\gpui-kit`，不要放在 CobDeck 的 `target` 里面；
- 不要和 CobDeck 共用 `target`；
- 只构建 gallery 需要的 package，不要执行整个 workspace 的 `cargo build`；
- 使用 `--locked`，避免无意升级依赖。

若需要指定独立构建目录：

```powershell
$env:CARGO_TARGET_DIR = 'D:\workspace\gpui-kit-target'
```

## 参考入口

- 上游仓库：<https://github.com/longbridge/gpui-kit>
- Gallery 源码：`crates/story`
- Gallery 入口：`crates/story/src/main.rs`
- 组件 story：`crates/story/src/stories/`
- 官方文档：<https://gpui-kit.com>
