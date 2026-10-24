# T03 · Git 分支、历史、拉取/推送、hunk 级操作

- **优先级**：P1
- **依赖**：无
- **建议并行**：第一波，Agent C
- **主要文件**：`server/git.ts`、`src/components/GitPanel.tsx`、`src/styles.css`
- **共享文件**：`server/api.ts` 的 Git 路由（只加路由，不动其他段）

## 背景

当前 Git 面板支持：

- `git status --porcelain=v2`；
- 查看 unified diff；
- stage / unstage 整个文件；
- commit；
- discard（恢复已跟踪、删除未跟踪）。

缺少分支、历史、远端同步和 hunk 级操作。复杂任务还是得回终端。

## 目标

按优先级逐步实现：

### P1（本任务必做）

1. 显示当前分支、ahead/behind、最近提交列表（`git log -n 20`）。
2. 分支切换：列出本地分支，`git switch <branch>`；工作区脏时拒绝或提示。
3. 单文件 diff 可选「按 hunk 暂存/取消暂存」：
   - 用 `git diff --unified=0` / `git apply --cached` 实现；
   - 不要解析完整 patch 后自己拼 shell。
4. 刷新/错误处理：Git 命令失败时显示 stderr 摘要，不把整个面板搞崩。

### P2（可选，若时间允许）

5. `git fetch` + `git pull --ff-only`；不能快进时提示用户手动处理。
6. `git push`：只在明确配置了远端时启用；不在服务端保存凭据，依赖 SSH agent/已有 credential helper。
7. 提交历史详情：点击 commit 查看 show diff。

## 不做

- 不做 merge/rebase 交互式编辑器；
- 不做冲突解决三栏 UI（先给明确错误）；
- 不实现 Git 凭据管理；
- 不允许多个 Git 操作并发执行（加互斥锁）。

## 安全与实现约束

- 所有 Git 参数用 argv 数组，不拼 shell；
- 分支名、路径必须校验，不接受 `-` 开头的参数；
- `git apply --cached` 的 patch 来自服务端生成，不直接信任客户端；
- 操作串行化，防止 index lock；
- 输出限制大小，避免大 diff 卡死；
- 远端操作设置超时（例如 60s）。

## 验收标准

- [ ] Git 面板显示当前分支和最近提交；
- [ ] 能切换本地分支，脏工作区有明确阻止提示；
- [ ] 能对单个 hunk 暂存/取消暂存；
- [ ] 能查看某次提交的 diff；
- [ ] fetch/pull 失败时错误可读，不破坏工作区；
- [ ] 不在日志/state 中写入 token 或远端 URL 的凭据；
- [ ] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 测试

- 在临时 git 仓库 fixture 上测：分支切换、脏工作区、hunk 暂存、非法分支名。
- 手动：在 `D:\workspace\hive-deck` 创建测试分支，stage 一个 hunk，切回 master 前恢复工作区。
- 不要把测试分支/提交推到远端。

## 风险

- hunk patch 的 context 偏移容易失败；失败要清理 index lock 并提示。
- 客户端显示与服务器实际分支可能不同步；每次操作后重新拉 status。
- 与 T04 的 API 错误格式可能冲突，先保持现有 `HttpError` 风格。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T03-git-workflow.md。
先读 server/git.ts、server/api.ts 的 Git 路由和 GitPanel.tsx。
实现分支显示/切换、最近提交、单 hunk 暂存；可选 fetch/pull/push（依赖已有远端，不能存凭据）。
所有 Git 参数用 argv 数组，操作串行化，错误要可读。
补临时仓库测试，运行 typecheck/test/build；不要推送测试分支。
```
