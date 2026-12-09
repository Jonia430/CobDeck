# 构建、测试与发布

本文是 [README](../README.md) 中构建与验证部分的完整版本。

## 终端内核支持矩阵

libghostty-vt 是唯一默认终端内核；alacritty_terminal 只作为删除前的临时迁移逃生口。

| 目标 | 发布支持 | 开发构建 | libghostty-vt 来源 |
| --- | --- | --- | --- |
| Windows 10/11 x64 GNU | 正式支持 | 正式支持，CI 验证 | 仓库内 `vendor/libghostty-vt/1.0.1/x86_64-windows-gnu` |
| Windows x64 MSVC | 暂不支持 | 实验性，需自备兼容库 | `COBDECK_GHOSTTY_LIB_DIR` |
| Linux x86_64 | 暂不发布 | 条件支持，需自备兼容库和 GPUI 图形依赖 | `COBDECK_GHOSTTY_LIB_DIR` |
| macOS | 暂不发布 | 条件支持，需自备兼容库 | `COBDECK_GHOSTTY_LIB_DIR` |

缺少所需原生库时，构建会直接失败并打印目标三元组与配置方法，不再静默回退。
临时验证旧内核时显式设置 `COBDECK_TERM_BACKEND=alacritty`；该开关会随第 5 步删除。
`.github/workflows/terminal-kernel.yml` 在 Windows GNU 上验证 vendored Ghostty 库、
终端核心、Frame 渲染器和 session/PTY；库缺失或默认 feature 被改回 alacritty 时 CI 会失败。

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
   - 调用 `cargo build -p cobdeck-v1 --bin cobdeck-v1`；Ghostty 由 Cargo 默认 feature 启用，不再依赖脚本额外传 feature。

   脚本开发运行默认把 0.2.0 状态写到 `target\debug\.cobdeck`，日志是
   `target\debug\.cobdeck\cobdeck-v1.log`；可用 `COBDECK_V1_STATE_DIR` 或
   `COBDECK_STATE_DIR` 覆盖。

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
   cargo run -p cobdeck-v1
   ```

## 可选：给 exe 签名

```powershell
.\scripts\sign.ps1 -SelfSigned              # 开发用自签名证书（CN=CobDeck Dev）
.\scripts\sign.ps1 -Pfx .\certs\cobdeck.pfx # CA 签发的证书，会提示输入密码
.\scripts\build.ps1 -Release -Sign          # 构建后自动签 target\release\cobdeck-v1.exe
```

签名只证明“谁构建的、文件没被改过”，**不等于**能跳过 SmartScreen：SmartScreen 的信誉是另一套机制，只认受公开信任的 CA 签发、且已有下载信誉的证书（EV 证书建立信誉最快）。所以自签名证书照样会弹“Windows 已保护你的电脑”。开发机上要消掉这个提示，只能关闭 Windows 安全中心 → 应用和浏览器控制 → 基于声誉的保护里的“检查应用和文件”，或者从终端启动 exe（不经过 Explorer 的 SmartScreen 检查）。证书文件（`*.pfx`、`*.cer`、`certs/`）已在 `.gitignore` 里，私钥不要提交。

下载的 zip 解压后，exe 会继承 Mark-of-the-Web，这是“未知发布者”提示的直接来源；exe 的清单是 `asInvoker`，不会请求管理员权限。只影响本机时可以先解除锁定：

```powershell
Unblock-File .\\CobDeck.exe          # 或在资源管理器里：属性 → 解除锁定 → 确定
```

面向分发的正确做法仍然是受信任 CA 的代码签名（`-Pfx`），安装包与签名见 `docs/VSCODE-PARITY-TODO.md` 的“Windows 安装程序”。

## MSVC 工具链

MSVC 目前不是发布目标。仓库内的 libghostty-vt 静态库面向 Windows GNU x64，
不能直接用于 MSVC；只有在 `COBDECK_GHOSTTY_LIB_DIR` 提供兼容构建产物时才能尝试：

```powershell
$env:COBDECK_GHOSTTY_LIB_DIR = "C:\path\to\libghostty-vt\lib"
rustup default stable-x86_64-pc-windows-msvc
cargo run -p cobdeck-v1
```

## Linux / macOS

仓库没有为这两个平台分发 libghostty-vt。先构建兼容静态库并指定目录：

```bash
export COBDECK_GHOSTTY_LIB_DIR=/path/to/libghostty-vt/lib
cargo run -p cobdeck-v1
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

`Cargo.toml` 通过 `[patch.crates-io]` 使用 `vendor/alacritty_terminal`（0.26.0
的窄补丁，见该目录的 `PATCHES.md`）。它不是 workspace 成员，因此它的行为由
`cob-term` 的 resize/reveal 测试覆盖；升级 `alacritty_terminal` 时必须重新应用
补丁并按 `PATCHES.md` 的验证命令跑一遍。

### 真实窗口冒烟与帧预算

`scripts\smoke.ps1` 启动真实窗口、模拟鼠标键盘并截图，同时收集 `FrameBudget`
的构造耗时：

```powershell
.\scripts\smoke.ps1 -Scenario smoke   # 小仓库功能冒烟：启动、Git 面板、SEARCH
.\scripts\smoke.ps1                   # 大 fixture 帧预算基准（首次会先生成 fixture）
.\scripts\smoke.ps1 -NoBuild -Phases git,search
```

- `scripts\bench-fixture.ps1` 在 `target\bench` 生成 10 万文件树、2000 个 Git 变更、
  约 1 万行 diff 和 2 万条搜索命中；已有 fixture 会跳过，`-Clean` 强制重建。
- `scripts\ui.ps1` 是通用窗口驱动（`wait` / `shot` / `click` / `type` / `scroll` /
  `drag`），坐标是窗口内逻辑像素，按窗口 DPI 换算成物理坐标。
- `smoke.ps1` 为每个阶段使用独立状态目录 `target\smoke\state-<phase>`，通过
  `COBDECK_STATE_DIR` 隔离，不读写用户配置；截图在 `target\smoke\shots`，报告在
  `target\smoke\report.md`。
- 帧预算只统计根元素树的**构造**耗时（`COBDECK_FRAME_BUDGET=1` +
  `RUST_LOG=cobdeck=debug`）；GPUI 的 layout/paint 在应用无法计时的回调里。
- 脚本需要**交互式桌面会话**，运行期间不要操作鼠标键盘，也不要同时开着另一个
  CobDeck 窗口。
- 每次重新构建 release 后，**第一次启动**可能被 Windows Defender 实时扫描拖住几分钟
  （`Start-Process` 在进程创建前等待扫描）；不是应用卡死，等它完成后后续启动正常。

设置 `COBDECK_STATE_DIR` 会把 `state.json`、`themes/`、`cobdeck.log` / `panic.log` 全部放进该目录。
默认状态目录是 exe 旁的 `.cobdeck\`（仓库里跑就是 `target\debug\.cobdeck\`）；程序目录不可写时退回
`%APPDATA%\cobdeck\`（配置）与 `%LOCALAPPDATA%\cobdeck\`（日志）。这是自动化运行与便携部署的入口。

发布构建：

```powershell
.\scripts\build.ps1 -Release
# 产物：target\release\cobdeck-v1.exe
# 同时复制：target\release\conpty.dll、target\release\OpenConsole.exe
```

`-Release` 使用 `debug-assertions = false`：GPUI 在**构建时**编译 HLSL，并把字节码嵌入 exe，运行时不再读取 `shaders.hlsl`，也不依赖构建机的 Cargo registry 路径。`scripts/env.ps1` 会优先使用 `fxc.exe`（若 PATH 或 `GPUI_FXC_PATH` 已有），否则用 `scripts/fxc-shim.rs` 通过 Windows 自带的 `d3dcompiler_47.dll` 生成一个最小的 `target\tools\fxc.exe`；因此构建机不需要安装 Windows SDK 或 Visual Studio。

便携发布：

```powershell
.\scripts\build.ps1 -Release -Package
# target\dist\CobDeck-win64-<版本号>\CobDeck.exe
# target\dist\CobDeck-win64-<版本号>\conpty.dll
# target\dist\CobDeck-win64-<版本号>\OpenConsole.exe
# target\dist\CobDeck-win64-<版本号>.zip
```

目录名和压缩包名里的版本号取自 `Cargo.toml` 的 `[workspace.package] version`（即 `cob-brand::VERSION`），所以 `target\dist` 里可以并排放多个版本的包，重新打包同一版本时只会覆盖该版本自己的目录和 zip。

`conpty.dll` / `OpenConsole.exe` 是微软官方的 ConPTY 主机（`Microsoft.Windows.Console.ConPTY` 1.25.261109001，MIT，微软签名；见 `vendor/conpty/`）。`portable-pty` 会优先加载 exe 同目录的 `conpty.dll`。必须带这两个文件的原因：**系统内置的 ConPTY 不转发“程序隐藏光标之后的光标移动”**，而 Claude Code / Codex 这类 agent TUI 会先隐藏真实光标、再把它移到输入框插入点——用系统 ConPTY 时终端永远收不到那个位置，输入法合成文本和候选框就停在上一帧末尾（输入框最后的位置）。实测字节流：系统 ConPTY 在 `ESC[?25l` 之后不再输出 `CUP`，OpenConsole 版本会输出。`scripts/build.ps1` / `dev.ps1` 会把这两个文件复制到构建产物旁边；不使用这些脚本的裸 `cargo run` 仍会回落到系统 ConPTY（输入法锚点问题依旧存在）。

终端内核与迁移回退：

```powershell
.\scripts\build.ps1                       # 默认内核（libghostty-vt）
.\scripts\build.ps1 -Alacritty            # 旧的 alacritty_terminal 内核
.\scripts\build.ps1 -Release -Package     # 打包默认内核 + MIT 声明
.\scripts\run.ps1                         # 构建并启动（默认内核）
.\scripts\dev.ps1                         # 增量构建并启动（默认内核）
.\scripts\test.ps1                        # 整个 workspace 用默认内核跑测试
.\scripts\test.ps1 -Alacritty             # 整个 workspace 用旧后端跑测试
.\scripts\test.ps1 -Package cob-term      # 单包默认使用 Ghostty
```

`vendor/libghostty-vt/1.0.1/x86_64-windows-gnu/` 是官方预编译的 Windows GNU 静态库（MIT，`SHA256SUMS` 锁定）。`cob-term` 与 `cob-session` 的默认 feature 已经启用 Ghostty，所以裸 `cargo build/test/run` 与脚本走同一后端；发布脚本复制 `LICENSES\libghostty-vt.txt` 并在 `PORTABLE.txt` 中注明。`-Alacritty` 设置 `COBDECK_TERM_BACKEND=alacritty`，仅用于第 5 步前的迁移验证。其他目标缺少库时构建失败；通过 Zig 构建库并设置 `COBDECK_GHOSTTY_LIB_DIR` 后继续。背景与已知差距见 [LIBGHOSTTY-VT.md](LIBGHOSTTY-VT.md)、[LIBGHOSTTY-VT-TODO.md](LIBGHOSTTY-VT-TODO.md)。

`-Package` 会调用 `scripts/verify-portable.ps1` 检查导入表：只允许 Windows 10/11 自带的系统 DLL，出现 `libgcc_s_seh-1.dll`、`libstdc++-6.dll`、`libwinpthread-1.dll`、`VCRUNTIME140.dll` 等非系统依赖时直接失败；同时检查 exe 中没有泄漏 `src/platform/windows/shaders.hlsl` 构建路径。`conpty.dll` 是运行时按名字加载的（不在导入表里），由发布脚本单独复制。目标机器只需要 Windows 10/11 x64 和可用的 Direct3D 11 显卡驱动，不需要安装 VC++ 运行库、.NET、WebView2、MinGW 运行时或本项目的构建输出。可选工具只有 `git.exe`（GIT 面板）和 PowerShell/CMD（本地 shell）。

安装包：

```powershell
.\scripts\installer.ps1                  # 用 target\release\cobdeck-v1.exe 打包
.\scripts\installer.ps1 -Build -Sign     # 先 release 构建并签名
# 产物：target\dist\CobDeck-Setup-<version>-x64.exe
```

版本号**只维护一处**：`Cargo.toml` 的 `[workspace.package] version`。修改时执行：

```powershell
.\scripts\set-version.ps1 0.2.0
```

脚本会校验 SemVer，更新工作区版本并刷新 `Cargo.lock`。所有 crate 用 `version.workspace = true` 自动继承，「设置 → 关于」的 `cob_brand::VERSION` 来自编译期的 `CARGO_PKG_VERSION`，`Cargo.lock` 不要手改。`scripts/installer.ps1` 读取同一个值并通过 `/DAppVersion` 传给 Inno Setup；`installer/cobdeck.iss` 不保存任何版本字面量，直接用 ISCC 编译会报错并提示通过该脚本打包。`scripts/build.ps1 -Package` 也用同一个值命名 `target\dist\CobDeck-win64-<版本号>`。

> 当前 0.2.0 release 的 `CobDeck.exe` 约 **46 MB**（含内嵌字体、语法高亮数据、图标和 shader 字节码）；首次启动的内存占用没有重新基准测试。exe 默认未签名，SmartScreen 可能对下载副本提示；正式分发前用 `-Sign` 或受信任证书签名。
