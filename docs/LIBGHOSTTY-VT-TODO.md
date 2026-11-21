# libghostty-vt 集成：待验证与未完成清单

更新于 2026-11-21。对应分支 `feat/libghostty-vt`（feature `vt-ghostty`，默认关闭）。
背景、实测数字与设计见 [LIBGHOSTTY-VT.md](LIBGHOSTTY-VT.md) §12。

标记：`[ ]` 待做 / `[~]` 部分完成 / `[x]` 已完成。按“是否阻塞默认启用”排序。

## A. 阻塞默认启用（P0）

### A1. S2 输入迁移（最大的用户可见缺口）

第一批已完成（2026-11-21）：program 打开 Kitty 协议后 `encode_key` 走库的 key encoder，其余程序字节不变。

- [x] `Modes.kitty_keyboard` 真正被消费；flags 非零时 `encode_key` 交给 `ghostty/keys.rs`。
- [x] 保持 `alt_esc_prefix = true`（库默认 false，`Alt+1` 只发 `1`）。
- [x] 保留 `win32_input`（DECSET 9001）记录编码路径与 **lone ESC** 处理。
- [x] 优先级固定：`win32_input` 开 → 记录编码；否则 Kitty 开 → 库 encoder；否则 → 原 xterm 编码；不混发。
- [x] Windows 上 `OPT_MACOS_OPTION_AS_ALT` 固定关闭（encoder 创建时设置一次；没有用 `set_from_terminal`，所以不存在被重置的问题）。
- [x] 单元测试覆盖：Ctrl+I/Tab、Shift+Enter、Esc/`Ctrl+[`、非拉丁字符、9001 优先、flags 经终端到帧。
- [ ] 真实键盘回归矩阵：死键、AltGr、IME 提交、`Ctrl+Enter`、左右修饰键、中文弯引号、鼠标与粘贴。
- [ ] 按键 release/repeat：目前只发 press，`REPORT_EVENTS` 程序收不到抬起事件；需要 UI 补事件或把编码路由进 actor。
- [ ] DEC 66 / modifyOtherKeys 未进 `Modes`，encoder 这两项保持库默认。
- [x] 设置页快捷键与两段式前缀不受影响：`capture_key` 挂在窗口根 `capture_key_down`，先于终端焦点路径并 `stop_propagation`（已写入 `LIBGHOSTTY-VT.md` §7.6）。

### A2. 收窄时的顶部折行（唯一已知行为回归）

已结论（2026-11-21）：接受差异并记录，等待内核提供网格边界接口。

- [x] 定位根因：pane 窄于 `PTY_MIN_COLS`（20 列）时 PTY 仍按 20 列运行，ConPTY 的 20 列重绘在更窄的网格里折行上滚；不是 Ghostty reflow 丢行（纯 `60→12` reflow 探针内容完整，开头仍在视口）。
- [x] 试过 `resize_pull_scrollback = true`：对 ConPTY 重绘无效（重绘按自己的 20 列缓冲覆盖），维持本地 `false`。
- [x] `conpty_resize_updates_dimensions_and_keeps_the_prompt` 改为按后端分支断言：alacritty 仍断言 prompt 开头可见；Ghostty 断言开头在 scrollback、向上滚动可见、拉宽后完整。
- [x] 写入 `docs/LIMITATIONS.md` 与 `docs/RESIZE.md`；两个后端 `cob-session` 均 56 passed。
- [ ] 若后续 libghostty-vt 暴露网格/视口边界改写接口，再实现等价修复；vendor 升级时复查（`LIBGHOSTTY-VT.md` §12.4）。
- [ ] 删除 vendor 补丁前，先移植/保留三个 vendor 测试的语义。

### A3. 真实环境冒烟

- [ ] 真实 SSH 主机：`vim` / `htop` / Claude Code / tmux 下的 resize、`pull=true`、OSC 52、agent 徽章。
- [ ] 多宿主窗口：多 host + 多 workspace + “移到新窗口”，确认 `SessionHandle` 迁移后各 pane 正常。
- [ ] Windows Server 2019（10.0.17763）虚拟机、无 GPU：
  - [ ] 日志出现 `renderer: adapter is Microsoft Basic Render Driver`（WARP）。
  - [ ] 日志出现 `renderer: software rendering (...); terminal frames are capped at 30 fps`。
  - [ ] 1809 的 ConPTY 下 resize（拖窄/拉高）无重复、prompt 不丢。
  - [ ] `backdrop` 走 Win10 accent policy 分支，不出现透明/黑屏。
- [ ] 说明：Server Core（无桌面体验）不在支持范围。

### A4. 发布与产品接线

- [x] `scripts/build.ps1 -Ghostty`（debug/release/package/run 都传 `--features vt-ghostty`）。
- [x] `scripts/test.ps1 -Ghostty`（工作区用 `--features cobdeck/vt-ghostty`，单包用 `vt-ghostty`）。
- [x] 打包：`-Package -Ghostty` 复制 `LICENSES\libghostty-vt.txt`，并在 `PORTABLE.txt` 注明实验内核。
- [x] 设置页 About 增加“终端内核”一行（`libghostty-vt 1.0.1 (MIT, experimental)` / `alacritty_terminal 0.26`）。
- [x] release + `scripts/verify-portable.ps1`（带 feature）通过（2026-11-21：`-Release -Package -Ghostty`，26 个导入全部为 Windows 系统 DLL，含 `ntdll`；`LICENSES\libghostty-vt.txt` 与 `PORTABLE.txt` 声明均已生成）。
- [ ] 决定默认后端与切换方式（feature 默认值 / UI 开关 / 仅开发者构建）；当前 feature 默认关闭，等 A3。
- [ ] 若 MSVC 目标要支持：DLL 侧载与每个测试二进制的 DLL 复制。

## B. S1 遗留（不阻塞启用，但影响收益）

- [ ] `FrameCell` 字素扩展（`zero: [char; 2]` → 可变字素），同时改 UI 绘制、选区、`shows_same_picture`；完成后才开启 DECSET 2027（当前 ZWJ 簇截断到 3 个码点）。
- [ ] DA 身份显式钉死（当前用库默认 `CSI ? 62 ; 22 c`；XTVERSION 已回 `CobDeck`）。
- [ ] 搜索语义：ASCII-only 大小写折叠、跨折行命中（`SearchMatch` 只能表达单行）、10k 行 250 ms 预算复测。
- [ ] `dump()` 走逐 cell grid ref，仅适合诊断；如需导出改 formatter。
- [ ] Kitty graphics 策略：渲染未接前，TUI 目前会收到 `OK` 但画面空白；`storage limit = 0` 时库静默不应答。需要在“明确拒绝”和“接受但空白”之间做决定。
- [ ] 同步输出 hold 期间的 agent 轮询已加门控（`!terminal.synchronized()`），需在真实 SSH/Claude Code 下复核徽章不闪。
- [ ] 内存使用查询（`DATA_MEMORY_USAGE` 需要 sized struct）若要做诊断面板再补。

## C. S3 清理（明确暂缓：能不删就不删）

- [ ] vendor `alacritty_terminal`、`[patch.crates-io]`、双后端：**Windows/Linux/macOS 三平台 Ghostty 全绿后再议**。
- [ ] Linux（Zig 0.17 或发行版包）/ macOS（XCFramework）构建与分发。
- [ ] 删除后同步更新 `docs/LIMITATIONS.md`（第 15/17/18 行）、`docs/RESIZE.md`、`docs/BUILD.md`、`CLAUDE.md`。
- [ ] `scripts/test.ps1` 增加双后端矩阵或收口为单后端。

## D. S4 可选（独立排期，不与启用捆绑）

- [ ] 亚行平滑滚动（RenderState overscan + 滚轮动画）。
- [ ] Kitty graphics 渲染（解码、缓存、裁剪、滚动同步；ConPTY APC 先验证）。
- [ ] selection 迁移到内核 selection（应用层选区已可用，非必须）。
- [ ] 搜索增量（feed/tick）与大小写折叠封装。
- [ ] 字素 UI（与 B 的字素扩展合并）。

## E. 已完成（供对照）

- [x] 内核替换：终端/渲染快照/滚动/搜索/模式/调色板/同步输出/效果回调。
- [x] DECSET 9001 扫描器；RENDER_HOLD 帧缓存 + 150 ms 释放。
- [x] reflow / flood 回归（每个 token 恰好出现一次）移植并通过。
- [x] Windows 本地 ConPTY 接 `resize_pull_scrollback = false`；SSH/Unix 保持 `true`。
- [x] `Terminal` 在 actor 线程内构造；多线程并发压测通过。
- [x] 每 pane 内存约为 alacritty 的 1/3；release exe +2.1 MiB。
- [x] 本地真实窗口冒烟（含强制软件渲染策略）。
- [x] S2 输入第一批：Kitty 协议交给库的 key encoder；`win32_input`/xterm 路径逐字节不变。
- [x] 顶部折行差异：按后端分支断言，写入 `LIMITATIONS.md` / `RESIZE.md`，两个后端 `cob-session` 均 56 passed。
- [x] 发布接线：`build.ps1 -Ghostty`、`test.ps1 -Ghostty`、`LICENSES\libghostty-vt.txt`、`PORTABLE.txt`、About 内核行；`-Release -Package -Ghostty` 通过。
- [x] `cargo test -p cob-term --features vt-ghostty` 46 passed；`cob-session` 56 passed。

## F. 复现命令

```powershell
# 构建（Windows GNU，先 . scripts\env.ps1）
cargo build -p cobdeck --features vt-ghostty
cargo build -p cobdeck --release --features vt-ghostty
.\scripts\build.ps1 -Release -Package -Ghostty      # 脚本 + 打包/导入表检查

# 测试
cargo test -p cob-term --features vt-ghostty        # 46
cargo test -p cob-session --features vt-ghostty     # 56（与默认后端相同）
.\scripts\test.ps1 -Ghostty                         # 整个 workspace（cobdeck/vt-ghostty）
cargo test --workspace --no-run                     # 两种 feature 都能编译

# 软件渲染策略冒烟
$env:COBDECK_FORCE_SOFTWARE = '1'
$env:RUST_LOG = 'cobdeck=debug'
.\target\release\cobdeck.exe
```
