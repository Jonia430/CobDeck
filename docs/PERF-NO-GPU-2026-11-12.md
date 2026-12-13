# 无 GPU 虚拟机：构建 CobDeck 并把帧成本砍半（2026-11-12）

日期：2026-11-12
机器：Windows Server 2019（Hyper-V 虚拟机，`Microsoft Hyper-V Video` / WARP，i5-13600KF 2C4T，4 GB 内存，2560×1374 桌面 / 150% 缩放）
范围：构建链路打通 + 无 GPU 路径的逐帧成本测量与修复
结论：同一台机器、同一份代码、同样的 6 万行终端洪水，**帧间隔 67.9 ms → 38–42 ms（约 15 fps → 25 fps），洪水期 CPU 386% → 289%**。根因不是"画得多"，而是 GPUI 每帧整窗重绘 + WARP 逐像素光栅化，而场景里有两整层"把整窗又刷了一遍同一种颜色"的过量绘制。
第二轮（§4）专查"分割线拖动很卡"：一次拖动在 2400×1300 上是 **3.4–4.4 s CPU / 1.1 s 墙 / 34–45 帧**（2C/4T 全满），在 1600×900 上只有 **0.5–0.9 s CPU**；成本与场景内容、与拖动有没有改变布局都无关，就是"一次指针移动一次整窗重绘"。应用层已无可挖的余地，剩下的杠杆是像素数（缩放/窗口尺寸）或一张真显卡。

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
   - 补记（同日回归修复）：侧栏 / 编辑器 / dock 之间的三条 **1px 分隔缝**也是 1px 的布局列，去掉整窗底色后没有任何元素垫底，材质开启时就会直接透出桌面（表现是"分割线是透明的"）。三条缝的底色统一走 `CobDeckApp::splitter_bg()`（= 内容平面色：实心主题下是 `bg`，开毛玻璃终端时是同一层内容玻璃），并且**画得比 1px 宽**：GPUI 在分数缩放下（150% 时 1 逻辑 px = 1.5 设备 px）会在 1px 元素与下一个 flex 项之间留下 **1 设备像素的裂缝**，实测缝里会透出桌面。编辑器 / dock 缝两侧各溢出 1px（共 3px），侧栏缝只向右溢出 1px（共 2px，左侧的侧栏先绘制，不需要）；溢出部分被后绘制的相邻区域盖住，裂缝里则是这层底色。分隔线本身**不再常驻绘制**（`border_strong` 只在悬停时以 accent 出现），所以静止时缝里只有内容平面的颜色，看不到线。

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
2. **窗口像素数**：这台机器 150% 缩放把 1600×864 逻辑窗口变成 2400×1296 设备像素（310 万像素）。同一台机器、同一个窗口在 100% 缩放下只有 1/2.25 的像素，帧时间同比降到 ~1/2（拖动实测 ÷5，见 §4）。无 GPU 机器上"缩放 100% + 窗口别开满"是最省事的一档优化。
3. **GPU-P / 显卡**：Hyper-V 默认只有 `Microsoft Hyper-V Video`。给它一块真实适配器（GPU 分区或直通）会让 `gpu.rs::is_software()` 直接走硬件路径，本章所有成本都不存在。

---

## 4. 分割线拖动（2026-11-12 第二轮）

用户报告的具体症状是"文件编辑器和 pane 之间的分割线一拖就卡"。这一轮只查这一件事，结论是**成本在整窗重绘本身，不在应用做了什么**。

### 4.1 数据（release，编辑器 + 一个终端 pane + dock，空终端，每次拖动 30 步移动）

| 窗口 | 拖动 | 耗时 | CPU | CPU% | 绘制帧数 | 单帧间隔 |
| --- | --- | --- | --- | --- | --- | --- |
| 2400×1300 | −200 px | 1.17 s | 3.64 s | 311% | 35 | 78 ms |
| 2400×1300 | +200 px | 1.09 s | 3.45 s | 316% | 29 | 76 ms |
| 2400×1300 | −600 px（夹紧） | 1.03 s | 2.89 s | 280% | 13 | 166 ms |
| 1600×900 | −200 px | 0.61 s | 0.91 s | 149% | 19 | 99 ms |
| 1600×900 | +200 px | 0.58 s | 0.64 s | 111% | 19 | 83 ms |
| 1600×900 | −600 px（夹紧） | 0.66 s | 0.48 s | 74% | 10 | 159 ms |

同一份二进制、同一场景反复测量：真实拖动 CPU 在 **3.4–4.4 s** 之间波动（±20%，与同时进行的后台活动有关），帧数 34–45；夹紧组 2.9–3.6 s。上表是其中一次代表性测量。
用修好抓取点的 `drag_cost.py` 再测（每次拖动前重新定位分隔线，并校验它确实移动过），数字落在同一区间，即 ~1.2–1.5 帧/移动。

读法：

- 2400×1300 上一次拖动 ≈ **3.4–4.4 s CPU / 1.1 s 墙**，即 2C/4T 全部吃满（~300% 以上）；1600×900 同样一次拖动只要 **0.5–0.9 s CPU（≈0.5–1 个核）**，差 **4–5 倍**，与像素数（÷2.17）不成正比 —— WARP 在这个尺寸上超线性。
- **墙钟落后于手势**：注入 30 次移动本身只要 ~0.48 s，而 2400×1300 上一次拖动要 1.1 s（1600×900 是 0.61 s，基本跟得上）。也就是说分割线在拖动过程中越来越落后于光标、松手才追上 —— 这才是"非常卡"的直接来源。
- **拖动期的单帧比静止时贵 2–3 倍**：拖动 34–45 帧里，每帧约 90–120 ms CPU；而 §4.2 的强迫重绘循环里一帧只要 72 ms（同样场景、同样窗口）。多出来的部分不是场景内容，也不是布局变化（§4.3 逐条测过），而是"指针按下并移动"这件事本身让 GPUI 每次输入都重新 present 整窗。
- **夹紧位置**（拖到允许范围之外，状态不再变化）比真实拖动省 20% CPU、帧数少 60%（13 vs 35），但**单帧成本翻倍**（166 ms vs 78 ms）：已提交的"值未变不 notify"保护确实减少了帧数，却降不下 GPUI 每帧的整窗重绘成本。夹紧时省下来的是应用自己的 notify，省不掉的是那一帧。

### 4.2 单帧成本（同一 release 构建，强迫重绘循环）

用 20 ms 定时器强迫根视图重绘（`COBDECK_DIAG_STUB=loop` 的临时探针，已回退），配合 `COBDECK_FRAME_TRACE=1` 数帧：

| 窗口 | 帧率 | CPU% | CPU/帧 |
| --- | --- | --- | --- |
| 2400×1300，整场景 | 30 fps | 224% | 75 ms |
| 2400×1300，只画一个满窗色块 | 31 fps | 225% | 72 ms |
| 1600×900，整场景 | 29 fps | 53% | 19 ms |
| 1200×731，整场景 | 27 fps | 27% | 10 ms |

两条要点：

1. **场景内容几乎不要钱**：整场景与"只画一个满窗色块"在 2400×1300 上只差 3 ms/帧（75 vs 72）。成本是"整窗 clear + 一次满窗不透明覆盖 + present"，不是文本、不是层数。这和 §1.3 的结论一致（成本 ∝ 被混合的像素面积）。
2. **2400×1300 的单帧地板就是 ~33 ms 墙**（干净窗口也只能 30 fps）。所以一次分割线拖动在这台机器上不可能超过 ~30 fps；剩下的只是"这 30 fps 要不要把两个核都烧掉"。

### 4.3 试过、量化过、无效的（都已回退，不要重复）

1. **拖动期间不重排终端网格**（`TerminalView` 保留旧网格、pane 内容裁切，松手再 resize + `HoldPty`）：8 轮 A/B 为 12.885 s vs 12.836 s CPU/轮，**无可测差异**。终端重排与随后的会话帧都不是成本。
2. **拖动期间完全不做状态变更**（`on_drag_move` 直接 return，不 notify、不改宽度）：一次 30 步拖动仍是 3.45 s CPU / 24 帧，与真实拖动（3.45 s / 30 帧）相同。**成本与布局变化无关**。
3. **把编辑器 / 终端 / dock 的内容换成纯色块**：无差异（这一条是在 debug 构建上做的，只作为旁证；§4.2 的"整场景 vs 满窗色块"在 release 上已经证死了同一件事）。
4. **拖动期减少帧数的三种做法**（自己收鼠标事件 + 节流、拖动期不重排网格、只画标记线）：帧数 34–45 → 20，CPU 与墙钟不变。逐条数据见 §4.7 —— 这是本轮最重要的否定结论：**帧数不是成本，单帧成本才是**。

### 4.4 本轮新增的诊断开关

- `COBDECK_FRAME_TRACE=1`（release 还要 `RUST_LOG=cobdeck=debug`）：每帧一行
  `frame trace: interval … ui-cpu … build …`。
  每 300 帧的 `frame budget:` 汇总分不清"一帧很贵"和"一次输入触发六帧"，这个能分；
  它把本节从"拖动是不是很慢"推进到"每次移动恰好一帧、每帧 ~100 ms"。
- 已回退的临时探针（`COBDECK_DIAG_STUB=loop|editor|terminal|dock|everything|drag|nohold`）不要再加回来；要复现 §4.2 的强迫重绘，用一个 20 ms 定时器 `cx.spawn` + `cx.notify()` 即可。

### 4.5 测量陷阱（踩过的，写下来）

1. **`.tooling/launch.ps1` 默认 `-Exe` 曾是 `target\debug\cobdeck.exe`**。改了源码只构建 release，然后"启动"跑的是几小时前的 debug 二进制 —— 于是所有 A/B 都是同一份旧构建、全部"无差异"。现在默认值改成 release，脚本里也显式传 `-Exe`。
2. **分割线被 hover 时会画成 accent 色**，截图按 `border_strong` 颜色找线会"找不到"，按图找 press 点会偏。现在每次扫描前先把鼠标停到终端空白处。
3. **按偏 2 px 就不再是拖分割线**，而是终端文本选择（照样烧 CPU、数字照样好看）。基准现在每轮都验证分隔线确实位移了。
4. **按"轮"统计会把截屏/悬停的开销算进去**：每轮 2–3 次截屏 + 鼠标移动会各自触发重绘，把一次拖动从 3.4 s CPU 抬到 12.7 s。真正该测的是"一次拖动"的墙钟/CPU/帧数（`.tooling/drag_cost.py`）。
5. **抓取点在第一次拖动之后就过期了**：`drag_cost.py` 曾经在同一个尺寸下连测三次、只用第一次定位到的 `grab`，第二次开始按在编辑器文本上 —— 测成了"文本选择拖动"，数字反而更便宜（0.5–1.0 s CPU），据此差点得出"拖动其实不贵"的错误结论。现在每次拖动前重新定位并校验分隔线确实位移。
6. **窗口尺寸要在测量里显式确认**：脚本之间会互相继承窗口大小（上一段测完 1600×900，下一段就默认还在 1600×900），2400×1300 与 1600×900 的成本差 4–5 倍，足以把结论带偏。`drag_cost.py` 现在每个尺寸都重新 `resize` 并在表头打印实际 `w×h`。

### 4.6 这台机器上的可行建议（按性价比）

1. **系统显示缩放 150% → 100%**：设备像素 ÷2.25，实测一次拖动 CPU ÷4–5（2400×1300 的 3.4–4.4 s → 1600×900 的 0.5–0.9 s），拖动从"吃满两个核、25–30 fps"变成"半个到一个小核、稳 30 fps"。这是唯一能一次解决"卡"的动作。
2. **窗口别开到屏幕宽度**：像素数是唯一真正乘进成本的变量。
3. **给虚拟机一块真实显卡**（GPU-P 或直通）：`gpu.rs::is_software()` 变 false，33 ms 的帧节流、`enter_animation` 关闭、opaque 窗口这些软件策略全部自动关闭，本节所有成本都不存在。

### 4.7 减少帧数的三种做法都试过，无效（已回退）

上一轮把"手动按帧率节流"当成下一个杠杆。这一轮把它实现了三种形态并各自量化，结论是**应用层减少帧数换不来任何收益**：

| 做法 | 帧数（30 步拖动） | CPU | 墙钟 |
| --- | --- | --- | --- |
| 基线：GPUI `on_drag` + 每次移动更新宽度 | 34–45 | 3.4–4.4 s | 1.03–1.23 s |
| ① 去掉 `on_drag`，自己收 `on_mouse_move`，按时长节流更新宽度 | 23–34 | 3.5–4.0 s | 1.09–1.23 s |
| ② 同上 + 拖动期不再重排终端网格（`TerminalView` 保留旧网格） | 32–40 | 3.3–4.2 s | 1.06–1.19 s |
| ③ 同上 + 拖动期完全不改布局、只画一条 1 px 标记线（松手才落位） | 20 | 3.66–4.92 s | 1.03–1.08 s |

三种形态都精确复现了同一件事：**帧数砍掉一半，CPU 和墙钟一动不动**。原因只有一个——拖动期间每帧的成本从 ~75 ms 涨到 **~90–240 ms**（帧越少，单帧越贵，CPU 总量不变），也就是说这段时间机器一直在满负荷地 present，帧数只是"它画得完几帧"的结果，不是原因。所以：

- 应用层无论怎么减少 notify/布局变化，都改不了这台机器在拖动期的吞吐（2400×1300 上约 20–27 fps、2 个核全满）；
- 想让拖动跟手，只有让**每一帧更便宜**（像素数）或**有 GPU**；
- 三个形态都撤销了：②/③ 还改变了交互语义（内容不再实时跟手），换不来收益就不该留。

这条也解释了 §4.1 的"夹紧组单帧成本翻倍"：帧越少，单帧摊到的 present 越贵，总量守恒。

---

## 5. 复查：适配器判定与输入重绘（2026-11-24）

用户报告"无 GPU 虚拟机里终端打字卡，同机 VS Code 流畅"。这一轮没有真机采样，只做了代码复查，找到两处应用层问题，都已修：

1. **软渲染判定取错了适配器行**。GPUI 的 `get_adapter` 对枚举到的每个 DXGI 适配器都打 `Using GPU: …`，然后尝试建 D3D11 设备，成功即返回。也就是说**最后一行**才是实际使用的适配器；第一行可能是一个失败候选（Hyper-V 客人机的 `Microsoft Hyper-V Video`）。`gpu.rs` 以前只记第一行、并缓存分类，于是这类 VM 被判成硬件路径：窗口保留 acrylic（DWM 每帧整窗模糊/混合）、动画开着、终端 8 ms 帧节拍，全部叠在 CPU 光栅化上。
   现在每次 `Using GPU:` 都覆盖记录（`ADAPTER_KIND` 是 relaxed 原子读，帧内路径仍无锁），并把 `hyper-v video`、`remote display adapter` 也归为软渲染。启动日志会打印 `renderer: software rendering (…)` 或 `renderer: hardware rendering (…)`，以便核对。
2. **输入路径的"同画面"重绘**。GPUI 0.2.2 的 `on_request_frame` 在窗口 active 且最后一次输入后 1 秒内，每个 vsync 都重新提交缓存的整窗场景（`present()`）；VSync 线程无条件 `RedrawWindow(… RDW_INVALIDATE)`。所以持续打字时整窗一直在 CPU 上重画，这是上游行为，应用层只能降低每帧成本。能省掉的是**每次按键额外请求的帧**：普通 WM_CHAR 文本、IME 提交和空 preedit 的组合更新（搜狗把拼音画在自家候选窗）原来都会 `cx.notify()`，而终端画面本来要等 shell 回显帧才更新。现在只有可见 preedit 变化、组合态关闭候选列表、或选区被清掉时才请求新帧（`composition_changes_picture` 有单测）。

未做/不可做（与 §4.2 结论一致）：减少 notify 数量换不来拖动期吞吐（§4.7 已实测）；关掉"输入后 1 秒内每 vsync 重提交"需要 patch GPUI，与"不 vendor GPUI"的取舍冲突。真机上的首要杠杆仍是**每帧像素数**（缩放 100%、窗口别开满）或一块真显卡；其次才是这轮的判定修复。

真机验证步骤见 [`PERF-VERIFY.md`](PERF-VERIFY.md) 的「Windows VM + 搜狗输入法逐键延迟」。

### 5.1 待办

- [x] **把 DXGI 判定搬进 `gpu.rs`**（2026-11-24，`4c2bd4d` + 后续合并）：没有直接调 `IDXGIFactory`，而是用 GPUI 暴露的 `Window::gpu_specs()` / `GpuSpecs::is_software_emulated`（即 `DXGI_ADAPTER_FLAG_SOFTWARE` 的结果）做权威判定，日志最后一行与 `hyper-v video` / `remote display adapter` 名字匹配只作兜底。`is_software()` 控制帧节拍/入场动画/探测间隔（状态灯脉冲例外：无 GPU 的虚拟机上 Working 灯仍闪烁，只是采样步进 80 ms → 150 ms；2026-11-25 起不再控制毛玻璃：模糊由 DWM 合成，软件渲染只是更贵，由用户用 **毛玻璃窗口** 开关关掉）；gpui-fast 的 partial redraw 只自己判定 WARP，不会替应用层关掉 acrylic。
- [ ] **验证 `spike/gpui-fast` 分支**（见 [`PERF-VERIFY.md`](PERF-VERIFY.md) 的「gpui-fast 软渲染分支验证」）。Windows GNU release 构建、`cargo test --workspace`、`scripts/check-layers.ps1`、VM 上 `COBDECK_FRAME_TRACE=1` / `COBDECK_FRAME_BUDGET=1` 的前后对比、`GPUI_PARTIAL_REDRAW=0/1` A/B、搜狗空组合态与毛玻璃回归。2026-11-25 已完成：debug 构建、`cobdeck` 包测试（316 通过）、`check-layers`、启动冒烟、搜狗组合态 Backspace（见 PERF-VERIFY）。
- [x] **按方式 A 合并**（2026-11-25，merge `0f9752b`）：gpui-fast 作为唯一依赖；切换前的 master 保留为 `backup/gpui-official` 作回滚点。release 构建与 Linux 构建完成前不发布安装包。
- [x] **采用 gpui-fast 的文档与锁版本**（2026-11-25）：`CLAUDE.md` 与相关文档已改；依赖锁定为 `=0.1.19`（`gpui-fast` / `gpui-fast-platform`，其余 `gpui-fast-*`、`gpui-pre-*` 由 `Cargo.lock` 固定）。
- [ ] **供应链/许可审计**：gpui-fast 是 Apache-2.0 的单维护者 fork（Longbridge，跟随 Zed 主线），发版前补一次依赖来源与许可检查。
- [x] ~~关掉上游"输入后 1 秒内每 vsync 重提交"~~：不 patch 上游 GPUI；由 gpui-fast 的分支验证承担（它的 `on_request_frame` 已去掉该分支，只保留 `high_rate_input`/动画/显式呈现）。

原生与 UI 层的边界（换 GPUI 只影响 `apps/desktop`，`cob-term-core`/`cob-session` 等不动）见 [`ARCHITECTURE.md`](ARCHITECTURE.md)；Web-first 原型与它被放弃的原因见 [`legacy-web.md`](legacy-web.md) 与 [`RESIZE.md`](RESIZE.md)。

---

## 6. 复现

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

# 3b) 分割线拖动：一次拖动的墙钟 / CPU / 帧数（需要 COBDECK_FRAME_TRACE=1）
python .tooling\scenario.py                 # 2400x1300 + 打开 README.md
python .tooling\drag_cost.py                # 2400x1300 与 1600x900 各三种拖动

# 4) 回归
powershell -ExecutionPolicy Bypass -File .\.tooling\cob-build.ps1 -Tests
```

验收基线：
`frame interval` 在 2400×1300 + 洪水下应落在 40 ms 量级（把三层底色改回去就会回到 67 ms 量级）；
一次 30 步分割线拖动在 2400×1300 上应落在 3.4–4.4 s CPU / ~1.1 s 墙 / 34–45 帧，在 1600×900 上应落在 0.5–0.9 s CPU（`COBDECK_FRAME_TRACE=1` 数帧，`drag_cost.py` 出表）；空闲 CPU 仍是 0.0%。
`cargo test -p cobdeck` 235 passed（含 `an_opaque_pane_skips_the_fill_only_when_the_colour_behind_matches`）。

本机 `cargo test --workspace` **不是全绿**，与本次改动无关（`cob-session` 未被触碰），是这台虚拟机的环境差异：

- `actor::tests::powershell_moves_by_word_with_ctrl_arrows`：本机 PowerShell 5.1 的 PSReadLine 对 CJK 词边界处理不同，断言 `中文 X测试` 不成立；
- `process::tests::watcher_reports_the_agent_and_its_exit`、`process::tests::watcher_keeps_polling_until_an_agent_starts_later`：把 `cmd.exe` 复制成 `claude.exe` 后，工具帮助进程树没扫到它（同样的复制/启动在 PowerShell 里手工验证是可见的，判定为环境相关）。

另外：`scripts/ui.ps1` 依赖 `Add-Type` 编译 C#，在这台机器上报 "A required privilege is not held by the client"，所以冒烟/截图用 `.tooling/ui.py`；
`git` 必须用 Git for Windows 的 `C:\Program Files\Git\cmd\git.exe`，DSH shell 自带的 MSYS `git.exe` 在原生进程里起不来（`0xC0000135`）。
跑 `cargo test` 时也要把 `C:\Program Files\Git\cmd` 放在 PATH 前面，否则 `cob-git` 的 36 个用例会因为同样原因失败。
