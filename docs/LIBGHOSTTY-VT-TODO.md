# libghostty-vt 集成：待验证与未完成清单

更新于 2026-12-09。`vt-ghostty` 已是 `cob-term` / `cob-session` 的 Cargo 默认
feature；普通 build/test/run 与脚本使用同一后端。缺少原生库时构建直接失败，
`COBDECK_TERM_BACKEND=alacritty` 只保留到删除回退内核的迁移阶段。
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
  - [ ] **Windows 11 + 搜狗输入法待验证（2026-11-23）**：终端/agent 输入区先提交“你好”，再输入 `shijie`（应用预编辑为空，搜狗在独立弹窗显示拼音）；按 `Backspace` 必须只编辑拼音，“你好”不能被删除。
  - [ ] **Windows 11 + 搜狗输入法待验证（2026-11-23）**：同一组合态下按 `Enter` 必须由搜狗提交当前字母，不能发送 agent prompt；commit 完成后再按 `Enter` 才发送输入。同时回归微软拼音和英文键盘，确认组合态不会卡住。
    - 2026-11-24 已定位阻塞原因：GPUI 0.2.2 的 Windows 按键路径把 `VK_PROCESSKEY` 还原后交给应用，off-the-spot 的搜狗在组合态下收不到 Backspace/Enter（也不会发送 marked text）；在升级或补丁 gpui 之前，上面两项必然失败。根因、临时规避和上游修复见 [LIMITATIONS.md](LIMITATIONS.md) 的同名条目。
    - 2026-11-25 master 已换 gpui-fast 0.1.19（含该修复）：虚拟机 dev 构建中组合态 Backspace 已确认正常；`Enter` commit、微软拼音与英文键盘回归通过后勾选上面两项。
    - 2026-11-25 终端面板改为 ELYTerminal 的模型：不再用组合态拦截按键，任何到达 `TerminalView` 的 `KeyDownEvent`（除 `prefer_character_input`）都发给 shell，`ime_preedit` 只负责绘制与候选窗定位。此前上一版在组合提交/取消后残留组合标志，会出现“输入结束后 Backspace/Enter/方向键突然失灵”。仍需人工回归：提交“你好”后立即按 Backspace 能删字、组合态 Backspace 只删拼音、Enter 由输入法提交。
  - [ ] **Windows 虚拟机 + 搜狗输入法逐键输入延迟待定位和优化（2026-11-23）**：用户报告 CobDeck 输入明显卡顿，而同机 VS Code 流畅。2026-11-24 代码复查修了两处应用层问题（软渲染适配器判定、输入路径的冗余整窗重绘），并在本 VM 做了逐键采样与帧成本测量；理由与限制见 [PERF-NO-GPU-2026-11-12.md](PERF-NO-GPU-2026-11-12.md) §5，复现、采样与验收项见 [PERF-VERIFY.md](PERF-VERIFY.md) 的「Windows VM + 搜狗输入法逐键延迟」。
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
- [x] 打包：默认包复制 `LICENSES\libghostty-vt.txt`，并在 `PORTABLE.txt` 注明默认终端内核。
- [x] 设置页 About 增加“终端内核”一行（`libghostty-vt 1.0.1 (MIT, experimental)` / `alacritty_terminal 0.26`）。
- [x] release + `scripts/verify-portable.ps1`（带 feature）通过（2026-11-21：`-Release -Package -Ghostty`，26 个导入全部为 Windows 系统 DLL，含 `ntdll`；`LICENSES\libghostty-vt.txt` 与 `PORTABLE.txt` 声明均已生成）。
- [x] 默认后端：2026-12-09 起 `vt-ghostty` 是 `cob-term` / `cob-session` 的 Cargo 默认；裸 cargo 命令不再依赖脚本传 feature，缺库直接失败，`-Alacritty` 通过迁移环境变量显式切回。
- [ ] 若 MSVC 目标要支持：DLL 侧载与每个测试二进制的 DLL 复制。

## B. S1 遗留（不阻塞启用，但影响收益）

- [x] `FrameCell` 字素扩展：`zero: Box<[char]>`（空切片不分配；`FrameCell` 不再 `Copy`），UI 绘制/选区/帧比较同步改；DEC 2027 创建时经 `MODE_DEFAULT` 默认开启。`a_zwj_emoji_family_stays_in_one_cell` 覆盖 7 码点家庭 emoji 单 cell。alacritty 后端也改成可变尾部（行为不变）。
- [x] DA 身份钉死：新增 `device_attribute_identity_is_pinned`，钉住 DA1 `?62;22`（VT220 + ANSI color，比 alacritty 的 `?6c` 更强）、DA2 `>1;0;0c`、DA3、XTVERSION `CobDeck`；vendor 升级若改默认会直接失败。
- [x] 搜索语义：`SearchMatch` 增加 `end_line`，跨软折行命中在 UI 里完整高亮/选区；非 ASCII 查询按 lower/upper/title 变体合并补偿库的 ASCII-only 折叠；20k 行实测 17–61 ms（预算 250 ms）。剩下：混合大小写非 ASCII 词（`éCOLE`）仍可能漏，已写入 LIMITATIONS。
- [ ] `dump()` 走逐 cell grid ref，仅适合诊断；如需导出改 formatter。
- [x] Kitty graphics 策略：定为“接受但空白”。实测 `storage limit=0` 时库完全静默（客户端只能等超时），小 limit 会回 `ENOMEM`（误导），都更糟；保留默认 10 MB 并回 `OK`，用 `kitty_graphics_answer_ok_without_rendering` 钉住。
- [ ] 同步输出 hold 期间的 agent 轮询已加门控（`!terminal.synchronized()`），需在真实 SSH/Claude Code 下复核徽章不闪。
- [ ] 内存使用查询（`DATA_MEMORY_USAGE` 需要 sized struct）若要做诊断面板再补。
- [x] `ACTIVE_SCREEN` 越界读（2026-11-22）：库写 4 字节枚举，曾读进 1 字节 `bool`，踩坏相邻栈变量，导致 `mouse_mode`/`alternate_screen` 随机；Codex 滚轮变成 Up/Down 就是它。已改为 `i32` 并加回归测试。
- [ ] 字素簇的鼠标/光标映射：2027 开启后一个 cell 可含多个码点，`char_index`/`row_content_end` 仍按字符计数；宽字符原有处理未变，但 emoji 密集行上的点击定位、输入行镜像需实机复核。
- [ ] 搜索的混合大小写非 ASCII 词（`éCOLE`）：lower/upper/title 变体覆盖不到，需要上游 Unicode 折叠能力；已写入 LIMITATIONS。

## C. S3 清理（明确暂缓：能不删就不删）

- [ ] 删除 `vendor/alacritty_terminal`、`[patch.crates-io]`、双后端：Windows GNU Ghostty 已由 CI 锁定；Linux/macOS 若进入正式发布矩阵，先补齐各自的 Ghostty 库构建/分发。
- [ ] Linux（Zig 0.17 或发行版包）/ macOS（XCFramework）构建与分发。
- [ ] 删除后同步更新 `docs/LIMITATIONS.md`（第 15/17/18 行）、`docs/RESIZE.md`、`docs/BUILD.md`、`CLAUDE.md`。
- [~] `scripts/test.ps1` 已有 `-Ghostty` 开关（一次跑一个后端）；是否合并成一条命令跑两遍矩阵，等收口时再定。

## D. S4 可选（独立排期，不与启用捆绑）

- [ ] 亚行平滑滚动（RenderState overscan + 滚轮动画）。
- [ ] Kitty graphics 渲染（解码、缓存、裁剪、滚动同步；ConPTY APC 先验证）。
- [ ] selection 迁移到内核 selection（应用层选区已可用，非必须）。
- [ ] 搜索增量：search 仍在 actor 命令处理里同步跑完（20k 行约 17–61 ms，会短暂占住 actor）；改成 `ghostty_search_tick` 分片推进。大小写变体折叠已完成。
- [x] 字素 UI：随 B 的字素扩展一起完成——`push_text_into` 按整簇绘制，宽字符 spacer 与选区不变。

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
- [x] S1 遗留第一批：可变字素 + DEC 2027、跨折行搜索与 Unicode 变体折叠、Kitty graphics/DA 策略钉死。
- [x] `cargo test -p cob-term --features vt-ghostty` 51 passed；`cob-session` 56 passed；`cobdeck` 290 passed。

## F. 复现命令

```powershell
# 构建（Windows GNU，先 . scripts\env.ps1）
cargo build -p cobdeck --features vt-ghostty
cargo build -p cobdeck --release --features vt-ghostty
.\scripts\build.ps1 -Release -Package -Ghostty      # 脚本 + 打包/导入表检查

# 测试
cargo test -p cob-term --features vt-ghostty        # 51
cargo test -p cob-session --features vt-ghostty     # 56（与默认后端相同）
.\scripts\test.ps1 -Ghostty                         # 整个 workspace（cobdeck/vt-ghostty）
cargo test --workspace --no-run                     # 两种 feature 都能编译

# 软件渲染策略冒烟
$env:COBDECK_FORCE_SOFTWARE = '1'
$env:RUST_LOG = 'cobdeck=debug'
.\target\release\cobdeck.exe
```
