# libghostty-vt 集成：待验证与未完成清单

更新于 2026-11-21。对应分支 `feat/libghostty-vt`（feature `vt-ghostty`，默认关闭）。
背景、实测数字与设计见 [LIBGHOSTTY-VT.md](LIBGHOSTTY-VT.md) §12。

标记：`[ ]` 待做 / `[~]` 部分完成 / `[x]` 已完成。按“是否阻塞默认启用”排序。

## A. 阻塞默认启用（P0）

### A1. S2 输入迁移（最大的用户可见缺口）

- [ ] `encode_key` 换成 Ghostty key encoder；`Modes.kitty_keyboard` 真正被消费。
- [ ] 保持 `alt_esc_prefix = true`（探针里库默认是 false，`Alt+1` 只发 `1`，会让人以为 Alt 绑定坏了）。
- [ ] 保留 `win32_input`（DECSET 9001）记录编码路径与 **lone ESC** 处理（中英文弯引号的历史 bug）。
- [ ] 优先级固定：`win32_input` 开 → 记录编码；否则 → Kitty/xterm 编码；不得混发。
- [ ] 回归矩阵：死键、AltGr、IME 提交、`Shift+Enter`、`Ctrl+Enter`、左右修饰键、`Esc`/`Ctrl+[`、中文弯引号、鼠标与粘贴（保持现有编码）。
- [ ] 每次 `set_from_terminal` 后重设 `OPT_MACOS_OPTION_AS_ALT`（Windows 上保持关闭）。
- [ ] 现有设置页快捷键与两段式前缀不受影响（应用层 `capture_key` 先于终端），需补一条回归说明。

### A2. 收窄时的顶部折行（唯一已知行为回归）

- [ ] `conpty_resize_updates_dimensions_and_keeps_the_prompt` 在 Ghostty 下失败：prompt 起点被推进 scrollback。
- [ ] 方案二选一：在 Ghostty 侧用 scroll/reflow 组合补偿，或接受差异并写入 LIMITATIONS（同时撤回 `docs/RESIZE.md` 的对应承诺）。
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

- [ ] `scripts/build.ps1` / 打包是否暴露 `--features vt-ghostty`。
- [ ] release + `scripts/verify-portable.ps1`（带 feature）通过；确认导入 DLL 仍全部属于 Windows。
- [ ] About/第三方许可加入 libghostty-vt 的 MIT 声明。
- [ ] 决定默认后端与切换方式（feature 默认值 / UI 开关 / 仅开发者构建）。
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
- [x] `cargo test -p cob-term --features vt-ghostty` 40 passed；`cob-session` 55 passed / 1 known gap。

## F. 复现命令

```powershell
# 构建（Windows GNU，先 . scripts\env.ps1）
cargo build -p cobdeck --features vt-ghostty
cargo build -p cobdeck --release --features vt-ghostty

# 测试
cargo test -p cob-term --features vt-ghostty        # 40
cargo test -p cob-session --features vt-ghostty     # 55 + 顶部折行已知失败
cargo test --workspace --no-run                     # 两种 feature 都能编译

# 软件渲染策略冒烟
$env:COBDECK_FORCE_SOFTWARE = '1'
$env:RUST_LOG = 'cobdeck=debug'
.\target\release\cobdeck.exe
```
