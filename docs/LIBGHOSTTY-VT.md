# 终端内核升级：libghostty-vt 集成评估与迁移方案

更新于 2026-11-21（评审修订版）。本文回答一个问题：**CobDeck 的 pane 是伪终端，能否把 VT 内核从 `alacritty_terminal` 换成 Ghostty 的 `libghostty-vt`，换来更顺、更好用的终端交互？**

- **结论**：可以换，架构上已经留好接缝（[ARCHITECTURE.md](ARCHITECTURE.md) 的“替换终端内核”、[README](../README.md) 路线图第 5 条）。但换之前必须先做 **Option 0 成本对照**：本仓库已 vendored `alacritty_terminal`，三个定点 patch（no-pull、CSI 16/18/19 t、Kitty 键盘）约 1–2 周即可覆盖今天最痛的三项；只有 Option 0 无法满足目标，或长期维护原生库可接受时，才进入迁移。
- **值不值得**：真正收益是 ConPTY no-pull、像素尺寸查询、Kitty 键盘、字素/同步输出正确性、搜索与滚动的增量能力；**不是帧率**。`libghostty-vt` 是无窗口、无 PTY、无渲染器的 VT 内核，换它不等于换 Ghostty 的 GPU 渲染。
- **成本**：Option 0 约 1–2 周；Option 1 约 3–5 周（S0 2–3 天 + S1 1–2 周 + S2 1 周 + S3 1 周 + 缓冲），另加长期原生依赖、ABI 与双后端维护。
- **前提**：S0 必须证明链接、取帧成本、resize 行为、键位映射与搜索可读性；本机 Windows GNU 是主路径，官方提供 `x86_64-windows-gnu` 预编译包。
- **何时不做**：只缺一两个转义序列 → 选 Option 0；不接受原生库、Linux/macOS 的 Zig 依赖或双后端期 → 保持 alacritty + 定点 patch；痛点是绘制/输入延迟 → 先做帧预算与 GPUI/ConPTY 剖析，换内核没有直接帮助。

## 0. 术语与阶段

- **链接（linking）**：构建期把静态库/导入库接进 exe；**超链接（hyperlink）**：OSC 8 单元格链接。本文不再混用。
- **hold**：`RENDER_HOLD`（同步输出冻结）与 `HoldResize`/`HoldPty`（拖动分割线时冻结 grid/PTY）是两个无关机制，正文分别限定。
- **回拉（pull）**：窗口增高时从 scrollback 拉行；代码语境写 `RESIZE_PULL_SCROLLBACK` 或 pull。
- **首期 = S1–S3**，**第二期 = S4**；**spike** 专指 S0 限时探针；**冒烟（smoke）** 专指真实窗口手动验收。

## 1. 事实边界

libghostty-vt 1.0.1（[文档](https://lib.ghostty.org/vt/index.html)、[安装](https://lib.ghostty.org/vt/installing.html)）。下列外部事实按官方文档核对，S0 仍需以实际产物复核：

| 项目 | 结论 |
| --- | --- |
| 许可 | MIT |
| 稳定性 | C ABI 从 1.0 起稳定，1.x 只加函数/类型/枚举/定长结构体尾部字段；**snapshot 字节不在 ABI 承诺内** |
| 规模 | 文档索引列出 214 个导出符号；实际迁移子集（terminal、render state、row/cell、search、key/mouse encoder、grid ref/style、mode）约 60+，另有需手工转录的定长 struct/union |
| 提供 | 终端状态（屏幕、scrollback、光标、模式）、RenderState（脏行/行 id/overscan）、按键/鼠标/粘贴编码、搜索、选区、snapshot、Kitty graphics、glyph protocol、formatter |
| 不提供 | 窗口、GPU 绘制、PTY、剪贴板、通知；这些通过 effect 回调交还宿主（官方列出 19 个，S0 以头文件核对全部名称） |
| Windows 分发 | 官方预编译 `x86_64-windows-gnu` / `aarch64-windows-gnu` zip，含 DLL、导入库、静态库、头文件 |
| 静态库限制 | 支持 clang / mingw / Zig；**MSVC 的 link.exe 不接受该静态库**，MSVC 目标只能用 DLL |
| 构建依赖 | 从源码构建才需要 Zig 0.17；Windows 预编译包不需要 Zig |
| Linux/macOS | Linux/FreeBSD 无官方预编译，需源码构建（Zig 0.17）或发行版包；macOS 官方 installing 页提供 XCFramework 静态库（S0 复核具体切片） |
| 社区封装 | `libghostty-vt` Rust 安全封装（crate，最新 0.2.2）非官方、自述 API 未稳定，仅作 spike 参考，不作生产依赖 |

**坑**：不显式设置 scrollback 上限，历史会按默认 10,000 字节（页粒度向上取整）被截断；CobDeck 当前默认 10,000 行，必须换算并同时设置行数与字节上限。

## 2. 现有接缝与真实影响面

`cob-term` 是全仓库唯一依赖 VT 内核的 crate（`crates/cob-term/Cargo.toml`：`alacritty_terminal 0.26` + `parking_lot`，另有 `vendor/alacritty_terminal` 的顶部折行补丁）。会话 actor 是唯一写者，UI 只消费不可变 `Frame`；`FrameSink` 用 `shows_same_picture` 去重，至多每 8 ms 发布一次（软件渲染 33 ms）。

### 2.1 方法映射（S1 的退出条件以此表为准）

原文的 `new, feed, resize, ...` 省略号掩盖了 actor 与 UI 实际调用的方法。下表是完整清单；“模拟”表示在新后端内实现等价行为并保留测试：

| `cob-term` 方法 | 用途 | Ghostty 映射 | 迁移动作 |
| --- | --- | --- | --- |
| `new(cols, rows, scrollback)` | 建终端 | `ghostty_terminal_new` + 选项 | 在 session 线程闭包内构造；设置 scrollback 行/字节上限、pull 策略 |
| `feed(bytes)` | 唯一写入口 | `ghostty_terminal_vt_write` | 同步 effect 回调；禁止回调内重入/阻塞 |
| `resize(cols, rows)` | grid 尺寸 | `ghostty_terminal_resize(cols, rows, cell_w, cell_h)` | 像素尺寸一并传入 |
| `set_cell_size(w, h)` | 字体/DPI 像素 | 同上 | **grid 尺寸未变也要调用**，否则 CSI 14/16 t 用旧像素 |
| `frame()` | 全量视口快照 | `ghostty_render_state_update` + 行/cell 迭代 | 保持全量快照；`RENDER_HOLD` 期间返回缓存 |
| `scroll/scroll_to/scroll_to_bottom` | 视口滚动 | `ghostty_terminal_scroll_viewport` | 先钉死 delta 符号约定 |
| `search` | 可见屏 + scrollback | `ghostty_search_*`（S1 就采用） | 不逐 cell 用 grid_ref；跨折行需扩 `SearchMatch` |
| `dump/visible_lines/visible_lines_into` | 测试、agent 屏幕 | grid 行读取 / formatter | S0 证明最旧 10k 行可读 |
| `modes()` | UI 输入编码 | `DATA_MODE` 逐项读 | 扩 `Modes` 字段；表驱动测试 |
| `mode()` -> `TermMode` | actor/测试 | — | 改为后端无关类型；这是公开 API 变更 |
| `generation()` | 帧/重绘 | 自有计数 | 保持 |
| `note_pty_resize()` | resize 后状态 | 自有标志 | 保留 |
| `settle_post_resize_repaint()` | 顶部折行修复后的重绘 | 无等价物 | 先移植 3 个 vendor 测试，再决定是否 no-op |
| `flush_sync_if_expired()/flush_sync()` | 同步输出兜底 | `RENDER_HOLD` + 定时清模式 | 超时值见 §7.3 |
| `set_palette()` | 主题 | `OPT_COLOR_*` | 只保留一个颜色权威（§7.4） |

### 2.2 生命周期与线程

`Terminal::new` 与首次 `publish_now()` 目前发生在 **spawning 线程**，随后才 `thread::Builder::spawn`（`crates/cob-session/src/actor.rs:767,809`）。Ghostty 的 terminal/render-state 句柄是 `!Send + !Sync`，所以：

- 必须在 `thread::Builder` 闭包内构造 Ghostty terminal、`publish_now()`，再进入 `actor.run`；构造失败经 `SessionEvent` 报告并让 spawn 失败。
- 不得为 `Actor` 写 `unsafe impl Send`；这属于未定义行为。

### 2.3 会变的公开类型

“公开 API 不变”只对 `Frame` 的消费方式成立，以下类型必须变：

- `Modes`：新增 `kitty_keyboard: u8`（S1），S2 再补 keypad、backarrow、modifyOtherKeys、numlock 等编码所需字段；`win32_input` 保留，但改由 `cob-session` 的 9001 扫描器提供（§7.6）。
- `FrameCell`：若保留字素收益，`zero: [char; 2]` 需扩为可变字素存储（如 `graphemes: Arc<str>`），并纳入 `shows_same_picture` 与 UI 文本绘制；否则删掉该收益。
- `Frame.history_size`/`display_offset`：保留字段名，但语义按 §7.7 固定，避免滚动条/滚轮公式漂移。
- `Terminal::mode()`：换成后端无关的公开类型，或收窄为测试接口。

### 2.4 影响面

`cob-term` 内部实现、`Modes`/`FrameCell` 公开类型、`encode_*` 适配、构建脚本；`cob-session` 需要改构造位置、9001 扫描、pull 选项、OSC 52 策略、同步输出期间的 agent 屏幕轮询；UI 侧 S2 才改输入编码。**“`cob-session` 不产生 diff”不再作为 S1 门槛**——它既做不到，也会掩盖必要的改动。

## 3. 收益与证据

第 1–3 条今天就影响用户；第 4–10 条逐条标注去向。

| # | 现有缺口（证据） | libghostty-vt 能力 | 结果 | 去向 |
| --- | --- | --- | --- | --- |
| 1 | 高度增大时从 scrollback 回拉；`alacritty_terminal` 无 `resize_pull_scrollback`（[LIMITATIONS.md](LIMITATIONS.md) 第 17 行、[RESIZE.md](RESIZE.md) 第 269 行） | `GHOSTTY_TERMINAL_OPT_RESIZE_PULL_SCROLLBACK = false`；官方注明 ConPTY 应设 false | 本地 ConPTY 不再回拉历史；**代价是增高时底部出现空白行、prompt 不再贴底**，属可见 UX 变化 | S3 |
| 2 | `input.rs` 明写 Kitty 键盘协议未实现 | key encoder + `KITTY_FLAGS` + `DATA_KITTY_KEYBOARD_FLAGS` | nvim/helix 拿到完整按键；S1 换核但编码器未换前必须回答“不支持” | S2 |
| 3 | 像素尺寸只支持 CSI 14 t，CSI 16 t 不解析（[LIMITATIONS.md](LIMITATIONS.md) 第 15 行） | `ghostty_terminal_resize(cols, rows, cell_w_px, cell_h_px)`；`SIZE` 回调覆盖 CSI 14/16/18/19 t | 单元格像素查询有正确答复；复用现有 `SetCellSize` 通道 | S3 |
| 4 | 组合字符只有固定 2 个 `zero` 槽（`FrameCell`） | cells 提供 UTF-8 字素缓冲 + DECSET 2027 | 复杂 emoji/ZWJ 对齐更稳；**必须扩 `FrameCell` 并改 UI**，否则收益不成立 | S1 或删除 |
| 5 | DEC 2026 依赖 `vte` 同步缓冲 + actor 的 150 ms 兜底 | `RENDER_HOLD` 回调 + `SYNCHRONIZED_OUTPUT` | 内核级同步输出；超时责任在宿主，建议保留 150 ms（§7.3） | S1 |
| 6 | 搜索按行文本扫描，2000 条上限、250 ms 重扫 | `ghostty_search_*` 增量 feed/tick、viewport matches | 跨折行更准、长 scrollback 可分片；注意 ASCII-only 大小写 | S1 接入，S4 重估上限 |
| 7 | 滚动条从 `Frame.display_offset` + 全量行推导 | `DATA_SCROLLBAR`、`scroll_viewport`、RenderState overscan/行 id | 亚行平滑滚动的基础；先固定 `history_size`/`display_offset` 换算 | S1 换算，S4 平滑 |
| 8 | OSC 8 已支持，靠 alacritty hyperlink 表 | `ghostty_grid_ref_hyperlink_uri` | 能力保留，不是新增；迁移时逐格搬进 `Frame.hyperlinks` | S1 |
| 9 | 维护 vendored `alacritty_terminal` 的顶部折行补丁 | Ghostty 的 reflow 语义不同，**没有 `reveal_wrapped_top_line` 等价物** | 删 fork 前必须移植 3 个 vendor 测试；否则重新引入已修复的 bug | S3 |
| 10 | DA/XTVERSION 由 alacritty 回答，`TERM_PROGRAM=CobDeck` | `DEVICE_ATTRIBUTES`/`XTVERSION` effect | 必须显式钉死回复，否则特性探测看到 `libghostty`/VT220 身份 | S1 |

## 4. 不会自动解决的问题

- **整体帧率/输入延迟**：发布节奏仍是 8 ms（软件渲染 33 ms）、`Frame` 仍是全量快照、绘制仍是 GPUI；`libghostty-vt` 不提供可嵌入 GPUI 的渲染器。若用户抱怨“打字发黏/动画掉帧”，先看 `COBDECK_FRAME_BUDGET`、GPUI paint 与 ConPTY。
- **平滑滚动**：内核能给 overscan 行，但滚轮步进、惯性与动画都在 `terminal_view`，是独立 UI 工作。
- **终端内图片**：Kitty graphics 在 1.0.1 可用，但有三个默认约束：只允许直接数据（file/temp/shared-memory 媒介默认关闭）；存储上限 10 MB；PNG 解码需宿主提供 `GHOSTTY_SYS_OPT_DECODE_PNG`。GPUI 侧还要新增解码、缓存、裁剪与滚动同步；Windows 本地 pane 的 ConPTY 可能丢弃 APC（[Windows Terminal #8389](https://github.com/microsoft/terminal/issues/8389)），S0 必须先验证。渲染器就绪前的策略按 §12.4 的决定：保持库默认（接受并回 `OK`，画面空白）；`storage limit=0` 会让客户端静默等待超时，小 limit 会谎报 `ENOMEM`，都更糟。
- **sixel**：1.0.1 的 API 目录里没有 sixel 专用接口；第三方文章的支持声明不能当作可用能力，S0 直接喂 sixel 字节验证。
- **渲染器**：`ghostty-renderer-capi` 这类第三方库交换的是 GPU 上下文与纹理，不是 GPUI 的 element 树；接入等于在窗口里再挂一块独立渲染面，需独立项目评估。
- **Claude Code 的宽度重放**：仍是上游行为（[LIMITATIONS.md](LIMITATIONS.md) 第 18 行）。
- **DECSET 9001**：Ghostty 不解析 Win32 input mode；换核后必须保留 CobDeck 的 `CSI Vk;Sc;Uc;Kd;Cs;Rc _` 文本记录路径，否则中文弯引号再次丢失。
- **搜索大小写**：Ghostty 是字节精确、仅 ASCII 字母忽略大小写，与现在“整行不区分大小写”不完全等价；拉丁扩展字符需要接受或由封装层处理。

## 5. 决策：Option 0 与 Option 1

旧版 §8 曾以“`alacritty_terminal` 限制”为由排除本地修补，但本仓库已经 vendored 并 patch 了 alacritty，这一排除不成立。先做成本化对照：

| 选项 | 内容 | 成本 | 覆盖的收益 | 风险 |
| --- | --- | --- | --- | --- |
| **Option 0** | 在 `vendor/alacritty_terminal` 上做三个定点 patch：① 暴露 `resize_pull_scrollback`（ConPTY=false）；② CSI 16/18/19 t 应答；③ 打开 kitty keyboard 跟踪并补 encoder/`Modes` 字段 | 约 1–2 周（含测试） | §3 #1、#2、#3；9001 现状不变 | 继续背 fork；上游升级要重放 patch；字素/同步输出/搜索增量拿不到 |
| **Option 1** | 用 libghostty-vt 替换内核，保留 `Frame` 快照契约 | 约 3–5 周 + 长期原生库维护 | §3 #1–#10（#4 需改 `FrameCell`；#7 只到基础） | ABI/FFI、Linux Zig、双后端、行为回归面见 §8 |

**决策门槛（S0 结束）**：S0 同时给出 Option 0 的 patch 原型成本与 Option 1 的取帧/链接/输入实测。若目标只是 #1–#3，选 Option 0；若还需要 #4–#10、愿意承担原生依赖，才进入 S1。本文后续按 Option 1 展开，不代表已放弃 Option 0。

## 6. 分阶段计划

### 6.1 S0（2–3 天，不合并主干）

S0 只回答“能不能链接、成本多少、行为差在哪”，范围必须一次定清（原 §4、§7、§9 三处口径已合并到此）：

| 项目 | S0 必须给出的数字/结论 |
| --- | --- |
| 链接 | 用 `rust-lld` 与 `scripts/verify-portable.ps1` 跑通探针 exe；gcc 链接不算数 |
| 取帧成本 | 200×60、12,000 cell 的单帧提取 + `Frame` 拷贝，目标 <2 ms；记录内存与 exe 体积增量 |
| 解析吞吐 | 大块输出与交替 resize 下的吞吐；与 alacritty 对比 |
| pull 行为 | PowerShell、cmd、SSH、tmux 在 24↔40 行下的 pull on/off；记录空白行/光标/顺序 |
| 同步输出 | `RENDER_HOLD` 回调时序；hold 中取帧是否需缓存；150 ms 与 1 s 的实际差异 |
| 键位 | GPUI 字符键、死键、AltGr、IME 提交、`Shift+Enter` 经 ConPTY 的字节 |
| 9001 | 同时存在 Win32 input mode 时，文本记录路径是否成立；Esc/Ctrl+[ 是否变裸 `0x1b` |
| 搜索 | 最旧 10k 行可读；全量扫描耗时；跨折行命中能否表达 |
| 图片 | Kitty graphics `a=q` 答复与 ConPTY APC 透传；sixel 字节是否被解析/暴露 |
| 色彩/剪贴板 | palette 推送与 cell tag 一致性；OSC 52 reply 契约 |
| 构建 | Windows GNU 静态链接；macOS XCFramework；Linux Zig；MSVC DLL 侧载 |
| 结构断言 | 所有定长 struct/union 的 `size_of`/`offset_of` 静态断言 |

**S0 止损**：任意一项失败且无廉价替代（链接、取帧 >2 ms 且无行 id 缓存、pull 行为不可接受、9001 无法共存），停止迁移，回到 Option 0。

### 6.2 S1–S4

| 阶段 | 时间 | 内容 | 退出条件 | 收益/止损 |
| --- | --- | --- | --- | --- |
| S1 内核替换 | 1–2 周 | `cob-term` 内新增 ghostty 后端；feed/effects、resize、frame、modes、scroll、search、dump/visible_lines；完整方法映射表；`FrameCell`/`Modes` 公开类型变更 | `cargo test -p cob-term` 全绿（resize 断言按新语义重写）；方法映射表逐项有实现/删除理由；单帧预算达标；struct 静态断言通过 | 拿到 #4–#8、#10 的基础；若取帧或搜索超预算，回退 Option 0 |
| S2 输入迁移 | 1 周 | `Modes` 扩字段；key 编码换 Ghostty；9001 扫描器；win32 lone ESC；kitty/win32 优先级；鼠标/粘贴保持 | 键位/输入法回归矩阵（死键、AltGr、IME、Shift+Enter、中文引号）；无输入延迟回退 | 兑现 #2；若编码器质量不达标，S2 不合并，S1 回答 kitty 不支持 |
| S3 打开收益 | 1 周 | ConPTY `pull=false`、CSI 16 t、kitty flags；删除 vendor 补丁前先移植 3 个测试；更新 LIMITATIONS/RESIZE/CLAUDE.md | 真实窗口 smoke（`scripts/smoke.ps1`）+ PowerShell/cmd/Claude Code/vim/helix/SSH+tmux；`cargo test --workspace` 绿 | 兑现 #1、#3、#5–#9；若 no-pull 的空白行 UX 不可接受，撤回该项或只对 ConPTY 局部启用 |
| S4 可选 | 独立排期 | 亚行平滑滚动、Kitty graphics、selection 迁移、搜索增量、字素 UI | 各自单独验收，不与 S1–S3 捆在一起 | 每项单独 kill |

### 6.3 双后端与默认值

- 编译期 feature `vt-ghostty` 现在是 `apps/desktop` 的**默认 feature**（2026-11-22 切换）。`build.rs` 只在目标能链接库时发出 `cfg(vt_ghostty_backend)`：Windows GNU 用 vendored 静态库，其他目标若没有 `COBDECK_GHOSTTY_LIB_DIR` 则打警告并回退 alacritty；`--no-default-features` / `-Alacritty` 可显式切回。两套后端都保留，`scripts/test.ps1 -Alacritty` 跑旧后端。
- 测试分两类：后端无关（`Frame` 契约、去重、搜索 UI 语义）与后端相关（reflow、pull、顶部锚定、输入编码）；后者必须两套都跑或有明确排除理由。
- S3 收口后删除 alacritty 后端与 vendor 目录；若 Linux/macOS 仍无 Zig/系统包，旧后端保留在 `cfg(not(windows))`，不得直接删除。
- 删除条件：`cargo test --workspace` 在 Windows GNU、Linux、macOS 三目标绿；smoke 矩阵通过；文档与构建脚本同步。

## 7. 集成设计

### 7.1 代码结构与 FFI

放在 `crates/cob-term/src/ghostty/`（`sys.rs`、`terminal.rs`、`render.rs`、`input.rs`），保持 `cob-term` 不依赖 GPUI/PTY/SSH。

- 手写最小 FFI 绑定，**符号清单从 1.0.1 头文件导出**（不是“约 40 个”）；为每个定长 struct/union 写 `size_of`/`offset_of` 静态断言。
- 不用 `bindgen`，避免构建期依赖；社区 Rust 封装只作 spike 参考。
- 所有返回 `GhosttyResult` 的调用必须检查；`unsafe` 只出现在 FFI 封装内。
- 回调（effect/encoder/decoder）不得重入 `&mut Terminal` 封装：effects 经独立 `UnsafeCell` 或 userdata 捕获。C 不会 unwind，回调包装层必须保证 panic 不跨 FFI（捕获并转为错误/终止，不能静默）。
- 释放顺序：search/render_state → terminal；所有 handle 按依赖顺序释放。

### 7.2 生命周期与选项

```text
在 session 线程闭包内：
ghostty_terminal_new(NULL, &t, cols, rows)
ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &scrollback)   // 10,000 行
ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &SIZE_MAX)    // 默认仅 10,000 字节
ghostty_terminal_set(t, GHOSTTY_TERMINAL_OPT_RESIZE_PULL_SCROLLBACK, &pull)      // 按传输/平台
```

- pull 取值：**Windows ConPTY = false；Unix 本地 PTY = true；SSH = true**。不能按“本地”一刀切。
- `Terminal::new` 需要能拿到 pull 策略：增加 `TerminalOptions{resize_pull_scrollback: Option<bool>}` 或 feed 前 setter，并允许 `cob-session` 产生 diff。
- `ghostty_terminal_new`/`resize` 失败时保留旧 `(cols, rows)`，跳过 pending sync，发错误；构造失败让 spawn 失败。
- 启动时用 `ghostty_version()`/`build_info` 打日志；版本不匹配返回 `GHOSTTY_UNSUPPORTED`，不得继续。

### 7.3 feed 与 effects

`ghostty_terminal_vt_write()` 按文档不会失败、不会 reflow 到旧字节；S0 以实际调用确认。effect 在 `vt_write` 内同步回调，禁止阻塞、禁止重入写终端。官方列出 19 个 effect；下表覆盖已知项，其余以头文件为准，未决策的一律“首期忽略并记录”，不得静默。

| effect | CobDeck 处理 |
| --- | --- |
| `WRITE_PTY` | 追加到 `TerminalOutput.pty_write`（DA/DSR/尺寸应答路径） |
| `BELL` | `TerminalOutput.bell`（边框闪烁） |
| `CLIPBOARD_WRITE` | 在回调内按策略 reply；写入经无损通道交付 UI；不得只用 `try_send` |
| `TITLE_CHANGED` / `TITLE` | 忽略；标题唯一权威仍是 `cob-agent::StatusTracker` |
| `SIZE` | 用 UI 报回的 cell 像素答复 CSI 14/16/18/19 t |
| `DEVICE_ATTRIBUTES` | 显式选择 DA1/DA2 回复字节；与 alacritty 现状对齐或记录变更 |
| `XTVERSION` | 显式回复；与 `TERM_PROGRAM=CobDeck` 的身份保持一致 |
| `RENDER_HOLD` | 回调内立即 `ghostty_render_state_update` 并缓存；hold 期间 `frame()` 返回缓存；释放时发布一次 |
| `PWD_CHANGED`、`PROGRESS_REPORT`、`PROGRAM_STATUS`、`SEMANTIC_PROMPT` | 首期不接；后续可用于 agent 状态，但不得复制网格 |
| `UNKNOWN_SEQUENCE` | 首期不接（默认关闭，独立限额） |
| 其余 5 个 | S0 从头文件补全名称与决策；未决策项首期忽略 |

**同步输出超时**：保留现有 **150 ms** 兜底（`vte` 的期限 + actor 每 tick 检查），不要采用示例中的 1 s——那会让卡死程序冻结 pane 的时间变长 6–7 倍。若确需放宽，设为常量并加测试，明确记录变更。

**OSC 52 策略**：当前没有 grant 策略，OSC 52 是异步 `SessionEvent::Clipboard` + `try_send`。迁移时必须在 actor 上选定 allow/deny/ask，回调内 `reply`，并用无损通道交付实际写入；`try_send` 的丢弃行为要写进文档。

### 7.4 Frame 提取

首期保持“完整视口快照”，不引入脏行增量：

```text
ghostty_render_state_update(state, terminal)
→ 行迭代：GRAPHEMES_UTF8 + STYLE + 颜色 tag
→ 填 FrameCell / Style / hyperlinks
→ 光标（RenderStateCursor）+ 模式 + 滚动条
```

- `Frame.shows_same_picture`、`FrameSink` 去重、8 ms 发布不变；任何新增可见字段必须加进比较。
- 字素：若保留 §3 #4，`FrameCell.zero: [char; 2]` 扩为可变字素存储（如 `Arc<str>`），同时改 UI 文本绘制、选区和 `shows_same_picture`；否则在收益表中删除该条。
- 宽字符：从 Ghostty cell 宽度推导 `wide/spacer`；光标落在 spacer 上时映射到左侧 base cell。
- 颜色：只保留一个权威。建议把主题 palette 推入终端后，**只从推送的 palette 解析标签**，不再让 `cob-term::Palette` 做第二套上色；`SetPalette` 必须原子更新两边（若保留两套，则必须镜像并加一致性测试）。
- OSC 8：用 `ghostty_grid_ref_hyperlink_uri` 重建 `Frame.hyperlinks`，保持现有 binary search 结构。
- `Modes`：S1 只加 `kitty_keyboard`；S2 补齐 encoder 需要的 keypad、backarrow、modifyOtherKeys、numlock。`DATA_MODE` 的鼠标优先级/SGR/focus/alt-screen 用表驱动测试：`?1/?2004/?1000/?1002/?1003/?1006/?1049/?25/?1004`。
- 滚动条：固定换算 `history_size = total_rows - rows`，`display_offset` = live 之上的行数；用 10k 行 fixture 对比新旧滚动条拇指；把 `DATA_SCROLLBAR` 首次读取的 O(pages) 计入 8 ms 预算。
- 性能：200×60 约 12,000 cell/帧，S1 退出前必须实测 <2 ms；否则先做行 id 缓存再合并。
- 搜索不要逐 cell 走 grid_ref；S1 直接接 `ghostty_search_*`，或按行 API 一次读取。

### 7.5 resize 语义

- `ghostty_terminal_resize(t, cols, rows, cell_w_px, cell_h_px)` 同时更新网格与像素；`set_cell_size` 也必须调用，**即使 cols/rows 未变**。
- ConPTY pull=false 解决“窗口变高带回历史”，但官方语义是“底部追加空白行”；这是可见 UX 变化，S3 文档要写明。
- SSH 保持 pull=true；tmux 场景由远端处理，S0 覆盖。
- vendor 补丁修的是列收缩的顶部锚定（`reveal_wrapped_top_line`），与 pull 无关；删除 fork 前移植并跑：
  - `shrinking_keeps_the_current_prompt_start_visible`
  - `reveal_does_not_insert_blank_scrollback_lines`
  - `reveal_refuses_to_clamp_the_cursor_onto_text`
- actor 的 `HoldResize`/`HoldPty`、150 ms 稳定后同步 PTY、≥20 列钳制不变；内核只接收最终尺寸。

### 7.6 输入

- 方案 A（建议）：把 `Modes` 扩成 Ghostty 编码所需的完整纯数据，UI 缓存 encoder，`Modes` 变化时 `set` 一次。方案 B（按键送 actor 编码）多一次队列往返，不采用。
- **9001**：Ghostty mode 表没有 DECSET 9001。在 `cob-session` 用增量扫描器跟踪 `CSI ? 9001 h/l`（参考 `crates/cob-session/src/osc.rs` 的 `CwdOsc`），OR 进 `Modes.win32_input`；测试 `feeding_csi_9001_sets_win32_input` 与非 ASCII IME 提交产出 `CSI 0;0;Uc;1;0;1_` 记录。
- **Win32 lone ESC**：编码后若 `modes.win32_input && bytes == [0x1b]`，改走 `win32_escape_record(key, mods)`；否则 ConPTY 记录解析器会永久等待，Esc/Ctrl+[ 失效。
- **优先级**：`if modes.win32_input { 旧 xterm/记录编码 } else if kitty flags != 0 { 库 encoder } else { 旧 xterm }`；同一 pane 同时开两种模式时不得混发。
- **kitty flags**：`Modes.kitty_keyboard` 非零才走库 encoder；为 0 时字节与旧编码器完全一致。flags 随 `Frame` 发布（`shows_same_picture` 比较 `modes`，所以 flags 变化一定会有新帧）。
- **encoder sync（实现与计划不同）**：`ghostty_key_encoder_set_from_terminal` 需要一个终端句柄，而终端属于 actor；UI 线程的编码器改为直接由 `Modes` 配置（cursor application、kitty flags 变化时重设）。`ALT_ESC_PREFIX = true`、`MACOS_OPTION_AS_ALT = false`、backarrow=false 在创建时设一次，因此不存在被 `set_from_terminal` 重置的问题。DEC 66 与 modifyOtherKeys 不在 `Modes`，保持库默认（见 TODO）。
- **应用层快捷键**：`CobDeckApp::capture_key` 挂在窗口的 `capture_key_down`，早于焦点路径的 `TerminalView::on_key_down`，命中后 `stop_propagation`；设置页的单键绑定与两段式前缀都不经过终端编码，换内核不影响。
- **字段完备**：encoder 会读 keypad、backarrow、modifyOtherKeys、numlock；逐个加 `Modes` 字段与往返测试。
- **回归矩阵**：死键、AltGr、IME 提交、`Shift+Enter` 经 ConPTY、中文弯引号；鼠标/粘贴首期沿用现有 `encode_mouse`/`encode_paste`（含不安全粘贴拦截）。
- 外部先例：Paneflow 在 2026-07 用 ConPTY + libghostty-vt + GPUI 完成 Windows 迁移，明确提到 AltGr、死键、IME、`Shift+Enter` 的回归点（[参考](https://paneflow.dev/blog/libghostty-windows)），仅作参考，非本仓库证据。

### 7.7 搜索与滚动

- S1 接 `ghostty_search_*`（needle + actor tick + viewport matches），不要用逐 cell grid_ref 拼行；对现有 10k 行搜索做基准，250 ms 预算不放松。
- `SearchMatch` 目前只能表达行内位置；跨软折行命中需要扩成 start/end line+col，或在 S1 保持逐行匹配并明确不支持跨行。
- 搜索大小写：Ghostty 为字节精确、仅 ASCII 忽略大小写；与现有“整行不区分大小写”不同。首期接受差异并写入 LIMITATIONS，或在封装层做小写折叠（注意索引映射）。
- 滚动：先移植 `scrolling_moves_the_viewport_through_history` 作为 delta 符号契约，再接滚轮；滚动条用 §7.4 的换算。
- agent 屏幕轮询：`RENDER_HOLD` 期间跳过 `observe_screen`，或喂入最后一次已发布帧的行，避免同步重绘时徽章闪烁/误判。

### 7.8 构建与分发

- vendor：`vendor/libghostty-vt/1.0.1/x86_64-windows-gnu/{include,lib}` + `LICENSE` + `SHA256SUMS` + 来源说明；升级重新下载、校验、跑全量测试。发布包附 MIT 版权声明（About 页/第三方许可）。
- `crates/cob-term/build.rs`：`target_env = gnu` 时输出 `cargo:rustc-link-search`、`-l static=ghostty-vt-static`、`-l ntdll`；MSVC 目标改用 DLL 并随 exe 分发，或明确不支持。
- 原生库使 `cargo test -p cob-term` 不再是纯 crate：S1 就要更新 BUILD.md、`scripts/test.ps1`、贡献者说明；MSVC 路径为每个测试二进制复制 DLL，Windows GNU 路径走静态链接。
- S0/S1 必须用生产链接方式验证：`rust-lld` + `scripts/verify-portable.ps1`，不能只测 gcc 探针。
- Linux/macOS：Linux 需 Zig 0.17 或发行版包；macOS 用官方 XCFramework（S0 复核切片）。无 Zig 环境继续用 alacritty 后端（feature）。
- 启动日志打印 `ghostty_version()`/`build_info`；1.x 次版本升级要拒绝不匹配的 DLL/静态库，避免定长结构体尺寸漂移。

## 8. 风险与未知登记表

原 §6 与 §9 合并；状态列区分“已设计规避 / S0 未验证 / 未验证且无阶段”。

| 风险/未知 | 影响 | 归属阶段 | 状态 |
| --- | --- | --- | --- |
| scrollback 默认 10,000 字节 | 不设置会丢历史（当前 10,000 行） | S1 | 已设计规避（§7.2） |
| reflow 行为不同 | 折行锚定、no-pull、顶部可见性断言需重写 | S1 | S0 未验证 |
| `Frame` 全量提取成本 | 每 8 ms 一次，可能超预算 | S1 | S0 未验证（目标 <2 ms） |
| 键位映射质量 | 死键、AltGr、IME、Shift+Enter 可能错 | S2 | S0 未验证 |
| DECSET 9001 不解析 | 中文弯引号再次丢失 | S1/S2 | 已设计规避（§7.6 扫描器） |
| 同步输出超时 | 1 s 会让卡死程序冻结更久；hold 中取帧可能撕裂 | S1 | 已设计规避（保留 150 ms + 缓存） |
| pull 的平台差异 | Windows 空白行 UX；Unix 本地误设会丢历史 | S3 | S0 未验证（三平台矩阵） |
| vendor 补丁无等价物 | 删 fork 后列收缩 prompt 起点丢失 | S3 | S0 未验证（3 个测试） |
| 搜索大小写语义 | ASCII-only 与现有行为不同 | S1/S4 | 已设计规避（接受/折叠二选一） |
| 搜索跨折行 | `SearchMatch` 无法表达 | S1 | 已设计规避（扩模型或声明不支持） |
| 逐 cell grid_ref 搜索 | 10k 行搜索不可用 | S1 | 已设计规避（改用 `ghostty_search_*`） |
| FFI 安全 | 回调重入、panic 跨 FFI、释放顺序、OOM | S1 | 已设计规避（§7.1） |
| 公开类型变更 | `Modes`/`FrameCell`/`mode()` 影响 UI 与测试 | S1 | 已设计规避（§2.3） |
| 字素收益无落点 | `FrameCell` 固定 2 槽使收益不成立 | S1/S4 | 已设计规避（扩类型或删收益） |
| 调色板双权威 | 主题切换后 cell 颜色不一致 | S1 | 已设计规避（§7.4） |
| OSC 52 无 grant 策略 | tmux/nvim 复制失效或静默放行 | S1 | 已设计规避（§7.3） |
| DA/XTVERSION 身份 | 特性探测行为改变 | S1 | S0 未验证（钉死回复） |
| 滚动条语义差异 | 拇指/滚轮/搜索跳转偏移错 | S1 | S0 未验证（10k fixture） |
| 光标落在 spacer | 光标/IME/点击错位或宽字双绘 | S1 | 已设计规避（§7.4） |
| 同步重绘与 agent 轮询 | 徽章闪烁/误判 | S1 | 已设计规避（§7.7） |
| 原生库破坏纯 crate 测试 | 贡献者无法跑 `cargo test --workspace` | S1 | 已设计规避（S1 更新脚本） |
| 双后端测试矩阵 | 48 个测试跑两遍，报告歧义 | S1–S3 | 已设计规避（§6.3） |
| MSVC DLL/结构体尺寸 | portable 缺 DLL 或 sizeof 漂移 | S1 | S0 未验证 |
| 符号/结构体转录 | 估计滑期；布局错误静默破坏内存 | S0/S1 | S0 未验证（头文件+静态断言） |
| Kitty graphics + ConPTY | APC 被丢弃；渲染器未就绪时 TUI 画空白 | S0/S4 | S0 未验证；未就绪前答不支持 |
| sixel | API 目录无专用接口 | S0 | 未验证且无阶段 |
| snapshot 字节不在 ABI 承诺内 | 跨版本 snapshot 可能不兼容 | S1 | 已设计规避（不持久化 snapshot） |
| Linux/macOS 构建 | Linux 需 Zig；macOS 需复核 XCFramework | S1 | S0 未验证 |
| 长期维护义务 | 原生库版本、ABI、头文件绑定 | 持续 | 已接受（需在决策时确认） |

## 9. 验收基线

沿用仓库现有标准，并增加迁移专项：

- `cargo test --workspace` 全绿；`scripts/smoke.ps1` 真实窗口通过。
- 终端 reflow/flood 测试仍是“每个 token 恰好出现一次”；`shows_same_picture` 去重不产生多一次或少一次重绘。
- 本地 ConPTY 与 SSH 的 resize 行为分别有测试固定；pull 策略按平台/传输各有断言。
- 输入矩阵：死键、AltGr、IME、Shift+Enter、中文弯引号、Esc/Ctrl+[、kitty+win32 组合。
- 取帧预算：200×60 下单帧 <2 ms（S1 门槛）；12,000 cell 的 `Frame` 拷贝计入。
- 滚动条/光标：10k 行 fixture 上拇指、`scroll_to`、搜索跳转、宽字符 spacer 光标一致。
- 颜色/剪贴板：主题切换每个 cell 恰好变一次；OSC 52 reply 与 UI 写入一致。
- S3 收口：真实窗口 smoke + 文档（LIMITATIONS/RESIZE/CLAUDE.md/BUILD.md）同步。

## 10. 参考

- [libghostty-vt 1.0.1 文档](https://lib.ghostty.org/vt/index.html)、[安装与分发](https://lib.ghostty.org/vt/installing.html)、[稳定性](https://lib.ghostty.org/vt/stability.html)
- [第一个终端 / RenderState](https://lib.ghostty.org/vt/first-terminal.html)、[渲染指南](https://lib.ghostty.org/vt/guide-rendering.html)、[Effects](https://lib.ghostty.org/vt/guide-effects.html)、[输入](https://lib.ghostty.org/vt/guide-input.html)、[颜色](https://lib.ghostty.org/vt/guide-colors.html)
- [Terminal API](https://lib.ghostty.org/vt/group__terminal.html)、[Modes](https://lib.ghostty.org/vt/group__modes.html)、[Search](https://lib.ghostty.org/vt/group__search.html)、[Style](https://lib.ghostty.org/vt/group__style.html)
- 外部先例：[Paneflow：在 Windows 上用 libghostty-vt 替换 Alacritty](https://paneflow.dev/blog/libghostty-windows)（ConPTY + GPUI + 静态链接；非本仓库证据）
- 仓库内：[RESIZE.md](RESIZE.md)、[LIMITATIONS.md](LIMITATIONS.md)、[ARCHITECTURE.md](ARCHITECTURE.md)、[VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) P8、`vendor/alacritty_terminal/PATCHES.md`

## 11. 修订记录

- 2026-11-21：吸收评审意见。重排为“结论/决策规则 → 收益 → Option 0/1 → 计划 → 设计 → 风险登记”；合并原 §6/§9；补齐方法映射、构造线程、9001、RENDER_HOLD 缓存、pull 平台差异、vendor 补丁边界、DA/XTVERSION、OSC 52 策略、搜索实现、滚动条换算、构建与测试矩阵；修正 macOS 预编译、社区封装版本与符号数；术语统一（链接/超链接、RENDER_HOLD/尺寸 hold、150 ms vs 1 s）。

## 12. S0 实测结果与分支实现（2026-11-21）

> 待验证项与未完成功能清单：见 [LIBGHOSTTY-VT-TODO.md](LIBGHOSTTY-VT-TODO.md)。

分支 `feat/libghostty-vt`（worktree `.worktrees/libghostty-vt`）完成 S0 探针并落地了 feature 级后端；`master` 未改动。环境：Windows 11、Rust 1.99.1 GNU、`rust-lld`、官方 `libghostty-vt 1.0.1 x86_64-windows-gnu` 静态包。

### 12.1 S0 数字

| 项目 | 实测 | 结论 |
| --- | --- | --- |
| 链接 | `rust-lld` 静态链接成功 | 官方包可直接用；`ghostty-vt-static.lib` 需在 build.rs 里硬链接成 `libghostty-vt-static.a`，否则 rustc 的 rlib 元数据检查报“找不到静态库” |
| 取帧成本 | 200×60（12,000 cell）全量 UTF-8 提取 0.041 ms/帧；raw cell 路径 0.032 ms；无变化时 `render_state_update` 0.000 ms | 远低于 2 ms 门槛，当前不需要行 id 缓存 |
| 解析吞吐 | 16 MiB 彩色输出、64 KiB 分块：716 MiB/s | 与 alacritty 同量级，无需专项优化 |
| 搜索 | 10k 行 `run` 5.1 ms；匹配按 newest→oldest 返回；`point_from_grid_ref(HISTORY)` 可换算出 `line = y - history_size` | 250 ms 预算充足；跨折行命中仍无法用现有 `SearchMatch` 表达 |
| scrollback | 默认字节上限 10,000 bytes（≈1 页）；`MAX_LINES` 按页粒度近似：24 行屏、80 列下 100/1000 都保留 495 行，10,000 保留 9,663 行（20k 行输入） | 必须同时设 `SCROLLBACK_MAX_LINES=10000` 与 `SCROLLBACK_MAX_BYTES=SIZE_MAX`；实际行数比配置多/少“一页以内” |
| pull | 24→40 行：`true` 从历史回拉 16 行、prompt 仍贴底；`false` 历史不变、底部出现 16 行空白 | 与文档预期一致；Windows 本地 ConPTY 已按 `false` 接线 |
| 同步输出 | `RENDER_HOLD` 回调 true/false 准时触发；**hold 期间网格已经更新** | 与 `vte` 不同：必须由宿主缓存 hold 前帧；150 ms 超时由我们写 `CSI ? 2026 l` 强制释放 |
| DECSET 9001 | `DATA_MODE(9001)` 返回 `GHOSTTY_INVALID_VALUE` | 确认内核不解析；后端自带增量扫描器 |
| 字素 2027 | 关闭：ZWJ 家庭 emoji 拆成 3 个 cell；开启：单个 cell 装下整簇 | 收益成立，但 `FrameCell` 只有 2 个 `zero` 槽，需要扩类型（见 12.4） |
| Kitty 键盘 | `CSI > 1 u` 后 flags=1；编码 `Ctrl+A` 得 `CSI 97;5u` | 内核能力完整；S2 编码器迁移可行 |
| DA / XTVERSION / SIZE | CSI 14/16/18/19 t 全部经 `SIZE` 回调正确应答；XTVERSION 回调输出 `CobDeck`；DA 用库默认（`CSI ? 62;22 c`） | 特性探测身份可钉死 |
| OSC 8 | `grid_ref_hyperlink_uri` 逐格可读 | 能力保留 |
| OSC 52 | `CLIPBOARD_WRITE` 回调带 contents + 同步 reply | 可以在回调内接收并回 `SUCCESS` |
| sixel | 字节被静默吞掉，`UNKNOWN_SEQUENCE` 不触发 | 1.0.1 没有 sixel；渲染器就绪前只能答不支持 |
| Kitty graphics | `_G a=q` 被解析，错误经 `WRITE_PTY` 回 `EINVAL` | APC 链路成立；渲染侧未接 |
| 体积（release exe） | 默认 30.67 MiB → Ghostty 32.79 MiB（+2.1 MiB，+6.9%） | 引入静态内核**增加约 2 MB**，不是十几 MB；13 MB 归档里大部分是调试信息，链接时被丢弃 |
| 每 pane 内存（80×24，10k 行） | 1 pane：alacritty 25.3 MB vs Ghostty 11.7 MB；16 pane：310.3 MB vs 114.2 MB | 同 fixture 下 Ghostty 约为 alacritty 的 **1/3**；多 pane/多宿主更省内存 |
| 每 pane 内存（200×60，10k 行） | 1 pane：58.3 MB vs 20.6 MB；16 pane：774.9 MB vs 257.3 MB | 同上 |
| 多线程 | 8 线程各自 create/feed/frame/search/free ×10 轮，85 ms 内完成，无崩溃 | 每个 pane 一个独立 handle，可在各自 session 线程并发使用 |

### 12.2 分支实现

- `vendor/libghostty-vt/`：1.0.1 头文件、静态库、导入库、LICENSE、`SHA256SUMS`、来源说明。
- `crates/cob-term`：`build.rs` 链接静态库；`src/ghostty/{sys,terminal,keys,tests}.rs`；feature `vt-ghostty`（`apps/desktop` 默认开启，其他目标回退 alacritty）。后端实现 `Terminal` 的全部既有方法（帧、滚动、搜索、dump、可见行、模式、palette、同步输出），`Modes` 新增 `kitty_keyboard: u8`，`Palette` 改为 `Copy`。**reflow/flood 两个回归测试（每个 token 恰好出现一次）已移植到 Ghostty 后端并通过**。
- **S2 输入（第一批）**：程序用 `CSI > flags u` 打开 Kitty 键盘协议后，`Modes.kitty_keyboard` 非零，`encode_key` 交给 `ghostty/keys.rs`（库的 key encoder，`ALT_ESC_PREFIX = true`、Windows 上 macOS option-as-alt 关闭、backarrow 关闭）。flags 为 0 时仍走原 xterm 编码，字节逐字节不变；DECSET 9001 的记录编码优先于 Kitty，两种协议不会混发。这项改动解决了 Ctrl+I/Tab、Shift+Enter/Enter、Esc/序列前缀无法区分的问题。
- **S1 遗留（第一批）**：`FrameCell.zero` 由 `[char;2]` 改为 `Box<[char]>`（空切片不分配），DEC 2027 默认开启——ZWJ 家庭 emoji 一个 cell 装下整簇；搜索 `SearchMatch` 增加 `end_line`，跨软折行命中在 UI 里完整高亮；非 ASCII 查询按 lower/upper/title 变体合并（库只折叠 ASCII）；Kitty graphics 与 DA 身份用测试钉住（图形应答 `OK` 但暂不渲染；DA1 `?62;22`）。
- `crates/cob-session`：`Terminal` 改在 actor 线程闭包内构造（Ghostty 句柄 `!Send`，文档 §2.2 的要求）；Windows 本地会话传 `resize_pull_scrollback = false`。feature 直通 `vt-ghostty`。
- `apps/desktop`：feature 直通；不启用时行为与 `master` 完全一致。

验收（本机）：

```powershell
cargo test -p cob-term --features vt-ghostty     # 51 passed（后端契约 + Kitty 编码 + 字素/搜索/身份）
cargo test -p cob-term                            # 48 passed（alacritty 不变）
cargo test -p cob-session --features vt-ghostty   # 56 passed（与默认后端相同）
cargo test -p cobdeck --features vt-ghostty       # 290 passed
cargo check -p cobdeck --all-targets --features vt-ghostty  # 成功
```

`conpty_resize_updates_dimensions_and_keeps_the_prompt` 曾是两个后端差异之一，现按后端分支断言：alacritty 仍要求 prompt 开头留在视口；Ghostty 要求开头在 scrollback、上滚可见、拉宽后完整（见 §12.4 与 `RESIZE.md`）。`powershell_history_moves_when_the_default_is_unwritable` 与本机权限环境有关（`master` 上也出现过失败），与后端无关；并行跑测试时偶尔因 WindowsApps 别名报 os error 1920，单独重跑即过。

真实窗口冒烟：带 feature 的 debug exe 在隔离 `COBDECK_STATE_DIR` 下启动，PowerShell 7 提示符、ANSI 颜色、中文错误文本均正确；窗口 1200×700→1600×900 缩放后 prompt 仍在底部、无重复行；`cobdeck.log` 无新增错误（`RefCell already borrowed` 在 alacritty 构建同样出现）。

### 12.3 未做（按原计划）

- S2 输入的剩余部分：只发按键 press，不发 release/repeat（要求 `REPORT_EVENTS` 的程序收不到抬起事件）；DEC 66（keypad application）和 modifyOtherKeys 不在 `Modes` 里，encoder 从 `Modes` 手动配置而不是 `set_from_terminal`，这两项保持库默认；真实键盘回归矩阵（死键、AltGr、IME、Shift+Enter、中文弯引号）待在实机补测。
- S3 的 no-pull UX 文档、vendor 补丁删除、CSI 16 t 的 LIMITATIONS 更新。
- S4：亚行平滑滚动、Kitty graphics 渲染、selection 迁移、增量搜索。

### 12.4 新登记的差距

| 差距 | 影响 | 处理建议 |
| --- | --- | --- |
| 顶部折行修复无等价物 | 仅当 pane 窄于 `PTY_MIN_COLS` 时，ConPTY 的 20 列重绘把 prompt 起点推进历史；内容不丢，上滚可见 | 已接受并写入 LIMITATIONS/RESIZE（2026-11-21）；等内核暴露网格边界接口再做等价修复 |
| `FrameCell` 字素 | `zero: Box<[char]>`（空切片不分配）；DEC 2027 默认开启，ZWJ 家庭 emoji 一个 cell 装下整簇（7 码点），UI 按 cell 文本绘制 | 已完成（2026-11-21）；`FrameCell` 不再是 `Copy` |
| `dump()` 逐 cell 走 grid ref | 10k 行诊断路径较慢，不宜进每帧 | 仅测试/诊断使用；如需生产级导出改用 formatter |
| 搜索大小写 | 库只折叠 ASCII；非 ASCII 查询用 lower/upper/title 三个变体合并，混合大小写非 ASCII 词（`éCOLE`）仍可能漏 | 已完成变体折叠；20k 行实测 17–61 ms |
| 跨折行命中 | 库本身能跨软折行匹配；`SearchMatch` 已增加 `end_line`，UI 高亮/选区按多行处理 | 已完成 |
| 图片/sixel | Kitty graphics 被库接受并回 `OK`，但 CobDeck 还不渲染，画面空白；sixel 无接口 | 已决定保持库默认（10 MB、应答 OK）：`storage limit=0` 会让客户端静默等待超时，小 limit 会谎报 `ENOMEM`，都更糟；测试 `kitty_graphics_answer_ok_without_rendering` 钉住 |
| DA 身份 | 库默认 `CSI ? 62 ; 22 c`（VT220 + ANSI color；alacritty 为 `?6c`），XTVERSION 回 `CobDeck` | 已用 `device_attribute_identity_is_pinned` 钉死；保留更强的响应，vendor 升级若改默认会直接失败 |
| Kitty 按键释放 | 只发 press；开启 `REPORT_EVENTS` 的程序收不到 release/repeat，依赖抬起的交互（部分游戏、按住操作）不完整 | 在 UI 侧补释放事件，或把按键路由进 actor 后由内核编码 |
| DEC 66 / modifyOtherKeys | 不在 `Modes`，encoder 这两项保持库默认 | 需要时把状态补进 `Modes` 再传给 encoder |
| `ACTIVE_SCREEN` 读出边界（已修复） | 库写的是 4 字节的 `GhosttyTerminalScreen` 枚举，曾读进 1 字节 `bool`，越界改写相邻栈变量，`mouse_mode`/`alternate_screen` 变成随机值；表现为 Codex 的滚轮变成 Up/Down | 已改为 `i32` 读取并加回归测试 `mouse_reporting_and_the_active_screen_are_reported_together`（2026-11-22） |

## 13. 修订记录（追加）

- 2026-11-21：S0 实测完成；分支 `feat/libghostty-vt` 落地 feature 后端、actor 线程内构造、Windows ConPTY no-pull 接线与 24 个后端契约测试。数字与差距见 §12。
- 2026-11-21：S2 输入第一批——Kitty 键盘协议交给库的 key encoder，xterm/9001 路径保持不变；新增 6 个测试（Ctrl+I/Tab、Shift+Enter、Esc、非拉丁字符、9001 优先、flags 经终端到帧）。
- 2026-11-21：S1 遗留第一批——可变字素 + DEC 2027 默认开启、跨软折行搜索（`end_line`）与非 ASCII 大小写变体、Kitty graphics 与 DA 身份钉死；`cob-term` 51 / `cob-session` 56 / `cobdeck` 290 通过。

### 12.5 SSH 与多宿主评估（2026-11-21）

VT 内核与传输无关：SSH pane 走 `spawn_stream`，与本地 pane 是同一个 `Terminal` 类型、同一条 actor 队列，只是字节来源不同。逐项核对：

| 关注点 | 结论 | 依据 |
| --- | --- | --- |
| pull 策略 | Windows 本地 ConPTY = `false`；SSH 与 Unix 本地 = `true` | `actor.rs` 按 `SessionKind` 选择，符合文档 §7.2 的平台/传输矩阵 |
| SSH 流会话 | 启动、resize、同步输出、hold 全部通过 | `cob-session` 的 `spawn_stream` 测试在 `vt-ghostty` 下 55 个通过 |
| 多宿主窗口 | 无影响 | 每个 pane 的 `Terminal` 只活在它的 actor 线程；窗口切换/“移到新窗口”移动的是 `SessionHandle`，从不移动 `Terminal` |
| 并发 | 每个 pane 一个独立 handle，可跨线程并发 | 8 线程 ×10 轮 create/feed/frame/search/free 压测通过 |
| 内存 | 同 fixture 下每 pane 约为 alacritty 的 1/3（见 §12.1） | 80×24/200×60 × 10k 行，1 与 16 pane 实测 |
| agent 屏幕轮询 | 新增：同步输出 hold 期间跳过 `observe_screen` | 内核在 hold 期间就更新网格，轮询半成品画面会让 Claude Code 等徽章闪烁；150 ms 强制释放保证轮询不会被无限推迟 |
| 搜索 / OSC 52 / 光标 / 鼠标 | 与本地一致 | 都在客户端内核完成，传输层只搬字节 |
| 顶部折行 | SSH 同样缺失修复（不是 ConPTY 专属） | vendor 补丁的 `reveal_wrapped_top_line` 在 Ghostty 无等价物 |
| 仓库体积 | `vendor/libghostty-vt` 14 MB，其中 13 MB 归档约 9.5 MB 是 DWARF | 只影响源码仓库；`objcopy --strip-debug` 可降到 ~3.6 MB，exe 不变；不 strip 也符合“和原来差不多”的要求 |

结论：**没有发现 SSH 或 multi-host 专属的阻断项**；唯一的行为差距（收窄时 prompt 起点）与传输无关，本地/SSH 相同。

- 2026-11-21（追加）：把 `reflow_keeps_content_exactly_once` 与 `interleaved_resize_during_flood_never_duplicates` 移植到 Ghostty 契约测试，均通过；后端契约测试增至 26 个。

### 12.6 Windows 10 / Server 2019 与无 GPU（2026-11-21）

目标环境是 Windows Server 2019（10.0.17763）虚拟机、无 GPU。逐层核对：

| 层 | 结论 | 依据 |
| --- | --- | --- |
| 系统 API | ✅ 兼容 1809 | 新内核只新增 `DiscardVirtualMemory`（Win8.1+）与 `Nt*`/`Rtl*`（Vista–Win8 起）导入；无更高版本 API，PE 子系统版本仍是 6.0 |
| DLL 依赖 | ✅ 没有增加 | 两个构建的导入 DLL 列表完全相同（`d3d11/dxgi/dwrite/...` 也一致）；静态链接不需要随包分发额外 DLL |
| CPU | ✅ 不要求 AVX2 | 主对象按基线 x86_64 编译；SIMD 由 Highway + simdutf 运行时派发（`cpuid`/`xgetbv` + 按函数分节），不支持 AVX2 的 vCPU 会走低档路径，只是解析略慢 |
| GPU | ✅ 与内核无关 | libghostty-vt 是纯 CPU 的 VT 内核，不引入任何 D3D/DXGI/DWrite 依赖；绘制仍是 GPUI |
| 软件渲染路径 | ✅ 已实测 | `COBDECK_FORCE_SOFTWARE=1` 触发既有策略（30 fps、动画关闭、不透明窗口）；release Ghostty 构建下启动、输入、执行命令、渲染均正常，日志出现 `renderer: software rendering (...); terminal frames are capped at 30 fps` |
| WARP 自动识别 | ✅ 既有逻辑 | 读取 GPUI 实际渲染器的 `GpuSpecs::is_software_emulated`（Windows 来自 `DXGI_ADAPTER_FLAG_SOFTWARE`）；适配器名仅作虚拟设备回退 |
| 内存 | ✅ 更省 | 同 fixture 下每 pane 约为 alacritty 的 1/3，对内存有限的 VM 更友好 |
| Server 2019 ConPTY | ⚠️ 需在真实 VM 验证 | 1809 是 ConPTY 首个 GA 版本；`pull=false` 正是为 ConPTY 设的，但本机是 Win11，未在 1809 上实测 |
| DWM/背景材质 | ✅ 既有回退 | 1809 走 Win10 的 accent policy 分支，`backdrop_active` 为实际结果，失败时画不透明平面 |

仍需在真实 VM 上做的验收：release 构建直接运行（确认日志里的 WARP 适配器行与 30 fps 策略）、`scripts/verify-portable.ps1`、以及 Server 2019 下的 ConPTY resize 冒烟。若使用 Server Core（无桌面体验），任何 GUI 程序都无法运行，不在支持范围。
