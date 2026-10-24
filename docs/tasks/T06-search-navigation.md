# T06 · 全文搜索、编辑器多文件、跳转

- **优先级**：P1（全文搜索）/ P2（编辑器多文件）
- **依赖**：T01 的快照字段不冲突；无硬依赖
- **建议并行**：第二波（会改 `server/api.ts`、`CommandPalette.tsx`、`store.ts`）
- **主要文件**：`server/api.ts`（新增 search 路由）、`server/files.ts`、`src/components/CommandPalette.tsx`、`src/components/EditorPanel.tsx`、`src/components/CodeEditor.tsx`、`src/store.ts`
- **共享文件**：`server/api.ts`、`src/store.ts`、`CommandPalette.tsx`（高风险）

## 背景

当前命令面板只做：

- 文件名搜索（`findFiles`）；
- tab/窗格标题、Agent、命令项；
- 文件树按文件名过滤。

没有工作区内容全文搜索。编辑器一次只打开一个文件/diff，没有编辑器 tab。

## 目标

### P1：内容搜索

1. 新增服务端搜索：
   - 输入关键词，返回 `{ path, line, column, preview, matchStart, matchLength }`；
   - 默认忽略 `.git`、`node_modules`、`dist`、`.hive`、二进制和超过 1 MB 的文件；
   - 限制结果数（例如 100）和总扫描时间（例如 2s）；
   - 大小写敏感/正则作为可选参数，默认固定字符串。
2. 命令面板增加「内容」分组：
   - 输入 `?` 或专用前缀切换为内容搜索，避免每个键都扫全仓库；
   - 结果展示路径、行号和预览；
   - Enter 打开文件并跳到对应行/列。
3. 文件树搜索保持文件名模式，不受影响。
4. 支持取消：输入变化时 abort 旧请求。

### P2：编辑器多文件

5. `store` 从单个 `editor` 扩展为 `editors: EditorTab[] + activeEditorId`，保留 `editor` 兼容层或一次性迁移所有调用点。
6. 编辑器顶部显示打开的文件 tab，可关闭、切换；同一路径只保留一个实例。
7. 未保存状态在 tab 上显示 dot；关闭时复用现有「放弃未保存修改」确认。
8. 全屏、diff、图片/二进制预览仍按当前 tab 工作。

## 不做

- 不做完整 IDE 的符号索引/LSP；
- 不引入 ripgrep 二进制依赖（可以用 Node 扫描，或检测系统 `rg` 作为加速）；
- 不实现搜索结果替换；
- 不实现跨文件全局替换。

## 验收标准

- [x] 搜索 `hive-deck` 能找到 README/代码中的命中并显示行号；
- [x] 默认忽略 `.git`、`node_modules`、`dist`；
- [x] 打开搜索结果跳到正确行（至少滚动到该行并高亮）；
- [x] 空查询、特殊字符、无结果、超大文件都不崩；
- [x] 搜索有结果上限和超时；
- [x] 多文件编辑器可打开 3 个文件、切换、关闭、保留 dirty 状态；
- [x] 关闭 dirty tab 有确认；
- [x] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 实现说明（已完成）

- 服务端新增 `server/search.ts` + `GET /api/fs/search`：复用 `listAllFiles` 的文件清单（git 可用时走 `git ls-files -co`），再显式过滤 `.git/.hg/.svn`、`.hive`、`node_modules`、`dist` 等目录；跳过二进制和 >1 MB 文件；默认上限 100 条（最大 200）、2s 时间预算、最多 5000 个文件；返回 `{ path, line, column, preview, matchStart, matchLength }`，`timedOut` / `truncated` 单独标记。
- 固定字符串模式用 `indexOf`（不解析特殊字符），正则模式服务端编译并返回 `BAD_REGEX`；`now` 可注入，便于测试超时分支。
- 客户端在命令面板输入 `?` 进入内容模式，180ms 防抖 + `AbortController` 取消旧请求；服务端检测到响应提前关闭时通过 `shouldStop` 停止扫描。结果分组为「内容」，回车调用 `openFile(path, {line,column,length})`。
- 编辑器从单个 `editor` 迁移到 `editors: EditorTab[] + activeEditorId`；每个 tab 保存自己的 buffer（`text`）、dirty、滚动跳转目标和 diff 状态，未保存内容切 tab 不丢。
- `CodeEditor` 新增 `reveal` effect：跳到行列、`scrollIntoView({y:'center'})`，用临时 `Decoration.mark` 高亮命中 ~2.4s。
- 新增 `.editor-tabs`、`.palette-search-note`、`.palette-toggle` 等样式；测试见 `server/search.test.ts`（忽略目录/二进制/大文件、特殊字符、正则校验、上限、超时、长行窗口、真实仓库命中）。
- 手工 Playwright：`?hive-deck` 命中、跳转高亮、3 个 tab、dirty buffer 切换保留、关闭确认。

## 测试

- `server/files.test.ts` 或新 `search.test.ts`：忽略目录、二进制、大小上限、特殊字符。
- Playwright：命令面板输入关键词，点击结果，检查编辑器行号。
- 手动：打开 3 个文件，修改其中一个，切换/关闭，确认 dirty 状态。

## 风险

- 扫描大仓库卡住事件循环：用异步流式扫描 + 时间片/上限；不要读整个文件树到内存。
- 搜索结果里的路径必须经过 workspace containment。
- 多文件编辑器会改很多组件；如果时间不够，先交付 P1，P2 单独 commit/PR。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T06-search-navigation.md。
先做 P1 内容搜索：服务端安全扫描、命令面板「内容」分组、跳转到行；P2 编辑器多文件作为可拆分第二阶段。
搜索必须忽略 .git/node_modules/dist/.hive，限制结果数和时间，路径 containment。
不要引入 ripgrep 二进制依赖；可用 Node 扫描，检测到 rg 可选加速。
补测试，运行 typecheck/test/build；P1/P2 分开提交。
```
