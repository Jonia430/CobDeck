# VS Code 对齐待办事项

更新于 2026-10-28。设计与已完成进度见 [VSCODE-PARITY.md](VSCODE-PARITY.md)。

## P0：跨层基础

- [ ] `FilesService`：统一 Local/Remote 的 list/stat/read/write 与 create/rename/delete/copy。
  - 保持 `cob-explorer` 纯模型，不引入 async trait。
  - 本地同步 I/O 与远程 async SFTP 通过 desktop 层枚举分派。
  - 迁移 FILES、搜索、编辑器保存后，删除 app.rs 中分散的 `LocalFs`/`RemoteFs` 分支。
- [ ] 拆分 `apps/desktop/src/app.rs`：先机械移动（FILES、GIT、editor、settings、SSH），每步保持编译和测试通过。
- [ ] Settings 模型补充 `scm.*`/`explorer.*` 选项：
  - `untrackedChanges`、`confirmDelete`、`autoReveal`
  - 排序、隐藏文件、exclude 的 UI 持久化
  - 远程 exclude 策略（当前 `.gitignore`/exclude 只作用于本地）。

## P1：Explorer / FILES

- [ ] 同名移动冲突确认弹窗；区分覆盖 / 取消 / 自动改名。
- [ ] 远程目录复制：当前远程复制只支持文件，目录会报错。
- [ ] 远程非空目录删除：`RemoteFs::delete_dir` 目前只删空目录，需要递归删除或明确提示。
- [ ] 远程文件变化刷新：SFTP 没有 watcher，增加可配置轮询或焦点刷新。
- [ ] 树内排序/过滤 UI（模型已支持 `SortOrder`，界面未暴露）。
- [ ] Reveal in Explorer：从编辑器/搜索结果定位并展开文件。
- [ ] 文件嵌套（file nesting）与自定义 badge 规则。
- [ ] 大仓库实测：100k 文件滚动帧率、展开耗时、选择批量操作的响应。
- [ ] 系统剪贴板（Windows CF_HDROP）：支持从 CobDeck 复制文件到 Explorer/其他应用。
- [ ] 回收站删除链路真实窗口验收：自动化进程里 `trash` crate 未生成回收站条目；需在 CobDeck GUI 中删除→检查回收站→Ctrl+Z 还原。

## P2：SCM / Git

- [ ] SCM Action Button 真正接入 Commit / Commit & Push / Sync / Continue 动作。
- [ ] 提交消息校验：空消息、长度、首行限制、smart commit、amend、signoff。
- [ ] Quick Diff：编辑器 gutter 显示改动并可打开 diff。
- [ ] 分支管理：创建/删除/远程分支/upstream/sync；当前只支持切换。
- [ ] 冲突处理：Merge 组打开文件、接受 ours/theirs、标记解决。
- [ ] 多仓库/多根 workspace。
- [ ] stash / worktree / timeline。
- [ ] Git 装饰 tooltip、目录聚合颜色与更细的状态优先级。
- [ ] 未跟踪文件 discard 的回收站/永久删除策略与确认。

## P3：Search

- [ ] search-specific include/exclude（与 FILES exclude 分离）。
- [ ] 结果按文件分组、每文件命中计数、折叠。
- [ ] `F4` / `Shift+F4` 下一个/上一个命中。
- [ ] replace undo：批量替换进入编辑器/bulk edit undo 栈。
- [ ] 远程 Replace / Replace All：SFTP 读改写，保留远程 etag 冲突检测。
- [ ] preserve case（`AB`）。
- [ ] context lines、multiline、maxResults 设置。
- [ ] 搜索历史与最近查询 UI。
- [ ] Search Editor 或“在编辑器中打开结果”（可选）。

## P4：Editor

- [ ] hot exit：dirty buffer 备份与下次启动恢复。
- [ ] 编码检测（UTF-8 BOM / UTF-16 / 常见本地编码），保存时保持原编码与 BOM。
- [ ] preview tab：单击预览、双击固定；关闭其他/右侧等 tab 操作。
- [ ] 外部修改检测：干净文件自动 reload，dirty 文件冲突提示，删除后 orphan。
- [ ] 按 workspace 恢复 open editors / active file / 光标位置。
- [ ] find/replace 的 preserve case 与 regex capture 替换。
- [ ] 大文件/长行/图片的视口渲染与性能边界。
- [ ] diff 编辑器的 staged 侧 undo、错误恢复与冲突提示。

## P5：验证与文档

- [ ] GUI 冒烟：FILES 虚拟化拖放、内联输入 IME、搜索替换、Open Editors、目录 Git 装饰。
- [ ] 远程 e2e：拖放移动/复制、选项搜索、远程刷新、远程删除目录。
- [ ] `cargo clippy --workspace --all-targets`：当前 GNU stable 未安装 clippy 组件，需补装后跑一遍。
- [ ] 更新 README 的已知限制；确认 macOS 上回收站 restore 的降级文案。
