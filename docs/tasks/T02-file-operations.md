# T02 · 文件树写操作、上传/下载

- **优先级**：P1
- **依赖**：无
- **建议并行**：第一波，Agent B
- **主要文件**：`server/files.ts`、`server/api.ts`（文件路由）、`src/components/FileTree.tsx`、`src/store.ts`、`src/components/Dialogs.tsx`、`src/styles.css`
- **共享文件**：`server/api.ts`（只加文件路由，不要动 session/Git/settings 段）、`src/store.ts`（新增 action）

## 背景

文件树现在支持：

- 列目录、按文件名搜索；
- 打开文件；
- 插入绝对路径到终端；
- 拖拽文件到终端；
- 复制路径。

但不能新建、重命名、删除、上传、下载文件。对「用浏览器替代本地 IDE」来说这是高频缺口。

## 目标

补齐基础文件管理，并保持路径安全：

1. 新建文件 / 新建目录；
2. 重命名文件/目录；
3. 删除文件/目录（二次确认，危险操作）；
4. 上传文件到当前目录（单文件即可，支持多个更好）；
5. 下载文件（文本/二进制都走流式）；
6. 文件树右键菜单增加这些操作；
7. 操作后刷新对应目录，编辑器打开的文件被重命名/删除时给出提示。

## 安全要求（必须）

- 所有目标路径都做 **workspace realpath containment**，包括不存在的目标路径的父目录；
- 不允许通过符号链接逃逸；删除符号链接本身可以，但不能递归跟随到工作区外；
- 上传大小限制（建议默认 20 MB，可配置），避免内存打满；
- 文件名拒绝 `/`、`\`、`..`、NUL 和 Windows 保留名；
- 删除目录必须显式确认，且拒绝删除工作区根；
- 写文件用临时文件 + rename，避免半写。

## API 建议

```text
POST   /api/files/mkdir       { path }
POST   /api/files/touch       { path }
POST   /api/files/rename      { from, to }
DELETE /api/files             { path, recursive? }
POST   /api/files/upload      multipart 或 raw body + ?path=
GET    /api/files/download?path=
```

- 路由放在 `server/api.ts` 文件段；具体实现放 `server/files.ts`。
- 失败返回明确的 `code`（`BAD_PATH` / `EXISTS` / `NOT_FOUND` / `TOO_LARGE`），不要只返回中文文本。

## 客户端交互

- 文件/目录右键菜单增加「新建文件 / 新建目录 / 重命名 / 删除 / 上传 / 下载」。
- 新建/重命名用轻量输入弹窗，不要用浏览器 `prompt`。
- 删除用现有 `askConfirm`，danger 样式。
- 下载用 `<a download>` 或 fetch blob，注意大文件不要一次性读进内存。
- 上传显示进度/禁用状态；完成后刷新目录并 toast。
- 操作失败保留原状态，不要乐观删除。

## 验收标准

- [ ] 能在任意子目录新建文件/目录；
- [ ] 能重命名文件/目录，树和编辑器标题同步；
- [ ] 能删除文件/空目录/非空目录（确认后）；
- [ ] 能上传一个文件并在树里打开；
- [ ] 能下载文本和二进制文件，内容字节一致；
- [ ] `../`、绝对路径、符号链接逃逸全部被拒绝；
- [ ] 超过大小限制返回 413，不写半截文件；
- [ ] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 测试

- `server/files.test.ts`：
  - 合法新建/重命名/删除；
  - `..`/绝对路径/符号链接逃逸；
  - 已存在目标；
  - 大小限制；
  - 原子写（失败不覆盖旧文件）。
- 手动：在 demo 工作区操作后 `git status` 检查。

## 风险

- 上传/下载容易引入路径穿越和内存问题，先做单文件、流式读写。
- Windows 文件名保留字和大小写不敏感需要测试。
- 与 T06（编辑器多文件）可能同时改 `store.ts`，合并时注意 action 命名。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T02-file-operations.md。
先读 server/files.ts、server/api.ts 的文件路由、src/components/FileTree.tsx 和 store.ts 的 openFile/refresh 逻辑。
补齐 mkdir/touch/rename/delete/upload/download，所有路径做 realpath containment，上传有大小限制，写文件原子化。
客户端用现有 askConfirm 和 toast，不要用 window.prompt。
补 server/files.test.ts，运行 typecheck/test/build，并列出安全边界的手动验证结果。
```
