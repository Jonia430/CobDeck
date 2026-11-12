# 无 GPU 虚拟机：构建 CobDeck 并把帧成本砍半（2026-11-12）

日期：2026-11-12
机器：Windows Server 2019（Hyper-V 虚拟机，`Microsoft Hyper-V Video` / WARP，i5-13600KF 2C4T，4 GB 内存，2560×1374 桌面 / 150% 缩放）
范围：构建链路打通 + 无 GPU 路径的逐帧成本测量与修复
结论：同一台机器、同一份代码、同样的 6 万行终端洪水，**帧间隔 67.9 ms → 38–42 ms（约 15 fps → 25 fps），洪水期 CPU 386% → 289%**。根因不是"画得多"，而是 GPUI 每帧整窗重绘 + WARP 逐像素光栅化，而场景里有两整层"把整窗又刷了一遍同一种颜色"的过量绘制。

---

## 0. 先决条件：这台机器上原本构建不了

初次检查的结果：

- 没有 Rust、没有 Visual Studio / MSVC、没有 MSYS2 / MinGW；
- **Schannel 完全不能用**：`curl.exe`、WinHTTP、.NET `Invoke-WebRequest`、`SslStream` 全部失败，`AcquireCredentialsHandle` 返回 `SEC_E_NO_CREDENTIALS`。这意味着 rustup（reqwest + native-tls）、cargo（libcurl + schannel）、`git https://` 都无法工作；
- 纯 HTTP 与 TCP:443 是通的，TLS 握手在服务端也正常（Python 的 OpenSSL 能完成 TLS 1.3），只是本机 Schannel 客户端凭据链坏了。证书链本身是真实的（GlobalSign / Sectigo），不是中间人。

因此构建链路是"用 Python 的 OpenSSL 把 HTTPS 搬到本机 HTTP"：

| 组件 | 位置 | 作用 |
| --- | --- | --- |
| `.tooling/mirror.py` | 本机（`/.tooling` 已在 `.gitignore`） | 监听 `127.0.0.1:8899`，把 `/dist`、`/rustup`、`/index`、`/dl` 四个前缀代理到中科大镜像（回退 `static.rust-lang.org` / `index.crates.io`），大文件按 1 MiB `Range` 分块断点续传。rustup 用 `RUSTUP_DIST_SERVER`、cargo 用 `source.crates-io.replace-with` 指过来 |
| `.tooling/fetch.py` | 同上 | 分块可续传下载器（链路会长时间停滞，普通单次下载必然超时） |
| `.tooling/mingw/w64devkit` | 同上 | 便携 MinGW-w64（GCC 16.2 + binutils + `windres` + `libktmw32.a`），`MINGW_PREFIX` 指向它即可被 `scripts/env.ps1` 识别 |
| `.tooling/cob-build.ps1` | 同上 | 设置 `CARGO_HOME` / `RUSTUP_HOME` / `MINGW_PREFIX` / `PATH`，再转调仓库里原有的 `scripts/build.ps1` |

安装结果：`rustc 1.99.1`、GNU host（`stable-x86_64-pc-windows-gnu` + `rust-mingw`，可用 `.cargo/config.toml` 里的 `rust-lld`）。首次 `cargo build -p cobdeck`（debug，`CARGO_BUILD_JOBS=2`、`CARGO_PROFILE_DEV_DEBUG=0`）约 **11 分钟**，增量改动 15 秒–2 分钟。

```powershell
# 本机唯一的构建入口
powershell -ExecutionPolicy Bypass -File .\.tooling\cob-build.ps1            # debug
powershell -ExecutionPolicy Bypass -File .\.tooling\cob-build.ps1 -Release   # release
```

> 这些脚本是**这台机器**的引导工具，不属于产品；换一台有正常 TLS / 已装 Rust 的机器仍然用 `scripts/build.ps1`。

---

## 1. 为什么"不流畅"：测量

### 1.1 度量手段

- 应用自带 `COBDECK_FRAME_BUDGET=1` + `RUST_LOG=cobdeck=debug`：每 300 帧输出 `frame budget: render avg …; frame interval avg …; ui cpu avg …`，另有终端绘制计时；
- 为定位到"哪一遍绘制/哪一层像素"，临时在 GPUI 的 D3D11 渲染器里加了三类探针（**已全部还原**，`gpui` 源码在取用后与上游一致）：每个 batch 的 `present` 耗时、场景统计（quad 数量、总覆盖面积 = 窗口的多少倍、最大 quad 的 bounds/颜色）、以及"跳过某类图元"的开关。场景统计的关键在于：**WARP 的成本正比于"被混合的像素数"，所以用"覆盖面积 / 窗口面积"这个无量纲倍数就能给每帧定价**；
- `.tooling/ui.py`：ctypes 版窗口驱动（`scripts/ui.ps1` 依赖 `Add-Type` 编译 C#，在这台机器上报 "A required privilege is not held by the client"，不可用），负责 resize、注入键盘、截屏；
- `.tooling/gdi_bench.py`：纯 GDI 同尺寸动画，用来确认"展示链路本身"不是瓶颈（2560×1374 下 63 fps）。

### 1.2 基线（`2400×1300` 设备像素窗口，6 万行洪水）

```
frame budget: render avg 0.11 ms, P95 0.13 ms; frame interval avg 67.9 ms, P95 70.0 ms
ui cpu avg 2.7 ms, P95 15.6 ms         
terminal paint: avg 2.3–5.4 ms, max 127 ms
gpu frame present ≈ 66 ms  (所有 draw pass 自身只有 0.01–0.04 ms)
scene: quads=59  quad_area=3.20x  glyph_area=0.02x
洪水期进程 CPU ≈ 386%（2C4T 全部占满）
```

### 1.3 三个结论

1. **瓶颈在 `Present`，不在应用的绘制代码**。`render`（元素树）0.11 ms、终端绘制 2–5 ms、每个 D3D11 batch 提交 0.01 ms，全部可以忽略；`IDXGISwapChain::Present` 一直等到 WARP 把整帧光栅化完，约 66 ms。
2. **WARP 的成本就是"混合面积"**。把窗口缩到 1200×700（1/3.5 像素）后帧间隔掉到 34 ms；把场景的整窗层数从 3.20 降到 2.11，`present` 从 66 ms 降到 41 ms；再降到 1.67，降到 ~32 ms。拟合结果：**每多"一整窗"的不透明混合，多约 23 ms**，另有约 7 ms 固定成本（整窗 clear + 字形 + present）。
3. **透明图元几乎免费**。GPUI 会把每个带边框的元素压成 4 个"背景 alpha=0 + 边框颜色"的全区域 quad（同一 bounds，纯重复），场景里共 22 个；直接跳过它们对帧时间没有可测影响——着色器对 alpha=0 的像素不写。所以优化方向只有"减少**不透明**覆盖面积"，不是"减少元素/quad 数量"。

### 1.4 那 3.20 层到底是什么

按面积给场景排序（窗口 2378×1289）：

| 覆盖 | 区域 | 结论 |
| --- | --- | --- |
| 100% | root 背景 | 整窗底色 |
| 57% | pane well（内容井） | 与 root 同色（无色差），**整块浪费** |
| 53% | 终端 pane 自身底色 | 与 root 同色，**整块浪费** |
| 17% | dock 面板 | 必要（不同色） |
| 15% | 侧栏 | 必要 |
| 其余 | 标题栏 / tab 条 / 状态栏 / pane 头 / 行 | 必要 |

也就是说：**每帧有 2.1 个整窗的像素在被刷成"它本来就是的那个颜色"**。这三层是同一主题背景色 `#0A0E14`，一层盖一层。

---

## 2. 改动（3 处，都是"像素完全一致"的等价变换）

1. **内容井**（`apps/desktop/src/app.rs`）：井底颜色与它下面的底色相同时不再重复填充。井的职责本来就是给 pane 之间的 `p_2` 缝隙提供底色。
2. **终端 pane 底色**（`apps/desktop/src/ui/terminal.rs` + `terminal_view.rs` + `app/settings.rs`）：新增 `TerminalStyle::behind: Option<u32>`，表示"这个 pane 背后的不透明颜色"。后台色与终端底色**逐位相同**时跳过整块填充；不同时必须照旧填充（纯函数 `pane_fill_needed`，有单测）。这一项必须进 `StyleChange`（`behind` 位），否则 `apply_style` 的"无变化就提前返回"会让新值永远不生效——第一版就踩了这个坑。
3. **root 背景**（`apps/desktop/src/app.rs`）：root 不再铺满整窗的底色。每个顶层区域（标题栏、侧栏、内容井、编辑器、dock、状态栏）本来就各自不透明地铺满自己的区域，井又负责 pane 缝隙，所以整窗底色是纯过量绘制。窗口毛玻璃模式本来就是透明 root，这条规则不变。

> 反过来的教训：先做的"减少边框 quad""调整圆角半径"两个实验都**没有**可测收益（见 1.3 第 3 点），已放弃；不要凭直觉优化图元数量。

---

## 3. 结果

同一窗口尺寸、同一 6 万行洪水、同一台机器：

**release 构建**（用户实际运行的版本，同一台机器，同一 2400×1300 窗口，同一 6 万行洪水，各 30 s）：

| 指标 | 优化前 | 优化后 |
| --- | --- | --- |
| `frame interval` avg / P95 | 69.3 / 127.4 ms | **40.0 / 62.8 ms** |
| 等效帧率 | 14.4 fps | **25 fps** |
| 洪水期进程 CPU | 389% | **198–206%** |
| 终端绘制 avg | 5.54 ms | 0.92 ms |
| 帧内元素树（`render`） | 0.16 ms | 0.11 ms |

**debug 构建**（同一窗口、同一洪水；用于对照场景层数）：

| 指标 | 优化前 | 优化后 |
| --- | --- | --- |
| 场景覆盖面积 / 窗口 | 3.20× | **1.67×** |
| 单帧 `Present` | ~66 ms | ~32–41 ms |
| `frame interval` avg / P95 | 67.9 / 70.0 ms | **38–42 / 63–65 ms** |
| 洪水期进程 CPU | 386% | 289% |

空闲 CPU 仍是 0.1–2%（启动几秒后稳定在 0.1%，没有引入持续重绘）；小窗口（1200×700）仍然吃满 33 ms 发布节流。

空闲路径没有变化（没有持续重绘），小窗口下的 33 ms 发布节流也照旧生效。

### 3.1 还有哪些空间

按收益排序，都不在本轮改动里：

1. **上游 GPUI**：`directx_renderer.rs` 的 `ClearRenderTargetView(&[0.0; 4])` 是硬编码透明黑，然后由应用再铺一层不透明底色。如果 GPUI 支持"用底色清屏"（或识别"首个铺满窗口的不透明 quad"并把它的颜色用作 clear colour），就能再省掉一整层 ≈23 ms/帧（约 2×）。这需要 vendor `gpui` 0.2.2，与本仓库"不 vendor GPUI"的既定取舍冲突，因此只在 [`PERF-AUDIT-2026-11-10.md`](PERF-AUDIT-2026-11-10.md) §11 里记为上游建议。
2. **窗口像素数**：这台机器 150% 缩放把 1600×864 逻辑窗口变成 2400×1296 设备像素（310 万像素）。同一台机器、同一个窗口在 100% 缩放下只有 1/2.25 的像素，帧时间同比降到 ~1/2。无 GPU 机器上"缩放 100% + 窗口别开满"是最省事的一档优化。
3. **GPU-P / 显卡**：Hyper-V 默认只有 `Microsoft Hyper-V Video`。给它一块真实适配器（GPU 分区或直通）会让 `gpu.rs::is_software()` 直接走硬件路径，本章所有成本都不存在。

---

## 4. 复现

```powershell
# 1) 构建（本机专用入口，内部调用 scripts/build.ps1）
powershell -ExecutionPolicy Bypass -File .\.tooling\cob-build.ps1

# 2) 启动并打开帧预算日志（独立状态目录，不碰用户配置）
.\.tooling\launch.ps1 -Log "cobdeck=debug" -FrameBudget     # 或直接：
#   $env:COBDECK_FRAME_BUDGET="1"; $env:RUST_LOG="cobdeck=debug"
#   $env:COBDECK_STATE_DIR="<repo>\.tooling\state"

# 3) 把窗口调到 2400x1300、终端里灌 6 万行、读日志
python .tooling\ui.py resize --x 2400 --y 1300
python .tooling\ui.py type "1..60000 | ForEach-Object { 'line ' + `$_ }"
python .tooling\ui.py key enter
#   日志：%COBDECK_STATE_DIR%\cobdeck.log 里的 "frame budget:" 行

# 4) 回归
powershell -ExecutionPolicy Bypass -File .\.tooling\cob-build.ps1 -Tests
```

验收基线：`frame interval` 在 2400×1300 + 洪水下应落在 40 ms 量级（把三层底色改回去就会回到 67 ms 量级），这是本页结论的回归信号；
`cargo test -p cobdeck` 235 passed（含本轮新增的 `an_opaque_pane_skips_the_fill_only_when_the_colour_behind_matches`）。

本机 `cargo test --workspace` **不是全绿**，与本次改动无关（`cob-session` 未被触碰），是这台虚拟机的环境差异：

- `actor::tests::powershell_moves_by_word_with_ctrl_arrows`：本机 PowerShell 5.1 的 PSReadLine 对 CJK 词边界处理不同，断言 `中文 X测试` 不成立；
- `process::tests::watcher_reports_the_agent_and_its_exit`、`process::tests::watcher_keeps_polling_until_an_agent_starts_later`：把 `cmd.exe` 复制成 `claude.exe` 后，工具帮助进程树没扫到它（同样的复制/启动在 PowerShell 里手工验证是可见的，判定为环境相关）。

另外：`scripts/ui.ps1` 依赖 `Add-Type` 编译 C#，在这台机器上报 "A required privilege is not held by the client"，所以冒烟/截图用 `.tooling/ui.py`；
`git` 必须用 Git for Windows 的 `C:\Program Files\Git\cmd\git.exe`，DSH shell 自带的 MSYS `git.exe` 在原生进程里起不来（`0xC0000135`）。
跑 `cargo test` 时也要把 `C:\Program Files\Git\cmd` 放在 PATH 前面，否则 `cob-git` 的 36 个用例会因为同样原因失败。
