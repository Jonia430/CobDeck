# CobDeck 主界面调整方案：左侧上下两分区 + 删掉底栏

![整窗示意](fig1-main.png)

> 示意图由 [`mock.py`](mock.py) 生成（SVG → PNG），尺寸与配色取自应用真实的 metrics
> （标题栏 30 / 顶栏 34 / 侧栏 248 / dock 288 / rail 46 / 行高 26）和默认 `cobdeck`
> 主题，**不是应用截图**。文档只谈设计，不含代码改动。

四条需求对应的结论：

| 需求 | 设计回应 |
|---|---|
| ① 左侧拆成「工作区 / 会话」上下两区，中间可拖动 | 34px 工作区头 + 工作区列表 / 8px 分割条 / 28px 会话头 + 会话列表，比例写进 `settings.json` |
| ② 点工作区只显示该工作区的会话；工作区行显示状态，有人要处理时能看见 | 会话区严格按 `workspaces.active_id()` 过滤；工作区行 = 状态点 + 待处理数字胶囊；工作区头再加一个跨工作区的 `● N` 汇总 |
| ③ 底部只剩两个按钮，其余面积还给内容 | 26px 状态栏整条删除；内容区高度 +26px（1600×900 下 810 → 836px，约多 1 行终端） |
| ④ 设置 / SSH 放哪里 | **设置进右侧图标栏底部**（唯一常驻的竖向 chrome）；**SSH 后来从图标栏删除**（2026-11-18，§8.4），入口改为工作区 `+` 菜单 / 空白处右键（见 [../ssh-entry/](../ssh-entry/README.md)）；host 由标题栏品牌文本 + OS 窗口标题承担 |

---

## 1. 判断标准

1. **多工作区并行时，不切换窗口就知道谁在等我。** 这是产品的主线（agent 监控），
   也是这次调整唯一不能用「好看」替代的目标。
2. **一个列表只做一件事。** 工作区列表负责「有哪些工作区、各自什么状态」；会话列表
   负责「当前工作区里有哪些会话」。现在两者挤在同一个树里，工作区一多就互相拖累。
3. **删掉的每一像素都要有去处。** 底栏不是「不要了」：8 类信息里要留的重新安家，
   不要的明确删除（§7.2）。
4. **不新增颜色、不新增图标语言。** 全部走现有 `Tone`（Accent/Info/Warn/Danger/Muted/
   Faint）、`kit` 的行与按钮、现有字形（`⚙` `⇄` `×` `+`）。

非目标：不动 pane 分屏、不动右侧 dock、不动编辑器、不动主题格式、不动 SSH 连接逻辑。

---

## 2. 现状

```
标题栏 30
├ 侧栏 248（头部 34 + 工作区树，每个工作区展开后各自带一列会话）
├ 1px 缝（8px 热区）
├ 内容列：标签栏 34 + pane well
├ 编辑器 580
├ dock 288 + rail 46
└ 状态栏 26（上边线画在 26px 里面）
```

现状的五个问题（对应四条需求）：

1. **会话被拆散在工作区下面。** 5 个工作区 = 5 段会话列表，每段各自折叠、各自滚动；
   要比较「哪个 agent 在等我」得逐段扫。
2. **工作区行没有状态。** 它只有折叠箭头、名字、会话数、`×`。折叠起来的工作区，
   里面 agent 卡在审批框上，外面完全看不出来。
3. **工作区的状态被「会话行」垄断。** 状态只在 `kit::row` 的 6px 圆点上出现，而那个圆点
   在会话行里；工作区级别没有任何聚合。
4. **底栏 26px 装了 8 类信息**：`⚙ 设置`、`⇄ SSH`（远程窗口显示 `user@host`）、
   `37×31`、`UTF-8 · LF`、`软件渲染`、`fps`、`PREFIX` 提示、`v0.1.0 · gpui`。
   其中只有前两个是动作，其余是诊断信息。
5. **窗口身份没有落到窗口上。** 一个窗口要么本地、要么绑定一台 SSH 主机，但窗口标题
   不设置 OS title，host 只能从底栏那个按钮读。

一个关键事实：`docs/USAGE.md` 第 24 行写着「工作区展开后直接列出会话，不再单独占用
**SESSIONS** 区域」。这份方案是**有意反转**那一条：当时代价是工作区行没有状态可见性，
而这次的需求 2 正是要补上它。反转的收益写在 §4，代价写在 §4.4（只有本窗口打开过的
工作区才有实时状态）。

---

## 3. 新布局

```
┌───────────────────┬─────────────────────────────────────────────────────────────────┐
│ ▣ CobDeck              ←  →                          ─  □  ×                       │ 30 标题栏
├───────────────────┬─────────────────────────────────────────────────────────────────┤
│ 工作区        ●4 +│ 1 ×  +                                                          │ 34 标签栏
│───────────────────│─────────────────────────────────────────────────────────────────│
│ ● cob-deck     ②  │                                                                 │
│ ● cob-site     ①  │                                                                 │
│ ● infra-notes   3 │        终端 / 编辑器 / dock 面板（内容区）                      │
│ ● sandbox      ①  │                                                                 │
│ ● legacy-web    2 │                                                                 │
│ ────── 拖动 ──────│                                                                 │
│ 会话 · cob-deck   │                             右侧 rail 底部：                    │
│ ▍●1 侧栏拆分…     │                              ⚙ 设置                             │
│  ●2 SSH 重连…     │                                                                 │
│  ●2 补 ui/kit…    │                                                                 │
│ ▍●3 评审 PR…      │                                                                 │
│  ●3 重命名…       │                                                                 │
└───────────────────┴─────────────────────────────────────────────────────────────────┘
       ↑ 248px       ↑ 1px 缝 + 8px 热区
   没有底栏：内容区直接画到窗口底边
```

右侧 rail 的底部现在是 `⚙ 设置`（`⇄ SSH` 已删除，见 §8.4），图里右侧只画到分栏；远程窗口会在品牌名后多一段 `· host`。

尺寸表（全部是逻辑像素，和现有常量对齐）：

| 区域 | 高度 | 备注 |
|---|---|---|
| 标题栏 | 30（`TITLEBAR_HEIGHT`） | 不变；远程窗口在品牌后多一段 host 文本 |
| 工作区头 | 34（`TOP_BAR_HEIGHT`） | 与标签栏同高，下边线和标签栏对齐 |
| 工作区行 | 26（`kit::ROW_HEIGHT`） | 不再缩进、不再有折叠箭头 |
| 分割条 | 8 热区 / 1px 视觉缝 | 见 §6 |
| 会话头 | 28 | 不是 `kit::row`，是一行小标题 |
| 会话行 | 26（`kit::ROW_HEIGHT`） | 和 FILES/GIT/SEARCH 的行同高 |
| 底栏 | **0** | 原 26（含上边线） |

侧栏宽度仍是 `settings.sidebar_width`（200–360，默认 248），分割条只改**上下**比例。
工作区列表新占的 160px 默认高度，加上头部正好放 5 个工作区；会话区吃掉剩下的全部高度
（窗口越高，会话区越大）。

![侧栏细节](fig2-sidebar.png)

---

## 4. 上区：工作区

### 4.1 头部（34px）

```
[ 工作区          ●4  + ]
```

- 左侧 `工作区`：11px / 600 / `theme.faint`，`letter-spacing 0.08em`，和现在的写法一致。
- 右侧汇总 `●4`：**跨所有工作区的待处理会话数**。琥珀点 + 11px 数字，`WARN`。
  没待处理时整块不出现。
  - 为什么需要它：工作区列表一旦超过 6 行就要滚动，而滚动位置会把「正在等我的那个
    工作区」推出视野。头部汇总是唯一不受滚动影响的位置。
  - **已定：只切工作区。** 点它 = 切到下一个「有待处理会话」的工作区（循环），不进入
  具体会话——一个工作区可能有多个待处理，跳哪个都武断；到了工作区，会话区的琥珀/红
  竖条会直接指出是哪几个。
- 最右 `+`：沿用 `open_workspace_modal`。

### 4.2 行（26px）

```
[●] [ cob-deck                    ] [ ② ]
 6px  13px / text（选中）或 text_secondary   数字胶囊或暗色总数
```

| 元素 | 规格 |
|---|---|
| 状态点 | 6px 圆，颜色见 §4.3；x=20（行内左边距 12） |
| 名字 | 13px，`truncate`；选中行 `theme.text`，其余 `theme.text_secondary`；左移 12px（省掉原折叠箭头的 16px 缩进） |
| 待处理胶囊 | 高 16，圆角 8，宽 17（两位数时 20）；底色 = 最严重待处理的 tone，字色 = `theme.bg`，10.5px / 600 |
| 总数 | 11px，`theme.dim`，右对齐；无胶囊时显示 |
| 悬停 | 行浮起 `theme.hover`；右侧出现 `×`（移除工作区，`ActionTone::Danger`，和今天一致） |
| 右键 | 保持 `显示终端 / 不显示终端`（`ContextMenuTarget::Workspace`） |
| 折叠箭头 | **删除**。`collapsed_workspaces`、`toggle_workspace_fold` 及其单测一起删 |

胶囊用「形状 + 颜色」双重编码，而不是只换颜色：灰度主题、色弱、低亮度屏幕下，
「有数字」本身就能被看见。

### 4.3 状态聚合规则

单个会话（沿用 `status_tone`，不新增映射）：

| `SessionStatus` | Tone | 行内 | 计入「待处理」 |
|---|---|---|---|
| `Starting` | Muted | 点 | 否 |
| `Working` | Accent | 点 | 否 |
| `Thinking` | Info | 点 | 否 |
| `Waiting` | Warn | 点 + 2px 左竖条 | **是** |
| `Blocked` | Danger | 点 + 2px 左竖条 | **是** |
| `Error` | Danger | 点 + 2px 左竖条 | **是** |
| `Idle` | Muted（更暗，`QUIET`） | 点 | 否 |
| `Exited` | Faint / Disabled | 点 | 否 |

工作区汇总：

```
attention = sessions.filter(status in {Waiting, Blocked, Error}).len()
tone      = attention > 0 ? worst(attention 里的状态)      // Danger > Warn
          : any(Working)  ? Accent
          : any(Thinking) ? Info
          : Muted
```

| 工作区情况 | 圆点 | 右侧 |
|---|---|---|
| 有 `Blocked`/`Error` | `DANGER` | 胶囊，红底深字，数字 = 待处理数 |
| 只有 `Waiting` | `WARN` | 胶囊，琥珀底深字 |
| 有 agent 在跑 | `ACCENT` | 总数，暗色（不打扰） |
| 没在跑 / 没会话 | `MUTED` | 总数，暗色 |
| 当前工作区 | 上述 + 行底色 `kit::RowProps::selected` | — |

「当前工作区」只靠行底色区分（沿用现有 kit 选中态），不额外加左侧色条——**绿点已经
表示「在跑」，不能再借给「选中」**，否则同一个位置有两种含义。

### 4.4 数据来源与局限

- 会话状态来自 `SessionHandle::meta()`，只有**还在本窗口里活着**的 pane 才有。
  切走的工作区在 `spaces` 里仍持有 `SessionHandle`（会话不重启），状态继续更新 ✔。
- 只在 `layouts.json` 里的工作区（重启后没打开过）没有实时状态，聚合只能是 `Idle`。
  这和今天一致，但以前用户看不出来（因为会话行也是灰的），现在工作区行会显示灰点。
  **需要在 tooltip 里说明**：`cob-site · 3 个会话 · 状态未知（尚未在本窗口打开）`。
- 聚合每个 frame 跑一次（和现在一样），但会话行只构建**一个**工作区，总量比现在更低
  （现在每个工作区的会话行都会构建）。

### 4.5 交互

- 点击行：`switch_workspace`（不变）。
- **徽标不是独立按钮（已定）。** 点徽标与点行同义，只切工作区：一个工作区可能同时有
  2 个待处理会话，自动挑一个跳进去是武断的；而且「有时跳会话、有时不跳」比「永远只切
  工作区」更难预期。
- 徽标 tooltip 说明构成：`2 个会话需要处理：1 等待输入、1 被阻塞`。
- 中键：不需要。
- 切换后把工作区列表滚到选中行（`scroll_to`），避免切到视野外的行。

---

## 5. 下区：会话

### 5.1 过滤与排序

- 严格 `workspaces.active_id()`：切工作区时整块换掉，不会出现别的 workspace 的行。
- 排序：**tab 顺序 → 分屏树 DFS（左到右、上到下）**，和屏幕上看到的位置一致；
  不按状态重排（列表跳动比多看两眼更烦）。
- 会话单位 = pane（和今天一致）；分屏时同一 tab 会有多行，用 tab 序号区分。
- **（已定）不按 tab 分组**：分组会多一层缩进和标题，200px 宽时更挤；tab 序号
  已经够定位。

### 5.2 行（26px）

```
▍ ● 1  侧栏拆分 + 状态聚合            Claude
↑   ↑  ↑  ↑                            ↑
|   |  |  Agent 发布的会话主题          Agent 品牌色标签（cob-agent 目录里的颜色）
|   |  tab 序号（10px，dim，mono）
|   6px 状态点
2px 竖条：仅待处理行（Warn/Danger）
```

- 主题提取沿用 `sidebar_agent_label`：优先 Agent 自己写进终端标题的主题，回退 Agent 名；
  主题等于 Agent 名时不再重复品牌标签（现在的逻辑，不改）。
- 品牌标签 10px，颜色来自 `cob-agent` 目录（`#d97757` Claude / `#9ae6b4` Codex /
  `#7cc4ff` Gemini…），不来自主题——和今天一致。
- 选中：`kit::RowProps::list().selected(active)`。

### 5.3 待处理 vs 空闲

- 待处理行 = `Waiting | Blocked | Error`：**2px 左竖条 + 状态点**双编码。
- 空闲行：只有状态点，不加竖条、不加数字。安静的行不该抢注意力。
- 悬停：行浮起 `theme.hover`；`×` 关闭 pane 放到二期（关闭运行中的 agent 有风险，
  今天的 pane 头已经有关闭按钮，先不复制）。

### 5.4 空态

| 情况 | 文案 | 动作 |
|---|---|---|
| 这个工作区没有会话 | `这个工作区还没有会话` | `+ 新建会话` 按钮（= `open_new_tab_dialog`） |
| 有终端但没有 Agent（`show_terminals` 关） | `没有 Agent 会话` + 一行说明 `右键工作区可显示普通终端` | — |
| 没有工作区 | `没有工作区` | `打开目录…` |

### 5.5 和标签栏的分工

标签栏 = 当前 tab 的窗格结构；会话区 = 当前工作区所有 tab 的 agent 行。两者不重复：
会话区的数字就是 tab 序号，点了会先激活对应 tab 再激活 pane（现有 `activate_pane` 逻辑
已经这么做，`layout.activate_tab` + `activate_pane`）。

---

## 6. 分割条

- 结构：8px 透明热区 + 1px `theme.separator` 视觉缝 + 居中 28×3 圆角手柄
  （`theme.border`）；hover 时手柄和缝变 `theme.accent_border`，光标 `ResizeUpDown`。
- 拖动：`on_drag(SidebarSplitDrag)` + 在侧栏上 `on_drag_move`，模式照抄 `sidebar_gutter`
  的 `SidebarResizeDrag`（同一个文件、同一套 `DragGhost`）。
- 范围：工作区 `96px`（≈3 行）～ `侧栏高度 - 120px`；拖到边界就停住，不做吸附。
- 双击：复位到默认 160px。
- 松手：`save_settings()`（和现在的侧栏宽度一致）。
- **不触发终端 resize**：只改侧栏内部高度，pane 尺寸不变，所以不需要 `HoldPty`，
  也不需要 `Command::Resize`。这是它和 pane 分割条最大的区别，实现时不要复用分屏
  那套 `begin_split_drag`。

持久化字段（`crates/cob-config/src/lib.rs`）：

```toml
# settings.json
sidebar_workspaces_height = 160.0   # 96..=520，渲染时再按窗口高度夹一次
```

新增字段要同时改 `AppSettings`、`AppSettingsRaw`、`From<AppSettingsRaw>`、`Default`、
`normalize_in_place`（照 `sidebar_width` 的写法），并加一条 round-trip 单测。

---

## 7. 删掉底栏

### 7.1 高度账

![底栏移除前后](fig4-before-after.png)

- 底栏高 26px，那条上边线是画在 26px 里的子元素（`chrome_top_rule`），不是额外一条。
  删掉后主行 `flex_1` 自动把它吃掉，不需要改任何尺寸计算（`render()` 里只是少一个
  `.child(status)`）。
- 1600×900 窗口：内容区 810 → 836px（+3.2%）；终端大约多 1 行（行高随字号变化，
  14px 时约 18px 一行，所以是 1 行出头）。横向一像素没变，增益全在纵向。
- 还能再省 30px 的做法是「标题栏与标签栏合并成一行」（VS Code 那种）。那是另一次
  重构：要重分拖动区、窗口控件和标签的位置，本次不做，先记在这里。
- 软件渲染时这一条同样有效：少了一整条不透明面板的绘制。

### 7.2 元素迁移表

| 底栏元素 | 去处 | 说明 |
|---|---|---|
| `⚙ 设置` | 右侧图标栏底部 | `Ctrl+,` 和命令面板入口不变 |
| `⇄ SSH` / `user@host` | 工作区 `+` 菜单 / 空白处右键（原本放进图标栏，2026-11-18 删除） | host 不跟着按钮走，见 §7.3；点击仍是 `open_ssh_picker` |
| `37×31` 终端尺寸 | **直接删除** | 按你的判断：没用了，不迁移、不做性能浮层 |
| `UTF-8 · LF` | 编辑器面板头部 | 那里已有 `markdown · 39 KB · saved`，追加编码与行尾 |
| `软件渲染` | 删除常驻标记；`设置 → 关于` 加一行「渲染后端」 | 软件渲染的用户最常问「为什么卡」，答案要能查到；About 页已有版本 / 技术栈，加一行即可 |
| `fps` | **直接删除** | 按你的判断：数字不准，留着只会误导 |
| `PREFIX` 提示 | 聚焦窗格的标题栏临时 chip（1.8s） | 键盘模式的瞬时反馈，属于 pane 不属于窗口 |
| `v0.1.0 · gpui` | `设置 → 关于` | 那一页已经有「版本」「技术栈」两行，不需要新 UI |

### 7.3 host 指示不能丢

远程窗口里「这个窗口连的是谁」是安全信息（别把命令敲到生产机上）。底栏删掉后它不再
挂在按钮上，而是三处：

1. **应用内标题栏**：品牌后面跟一段 muted 文本 `· ubuntu@10.0.0.24`（12px，非交互）。
   它落在 `titlebar-drag` 里没有关系——纯文本不可点，拖动和双击最大化照旧；本地窗口不显示。
2. **OS 窗口标题**：`CobDeck — ubuntu@10.0.0.24`。**窗口创建时已经这么设了**
   （`open_remote_window` 把 `CobDeck — user@host` 写进 `WindowOptions.titlebar.title`，
   `remote.rs:140`）；只有切换主机时才需要用 `Window::set_window_title` 更新
   （GPUI 0.2.2 有这个 API，当前代码没有调用过），不要在 `render` 里每帧调。
3. ~~rail 的 `⇄` 按钮~~：这个按钮 2026-11-18 已删除（§8.4），host 只靠上面两处；
   多主机窗口里再由主机行承担。

---

## 8. 设置 + SSH 放哪里

![图标栏底部](fig3-placement.png)

**已定：设置进右侧图标栏底部（上一版方案 C）。** SSH 的两个候选见 §8.2，推荐并排。

> **后续变更（2026-11-18）**：`⇄ SSH` 按钮已从图标栏删除，`⚙ 设置` 保留在底部；
> SSH 入口改为工作区 `+` 菜单与空白处右键（[../ssh-entry/](../ssh-entry/README.md)）。
> 本节其余内容保留为当时的决策记录。

### 8.1 设置：右侧图标栏底部

```
FILES / SEARCH / GIT        ← 工作区工具，保持不动
──────────────  20×1 分隔线
⚙  设置                     ← 应用动作（⇄ SSH 已删除，见 §8.4）
```

- 位置：`render_dock` 里 rail 的 `flex_1()` 之后；按钮沿用 `kit::rail_button`
  （38×42，图标 13px + 10px 标签），和 FILES/SEARCH/GIT 同一套 hover / 按下规则，
  只是没有 active 态。
- 分隔线：20×1 `theme.separator`，上方 12px、下方 8px；把「当前工作区的工具」和
  「应用动作」读成两组，而不是五个同类工具。
- **为什么成立（我上一版反对过这个位置，这里修正）**：那一栏确实是「工作区的工具」，
  但它是**唯一常驻的竖向 chrome**——侧栏可以 `Ctrl+Shift+B` 收起、dock 面板块可以关掉，
  图标栏一直在。对「设置」这种随时可能要用的入口，常驻比语义纯粹更重要；语义问题用
  一条分隔线就能解决。
- 代价：图标栏从 3 项变 5 项，纵向多 92px。最矮 480px 的窗口（`window_height` 下限）
  仍放得下 5 × 46 + 分隔 ≈ 250px，不需要折叠或滚动。
- 快捷键不变：`Ctrl+,`；命令面板入口不变。

### 8.2 SSH：两个候选，推荐跟设置并排

| | B1 图标栏底部（推荐） | B2 标题栏 chip（上一版方案 A） |
|---|---|---|
| 和设置的关系 | 同一组，一致 | 分居两角 |
| 常驻 | 是（图标栏常驻） | 是（标题栏常驻） |
| host 可见性 | 标题栏文本 + OS 标题 + tooltip | 按钮本身就是 host 指示 |
| 标题栏 | 保持干净 | 多一个可点元素，拖动区要小心 |
| 结论 | **推荐** | 备选 |

B1 的细节：`⇄ SSH` 排在 `⚙ 设置` 下面，同属底部那一组；远程窗口时图标右上角 4px
accent 点，tooltip 显示 host 与「打开本地窗口」入口。host 的三处落点见 §7.3。

（B1 曾经落地；2026-11-18 按产品决定删除了 SSH 按钮，见 §8.4。）

### 8.3 技术约束

1. rail 属于 `render_dock`，即使 `show_dock == false` 也会渲染——按钮放这里天然常驻，
   不需要额外判断。
2. 若以后又想把某个按钮挪回标题栏：**不能放进 `WindowControlArea::Drag`**，否则
   Windows 会把点击当标题栏拖拽吞掉（当前左半区是拖动区，右半区 `titlebar-drag-right`
   也是）。
3. host 文本在标题栏里是纯文本、不可点，放在拖动区内没有副作用。

### 8.4 后续变更（2026-11-18）：删除图标栏的 SSH 按钮

产品决定：图标栏底部只留 `⚙ 设置`，`⇄ SSH` 删除。SSH 的入口改为：

| 入口 | 说明 |
|---|---|
| 工作区头 `+` → `SSH 连接…` | 主要入口（和「新建工作区」同一个菜单） |
| 工作区空白处右键 → `SSH 连接…` | 同一菜单，位置跟随光标 |
| 命令面板 `SSH 连接` | 侧栏收起（`Ctrl+Shift+B`）时的回退入口 |

取舍：

- 侧栏收起后两个侧栏入口都不可见，只能走命令面板；建议给 `SSH 连接` 配一个默认快捷键
  （`Ctrl+Shift+S` 当前未被占用），或接受命令面板。
- 「远程窗口」的 accent 点随按钮一起消失；host 仍由标题栏品牌文本 + OS 窗口标题承担（§7.3 前两条）。

---

## 9. 视觉规格

只列新增/改动的部分；颜色全部取 `theme.tone()` / `ThemeSnapshot` 字段，不写色值。

| 元素 | 字号 | 颜色 |
|---|---|---|
| 工作区头 `工作区` | 11 / 600 / ls 0.08em | `faint` |
| 工作区头汇总 `●N` | 11 / 600 | `tone(Warn)`；点 6px |
| 工作区名 | 13 | `text`（选中）/ `text_secondary` |
| 待处理胶囊 | 10.5 / 600 | 字 `bg`，底 `tone(Warn/Danger)` |
| 工作区总数 | 11 | `dim` |
| 会话头 `会话 · cob-deck` | 11 / 600 + 11 | `faint` + `dim` |
| 会话行标题 | 13 | `text`（选中）/ `text_secondary` |
| tab 序号 | 10 / mono | `dim` |
| Agent 品牌标签 | 10 | 目录色（非主题） |
| 状态点 | 6px | `tone(status)`，Idle 用更暗的 `quiet` |
| 待处理左竖条 | 2×18px / 圆角 1 | `tone(status)` |
| 分割条手柄 | 28×3 | `border`；hover `accent_border` |
| rail 设置按钮 | 图标 13 / 标签 10 | `muted`，hover / 按下走 `kit::rail_button` |
| rail 分组分隔线 | 20×1 | `separator`，上方 12 / 下方 8 |

对比度：`WARN #f2c077` / `DANGER #ff7a85` 在 `panel #111823` 上分别约 11:1 / 7:1；
胶囊是反色（`bg` 文字压在 tone 底上），约 12.6:1 / 7.7:1，两种主题都过。

---

## 10. 键盘与可达性

- `Ctrl+Shift+B`（`toggle_sidebar`）不变：收起 = 上下两区一起收起。
- 侧栏列表键盘导航（建议一期就做，成本低）：给侧栏一个 `focus` handle，复用
  `kit::classify_key` / `RowNav`——`↑/↓` 移动、`Enter` 激活、`Home/End` 首尾；
  两区的焦点用 `Tab` 在「工作区 / 会话」之间切换。和 FILES/GIT/SEARCH 是同一个状态机，
  不新增按键语义。
  - 一个已知缺口：`RowProps` 只有 `Normal / Selected / Disabled`，没有「键盘光标」态。
    推荐做法是光标行直接复用 `Selected`（和鼠标选中同一个视觉，VS Code 也这么做），
    不给 kit 加字段；如果想区分，再给 `RowProps` 加 `cursor: bool` 由 kit 画描边。
- 徽标、胶囊、rail 的设置按钮都有 tooltip（文字版状态），不依赖颜色。
- 空态、错误 banner（现有 `error_banner`）保持在侧栏最底部：底栏删掉后它仍是唯一的
  常驻错误位置。

---

## 11. 落地计划

### 11.1 数据结构

| 位置 | 改动 |
|---|---|
| `crates/cob-config/src/lib.rs` | 新增 `sidebar_workspaces_height: f32`（默认 160，夹 96..=520）；`AppSettingsRaw` + `From` + `Default` + `normalize_in_place`；round-trip 单测 |
| `apps/desktop/src/app.rs` | `SidebarSession` 不变；新增 `WorkspaceSummary { id, attention, tone, total, known }`；`collect_sidebar_sessions` 保留（只给当前工作区用）；新增 `workspace_summaries()`；删 `collapsed_workspaces` / `toggle_workspace_fold` 与单测 `workspace_folds_are_independent_and_start_expanded`（`workspaces.rs` 里两处 `collapsed_workspaces.remove` 一并删） |
| `apps/desktop/src/app/shell.rs` | `sidebar()` 拆成 `workspace_section()` / `session_section()` / `sidebar_splitter()`；删 `status_bar()`（1201–1364）；`titlebar()` 品牌后加 host 文本 |
| `apps/desktop/src/app/dock.rs` | rail 的 `flex_1()` 之后加 `⚙ 设置` / `⇄ SSH` 两个 `kit::rail_button` + 20×1 分隔线；不新增布局分支 |
| `apps/desktop/src/app/settings.rs` | About 页加一行「渲染后端」（GPU / 软件 WARP），承接底栏删掉的「软件渲染」提示 |
| `apps/desktop/src/app.rs`（OS 标题） | 缓存 `os_title: Option<String>`，host / 窗口类型变化时调一次 `window.set_window_title`，不在 `render` 里每帧调 |
| `apps/desktop/src/ui/kit/*` | **不需要改**：行高沿用 `ROW_HEIGHT`（26），分割条照 `sidebar_gutter` 的写法；若采用键盘光标独立样式，才在 `RowProps` 加 `cursor` |
| `apps/desktop/src/app.rs::render` | 删 `status` 变量与 `.child(status)`；`covering_modal` 分支里不再置空状态栏 |
| `docs/USAGE.md` | 第 14 / 20 / 22 / 24 / 32 / 33 / 39 / 40 行 |

### 11.2 顺序（每步可独立验收）

1. **数据**：`settings` 字段 + `workspace_summaries()` + 单测（不动 UI）。
2. **上区**：工作区行改状态点 + 胶囊 + 头汇总；删折叠。此时会话仍嵌在工作区下面
   （临时态），确认状态聚合正确。
3. **下区**：会话行搬进独立分区，按 active 过滤；分割条 + 持久化。
4. **底栏 + 落点**：删 `status_bar`；rail 加 `⚙` / `⇄`；标题栏加 host 文本与 OS 标题；
   按 §7.2 处理其余项（`37×31` 与 `fps` 直接删）。
5. **文档**：`docs/USAGE.md` 第 14 / 20 / 22 / 24 / 32 / 33 / 39 / 40 行。

### 11.3 测试与回归

- `cargo test -p cob-config`：新字段 round-trip、越界夹取。
- `cargo test --workspace`：`interaction_styling_lives_in_kit` 必须继续绿——分割条要照
  `sidebar_gutter` 的写法（`.cursor` / `.group_hover` 在 `app/**` 里是被允许的，
  kit 管的是 `.hover(` 与选中底色）。
- 手工回归：切工作区后会话区只剩该区 / 点徽标不跳会话 / 拖分割条不改变终端尺寸 /
  双击复位 / 5 个工作区下滚动后头部汇总仍可见 / 远程窗口的 host 在标题栏和 OS 标题
  都可见 / 480px 高窗口里 rail 不重叠 / 软件渲染下帧时间不变差。

### 11.4 风险

| 风险 | 处理 |
|---|---|
| 内容区 +26px 会让所有 pane 触发一次真实 resize | 预期行为；`cob-term` 的 reflow 用例已经覆盖 |
| rail 从 3 项变 5 项 | 最矮 480px 窗口仍放得下（5 × 46 + 分隔 ≈ 250px），不加滚动 |
| 未打开的工作区没有实时状态 | tooltip 标注「尚未在本窗口打开」；不伪造状态 |
| 「跨工作区点会话直接跳转」的能力消失 | 先看工作区徽标，进工作区后按竖条找会话；头部 `●N` 只提示「存在待处理」 |
| `sidebar_workspaces_height` 与 `sidebar_width` 一样是多窗口共享字段 | 与现状同风险，不做额外协调 |
| host 从按钮旁挪走后不够显眼 | 远程窗口 `⇄` 加 accent 点，OS 标题也带上；tooltip 显示完整 host |

---

## 12. 验收清单

- [ ] 侧栏上下两区，分割条可拖动、双击复位、重启后比例保持
- [ ] 点工作区 A，会话区只剩 A 的会话；会话区不按 tab 分组
- [ ] 某个工作区的 agent 弹审批框 → 该工作区行出现琥珀/红胶囊，**无需展开**
- [ ] 点工作区徽标只切工作区，不跳进任何会话
- [ ] 头部 `●N` 汇总数 = 各工作区待处理之和，点击只在工作区之间循环
- [ ] 底栏完全消失；`⚙ 设置` / `⇄ SSH` 在右侧图标栏底部，`Ctrl+,` 和命令面板入口仍然有效
- [ ] 远程窗口：标题栏品牌后有 host，OS 窗口标题也带 host，`⇄` 上有 accent 点
- [ ] `37×31` 与 `fps` 不再出现在界面上；编码能在编辑器头部读到
- [ ] 灰度主题下，待处理 / 在跑 / 空闲三种工作区行仍可区分（形状而非仅颜色）
- [ ] 最矮 480px 的窗口里，图标栏 5 项不重叠
- [ ] `cargo test --workspace` 绿

---

## 13. 还差一个决定

1. **SSH 放哪里**：推荐 B1（图标栏底部，和设置并排，host 走标题栏文本 + OS 标题 +
   tooltip）。如果你更看重「host 一眼可见」，B2（标题栏 chip）也不冲突，只是设置和
   SSH 会分居两角——你定。
2. 已定项备查：会话区不分组；点工作区徽标只切工作区、不跳会话；`37×31` 与 `fps` 直接删除。
3. 头部 `●N` 的点击行为是我补的（只在工作区之间循环，不进入会话）；不想要的话它就是个
   纯指示器，删掉点击即可。

---

## 附：图形源文件

| 文件 | 用途 |
|---|---|
| [`fig1-main.png`](fig1-main.png) | 整窗示意（1720×1000） |
| [`fig2-sidebar.png`](fig2-sidebar.png) | 侧栏放大 + 标注 + 状态图例（1200×880） |
| [`fig3-placement.png`](fig3-placement.png) | 图标栏底部 + host 落点（1200×700） |
| [`fig4-before-after.png`](fig4-before-after.png) | 底栏移除前后高度账（1600×740） |
| [`mock.py`](mock.py) | 生成上面四张图的 SVG 源（`python mock.py` 重出 `fig*.svg`） |
