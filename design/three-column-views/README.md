# CobDeck 三栏视图边界方案

> 状态：主体已实施（三列 Entity 边界），见 §12
> 日期：2026-11-25
> 目标：让左中右三块不仅视觉分区，也成为 GPUI 的视图和通知边界。

## 1. 结论

实施前，CobDeck 是**视觉三栏、代码单主体**：

- 左侧工作区、会话列表；
- 中间标签、Pane 树和终端；
- 右侧 FILES / SEARCH / GIT。

这些区域原本都由 [`CobDeckApp::render`](../../apps/desktop/src/app.rs) 组合，
FILES 等面板也主要由 `impl CobDeckApp` 方法构建。文件或目录行的 hover 画在右栏，
但它所属的 `current_view` 仍是根 `CobDeckApp`，因此一次局部交互会通知整个根视图。

这首先是**视图所有权问题**，不是 hover 样式问题。

2026-11-25 已把三个可见列改为长期子实体：`WorkspaceView`、
`TerminalWorkspaceView`、`DockView`；`DockView` 再持有按标签拆分的
`FilesView`、`SearchView`、`GitView`。根 `CobDeckApp::render` 现在只组合
这些实体、窗口级编辑器和 modal。

目标结构是：

```text
AppShell
├─ WorkspaceView                  左：工作区、会话、Agent 状态
├─ TerminalWorkspaceView         中：标签、Pane 树、终端
│  └─ TerminalView × N          已经存在的终端子视图
└─ DockView                      右：FILES / SEARCH / GIT 容器
   ├─ FilesView
   ├─ SearchView
   └─ GitView
```

`AppShell` 只负责三栏布局、窗口级状态和跨栏协作。
纯局部状态变化必须默认留在所属栏内。

## 2. 现状证据

### 2.1 视觉上分栏

当前布局已经按左、中、右排列：

- [app.rs](../../apps/desktop/src/app.rs#L4133) 的根横向布局依次放入 sidebar、
  中央 Pane 区和 dock；
- [dock.rs](../../apps/desktop/src/app/dock.rs#L84) 构建右侧面板与 rail；
- [files.rs](../../apps/desktop/src/app/files.rs#L2594) 构建 FILES 文件列表；
- [terminal_view.rs](../../apps/desktop/src/ui/terminal_view.rs#L2166) 已经是独立的
  `TerminalView` 实体。

### 2.2 代码上仍是单主体

根视图树大致是：

```text
CobDeckApp (Render)
├─ titlebar()
├─ sidebar / workspaces / sessions
├─ tab_bar()
├─ render_node()
│  └─ Entity<TerminalView>
├─ editor panel / drawer / overlay
├─ render_dock()
│  ├─ render_files()
│  ├─ render_search()
│  └─ render_git()
└─ dialogs / menus / overlays
```

中央终端已经有较好的子实体边界；左侧和右侧主要仍是根实体的元素构建。

### 2.3 悬浮通知范围

[`kit::row`](../../apps/desktop/src/ui/kit/row.rs#L158) 使用 GPUI 的
`.hover(...)`。GPUI 只在 `hovered` 布尔值翻转时通知当前视图。

因此问题不是每条鼠标移动都重建文件树，而是：

- 文件行位于 `CobDeckApp` 的渲染作用域；
- 悬浮态翻转会通知 `CobDeckApp`；
- 根视图随后重新执行整个应用的元素构建；
- GPUI 的 retained/damage 优化可以减少实际绘制，但不能改变错误的代码所有权。

在 Windows 11 高性能渲染路径下，这可能看不出来；在软件渲染、虚拟机、远程桌面或
复杂工作区中，根视图重建和整窗呈现的代价更容易被放大。

这不是“已经证明该原因造成某台 VM 的卡顿”，而是现有设计不能保证局部交互只影响局部。

## 3. 设计原则

### 3.1 视觉区块必须有对应的 Entity 边界

一个区域是否“分块”不取决于它是否有独立背景、边框或 `.rs` 文件，而取决于：

- 谁拥有状态；
- 谁处理输入；
- 谁注册事件；
- 谁的 `Render` 被执行；
- 一次 `cx.notify()` 会影响多大范围。

### 3.2 局部状态默认留在局部

以下状态应由所在栏拥有：

- 列表滚动位置；
- hover、按压缩放；
- 行内选择与焦点样式；
- 菜单锚点和局部展开状态；
- 面板内部的缓存行模型。

例如，FILES 行 hover 应只通知 `FilesView`。

### 3.3 共享业务状态不归 UI 视图所有

工作区集合、Pane 布局、Git 状态、文件系统服务等跨栏共享数据应位于模型或服务层，
而不是由某个列的渲染实体顺带拥有。

列视图通过明确命令读取和修改共享状态：

```text
WorkspaceView ─┐
TerminalWorkspaceView ─┼─> AppModel / Services
DockView ──────┘
```

### 3.4 跨栏协作通过事件或命令

避免子视图直接改写兄弟视图的内部字段。典型跨栏动作包括：

- 打开文件 -> 终端或编辑器打开路径；
- 从文件树拖到终端 -> 插入路径；
- Git 行点击 -> 打开 diff；
- 会话状态变化 -> 更新左侧状态点和右侧仓库上下文。

这些动作应由共享模型执行，或转换为明确的父级事件/应用命令。

## 4. 目标职责

| 组件 | 拥有的状态 | 对外能力 |
|---|---|---|
| `AppShell` | 三栏布局、分栏拖动、窗口焦点、模态层、主题快照 | 组合三栏；路由跨栏命令；决定哪个栏获得焦点 |
| `WorkspaceView` | 工作区行交互、会话行交互、左侧滚动 | 选择工作区；激活会话；请求新建/连接/关闭 |
| `TerminalWorkspaceView` | 标签栏交互、Pane 树容器、当前活动 Pane | 激活标签/Pane；处理分割；向终端子实体转发布局尺寸 |
| `TerminalView` | 终端帧、光标、终端鼠标选择、局部 paint cache | 已存在，继续保留为独立实体 |
| `DockView` | 当前 Dock 标签、rail、Dock 宽度状态 | 切换 FILES/SEARCH/GIT；共享 Dock 外壳 |
| `FilesView` | 文件树行模型、滚动、选中、hover、行内重命名 | 打开文件；拖放；复制/剪切/删除等文件命令 |
| `SearchView` | 搜索输入、结果折叠、结果滚动与局部选择 | 打开搜索结果；替换；定位匹配 |
| `GitView` | Git 分区展开、列表滚动、局部选择 | 暂存、取消暂存、放弃、提交、打开 diff |

编辑器抽屉继续作为 Shell 或中央区域的浮层，不混入 Files 的职责。

## 5. 通知边界

### 5.1 应该只通知局部的变化

| 变化 | 应通知 |
|---|---|
| FILES 行 hover | `FilesView` |
| FILES 滚动 | `FilesView` |
| SEARCH 结果展开 | `SearchView` |
| GIT 分区展开 | `GitView` |
| 工作区行 hover | `WorkspaceView` |
| Dock rail hover | `DockView` |
| 单个终端输出 | 对应 `TerminalView` |

### 5.2 应该通知父级或共享模型的变化

| 变化 | 后续动作 |
|---|---|
| 激活工作区 | 更新活动 workspace，并让终端与 Dock 切换到对应上下文 |
| 激活 Pane | 更新布局中的活动 Pane |
| 打开文件 | 创建/切换编辑器标签，更新焦点 |
| 文件删除影响打开中的缓冲区 | 由共享模型通知相关编辑器 |
| Git 状态变化 | 更新共享 SCM 模型，再通知可见的 Git/Files 装饰 |
| 会话状态变化 | 更新共享会话元数据，再通知 WorkspaceView |

### 5.3 hover 的验收方式

用 GPUI visual test 或等价计数测试：

1. 模拟鼠标跨越多个 FILES 行；
2. 断言 `FilesView` 的 render 次数增加；
3. 断言 `AppShell`、`WorkspaceView`、`TerminalWorkspaceView` 的 render 次数不增加；
4. 反向验证工作区行 hover 不触发 `FilesView`。

这比只截图比较颜色更能证明视图边界成立。

## 6. 分阶段迁移

### 阶段 0：建立行为基线

- 记录当前 FILES 的打开、拖放、复制、剪切、重命名、删除、右键菜单和键盘导航行为；
- 记录 SEARCH/GIT 切换、工作区切换、终端焦点转移；
- 建立 frame trace 和 hover render-count 基线；
- 保证工作区已有未提交修改被保留。

### 阶段 1：拆出 `DockView + FilesView`

这是第一刀，因为用户直接观察到的问题在 FILES：

1. 新增 Dock 子实体，拥有 tab、rail 和面板宽度交互；
2. 新增 `FilesView`，拥有行模型、滚动、选择、hover 和行内编辑视图状态；
3. 文件系统、Git、剪贴板等共享服务继续通过明确接口调用；
4. 从 `FilesView` 发出的跨栏动作改为事件或应用命令；
5. 保持 FILES 现有视觉和键盘/鼠标行为不变。

完成后先只替换 FILES 路径，SEARCH 和 GIT 可以暂时保留现有实现。

### 阶段 2：拆出 `WorkspaceView`

1. 左侧工作区与会话列表成为子实体；
2. 会话状态从共享模型读取；
3. 切换工作区、打开新会话等动作通过命令提交；
4. 左侧 hover 和滚动只通知 `WorkspaceView`。

### 阶段 3：整理 `TerminalWorkspaceView`

终端内容已经是 `TerminalView` 子实体，本阶段主要整理中间列的所有权：

1. 标签栏和 Pane 树容器从根视图迁入 `TerminalWorkspaceView`；
2. 每个终端继续是独立 `TerminalView`；
3. 终端事件继续由中间列先接收，再按需上抛给共享模型；
4. 布局尺寸和 PTY resize 的现有约束保持不变。

### 阶段 4：收缩 `CobDeckApp`

最终根实体只保留：

- 窗口级生命周期；
- 三栏排列与分隔条；
- 焦点和模态层路由；
- 主题与应用设置快照；
- 跨栏命令的协调；
- 必要的全局快捷键入口。

不再在根 render 中直接遍历文件树、Git 分组、搜索分组或会话列表。

## 7. 每阶段的停止条件

每个阶段都必须满足：

- 视觉和交互行为与迁移前一致；
- 目标区域的局部交互不再通知根视图；
- 目标区域之外的 render 次数不增加；
- 键盘焦点、右键菜单、拖放和快捷键没有回归；
- `cargo test --workspace` 通过；
- 至少运行一次现有真实窗口 smoke；
- 软件渲染路径的 frame trace 没有新的长帧尖峰。

未满足这些条件时不进入下一阶段。

## 8. 非目标

本方案不包含：

- 重做三栏的视觉样式；
- 修改 FILES 行高、颜色或 hover 外观；
- 改变 Dock 的默认宽度；
- 引入新的状态管理框架；
- 把终端拆成新的渲染后端；
- 用本重构直接宣称修复某一台 VM 的全部卡顿。

## 9. 风险与取舍

| 风险 | 处理 |
|---|---|
| 子视图和根视图同时拥有状态，产生两个真相源 | 共享业务状态只放模型/服务；视图只拥有 UI 状态 |
| 事件经多层转发后难以追踪 | 使用少量、命名明确的事件；不为每个鼠标动作建立总线 |
| 迁移期间同一功能存在两套 render 路径 | 按面板逐个替换，完成一个、验证一个，再替换下一个 |
| 局部实体数量增加导致生命周期复杂 | 每栏只保留一个长期子实体，内部标签面板按需创建 |
| `RefCell already borrowed` 一类重入问题 | 渲染阶段只读；用户动作在事件阶段更新模型并通知 |
| 根实体仍被无关 globals 频繁唤醒 | 单独审计全局观察者，确保只有相关栏响应 |

## 10. 验收清单

- [x] 左、中、右分别有稳定的 Entity 边界；
- [x] FILES hover 由 `FilesView` 实体持有；
- [x] 工作区 hover 由 `WorkspaceView` 实体持有；
- [x] 单终端输出只触发对应 `TerminalView` 重绘；
- [ ] 打开文件、拖放、复制/剪切、重命名和右键菜单行为不变；
- [ ] 工作区/会话切换和 Pane 激活行为不变；
- [ ] 三栏分隔条、抽屉和 modal 焦点行为不变；
- [x] GPUI render-count 回归测试通过；
- [ ] 工作区测试和真实窗口 smoke 通过；
- [x] `CobDeckApp::render` 不再直接构建各栏内部列表。

## 11. 实施顺序建议

```text
行为基线
  -> DockView
  -> FilesView
  -> hover/render-count 回归
  -> WorkspaceView
  -> TerminalWorkspaceView
  -> 收缩 AppShell
  -> 全量验证
```

先完成右侧，是因为它最能验证“局部 hover 不等于全局 render”的设计目标；
完成后再把同一模式应用到左侧和中间。

## 12. 实施记录（2026-11-25）

### 12.1 代码

- 新增 `apps/desktop/src/app/columns.rs`：三个顶层长期实体，以及 Dock 内
  FILES / SEARCH / GIT 三个面板实体；
- 每个实体通过弱引用调用 `CobDeckApp` 的只渲染方法；子实体观察根实体的
  `notify`，只有共享状态变化时才整体刷新；
- `DockView` 持有并选择自己的三个面板实体；`render_dock` 只负责 Dock 外框、
  分隔条和 rail；
- `TerminalWorkspaceView` 接管标签栏与 Pane well 的组合，终端仍是对应
  `TerminalView` 子实体；
- `WorkspaceView` 接管展开/折叠侧栏；侧栏分隔条仍由 AppShell 布局；
- `FilesView` 拥有 FILES 滚动位置、选择快照、焦点、行内编辑及其 generation；
- `SearchView`、`GitView` 分别拥有结果列表滚动位置；
- `TerminalWorkspaceView` 拥有标签横向滚动位置和最后显示的 active tab；
- 根 render 的结构回归测试会拒绝重新引入 `.render_files()`、
  `.render_search()`、`.render_git()`、`.sidebar()`、`.tab_bar()` 或
  `.render_dock()` 的直接调用。

### 12.2 验证

- `scripts/build.ps1`：通过，无 Rust 编译警告；
- `scripts/test.ps1 -Package cobdeck`：测试二进制成功编译，`check-layers` 通过；
  但测试进程在当前机器上以 `0xc0000142`（`STATUS_DLL_INIT_FAILED`）退出。
  同一失败在改动前基线出现，不能用它证明本次代码的测试断言结果；
- 隔离状态目录真实窗口：三列正常显示；FILES 行 hover、SEARCH 查询、GIT
  切换、双击打开 `Cargo.lock`、终端执行 `Get-Location` 均正常；
- 设置 `COBDECK_COLUMN_RENDER_TRACE=1` 后移动真实鼠标跨越 FILES 行。日志中出现
  连续样本 `shell=37 workspace=37 terminal=42 dock=40 files=47` →
  `shell=37 workspace=37 terminal=42 dock=40 files=48`：只有 `FilesView`
  增加一次 render，根视图、左列、中列和 Dock 外壳都没有增加；
- 在左侧工作区/会话行之间移动鼠标，也得到
  `shell=16 workspace=14 terminal=16 dock=15 files=16` →
  `shell=16 workspace=15 terminal=16 dock=15 files=16`：只有
  `WorkspaceView` 增加一次 render；
- `app::columns::tests::hover_only_rerenders_the_owning_column` 使用 GPUI
  `TestAppContext` 模拟鼠标跨越 FILES 行和工作区行，断言根视图与另一列计数不变；
- `scripts/test.ps1 -Package cobdeck`：316 passed、3 ignored、0 failed；
- `scripts/test.ps1`：其余 workspace crates 通过；`cob-session` 的环境相关
  PowerShell/ConPTY 测试有 2 个失败（`pwsh.exe` 启动 OS error 1920，以及
  prompt 在窄宽度下换行），55 passed；失败路径不涉及本次 UI 改动；
- `COBDECK_FORCE_SOFTWARE=1` 的真实窗口 smoke：三列正常显示，日志确认
  `software rendering`，无 panic；
- 运行日志无 panic；仅出现既有的 DXGI debug interface / AMD AGS 可选组件提示。

### 12.3 尚待后续处理

- 在可稳定创建 PowerShell 子进程的环境中复跑两个 `cob-session` 失败项；
- 根实体仍有粗粒度共享状态通知；局部 hover 和已迁移 UI 状态已经隔离，后续
  可再按 workspace/search/git 等主题拆分通知。
