# Pane Dock 原型

分支：`feat/dock-pane`

## 运行

```powershell
$env:COBDECK_PANE_DOCK = "1"
.\scripts\dev.ps1
```

不设置该变量或设为 `0` 时继续使用原有 Pane 渲染路径。

## 当前范围

- 顶层工作区 Tab 条暂时保留，仍由 shell 管理。
- 活动 Tab 的 `cob-layout` Pane 树会投影成一个 gpui-kit `DockArea`。
- 每个终端、编辑器和 Diff 实体都作为 Dock Panel 直接复用，不复制终端状态。
- Dock 左侧或右侧的关闭动作被禁用；关闭仍必须走 shell 的脏缓冲区和运行中进程确认。
- `cob-layout` 仍是结构来源。外部新建、关闭或分屏改变树时，Dock 会重建对应布局。
- Dock 拖动产生的新布局目前只存在于运行时，尚未写回 `layouts.json`。

## 已做真实窗口验证

使用隔离状态目录和真实本地终端验证：

- 单 Pane 的 Dock TabBar、标题、zoom 与省略号控件正常渲染。
- 两个 Pane 的左右 split 被投影为两个 Dock 组。
- 从一组拖到另一组的落点区域会生成 Dock 原生拖拽浮层和蓝色占位指示器。
- 拖放后布局变成上下 split，两个终端实体都没有重启。
- 窗口日志没有 panic。

截图保存在 `target/pane-dock-state/`，该目录不进入版本控制。

## 尚未完成

- 让 Dock 的 `PaneTree` 成为运行时唯一布局来源，并增量同步到持久化模型。
- 将顶层 Tab 与 Dock TabGroup 合并，移除现有顶层 Tab 拖动和 Pane 交换实现。
- 完整桥接 preview tab、远程待恢复 Pane、多窗口移交、Agent 状态点和 Dock zoom。
- 对组中央合并、四向落点、缩放和重启恢复做自动化真实窗口回归。
