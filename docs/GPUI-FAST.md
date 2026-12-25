# GPUI 框架版本：采用 gpui-fast（2026-11-25）

> **已被取代（2026-12-25）**：当前依赖已迁移为官方 `gpui 0.3.0` + `gpui-kit 1.1`，
> `gpui-fast` 已从工作区移除。本文作为 2026-11-25 的切换记录与回滚依据保留。

本文记录把 CobDeck 的 GUI 框架从官方 `gpui 0.2.2` 切换到 `gpui-fast` 的决定、原因、影响、验证状态与回滚方式。日常约束仍以 `CLAUDE.md` 为准；性能与输入相关的实测记录见 [`PERF-VERIFY.md`](PERF-VERIFY.md) 的「gpui-fast 软渲染分支验证」。

## 决定

- `master` 的依赖从 `gpui 0.2.2` 换成 **`gpui-fast` / `gpui-fast-platform` 0.1.19**（Longbridge 维护的 Zed GPUI fork，Apache-2.0），版本精确锁定为 `=0.1.19`，`Cargo.lock` 一并提交。
- 入口从 `gpui::Application::new()` 改为 **`gpui_platform::application()`**（核心 crate 不再自带平台层）。
- 切换前的官方 GPUI `master` 保留在分支 **`backup/gpui-official`**（提交 `b20c927`），并打 tag **`archive/gpui-official-2026-11-25`** 作为回滚点。
- 相关提交：`0f9752b`（合并 `spike/gpui-fast`）、`88de968`（API 适配）、`5db6f21`（文档与锁版本）。`spike/gpui-fast` 分支保留作历史。

## 原因

1. **无 GPU 机器的整窗重绘成本**。在 WARP（`Microsoft Basic Render Driver`）虚拟机里，官方 0.2.2 每帧整窗光栅化约 84 ms（1440×900）到 208 ms（2400×1370），而每次按键原本要额外触发一次“同画面”重绘；gpui-fast 在 Windows 软渲染适配器上做 partial redraw（按 damage 矩形重画、滚动搬像素），并改成 demand-driven 帧调度，去掉了官方 `on_request_frame`“输入后 1 秒内每个 vsync 重提交”的分支。实测数据与复现方式见 [`PERF-VERIFY.md`](PERF-VERIFY.md)。
2. **输入法修复**。gpui-fast 基于更新的 Zed 主线，`gpui-fast-windows` 不再用 `ImmGetVirtualKey` 还原 `VK_PROCESSKEY`，即包含上游 zed#41259 的行为；搜狗等 off-the-spot 输入法在组合态下终于能收到 `Backspace`/`Enter`（旧 0.2.2 的缺陷见 [`LIMITATIONS.md`](LIMITATIONS.md)）。这在虚拟机 dev 构建中已人工确认。
3. 官方 `gpui 0.2.2` 已经是 crates.io 上的最新版，且短期没有包含上述修复的发布；继续等官方会同时卡住软渲染性能与输入法两项。

**官方框架现在的定位**：功能上对 CobDeck 没有剩余优势（API 更旧、整窗重绘、IME 缺陷）；保留价值只在“它是上游、维护与供应链更稳定”。因此保留备份分支用于回滚与对照构建，而不再作为主线依赖。

## 相对官方 master 的变化

- 依赖与入口（见上）。
- 一个视觉修复：dock 上 Git 变更数徽标的文字颜色由写死的 `0xffffff` 改为 `self.theme.text`（原字面量违反 `no_colour_literals` 检查）。
- API 适配（仅编译层，不改变行为）：`Window::focus` 增加 `cx`；`ShapedLine::paint` 增加 `TextAlign` 与可选对齐宽度；`paint_image` 增加 `image_bounds`；`BoxShadow` 增加 `inset`；`UniformList::track_scroll` 接收 `&handle`；`ScrollHandle::max_offset` 返回 `Point`（`.x/.y`）；`flex_grow()`/`flex_shrink()` 改为 `flex_grow_1()`/`flex_shrink_1()`；`gpui::Timer` 改用 `cx.background_executor().timer(..)`；`IntoElement` 有 blanket 实现，`RemScope`/`TerminalElement` 只实现 `Element`；`on_window_closed` 增加 `WindowId`；`ClickEvent` 增加 `Touch` 变体；弃用的 `ScrollWheelEvent`/`on_scroll_wheel` 改为 `ScrollEvent`/`on_scroll`。
- 终端、会话、编辑器、Git、搜索、布局、SSH 等业务逻辑与官方 master 完全一致（合并时这些文件保留 master 版本）。

## 风险与约束

- **单维护者 fork**：gpui-fast 由 Longbridge 维护并跟随 Zed 主线；如果停更，需要回滚、vendor 或只摘补丁。发版前补一次依赖来源与许可审计。
- **API 漂移**：与 0.2.2 有实际差异（本次适配 66 处编译错误）；升级 gpui-fast 时要重新适配并按验证清单回归。
- **平台覆盖**：目前只在 Windows GNU 上构建/运行过；Linux/macOS 的 gpui-fast 平台 crate 尚未验证。
- **版本锁定**：依赖写死 `=0.1.19`，`Cargo.lock` 固定整棵 `gpui-fast-*` / `gpui-pre-*` 依赖树；不要用 `cargo update` 越过锁定升级。
- **安装包**：release 构建与 Linux 验证完成前不发布安装包。

## 验证状态（2026-11-25）

已验证（Windows GNU debug，无 GPU 虚拟机）：

- `cargo check -p cobdeck --all-targets` 0 错误（适配前 66 个）；
- `cargo build -p cobdeck` 成功；
- `cargo test -p cobdeck`：316 通过 / 0 失败 / 3 忽略；
- `scripts/check-layers.ps1` 通过；
- debug 二进制启动冒烟正常（WARP、界面/终端渲染正常）；
- `scripts/dev.ps1` 下搜狗组合态 `Backspace` 正常，输入法跟随正常；
- 毛玻璃适配并真窗口验证：gpui-fast 的渲染器按 `WindowBackgroundAppearance` 决定清屏色（`Opaque` 清成白色，官方 0.2.2 恒清透明），且 `Blurred` 已改指 DWM system backdrop。原实现只调 `DwmSetWindowAttribute`、外观仍是 `Opaque`，导致关闭 **清透 Acrylic** 后整窗全白；`backdrop.rs` 已改为半透明模式一律先设非 `Opaque` 外观、清透模式自行调 `SetWindowCompositionAttribute`（细节见 [`THEMING.md`](THEMING.md) 2026-11-25 条）。隔离状态目录实拍：system backdrop 与清透 Acrylic 两种模式的侧栏都透出模糊背景、不再是白色，关闭材质后恢复实心。

待办：`scripts/build.ps1 -Release`、`cargo test --workspace`、VM 上切换前后帧数与 `GPUI_PARTIAL_REDRAW=0/1` A/B、视觉/交互回归（候选窗跟随、选区/滚动条/字形、SSH pane、agent 状态）、Linux/macOS 构建、供应链/许可审计。逐项清单在 [`PERF-VERIFY.md`](PERF-VERIFY.md)。

## 回滚

- 官方版本：分支 **`backup/gpui-official`**（`b20c927`），tag **`archive/gpui-official-2026-11-25`**。
- 本地对照构建：`target/master-wt` 是 detached 在该提交的 worktree（自带 `target/`，便于构建官方基线；不需要时可 `git worktree remove target/master-wt`）。
- 方式 A（整体回到官方）：从备份分支新建工作分支，例如 `git switch -c rollback/gpui-official backup/gpui-official`；或在 `master` 上 `git revert -m 1 0f9752b`。
- 方式 B（只换依赖、保留其他改动）：把 `apps/desktop/Cargo.toml` 的 `gpui` / `gpui-platform` 依赖与 `apps/desktop/src/main.rs` 的入口还原为备份分支的版本，并还原 `Cargo.lock`；`gpu.rs` 的 DXGI/WARP 判定可以独立保留。

## 相关文档

- [`CLAUDE.md`](../CLAUDE.md) — 框架描述与工程约束。
- [`LIMITATIONS.md`](LIMITATIONS.md) — `VK_PROCESSKEY`/off-the-spot IME 缺陷及修复现状。
- [`PERF-VERIFY.md`](PERF-VERIFY.md) — 软渲染与输入延迟的实测记录、gpui-fast 验证清单。
- [`PERF-NO-GPU-2026-11-12.md`](PERF-NO-GPU-2026-11-12.md) §5.1 — 无 GPU 路径的待办与决定。
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — crate 边界与会话数据流。
