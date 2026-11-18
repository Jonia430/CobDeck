# VS Code 对齐设计（Explorer / 编辑器 / 搜索 / SCM）

> 状态：设计稿（2026-10-28）
>
> 产品需求：[PRD.md](PRD.md)；已确认的产品意图与架构取舍：[PRODUCT.md](PRODUCT.md)。本文只覆盖 Explorer / 编辑器 / 搜索 / SCM 的实现对齐，是达成 PRD 的手段，不是产品目标本身。
>
> 参考实现：VS Code 1.143.1，commit `e646868227c3e3a9e3f24277c8c7220be42c0be7`
>
> 目标：把 CobDeck 右侧栏从“能用的文件/Git 面板”提升为 VS Code 级工作流，同时保持原生单进程、终端单写者和本地/SSH 同构。
>
> 剩余工作：[VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md)。

---

## 0. 结论与关键决策

1. **不嵌入 VS Code，不引入 Node/Electron/扩展宿主。** VS Code 是 Electron + TypeScript + Monaco；CobDeck 是 Rust + GPUI + 单一 VT actor。能移植的是模型、服务边界和交互语义，不是代码。
2. **四条线共享一套地基**：文件后端、事件/刷新、选择与命令上下文、设置与持久化。先做地基，再加功能，否则本地/SSH 两套逻辑会继续分叉。
3. **新增两个纯逻辑 crate**：
   - `crates/cob-explorer`：文件树模型、选择、排序/过滤、装饰、文件操作描述、undo 元数据。
   - `crates/cob-scm`：SCM 快照/分组/资源/输入/视图状态 + Git adapter 边界。
4. **扩展现有 crate，而不是重写**：
   - `cob-fs` / `cob-remote`：补齐 `stat`、原始字节读写、带 etag 的写、复制/移动、trash、watcher 事件。
   - `cob-search`：查询模型、include/exclude、whole word、preserve case、context lines、分组结果、replace。
   - `cob-git`：status 分组（merge/index/workingTree/untracked）、详细 branch/upstream、amend、stash 等；保留 CLI + porcelain v2。
   - `cob-config`：Explorer/Editor/Search/SCM 设置与快捷键。
5. **拆分 `apps/desktop/src/app.rs`**：按 `files.rs` / `editor.rs` / `search.rs` / `scm.rs` / `dock.rs` 机械拆分；`CobDeckApp` 只做组合和键盘路由。先拆不加功能。
6. **右侧栏视图**：`FILES`（树 + Open Editors + 文件名过滤）、`SEARCH`（完整内容搜索/替换）、`GIT`（SCM）三个视图。现有 FILES 头部搜索框拆成“文件名过滤”；内容搜索迁到 SEARCH。
7. **默认行为保持 CobDeck 现有习惯**：自动保存默认仍为 350ms（VS Code 桌面默认关闭），但提供 `files.autoSave` 模式；终端聚焦时的裸 `Ctrl+字母` 仍交给 shell。
8. **分阶段交付**：先 Explorer + Editor 核心，再 SCM/Git，再 Search，最后高级能力。每一阶段都能独立验收，不做“大爆炸式”改造。

---

## 1. 范围

| 区域 | 本设计覆盖 | 暂不覆盖 |
| --- | --- | --- |
| Explorer | 懒加载树、多选、排序/过滤、文件嵌套、内联新建/重命名、删除到回收站、复制/剪切/粘贴、树内拖放、undo、Reveal、Open Editors、Git 装饰、watcher、`.gitignore`/exclude、远程轮询 | 多根 workspace、跨窗口拖放、系统文件剪贴板（CF_HDROP）的完整兼容 |
| 编辑器 | 打开/关闭/恢复、dirty/version、保存冲突、自动保存、hot exit、外部修改、find/replace（含 regex/preserve case）、编码/EOL、preview/pinned tab、导航历史、diff 集成 | 语法高亮、LSP、补全、多光标、snippet、folding、minimap、代码动作 |
| 搜索 | 内容搜索、大小写/整词/正则、include/exclude、`.gitignore`、context lines、按文件分组、替换单个/文件/全部、历史、远程搜索、取消/限额 | 语义搜索、AI 搜索、search editor、notebook 搜索、扩展搜索 provider |
| SCM/Git | Merge/Staged/Changes/Untracked 分组、计数、多选、stage/unstage/discard（文件/文件夹/整组/全部）、提交输入、Action Button、branch/sync、quick diff、错误/空状态、远程 Git | 多仓库/工作集、merge editor、stash/worktree/tag/timeline、其他 VCS provider、扩展 API |
| 终端 | 不改单 actor、单 Terminal、Frame 快照契约 | 不引入第二个 VT 模拟器或 ANSI 重放 |

---

## 2. 设计原则

1. **单一事实来源**：树、选择、搜索结果、SCM 快照各自只有一个模型；UI 只读模型。
2. **模型/服务/视图分离**：纯逻辑 crate 不依赖 GPUI；`apps/desktop` 负责 I/O 编排和渲染。
3. **后端无关**：Explorer/Search/SCM 的视图不区分 Local/Remote；由 desktop 层注入 `LocalFs` 或 `RemoteFs`。
4. **增量更新**：文件事件和 Git 刷新只更新受影响节点，不全量重建；保留展开、选择和滚动位置。
5. **不阻塞 UI 线程**：文件遍历、搜索、Git status 全部后台执行；UI 只接收结果和 generation。
6. **终端契约不破**：任何文件/编辑器/Git 操作都不得让 UI 解析 ANSI、持有第二份终端状态或重放字节。
7. **设置和 i18n 一起做**：新增 UI 字符串必须通过 `tr(en, zh)`；新增设置必须能从 `settings.json` 读写并有默认值。

---

## 3. VS Code 参考分析

### 3.1 Explorer（文件管理）

#### 3.1.1 模型层

`ExplorerModel` 只持有工作区根；每个 `ExplorerItem` 是懒加载节点：

- `resource / parent / name / mtime / isDirectory / isSymbolicLink / readonly / locked / unknown`
- `children: Map<string, ExplorerItem>`，大小写不敏感的文件系统上 key 统一小写
- `isDirectoryResolved`：目录是否已完整解析
- `error`：解析失败；目录仍保留可展开箭头
- `nestedParent / nestedChildren`：文件嵌套
- `isExcluded`：被 `files.exclude` / `.gitignore` 过滤，且可向子节点继承

关键点：

- **Explorer 模型不存 etag**；etag 在文本模型/文件服务里。Explorer 只在按修改时间排序时读 mtime。
- 首次展开目录才调用 `fileService.resolve`，然后与磁盘结果 merge，保留“刚创建但尚未落盘”的本地节点。
- 排序：`default / mixed / filesFirst / type / modified / foldersNestsFiles`，另有词典序（default/upper/lower/unicode）和 reverse。
- 文件嵌套由 `ExplorerFileNestingTrie` 处理，支持 `${capture}`、`${basename}`、`${extname}`、`${dirname}`。
- `files.exclude` 是 Explorer 过滤；`.gitignore` 只有 `explorer.excludeGitIgnore=true` 才参与；当前打开文件及其父链强制可见。
- 解析失败写入 `error`，不会把整棵树打空。

证据：`contrib/files/common/explorerModel.ts:26-55, 97-183, 312-379`；`common/explorerFileNestingTrie.ts`。

#### 3.1.2 服务层

`ExplorerService` 是窗口级单例，视图只是消费者：

- 监听 `IFileService.onDidFilesChange`，事件 **合并 500ms** 后处理。
- 只对“已解析且可见”的节点做增量更新：CREATE/COPY、MOVE/RENAME、DELETE 分别更新父节点/子树。
- 内联编辑期间暂停文件事件，结束后补刷新。
- 窗口重新获得焦点时强制刷新，弥补 watcher 丢事件。
- 维护选择上下文、cut/copy 剪贴板、`explorer.autoReveal`、批量编辑和 undo。
- 所有文件操作走 `IBulkEditService`，支持 undo/redo、确认、进度。

证据：`browser/explorerService.ts:47-230, 116-169, 501-616`。

#### 3.1.3 视图层

- 使用 `WorkbenchCompressibleAsyncDataTree`，支持多选、拖放、内联输入、压缩目录。
- 右键菜单按上下文键使能：根、只读、可删除、cut、目标是否文件夹等。
- 键盘：F2 重命名、Delete 删除、Shift+Delete 永久删除、Ctrl+X/C/V、Enter 打开、方向键导航。
- Open Editors 是 Explorer 顶部的独立列表，显示 dirty 计数、关闭/保存全部。
- 装饰来自 `FileDecorationProvider`：Git 只提供 badge/color/tooltip；Explorer 聚合展示，目录继承子项颜色。

证据：`browser/views/explorerView.ts`、`views/explorerViewer.ts:1368-1497, 1529-1954`、`views/openEditorsView.ts`。

#### 3.1.4 文件操作语义

| 操作 | 行为 |
| --- | --- |
| 新建 | 树内插入占位节点；输入完成后落盘；以 `/` 结尾强制建目录；文件建完打开 |
| 重命名 | F2 内联；校验非法字符/同名；成功后增量更新模型 |
| 删除 | 默认移入回收站；`explorer.confirmDelete` 确认；文件夹/未知类型不可 undo；文件 undo 上限 5MB |
| 复制/剪切/粘贴 | 内部剪贴板 + cut 标记；禁止粘贴到自身后代；`incrementalNaming` 自动改名（simple/smart/disabled） |
| 拖放 | Ctrl/Alt 切换复制/移动；禁止拖到自身/子目录；移动冲突覆盖确认；移动不自动改名 |
| 撤销 | 文件操作走 bulk edit；Explorer 聚焦时 Ctrl+Z 优先撤销文件操作 |
| 只读 | 只读源不可移动；只读目标不可粘贴 |

证据：`browser/fileActions.ts:77-253, 901-1034, 1122-1299`；`views/explorerViewer.ts:1529-1954`。

#### 3.1.5 编辑器状态

- dirty 通过“当前内容 vs 保存时 versionId”判断，undo 回到保存版本会清除 dirty。
- 只读文件不会因内容变化变 dirty。
- 保存串行化，带 `mtime + etag` 防冲突；内容相同允许写。
- 冲突进入 `FILE_MODIFIED_SINCE`，提供 “Use your changes / Revert local changes”。
- 自动保存桌面默认关闭；开启后默认 1000ms，可选焦点/窗口变化时保存。
- Hot Exit 把 dirty 内容备份到磁盘，下次恢复。
- Open Editors 显示 dirty 计数；短延迟自动保存的文件不闪 dirty。

证据：`services/textfile/common/textFileEditorModel.ts:600-646, 736-1001`；`browser/parts/editor/editorAutoSave.ts`。

### 3.2 编辑器工作流

#### 3.2.1 Input / Model / Group 三层

- `EditorInput` 是“身份 + 生命周期”：`typeId / resource / editorId / name / dirty / save / revert / matches`。它不持有内容。
- `EditorModel` 才持有内容，负责 resolve/save/revert/backup。
- `FileEditorInput` 持有一个 `ITextFileEditorModel`，把模型的 dirty/readonly/save-error 事件转发给 input；`resolve()` 返回文本模型或 `BinaryEditorModel`。
- `EditorGroupModel` 维护五元组：顺序 `editors`、`mru`、`selection`（首项为 active）、单一 `preview`、`sticky` 边界。
  - 打开已存在编辑器 → 选中；新编辑器按 `openPositioning` 插入。
  - 非 pinned 时，新编辑器替换旧 preview。
  - 编辑器一旦变 dirty 自动 pin。
  - 关闭 active 默认跳到 **MRU 第二项**，不是右边 tab。
  - sticky 必为 pinned，始终在左侧。
  - 序列化只写可序列化 input，恢复后 active = MRU 首项。

证据：`common/editor/editorInput.ts:61-141`、`editorModel.ts:9-39`、`editorGroupModel.ts:199-436, 527-640, 1163-1265`、`contrib/files/browser/editors/fileEditorInput.ts:81-168`。

#### 3.2.2 Open Editors

- 按 group 顺序列出；只有多组时显示组标题。
- 每项标记 preview（斜体）、sticky、dirty（非 saving 时）；短延迟 autosave 的文件不显示 dirty 点。
- `explorer.openEditors.sortOrder = editorOrder | alphabetical | fullPath`，默认 `editorOrder`。
- 标题栏显示全局 dirty 数（“N unsaved”），提供 Save All / Close All / New Untitled。
- 视图刷新由 group 模型事件驱动：dirty/pin/label 单行更新，open/move/close 全量刷新。

证据：`contrib/files/browser/views/openEditorsView.ts:135-240, 411-455, 575-591`。

#### 3.2.3 Dirty / Save / Revert

- 模型维护 `versionId`；保存时记录 `bufferSavedVersionId`。dirty = 当前 alternative version ≠ 保存版本；undo 回到保存版本会清除 dirty。
- 只读文件不会因内容变化变 dirty。
- 保存串行化：同版本正在保存则复用 Promise；不同版本排队；**绝不并发写盘**。
- 保存前运行 save participants；participants 可改内容，之后重新读取 versionId。
- 写盘带 `etag`；成功时仅当 versionId 未变才清 dirty；失败重新标 dirty，`FILE_MODIFIED_SINCE` 进入 CONFLICT。
- 关闭 dirty 编辑器弹 SAVE / DONT_SAVE / CANCEL；SAVE 后仍 dirty 则否决关闭。
- 自动保存：`off / afterDelay / onFocusChange / onWindowChange`；桌面默认 **off**，延迟默认 **1000ms**；只保存 dirty、非 readonly、非 untitled。
- Hot exit：`backup()` 写内容（UTF-8）+ meta（mtime/ctime/size/etag/orphaned）；恢复为 dirty；`files.hotExit` 桌面默认 `onExit`。

证据：`services/textfile/common/textFileEditorModel.ts:220-240, 598-646, 736-1015`、`browser/parts/editor/editorAutoSave.ts:75-108`、`browser/parts/editor/editorGroupView.ts:1707-1893`。

#### 3.2.4 外部修改

- `TextFileEditorModelManager` 监听文件变化：UPDATED/ADDED 且 **非 dirty** 的模型排队 reload；dirty 模型永不自动 reload。
- 窗口重新获得焦点时，主动 reload 所有干净、可见的文本模型，弥补 watcher 丢事件。
- 文件删除先等 100ms 并复核 `exists()`，再置 orphan；重新 ADDED 清除 orphan。
- 外部删除默认 **不关闭编辑器**；`workbench.editor.closeOnFileDelete=true` 才关闭非 dirty 编辑器；dirty 永不自动关闭。
- 保存冲突：Compare / Overwrite / Retry / Save As / Revert；`files.saveConflictResolution` 默认 `askUser`。

证据：`services/textfile/common/textFileEditorModelManager.ts:122-185, 338-350`、`services/textfile/common/textFileEditorModel.ts:149-199`、`services/editor/browser/editorService.ts:323-387`、`contrib/files/browser/editors/textFileSaveErrorHandler.ts:112-190`。

#### 3.2.5 编辑器内 Find / Replace

- `FindReplaceState` 保存 searchString、replaceString、isRegex/wholeWord/matchCase/preserveCase、searchScope、matchesCount/position、loop。
- 选项：Aa（大小写）、ab（整词）、.*（正则）、AB（preserve case）、Find in Selection。
- `Ctrl+F` 打开 Find，`Ctrl+H` 打开 Replace；F3/Enter 下一个，Shift+F3/Shift+Enter 上一个；`Ctrl+Alt+Enter` Replace All。
- 增量搜索默认开启；匹配上限 19999；超过只高亮前 19999 个，导航/替换仍作用于全文。
- 装饰：普通匹配、当前匹配、范围高亮、overview ruler/minimap；内容变化后 100ms 重算。
- Replace One 只有当前 selection 正好覆盖匹配时才替换，否则只跳转。
- Replace All 合并所有编辑为一个 command，执行前后 pushUndoStop，**一次 Replace All 是单个 undo 单元**。
- Preserve Case 支持 `$1..$99`、`\n/\t`、`\u/\l/\U/\L`。
- 历史按 workspace 存储（`workbench.find.history`）。

证据：`editor/contrib/find/browser/findState.ts:38-132`、`findWidget.ts:426-546`、`findModel.ts:81, 188-235, 481-619`、`replacePattern.ts:44-105`。

#### 3.2.6 导航与 Resolver

- Ctrl+Tab / Ctrl+Shift+Tab 走 MRU quick pick；Ctrl+PageDown/PageUp 按顺序切换。
- Alt+Left/Right 走全局历史；Ctrl+Shift+T 重开已关闭编辑器。
- Split `Ctrl+\`，Open to Side，拖到编辑器边缘 1/3 可分割（`splitOnDragAndDrop=true`）。
- Resolver 注册项 = `(globPattern, editorInfo, options, factories)`，priority = exclusive/default/builtin/option/explicit；文本编辑器注册 `'*'` + builtin；二进制由 `FILE_IS_BINARY` 回退到 binary pane；diff 由 `DiffEditorInput` 选择 text/binary diff。
- 默认：`workbench.editor.enablePreview=true`、`openPositioning='right'`、`focusRecentEditorAfterClose=true`、`closeEmptyGroups=true`、`closeOnFileDelete=false`。

证据：`browser/parts/editor/editorActions.ts:1267-1533, 1820-1905`、`services/editor/common/editorResolverService.ts:130-225`、`contrib/files/browser/editors/textFileEditor.ts:115-170`。

**核心 vs 可选**：必须复刻 input/model 分离、group 五元组、preview + dirty auto-pin、versionId dirty、保存串行化、关闭确认、干净模型 reload / dirty 不 reload / orphan、resolver 优先级、find 状态机。可选：transient、side-by-side、group lock、breadcrumbs、状态栏 encoding/EOL、find-in-selection、history、overview ruler、多窗口。

### 3.3 文件搜索

#### 3.3.1 UI 与状态

- 独立 Search 视图（`workbench.view.search`），`Ctrl+Shift+F` 打开；`Ctrl+Shift+H` 打开替换。
- 布局：搜索框 → 可选替换框 → case / whole word / regex / preserve case → include/exclude 详情（`Ctrl+Shift+J`）→ messages → 结果树。
- include 侧有 “only open editors” / “only changed files (SCM)”；exclude 侧有 “Use Exclude Settings and Ignore Files”，默认开启。
- 状态机：`Idle | Searching | SlowSearch`；搜索 2 秒未完成进入 SlowSearch，标题栏出现 Cancel，Esc 取消。
- 结果计数 “N results in M files”；limit 命中时提示结果只是子集；空结果按 include/exclude/open-editors 给出不同提示；provider 错误显示在搜索框内。
- Search View **没有** context-lines 控件；context lines 属于 Search Editor。
- 搜索/替换/include/exclude 历史存 workspace；视图模式（tree/list）与输入状态持久化。

证据：`contrib/search/browser/searchView.ts:485-604, 1611-1733, 1832-1920, 1974-1990, 2072-2194`、`searchWidget.ts:441-593`、`patternInputWidget.ts:185-331`。

#### 3.3.2 Query 编译

`QueryBuilder.text()` 把 UI 状态转成每个 workspace folder 的 `ITextQuery`：

- content：`pattern / isRegExp / isCaseSensitive / isWordMatch`。
- include/exclude：逗号分隔；`\` 归一为 `/`；绝对路径或 `./`、`../` 开头的是 search path；`foo` 展开为 `**/foo/**` + `**/foo`；`.js` 变成 `*.js`；多根可用 `./folder/...`。
- exclude = `files.exclude` 与 `search.exclude` 深拷贝合并，`search.exclude` 覆盖同名项；关闭 “use exclude settings” 时仍保留 `files.exclude`。
- ignore：`search.useIgnoreFiles=true`、`useGlobalIgnoreFiles=false`、`useParentIgnoreFiles=false`；`.gitignore` / `.ignore` 支持 `!` 反选、目录模式、父级链。
- `search.followSymlinks=true`、`search.smartCase=false`、`search.maxResults=20000`、`files.encoding=utf8`。
- multiline：显式 flag、正则含多行结构、或 pattern 含 `\n`。
- word separators 来自 `editor.wordSeparators`。
- preserve case 不参与搜索，只在替换时使用。

证据：`contrib/search/browser/searchView.ts:1638-1684`、`services/search/common/queryBuilder.ts:146-156, 212-228, 258-353, 599-673`、`services/search/common/search.ts:480-498`、`contrib/search/browser/search.common.contribution.ts:25-86`。

#### 3.3.3 执行、取消与结果

- 先扫描所有已打开 model（含 dirty/untitled），用 `model.findMatches` 得到同步结果，优先于磁盘结果。
- 异步路径按 scheme 分组 folderQueries，激活 `onSearch:<scheme>`，等待 provider 注册后并发调用；provider 通过 onProgress 逐文件流式返回。
- 新搜索先取消旧搜索；旧结果以 `NewSearchStarted` 退出，避免覆盖新结果。
- 异步结果先进队列，search-on-type 时延迟 150ms 分批 flush；视图刷新 80ms 节流。
- 结果层次：`SearchResultImpl → TextSearchHeading → FolderMatch → FileMatch → Match`；workspace 外的打开文件进入 “Other files”。
- 计数：FileMatch = match 数；Folder = 下游 match 总数；Heading = 汇总。
- Match 保存 preview + ranges；单行预览按 charsPerLine 截断，超出显示 `⟪ N characters skipped ⟫`；行/列从 0 基转 1 基。
- 排序：folder 按 workspace index，再按 sortOrder（default/name/type/modified/count）；file 同理；match 按起点。
- 展开：`search.collapseResults=alwaysExpand` 默认；单文件自动展开，匹配 <50 再展开 match 层。
- dirty editor 内容变化后 250ms 防抖重算该 FileMatch。

证据：`services/search/common/searchService.ts:54-80, 116-221, 271-325, 496-571`、`contrib/search/browser/searchTreeModel/searchModel.ts:155-245, 341-396`、`fileMatch.ts:84-234`、`searchCompare.ts:21-91`。

#### 3.3.4 替换

- 范围：单 match、整个 file、整个 folder、全部；都走 `ReplaceService` / `batchReplace`。
- Replace Preview：original / modified 两侧 diff；`search.useReplacePreview=true`。
- Replace All 先确认 occurrences + fileCount，显示进度；完成后清空结果。
- `ReplacePattern` 支持 `$0..$99`、`\n/\t`、`\\`、`\u/\U/\l/\L`；preserve case 走 `buildReplaceStringWithCasePreserved`。
- 落盘用 bulk edit；已打开的文本文件会被保存（dirty editor 也会保存）；undo 交给编辑器/bulk edit 栈。
- 只读 match 不创建 edit。

证据：`contrib/search/browser/replace.ts:12-37`、`replaceService.ts:35-199`、`services/search/common/replace.ts:11-162`、`searchActionsRemoveReplace.ts:185-320`、`searchView.ts:812-933`。

#### 3.3.5 Search Editor 与 Quick Open

- Search Editor：结果即文档，`.code-search` 文件；头部是 `# Query / # Flags / # Including / # Excluding / # ContextLines`，正文是 `path:` + `line: text` / `line  text`（context）。`search.mode=view|reuseEditor|newEditor` 默认 `view`。
- Search Editor 是 context lines 和可保存/分享查询的载体，但**不是核心必需**。2026-10-31 决定不做：现有 SEARCH 视图已覆盖“结果列表 + 点击打开源文件编辑”。
- Quick Open（无前缀）只搜文件名，`maxResults=512`，支持 `@` 符号和 `:` 行号。
- `%` quick text search 是轻量内容搜索（30 文件、每文件 10 match、75ms 防抖），可迁移到 Search View。
- 完整 Search View 才提供 include/exclude、open-editors/changed-files、replace、历史、tree/list、批量操作。

证据：`contrib/searchEditor/browser/searchEditorInput.ts:39, 133-153`、`searchEditorSerialization.ts:141-162`、`search.contribution.ts:106-116`、`anythingQuickAccess.ts:102-110, 232, 820-844`、`quickTextSearch/textSearchQuickAccess.ts:39-76, 190-205, 290-305`。

#### 3.3.6 关键设置

| 设置 | 默认 |
| --- | --- |
| `search.exclude` | `**/node_modules`、`**/bower_components`、`**/*.code-search`（并继承 `files.exclude`） |
| `files.exclude` | `**/.git`、`**/.svn`、`**/.hg`、`**/.jj`、`**/.DS_Store`、`**/Thumbs.db` |
| `search.useIgnoreFiles` | true |
| `search.useGlobalIgnoreFiles` / `useParentIgnoreFiles` | false / false |
| `search.followSymlinks` | true |
| `search.smartCase` | false |
| `search.maxResults` | 20000（null=不限） |
| `search.searchOnType` / debounce | true / 300ms |
| `search.collapseResults` | alwaysExpand |
| `search.defaultViewMode` | list |
| `search.useReplacePreview` | true |
| `search.showLineNumbers` | false |
| `search.mode` | view |
| `search.searchEditor.defaultNumberOfContextLines` | 1 |
| `files.encoding` | utf8 |

**核心 vs 可选**：必须复刻 QueryBuilder（include/exclude、ignore、smart case、maxResults、multiline）、open-editor 同步覆盖 + provider 异步流、结果树/计数/排序/展开、取消/limit/SlowSearch、替换四种范围 + preserve case + undo、历史与 UI 状态。可选：Search Editor、AI/semantic、notebook、`%` quick text search、tree/list 切换、showLineNumbers、replace preview diff、only-changed-files。

### 3.4 SCM / Git

#### 3.4.1 核心模型

`ISCMProvider` 是唯一数据源：

- `id / label / name / rootUri / parentId / isHidden / iconPath`
- `groups` + `onDidChangeResourceGroups` / `onDidChangeResources`
- `inputBoxTextModel / commitTemplate / acceptInputCommand`
- `actionButton / statusBarCommands / count`
- `historyProvider / artifactProvider`
- `contextValue`（菜单 `when`）

`ISCMResourceGroup`：`id / label / resources / resourceTree / hideWhenEmpty / contextValue`。

`ISCMResource`：`sourceUri / decorations / contextValue / command / 多文件 diff URI`。

`SCMService` 只做仓库注册表；`SCMViewService` 管理可见仓库、排序、选择、active repository、工作集恢复。

证据：`contrib/scm/common/scm.ts:37-234`；`common/scmService.ts:358-462`；`browser/scmViewService.ts:103-180`。

#### 3.4.2 视图结构

```text
可见仓库（多仓库或 alwaysShowRepositories）
└── 仓库
    ├── 提交输入框
    ├── Action Button（Commit / Publish / Sync）
    └── Resource Group
        ├── Merge Changes
        ├── Staged Changes
        ├── Changes
        └── Untracked Changes
            └── 资源 / 文件夹
```

- group 头显示 `resources.len()`；仓库行显示 provider count 或 group 之和。
- `hideWhenEmpty`：Staged 默认空时隐藏（除非 `alwaysShowStagedChangesResourceGroup`）；Merge/Untracked 空时隐藏。
- list 模式按 name/status/path 排序；tree 模式按 path，目录优先。
- 资源行支持删除线、faded、icon、badge、颜色。
- 单击默认打开 diff（`git.openDiffOnClick=true`）或文件；删除/单侧存在时回退到文件。
- 多选；文件夹节点操作会收集其下所有资源，再传给同一个 stage/unstage/discard 命令。
- `scm.autoReveal` 时切换编辑器会定位到对应资源。

证据：`browser/scmViewPane.ts:79, 422-432, 2204-2255`；`browser/menus.ts`。

#### 3.4.3 Git 分组与状态

| id | 默认 label | 空时隐藏 |
| --- | --- | --- |
| `merge` | Merge Changes | 是 |
| `index` | Staged Changes | 默认是（`alwaysShowStagedChangesResourceGroup` 可改） |
| `workingTree` | Changes | 否 |
| `untracked` | Untracked Changes | 是 |

状态字母：`M / A / D / R / C / T / U / I / !`，分别对应 modified/added/deleted/renamed/copied/type-changed/untracked/ignored/conflict。

`git.untrackedChanges`：

- `mixed`：未跟踪文件进 Changes（默认）
- `separate`：独立 Untracked Changes
- `hidden`：不显示

`git.stage` / `git.unstage` / `git.clean` 均有单文件、文件夹、整组、全部 tracked/untracked 变体；未跟踪文件默认移到回收站。

证据：`extensions/git/src/repository.ts:53-57, 63-160, 1020-1064, 3218-3252`；`commands.ts`；`package.json`。

#### 3.4.4 提交输入与 Action Button

提交输入是完整状态机：`value / placeholder / enabled / visible / validateInput / history`。

- 占位符：`Message (Ctrl+Enter to commit on "branch")`
- 校验：总长度/首行长度（默认 72/50）
- 历史按仓库隔离，最多 100 条
- Ctrl/Cmd+Enter → `scm.acceptInput` → `git.commit`
- 提交前按需保存 dirty 文件；无 staged 时 smart commit 可自动 stage all/tracked
- 支持 amend、空提交、sign-off、no-verify、post-commit push/sync

Action Button 优先级：

```text
有可提交变更 → Commit
否则无 upstream → Publish Branch
否则 ahead/behind → Sync Changes
否则 → Commit（disabled）
merge/rebase 中 → Continue
```

证据：`extensions/git/src/actionButton.ts:113-203`；`commands.ts:2374-2458`；`repository.ts:3447-3456`。

#### 3.4.5 Quick Diff

Git 提供两个 provider：

- primary：working tree vs HEAD
- secondary：index vs HEAD（仅 staged 资源）

Workbench `QuickDiffService` 收集 provider，装饰器把 added/modified/deleted 画到 gutter、overview ruler、minimap；点击打开 peek/diff。

证据：`extensions/git/src/quickDiffProvider.ts:20-120`；`contrib/scm/common/quickDiff.ts`；`browser/quickDiffDecorator.ts`。

#### 3.4.6 关键设置

| 配置 | 默认 | 作用 |
| --- | --- | --- |
| `git.untrackedChanges` | `mixed` | 未跟踪文件放 Changes / 独立组 / 隐藏 |
| `git.alwaysShowStagedChangesResourceGroup` | `false` | 空 staged 组是否显示 |
| `git.openDiffOnClick` | `true` | 单击资源打开 diff 还是文件 |
| `git.enableSmartCommit` | `false` | 无 staged 时自动 stage 后提交 |
| `git.smartCommitChanges` | `all` | smart commit 提交 all 还是 tracked |
| `git.inputValidation` | `false` | 提交消息校验 |
| `git.inputValidationLength` | `72` | 提交消息总长度 |
| `git.inputValidationSubjectLength` | `50` | 首行长度 |
| `git.countBadge` | `all` | 徽标统计方式 |
| `git.autorefresh` | `true` | 文件变化后自动 status |
| `git.autofetch` | `false` | 后台周期 fetch |
| `git.showActionButton` | commit/publish/sync 全开 | 仓库行按钮 |
| `git.postCommitCommand` | `none` | 提交后 push/sync |
| `git.discardUntrackedChangesToTrash` | `true` | 未跟踪文件丢弃到回收站 |

SCM 视图：`scm.defaultViewMode=tree|list`、`scm.defaultViewSortKey=name|path|status`、`scm.compactFolders`、`scm.showActionButton`、`scm.autoReveal`。

---

## 4. CobDeck 现状

> 本节是 2026-10-28 的设计基线，用来解释后续重构的动机；其中的“现状/差距”描述的是当时状态。已完成项与当前剩余差距以 §7.1 和 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) 为准。

### 4.1 现有结构

- `apps/desktop/src/app.rs` 是应用外壳（设计时约 15k 行，2026-10-29 约 21k 行，2026-10-30 拆分后约 4.2k 行）：保留状态类型定义、`new()`、i18n、`Drop`/`EntityInputHandler`/`Render` 和测试；工作区、FILES、GIT、编辑器、搜索、SSH、设置等分别在 `apps/desktop/src/app/` 的子模块中，通过 `use super::*` 共享父模块的字段和类型。
- `FileTreeState` / `FileNode` 与 `RemoteTreeState` / `RemoteNode` 是两套平行实现；`render_file_nodes` 与 `render_remote_nodes` 也是两套渲染。
- `FileTreeState` 只有 `nodes / show_hidden / error / selected: Option<String>`；无多选、排序模式、折叠集合、watcher、Open Editors。
- `cob-fs` 有路径校验、etag、原子写、create/rename/delete；没有 `stat`、原始字节 API、copy/move、trash、watcher。
- `cob-remote` 有 list/read/write/create/rename/delete；写文件没有 etag/precondition。
- `cob-git` 有 porcelain v2 status、diff/hunk、stage/unstage/discard、commit、branch、fetch/pull/push、log/show；status 只有 staged/unstaged 两组，未跟踪混在 unstaged，未合并行统一为 `UU`。
- `cob-search` 支持 literal/regex、大小写、隐藏过滤、限额/超时；UI 没有暴露 regex/whole word/preserve case/include/exclude/context lines，也没有 replace。
- 编辑器 `OpenFile` 有 `text/original/etag/version`；本地保存有 etag 冲突，远程保存没有；自动保存固定 350ms；find 支持大小写/整词，不支持 regex/preserve case；没有 hot exit、外部修改检测、编码/EOL 保留。
- 编辑器 tabs 是全局 `Vec<OpenFile>`，切换 workspace 会清空；不是按 workspace 恢复。

### 4.2 设计时主要差距（2026-10-28）

| 能力 | 设计时状态 | 目标 |
| --- | --- | --- |
| 文件事件 | 本地 watcher + 合并 + 增量刷新；远程操作后刷新父目录 | `.gitignore`/exclude、远程轮询 |
| 多选 | Ctrl/Shift 多选、批量复制/剪切/粘贴、Ctrl+A | 方向键导航、框选 |
| 文件操作 | 内联新建/重命名、本地 undo、trash + restore、复制/剪切/粘贴；远程无回收站 | redo、批量删除、树内拖放 |
| 树内拖放 | 无（只有 OS 拖入复制/上传） | 复制/移动、冲突确认、自动展开 |
| 装饰 | 文件与目录聚合 Git 字母；无 tooltip | badge/color/tooltip |
| Open Editors | FILES 顶部独立列表，dirty、错误、关闭、折叠 | 保存全部/关闭全部 |
| 树性能 | 递归渲染展开节点 | 扁平化 + 视口渲染 |
| 忽略规则 | 硬编码 ignore dirs；不读 `.gitignore` | 可配置 exclude + `.gitignore` |
| Git 分组 | merge/staged/changes/untracked 已实现 | 提交前校验、Action Button 接入 |
| Git 多选/菜单 | 多选 + 右键 + section 批量操作已实现 | inline stage 按钮 |
| 提交校验 | 仅空消息 | 长度/首行/smart commit/amend |
| 分支/同步 | 本地分支 switch | 创建/删除/远程/upstream/sync |
| 冲突 | 解析 `u` 行但无 UI | Merge Changes + 解决动作 |
| Quick Diff | 无 | gutter/overview + 点击 diff |
| 搜索 | 文件名 + 内容混合、扁平 100 条 | 独立 SEARCH、选项、分组、替换、历史 |
| 编辑器状态 | 全局 tabs、350ms 自动保存、无 hot exit | 按 workspace 恢复、可配置保存、外部修改、hot exit |
| 远程写 | 无 etag | 带 precondition 的写 |

---

## 5. 目标架构

### 5.1 crate / module

```text
crates/
  cob-fs/            # LocalFs + WorkspaceFs trait/ops + watcher 事件类型
  cob-remote/        # RemoteFs（实现 WorkspaceFs 的远程语义）
  cob-explorer/      # 新：树模型、选择、排序/过滤、装饰、undo 元数据
  cob-search/        # 查询/结果/替换/ignore
  cob-git/           # Git CLI + status 分组 + 详情
  cob-scm/           # 新：ScmSection/Resource/Snapshot/Input/ViewState + Git adapter
  cob-config/        # 设置、快捷键
apps/desktop/src/
  app.rs             # 组合根、键盘路由、窗口
  app/files.rs       # FilesPanelState + WorkspaceFs facade + watcher
  app/editor.rs      # EditorState + OpenFile + save/autosave/hot exit
  app/search.rs      # SearchPanelState + worker
  app/scm.rs         # ScmPanelState + Git worker
  app/dock.rs        # 右侧栏布局
```

### 5.2 数据模型

```rust
// Explorer：纯模型，不做 I/O
pub struct ExplorerNode {
    pub path: String,        // workspace-relative
    pub name: String,
    pub kind: EntryKind,
    pub expanded: bool,
    pub loaded: bool,
    pub children: Vec<ExplorerNode>,
    pub error: Option<String>,
    pub readonly: bool,
    pub decoration: Option<Decoration>,
    pub nested: bool,
}

pub struct ExplorerState {
    pub nodes: Vec<ExplorerNode>,
    pub selection: BTreeSet<String>,
    pub anchor: Option<String>,
    pub cut: BTreeSet<String>,
    pub sort: SortOrder,
    pub filter: String,
    pub show_hidden: bool,
    pub compact_folders: bool,
    pub file_nesting: bool,
}
```

```rust
// SCM：纯视图模型
pub enum ScmSectionKind { Merge, Staged, Changes, Untracked }

pub struct ScmResource {
    pub path: String,
    pub orig_path: Option<String>,
    pub code: char,                 // M/A/D/R/C/T/U/!
    pub section: ScmSectionKind,
    pub decoration: Option<Decoration>,
    pub open_mode: OpenMode,        // File / Diff
}

pub struct ScmSection {
    pub kind: ScmSectionKind,
    pub label: String,
    pub resources: Vec<ScmResource>,
    pub hide_when_empty: bool,
    pub collapsed: bool,
}

pub struct ScmSnapshot {
    pub root: PathBuf,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub sections: Vec<ScmSection>,
    pub action_button: ScmActionButton,
    pub error: Option<String>,
}

pub struct ScmViewState {
    pub snapshot: Option<ScmSnapshot>,
    pub selection: BTreeSet<String>,
    pub collapsed_sections: HashSet<ScmSectionKind>,
    pub sort: ScmSort,
    pub filter: String,
}
```

```rust
// Search
pub struct SearchQuery {
    pub pattern: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub preserve_case: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub use_gitignore: bool,
    pub context_lines: usize,
    pub max_results: usize,
}

pub struct SearchFileResult {
    pub path: String,
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
}

pub struct SearchMatch {
    pub line: usize,
    pub column: usize,
    pub preview: String,
    pub match_start: usize,
    pub match_len: usize,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}
```

```rust
// Editor
pub struct OpenFile {
    pub path: String,
    pub text: String,
    pub saved_text: String,
    pub version: u64,
    pub saved_version: u64,
    pub etag: String,
    pub eol: Eol,
    pub encoding: Encoding,
    pub preview: bool,
    pub external_change: Option<ExternalChange>,
    // 现有字段保留：remote, diff, image, markdown, undo/redo, cursor...
}
```

### 5.3 服务与线程

| 服务 | 线程 | 职责 |
| --- | --- | --- |
| `FilesService` | GPUI 主线程 + 后台任务 | 统一 Local/Remote 的 list/read/write/op；管理 watcher、轮询、generation |
| `SearchService` | 后台 worker | 构建查询、遍历/匹配、流式返回批次；取消/限额 |
| `GitService` | 后台线程/Tokio + generation | status/branches/log/操作；把 `GitStatus` 转成 `ScmSnapshot` |
| `Watcher` | 独立线程 | 本地 `notify` 事件；远程定时/焦点刷新 |
| `CobDeckApp` | GPUI 主线程 | 渲染、输入、选择、菜单、路由 |

**不要**把 `RemoteFs` 的 async 和 `LocalFs` 的 sync 直接塞进一个 async trait；用一个 desktop 层的 `FilesService` 枚举分派，`cob-explorer` 保持纯模型。

### 5.4 事件流

```text
notify / poll / operation / save
        ↓ (debounce 200–500ms, generation)
FilesService / GitService / SearchService
        ↓
ExplorerState / ScmViewState / SearchResults / OpenFile
        ↓ cx.notify()
GPUI render
```

### 5.5 持久化

| 文件 | 内容 |
| --- | --- |
| `settings.json` | 全局设置：Explorer/Editor/Search/SCM 配置、快捷键、主题、语言、面板宽度 |
| `state.json` | workspace 列表、active workspace（现有） |
| `layouts.json` | 每个 workspace 的 tabs/splits/pane 配置（现有） |
| `workspace-state.json`（新） | 每个 workspace 的 UI 状态：open editors、active editor、展开路径、搜索历史、SCM 可见仓库/折叠 section |
| `backups/`（新，可选） | hot exit 的 dirty buffer 备份 |

`workspace-state.json` 以 workspace id 为 key；写入 debounce；损坏时备份并回退默认值（沿用现有 `*.broken-*` 模式）。

### 5.6 命令与上下文

不引入 VS Code 的 context-key DSL。用一个显式上下文：

```rust
pub struct CommandContext {
    pub focus: FocusArea,           // Terminal / Explorer / Editor / Search / Scm
    pub selected: Vec<String>,
    pub active_file: Option<String>,
    pub readonly: bool,
    pub is_dir: bool,
    pub is_repo: bool,
    pub section: Option<ScmSectionKind>,
    pub dirty: bool,
}
```

菜单/快捷键在 Rust 中直接判断，等价于 `when`：
`ctx.focus == Explorer && !ctx.selected.is_empty() && !ctx.readonly`。

### 5.7 右侧栏布局

```text
┌──────────────────────────────────────────────┐
│ rail: FILES | SEARCH | GIT                    │
├──────────────────────────────────────────────┤
│ FILES: 根路径行（右键菜单：新建/刷新/排序/隐藏）│
│        Open Editors（可折叠）                  │
│        File tree                              │
├──────────────────────────────────────────────┤
│ SEARCH: 查询 + 替换 + Aa/ab/.* + include/exclude│
│         结果树（按文件分组）+ 计数/取消        │
├──────────────────────────────────────────────┤
│ GIT: branch/ahead/behind + fetch/pull/push    │
│      commit input                             │
│      Merge/Staged/Changes/Untracked sections  │
└──────────────────────────────────────────────┘
```

右侧面板不保留顶部标题栏（标签 + 关闭 ×）：当前视图由 rail 高亮表示，再次点击已激活的 rail 按钮即收起面板。FILES 也不再单独占一行做文件名过滤——内容搜索归 SEARCH，排序和隐藏文件开关放进文件区右键菜单，避免每行控件挤占树的高度。

### 5.8 设置新增（建议最小集）

`cob-config` 新增嵌套结构，全部带 serde default：

- Explorer：`confirm_delete`、`enable_drag_and_drop`、`compact_folders`、`sort_order`、`auto_reveal`、`decorations`、`incremental_naming`、`file_nesting`、`exclude_globs`、`show_hidden`。
- Editor：`auto_save`（off/after_delay/on_focus_change/on_window_change）、`auto_save_delay`（默认 350ms，保持现状）、`preview_tabs`、`restore_open_editors`、`find_regex`、`find_preserve_case`。
- Search：`case_sensitive`、`whole_word`、`regex`、`preserve_case`、`include`、`exclude`、`use_gitignore`、`context_lines`、`max_results`。
- SCM：`untracked_changes`、`always_show_staged`、`open_diff_on_click`、`smart_commit`、`input_validation`、`count_badge`、`auto_refresh`、`auto_fetch`、`show_action_button`、`post_commit`。

### 5.9 i18n / 主题 / 图标

- 所有新字符串走 `tr(en, zh)`；设置项、空状态、确认框、错误都要双语。
- 颜色走 `theme.rs`；Git 状态色新增 `gitDecoration.*` 对应色；目录装饰使用主题色。
- 图标优先用现有 codicon/内置 SVG；没有合适的就先用文字 badge，不引入整套 Seti 图标主题。

---

## 6. 详细设计

### 6.1 Explorer

#### 模型与加载

- `ExplorerNode` 懒加载；`loaded=false` 时首次展开调用 `FilesService::list`。
- merge 规则：保留已加载的子树、保留本地新建节点；只替换仍然存在且未修改的节点。
- 错误节点保留，UI 显示重试。
- 排序/过滤/嵌套在模型层计算；UI 只拿扁平化的可见行。

#### 选择与命令

- `BTreeSet<String>` + `anchor`；Shift 范围选择基于扁平可见行。
- 右键保证目标在当前选择内；菜单根据 `CommandContext` 使能。
- 键盘：F2、Delete、Shift+Delete、Ctrl+X/C/V、Ctrl+Z、Enter、方向键、Home/End。
- 多选时菜单显示数量；批量操作传 `Vec<String>`。

#### 文件操作

- `FilesService` 统一实现 create/rename/delete/copy/move；本地/远程分派。
- 名称校验复用 `cob_fs::validate_name`，增加 Windows 保留名/尾随点/空格规则。
- 删除默认走 trash；失败时提示永久删除；undo 栈记录 inverse operation。
- 复制/粘贴用 `incrementalNaming`（simple/smart/disabled）；移动冲突提示覆盖。
- 拖放：内部移动/复制；外部导入；禁止自身/后代；悬停自动展开。
- undo 栈只记录文件操作，不与文本 undo 混用；确认策略可配置。

#### 装饰与 Open Editors

- `GitService` 提供 `HashMap<path, Decoration>`；Explorer 聚合到目录（颜色/计数，不一定显示 badge）。
- Open Editors 列出 `EditorState.open`，显示 dirty 点；支持 Close、Close All、Save、Save All；点击定位。
- 当前编辑器文件可自动 reveal（`auto_reveal`），受 `autoRevealExclude` 限制。

#### watcher 与刷新

- 本地 `notify` 监听 workspace root；忽略 `.git` 内部（除 index/HEAD 触发 Git 刷新）和配置的 ignore 目录。
- 事件合并 300ms；只刷新受影响的已加载节点；保留展开/选择/滚动。
- 远程没有 watcher：在获得焦点、操作后、tab 切换时刷新；可选每 5s 轮询可见目录。
- 窗口获得焦点时强制刷新一次。

#### 性能

- 将可见树扁平化成 `Vec<Row>`；只渲染视口 + overscan。
- 大目录分页/截断时明确显示 `truncated`，不要静默。
- 文件图标/装饰缓存，避免每帧查 Git map。

### 6.2 编辑器

#### 目标状态

CobDeck 不重写 Monaco，只复刻“文件编辑工作流”：

- `EditorState` 按 workspace 保存：`open: Vec<OpenFile>`、`mru`、`active`、`preview`、`sticky`。
- `OpenFile` 增加：
  - `saved_text`（已落盘内容）、`version`、`saved_version`（dirty 判定）
  - `preview: bool`、`eol: Eol`、`encoding: Encoding`
  - `external_change: Option<ExternalChange>`
  - `remote_etag: Option<String>`
  - 现有 `remote / diff / image / markdown / undo / redo / cursor` 保留。
- 打开文件按 `(backend, path)` 去重；同一相对路径的本地和远程文件不能互相覆盖（现有 bug：只按 `path` 去重，需要加 backend 维度）。
- 切换 workspace 时保存 `EditorState`，切回时恢复 open/active；启动时从 `workspace-state.json` 恢复（可选 hot exit backup）。

#### 打开 / 关闭 / preview

- 单击文件默认打开 **preview**（斜体 tab），再次单击或双击 pin；`editor.preview_tabs` 可关。
- 新 preview 替换旧 preview；dirty 自动 pin。
- 关闭 active 跳到 MRU 下一项；`Ctrl+W` 关闭当前；`Ctrl+Shift+T` 重开最近关闭。
- `Ctrl+Tab` / `Ctrl+Shift+Tab` 按 MRU 切换；`Ctrl+PageDown/PageUp` 按顺序切换。
- Open Editors 与 tab 共享同一模型；关闭/保存全部。

#### dirty / 保存

- dirty = `version != saved_version`，不是简单布尔；undo 回到保存版本自动清除 dirty。
- 保存串行化：同一文件同一时间只允许一个写盘任务；保存期间继续输入不覆盖新内容；按 version 决定是否清 dirty。
- 本地：`LocalFs::write_file(expected_etag)`；冲突弹 Reload / Force / Compare。
- 远程：`RemoteFs` 增加 `stat` + `write_file_checked(etag/mtime/size)`；冲突行为与本地一致；没有 precondition 时至少做 read-before-write 校验。
- 关闭 dirty 文件：Save / Don't Save / Cancel；保存失败保留。
- 自动保存：`off | after_delay | on_focus_change | on_window_change`；默认保持 CobDeck 现有 `after_delay 350ms`（与 VS Code 桌面默认 off 不同，作为产品选择记录在设置说明中）。
- Hot exit：退出/切换 workspace 时把 dirty buffer 写入 `backups/`，含 path、backend、etag、version、EOL；下次恢复为 dirty。冲突或文件已删除时标记 orphan。

#### 外部修改 / 编码 / EOL

- watcher 发现文件变化：
  - 非 dirty → 自动 reload，更新 `saved_text/etag`。
  - dirty → 标记 `external_change`，显示 Reload / Keep / Compare；不自动覆盖。
  - 文件删除 → orphan，不自动关闭；`editor.close_on_file_delete` 可关。
- 编码：至少检测 UTF-8 BOM、UTF-16LE/BE、CRLF/LF；默认 UTF-8；`files.encoding` / `files.eol` 可配。
- 保存时保留原 EOL/BOM，除非用户显式切换；不再无条件 `\r\n -> \n -> LF`。
- 二进制/图片保持只读；diff 的左侧只读，右侧按现有逻辑可编辑。

#### Find / Replace

- `FindState` 增加：`regex`、`preserve_case`、`find_in_selection`、`match_count`、`history`。
- 选项：Aa / ab / .* / AB；`Ctrl+F`、`Ctrl+H`；Enter/Shift+Enter、F3/Shift+F3；`Ctrl+Alt+Enter` Replace All。
- 匹配上限（例如 20000）与 “N+” 显示；正则错误显示在输入框内，不阻塞输入。
- Replace One 仅当 selection 覆盖匹配时替换；Replace All 收集所有范围，作为一个 undo 单元。
- preserve case 支持 `$1..$99`、`\n/\t`、`\u/\l/\U/\L`。
- 历史按 workspace 持久化；查找/替换输入不因切换 tab 丢失（可选）。
- 编辑器 tab 的 dirty 变化要刷新 Open Editors 和 Git 装饰。

#### Resolver

- 用 `(glob, priority, editor_kind)` 表：
  - 文本：`*`（builtin）
  - 图片：png/jpg/gif/webp/svg → image viewer
  - Markdown：`*.md` → text editor + preview toggle
  - diff：Git diff input → side-by-side diff
  - 二进制：只读 placeholder
- 用户可在命令面板 “Reopen With” 选择；不必复刻扩展注册系统。

#### 验收

- 切换 workspace 后 open editors/active 恢复；同路径本地/远程文件不互相覆盖。
- 本地/远程保存冲突检测一致；保存中继续输入不会被覆盖。
- 干净文件外部修改自动 reload；dirty 文件弹冲突；删除后 orphan。
- CRLF/BOM 不被静默改写。
- Replace All 一次 undo；regex/preserve case 正确。
- Open Editors 的 dirty 与编辑器一致。

### 6.3 搜索

#### UI

- 右侧栏新增 `SEARCH` 视图（与 FILES/GIT 并列）。
- 顶部：搜索框左侧的 `▸` / `▾` 展开替换行（与 VS Code 一致，替换不再单设按钮）；右侧 Aa / ab / .* / AB 四个 toggle 和 `⋯` 详情；include/exclude 详情。搜索历史不作为独立 UI 展示。
- 状态：Idle / Searching / Slow（2s 后显示 Cancel）；结果计数 “N results in M files”；limit/truncated 提示；错误显示在输入框下方。
- 结果树：folder → file → match；file 行显示路径和计数；match 行显示行号 + 高亮预览；支持 tree/list、全部展开/折叠。
- 点击结果打开文件并定位到 line/column；F4/Shift+F4 下一个/上一个；Enter 打开；Esc 清除。
- 替换模式：replace one / replace file / replace all，带确认和进度；替换后保持结果一致。

#### 查询模型

`cob-search` 从“一个函数”升级为“查询 + 执行 + 结果”：

```rust
pub struct SearchQuery {
    pub pattern: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub preserve_case: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub use_gitignore: bool,
    pub context_lines: usize,
    pub max_results: usize,
    pub max_files: usize,
    pub timeout_ms: u64,
}

pub struct SearchFileResult {
    pub path: String,
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
}

pub struct SearchMatch {
    pub line: usize,
    pub column: usize,
    pub preview: String,
    pub match_start: usize,
    pub match_len: usize,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}
```

- include/exclude 用 `globset`；`.gitignore` 用 `ignore` crate；保留现有硬编码 ignore 目录作为默认。
- 默认继承 `files.exclude` + `search.exclude`；关闭 “use exclude/ignore” 时仍保留 `files.exclude`（与 VS Code 一致）。
- literal 与 regex 都走 `regex` crate；whole word 用 `\b` 边界；smart case 可选。
- 打开且 dirty 的编辑器内容优先于磁盘结果（同步覆盖）。
- 跳过二进制、超大文件、隐藏文件（可配）、符号链接（可配）。
- 结果按文件分组；文件内按行/列排序；超过 max_results 标记 truncated。

#### 执行与取消

- 后台 worker；流式返回批次；generation 丢弃旧结果。
- 200–300ms search-on-type 防抖；新查询取消旧查询；2s 后进入 Slow 状态，可 Cancel。
- 本地遍历 workspace root；远程用 `grep -RInE` / `grep -F` + `find`，带 include/exclude 参数；无法用 grep 的选项降级或改为 SFTP 遍历。
- 结果只更新受影响文件；编辑器内容变化后 250ms 重算该文件。

#### 替换

- 单 match / 单文件 / 全部；preserve case；正则捕获 `$1..$99`。
- 本地：批量 `LocalFs::write_file`（带 etag）；远程：逐个 SFTP 读-替换-写（没有远程 sed）。
- 已打开文件替换后保存并更新编辑器；undo 走编辑器 undo 栈；Replace All 是一个 undo 单元。
- 只读/二进制文件跳过；删除/重命名中的文件给出错误并继续其他文件。

#### 历史与持久化

- 搜索、替换、include、exclude 四类历史，按 workspace 存 `workspace-state.json`。
- 视图模式、include/exclude、toggle 状态持久化；搜索输入可选保留。

#### 暂不做

- Search Editor（`.code-search`）、context lines 文档、AI/semantic、notebook、扩展搜索 provider。（Search Editor 于 2026-10-31 决定不做。）
- `%` 轻量内容搜索可继续用现有命令面板 `?` 代替。

#### 验收

- 大小写/整词/正则、include/exclude、`.gitignore`、context lines 生效。
- 结果按文件分组；点击跳转行/列；F4 导航；取消/limit 正确。
- Replace All 可一次 undo；preserve case 正确；远程行为一致或明确降级。
- dirty 编辑器内容能覆盖磁盘结果。

### 6.4 SCM / Git

#### 模型

- `GitService::snapshot()` 把 `GitStatus` 转成 `ScmSnapshot`：
  - 先 merge（冲突 XY），再 index（X），再 workingTree（Y），最后 untracked。
  - `git.untrackedChanges` 决定 untracked 进 Changes 还是独立 section。
  - 每组资源带 `code`、`decoration`、`open_mode`。
- `ScmViewState` 保存选择、折叠 section、排序、过滤；不直接持有 Git 进程。

#### 视图

- 顶部：branch + ahead/behind + `⋯` 操作菜单（fetch / pull / push / stash）+ refresh。
- 提交输入：placeholder 带 branch；校验；Ctrl+Enter；历史。
- Action Button：Commit → Publish → Sync 优先级。
- Sections：Merge/Staged/Changes/Untracked；计数；空组按 `hide_when_empty`。
- 资源行：badge/颜色/删除线 + 文件名 + inline stage/unstage/discard；右键菜单。
- 多选：文件/文件夹/整组/全部；操作后清空选择并刷新。
- 空状态/错误/超时：明确显示，不吞错误。

#### 操作

- stage/unstage/discard 走 `cob-git` 现有 API；文件夹展开成资源列表。
- 提交前：保存 dirty 文件（可提示）；校验消息；smart commit；提交后 post-commit。
- 分支：列出 local/remote、upstream、ahead/behind；切换/创建/删除。
- Sync：fetch/pull/push；冲突时进入 Merge section，提供打开/接受 ours/theirs 的最小动作（完整 merge editor 后置）。
- Quick Diff：从 HEAD/index 取原始内容，复用 `FileDiff` 计算；gutter 标记；点击打开 diff；可 stage/revert hunk。

#### 刷新

- 操作后立即刷新；保存后 debounce 250ms 刷新；watcher 检测 `.git/index`/HEAD 和工作区变化。
- 本地 Git 移到后台线程；generation 丢弃旧结果；远程沿用现有 generation。
- 刷新时保留展开/选择；如果资源消失，清理选择并关闭 stale diff。

### 6.5 横切

- 本地/远程：所有功能先做本地，再按同一模型接远程；远程不支持的 watcher/trash 明确降级。
- 性能：列表虚拟化、装饰缓存、搜索/Git 后台化、debounce。
- 键盘：按 `FocusArea` 路由；终端聚焦时保留现有裸 Ctrl 规则。
- 错误：每个面板独立错误槽；不要把成功输出写进 error。
- 测试：模型纯单测 + 临时目录/Git 仓库集成 + SSH/SFTP e2e + UI 冒烟。

---

## 7. 实施计划

| 阶段 | 内容 | 依赖 | 规模/风险 |
| --- | --- | --- | --- |
| Phase 0 | 地基：FilesService、watcher、GitService 异步化、拆分 app.rs、workspace-state | 无 | L / 高（回归面广） |
| Phase 1 | Explorer：多选、内联操作、trash/undo、复制剪切粘贴、DnD、装饰、Open Editors、虚拟化、`.gitignore` | Phase 0 | L / 中 |
| Phase 2 | SCM/Git：四组、多选、菜单、提交输入/Action Button、branch/sync、quick diff | Phase 0/1 | M-L / 中 |
| Phase 3 | Search：独立 SEARCH 视图、选项、include/exclude、分组、替换、历史、远程 | Phase 0 | M / 中 |
| Phase 4 | Editor 深度：按 workspace 恢复、hot exit、外部修改、编码/EOL、regex/preserve case、preview tab | Phase 1 | M-L / 中 |
| Phase 5 | 高级：selection stage、amend/signoff、merge editor、stash、多仓库、文件嵌套 | Phase 2-4 | L / 高 |

> 顺序说明：Explorer/Editor 是 SCM 装饰和 Open Editors 的基础；Search 相对独立，可与 SCM 并行。每阶段结束都可独立发版/验收。

### 7.1 当前进度（2026-10-28）

- [x] 分析 VS Code 1.143.1 的 Explorer / Editor / Search / SCM 源码（source map + 同 commit GitHub 源码 + REA 产物证据）。
- [x] 本设计文档。
- [x] `crates/cob-scm` 纯视图模型：四组、untracked 模式、open mode、Action Button、按 section 隔离的多选、刷新后保留选择；7 个单测通过。
- [x] `cob-scm` 接入 GIT 面板：按 Merge / Staged / Changes / Untracked 渲染、section 计数、折叠、按 section 的 stage/unstage 全量动作；默认 `untracked=mixed`（与 VS Code 默认一致，Untracked 组为空时隐藏）。
- [x] 编辑器保存成功后 debounce 250ms 刷新 Git 状态（本地/远程都接）。
- [x] `cargo build -p cobdeck` 通过；`cargo test -p cobdeck` 59/59 通过（`cob-git` 17、`cob-scm` 9 也通过）。
- [x] GIT 多选：plain click 选中并打开 diff，Ctrl/Cmd+click 切换，Shift+click 按 section 顺序范围选择；选中行高亮。
- [x] GIT 右键菜单：Open changes / Open file / Stage 或 Unstage（作用于当前选择）/ Discard（单文件）/ Refresh。
- [x] 按 section 精确 stage/unstage：Merge/Changes/Untracked 只操作本组资源，Staged 只取消本组；未跟踪默认仍 mixed。
- [x] 保存触发的本地 `git status` 移到后台线程，generation 丢弃旧结果；操作触发的刷新仍保持同步以保证 diff 立即对齐。
- [x] `crates/cob-explorer` 纯模型：懒加载树、排序（default/mixed/files-first/type/modified）、过滤并强制展开匹配祖先、可见行扁平化、多选/范围选择、装饰、`merge_children`/`merge_roots` 保留展开状态、insert/remove、undo 元数据与批量 undo；11 个单测通过。
- [x] 本地 FILES 树切到 `cob-explorer`：懒加载、展开/折叠、Ctrl/Cmd 多选、Shift 范围选择、右键菜单沿用原文件操作；`merge_roots` 保留展开状态。
- [x] 本地文件 watcher：`notify` 8.2.1 递归监听 workspace，200ms 合并事件；按父目录 `merge_children` 增量刷新，忽略 `.git`/`node_modules`/`target` 等目录；工作区切换重建 watcher；外部变化同时触发 debounced Git 刷新。
- [x] 远程 FILES 树切到同一 `cob-explorer` 模型：`RemoteNode`/`find_remote_node_mut` 已移除；远程展开/折叠、Ctrl/Cmd 多选、Shift 范围选择、右键菜单与本地一致；`RemoteTreeState` 只保留 loading/generation/root。
- [x] `cargo build -p cobdeck` 通过；`cargo test -p cob-explorer` 12/12、`cargo test -p cob-fs` 12/12、`cargo test -p cob-search` 7/7、`cargo test -p cobdeck` 66/66 通过。
- [x] `LocalFs::copy`：递归复制文件/目录，拒绝复制到自身子树和目标已存在。
- [x] FILES 复制/剪切/粘贴：
  - 右键 Copy / Cut / Paste，作用于本地或远程当前选择（支持多选）。
  - 本地复制递归目录；剪切用 `rename`，同目录剪切为 no-op。
  - 远程复制文件走 SFTP read/write；远程目录复制明确报错；远程剪切用 `rename`。
  - 冲突自动生成 `name copy.ext` / `name copy 2.ext`；复制保留剪贴板，剪切成功后清空。
  - 粘贴后刷新目标/源目录；粘贴目标来自右键行（文件取父目录，目录取自身）。
- [x] 本地删除走系统回收站；Windows 用 `SHFileOperationW` + `FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION`，Shell 不弹任何框——确认只有 CobDeck 自己那一次。能否回收由 `LocalFs::can_recycle` 预先判断（探测 `$Recycle.Bin\<SID>` 是否可写）：可回收时对话框承诺“移到回收站”，进程用不了回收站时（如 Low 完整性沙箱）对话框改为提示“永久删除且无法撤销”，`delete_to_trash` 返回 `Recycled` / `Permanent`，只有前者才记 `Ctrl+Z` 撤销。删除在工作线程执行，不再阻塞 GPUI。`SHFileOperationW` 不接受 verbatim `\\?\` 路径，超过 `MAX_PATH` 的路径会报错并保留文件（系统未开启长路径时 Rust 本身也无法访问）。远程删除仍是永久删除，确认框文案区分；`LocalFs::delete_to_trash` 不跟随最终 symlink。
- [x] GIT 面板修复：`git status` 加 `--untracked-files=all`，`node_modules/.hunk` 这类嵌套未跟踪文件会单独列出；树行名称对尾随 `/` 做防护，不再出现空名称。
- [x] FILES 内联新建/重命名：
  - 右键 New file / New folder / Rename 不再打开路径弹窗；名称输入框直接嵌在树行里，缩进反映父目录。
  - Enter 提交、Esc 取消、点击其他行提交；`TextField::compact()` 让输入框适配 24px 行高。
  - IME 组合输入期间 Enter/Escape 交给输入法，不会误提交拼音候选。
  - 名称校验与 `LocalFs` 共用 `validate_name`；成功新建文件后直接打开编辑器。
  - FILES 树获得焦点后支持 F2 重命名、Delete 打开确认框、Ctrl/Cmd+A 全选可见行、Ctrl/Cmd+C/X/V 复制/剪切/粘贴；删除确认框支持 Enter 确认、Esc 取消。
- [x] FILES 顶部新增 OPEN EDITORS：按打开顺序列出文件，显示 dirty 圆点、错误标记和 dim 父目录；点击切换编辑器，`×` 关闭（dirty 文件沿用保存确认），整组可折叠。
- [x] FILES 目录 Git 装饰：目录行聚合其下文件的 Git 状态（冲突 > 删除 > 修改 > 重命名 > 复制 > 新增 > 类型变更），`src` 不会匹配 `src2`；文件行仍显示精确状态。
- [x] 本地文件操作 undo：新建/重命名/复制/移动/删除写入 `cob-explorer::UndoStack`，FILES 聚焦时 Ctrl/Cmd+Z 撤销；多文件粘贴/拖入作为一个 `FileUndo::Batch` 步骤。重命名目录会同步更新其下已打开编辑器的路径。
- [x] 回收站恢复：`LocalFs::restore_from_trash` 在 Windows 直接解析 `$Recycle.Bin` 的 `$I` 元数据（原路径、删除时间、对应 `$R` 负载），不依赖交互式 Shell 枚举；freedesktop 使用 `trash::os_limited`。删除操作现在可 Ctrl+Z 撤销。macOS 没有 restore API，返回明确的不支持错误。
- [x] 远程增量刷新：新建/重命名/删除/上传/粘贴/拖入后只刷新受影响的父目录，不再清空并重载根树；远程仍没有 watcher。
- [x] FILES 树内拖放：拖动选中行（多选时整组）到目录/文件/根标题；默认移动，Ctrl/Cmd 复制；文件拖到文件时目标是其父目录；拖到文件夹自动展开；复用粘贴管线，因此本地拖放也进入 undo。同名移动报错，复制自动生成 `name copy`。
- [x] FILES 虚拟化：本地/远程树改为 GPUI `uniform_list`，只渲染可见行，固定 24px 行高；Open Editors、内联新建行和树的滚动位置由 `UniformListScrollHandle` 保持。内联错误改在列表下方状态行显示。
- [x] `.gitignore` 与 exclude：FILES 列表默认显示被忽略的条目，只有右键菜单勾选「排除 Git 忽略的文件」（`explorer.exclude_gitignore`，对齐 VS Code `explorer.excludeGitIgnore`）时才用 `ignore` crate 的 gitignore/`.git/info/exclude` 规则过滤（本地与远程列表一致）；`LocalFs::find` 和 `cob-search` 始终读取忽略文件；设置新增 `exclude`（gitignore 语法，逗号分隔），Settings → 通用 → FILES EXCLUDE 可应用，修改后重载树并清空搜索。
- [x] 内容搜索选项：大小写、整词、正则；本地、远程 grep 命令都会带上对应 flag。改动选项会重新发起搜索。
- [x] 内容搜索替换：Replace（按选中命中，校验绝对 byte range 防过期）与 Replace All（本地遍历，尊重 gitignore/exclude）；写入后重载非 dirty 编辑器、刷新目录、触发 Git 刷新并重新搜索。远程替换明确降级为提示。
- [x] 编辑器 find 增加正则模式（`.*` 按钮）；无效正则视为无匹配。
- [x] 行尾保持：打开文件时统计 CRLF/LF，Enter 按文档主流行尾插入；避免在 CRLF 文件里混入裸 LF（保存仍原样保留文本）。
- [x] FilesService：统一 Local/Remote 的 list/stat/read/write 与文件操作。2026-11-04：`apps/desktop/src/fs_service.rs` 已提供 `FilesService` 枚举 + `FsReply`，FILES 单树/单渲染、编辑器打开/保存/重载与内联新建/重命名/删除已迁移。2026-11-05：搜索/替换引擎、Quick Open 名称搜索、复制/移动、上传与工作区恢复读取已迁移；同日收尾下载、reveal、文件 undo 与 diff 远端读取（`download` / `trash` / `read_raw`），仅剩 diff 在活动 pane 尚无 SFTP 句柄时用 `RemoteFs::connect` 建通道的兜底。
- [x] `app.rs` 拆分（2026-10-30 完成：`app.rs` 降为约 4k 行外壳，功能模块移到 `apps/desktop/src/app/`）。
- [x] Settings 分组：`explorer.*`、`editor.*`、`search.*`、`scm.*`，全部带 serde 默认与 clamp，旧 `settings.json` 可直接加载；Settings → General 暴露常用开关。
- [x] `cob-fs`：`stat`、`TextEncoding`（UTF-8/BOM/UTF-16LE/BE）、`LineEnding`（LF/CRLF/CR）、`write_file_encoded`；`cob-remote` 同步补齐编码/EOL、etag 写前置校验、递归 `copy`、递归 `delete`、`stat` 与 settings exclude。
- [x] SCM：smart commit、amend/signoff、消息校验、分支创建/删除/publish、ours/theirs 冲突解决、stash 列表/apply/pop/drop、点击储藏行查看其完整 diff（2026-10-31）、未跟踪文件丢弃到回收站；`GitStatus` 增加 upstream 与 merge/rebase/cherry-pick 状态。Action Button 曾按 VS Code 实现，2026-10-30 按产品决定移除（与提交按钮重复），Sync / Publish / Continue 并入提交下拉菜单。
- [x] Quick Diff：编辑器 gutter 标记 added/modified/deleted，点击标记打开 diff。
- [x] SEARCH 独立视图：Aa/ab/.*/AB、include/exclude、multiline、context lines、maxResults、分组/折叠、F4 导航、历史、Replace/Replace All 与一步撤销。
- [x] 远程搜索替换：SFTP 逐文件读改写，带 etag 校验；远程 context lines 明确降级。
- [x] Editor：hot exit、编码/BOM/EOL 保留、preview tab、外部修改检测与 orphan、按 workspace 恢复、find preserve case/regex capture。
- [x] FILES：排序/过滤/隐藏文件 UI、Reveal、移动同名冲突（覆盖/取消/保留两者）、远程目录复制/递归删除、窗口焦点刷新。
- [x] 2026-10-29：GIT 变更列表 `uniform_list` 虚拟化 + 行模型按 revision 缓存；编辑器分界线拖动提升到根视图并固定 panel 宽度；所有 modal/右键菜单/全屏编辑器加 `occlude()`，修复点击穿透和输入框失焦；`cargo run -p cobdeck` 增加 `default-run`。
- [x] 2026-10-30：FILES 系统剪贴板（Windows `CF_HDROP`），本地复制可直接粘贴到资源管理器/其他应用。
- [x] 2026-10-30：FILES 文件嵌套与自定义 badge。`explorer.file_nesting` 按 `explorer.file_nesting_patterns`（`${capture}`、逗号分隔子模式、多级嵌套、默认 VS Code 规则）把相关文件收进父文件；`explorer.badges` 用 glob 定义角标文字/颜色（名称或相对路径匹配）。嵌套组可折叠，过滤、Reveal 与 `Ctrl+A` 都走同一份可见行投影，树本身仍是真实文件路径。
- [x] 2026-10-30：Git 装饰收口。冲突改为 `!`（未跟踪仍是 `U`），`GitFile.kind` 区分 untracked / conflict / ignored；FILES badge 悬停显示状态、已暂存/未暂存、重命名来源和路径；目录聚合按 `! > D > M > T > R > C > A > U > I` 取最严重状态，颜色向面板混合表示继承状态，tooltip 列出各状态计数。
- [x] 2026-10-30：Worktree 与 Timeline 曾按 VS Code 对齐实现，同日按产品决定移除（PRD 只要求 Git 变更与暂存/提交）；GIT 面板现在只保留变更/暂存、提交、分支和提交历史。
- [x] 2026-10-30 渲染性能（P6）：普通编辑器、diff、SEARCH 结果都改为扁平行模型 + `uniform_list`，只构建可见行；编辑器行索引按 `(path, version)` 缓存；`app.rs` 机械拆分为 `src/app/` 下的功能模块。
- [x] 2026-10-31 A5 GUI 冒烟：FILES 虚拟化拖放（树内移动、拖到终端插入路径）、内联新建的 IME 组合输入（拼音候选提交为中文文件名）、SEARCH Replace All 与撤销、Open Editors（计数/切换/dirty/保存）、目录 Git 装饰与 tooltip 均通过真实窗口验证。
- [x] 2026-10-31 修复 Replace All 崩溃：替换后重载已打开文件时 `OpenFile` 从 version 0 重新开始，虚拟化编辑器仍用旧文本的行索引切片，越界 panic。`EditorLineIndex` 现在记录原文本字节长度，`fits()` 拒绝不匹配的缓冲；重载/外部修改/切换 workspace 时清空缓存，并有单测覆盖缩短和变长的重载。
- [x] 2026-10-31 大文件/长行/图片边界：编辑器行上限 100,000 行并在超出时显示“仅显示前 N / M 行”；单行裁切到 4,000 列并加省略号；图片查看器在解码前探测 PNG/JPEG/GIF/BMP/WEBP 头部，超过 3,200 万像素或 32 MB 时拒绝预览。
- [x] 2026-10-31 diff 撤销与错误恢复：hunk 还原记录前向 patch，头部 **撤销还原** 与 `Ctrl+Z` 可在本地/远程、工作区/暂存区四条路径上恢复；还原失败的错误横幅提供 **重新加载**，`git apply` 过期/冲突错误有统一提示；重建 diff 失败不再让 tab 永久 `busy`；未解决冲突的文件禁止按 hunk 丢弃。还原最后一个 hunk 后 diff 保持“没有文本更改”，撤销仍然可达。
- [x] 2026-10-31 编辑器标签栏：FILES 不再保留 OPEN EDITORS 列表及保存/关闭全部入口；标签右键菜单对齐 VS Code（关闭/关闭其他/关闭右左/关闭已保存/全部关闭/复制路径/复制相对路径/在文件树中显示/固定预览标签），超宽时滚轮横向滚动、最右侧 `▾` 列出已打开文件直接切换。
- [x] 2026-10-31 阶段一决策收口：Search Editor 与 Entity 级渲染隔离**不做**。Entity 隔离不可行的依据：GPUI 0.2.2 在父视图渲染时强制子视图重绘（prepaint 缓存要求 `!window.refreshing`），且子视图通知会把祖先标脏，拆 Entity 无法避免拖动分界线时的整树重建；数据层虚拟化已把每帧构造限制在可见行。
- [x] 2026-11-01 代码评审 P0 修复（详见 [CODE-REVIEW-2026-11-01.md](CODE-REVIEW-2026-11-01.md) §9）：本地/远程保存改为 rename 覆盖而不是先删后改名；本地与 SFTP 的 delete/rename/copy 不再跟随末级符号链接；远程 etag 加入内容哈希（同秒同长度改动可检测），写前置校验带 `force`，冲突横幅 Reload / Force 在本地和远程都可用；远程编辑器保存按 tab id 匹配并有 in-flight 状态，写盘失败不会关闭标签；远程新建文件走 `create_file`，上传/拖放先查重；diff 标签保存保留原编码/行尾/etag；hot exit 覆盖所有本地工作区、原子写、删除工作区时清理备份；远程 SCM 与本地一致（`add -A`、smart commit 只 stage 过滤后的路径、失败保留提交消息、Commit & Push 真正 push）；主题调色板经 `Command::SetPalette` 进入终端单元格；模态统一由 `modal_is_open` 门控快捷键；命令面板默认 `Ctrl+Shift+P`。
- [x] 2026-11-04：真实窗口帧预算基准与自动化冒烟完成（`scripts\smoke.ps1` + `scripts\ui.ps1` + `scripts\bench-fixture.ps1`）；同时修复 SEARCH 面板本地结果被截断为 100 条的缺陷。数据见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md) 的 2026-11-04 条目。
- [x] FilesService 统一门面（S6）：2026-11-05 搜索/替换、Quick Open、复制/移动、上传、恢复读取、下载、reveal、文件 undo 与 diff 远端读取全部迁移。
- [x] 2026-11-06 S7 SFTP 拖拽上传/下载：拖入按悬停目录上传并弹覆盖/跳过确认；拖出把远程内容流式暂存到本地后经 Windows OLE 交给资源管理器；传输条显示进度、支持逐项取消，单文件失败不阻断。实现见 `apps/desktop/src/app/transfers.rs` 与 `drag_out.rs`，细节见 [VSCODE-PARITY-TODO.md](VSCODE-PARITY-TODO.md)。**2026-11-07 产品决定移除整个拖拽传输功能与右键 Download**（Explorer 不接受虚拟文件组，预暂存无法用于大文件；另存为下载仍不稳定/受权限限制）；远程文件只剩编辑器打开/保存。多仓库/多根 workspace、Search Editor、Entity 级渲染隔离已于 2026-10-31 决定不做；回收站、stash 内容查看与大文件/长行/图片边界已完成。

### Phase 0 验收

- 本地/远程 FILES 使用同一模型和渲染路径；切换 workspace 不丢失状态。
- 外部创建/删除文件后 500ms 内树更新，展开/选择保留。
- 本地 `git status` 不阻塞 UI；保存后 Git 状态自动刷新。
- `cargo test --workspace` 全绿。

### Phase 1 验收

- 多选 + 右键 + F2/Delete/Ctrl+A/C/X/V 可用；新建/重命名/复制/移动/删除均可 undo；删除进系统回收站并可还原。
- 树内拖放移动/复制、目标目录自动展开已可用；同名移动暂无确认弹窗。
- Open Editors 显示 dirty；目录 Git 装饰聚合已可用。
- 100k 文件仓库只渲染可见行（`uniform_list`）；仍需用大仓库实测滚动帧率。

### Phase 2 验收

- Merge/Staged/Changes/Untracked 分组与计数正确；空组隐藏符合设置。
- 文件/文件夹/整组/全部 stage/unstage/discard 正确；多选一致。
- 提交输入校验、Ctrl+Enter、提交下拉（Commit & Push / Sync / Publish / Continue）可用。
- Quick Diff 在编辑器 gutter 显示，点击标记可打开 diff。
- 分支创建/删除、publish、sync 可用；Merge 组支持 ours/theirs 与标记解决。

### Phase 3 验收

- 大小写/整词/正则、`.gitignore`、settings exclude、search-specific include/exclude、context lines/multiline/maxResults 已生效。
- 点击跳转行/列、取消/限额、结果按文件分组/折叠、F4/Shift+F4 可用。
- Replace / Replace All 本地与远程可用；Replace All 可一步撤销；远程 context lines 明确降级。

### Phase 4 验收

- 切换 workspace 后 open editors/active file/光标恢复。
- 本地/远程保存冲突检测一致；hot exit 恢复 dirty buffer。
- CRLF/BOM/UTF-16 在保存时保持；find regex、preserve case 与 regex capture 替换可用。
- 外部修改：干净文件自动 reload，dirty 文件显示冲突操作，删除后 orphan。

---

## 8. 测试策略

| 层 | 内容 | 命令 |
| --- | --- | --- |
| 纯模型 | Explorer 排序/过滤/选择；SCM 分组/计数/action button；Search query/glob；Editor dirty/version | `cargo test -p cob-explorer -p cob-scm -p cob-search` |
| 本地集成 | 临时目录文件操作、trash/undo、watcher；临时 Git 仓库 status/stage/commit | `cargo test -p cob-fs -p cob-git` |
| 远程 e2e | SSH/SFTP 文件操作、远程 Git、远程搜索 | `cargo test -p cob-ssh --test ssh_e2e`、`cargo test -p cob-remote --test sftp_e2e` |
| UI 冒烟 | Windows 实际窗口：FILES/SEARCH/GIT、DnD、diff | 手工 + 截图 |
| 性能 | 大仓库展开/滚动；搜索取消；Git status 大仓库 | 基准脚本/手工 |

---

## 9. 风险与开放问题

1. **GPUI 列表虚拟化**：需要确认 0.2.2 是否有 `uniform_list`/虚拟列表；没有则手动实现视口渲染。
2. **远程 watcher**：SFTP 没有 inotify；只能轮询/焦点刷新，必须明确“最终一致”而不是实时。
3. **远程 etag**：需要在 `RemoteFs` 增加 `stat` + write precondition（mtime/size/hash）；SFTP 的 mtime 精度/时区要验证。
4. **trash**：Windows 直接解析 `$Recycle.Bin` 的 `$I`/`$R` 还原（已验证可从系统回收站恢复 PowerShell 删除的条目）；freedesktop 使用 `trash` crate 的 `os_limited::list/restore_all`；macOS 没有 restore API；远程没有回收站，只能永久删除 + 确认。
5. **系统文件剪贴板**：Windows CF_HDROP 复杂；v1 先做内部剪贴板 + Copy Path，OS 粘贴后置。
6. **编码/EOL**：当前读取会 `\r\n -> \n`，写回 LF；改为保留 EOL/BOM 是行为变化，需要测试。
7. **自动保存默认**：CobDeck 现在 350ms 自动保存；VS Code 桌面默认关闭。建议保留 350ms 默认，仅提供开关，避免用户感知突变。
8. **Preview tab**：VS Code 单击预览、双击固定；CobDeck 当前单击即固定。建议后置为可选设置。
9. **Merge editor**：完整三栏合并是独立大项目；v1 只做冲突分组 + 打开文件/接受 ours/theirs。
10. **多仓库/多根**：`WorkspaceSet` 目前一个 workspace 一个 root；多仓库需要先扩展 workspace 模型。2026-10-31 产品决定不做——单根 workspace 就是 PRD 的工作单位。
11. **搜索实现**：继续用 `regex` + 自研遍历，还是引入 `ignore`/`globset`/`grep-searcher`？建议引入 `ignore` + `globset` 处理 exclude/.gitignore，保留 `regex` 匹配，不依赖 ripgrep 二进制。
12. **app.rs 拆分风险**：先机械移动、保持行为不变，再改逻辑；每步编译+测试。

---

## 10. 附录

### 10.1 分析产物

- 安装版本：`D:\NiceTools\Microsoft VS Code\e646868227\resources\app\product.json`（1.143.1）
- Workbench source map：`https://main.vscode-cdn.net/sourcemaps/e646868227c3e3a9e3f24277c8c7220be42c0be7/core/vs/workbench/workbench.desktop.main.js.map`
- 还原源码：`.scratch/vscode-1.143.1/src/`
- Git 扩展源码（同 commit，MIT）：`.scratch/vscode-1.143.1/git-src/`
- `.scratch/` 已被 gitignore，可删除。

#### REA Evidence（2026-10-28）

REA MCP 在本次会话中已恢复可用；`binary_session` 返回 `open:false`，provider 能力正常。对安装产物的分析记录：

| Evidence | 内容 | 关键结论 |
| --- | --- | --- |
| `ev_9dcbc57b9d90545544c77d89fc1239dbeafb4f4ae991b3ae9a13d270acc06ae2` | `analyze_javascript_application`，源选择 `extensions/git/package.json`、`package.nls.json`、`dist/main.js`；artifact root SHA-256 `e00a3b93…` | `git` 扩展 10.0.0；`main=./dist/main`；1002 findings；JS 语法完整、语义图部分（minified bundle，20k node/unknown 上限）；Graph 不证明运行时执行 |
| `ev_2502ca41158a2eef7fc5a6987cb4b44d25f0967b4aea41107bd2aebefbca0d13` | `trace_application_feature` seed `"workbench.view.scm"` | 命中 Git 扩展源码中的 `commands.executeCommand("workbench.view.scm")`，source range 位于 `dist/main.js` 第 117/119 行附近；属于静态引用，不证明运行时执行 |
| `ev_be496003f2943d053435ea63aa7ded93c82af3e7184f796325c172eb13d6b8fb` | `javascript-facts`，`extensions/git/dist/main.js`，`reference_kind/expression/resolution` | 观察到 `l10n.t("Current")`、`commands.executeCommand("workbench.view.scm")`、`workspace.getConfiguration("git", …)` 等引用；共 1004 条引用事实，语义图部分 |
| `ev_e430234b6a1d1a46e32a1bfbbca1d5054e33e1460420fa96cb4cf81e86931949` | `analyze_javascript_application`，源选择 `out/vs/workbench/workbench.desktop.main.js`（21,153,550 bytes） | **600s 单源超时**；partial：5,324,749 AST nodes、2,895 findings、2,897 reference facts、0 modules；语义图 partial。说明 21MB minified bundle 不适合在单次 REA 预算内完整语义分析 |
| `ev_eb12cba5f84dd9d343089f6dbcbd95c85f7ce131b5cdb61f42210b01c1745d17` | partial workbench `javascript-facts` | 引用事实以 `require:` 表达式为主，未保留 Explorer/SCM 的命令注册字符串；不能据此证明功能不存在 |

REA 的限制（按工具返回）：bundle 是 minified 输出，语义图 partial；模块/引用覆盖不完整；未执行 JS；不能从 no-match 推断功能不存在。workbench bundle 的分析在 600s 超时，因此本设计对 Explorer/SCM **内部实现**的主要证据仍是官方 source map 还原的原始 TypeScript；REA 用于确认安装产物的身份、入口、关键命令字符串和 Git 扩展的 package 结构。

> 如需进一步提高 REA 对 workbench 的覆盖率，下一次应降低 `max_semantic_nodes_per_file` / `max_semantic_unknowns_per_file`（例如 1000）并增加 `analysis_timeout_ms`，或改用 CLI 在更长预算下运行；不要重复本次未改变参数的调用。

### 10.2 关键源码索引

| 主题 | VS Code 源码 |
| --- | --- |
| Explorer 模型 | `contrib/files/common/explorerModel.ts` |
| Explorer 服务 | `contrib/files/browser/explorerService.ts` |
| 文件操作 | `contrib/files/browser/fileActions.ts` |
| Explorer 视图 | `contrib/files/browser/views/explorerView.ts` / `explorerViewer.ts` |
| Open Editors | `contrib/files/browser/views/openEditorsView.ts` |
| 文本模型/保存 | `services/textfile/common/textFileEditorModel.ts` |
| SCM 模型 | `contrib/scm/common/scm.ts` |
| SCM 服务 | `contrib/scm/common/scmService.ts` / `browser/scmViewService.ts` |
| SCM 视图 | `contrib/scm/browser/scmViewPane.ts` |
| SCM 输入 | `contrib/scm/browser/scmInput.ts` |
| Quick Diff | `contrib/scm/browser/quickDiff*.ts` |
| Git 扩展 | `extensions/git/src/repository.ts` / `commands.ts` / `actionButton.ts` |
| 搜索 UI | `contrib/search/browser/searchView.ts` / `searchWidget.ts` |
| 搜索模型 | `contrib/search/browser/searchTreeModel/*` |
| 搜索服务 | `services/search/common/*` |
| 编辑器组/tab | `common/editor/editorGroupModel.ts` / `browser/parts/editor/*` |
| 编辑器 find | `editor/contrib/find/browser/*` |

### 10.3 当前 CobDeck 证据索引

| 主题 | 位置 |
| --- | --- |
| FILES/GIT 状态 | `apps/desktop/src/app.rs:1088-1179` |
| FileTreeState | `apps/desktop/src/app.rs:160` |
| 文件操作弹窗 | `apps/desktop/src/app.rs:5101-5270` |
| 自动保存/保存 | `apps/desktop/src/app.rs:6229-6400` |
| find/replace | `apps/desktop/src/app.rs:6438-6618` |
| cob-fs API | `crates/cob-fs/src/lib.rs:161-466` |
| cob-remote API | `crates/cob-remote/src/lib.rs:139-307` |
| cob-git status | `crates/cob-git/src/lib.rs:44-90, 933, 1423-1490` |
| cob-search | `crates/cob-search/src/lib.rs:26-203` |
