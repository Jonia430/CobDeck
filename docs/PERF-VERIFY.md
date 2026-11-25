# 性能改动人工验证清单

自动化测试覆盖不到"真实窗口里看起来对不对"。这份文件是性能改动的人工验证**记录**：每做一笔与观感、交互时序相关的优化，就在这里追加一条，验证后在「已验证」表里补一行。

- 关联报告：[`docs/PERF-AUDIT-2026-11-10.md`](PERF-AUDIT-2026-11-10.md)（每条都带审计 ID）
- 原则：软渲染相关项一律用 `COBDECK_FORCE_SOFTWARE=1` 复现，不必找一台没有显卡的电脑
- 判定：观感类改动以"与改动前逐屏对比一致"为准；时序类改动以"与浏览器/上一版本节奏一致 + CPU 回落"为准
- 当前状态（2026-11-11）：**171 条待勾选、0 条已记录**；「已验证」表为空。剩余实现项见审计 §11

## 怎么跑

```powershell
# 常规启动（有 GPU）
powershell -ExecutionPolicy Bypass -File ./scripts/run.ps1 -Release

# 软渲染档位（任何机器都能跑）
$env:COBDECK_FORCE_SOFTWARE = "1"
$env:COBDECK_FRAME_BUDGET = "1"      # 每 300 帧打印一次 render / frame interval / ui cpu
$env:RUST_LOG = "cobdeck=debug"
powershell -ExecutionPolicy Bypass -File ./scripts/run.ps1 -Release

# 帧预算基准（现有 fixture：10 万文件树 / 2001 变更 / 2 万搜索命中 / 10k 行 diff）
powershell -ExecutionPolicy Bypass -File ./scripts/smoke.ps1

# 大文档基线：475 KB Markdown 预览 + 5 MiB 编辑器（需要真实桌面会话）
powershell -ExecutionPolicy Bypass -File ./scripts/perf-fixture.ps1
powershell -ExecutionPolicy Bypass -File ./scripts/smoke.ps1 -Phases preview,bigfile
```

日志位置：状态目录里的 `cobdeck.log`——仓库构建是 `target\debug\.cobdeck\cobdeck.log`，程序目录不可写时是 `%LOCALAPPDATA%\cobdeck\cobdeck.log`。关注两类行：

- `frame budget: render avg … P95 … ; frame interval avg … ; ui cpu avg … P95 …`
  空闲时不应每 300 帧刷一次（说明有东西在持续重绘）；`ui cpu` 才是含 layout/paint 的真实成本。
- `terminal paint: avg … max …`（需要 `COBDECK_FRAME_BUDGET=1`）

---

## 待验证

### Windows VM + 搜狗输入法逐键延迟（2026-11-23，2026-11-24 复查）

用户报告：在 Windows 虚拟机中使用搜狗输入法时，CobDeck 连普通输入都明显卡顿；同一虚拟机里的 VS Code 输入流畅。

2026-11-24 代码复查的结论（待真机验证）：

1. **软渲染判定此前可能没生效（已修；合并后以 `GpuSpecs` 为准）**。GPUI 对枚举到的每个 DXGI 适配器都打一行 `Using GPU:`，只用最后一个能建 D3D11 设备的。旧 `gpu.rs` 只记第一行：虚拟机先枚举虚拟显卡（不能建 D3D11），随后回退 WARP，于是策略误判为“硬件”，动画和 8 ms 帧节拍都开着——正好是 CPU 光栅化最贵的组合。（acrylic 自 2026-11-25 起不再随软渲染判定关闭，见 [`THEMING.md`](THEMING.md) 的 2026-11-25 记录。）master 侧改为读取 `Window::gpu_specs()` 的 `DXGI_ADAPTER_FLAG_SOFTWARE`（4c2bd4d）；名字匹配只作兜底并取最后一行，`hyper-v video` / `remote display adapter` 也归为软渲染。
2. **GPUI 0.2.2 自身的输入后重绘**。`window.rs` 的 `on_request_frame` 在窗口 active 且**最后一次输入后 1 秒内**，每个 vsync 都重新提交一次缓存的整窗场景（`present()`）。VSync 线程无条件 invalidate 所有窗口，所以持续打字/移动鼠标期间，整窗在 CPU 上按 vsync 节拍反复光栅化。这是上游行为，应用层只能在每次 `present` 的**像素成本**上做减法（见 PERF-NO-GPU §5），无法直接关掉；`spike/gpui-fast` 的 `on_request_frame` 去掉了这个分支。
3. **输入路径的额外重绘（已修）**。空的 IME 组合更新（搜狗把拼音画在自己的候选窗里，应用 preedit 为空）和普通 WM_CHAR 文本原来都会 `cx.notify()`；终端本身要等 shell 回显帧才更新画面，这次 notify 只多触发一次“同画面”整窗重绘。现在只有可见 preedit 变化、命令提醒变化、或选区被键位清掉时才请求新帧（`b20c927`，带单测）。

**2026-11-24 虚拟机内实测记录（复现用，不是修复结论）：**

- 环境：VMware 虚拟机（`VMware20,1`），2 vCPU / 2 GB 内存；Windows Server 2019 Standard（17763）；桌面 3391×1956、缩放 150%（144 DPI）；虚拟显卡 VMware SVGA 3D（256 MB），Direct3D 11 实际选中的是 `Microsoft Basic Render Driver`（WARP）。宿主侧版本与候选窗口模式在虚拟机内不可见/未记录。
- 渲染：`cobdeck.log` 出现 `renderer: adapter is Microsoft Basic Render Driver` 与 `renderer: software rendering (...); terminal frames are capped at 30 fps`，4c2bd4d 的 WARP 检测在本机生效；窗口实际不透明。
- 输入法：搜狗输入法 16.10.0；CobDeck 与记事本进程都加载了 `Sogou_TSF_UI`，可作同机对照。
- 窗口：日常配置 1600×913 逻辑 @1.5x（2400×1370 设备像素）；对照用 `COBDECK_COMPACT_WINDOW=1`（960×600 逻辑 = 1440×900 设备像素）。测试实例都用独立 `COBDECK_STATE_DIR`，不改动日常配置。
- 逐键等待（`SendKeys.SendWait`，同一 VM、同一输入法）：记事本 31–98 ms/键；CobDeck 终端 28–2200 ms/键（多数 200–1100 ms），终端搜索框 600–1600 ms/键。文本都能正确落到终端，不是丢键或路由错误，只是每次按键要等。
- 与逐键延迟无关的另一处缺陷（2026-11-24 定位）：搜狗组合态下 Backspace/Enter 到不了 IME，是 GPUI 0.2.2 的 `VK_PROCESSKEY` 处理问题，见 [LIMITATIONS.md](LIMITATIONS.md) 的同名条目。在升级/补丁 gpui 之前，下方 `Backspace` / `Enter` 对比项只记录现象，不据此判断延迟。
- `frame trace`（`COBDECK_FRAME_BUDGET=1` + `COBDECK_FRAME_TRACE=1`）：每帧元素构建 0.1–0.5 ms，UI 线程 CPU 多为 0 ns，两次帧起始间隔 150–350 ms —— UI 线程在等，CPU 花在别的线程。
- 连续输出 `while($true){Write-Output x; Start-Sleep -Milliseconds 5}` 时 5 s 采样：大窗口 6.0 s CPU / 29 帧（≈5.8 fps，≈208 ms CPU/帧）；紧凑窗口 4.5 s CPU / 53 帧（≈10.6 fps，≈84 ms CPU/帧）。每帧 CPU 与像素数成正比（2.48× 对 2.54×）——整窗 WARP 光栅化是主成本，2 vCPU 被打满。
- 空闲 5 s：0.125 s CPU / 1 帧 —— 无输入无输出时不出帧，卡顿只在重绘时出现。
- 初步判断：每次按键原本触发两次整窗重绘（输入路径 `cx.notify()` 一次、shell 回显帧再一次），IME 组合串每次更新也各触发一次；本机每帧 84–208 ms，逐键延迟由此累积，不是搜狗单独的问题。同机 VS Code 对照未做（本 VM 未安装 VS Code），下方第 2 项保持未勾选。
- 可行方向：VM 开启 3D 加速 / 更新 VMware Tools，让 D3D11 走虚拟 GPU；软渲染下减小窗口或把缩放降到 100%（像素减半以上）；应用侧做局部重绘或降分辨率渲染（GPUI 0.2.2 当前整窗重绘，成本高）。
- 已实现（2026-11-24，尚未编译/复测）：`TerminalView` 的输入路径不再为“回显前画面没变”的按键额外 `cx.notify()`——终端写入路径、IME commit / `unmark_text` / 空组合串更新都只在自身改变了可见像素（选区、命令提醒、内联 preedit）时才重绘；普通按键由“输入帧 + 回显帧”两次整窗重绘降为回显帧一次，搜狗把拼音放在自己的候选窗（应用内 preedit 为空）时组合串更新完全不触发重绘。预期逐键延迟约减半，仍需在能编译的机器上跑 `cargo test -p cobdeck`，再回到本 VM 用同一基准复测。

- [ ] 查看启动日志：应出现多行 `renderer: adapter is …`（最后一个才是实际适配器），随后是 `renderer: software rendering (…)` 或 `renderer: hardware rendering (…)`；确认与 VM 实际显卡一致。
- [ ] 记录环境：宿主与 VM 软件/版本、Windows 版本、vCPU/内存、虚拟显卡模式、窗口尺寸与缩放比例、搜狗版本及候选窗口模式。
- [ ] 在同一 VM、同一窗口尺寸下对比 CobDeck 与 VS Code：分别输入英文、搜狗中文组合拼音（例如连续输入 `shijie`）、候选切换、`Backspace` 和 `Enter` commit；记录可感知延迟、丢键、乱序以及候选窗口跟随延迟。
- [ ] 用 `COBDECK_FORCE_SOFTWARE=1` 与本机自动判定分别跑一次：若两者观感明显不同，说明判定路径（第 1 条）仍在误判。
- [ ] 开启 `RUST_LOG=cobdeck=debug`、`COBDECK_FRAME_BUDGET=1`、`COBDECK_FRAME_TRACE=1`，记录 `renderer`、frame interval、render/UI CPU、terminal paint，以及一次按键触发多少帧（第 2 条的 vsync 重提交会体现为输入后约 1 秒内持续出帧）。
- [ ] 验收：连续输入几十个拼音字符时无肉眼停顿，候选窗口紧跟文本光标，按键顺序不丢不乱；frame trace 不应显示每个输入字符触发额外的整窗重绘风暴。
- [ ] 老问题回归：搜狗空组合态下 `Backspace` 只删拼音、`Enter` 由输入法提交，不误删已上屏文本（`a0bce3a`）。
- [ ] 组合结束回归（2026-11-25）：提交或取消一段中文组合后立即按 `Backspace`/`Enter`/方向键必须有效（上一版会因残留组合标志被静默丢弃，终端面板现与 ELYTerminal 一样不再用组合态拦截按键）；同时确认组合态中这些键仍由输入法消费。

### gpui-fast 软渲染分支验证（2026-11-24）

分支 `spike/gpui-fast`（**2026-11-25 已合入 master**，merge `0f9752b`；旧 master 备份在 `backup/gpui-official`）把依赖从 `gpui 0.2.2` 换成 `gpui-fast 0.1.19` + `gpui-fast-platform`，入口从 `gpui::Application::new()` 改为 `gpui_platform::application()`。背景：gpui-fast 在 Windows 软渲染适配器上做 partial redraw（按图元签名只重画 damage 矩形、滚动时搬运像素），并且 `on_request_frame` 没有"输入后 1 秒内每个 vsync 重提交"的分支；其自测（1440×900、双核）滚动帧约 100 ms → 19 ms。依赖已按 `=0.1.19` 锁定，`Cargo.lock` 已提交。

静态检查（2026-11-24，从 crates.io 解包 0.1.19 源码）：`gpui-fast-platform` 提供 `gpui_platform::application()`；`Window::gpu_specs` / `GpuSpecs::is_software_emulated` 仍在，master 的 `gpu.rs` 可直接编译；`GPUI_PARTIAL_REDRAW` 开关与 `fast/partial.rs` 存在，帧调度是 demand-driven。`gpui-fast-windows` 的按键路径不再像 0.2.2 那样用 `ImmGetVirtualKey` 还原 `VK_PROCESSKEY`（`gpui-0.2.2/src/platform/windows/events.rs:1345` 有、gpui-fast 没有），即已包含上游 zed#41259 的修复形式。

Windows GNU 验证（2026-11-25，debug）：API 适配后 `cargo check -p cobdeck --all-targets` 0 错误（原 66 个）、`cargo build -p cobdeck` 24 分钟、`cargo test -p cobdeck` 316 通过 / 3 忽略、`scripts/check-layers.ps1` OK、debug 二进制在 WARP 虚拟机启动冒烟正常。`scripts/dev.ps1` 下搜狗输入法组合态 `Backspace` 正常（对应 `LIMITATIONS.md` 那一条）。

- [ ] `scripts/build.ps1 -Release` 通过（Windows GNU）。
- [ ] `cargo test --workspace` 全绿（`cobdeck` 包与 `check-layers` 已通过）。
- [ ] 无 GPU VM 上对比切换前后：连续输入英文/拼音、滚动、悬停时的 `COBDECK_FRAME_TRACE=1` 帧数与 `frame budget` 的 frame interval / ui cpu；期望"每次按键约一帧"而不是输入后约 1 秒内持续出帧。
- [ ] `GPUI_PARTIAL_REDRAW=0` 与 `=1` 各跑一次，确认打字/滚动收益来自 partial redraw；拖动分割线仍慢（damage 超过 60% 会退回整帧绘制），不应当作回归。
- [ ] 回归：搜狗空组合态 `Enter`/候选窗口跟随（`Backspace` 已确认）、毛玻璃开关与 `backdrop:` 日志、终端选区/滚动条/字形、SSH pane 与 agent 状态、Linux/macOS 构建。
- [x] 决策（2026-11-25）：采用方式 A，作为唯一版本合入 master；旧 master 保留为 `backup/gpui-official` 作回滚点。剩余验证项不阻塞合入，但 release 构建与 Linux 构建完成前不发布安装包。

### 动图播放（P0-03）

关联提交：`4faf26e`（`image_model.rs` 改为每帧一个定时器，不再每帧请求动画帧）

- [ ] 打开一张 100 ms/帧 和一张 500 ms/帧的 GIF，肉眼对比浏览器：速度一致，不是"一帧一顿"，也不是"飞快"。
- [ ] 切走再切回该标签，动画从中断处继续，不停在第一帧。
- [ ] GIF 标签 → PNG 标签，静置 10 秒：CPU 接近 0，`frame budget` 日志不再每 300 帧刷。
- [ ] 动图标签在前台时最小化 10 秒再恢复：画面正常继续，最小化期间 CPU 不持续高位。
- [ ] 有 GPU 的机器上重复以上四项（这笔是全局改动，不是软渲染专属）。

### 软渲染档位与窗口材质（P2-22 / P0-04）

关联提交：`aff1631`（`COBDECK_FORCE_SOFTWARE` + 适配器行不被日志过滤）、`240589d`（软渲染下窗口不透明）

- [ ] `COBDECK_FORCE_SOFTWARE=1` + `RUST_LOG=cobdeck=info`：日志出现 `renderer: adapter is <真实显卡名>`，但窗口不透明、终端帧间隔按 33 ms 走。
- [ ] 去掉该变量后：`[material]` 主题恢复半透明，帧间隔回 8 ms。
- [ ] `RUST_LOG=warn` 时仍能开软渲染档位（验证适配器行不再被过滤）：窗口仍为不透明。
- [ ] 设置页的 "Translucent window" 开关在软渲染下显示为"开"但无效果——确认是否需要加一句"软渲染下不可用"的说明。

### 终端渲染（P1-01）

关联提交：`faff2e2`（背景只填一次、逐格 String 分配改为逐段）

- [ ] 同一屏内容改动前后截图逐像素对比：除选区外完全一致（纯色背景、`ls --color`、`htop` 全屏 TUI 各一次）。
- [ ] CJK、emoji、组合字符（如 `é` 的分解形式）、宽字符光标位置：改动前后逐屏一致；`fzf` / `vim` 里移动光标不出现列偏移。
- [ ] 深色与浅色主题下拖选文本：选区底色 `0x364f6b`，不盖住字形。
- [ ] 拖动 splitter 把终端压到几乎为零再放开：不闪出外壳底色。
- [ ] `COBDECK_FRAME_BUDGET=1` 下对比 `terminal paint` 均值：应低于改动前（本机 0.52 ms 基线）。

### Git 动作（P1-02）

关联提交：`refresh_git` 不再是同步路径（见下方"已验证"表补记）

- [ ] GIT 面板对一个文件 Stage / Unstage / Discard：点击后窗口立即响应（拖动标题栏、滚动、切 tab 都不再卡住），列表在 ~0.5 s 内更新到正确状态。
- [ ] 连续快速点多个文件的 Stage/Unstage：最终状态正确，不出现"中间态回退"（generation 丢弃过期结果）。
- [ ] Commit / Commit & Push：提交后列表、分支、日志正确刷新；提交失败时提交信息仍保留在输入框里。
- [ ] 切换工作区后**立即**对一个文件 Stage：面板不应为空（refresh 早于首次 sync 时的 `Open` 回退）。
- [ ] 10 万文件 fixture（`scripts/bench-fixture.ps1`）里重复以上操作：`COBDECK_FRAME_BUDGET=1` 下不应出现单帧 >100 ms 的尖峰。

### Quick Diff 标记（P1-02）

关联提交：gutter 改为"index 基线 + 进程内 diff"（见"已验证"表补记）

- [ ] 修改一个已跟踪文件并保存：gutter 在改动的行上显示标记，与 `git diff` 的结果一致（新增=`Added`、改行=`Modified`、删行标在删除点前一行）。
- [ ] 在**未保存**的状态下切到别的标签再切回：标记应反映当前缓冲区（VS Code 语义），而不是磁盘上的旧内容。
- [ ] `git add` 一个文件后再看 gutter：该文件的标记全部消失（index 已与工作区一致）。
- [ ] 新建一个未跟踪文件：没有 gutter 标记；`git add` 之后仍无标记（index 内容与缓冲区一致），编辑后才出现。
- [ ] 超过 2 MiB 的文件：不显示标记，且滚动编辑器不卡。
- [ ] 在 10 万文件仓库里来回切标签：每次切换不应出现可感知的停顿（旧实现每次都跑 `git diff`）。

### 保存（P1-03）

关联提交：本地写入改为 worker（见"已验证"表补记）

- [ ] 编辑后停手 350 ms：文件落盘，标签上的未保存圆点消失。
- [ ] 打开一个 5 MB 文本文件，改一个字符并保存：界面不冻结（期间可拖动窗口、滚动终端），改动前会有明显停顿。
- [ ] 保存后**立刻**关闭窗口：重新打开文件，最后一次修改已在磁盘上（退出最多等 3 s）。
- [ ] 保存后**立刻**点标签的 ×：标签在写入落地后才消失，内容不丢；写入失败时标签保留并显示错误。
- [ ] 文件被外部修改后保存：仍弹出 Reload/Force 冲突横幅（etag 检查未变）。
- [ ] 关闭自动保存后按 Ctrl+S：同样异步，界面不冻结。
- [ ] 连续快速 Ctrl+S：不会写出两份互相覆盖的内容（`saving` 标志挡住第二次）。

### 隐藏 pane 不再出帧（P1-05）

关联提交：`Command::SetVisible` + `sync_pane_visibility`（见"已验证"表补记）

- [ ] 在标签 A 的终端里跑 `while(1){echo x}`（或一次长构建），切到标签 B 静置：CPU 应明显低于前台时；切回 A 的瞬间应显示**当前**画面，不是切走那一刻的画面。
- [ ] 一个 tab 里分四个 pane：只有当前 tab 的 pane 出帧；切到别的 tab 后，原 tab 的 pane 停止出帧（可用任务管理器或日志观察）。
- [ ] zoom 一个 pane：其余 pane 停止出帧；取消 zoom 后全部恢复。
- [ ] 工作区 A 跑持续输出，切到工作区 B 静置：A 的 pane 停止出帧；切回 A 立即刷新。
- [ ] 极窄/极矮窗口与 splitter 拖动时，画面不出现"半帧"或空白（可见性切换与 resize 的顺序不应互相打断）。
- [ ] 编辑器全屏（覆盖整个窗口）时，下面的终端 pane 也应停止出帧；退出全屏后立即恢复。

### FILES 行模型与选中（P1-11）

关联提交：选中从行模型移出、`git_badge` 建索引（见"已验证"表补记）

- [ ] 10 万文件的树里按住方向键上下移动：不应再逐行顿挫；选中高亮即时跟随。
- [ ] 单击选中、Ctrl+单击多选、Shift+单击选范围：高亮范围与之前一致。
- [ ] 多选后拖拽到终端：拖拽标签显示"n 项"，落点目录正确；单行拖拽只带该行。
- [ ] 展开/折叠目录后选中态保持正确；切换工作区后选中清空且无残留高亮。
- [ ] 修改一个文件后 FILES 里该行 badge 正确；目录行 badge 的 tooltip 汇总（"2 modified · 1 deleted"）正确。

### 搜索去抖与取消（P1-06）

关联提交：180 ms 去抖 + `cob_fs::Cancellation` 真取消 + 面板 `?term` 去抖（见"已验证"表补记）

- [ ] 10 万文件的仓库里在 SEARCH 面板连打 `hello`：任务管理器里只应看到一次遍历（停顿后），不会出现多个搜索进程/线程同时跑。
- [ ] 遍历进行中立刻改查询（不等待）：旧的遍历在下一两个条目内停下，CPU 回落；最终只显示最后一次查询的结果。
- [ ] 遍历进行中关闭 SEARCH 面板或切换工作区：遍历停止，不会在后台继续扫完；重新打开面板时从当前查询开始。
- [ ] 打完立即清空输入：结果清空、忙碌状态复位，不会有过期结果回填。
- [ ] 结果出来前继续改查询：最终只显示最后一次查询的结果（generation 丢弃过期结果）。
- [ ] 单字符查询也应有结果（去抖不应吞掉最后一次输入）。
- [ ] 命令面板 `?term` 连打：停顿后只启动一次内容遍历；改查询时旧遍历停止；结果与最终查询一致。
- [ ] 命令面板普通快速打开（不带 `?`）：输入仍然即时响应，没有被 `?term` 的去抖拖慢。
- [ ] 远程窗口的 `?term` / SEARCH：改查询后旧结果不回填；远程 grep 无法中断，但输出会被丢弃（不解析、不覆盖新结果）。

### 文件 watcher 收敛（P1-04）

关联提交：watcher 批次去重 + 忽略树提前丢弃（见"已验证"表补记）

- [ ] 工作区里跑一次 `cargo build`（或 `git checkout` 切分支）：编辑器里打开的文件不应被无谓重读，FILES/GIT 更新正常，界面不卡。
- [ ] 打开一个文件后在外部修改它：编辑器仍弹出外部变更提示（忽略路径的提前丢弃不能误伤真实文件）。
- [ ] 在 `target/` 或 `node_modules/` 里制造大量写入：不应触发任何编辑器重读或 FILES 刷新。
- [ ] `git checkout` 后 GIT 面板仍自动刷新（`.git` 事件仍置 `git_relevant`）。

### GIT 面板与元数据（P1-12 / P1-07）

关联提交：折叠时不再构建提交/储藏行（P1-12）、`sync_meta` 条件先行（P1-07）

- [ ] GIT 面板折叠提交图（GRAPH）后：滚动变更列表应更顺；展开后提交行正常显示。
- [ ] 储藏（STASHES）折叠时只显示表头，展开后行动作可用（apply/pop/drop）。
- [ ] 展开/折叠反复切换多次：无行错位、无重复行。
- [ ] 持续输出（`while(1){echo x}`）时：侧栏的 Agent 状态/标题仍在 ~250ms 内更新，不出现明显延迟。
- [ ] 进程退出的事件仍立即反映（`meta()` 的 force 路径未受影响）。

### 编辑器每帧扫描（P0-02）

关联提交：光标行号改用行索引查找、`dirty` 标志与行索引的 O(1) 键（见"已验证"表补记）

- [ ] 打开 5 MB 文本文件，把光标移到末尾：滚动/输入时不应再出现每帧的周期性卡顿；gutter 行号与光标位置正确。
- [ ] 在上一步基础上切到别的标签再切回：行号、当前行高亮、find 命中高亮都正确。
- [ ] 多字节字符（CJK/emoji）文件里上下移动光标：行号不偏移。
- [ ] 未保存标记：在干净文件里输入一个字符 → 标签出现未保存圆点；`Ctrl+Z` 撤回到与磁盘一致 → 圆点消失（这一条专门验 `dirty` 标志：粘性标志会在这里留下错误的圆点）。
- [ ] 输入一个字符后 `Ctrl+S` → 圆点消失；保存过程中继续输入 → 圆点应重新出现（保存只写它拿到的快照）。
- [ ] 关闭标签时的"是否保存"提示只对有未保存改动的标签出现；`关闭其他`/`关闭已保存` 的语义不变。
- [ ] 用 SEARCH 的 Replace All 改一个正在编辑器里打开的文件：编辑器内容立即更新，行号/高亮正确，不崩溃（同长度改写就是旧实现会 panic 的场景）。
- [ ] 外部改写后再在编辑器里"重新加载"：内容更新、行号正确、未保存圆点按新内容与磁盘的关系显示。
- [ ] 关掉应用再打开（有未保存改动的标签）：标签恢复为脏状态，内容与关闭前一致。

### 列表行展示串（P1-13）

关联提交：FILES/GIT/SEARCH 的行 id、路径与标签随行模型缓存（见"已验证"表补记）

- [ ] FILES 里展开一个几百项的目录：上下移动选中、悬停高亮、拖拽都正常；带 Git badge 的行 tooltip 仍按 hover 才出现，且内容是完整的多行状态。
- [ ] FILES 里有"嵌套行"（同名文件/目录）的行，点左侧 ▸ 能展开/收起，且不影响其它行的 ▸。
- [ ] GIT 面板：暂存/取消暂存、丢弃（↺）、查看 hunk（▤）三个按钮点哪个都只作用在对应的那一行；合并冲突行的 O/T 只出现在冲突行上。
- [ ] GIT 面板：右键菜单的动作作用于右键的那一行；Shift 点击范围选择、Ctrl 点击增减选择都与之前一致。
- [ ] SEARCH：折叠/展开某个文件的组标题，只影响该文件；点击命中行能跳到正确的行号；同一个文件有多处命中时行号分别正确。
- [ ] SEARCH：打开"上下文行"（context lines）后，上下文行的点击也能跳到正确命中，且上下文文字与之前一致。

### Markdown 预览解析（P0-01 第一步）

关联提交：行内解析与代码 token 搬进 `Block`、`inline()` 改为线性（见"已验证"表补记）

先准备样本（`Ctrl+Shift+V` 切换预览）：

```powershell
# 475 KB 的 Markdown（四份最大的文档拼起来，不写 BOM）和 5 MiB 的编辑器缓冲区
powershell -ExecutionPolicy Bypass -File ./scripts/perf-fixture.ps1
# 病态样本：一行 5 万个 `[`，只有一个 `]`
[System.IO.File]::WriteAllText("$PWD\target\perf-fixture\stray-brackets.md", ("[" * 50000) + "]")
```

自动基线：`powershell -ExecutionPolicy Bypass -File ./scripts/smoke.ps1 -Phases preview,bigfile`
会在真实窗口里打开这两个 fixture 并滚动，截图到 `target\smoke\shots\bench-preview-*` /
`bench-bigfile-*`，frame budget 的构造均值必须低于 16.7 ms。下面的观感项仍需人工看。

- [ ] 打开 `preview-370k.md`（源码里按 `Ctrl+Shift+V`）：首屏立刻出现，不是"先白一两秒"再出画面。
- [ ] 继续滚动整篇：滚轮连续滚顺畅，滚动条不逐帧跳动。
- [ ] 另一侧终端持续 `ls --color` 刷屏时，预览页滚动/输入的观感与本次改动前一致（改动前每帧都在重解析，改后不应当更慢）。
- [ ] 逐屏对比改动前后：标题字号/粗体、**粗体**、*斜体*、`行内代码`、链接下划线、引用竖线、嵌套列表缩进、表格边框、围栏代码块的 token 配色完全一致。
- [ ] 链接点击：段落里、列表项里、表格单元格里、引用行里各点一次 → 都打开各自对应的 URL（这一条专门验按块编号的 `link_id`：编号重叠会打开错误的 URL，而肉眼看不出）。
- [ ] 打开设置切换主题（预览保持打开）：代码块 token 颜色、行内代码底色、链接颜色立即跟着变（缓存的是 token，不是颜色）。
- [ ] 在 `preview-370k.md` 末尾连续输入几十个字符：预览跟着更新，输入不出现每帧卡顿；`Ctrl+Z` 撤销后内容与样式恢复。
- [ ] 打开 `stray-brackets.md` 预览：立刻出画面（线性化之前这里会卡十秒以上），内容为一串字面 `[`。
- [ ] 未闭合标记：写一段 `**没闭合` 和 `` `也没闭合 `` 的文本，预览里按字面显示，不会吞掉后面的内容。
- [ ] 参差表格（某一行比表头多一列）：列数按最宽行，空单元格的显示与改动前一致。

### 模态占位（P0-05）

关联提交：软渲染下 `KeyboardOwner::covers_window()` + 占位（见"已验证"表补记）

- [ ] `COBDECK_FORCE_SOFTWARE=1` 打开设置/命令面板：背景是整块主题底色 + 标题栏，没有终端/编辑器/侧栏/状态栏透出；关闭后原布局立即恢复。
- [ ] 打开右键菜单、主题下拉、分支下拉、行内重命名：背景保持实时内容（这些表面不应触发占位）。
- [ ] 有 GPU 的机器重复：任何对话框下背景与改动前一致（占位只在软渲染生效）。
- [ ] 对话框打开期间拖动/缩放窗口：对话框保持居中；关闭后终端尺寸、光标位置正确（占位期间不发 resize）。
- [ ] 设置页连续开关对话框 10 次：无闪烁、无残留占位、焦点回到原处。

### 软渲染阴影（P1-09）

关联提交：`elevation_for` 单层短模糊（见"已验证"表补记）

- [ ] `COBDECK_FORCE_SOFTWARE=1`：命令面板、设置、确认框仍有可见的轻微投影，不是完全平的；与改动前逐屏对比只差阴影厚度。
- [ ] 有 GPU 时：阴影与改动前一致（仍是两层宽模糊）。
- [ ] 聚焦输入框：软渲染下仍有细环，但光晕更紧。

### 帧发布与通知（P2-16 / P2-17）

关联提交：`Frame::shows_same_picture` + `FrameSink` 基线、wake/事件循环早退（见"已验证"表补记）

- [ ] 终端静置时 `frame budget` 不再每 300 帧刷（无输出 = 无发布、无 notify）。
- [ ] 只产生 OSC 应答/标题更新、或 `printf '\r'` 重绘同一屏：不出现新的整窗重绘；状态栏标题仍更新（Meta 事件独立于帧）。
- [ ] `while(1){echo x}`：画面按帧率推进，不卡、不丢字；`terminal paint` 均值不升高。
- [ ] Agent 状态变化（启动/退出 claude 等）：侧栏徽标仍在 ~250 ms 内更新（`meta_key` 变化必须仍 notify）。
- [ ] 复制到剪贴板（OSC 52）后：窗口不因该事件重绘。
- [ ] 切换主题后终端颜色立即更新（调色板变化会改变 cells 的 fg/bg，必须发布）。
- [ ] 滚轮回看、拖滚动条、滚到底部后继续输出：画面更新与跟随都正确。

### Markdown 预览虚拟化（P0-01 第二步）

关联提交：预览改为 `gpui::list` + `ListState`，按块渲染（见"已验证"表补记）

先按上一节的命令生成 `preview-370k.md` 和 `stray-brackets.md`。

- [ ] 打开 `preview-370k.md`（`Ctrl+Shift+V`）：首屏立即出现；继续滚动整篇顺畅，块在可视区边缘出现时没有空白、重叠或闪烁。
- [ ] 滚到文档中部后，在末尾连续输入几十个字符：视图停留在原来的块附近（内容整体位移可接受），不跳回顶部；滚动位置不逐帧抖动。
- [ ] 拖动编辑器分界线改变面板宽度：每块重新折行，高度重新测量，无裁切/重叠；滚动位置合理。
- [ ] 逐屏对比改动前后：标题字号/粗体、**粗体**、*斜体*、`行内代码`、链接下划线、引用竖线、嵌套列表缩进、表格边框、围栏代码块 token 配色完全一致；上下留白与块间距一致。
- [ ] 链接点击：段落、列表项、表格单元格、引用行各点一次，都打开对应 URL（重点验按块编号的 `link_id`）。
- [ ] 打开设置切换主题（预览保持打开）：代码 token、行内代码底色、链接颜色立即跟着变。
- [ ] 空文档显示"Nothing to preview"；超过 512 KB 的文档显示超限提示（与改动前一致）。
- [ ] 打开 `stray-brackets.md`：立即出画面，内容为一串字面 `[`。

### 终端逐行 shape 缓存（P1-01 第三步）

关联提交：`TerminalPaintCache` 按行比较 cells（见"已验证"表补记）

- [ ] 同一屏内容与改动前逐像素对比：纯色背景、`ls --color`、`htop` 全屏 TUI 各一次，除选区外完全一致。
- [ ] CJK、emoji、组合字符、宽字符光标：改动前后逐屏一致；`fzf` / `vim` 里移动光标不出现列偏移。
- [ ] `COBDECK_FRAME_BUDGET=1`：`terminal paint` 均值明显低于 0.52 ms 基线，尤其 `yes` / 持续构建日志时。
- [ ] `while(1){echo x}` 连续输出：旧行不重影、不残影、不闪烁；停止输出后画面稳定。
- [ ] 拖动选区、悬停滚动条、光标闪烁：文字不闪、不偏移、不撕裂（这些重绘应复用已 shape 的行）。
- [ ] 滚轮回看历史、拖滚动条、滚到底部后继续输出：内容与跟随都正确，没有整屏重新 shape 造成的卡顿。
- [ ] 切换主题（字体/字号变化）：整屏重新 shape，颜色与字号正确；`Ctrl+-`/`Ctrl+=` 缩放同样正确。
- [ ] 拖动 splitter 改变列数、窗口跨不同 DPI 的显示器移动：不出现错位、残影或半行。

### 文件 watcher 上限与外部变更 worker（P1-04）

关联提交：`WatchBatch` 上限/哨兵 + 编辑器 `stat`/`read` 搬 worker（见"已验证"表补记）

- [ ] 工作区里跑一次 `cargo build`（10 万文件 fixture 更好）：FILES/GIT 正常更新，窗口不卡；`target/` 的写入不触发编辑器重读。
- [ ] 在 10 万文件 fixture 里 `git checkout` 一个大分支（超过 2048 条真实路径）：树只整体刷新一次，打开的编辑器仍收到外部变更提示，没有路径被吞掉。
- [ ] 打开一个 5 MB 文件后在外部覆盖它：干净文件自动重载、脏文件显示 Reload/Force；期间可拖动/滚动窗口，无可感知停顿。
- [ ] 外部修改后立刻在编辑器里保存：不出现旧内容覆盖新保存、不重复弹冲突横幅（快照 etag 校验）。
- [ ] 外部删除一个干净文件（`close_on_file_delete` 开启）：标签自动关闭；脏文件变 orphan 且不关闭。
- [ ] 在 `target/` 或 `node_modules/` 里制造大量写入：不触发 FILES 刷新或编辑器重读，CPU 无尖峰。

### GIT 行内动作与选择（P1-12）

关联提交：hover 行才构建 action + `Selection` 索引（见"已验证"表补记）

- [ ] 鼠标移到 GIT 文件行：三个动作按钮出现；移开消失；文件名列不左右跳动（固定槽位）。
- [ ] 快速在 20 行之间移动鼠标：动作始终在指针所在行，不残留在上一行。
- [ ] 悬停后点击暂存/取消暂存/查看 hunk/丢弃：只作用于该行；合并冲突行的 O/T 只出现在冲突行。
- [ ] 滚轮滚动列表而指针不动：动作跟随指针下的新行，不停留在滚动前的行。
- [ ] 2001 个变更下 Ctrl+A 全选后按方向键：选中高亮即时、无卡顿；折叠/展开 section 后选择仍正确。
- [ ] 右键菜单、键盘 Enter、Shift/Ctrl 点击的行为与改动前一致。

### Agent 元数据读侧（P1-07）

关联提交：`SessionMeta` 改存 `Arc`（见"已验证"表补记）

- [ ] 持续输出 `while(1){echo x}`：侧栏标题、Agent 徽标、状态仍在 ~250 ms 内更新，无明显延迟。
- [ ] Agent 启动/退出：徽标出现/清除的时机与改动前一致。
- [ ] 8 个 pane 同时输出：UI 线程 CPU 相比改动前下降；`frame budget` 的 `ui cpu` 不升高。
- [ ] 切换标签/工作区后：侧栏显示的标题与状态立即正确，不残留上一个 pane 的快照。

### 常驻小税（P1-10 / P2-06/11/12/13/19）

关联提交：tick 跟随帧间隔、屏幕轮询复用缓冲、`FilesServiceRef`、窗口尺寸节流、搜索门控、焦点重试上限、SSH 探针退避（见"已验证"表补记）

- [ ] `COBDECK_FORCE_SOFTWARE=1`，一个 pane 持续输出 `while(1){echo x}`：任务管理器里 UI 线程 CPU 相比改动前下降；`frame budget` 的 `frame interval` 仍约 33 ms。
- [ ] 拖动 splitter 改变终端宽度：网格仍实时跟随，松手后 PTY 尺寸在 ~150 ms 内同步；输出不丢、不重排错乱。
- [ ] 命令立即退出（`sh -c "echo hi"`）：最后一帧输出和退出状态仍在，不因 tick 变慢而丢尾部。
- [ ] 软渲染下 Agent 状态（启动/审批框/退出）仍在 ~250 ms 内反映到侧栏；8 个 pane 同时输出时 CPU 低于改动前。
- [ ] 远程窗口打开 FILES 面板，另一侧终端持续输出：面板滚动/拖分界线无每帧停顿；切换远端目录正常（不再每帧 clone `RemoteFs`）。
- [ ] 调整窗口大小后静置并重启：尺寸被记住；拖动过程中保存延迟最多 ~1.4 s，可接受。
- [ ] 在 SEARCH 面板搜索后切到 FILES 再切回：结果与查询仍在；修改查询后重新搜索正常；切换工作区后查询清空。
- [ ] 从 FILES 单击打开 Markdown 文件后立刻 `Ctrl+Shift+V`：编辑器已获得焦点，预览正常切换（3 帧内焦点请求成功）。
- [ ] 远程 pane 空闲 1 分钟后 Agent 探针降频：远端 `ps` 次数下降，启动新 Agent 后 ≤15 s 内出现徽标；软渲染下基础间隔 5 s。

---

### `tr()` 返回类型（P1-08 第一步）

关联提交：`tr` / `tr_status` / `tr_command` 返回 `&'static str`，共享 label helper 改为 `impl Into<SharedString>`（2026-11-11，纯机械改造，观感应零变化）

- [ ] 英文界面逐屏检查：侧栏、标签页、状态栏、FILES / SEARCH / GIT、设置页、右键菜单、命令面板、SSH 表单、各对话框按钮全部仍是英文，没有空标签或缺字。
- [ ] 设置 → LANGUAGE 切到中文，同样逐屏检查：所有文案是中文，切换立即生效（不需要重启）。
- [ ] 右键菜单（FILES / 标签 / 编辑器）与设置页快捷键页：菜单项文字完整，快捷键冲突的 `(!)` 标记仍正常出现。
- [ ] Agent 状态解释弹窗：键值两列完整（含 “Status” / “Decided by” 等键名），切语言后键名跟随语言。
- [ ] 状态栏：终端尺寸 `cols×rows`、编码 · 行尾、SSH 标签、Settings tooltip 的 “Ctrl+,” 提示都正确。

### 常驻 chrome 的元素 id 缓存（P1-08 第二步）

关联提交：`CobDeckApp::element_id(kind, model_id)` 缓存 `SharedString`；侧栏、tab、分屏手柄、窗格头共 15 处不再每帧 `format!`（2026-11-11，观感应零变化）

- [ ] 侧栏同时开 5 个工作区、每个 3–4 个会话：折叠/展开箭头、工作区选中态、悬停高亮、右键菜单（重命名/关闭工作区）都作用在正确的行上。
- [ ] 多个 tab：点击切换、中键/×关闭、右键重命名、拖动重排都正常；关闭中间一个 tab 后余下 tab 的交互不错位（id 按模型 id 而不是下标缓存）。
- [ ] 窗格头按钮（zoom、左右/上下分屏、以此目录打开工作区、关闭）逐个点击只影响自己的窗格；两个窗格并排时互不串。
- [ ] 拖动窗格标题交换 pane、拖动分屏手柄、双击分隔条还原 50%：命中区域与改动前一致（分屏手柄的 group 名同样来自缓存 id）。
- [ ] 长时间运行（1 小时、反复开关工作区/tab）：没有出现交互丢失或“点了没反应”（缓存不应随模型删除而失效到别的元素上）。

### 终端指针路径（P2-01 / P2-02）

关联提交：选区拖动只在命中格变化时重绘；cell 尺寸按字体缓存（2026-11-11）

- [ ] 拖选终端文本：选中范围与鼠标位置一致；同一格内轻微移动不再引起闪烁或整窗重绘（`COBDECK_FRAME_BUDGET=1` 时 `ui cpu` 不随抖动升高）。
- [ ] 选中后复制（`Ctrl+Shift+C`）：内容与拖动结果一致，跨行/多字节字符正常。
- [ ] 设置页把终端字号从 14 改成 18 再改回：网格列数、光标、选区立刻按新尺寸重排，不需要重启或切换标签。
- [ ] 改完字号后立刻点击终端定位光标、滚轮滚动：命中格正确（不是缓存了旧 cell 尺寸）。
- [ ] 切换主题（字体族变化的主题）：网格重新计算，字符不重叠、不裁切。

### 远程读取与 SSH worker（P2-20）

关联提交：`read_file` 的 decode/etag 进阻塞池；SSH runtime worker 按核数 2–8（2026-11-11）

- [ ] 远程窗口打开一个 5–10 MB 的文本文件，同时另一个 pane 持续 `while(1){echo x}`：输出不卡顿、终端不“冻住”，文件打开后内容与行尾、编码显示正确。
- [ ] 同一远程窗口同时打开 3–4 个大文件：都能完成，编辑器内容完整（无截断、无乱码）。
- [ ] 大文件的 Quick Diff/保存（etag 校验）：首次保存不报冲突；外部改动后再保存仍弹 Reload/Force 冲突横幅。
- [ ] 远程 pane 组（4 个 SSH 会话）同时有输出 + SFTP 列目录：没有整窗冻结点；任务管理器里 `cobdeck-ssh` 线程数与机器核数匹配（2–8）。

### 文件剪贴板写入线程（P2-21）

关联提交：FILES 复制/剪切的 CF_HDROP 写入改到一次性线程（2026-11-11）

- [ ] FILES 里复制 1 个文件后立刻切到 Explorer `Ctrl+V`：文件被粘贴（允许几毫秒延迟），不出现“剪贴板为空”。
- [ ] FILES 里剪切（`Ctrl+X`）多个文件后粘贴到 Explorer 的另一目录：文件被移动而不是复制。
- [ ] 另一个程序正占用剪贴板时连续按 `Ctrl+C`：界面不冻结（旧实现最多卡 60 ms），最终 Explorer 能粘贴到文件。
- [ ] 连续快速复制不同文件：最后一次复制的文件是 Explorer 粘贴到的文件（顺序不被线程打乱）。

### 终端滚动条的悬停与拖拽（P2-03）

关联提交：每个 pane 每帧注册的 3 个 window 级鼠标监听改为「仅拖动中注册 2 个」，悬停态改由 `render` 从指针位置推导（2026-11-11）

- [ ] 指针进入右侧滚动条带（约 6 px）：1 px 指示条立刻变宽；移回文本区、移到相邻 pane、移出窗口后都恢复 1 px（新推导逻辑最容易回归的就是「移出后仍加宽」）。
- [ ] 按住指示条拖动：指示条跟随指针；把指针拖出 pane（左侧栏、右侧 dock、窗口外）时仍跟随，松手立即停止。
- [ ] 拖动中把指针拖回 pane 内继续拖：仍然跟手，不跳、不回弹、不出现两段式抖动（pane 内由元素事件、pane 外由窗口监听处理，同一位置不得处理两次）。
- [ ] 在 pane 外松手后再移动鼠标：终端不再跟着滚动（`grab` 已释放）；随后点击、拖选区、右键粘贴都正常。
- [ ] `COBDECK_FORCE_SOFTWARE=1`，4 个 pane，快速晃动鼠标穿过它们但不点击：UI 线程 CPU 低于改动前；`frame budget` 的 `frame interval` 仍约 33 ms。
- [ ] 运行 `vim` / `htop`（alt screen、鼠标上报）时右侧没有指示条：指针移到右边缘不出现指示条，滚轮仍交给程序。

---

## 已验证

| 日期 | 审计 ID | 提交 | 结论 | 验证人 |
| --- | --- | --- | --- | --- |
| | | | | |
