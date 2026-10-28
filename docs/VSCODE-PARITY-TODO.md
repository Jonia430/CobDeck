# VS Code 对齐待办事项

更新于 2026-10-29。设计与已完成进度见 [VSCODE-PARITY.md](VSCODE-PARITY.md)。

## P0：跨层基础

- [ ] `FilesService`：统一 Local/Remote 的 list/stat/read/write 与 create/rename/delete/copy。
  - 保持 `cob-explorer` 纯模型，不引入 async trait。
  - 本地同步 I/O 与远程 async SFTP 通过 desktop 层枚举分派。
  - 迁移 FILES、搜索、编辑器保存后，删除 app.rs 中分散的 `LocalFs`/`RemoteFs` 分支。
- [ ] 拆分 `apps/desktop/src/app.rs`：先机械移动（FILES、GIT、editor、settings、SSH），每步保持编译和测试通过。
- [x] Settings 模型补充 `scm.*`/`explorer.*` 选项：
  - `untrackedChanges`、`confirmDelete`、`autoReveal`
  - 排序、隐藏文件、exclude 的 UI 持久化
  - 远程 exclude 策略（settings exclude 已应用到远程 list；`.gitignore` 仍只在本地解析，因为 SFTP 不读取 ignore 文件）。

## P1：Explorer / FILES

- [x] 同名移动冲突确认弹窗；区分覆盖 / 取消 / 自动改名。
- [x] 远程目录复制：`RemoteFs::copy` 递归复制目录，符号链接跳过。
- [x] 远程非空目录删除：`RemoteFs::delete` 支持递归删除。
- [x] 远程文件变化刷新：窗口重新获得焦点时刷新远程树与 Git；操作后定向刷新。
- [x] 树内排序/过滤 UI（排序循环按钮、隐藏文件开关、文件名过滤框）。
- [x] Reveal in Explorer：`ExplorerState::reveal` + 自动展开祖先；`explorer.autoReveal` 可开关。
- [ ] 文件嵌套（file nesting）与自定义 badge 规则。
- [ ] 大仓库实测：100k 文件滚动帧率、展开耗时、选择批量操作的响应。
- [ ] 系统剪贴板（Windows CF_HDROP）：支持从 CobDeck 复制文件到 Explorer/其他应用。
- [ ] 回收站删除链路真实窗口验收：自动化进程里 `trash` crate 未生成回收站条目；需在 CobDeck GUI 中删除→检查回收站→Ctrl+Z 还原。

## P2：SCM / Git

- [x] SCM Action Button 真正接入 Commit / Commit & Push / Sync / Continue 动作。
- [x] 提交消息校验：空消息、长度/首行提示、smart commit、amend、signoff、Ctrl+Enter。
- [x] Quick Diff：编辑器 gutter 显示 added/modified/deleted 标记，点击标记打开 diff。
- [x] 分支管理：创建/删除/切换、upstream 显示、publish/sync；远程通过 `git -C` 执行。
- [x] 冲突处理：Merge 组打开文件、接受 ours/theirs、暂存即标记解决。
- [ ] 多仓库/多根 workspace。
- [ ] stash / worktree / timeline（stash 已实现，worktree/timeline 未做）。
- [ ] Git 装饰 tooltip、目录聚合颜色与更细的状态优先级。
- [x] 未跟踪文件 discard 的回收站/永久删除策略与确认（本地走回收站并可 Ctrl+Z；远程走 `git clean`）。

## P3：Search

- [x] search-specific include/exclude（与 FILES exclude 分离）。
- [x] 结果按文件分组、每文件命中计数、折叠。
- [x] `F4` / `Shift+F4` 下一个/上一个命中。
- [x] replace undo：Replace All 记录每个文件的原内容/编码/EOL，可在结果栏撤销。
- [x] 远程 Replace / Replace All：SFTP 读改写，保留远程 etag 冲突检测。
- [x] preserve case（`AB`），支持 `\u/\l/\U/\L` 与 `$1..$99`。
- [x] context lines、multiline、maxResults 设置；远程 context lines 明确降级（grep 输出无法区分上下文行）。
- [x] 搜索历史与最近查询 UI。
- [ ] Search Editor 或“在编辑器中打开结果”（可选）。

## P4：Editor

- [x] hot exit：dirty buffer 备份到 `backups/<workspace>.json`，下次启动恢复为 dirty。
- [x] 编码检测（UTF-8 BOM / UTF-16LE/BE），保存时保持原编码、BOM 与 EOL。
- [x] preview tab：单击预览、双击固定；`editor.previewTabs` 默认关闭以保持现有习惯。
- [x] 外部修改检测：干净文件自动 reload，dirty 文件显示 Reload / Keep / Overwrite，删除后 orphan。
- [x] 按 workspace 恢复 open editors / active file / 光标位置（`workspace-state.json`）。
- [x] find/replace 的 preserve case（`AB`）与 regex capture 替换。
- [ ] 大文件/长行/图片的视口渲染与性能边界。
- [ ] diff 编辑器的 staged 侧 undo、错误恢复与冲突提示。

## P5：验证与文档

- [ ] GUI 冒烟：FILES 虚拟化拖放、内联输入 IME、搜索替换、Open Editors、目录 Git 装饰。
- [x] 远程 e2e：SFTP 测试覆盖递归复制、递归删除、编码/EOL 往返与 etag 冲突。
- [x] `cargo clippy --workspace --all-targets`：已补装 clippy 组件并运行；无 error，剩余为既有风格 warning。
- [x] 更新 README 的已知限制；macOS 回收站 restore 在 `LocalFs::restore_from_trash` 返回明确的 Unsupported，README 已写明。
