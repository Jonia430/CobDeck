# CobDeck 性能审计：无 GPU（WARP 软渲染）路径

日期：2026-11-10
范围：`apps/desktop` 全部渲染/交互路径 + `cob-session` / `cob-term-core` / `cob-git` / `cob-scm` / 文件监视与持久化
方法：五路静态审计（终端、dock 面板、编辑器/Markdown、外壳/模态、运行时）+ 对照 GPUI 0.2.2 源码 + 一处微基准
状态：审计报告，未改动任何产品代码

---

## 0. 结论摘要

一句话：**无 GPU 的瓶颈不在"画得多"，而在"每帧都在重做本可以不做的事"，以及"帧数与覆盖面积没有被真正压住"。**

- 硬件层：GPUI 在没有硬件适配器时回退到 WARP（`Microsoft Basic Render Driver`），每个像素由 CPU 光栅化。
- 已有措施有效，但只覆盖了一半：`gpu.rs` 把终端帧间隔从 8 ms 降到 33 ms、软渲染下禁用 motion，`FrameBudget`/`paint_stats` 提供了计时。**这些压的是"帧数"，没有压"每帧覆盖的像素"和"每帧 CPU 侧的重复工作"。**
- 本轮新发现 **42 条**：5 条数量级问题（P0）、14 条交互级卡顿（P1，含 2026-11-11 用户报告补充的 P1-14）、23 条常驻小税（P2）。早期草稿的摘要写的是 30 条（P2 记 12 条），以 §5 的表为准。
- 进度（2026-11-11，第三批后）：31 条完成、1 条部分完成、9 条未动、1 条接受（P2-15，GPUI 内部，除非 vendor/升级）；以各节的「已落地」标注为准。剩余部分项：P2-16（cells 分配复用）。完成项含 P1-08（`tr` 返回类型 + chrome 元素 id 缓存；状态栏按测量判为不做）与 P2-01/02/03/20/21。新增 P1-14（拖动编辑器分割线的掉帧，用户报告，未测量）。
- 最关键的结构性事实（§1.2）：**任一 pane 的终端发布一帧，GPUI 会把祖先视图一并标脏，root `render` 因此每帧整树重跑**。root 里的面板/编辑器/Markdown 预览不是独立视图，而 GPUI 0.2.2 的 `refreshing` 门控让子视图即使拆成独立 `Entity` 也拿不到 `AnyViewState` 复用——"终端在出字"等于"整个外壳每帧重建一遍"。§1.2 与 §8 第 14 条已按此更正。

优先级总表见 §7，三批施工顺序见 §8。

---

## 1. 成本模型：为什么"无 GPU"改变了排序

### 1.1 一帧到底做了什么

GPUI 0.2.2 的 D3D11 后端每帧：`ClearRenderTargetView` 清整窗 → 按 primitive 类型（阴影/四边形/字形/图像）各一次实例化批绘制 → `Present`。

- 没有 damage tracking、没有部分重绘：任何一次重绘都是整窗清屏 + 整个场景重画（`directx_renderer.rs:189-199`、`:204-207`）。
- **按 primitive 类型批绘制**意味着"元素数量"本身只值几 µs 级树/布局成本；WARP 的主导成本是**覆盖像素 × shader 复杂度**（半透明混合、阴影高斯、大图采样）。
- GPUI 2.2 外壳**没有离屏 surface**：`opacity` 乘进每个 primitive 的 alpha，`paint_layer` 只是批绘制提示，阴影是解析式逐像素 quad，没有 backdrop-filter。真正额外的合成表面只有窗口 acrylic（DWM）。

可动的杠杆只有三个：

| 杠杆 | 含义 | 现状 |
| --- | --- | --- |
| 帧数 | 每帧是否真的需要重画 | 部分压制（33 ms、motion off），但隐藏 pane 与动图仍在满速 |
| 覆盖像素 × shader | 整窗清屏、全窗 scrim、acrlic、阴影 quad、大图采样、重复底色 | 几乎未动 |
| 每帧 CPU | 元素树、文本 shape、解析、整缓冲区扫描、分配 | 面板数据已按 revision 缓存；编辑器/预览/终端仍有每帧 O(缓冲区) 工作 |

### 1.2 关键机制：root 每帧重建

`Window::mark_view_dirty` 会把**祖先视图**一并标脏（`gpui src/window.rs:1304-1317`），`cx.notify()` 的实体是子视图时也一样。因此：

- 任一 `TerminalView` 因新帧 `cx.notify()` → root 也在 `dirty_views` 里 → root `render` 每帧重跑；
- `AnyViewState` 复用（`gpui src/view.rs:208-223`）**只对窗口根视图可用**：条件里还有 `&& !window.refreshing`（`view.rs:213`），而 `AnyView::prepaint` 用 `mem::replace(&mut window.refreshing, true)` 把该视图的 `render` + layout + prepaint 整个包住（`view.rs:225-235`）。因此嵌在另一个视图元素树里的子 `Entity` 永远在 `refreshing == true` 下 prepaint，**命中不了复用**；
- CobDeck 的外壳、编辑器面板、Markdown 预览、dock、状态栏都是 root render 内部的元素，本来就不是独立 `Entity`；即便拆出去也不会复用（见上一条）。

推论：终端持续出字时，`app.rs::render` 每帧重跑，Markdown 预览/编辑器/git 面板的元素树每帧重建。面板数据靠 revision 缓存兜住了 O(n) 的数据准备，但**元素构造、文本 shape、以及 §3.2 的几处 O(缓冲区) 扫描每帧都在付**。

**更正（2026-11-10 晚）**：本节原先把「拆成独立 `Entity`」写成可用的根治办法，这是错的——GPUI 0.2.2 的 `refreshing` 门控让子视图无法复用。这与 [`VSCODE-PARITY-TODO.md`](VSCODE-PARITY-TODO.md) §P6 在 2026-10-31 的评估一致；要真正启用必须改/升级 GPUI，而不是重组视图。

### 1.3 已确认做对了的部分（本轮不重复报告）

有界 feed 队列与背压、帧 latest-wins 合流、颜色在 `cob-term-core` 内解析、`TerminalElement` 只画 `Frame`、Git/搜索/Markdown 解析/diff 行模型按 revision 缓存、`FileDrag` 与上下文菜单用 `Rc` 共享、dock/侧栏收起时跳过构建、进程快照 1 s TTL 共享、SFTP 通道许可、`is_software()` 帧间隔与 motion 降级、`FrameBudget` + `paint_stats` 计时、`ui/text_field` 的 `ShapedLine` 缓存。

---

## 2. 度量与复现

仓库里的验收基线是 `scripts/smoke.ps1`（10 万文件树 / 2001 变更 / 20k 搜索命中 / 10k 行 diff），元素构造耗时 0.11–0.31 ms。审计当时这个基线测不到本轮 P0 的任何一项，因为：

1. 它只覆盖"元素构造"，不含 GPUI 的 layout/paint（`app.rs:1737` 的注释也这么说）；
2. fixture 里没有大 Markdown 预览、没有大缓冲区编辑器、没有大 GIF。

**已补（2026-11-10）**：`scripts/smoke.ps1` 新增 `preview` / `bigfile` 两个 phase，fixture 由 `scripts/perf-fixture.ps1` 生成（475 KB Markdown、5 MiB 编辑器缓冲区，光标还原到末尾），打开并滚动后读 frame budget。P0-01 与 P0-02 现在有自动回归；动画与 watcher 风暴仍只能手动验证。

复现步骤（有显卡的机器也能跑软渲染档位）：

```powershell
$env:COBDECK_FRAME_BUDGET="1"; $env:RUST_LOG="cobdeck=debug"
powershell -ExecutionPolicy Bypass -File ./scripts/run.ps1 -Release
# 关注日志：frame budget: ... ui cpu avg / P95、terminal paint: avg / max
```

三个必测场景：
- a. 打开 ~400 KB 的 `.md` 预览，旁边终端持续出字；
- b. 打开 ~5 MB 文本文件，光标移到末尾，终端同时出字；
- c. 打开 60 帧以上的 GIF/WebP，观察窗口是否永不休眠；
- d. 10 万文件的 FILES 面板里按住方向键（选中重建，见 P1-11）。

基础设施缺口（建议先补，否则"无 GPU 档位"无法回归验证）：

- `gpu::is_software()` 只能从 GPUI 的 info 日志行推断（`gpu.rs:47`），`RUST_LOG` 过滤掉 info 时该记录根本不会送达（`main.rs:101-119` 只抬了全局 `max_level`，env_logger 自己的过滤器仍生效）→ 软渲染档位静默失效。
- 建议加 `COBDECK_FORCE_SOFTWARE=1` 覆盖，并让 `is_software()` 优先读它。

---

## 3. P0：数量级问题（先做）

### P0-01 Markdown 预览每帧重建整篇文档，且不虚拟化

**位置**：`apps/desktop/src/markdown.rs:124-156`（`render_blocks` 遍历全部 Block）、`:722-745`（`inline()` 每帧重解析）、`apps/desktop/src/app/editor/mod.rs:739-757`（`render_markdown_preview`）

```rust
// markdown.rs:135-138
let mut children = Vec::with_capacity(blocks.len());
for block in blocks {
    children.push(render_block(theme, block, &mut link_id));   // 全文档，每帧
}
```

**为什么贵**：`PreviewCache` 只缓存了 `Vec<Block>`（切块），**行内标记解析 `inline()` 与代码着色 `scan_line()` 仍在 render 期跑**：每帧对全文每个字符走一遍状态机，重新分配 `plain: String` + `spans`/`links` 两个 Vec；未闭合的 `*` 或 `` ` `` 还会触发 `source[after..].find(marker)` 的 O(n²) 回落。随后把整篇文档建成元素——512 KB 约 7000–9000 行文本、1.5×10⁴ 元素——再整篇 layout/shape/paint。

叠加 §1.2：只要终端在出字，这份成本每帧付一次。`overflow_scroll` 不裁剪 layout/prepaint，滚动 1 px 也重排整篇。

**修法**（两步，可分开提交）：
1. 把 `(plain, spans, links)` 与 `scan_line` 结果搬进 `Block`，随 `PreviewCache` 的 `Rc` 一次算出；`inline()` 的未闭合回落改线性。
2. 预览按块虚拟化：`gpui::list` + `ListState`（变高处缓存测量），或先做"可见块区间 + 上下各 3 屏"；`link_id` 按块稳定编号。

**验证**：400 KB 文档下 render P95 从数十 ms 降到亚毫秒；滚动条不逐帧跳动。

**已落地（2026-11-10，第一步：解析进缓存）**：

1. `Block` 里的每个文本 run 现在附带它的行内解析结果：`Block::Paragraph(Inline)`、`Heading { text: Inline }`、`Quote(Vec<Inline>)`、`ListItem { text: Inline }`、`Table { header: Vec<Inline>, rows: Vec<Vec<Inline>> }`；`Inline { plain, spans, links }` 的 `plain` 与链接 URL 都是 `SharedString`，所以绘制时是 `Arc` 引用计数而非逐帧拷贝文本。
2. 代码块改成 `CodeLine { text, spans }`：`scan_line` 的 token 在 parse 期算完，绘制期只按主题把 token 映射成颜色（颜色仍然每帧从 `ThemeSnapshot` 取，主题切换照常生效）。
3. `parse()` 成为唯一读源码的地方，`render_*` 只做元素构造。
4. `inline()` 重写为线性：未闭合的定界符用"一次未命中即永久未命中"的标志记忆，`]` 用游标（`DelimiterCursor`）记住上次搜索位置，三种扫描互不重叠。原来形如 `"["×N + "]"`、`"[x]("×N` 的文本是 O(n²)，512 KB 首次预览会卡死数十秒。
5. `link_id` 从"渲染时递增"改成按块的前缀和（`link_slots`），每块的 `InteractiveText` id 与"哪些块在屏幕上"无关——这是第二步虚拟化的前提，也保证表格里每个单元格的 id 不重叠。

回归测试（`markdown.rs`）：
- `a_document_full_of_stray_markers_is_scanned_once`：五种病态输入（20 万 `[`、5 万 `[x](`、10 万 `![`、20 万 `*`、20 万 `` ` ``）必须逐字节保留为字面文本。二次实现会在这里挂住几分钟。
- `every_text_run_is_parsed_once_with_the_document`：标题/段落/引用/列表/代码/表格单元格的 spans 与 links 在 parse 之后就必须非空，否则说明绘制期还在解析。
- `link_slots_count_every_hitbox_a_block_owns`：链接 id 前缀和的槽位数（含"最宽行 3 列"的表格）。
- 既有块结构测试改为断言"块类型 + 可见文本"，行内解析本身由 `inline_*` 系列测试覆盖。

**当时的下一步（第二步，已落地，见下）**：整篇元素树仍在每帧重建（512 KB ≈ 1.5×10⁴ 元素）、`overflow_scroll` 也不裁剪，滚动 1 px 仍重排整篇。按块虚拟化（`gpui::list` + `ListState`，或可见区间 + 上下各 3 屏）做之前，这一步已经把"每帧解析整篇"降为"每编辑一次解析一次"。

**已落地（2026-11-10，第二步：按块虚拟化）**：

1. 预览改为 GPUI 的 `gpui::list` + `ListState`（`CobDeckApp::preview_list`，overdraw 600 px）：每个顶层 `Block` 是一个 item，只有可视区上下各一屏的块会调用 `render_block` 构造元素。512 KB 文档不再每帧构造 1.5×10⁴ 个元素，也不再整篇 layout/prepaint。
2. `markdown::link_offsets()` 仍按整篇文档一次性算出每块的首个 `InteractiveText` id，列表只画可见块时两个块不会共享 id（原有的 `link_slots` 前缀和测试保留）。
3. 文档变化（tab id / version / 块数）时 `splice` 全部 item 并恢复 `logical_scroll_top`，测量高度随内容失效；宽度变化由 GPUI 在列表 prepaint 时自动失效。间距从原来的 `p_4` + `gap_3` 移进每个 item 的 padding，item 才能被单独测量。
4. `render_block` 仍是纯元素构造：不读源码、不调用 `inline()`/`scan_line()`。

人工验证见 `docs/PERF-VERIFY.md`。

### P0-02 编辑器每帧对整缓冲区做三遍 O(n) 扫描

**位置**：
- `apps/desktop/src/app/editor_model.rs:453-455` `dirty()` = `self.text != self.original`（整段 memcmp）；调用点 `editor/mod.rs:1579`、`:1584`（每个标签一次）、`:1799`（`any(dirty)`）
- `apps/desktop/src/app/editor_model.rs:457-468` `cursor_line_column()`：`matches('\n').count()` + `rsplit` + `chars().count()`；调用点 `editor/mod.rs:1904`（每帧的 `uniform_list` processor）、`1348`、`diff.rs:1678`、`nav.rs:16`
- `apps/desktop/src/app/editor/mod.rs:96-104` `EditorLineIndex::fits()`：逐行两次 `is_char_boundary`；调用点 `editor/mod.rs:720-727`（每帧）

```rust
// editor_model.rs:457-466
let before = &self.text[..clamped];
let line = before.matches('\n').count();
let column = before.rsplit('\n').next().map(str::chars).map(Iterator::count).unwrap_or(0);
```

**为什么贵**：编辑器上限 5 MB、`EDITOR_MAX_LINES = 100_000`。最坏情况每帧：`dirty()` 3–5 次全缓冲比较（15–25 MB memcmp）、`cursor_line_column()` 3 遍光标前字节、`fits()` 10⁵ 行 × 2 次边界检查。弱 CPU 上每帧 1–3 ms 固定税，且与"这帧有没有改动"无关。

**修法**：
- `OpenFile` 增加 `dirty: bool`，由 `touch()`/undo/redo/reload/save 维护（漏一处会显示错误的未保存标记，需要一致性测试）。
- `cursor_line_column()` 用 `ranges.partition_point` 求行号（O(log n)），列只算 `[line_start, cursor)`。
- `fits()` 的键改为 `OpenFile::content_revision`，降为 O(1)。**不要**削弱现有校验——它防的是同长度 reload 后在多字节字符中间切片的 panic。

**已落地（2026-11-10）**：

1. `cursor_line_column()` 在每帧绘制那处换成 `EditorLineIndex::line_of(cursor)`（`ranges.partition_point`，O(log n)），大文件把光标放到末尾时不再每帧扫描整段前缀。
2. `OpenFile` 新增 `dirty: bool`，由 `touch()` / `set_original()` / `reload_text()` / `restore_buffer()` / `adopt_revision_of()` 维护，`dirty()` 只读标志；`text`/`original` 的写入点全部收进这几个方法（`replace_editor_text`、`undo_edit`、`redo_edit`、新增的 `insert_at_caret`/`remove_before_caret`/`remove_after_caret`、find 的 replace/replace-all、远端改写后的 reload、热退出恢复）。
3. `EditorLineIndex::fits()` 改为 `(tab, version, text_len)` 三项整数/长度比较，O(1)：`tab` 是 `OpenFile::id`（每个标签唯一，重开同一路径不会命中旧索引），`version` 由 `touch()` 唯一维护。**没有削弱**防护——同长度换缓冲的 panic 由"id + version 必须同时相同"挡住，`text_len` 作为"漏调用 `touch()`"的最后一道便宜检查；另有一致性测试逐条覆盖。

一致性测试（`editor/mod.rs`、`editor_model.rs`）：

- `every_buffer_mutation_entry_point_keeps_dirty_and_version_in_sync`：对每个入口断言"revision 前进 + `dirty == (text != original)`"，包括 undo 回到保存文本必须变干净、保存不推进 revision、空操作不置脏、热退出恢复必须是脏的。`dirty()` 在 `#[cfg(test)]` 下还会交叉校验标志与真实比较结果，漏调用 `touch()` 会直接失败。
- `the_line_index_only_fits_the_buffer_it_was_built_for`：换标签、换 revision、换长度三种不命中，其中"同长度不同缓冲"正是原实现防的 panic 场景。
- `a_reloaded_buffer_that_changed_size_is_refused`：Replace All 改大/改小后旧索引必须失效。

人工验证见 `docs/PERF-VERIFY.md`。

### P0-03 动画图片每帧无条件请求下一帧 → 整窗永续重绘

**位置**：`apps/desktop/src/app/image_model.rs:131-144`

```rust
if now.duration_since(last_frame) >= delay { /* 前进一帧 */ } else { /* 什么都不做 */ }
let frame = animation.frame.min(frame_count - 1);
window.request_animation_frame();          // 无条件，delay 未到也请求
```

**为什么贵**：`request_animation_frame()` = `on_next_frame(notify(current_view))`，视图变脏会把 root 标脏（§1.2）→ **整窗按最高刷新率连续重绘**。500 ms/帧的 GIF 也让窗口顶到 60–144 fps 全窗软件重绘。开着动图标签的机器永远不会空闲。

次级问题：
- `window.paint_image` 按 `(image_id, frame_index)` 建 atlas tile，D3D11 atlas **没有淘汰**（`gpui src/platform/windows/directx_atlas.rs:71-93`，`remove` 需显式调用）→ 循环一圈后每帧全尺寸位图都留在 atlas（内存 + 首圈逐帧上传卡顿）。
- atlas 无 mipmap：4000×3000 缩到 800 宽仍按全分辨率双线性采样。

**修法**：只在 `now - last_frame >= delay` 时请求下一帧；非活动 tab / 窗口失焦暂停，恢复时补一帧；软渲染档位降到 ≤4 fps 或只显示首帧；大比例缩小时后台预缩放到目标尺寸再上传。

**已落地（2026-11-10，`4faf26e`）**：`image_frame_index` 只在图片的首次绘制请求一帧；`schedule_image_frame` 按图片自身 delay 只排一个重绘定时器（0 延迟钳到 10 ms），不再每帧 `request_animation_frame()`；非活动标签不再进入渲染，因此不再排程。**未做**：atlas tile 淘汰与 mipmap、软渲染 ≤4 fps、窗口失焦暂停——都属于图片查看器的后续工作。

### P0-04 毛玻璃在软渲染下默认开启（一行修复、影响 100% 的帧）

**位置**：`apps/desktop/src/app.rs:2366-2374` `glass_active()`、`crates/cob-config/src/lib.rs:517-519`（默认 `true`）、11 个内置主题全部声明 `[material]`（`window_alpha` 0.68–0.88）

```rust
self.settings.window_material
    && self.theme.material().is_some()
    && cfg!(any(target_os = "windows", target_os = "macos"))   // 没有 gpu::is_software()
```

**为什么贵**：GPUI 把 `Blurred` 映射成 Windows acrylic，DWM 每提交帧对整窗 blur + alpha blend，**DWM 在无 GPU 机器上本身也跑 WARP**，同时失去 opaque 直排快路径；我们的 root 背景是 alpha 0（`app.rs:2741-2745`），六个外壳面板各带半透明，等于整窗再混合一次。

**修法**：`glass_active()` 加 `&& !crate::gpu::is_software()`（`enter_animation` 已有同样门控，`app.rs:2356`）。`sync_window_material` 已是变化门控，不用改。风险只在观感。

**已落地（2026-11-10，`240589d`）**：`glass_active()` 已加 `!gpu::is_software()`，软渲染窗口保持不透明；`sync_window_material` 未改。

**已撤销（2026-11-25）**：这条门控把"性能代价"当成了"环境不支持"，虚拟机上的 `Microsoft Basic Render Driver` 因此永远开不了毛玻璃（ELYTerminal 在同类环境可以）。模糊由 DWM 合成，不经过 GPUI 光栅化，gpui-fast 的 DirectComposition swapchain 也是 premultiplied alpha，所以能力上没有问题。`glass_active()` 与 `backdrop::material_support()` 都已去掉软件渲染判定；软件渲染下每帧整窗模糊/混合的成本仍在，改由用户关掉 **毛玻璃窗口** 开关（该开关本来就是这个用途）。本项从"默认禁用"降级为"默认开启 + 用户逃生口"。

### P0-05 模态打开时背景仍被完整栅格化，再叠一层全窗 scrim

**位置**：`apps/desktop/src/app.rs:2627`（先构建 `content`）→ 全窗 `0xcc` 遮罩 `apps/desktop/src/ui/kit/overlay.rs:35`；调用点 `settings.rs:1423`、`palette.rs:350`、`modals.rs:784`、`ssh.rs:871`、`remote.rs:1417`

**为什么贵**：模态打开时背景的终端/编辑器/列表照常完整 layout + 光栅化，再被 80% 不透明遮罩混合一遍——像素成本接近 2×。设置页"恢复默认"确认框还叠两层 scrim（`settings.rs:1508`）。

**修法**：`modal_is_open()` 时把 `content` 换成占位，scrim 提到 ~0.95；最小改动是此时跳过 `sidebar` / `dock` body / `editor_panel` 构建。代价是失去"背景隐约可见"，属产品取舍，建议做成软渲染档位下的自动行为。

**已落地（2026-11-10）**：做成软渲染档位的自动行为，硬件路径不变：

1. `KeyboardOwner::covers_window()` 只对**铺全窗 scrim** 的表面为真（各类确认框、设置、命令面板、SSH、工作区/文件对话框、hunk、Agent 说明、启动恢复）；`ContextMenu` / `ThemeMenu` / `BranchInput` / `InlineFileEdit` 仍浮在实时内容上，不触发占位。match 穷举，新增表面必须显式选边。
2. `render` 在 `covering_modal` 时把 `content` 换成一块同色占位，跳过 sidebar、tab bar、status bar、dock（含 rail）与编辑器面板/全屏覆盖；标题栏保留，窗口按钮不移动。
3. scrim 的 `0xcc` 没有改：占位本身是纯色，透明度已经看不出差别，抬高 alpha 只增加一处无收益的改动。

**残留**：占位是"整块替换"，打开/关闭对话框时无动画（软渲染本来也禁用 motion）；硬件路径仍是原样。人工验证见 `docs/PERF-VERIFY.md`。

---

## 4. P1：交互级卡顿与每帧固定税

### P1-01 终端每帧 3 次满窗格填充 + 逐单元格分配

**位置**：`apps/desktop/src/ui/terminal_view.rs:1898`（root div 的 `.bg()`）、`apps/desktop/src/ui/terminal.rs:146`（元素整 bounds quad）、`:154-186`（每行对默认背景色的 run 再画满宽 quad）、`:314-365`（`text_segments`）

```rust
// terminal.rs:146 已经整 pane 铺了一次
window.paint_quad(gpui::fill(bounds, to_hsla(self.palette.background)));
// 154-186 仍然每行把默认背景色的 run 画一遍（col == cols 的哨兵强制 flush）
if run_start < col { window.paint_quad(gpui::fill(rect, to_hsla(run_color))); }
```

**为什么贵**：同一块窗格面积每帧被纯色填充 3 次（root div 底色 + 元素 quad + 每行 run），WARP 下是纯 overdraw。1160×756 的窗格 ≈ 87.7 万像素，3 次 ≈ 263 万像素/帧，而字形像素只有约 40 万。这是"每帧每 pane 无条件发生、与内容无关"的最大一笔纯像素浪费。

`text_segments` 每行还新建 `Vec<Segment>`，每个非空格调用 `cell.text()` → `String::with_capacity(1+zero_len)`（`crates/cob-term-core/src/frame.rs:66-78`），ASCII 合并时 `push_str` 进 run 后丢弃，run 再 `SharedString::from`（`terminal.rs:243-248`）拷一次。145×42 全屏 TUI 约 5000–6000 次分配/帧。

**实测（本机 release，`target/tmp/alloc_probe.rs`，模拟 145×42、80% 单元格有字）**：逐单元格 `String` + 每段 `Arc<str>` = **0.776 ms/帧**；复用缓冲区 = **0.178 ms/帧**，省 77%。`paint_stats` 本机整段 paint 均值 0.52 ms——同一量级，说明分配占终端 paint 的大头。

**修法**：
1. 删掉 root div 的 `.bg()`（元素 quad 已覆盖）；span 循环里 `run_color == palette.background && selection.is_none()` 时跳过。把 run 计算抽成纯函数 `background_runs(frame, row, selection, base)` 便于单测。
2. `FrameCell::push_text_into(&mut String)`，`text_segments` 用可复用缓冲区 + `(col, range)` 切片；段构建上移到 view，按 `frame.generation` 缓存。
3. （可选，收益最大）按 `(row, generation)` 缓存 segments 与 `ShapedLine`：帧没变的重绘只剩 quad。

**已落地（2026-11-10）**：第 1、2 步已完成（`background_runs` 改为 `&mut Vec` 复用缓冲、`push_text_into` 同时用于 paint 与输入镜像、div 底色删除、退化网格仍画底色）；**第 3 步**改用逐行内容比较而不是 `(row, generation)`：

1. `TerminalView` 持有 `TerminalPaintCache`（`Rc<RefCell<_>>`，随 `TerminalElement` 进入 paint），每行保存上一帧的 `FrameCell` 与已 shape 的 `ShapedLine`。
2. 绘制前按行比较 cells（`PartialEq` 覆盖字符、宽字符/spacer、fg/bg、style，以及并发加入的 `bg_default`）：相同的行原样复用，变化的行才重建 segment 并调用 `shape_line`。连续输出时通常只有底部一行失效，而不是整屏。
3. 字体、字号、scale、帧列数变化时整体失效；帧比绘制网格窄/矮（resize 在途）时该行不命中，重新 shape 而不是复用。
4. 同一帧的重复重绘（选区拖动、滚动条悬停、光标闪烁）全部命中缓存，只剩背景 quad 与光标。

代价是每个可见 pane 保留一份行 cells 作为比较基线（42×145 约 195 KB）。人工验证见 `docs/PERF-VERIFY.md`。

### P1-02 `refresh_git` 仍在 UI 线程跑 5 条 git 命令（20+ 个动作处理器）

**位置**：`apps/desktop/src/app/scm.rs:1708-1739`；调用点 20 余处（`scm.rs:2104 / 2146 / 2180 / 2262 / 2271 / 2301 / 2617 / 2643 / 2666 / 2693 / 2730 / 2779 / 2815 / 2830 / 2852 / 2873 / 2894 …`）

```rust
if let Some(repo) = self.git.as_ref() {
    let status = repo.status();
    let branches = repo.branches().unwrap_or_default();
    let details = repo.branches_detailed().unwrap_or_default();
    let log = repo.log(15).unwrap_or_default();
    let stashes = repo.stash_list().unwrap_or_default();
```

**为什么贵**：仓库自己记录了实测——"six to eight `git` processes, about 450 ms on Windows"（`scm.rs:1457-1461`）。`PERF-01` 只把**激活路径**改异步（`spawn_local_git_refresh` 已存在，`scm.rs:1550`），**动作路径**（stage/unstage/discard/commit/hunk）仍同步——每次点一下冻结整窗半秒。

**修法**：`refresh_git` 改调 `refresh_git_async`（generation 已有）；`sync_git`（`scm.rs:1432`，在 `sync_workspace_fs` 里同步跑 `GitRepo::new` + 4 条命令）同样异步。`quick_diff` 不能再从 UI 同步读 `repo.diff_hunks`。

**已落地（2026-11-10）**：`refresh_git` 走 `spawn_local_git_refresh`（`details` 仍按面板可见性门控，repo 缺失时 `Open` 回退）；`sync_git` 删除，三个调用点改用 `sync_git_async`。Quick Diff 也按 VS Code 的模型重做：不再跑 `git diff`，而是取 index 里的基线（`GitRepo::index_text`，一次 `git show`，按 `git_status_revision` 缓存、在 worker 上取）再用 `cob_git::changed_lines` 进程内比对；带 `(路径, 缓冲区版本, 状态修订)` 缓存键，保存与去抖落地不再各算一次；`set_git_status` 在状态未变时不再抬修订号。人工验证见 `docs/PERF-VERIFY.md`。

### P1-03 本地保存整条同步在 UI 线程（默认 350 ms 自动保存）

**位置**：`apps/desktop/src/app/editor/mod.rs:481-495`、`apps/desktop/src/fs_service.rs:502-519`、`crates/cob-fs/src/lib.rs:614-622`

```rust
match service.write_file_encoded(&path, &text, encoding, eol, expected, force) {
    FsReply::Ready(result) => self.finish_save(...),      // 本地 = 同步
    FsReply::Pending(rx) => { ... }                      // 只有远程走异步
}
```

**为什么贵**：默认 `AfterDelay` + 350 ms（`cob-config 264`）。每次停手 350 ms，UI 线程上：clone 整个 buffer → 再编码一份 → 读回旧文件 → sha1 → 写临时文件 → `sync_all()` → rename。复杂度 O(文件大小)，冷缓存 100 ms+。这是全应用**最频繁的同步 IO**。

**修法**：本地分支也走 `worker`（`FsReply::Pending` 路径已存在），`finish_save` 回 UI 执行；`Drop`/关窗/切工作区对 pending 保存做一次同步 flush。

**已落地（2026-11-10）**：`FilesService::write_file_encoded` 的本地分支改为 `pending_write`（worker 线程 + 有界回执），`save_file_at` 的既有 `Pending` 分支直接接管（`saving` 标志、`close_after_save`、失败保留 buffer 全部复用）；`fs_service` 维护在飞写入计数，`Drop` 里 `wait_for_pending_writes(3s)` 兜住退出前最后几帧的保存。人工验证见 `docs/PERF-VERIFY.md`。

### P1-04 文件 watcher：无界队列 + 无忽略过滤 + UI 线程逐路径处理

**位置**：`apps/desktop/src/app/files.rs:474-516`（`std::sync::mpsc::channel()` 无界、`collect_watch_event` 无去重、200 ms 合流窗但 `paths` 无上限）、`files.rs:545`（先 push 再判忽略）、`files.rs:594-618`（O(editors×paths) 比较，命中就 `stat` + 整文件读 + etag）

**为什么贵**：`RecursiveMode::Recursive` 监听整个工作区，`target/`、`node_modules/`、`.git/` 事件照样上报，忽略表只在 UI 侧事后过滤。一次 `cargo build` / `git checkout` 可攒数千到数万条路径，随后 UI 线程逐条 `to_string_lossy().replace('\\',"/")`（每条 2 次分配）。

**修法**：在 watcher 线程内收敛——按"顶层目录 + 扩展名"去重，忽略前缀入队前丢弃，`paths` 加上限（超限置 `refresh_root` 哨兵退化为整树刷新）；编辑器的 `stat`/`read` 搬到 `worker` 按 etag 应用。

**已落地（2026-11-10）**：

1. **watcher 线程内收敛**：新增 `WatchBatch`，`prepare_watch_batch` 在 watcher 线程里按 `Path` 组件丢弃 `target/`、`node_modules/`、`.git/` 等忽略树——在 `to_string_lossy` 之前，编译风暴不再为每个目标文件付两次字符串分配。根级 `.git` 只置 `git_relevant`（GIT 面板仍需刷新），嵌套 `.git`（子模块）按原语义只忽略。
2. **路径数上限 + 溢出哨兵**：`MAX_WATCH_PATHS = 2048`（去重后）。超过上限时批次只带 `rescan = true`，`handle_files_changed` 改为一次 `reload_tree` + 对所有本地打开编辑器做外部变更检查，不再逐条路径处理。4 个单测覆盖忽略树、`.git` 语义、去重先于上限、超限降级。
3. **编辑器 `stat`/`read` 搬 worker**：`handle_external_file_changes` 只做快照（id/path/etag），`check_external_file` 在工作线程里 `stat` + 读文件 + 算 etag，结果回 UI 线程由 `apply_external_checks` 应用。用 `OpenFile::id` 和快照 etag 双重校验：worker 运行期间保存/重载过的标签，其结果直接丢弃，不会把旧内容盖到新缓冲区上。语义不变：干净文件重载、脏文件显示 Reload/Force、删除变 orphan/关闭、`stat` 错误写 `editor.error`。

人工验证见 `docs/PERF-VERIFY.md`。

### P1-05 不可见 pane 与 stash 的工作区仍按 33 ms 造整帧

**位置**：`apps/desktop/src/app/panes.rs:325`（**唯一**设置点）、`app/remote.rs:544`、`app/workspaces.rs:339`；`crates/cob-term-core/src/terminal.rs:296-302`

**为什么贵**：`frame_interval` 只在建 pane 时设一次，之后无论是否可见都不变。非活动 tab 的 pane、`spaces` 里 stash 的工作区仍每 33 ms 做 `terminal.frame()`（`vec![FrameCell::default(); cols*rows]` 全视口扫描 + 调色板解析）并 publish（`actor.rs:1367-1380`），UI 端 wake 循环照样换 Arc 并 `cx.notify()`（`terminal_view.rs:232-256`，`frame=None` 时也 notify）。后台 `yes`/构建日志会持续把整窗拉去重绘。

**修法**：切换 tab/工作区时对离开的 pane `set_frame_interval(250ms)`，进入的恢复 `gpu::frame_interval()` 并 `publish_now`（`Command::SetFrameInterval` 已存在，`actor.rs:1093`）；更好的做法是新增 `Command::SetVisible(bool)`，隐藏时只累加 dirty 不发布。

**已落地（2026-11-10）**：采用后者。新增 `Command::SetVisible(bool)` / `SessionHandle::set_visible`：隐藏时只置 dirty、不建快照；重新可见时强制发布当前画面。UI 侧 `sync_pane_visibility` 在 render 序言里按"活动 tab 的叶子 / zoom 后的唯一 pane"计算，仅在状态翻转时发命令（每帧每 pane 一次比较、无分配）；`SpaceRuntime::take_active` 会隐藏被 stash 的工作区，新建 pane 初始隐藏，首次同步即校正；编辑器全屏时所有 pane 也算隐藏。人工验证见 `docs/PERF-VERIFY.md`。

**已知残留：窗口最小化**。GPUI 0.2.2 没有公开的 minimize / occlusion 钩子；Windows 平台层在 `WM_SIZE`/`SIZE_MINIMIZED` 时把 `request_frame` 回调摘走（`gpui src/platform/windows/events.rs:175-179`，`draw_window` 因此直接返回），所以最小化期间**不会重绘**，但 actor 仍按"可见 pane"以 33 ms 出帧、UI 侧仍做换帧与 notify。要彻底消除只能在本进程枚举顶层窗口查 `IsIconic`（多窗口还要区分是哪个窗口），而剩余成本是"每 33 ms 每可见 pane 一次快照"，低于引入 Win32 窗口枚举的复杂度，暂不处理。

### P1-06 搜索：每个键起一个新线程全树遍历，且不可取消

**位置**：`apps/desktop/src/app/search.rs:206-223`（`sync_file_search` 从 render 每帧调用，签名一变立即 `start_file_search`）、`fs_service.rs:688-719`（每次新起 OS 线程跑 `find_with_timeout` + `cob_search` 全树遍历）

**为什么贵**：generation 只丢弃**结果**，不停止**遍历**。连打 "hello" = 5 个线程同时走目录树，弱 CPU 上直接抢走渲染线程的核。命令面板 `?term` 同理无去抖。

**修法**：加 150–250 ms 去抖（复用 git 刷新的 generation + timer 模式）；遍历接受取消标志，每 N 个目录查一次。

**已落地（2026-11-10，第一步）**：`sync_file_search` 在启动遍历前加 180 ms 去抖（`search_debounce` 生成号，只有最后一次停顿的查询会真正启动），忙碌状态立即置位。

**已落地（2026-11-11，真取消 + 面板去抖）**：

1. `cob_fs::Cancellation`（`Arc<AtomicBool>`）作为本地 walk 的协作取消标志；`LocalFs::find_with_timeout_cancelled` 和 `cob_search::search_cancellable` 在入口与每个条目之间检查它，命中即带部分结果返回。
2. `FileSearchState` 持有当前遍历的取消句柄：`sync_file_search` 在签名变化时**先取消旧遍历**再去抖；`clear_file_search`（关闭面板/切工作区）也取消。generation 仍负责丢弃过期结果，二者互补。
3. 命令面板 `?term` 内容搜索加同样的 180 ms 去抖（`palette_debounce` 令牌）并持有取消句柄；关闭面板或改查询会同时取消在跑的遍历。普通快速打开的文件名搜索保持即时响应（有 5 s 上限）。
4. 远程 grep 无法中断进程，只能在启动前和返回后检查标志并丢弃输出；这一点在 `SearchRequest::cancel` 的注释里写明。

新增单测：`a_cancelled_name_walk_stops_before_reading_the_tree`（cob-fs）、`a_cancelled_content_walk_stops_before_scanning`（cob-search）。人工验证见 `docs/PERF-VERIFY.md`。

### P1-07 `sync_meta` 每块输出都克隆整个 `SessionMeta`

**位置**：`crates/cob-session/src/actor.rs:959-966`；调用点 `:1292`（每块输出）、`:1311`、`:972`、`:984`

```rust
fn sync_meta(&mut self, change: MetaChange, force: bool) {
    let snapshot = self.tracker.snapshot();    // 3 个 String + activity[48] + diagnostics
    *self.meta.lock() = snapshot;              // 与 UI 共享的锁
    if change.changed() || force || self.last_meta.elapsed() >= 250ms { ... }
```

**为什么贵**：节流只作用在事件上，**快照与加锁无条件执行**。64 KiB 一块的洪水 = 每块一次多 String 分配 + 一把 UI 也在抢的 Mutex；纯 flood 时 160–1000 次/s，全在还要解析 VT 的 actor 线程上。UI 侧 `app.rs:1421` 侧栏每帧又对每个 pane `session.meta()` 克隆一次。

**修法**：条件先算、后建快照；`meta` 改存 `Arc<SessionMeta>`（读侧只 clone Arc）；侧栏改读便宜的 `MetaKey`（`terminal_view.rs:228` 已有）。

**已落地（2026-11-10）**：先由 `c2747b3` 把条件判断放到快照与加锁之前；随后 `meta` 改存 `Mutex<Arc<SessionMeta>>`，`sync_meta` 换入一个新 `Arc`，`SessionHandle::meta()` 只 clone `Arc`——侧栏每帧每 pane 的成本从"克隆 3 个 String + activity 数组"降为一次引用计数。`SessionEvent::Meta` 仍是纯唤醒，不携带快照；`TerminalView` 的 `MetaKey` 门控不变。`agent_ui_capture` 测试改为借用字段。

### P1-08 外壳每帧的字符串与 id 税

**位置**（均为每帧）：
- `self.tr(...)` 返回 `String`（`app.rs:2202`，入参全是 `&'static str`）→ 每帧 60–150 次堆分配（状态栏、侧栏、菜单、对话框、pane header、dock 轨道）
- `SharedString::from(format!("..."))` 每帧为每个可交互元素重造 id：`shell.rs:415/460/813/916`、`shell.rs:58/87`（侧栏每 workspace 4 个）、`editor/mod.rs:1589`（每个标签）→ 常规布局 80–120 次（`String` + `Arc<str>` 两次分配）
- 状态栏每帧 `format!("{}×{}")` / `label()` / encoding+EOL（`shell.rs:1131/1150`），还有几乎不显示的 tooltip `vec![self.tr("Settings"), "Ctrl+,".to_string()]`
- 侧栏每帧对每个 pane `session.meta()` 克隆 + `agent_tag` 重解析颜色（`shell.rs:9-48`、`app.rs:1421`）

**修法**：`tr` 返回 `&'static str`/`Cow`（静态分支零分配，编译期会暴露所有依赖 `String` 的点）；id 挂到模型（Tab/PaneRuntime 缓存 `SharedString`，索引用 `ElementId::from(index)`）；状态栏字符串挂到 `frame.generation`/`OpenFile.version`。

### P1-09 阴影 quad 在 WARP 下的像素成本

**位置**：`apps/desktop/src/ui/material.rs:24-40`（`Floating` = blur 32 + blur 4，`Raised` = blur 20 + blur 3）、`ui/kit/surface.rs:22`（`Raised` → 7 个确认框）、`surface.rs:65`（`Floating` → 命令面板、设置页）、`material.rs:73`（输入框聚焦环，聚焦时每帧）

**为什么贵**：GPUI 的阴影是解析式 quad，按模糊半径外扩，每像素做高斯近似采样。命令面板 680×520 加两层阴影约 87 万像素/帧，面板开着就每帧画。WARP 下是几十 ms 级 [待测，需真机数字]。

**修法**：软渲染档位把 blur 降到 6–8 或返回空 Vec，用 `border_strong` + `frosted_highlight` 表达层级（`material.rs:89` 的断言 `floating.blur > raised.blur` 要同步改）。

**已落地（2026-11-10）**：`elevation_for(theme, level, software)` 在软渲染下只返回**一层**短模糊：`Raised` 6 px、`Floating` 8 px，alpha 减半、偏移减半；两层宽高斯只在硬件路径构建。聚焦环的 blur 由 4 降到 2（面积小，保留可读性）。层级文字仍由 `border_strong` + `frosted_highlight` 表达。测试同时覆盖两条路径与「floating > raised」的次序。人工验证见 `docs/PERF-VERIFY.md`。

### P1-10 actor tick 固定 8 ms，与帧间隔脱钩

**位置**：`crates/cob-session/src/actor.rs:868`（`tick(8ms)`）、`:887-943`（每 tick 走 pending_exit/resize/sync/hold/flush + `tracker.tick`）；`SCREEN_POLL = 100ms`（`actor.rs:768`）

**为什么贵**：WARP 下帧发布已降到 33 ms，tick 仍是 125 Hz/pane。8 pane = 1000 次唤醒/秒 + 1000 次状态机求值，与渲染抢核且不随可见性/输出量变化。`SCREEN_POLL` 在持续输出时每秒 10 次整屏 `String` 分配 + manifest 正则（`terminal.rs:396-402`，每行一个 `String`）。

**修法**：tick 周期取 `frame_interval`（33 ms 仍有 4.5 倍余量覆盖 150 ms PTY settle）；`tracker.tick` 只在有输出或 Meta 变化时跑；软渲染档位 `SCREEN_POLL` 提到 200–250 ms；`visible_lines()` 复用缓冲。

**已落地（2026-11-10）**：

1. actor 的 tick 周期初值取 `frame_interval`，`SetFrameInterval` 之后重建定时器（软件渲染 33 ms，硬件仍是 8 ms）。8 pane 从约 1000 次唤醒/秒降到约 240 次。
2. `SCREEN_POLL` 改为 `frame_interval × 6`，钳在 100–250 ms：硬件仍是 100 ms，软渲染约 198 ms。
3. `Terminal::visible_lines_into(&mut Vec<String>)` 复用行缓冲；actor 持有一个 `Screen`，每次轮询原地覆盖标题与各行，不再每行分配两个 `String`（`trim_end().to_string()` 的那次也去掉了）。测试覆盖缓冲复用（指针与容量不变）。

### P1-11 FILES：一次选中/方向键 = 整个行模型重建

**位置**：`apps/desktop/src/app/files.rs:385-395`（键盘路径先 `visible_rows()`、再把所有 path clone 进 `paths`）、`:1794-1822`（`FileRowsKey` 含 `explorer_revision`）、`crates/cob-explorer/src/lib.rs:494-499`（`select_only` → `touch()` 抬 revision）、`files.rs:1889-1917`（`build_file_rows` 每行 clone 2–8 个 String）、`:2272/2278-2285`（`git_badge` 对 `git_status.files` 两次线性扫描）

**为什么贵**：选中态被算进了行模型的 revision，于是**一次点击或一个方向键 = 整个行模型重建**：`visible_rows()` 再 flatten 一遍（每行 clone path+name）→ 每行 clone 若干 String + 建 `Rc<FileDrag>` → 每行 `git_badge` 对 2001 个变更做两次线性扫描。基准规模下约 2000 可见行 × 2001 变更 ≈ 4M 次字符串比较 + 3 万次分配/按键；10 万文件全展开更差。这是"按住方向键浏览文件树逐行顿挫"的主因，也是本轮唯一**随 fixture 规模线性增长**的交互项。

**修法**：把 `selected` 从行模型里摘出去（paint 时 `explorer.is_selected(path)`，或给选中集合单独一个 revision）；`git_status_revision` 变化时建一次 `HashMap<&str,&GitFile>` 替代每行两次扫描；键盘导航复用已缓存的 rows。

**风险**：`FileDrag` 的 `paths` 是模型的一部分（拖拽载荷），摘出 `selected` 后必须在按下拖动时按当前 selection 现算，或另给 revision（与已修复的 `git_rows_revision` 同款约定）。

**已落地（2026-11-10）**：`cob-explorer` 拆出 `selection_revision`，选中操作不再抬 `revision`；`FileListRow::Tree` 去掉 `selected`/`drag`，paint 时用 `explorer.is_selected` 解析，拖拽载荷改由每帧一份 `FilesSelection` 快照（按"选中修订 + 后端 + 根"失效）生成，只有可见行付代价；`build_file_rows` 建一次 `path → &GitFile` 索引传给 `git_badge`，替代逐行全表扫描。键盘路径随后由 `5bea667` 收尾：复用已缓存的 `ordered` 共享列表，不再 flatten 或克隆全部 path。人工验证见 `docs/PERF-VERIFY.md`。

### P1-12 GIT：默认展开的提交/储藏行每帧无条件构建 + 行内 action 的 hitbox 密度

**位置**：`apps/desktop/src/app/scm.rs:1004-1021`（`graph_rows` 在折叠判断之外构建；`git_graph_open` 默认 `true`，`app.rs:2111`）、`scm.rs:261`（每个文件行 3–6 个 `row_action`）、`crates/cob-scm/src/lib.rs:417`（`is_selected` 线性 `any`）

**为什么贵**：
- 每帧为 15 条提交各建 ~9 个元素 + hitbox + 2 个 String clone + `format!` id，折起来也照建；
- `kit::row_action` = `cursor_pointer()` + `hover()`，每个子元素每帧产生 1 个 boxed `StyleRefinement`、1 个 boxed mouse listener、1 个 hitbox；一行 2–6 个 → 20 行约 100 hitbox，而每次鼠标事件 hit-test 遍历全部 hitbox；
- `is_selected` 对 `selection` 线性扫描：每帧每行一次；全选后按方向键是 `|rows| × |selection|`（2001×2001 ≈ 4M）。

**修法**：`graph_rows`/`stash_rows` 的构建搬进 `.when(graph_open, …)` 闭包；action 只在 hover 行构建（列表级一个 `on_mouse_move` 算 hovered index），右侧留固定宽度槽位；`is_selected` 改 `(section, path)` 的哈希/有序索引（索引要在 5 个选中变更点同步维护）。

**已落地（部分，2026-11-10）**：`graph_rows` 在 `git_graph_open` 为假时不再构建（消费点本来就在 `.when(graph_open)` 里），`stash_rows` 在 `git_stashes_open` 为假时跳过（折叠时只画表头）。

**已落地（2026-11-10，剩余两项）**：

1. **行内 action 只在 hover 行构建**：`git_hovered_row` 由列表 bounds（`#git-scroll` 在 prepaint 时写入一个 `Cell`）、`git_scroll` 的滚动偏移和固定行高（`LIST_ROW_HEIGHT` 26 px）算出指针下的扁平行号；`uniform_list` 的 processor 每帧只把这个行号传给对应行，其余文件行只画一个 54 px 的空槽位。没有新增任何 per-row 监听器，行高恒定的列表才能用这种方式；点击定位仍走每行的 `on_click`，键盘/右键菜单不变。
2. **`is_selected` O(1)**：`ScmViewState` 的 `BTreeSet` 保留顺序（`paths_in` 稳定），旁边加一个 `HashMap<ScmSectionKind, HashSet<String>>` 索引，由 `Selection` 类型统一维护，`contains` 无分配。所有变更点（select_only / toggle / range / snapshot retain / clear）都经过同一个类型；新增 `the_membership_index_follows_every_selection_mutation` 覆盖全选、取消、范围选择、刷新与清空。

人工验证见 `docs/PERF-VERIFY.md`。

### P1-13 列表行的展示串每帧重建（FILES / GIT / SEARCH）

**位置**：
- FILES：`files.rs:2093`（每行 3 个 `format!` id，其中 `nested_row_id`/`badge_id` 对普通行是白造）、`:2063-2068`（每行 4 次 `path.to_string()` + `name.to_string()`）、`:2102`（badge tooltip 每帧每行 `lines().map(to_string)` 切一遍）
- GIT：`scm.rs:168`（每行 7 次 `file.path.clone()` + `orig_path`/`label`/`display`，在 `Rc<GitFile>` 已共享之后仍存在）
- SEARCH：`search.rs:1310/1321`（每帧 `preview.to_string()`、`line.to_string()`、`format!("search-hit-{index}")`）；`SearchRowsCache` 只缓存了 index/offset，没缓存展示串

**为什么贵**：20–30 可见行 × 10–20 次分配/行 ≈ 每帧 200–600 次分配；长路径还要每帧被 hash 进 element id。GIT 和 SEARCH 在 2001 变更 / 2 万命中下最明显。

**修法**：把 `id`/`path`/`name`/`label`/`preview` 以 `SharedString`/`Rc<str>` 存进行模型（重建时算一次），行元素只 clone Arc；可选 id 用 `.when(...)` 包住；badge tooltip 的切分搬进 `.tooltip()` 闭包。

**已落地（2026-11-10）**：

- FILES：`FileListRow::Tree.path` 改成 `SharedString`，行元素里的 4 次 `path.to_string()` 变成 4 次 refcount bump；`nested`/`badge` 两个子 id 只在该行真的要画它们时才 `format!`（普通行从 3 次 `format!` 降到 1 次）。
- GIT：新增 `GitRowIds`（路径 + 行 id + stage/unstage/hunks/discard/ours/theirs id），随行模型建一次；`git_file_row` 的 7 次 `file.path.clone()` 变成 refcount bump，6 个 `format!` 长路径 id 变成 clone。
- SEARCH：`SearchGroup` 带 `path`/`id`（组表头的长路径 id 与点击捕获不再是每帧重建）；新增 `SearchHitText`（命中行的 id 与标签）随 `SearchRowsCache` 缓存。

**有意保留的每帧分配**（不是漏做）：

- FILES 的行 id 仍是每帧 `format!("file-{path}")`。行模型有全树的可见行（10 万级），而每帧只画 ~25 行；把 id 预算进模型等于把每帧的固定开销换成每次重建的开销，方向相反。更彻底的做法是让子元素 id 靠祖先 id 作用域（GPUI 的 `GlobalElementId` 就是祖先 id 栈）用常量 id，但那会改写元素状态键，留到"把 dock 拆成独立 `Entity`"的结构性重构一起做。
- SEARCH 的 `preview`/上下文行文本仍在 `results` 里、每帧 `to_string()` 一次。它们是"行的内容"而不是"行的小标签"：缓存一份等于把结果集内存翻倍（用户可把上限设到 20 万条），而可见行每帧只复制几 KB。

人工验证见 `docs/PERF-VERIFY.md`。

### P1-14 拖动「编辑器 ↔ 终端」分割线：每帧整窗重绘 + 终端 reflow + 全行 re-shape

（2026-11-11 用户报告补充，**尚未测量**：无 GPU 的虚拟机里打开编辑器后拖这条分割线，明显掉帧、不跟手。）

**位置**：
- `app.rs:3113-3128`：`on_drag_move::<EditorResizeDrag>` 挂在 root 上，每个鼠标移动事件写 `settings.editor_width` 并 `cx.notify()`。
- `app/editor/mod.rs:1640-1674`：`editor-resizer` 只有 `on_drag`（画一个 2px ghost）和 mouse-up 时的 `save_settings`，**没有** pane 分割线那样的 `begin_split_drag`（`shell.rs:496`）。
- 宽度变化 → 右侧终端 pane 的 canvas bounds 每帧变化 → `TerminalView::apply_bounds` 下发 `Command::Resize` → actor `apply_resize`（`actor.rs:1194`）→ `Terminal::resize` 即 alacritty `Term::resize`（整条 scrollback 重排）→ `publish_now()` 重建整帧。
- `ui/terminal.rs:128-136`：`frame_cols` 一变就 `rows_cache.clear()`，下一帧所有可见行重新 `shape_line`。

**每帧成本（一次拖动，按代码顺序）**：

1. 整窗重绘：GPUI 0.2.2 没有 damage tracking（§1.1），这是与拖动无关的地板成本；
2. 编辑器列重排 + 约 40 个可见行重新 shape：`StyledText` 的 `TextLayout` 缓存挂在**元素实例**上（`gpui elements/text.rs:374` 的命中条件），而 root 每帧重建元素树，所以每帧都是新实例、必然重新 shape（编辑器行是 `whitespace_nowrap()`，与宽度无关，但仍会重 shape）；
3. 终端：一次 scrollback reflow（`Term::resize`，历史越长越贵）+ 全部可见行 re-shape + 一次约 195 KB 的 `Frame` 重建（P2-16）。

**为什么 pane 分割线轻一些（审计时）**：`begin_split_drag` 只按住 PTY 尺寸同步（`flush_pty_sync`），网格仍然每帧 reflow；所以它也有第 1、3 条的成本，只是没有第 2 条的编辑器那一路。2026-11-17 已按下方修法候选 1 实现 `HoldResize`：拖动期间网格也冻结，松手一次性 reflow；这里保留的是审计当时的行为。

**修法候选**：

1. 拖动期间按住终端的网格 resize（把 `HoldPty` 的思路扩展到网格）：分割线仍然每帧走布局，但 `Command::Resize` 只在 ~120 ms 的节拍上发一次，松手补最后一次。绘制路径本来就容忍这种状态——`TerminalPaintCache` 的注释写明 `frame_cols` 可以与实际绘制宽度不同（settle 窗口就是这个状态）。代价：拖动期间终端内容按旧列宽绘制（右侧留白或裁切），松手即恢复。
2. 编辑器跨帧缓存 `ShapedLine`（键 = 行文本 + 高亮 + 字体）：这是编辑器的常驻成本，不只为拖动，按 PERF-03 的口径要先测。
3. 第 1 条之外的整窗重绘成本无法绕开（GPUI 无部分重绘），只能靠减少拖动帧数或缩小窗口。

**先测再改**：release + `COBDECK_FRAME_BUDGET=1`，在 VM 里做三组 A/B，读日志里的 `frame budget: render avg / frame interval avg / ui cpu avg`：

- 拖侧栏分割线（只改布局，不 resize 终端）↔ 拖编辑器分割线：差值就是第 3 条；
- 终端有 2 万行 scrollback（`seq 1 20000`）↔ 刚启动的空 shell：差值反映 reflow 的价格；
- 拖编辑器分割线 ↔ 只移动鼠标：`ui cpu avg` 与 `frame interval avg` 一起升高说明 UI 线程被第 1–3 条打满；若 `ui cpu` 不高而 `frame interval` 高，则是等 WARP/合成。

---

## 5. P2：常驻小税（有空再做）

| ID | 位置 | 问题 | 修法 |
| --- | --- | --- | --- |
| P2-01 | `ui/terminal_view.rs:1345-1349` | 选区拖动每次 mouse move 都 `cx.notify()`，不比较旧值（同一格也重绘） | `if selection.end != (row, col)` 才 notify；指针出文本区直接 return |
| P2-02 | `ui/terminal_view.rs:1742`、`:1155-1159` | `metrics()` 每帧 1 次、每个指针事件 1 次重新 shape "M"（有缓存命中，仍是 Font clone + 分配 + 哈希） | `TerminalView` 缓存 `(font_family, font_size, scale_factor) → (cell_w, line_h)`，`hit_cell`/`on_wheel` 用缓存 |
| P2-03 | `ui/terminal_view.rs:1990-2049` | 每帧每 pane 注册 3 个 window 级 mouse listener + 1 个 input handler；鼠标移动跑 3N 个闭包 | 只在拖动中注册 window 级监听，其余用元素级 `on_mouse_move`；或由外壳注册唯一监听分派 |
| P2-04 | `ui/terminal_view.rs:2715-2721` | `line_from_frame` 每字符 `cell.text()` 分配；每键还克隆一次 `SessionMeta`（`shell_input_blocker`） | 直接 push 字符；`agent_owns_screen` 读 `Arc<SessionMeta>` 或只读 agent 字段 |
| P2-05 | `crates/cob-history/src/lib.rs:88-106` | 每个键对全部历史做 `starts_with_ignore_case` 全量扫描（5000 条约数十–200 µs） | 按前缀长度 ≥2 才扫，或按 (prefix, 历史 revision) 缓存 |
| P2-06 | `apps/desktop/src/app/files.rs:2476` + `panes.rs:99-100` | `render_files` 用 `files_service()` → `active_remote()` **每帧 clone 一个 `RemoteFs`**（root + excludes），违反 `panes.rs:91-94` 自己写的规则 | 增加 `files_service_ref(&self)`，`root_display` 返回 `&str` |
| P2-07 | `apps/desktop/src/app/settings.rs:575-619` | 每个主题行无条件建 options（只有 `:711` 的 `when(menu_open)` 用），每帧还 `theme::diagnostics()` clone 两个 Vec | options 搬进 `when(menu_open)`；diagnostics 只在出错分支取 |
| P2-08 | `apps/desktop/src/app/settings.rs:1300-1315` | 快捷键页每帧 clone 整张 map + O(n²) 冲突检测 | 冲突集合在快捷键变更时算一次存 `HashSet` |
| P2-09 | `apps/desktop/src/app/context_menu.rs:162` | 每帧 clear 并重填菜单项（每项 `Rc::new` + tr/format） | `open_context_menu` 时构建一次，scm 变更时失效 |
| P2-10 | `app/shell.rs:1434-1458` | pane header 的 zoom 图标用 5 个 div / 8 个 1 px quad 画 4 个角 | 一个 `canvas` 画线（保住跨字体一致性） |
| P2-11 | `app.rs:2591`；`:2385` | `thread_cpu_time()` 每帧调用；`remember_window_size` 每帧 `IsZoomed`、`handle_window_autosave` 每帧 `GetActiveWindow` | 用 `frame_stats_enabled()` 门控；复用 titlebar 已取状态 |
| P2-12 | `app.rs:2600` → `search.rs:185` | `sync_file_search` 是 render 序言里唯一没有可见性门控的 `sync_*`，每帧 5 次分配 | 加 `show_dock && dock_tab == Search` 早退；签名改结构体比较 |
| P2-13 | `app.rs:2610-2616` | `focus_editor_pending` 每帧 `on_next_frame` 重试，拿不到焦点就逐帧空转 | 加重试上限（如 3 次） |
| P2-14 | `ui/kit/row.rs:167`；`gpui div.rs:2068-2078` | 每个可交互元素每帧 1 个 boxed hover `StyleRefinement` + 1 个 boxed listener + 1 个 hitbox；列表越密，每帧分配与每次鼠标事件成本越高 | 列表级单 hover（行容器一个 `on_mouse_move` 求 index），`kit::row` 加 `hover: false` 变体给虚拟列表 |
| P2-15 | `gpui uniform_list.rs:34-44, 262, 338` | 每帧每列表 `Box::new` processor，`measure_item` 在 layout+prepaint 各调一次（第 0 行被构建 2–3 次），每次调用一个 `Vec` | processor 与行数据一起按 revision 缓存；固定行高的列表绕开测量 |
| P2-16 | `crates/cob-term-core/src/terminal.rs:296-345`、`actor.rs:1367-1380` | 每次发布整帧重建（195 KB 分配 + 逐格转换）；内容没变的输出（`\r`、OSC、DEC 2026）也会真发布 | `FrameSink` 交还旧 `Arc<Frame>` 复用 cells；发布前比较新旧 cells + cursor/modes |
| P2-17 | `ui/terminal_view.rs:232-256` | 事件任务对每次唤醒都 notify，`frame=None` 也 notify；actor 持续输出时每 250 ms 强发一次 Meta | `frame.is_none()` 早退；Meta 只在 `meta_key` 变化时 notify |
| P2-18 | `crates/cob-git/src/lib.rs:110-125` | git 子进程 20 ms 轮询 `try_wait` + 每命令 2–3 个读管道线程 | 阻塞 `wait()` + 单看门狗超时 |
| P2-19 | `apps/desktop/src/app/ssh.rs:406-443` | 远程 agent 探针每 pane 每 2 s 一次 exec + 远端 `ps`，未按软渲染降频 | `is_software()` → 5–10 s；空闲退避到 15 s |
| P2-20 | `apps/desktop/src/runtime.rs:12-13` | tokio 只有 2 个 worker，`decode_text`/`sha1`（≤16 MiB）直接在 async worker 上跑，阻塞其他 pane 的通道读取 | 编解码/etag 用 `spawn_blocking`；worker 数按 `available_parallelism` |
| P2-21 | `apps/desktop/src/clipboard.rs:134-142` | 剪贴板被占用时 UI 线程 `sleep` 4×15 ms | 整段 `put_files` 搬到一次性线程 |
| P2-22 | `gpu.rs:47` + `main.rs:101-119` | 软渲染判定依赖 GPUI 的 info 日志行，`RUST_LOG` 过滤会静默失效 | 加 `COBDECK_FORCE_SOFTWARE` 覆盖 + 启动时把该 target 提到 info |
| P2-23 | `crates/cob-agent/src/process.rs:101-109` | 每个 poll 都 clone 整棵子树并重发 Feed | 子树指纹不变时跳过 clone/classify |

**已落地的 P2（2026-11-10）**：

- **P2-16（部分）**：`FrameSink` 保留上一帧作为基线，`Frame::shows_same_picture` 比较 `cols/rows/cells/cursor/display_offset/history_size/modes/hyperlinks`，**忽略 `generation`**（它是缓存键，不是画面）。内容未变的输出（OSC 应答、`\r` 重绘同样内容、DEC 2026 冲刷）不再发布，也不再唤醒 UI。**未做 cells 分配复用**：UI 正常每帧取走快照，`Arc` 不唯一；复用需要一条把旧帧交还给 actor 的通道，当前收益在"不重绘"而不在"少分配"。`publish_now` 仍构建一帧再比较：一次视口级比较的代价远低于它避免的一次整窗重绘。
- **P2-17**：wake 循环在 `frames.take()` 为空时 `continue`，不再 notify；事件循环只有 `Exited` / `Error` / `Meta`（且 `meta_key` 变化时）/ `Search` / `Bell` 才 notify，`Clipboard` 与重复 `Meta` 不再触发整窗重绘。
- **P2-22（`aff1631`）**：`COBDECK_FORCE_SOFTWARE` 覆盖 + 适配器日志行不被 `RUST_LOG` 过滤，`is_software()` 优先读环境变量。
- **P2-06**：新增 `FilesServiceRef<'a>`（`Local(&LocalFs)` / `Remote(&RemoteFs)`）与 `CobDeckApp::files_service_ref()`；`render_files` 改用它，`root_display()` 返回 `Cow<str>`。远程窗口不再每帧 clone 一个 `RemoteFs`（root + excludes）。
- **P2-11**：`thread_cpu_time()` 只在 `frame_stats_enabled()` 时调用；`remember_window_size` 先看 700 ms 节流再问平台（`IsZoomed` / 窗口矩形），不再每帧一次。`handle_window_autosave` 的 `is_window_active` 仍每帧读一次（它是自动保存和失焦刷新的语义输入，节流会延迟保存）。
- **P2-12**：`sync_file_search` 在 dock 不在 SEARCH 时直接返回（render 序言里的唯一常驻分配点消失）；签名从每帧 `format!` 改成 `FileSearchSignature` 结构体按借用字段比较，只有真正换查询/选项时才克隆字符串。
- **P2-13**：`focus_editor_pending` 增加重试计数，3 帧拿不到焦点就放弃并清零，不再每帧 `on_next_frame` 空转。
- **P2-19**：远程 agent 探针基础间隔按 `is_software()` 取 5 s（硬件仍是 2 s）；连续 30 次「无 agent」后降到 15 s，任何 agent 出现即恢复。
- **P2-04（2026-11-11 复核确认，顺带解决）**：`line_from_frame` 改用 `cell.push_text_into`（`faff2e2` 的逐格分配改造），不再每字符分配；`SessionHandle::meta()` 改为返回 `Arc<SessionMeta>`（`a6417a4`，PERF-VERIFY 的「常驻小税」一节已记这条），每键只克隆指针而非快照。仅剩的逐字符 `cell.text()` 在 `selected_text`（复制/选区路径，不是每次按键）。
- **P2-01 / P2-02（2026-11-11，`517dfae` 之后）**：选区拖动只在命中格变化时 `cx.notify()`（软渲染下每次 notify 都是整窗重绘）；`TerminalView` 按 `(font family, font size)` 缓存 cell 尺寸，`metrics()` 不再每帧与每次指针事件各 shape 一次探针字形。
- **P2-20（2026-11-11）**：`RemoteFs::read_file` 的 decode、二进制嗅探、EOL 与 etag 哈希移入 `tokio::task::spawn_blocking`；SSH runtime 的 worker 数按 `available_parallelism` 取 2–8（原为固定 2），一个大文件不再阻塞所有 pane 的通道。
- **P2-21（2026-11-11）**：FILES 复制/剪切的 `CF_HDROP` 写入移到一次性线程；剪贴板被占用时的重试最多 sleep 60 ms，原本整段跑在 UI 线程上。
- **P2-03（2026-11-11）**：`TerminalView` 不再每帧每 pane 在 prepaint 里注册 3 个 window 级鼠标监听（GPUI 0.2.2 把所有类型的监听放在**同一个** `next_frame.mouse_listeners` 向量里，每个鼠标事件都会逐个 `downcast` 试一遍，所以 drag 与否、事件类型是否匹配都不影响它们被调用）。悬停态改由 `render` 从 `window.mouse_position()` + `is_window_hovered()` 推导，`on_mouse_move` 只在推导值翻转时请求下一帧；拖拽用的 move/up 两个监听改为只在 `scrollbar_grab` 存在时注册，pane 内的拖动由已有的元素级 `on_mouse_move` 处理、窗口监听按 `pointer_inside` 只处理移出 pane 的移动（分区保证一次移动不会下发两个滚动命令）。`MouseExit` 监听整条删除：移出 pane/窗口后的加宽由推导本身保证，不再需要清理事件。

---

## 6. 与既有评审的关系（哪些是补漏）

`docs/CODE-REVIEW-2026-11-01.md` 已修的部分本轮**未重复报告**。关系如下：

- **§9.6 第三轮**修的是"数据准备"（行模型、解析缓存），本轮发现**元素构造与文本 shape 没有虚拟化/缓存**（P0-01、P1-01、P1-13）。
- **§9.21 / PERF-01** 只把**激活路径**改异步，**动作路径**仍同步（P1-02）。
- **§9.6 / ENC-07** 的缓存都以"数据未变"为前提；本轮几处是**每次都要付的校验/比较**（P0-02 的 `fits()`、`dirty()`、`cursor_line_column()`、P1-11 的选中 revision）。
- **§9.7 把 `render_diff_row`/`render_editor` 元素树重建标记为"接受"**：当时基线只测元素构造、fixture 没有大 Markdown/大缓冲区，对这两个场景不成立，建议重新评估（P0-01、P0-02）。
- **§9.7 `PERF-03`**（终端逐帧 shape 缓存"决定不做"）：当时测的是 shape，没测**每帧分配**。§4 P1-01 的微基准显示分配占大头，建议先做"复用缓冲区 + 删重复底色"两步（低风险），缓存留待实测。
- **`panes.rs:91-94` 自己写明"渲染路径必须用 `active_remote_ref()`"**，但 `render_files` 仍走 `files_service()`（P2-06）——属于规则写了但没扫到。

---

## 7. 优先级总表

| ID | 位置 | 症状 | 无 GPU 收益 | 改动风险 |
| --- | --- | --- | --- | --- |
| P0-01 | `markdown.rs` / `editor/mod.rs` | 大文档预览每帧重建 10⁴ 元素 + 重解析 | 极高 | 中（要设计虚拟化） |
| P0-02 | `editor_model.rs` / `editor/mod.rs` | 每帧 O(缓冲区) 扫描 | 高 | 低–中（dirty 标志要全链路） |
| P0-03 | `image_model.rs` | 动图 → 整窗永续重绘 | 高（该场景） | 极低 |
| P0-04 | `app.rs` `glass_active` | 整窗 acrylic | 高（100% 帧） | 极低 |
| P0-05 | `app.rs` / `kit/overlay` | 模态 2× 像素 | 中–高 | 低（观感） |
| P1-01 | `ui/terminal.rs` / `terminal_view.rs` | 3× 满窗格填充 + 每帧数千分配 | 高（终端常驻） | 低 |
| P1-02 | `app/scm.rs` | 每次 git 动作冻结 ~450 ms | 高 | 中 |
| P1-03 | `editor/mod.rs` / `fs_service.rs` | 自动保存同步 fsync | 中–高 | 中（关窗 flush） |
| P1-04 | `app/files.rs` | watcher 风暴 → UI 卡顿 | 中–高 | 中 |
| P1-05 | `app/panes.rs` | 隐藏 pane 满速造帧 | 中 | 低 |
| P1-06 | `app/search.rs` | 连键多线程全树遍历 | 中 | 低 |
| P1-07 | `cob-session/actor.rs` | 每块输出 clone Meta + 抢锁 | 中 | 低 |
| P1-08 | `app/shell.rs` / `app.rs` | 每帧 150–250 次字符串分配 | 中 | 低（面广） |
| P1-09 | `ui/material.rs` | 阴影高斯逐像素 | 中 | 低 |
| P1-10 | `cob-session/actor.rs` | 125 Hz tick/pane | 中 | 低 |
| P1-11 | `app/files.rs` / `cob-explorer` | 一次选中 = 全量行模型重建 | 中–高（大仓库） | 中 |
| P1-12 | `app/scm.rs` | 折叠仍建提交行 + 行内 hitbox 密度 | 中 | 低 |
| P1-13 | `files.rs` / `scm.rs` / `search.rs` | 行展示串每帧重建 | 中 | 低 |

---

## 8. 建议的施工顺序

**第一批（一天内，低风险高确定性）**
1. P0-04 一行门控（软渲染关毛玻璃）
2. P0-03 动图按帧延时请求
3. P1-01 的第 1、2 步（删 root 底色 + 跳过默认背景 run + 复用缓冲区）
4. P1-07 `sync_meta` 门控
5. P2-22 软渲染可强制 + 判定加固（为后续所有验证铺路）

**第二批（一周内，交互级冻结）**
6. P1-02 git 动作异步
7. P1-03 本地保存移出 UI 线程（含关窗同步 flush）
8. P1-05 隐藏 pane 降频（`SetFrameInterval` 或 `SetVisible`）
9. P1-11 FILES 选中摘出模型 + `git_badge` 哈希索引
10. P1-04 watcher 线程内收敛
11. P1-06 搜索去抖 + 取消

**第三批（需要设计，数量级收益）**
12. P0-02 的 dirty/行号/`fits()` 三处 O(n)
13. P0-01 Markdown 预览预解析 + 虚拟化
14. 结构性（**前提不成立，暂缓**）：拆成独立 `Entity` 并不能启用 `AnyViewState` 复用。GPUI 0.2.2 的复用条件含 `&& !window.refreshing`（`view.rs:213`），而 `AnyView::prepaint` 用 `mem::replace(&mut window.refreshing, true)` 把子树的 render + layout + prepaint 整个包住（`view.rs:225-235`）；只有窗口根视图在 `refreshing == false` 下绘制。要让复用生效必须改/升级 GPUI。与 [`VSCODE-PARITY-TODO.md`](VSCODE-PARITY-TODO.md) §P6 在 2026-10-31 的评估一致。先做 P0-01 第二步（按块虚拟化）与 P1-01 第三步（按 generation 缓存 segment）。
15. P1-08 / P1-09 / P1-10 / P1-12 / P1-13 等常驻税，按测量结果排

**批次状态（2026-11-11）**：第 1–3 批已全部完成（P0-01 第二步、P0-02、P0-05、P1-01 第三/四步、P1-09、P2-16/17、P2-22），后续又完成 P1-02/03/04/05/06/07/10/11/12/13、P1-08 与 P2-01/02/06/11/12/13/19/20/21。第 14 项（Entity 复用）结论不变、不做；剩余 10 条 P2 + P2-16 的 cells 复用见 §11。

---

## 9. 待人工验证

人工验证项已经独立成一份可勾选、可记录结果的清单：[`docs/PERF-VERIFY.md`](PERF-VERIFY.md)。每条带审计 ID、关联提交和复现步骤；新增或完成一项只改那份文件，避免两处漂移。

---

## 10. 附：证据清单

- GPUI 全窗清屏 + Present：`gpui src/platform/windows/directx_renderer.rs:189-207`
- 祖先视图标脏：`gpui src/window.rs:1304-1317`；子视图复用条件：`gpui src/view.rs:208-223`
- sprite atlas 无淘汰：`gpui src/platform/windows/directx_atlas.rs:71-93`
- `uniform_list` 每帧装箱与重复测量：`gpui src/elements/uniform_list.rs:34-44, 262, 338`
- 微基准：`target/tmp/alloc_probe.rs`（临时文件，未入库；`rustc -O` 直接编译；0.776 ms → 0.178 ms/帧）
- 行号为 2026-11-10 工作区状态

---

## 11. 剩余待办（2026-11-11）

42 条审计项当前 **31 完成 / 1 部分 / 9 未动 / 1 接受**（2026-11-11 复核 + 第三批：P2-04 已解决，P1-08 完成，P2-01/02/03/20/21 落地，P2-15 标记接受，新增 P1-14 待测量）。本节是唯一的活动清单；各节「已落地」保留细节与证据，避免两处清单漂移。

### 11.1 剩下的 P1

**P1-14 新增（2026-11-11，用户报告，未测量）**：拖动「编辑器 ↔ 终端」分割线掉帧，见 §4 P1-14（含三组 A/B 测量协议）。因为它不是静态审计发现的，先按协议测出量级再定改法。

**P1-08 已完成**（三小项全部落地，2026-11-11）：

- ✅ `tr()` / `tr_status()` / `tr_command()` 返回 `&'static str`（全仓 425 处调用）；共享 label helper 接收 `impl Into<SharedString>`。
- ✅ 常驻 chrome 的 `format!` 元素 id 进缓存：`CobDeckApp::element_id(kind, model_id)` 首次拼串、之后克隆 `SharedString`；侧栏工作区行、会话行（不再每帧拼 `workspace:pane`）、tab / 关闭按钮、分屏手柄、窗格头与四个按钮共 15 处不再每帧分配。
- ✅ 状态栏改为**不做**：改造后剩下的分配只有 `cols×rows`、SSH 标签、编码串三处 `format!`（约 3 次/帧，<2 µs），低于测量噪声；元素 id 还剩约 25 处（设置页、SCM/SEARCH 等仅在面板打开或可见行上），同样按「有测量再说」留待。


### 11.2 部分完成

**P2-16（cells 分配复用）**：同画面不重复发布已完成（见 §5 已落地）。剩下把旧 `Arc<Frame>` 交还 actor 复用 cells；收益低于“不重绘”，需要一条 UI→actor 的回传通道。优先级最低，列在这里防遗忘。

### 11.3 未动的 8 条 P2

**P2-03 已完成**（2026-11-11，见 §5 已落地列表）；**P2-15 标记为接受**（见 §11.5）。剩下 8 条都只在某个界面打开或某个动作进行中付费，按「有测量再动」处理：

| ID | 位置 | 问题 | 建议 |
| --- | --- | --- | --- |
| P2-05 | `cob-history` | 每键全量前缀扫描 | 前缀 ≥2 或按 `(prefix, revision)` 缓存 |
| P2-07 | `app/settings.rs` | 主题行无条件建 options；每帧 clone diagnostics | options 进 `when(menu_open)` |
| P2-08 | `app/settings.rs` | 快捷键页每帧 clone map + O(n²) 冲突检测 | 变更时算一次存 `HashSet` |
| P2-09 | `app/context_menu.rs` | 每帧重建菜单项 | 打开时建一次，scm 变更时失效 |
| P2-10 | `app/shell.rs` | zoom 图标 5 div / 8 quad | 一个 `canvas` |
| P2-14 | `ui/kit/row.rs` / `gpui` | 每行 boxed hover + listener + hitbox | 列表级单 hover |
| P2-18 | `cob-git` | 20 ms 轮询 + 读管道线程 | 阻塞 `wait()` + 看门狗 |
| P2-23 | `cob-agent/process.rs` | 每 poll clone 整棵子树 | 指纹不变跳过 clone/classify |

### 11.4 P0-03 的后续（图片查看器，原条目里标过「未做」）

P0-03 的主体（按帧延时请求、非活动标签不排程）已完成，但下面三项当时留在 §3 条目内、没进本清单，这里补登：

- atlas tile 淘汰与 mipmap：`(image_id, frame_index)` 每帧建 tile，D3D11 atlas 无淘汰（内存随循环增长，缩小显示按全分辨率采样）。
- 软渲染档位降到 ≤4 fps 或只画首帧。
- 窗口失焦时暂停动画，恢复后补一帧（现在只按标签是否活动判断）。

### 11.4b 第四批（2026-11-12）：整窗过量绘制

一台真正无 GPU 的 Hyper-V 机器上重新测量时发现，本审计漏掉了**"整窗重复底色"**这一类：场景里有两层
（内容井、终端 pane）在把像素刷成它已经是的那种颜色，加上 root 自己那一整窗，合计 2.1 个整窗的纯过量混合。
WARP 的成本几乎全部在这里（每个整窗不透明层 ≈23 ms，见 [`PERF-NO-GPU-2026-11-12.md`](PERF-NO-GPU-2026-11-12.md)）：
2400×1300 下 `frame interval` 67.9 ms → 38–42 ms，洪水期 CPU 386% → 289%。三处改动都是"像素完全一致"的等价变换：
内容井同色不再重填、终端 pane 同色不再重填（`TerminalStyle::behind` + `pane_fill_needed`）、root 不再铺整窗底色。

同一轮的两个反例（**没有**收益，别再试）：把 1px 边框 quad 换成 1px 填充（GPUI 每个带边框元素压 4 个同 bounds 的
alpha=0 quad，但着色器不写这些像素，跳过它们不可测），以及 `metrics.radius_* = 0`（路径光栅化的 MSAA
clear/resolve 只与"有没有 path"有关，与圆角面积无关）。结论：**只按"不透明覆盖面积"排序，不按图元数量**。

上游建议（需 vendor gpui 才能做，本轮未做）：`directx_renderer.rs` 的 `ClearRenderTargetView(&[0.0; 4])`
可以接收"首个铺满窗口的不透明 quad"的颜色，从而省掉最后一整层（≈23 ms/帧）。

### 11.4c 第五批（2026-11-12 晚）：分割线拖动只做归因

用户报告的"编辑器与 pane 之间的分割线一拖就卡"，这一批只做归因，**不改渲染路径**：

- 一次拖动（30 步移动）在 2400×1300 上是 **3.4–4.4 s CPU / 1.1 s 墙 / 34–45 帧**（~300% CPU，2C/4T 全满）；
  同样操作在 1600×900 上是 **0.5–0.9 s CPU**。差 4–5 倍，且不与像素数（÷2.17）成比例 —— 这台机器上 WARP 超线性。
- 成本是**每个指针移动一次整窗重绘**，与应用做了什么无关：
  把 `on_drag_move` 改成空实现（不改宽度、不 notify）成本相同（3.45 s / 24 帧 vs 3.45 s / 30 帧）；
  拖到夹紧位置（状态不变）只省帧数（35 → 13），不省单帧成本（78 → 166 ms）；
  强制重绘循环下"整场景 75 ms/帧"vs"只画一个满窗色块 72 ms/帧"，场景内容几乎不要钱。
- 于是 P1-14 的「拖动期按住网格 resize」**实测无收益，已回退**（8 轮 A/B：12.885 vs 12.836 s CPU/轮）；
  由上面两条同时可以否掉"拖动期只画幽灵线"的方案：帧数变少、单帧不变，总成本不降，交互还退化。
- 留下的唯一代码改动是诊断开关 `COBDECK_FRAME_TRACE=1`（`cob_brand::FRAME_TRACE_ENV`）：每帧一行
  `frame trace: interval … ui-cpu … build …`。"每 300 帧的平均值"分不清"一帧很贵"与"一次输入触发多帧"，
  本轮正是靠它把 12.7 s/轮的假象（含截屏与悬停开销）修正为 3.5 s/次拖动。
- 给这台机器的结论：拖动已到"整窗重绘 33 ms 墙"的地板，不可能超过 ~30 fps；能动的只有像素数
  （150% → 100% 缩放实测 CPU ÷4–5）或一张真显卡。详见 [`PERF-NO-GPU-2026-11-12.md`](PERF-NO-GPU-2026-11-12.md) §4。
- 第二轮（同日）把"减少帧数"当成下一个杠杆，实现了三种形态并各自量化，**全部无效、已回退**：
  自己收 `on_mouse_move` 按帧率节流、拖动期保持终端网格、拖动期只画 1 px 标记线（松手才落位）。
  帧数 34–45 → 20，CPU（3.3–4.2 s）与墙钟（1.0–1.2 s）一动不动，因为帧越少单帧越贵（75 ms → 90–240 ms），
  总量守恒。结论写死：**拖动期的成本是 present 吞吐，不是 repaint 次数**；应用层再压帧数只是把同样多的
  present 摊到更少的帧上，还会让内容不再实时跟手。真正的杠杆只有像素数（缩放/窗口）或 GPU。

### 11.5 验证

- [`PERF-VERIFY.md`](PERF-VERIFY.md) 当前 **171 条待勾选、0 条已记录**；其中「见『已验证』表补记」引用的表格仍为空，人工验证做完时一并在那里补记。
- 自动基线：`scripts/smoke.ps1 -Phases preview,bigfile`（fixture 由 `scripts/perf-fixture.ps1` 生成）需要一次真实桌面会话留档；其余 phase 见脚本头部。
- 已接受的限制（不再跟踪）：元素树复用（GPUI `refreshing` 门控）、动图帧数上限、最小化检测（Win32 枚举）、**P2-15**（`uniform_list` 每帧 `Box` processor 与第 0 行重复测量——在 GPUI 0.2.2 内部，除非 vendor 或升级上游否则改不到；App 侧能做的只有少建列表实例，收益与该条不成比例）。

### 11.6 建议施工顺序

0. ~~P1-14 先测（§4 的三组 A/B）~~ 已测完结案（§11.4c）：拖动期按住网格 resize 无可测收益，不做；拖动成本由整窗重绘本身决定。
1. P2-14（列表级 hover，列表密集场景收益最大；P2-15 已归入 §11.5 的接受项）。
2. P2-05 / P2-23（历史前缀扫描、进程子树轮询；都有真实使用路径但要先测出量级）。
3. P2-07 / P2-08 / P2-09 / P2-10 / P2-18（只在面板打开或后台任务里付费）。
4. P2-16 的 cells 复用最后做。
5. P0-03 的三项后续按图片查看器的产品需要排期，不属于本轮验收范围。
