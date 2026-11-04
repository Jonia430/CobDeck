# 构建、测试与发布

本文是 [README](../README.md) 中构建与验证部分的完整版本。

## Windows（推荐：Rust GNU，无需 Visual Studio）

需要：

1. **Rust GNU 工具链**
   ```powershell
   rustup toolchain install stable-x86_64-pc-windows-gnu
   rustup default stable-x86_64-pc-windows-gnu
   ```
2. **MinGW-w64 GCC + binutils**（`gcc.exe`、`dlltool.exe`）。安装 MSYS2 后：
   ```powershell
   C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils
   ```
   也支持绿色版目录，设置 `MINGW_PREFIX` 指向 `...\mingw64`。
3. **一键构建**
   ```powershell
   .\scripts\build.ps1 -Run
   ```
   如果执行策略阻止脚本：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1 -Run
   ```
   脚本会：
   - 把 MinGW 加入 `PATH`，设置 `CC` / `DLLTOOL`；
   - 把 `TEMP` 指到 `target\tmp`（cc-rs 在部分 Windows 账户下会拒绝写用户 Temp）；
   - 把 `libktmw32.a` 复制进 Rust GNU sysroot（GPUI 依赖的 `windows` crate 需要它）；
   - 调用 `cargo build -p cobdeck`。

   运行日志默认写到 `%LOCALAPPDATA%\cobdeck\cobdeck.log`。

   **改代码后快速看效果**：用 `dev.ps1`，它复用同一套环境，直接 `cargo run`（只重编改动过的 crate，不会整包重来）：
   ```powershell
   .\scripts\dev.ps1               # 编译变化的部分并启动
   .\scripts\dev.ps1 -NoBuild      # 不编译，直接启动上一次生成的 exe（改的是配置/数据时用）
   .\scripts\dev.ps1 -Watch        # 保存即重编重启动（需要 cargo install cargo-watch）
   .\scripts\dev.ps1 -Release      # 用 release 构建
   ```
   Rust 是提前编译的，没有“解释执行”模式，所以改源码必然要重新编译；但增量编译只重编改动的 crate 再链接，不需要单独“先构建 exe、再手动运行”。

   或者手动（PowerShell）：
   ```powershell
   $env:PATH = "C:\msys64\mingw64\bin;$env:PATH"
   $env:CC = "gcc"
   $env:DLLTOOL = "dlltool"
   $env:TEMP = "$PWD\target\tmp"; $env:TMP = $env:TEMP
   cargo run -p cobdeck
   ```

## 可选：给 exe 签名

```powershell
.\scripts\sign.ps1 -SelfSigned              # 开发用自签名证书（CN=CobDeck Dev）
.\scripts\sign.ps1 -Pfx .\certs\cobdeck.pfx # CA 签发的证书，会提示输入密码
.\scripts\build.ps1 -Release -Sign          # 构建后自动签 target\release\cobdeck.exe
```

签名只证明“谁构建的、文件没被改过”，**不等于**能跳过 SmartScreen：SmartScreen 的信誉是另一套机制，只认受公开信任的 CA 签发、且已有下载信誉的证书（EV 证书建立信誉最快）。所以自签名证书照样会弹“Windows 已保护你的电脑”。开发机上要消掉这个提示，只能关闭 Windows 安全中心 → 应用和浏览器控制 → 基于声誉的保护里的“检查应用和文件”，或者从终端启动 exe（不经过 Explorer 的 SmartScreen 检查）。证书文件（`*.pfx`、`*.cer`、`certs/`）已在 `.gitignore` 里，私钥不要提交。

> 当前 release 的 `cobdeck.exe` 约 **43 MB**（含内嵌字体、Starship 和图标）；首次启动的内存占用没有重新基准测试。

## MSVC 工具链

安装 Visual Studio Build Tools 的 “Desktop development with C++” 后：

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo run -p cobdeck
```

MSVC 路径不需要 `dlltool`、`libktmw32` 补丁和 MinGW 环境；`scripts/build.ps1` 检测到 MSVC 时会跳过这些步骤。

## Linux / macOS

```bash
cargo run -p cobdeck
```

- Linux 需要 X11/Wayland 开发库与显卡驱动（GPUI 的 Linux 后端）；
- `apps/desktop/Cargo.toml` 会为 Linux 显式启用 GPUI 的 `x11` / `wayland` features；
- 锁文件把 `libc` 固定在 **0.2.189**：gpui 的 `gpui_http_client → zed-async-tar → xattr 0.2.3` 仍引用 Linux 上从 0.2.190 起被移除的 `ENOATTR`。在 xattr 升级前不要执行 `cargo update` 把它升上去；
- 内存较小的机器编译 gpui 时建议 `CARGO_BUILD_JOBS=1 CARGO_PROFILE_DEV_DEBUG=0 cargo build -p cobdeck`，否则单个 `rustc` 进程可能被 OOM Killer 终止；
- macOS 需要 Xcode Command Line Tools；
- 本地 PTY 使用系统 PTY，SSH 逻辑与 Windows 相同。

## 测试

```bash
# 终端核心：基本输出、reflow、快速输出 + 连续 resize 不重复
cargo test -p cob-term

# SSH：进程内 ruSSH server，真实走 TCP / host key / 公钥认证 / PTY / shell / 字节回显
cargo test -p cob-ssh --test ssh_e2e

# 最近工作区 + 已保存 SSH 会话：容量/去重、IP 显示、DPAPI 加密落盘
cargo test -p cob-connections -p cob-secret

# 全部
cargo test --workspace
```

终端核心的两个关键测试：

- `reflow_keeps_content_exactly_once`：300 行编号内容，连续 80→31→120→72 列 resize，每个编号恰好出现一次；
- `interleaved_resize_during_flood_never_duplicates`：8 个不同宽度，每轮 80 行输出后立即 resize，640 个编号全部恰好一次。

发布构建：

```powershell
.\scripts\build.ps1 -Release
# 产物：target\release\cobdeck.exe
```

`profile.release` 目前仍保留 `debug-assertions = true`，GPUI 会走运行时 HLSL 编译，并从**构建机的 Cargo registry 绝对路径**读取 `shaders.hlsl`；因此 `target/release/cobdeck.exe` 不能直接复制到没有该路径的机器，否则会报 `Error creating DirectWriteTextSystem`。正式分发应把 `debug-assertions` 改成 `false`，在构建机安装 Windows SDK 的 `fxc.exe`（或设置 `GPUI_FXC_PATH`），让 shader 在构建时嵌入 exe；临时 shader 补丁和安装程序待办见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md)。
