# 性能改动人工验证清单

自动化测试覆盖不到"真实窗口里看起来对不对"。这份文件是性能改动的人工验证**记录**：每做一笔与观感、交互时序相关的优化，就在这里追加一条，验证后在「已验证」表里补一行。

- 关联报告：[`docs/PERF-AUDIT-2026-11-10.md`](PERF-AUDIT-2026-11-10.md)（每条都带审计 ID）
- 原则：软渲染相关项一律用 `COBDECK_FORCE_SOFTWARE=1` 复现，不必找一台没有显卡的电脑
- 判定：观感类改动以"与改动前逐屏对比一致"为准；时序类改动以"与浏览器/上一版本节奏一致 + CPU 回落"为准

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
```

日志位置：`%LOCALAPPDATA%\cobdeck\cobdeck.log`。关注两类行：

- `frame budget: render avg … P95 … ; frame interval avg … ; ui cpu avg … P95 …`
  空闲时不应每 300 帧刷一次（说明有东西在持续重绘）；`ui cpu` 才是含 layout/paint 的真实成本。
- `terminal paint: avg … max …`（需要 `COBDECK_FRAME_BUDGET=1`）

---

## 待验证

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

### 搜索去抖（P1-06）

关联提交：`sync_file_search` 加 180 ms 去抖（见"已验证"表补记）

- [ ] 10 万文件的仓库里在 SEARCH 面板连打 `hello`：任务管理器里只应看到一次遍历（停顿后），不会出现多个搜索进程/线程同时跑。
- [ ] 打完立即清空输入：结果清空、忙碌状态复位，不会有过期结果回填。
- [ ] 结果出来前继续改查询：最终只显示最后一次查询的结果（generation 丢弃过期结果）。
- [ ] 单字符查询也应有结果（去抖不应吞掉最后一次输入）。
- [ ] 命令面板的文件搜索行为不变（它还没接去抖）。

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

---

## 已验证

| 日期 | 审计 ID | 提交 | 结论 | 验证人 |
| --- | --- | --- | --- | --- |
| | | | | |
