# hive-deck 任务索引

这组任务是为多 Agent 并行准备的。每个任务都尽量做到：

- 有独立的业务目标；
- 明确列出主要文件和冲突文件；
- 有可执行的验收标准；
- 能在一个分支/worktree 内完成，不依赖其他任务的未合并代码（有依赖会标出）。

先把 [00-common-context.md](00-common-context.md) 发给每个 Agent，再发对应任务文件。

## 任务列表

| ID | 任务 | 优先级 | 依赖 | 主要文件 | 冲突风险 |
| --- | --- | --- | --- | --- | --- |
| [T01](T01-pty-recovery.md) | PTY 快照持久化与 crash recovery | P0 | 无 | `server/sessions.ts`、`server/state.ts`、`src/components/TerminalPane.tsx` | 低 |
| [T02](T02-file-operations.md) | 文件树写操作、上传/下载 | P1 | 无 | `server/api.ts` 文件段、`src/components/FileTree.tsx`、`src/store.ts` | 中（api） |
| [T03](T03-git-workflow.md) | Git 分支/历史/拉取/推送/hunk | P1 | 无 | `server/git.ts`、`src/components/GitPanel.tsx` | 低 |
| [T04](T04-auth-hardening.md) | token 硬化、限流、安全头 | P0 | 无 | `server/api.ts` 认证段、`server/state.ts`、`server/config.ts` | 中（api） |
| [T05](T05-touch-a11y.md) | 触摸/键盘/响应式/可访问性 | P1 | 无 | `src/styles.css`、`TabStrip.tsx`、`TerminalPane.tsx`、`Menu.tsx` | 低 |
| [T06](T06-search-navigation.md) | 全文搜索、编辑器多文件、跳转 | P1 | T01 的建议 | `server/api.ts`（搜索）、`CommandPalette.tsx`、`EditorPanel.tsx`、`store.ts` | ✅ 已完成 |
| [T07](T07-agent-platform.md) | Agent 注册表、包装器、版本探测 | P1 | T08 的建议 | `server/agents.ts`、`Settings.tsx`、`shared/types.ts` | ✅ 已完成 |
| [T08](T08-server-i18n.md) | 服务端错误 i18n、按用户语言 | P1 | 无 | `server/api.ts` 错误段、`shared/locales/*`、`store.ts` | ✅ 已完成 |
| [T09](T09-testing-ci.md) | API/E2E 测试与 CI | P1 | 所有任务的接口 | `server/*.test.ts`、`tests/`、`package.json`、CI 配置 | 中 |
| [T10](T10-deployment.md) | Docker/systemd/TLS/备份/观测 | P1 | T01/T04 的建议 | `Dockerfile`、`deploy/`、`docs/` | 低 |

## 推荐波次

### 第一波（可同时开 5 个 Agent）

- **Agent A：T01** PTY 快照持久化与恢复
- **Agent B：T02** 文件树写操作
- **Agent C：T03** Git 工作流
- **Agent D：T04** 认证与安全
- **Agent E：T05** 触摸/可访问性

这五个任务的代码重叠最少。建议每个任务单独 worktree：

```bash
git worktree add ../hive-deck-t01 -b task/T01-pty-recovery
```

### 第二波（已完成）

- **T06** 搜索与编辑器多文件
- **T07** Agent 平台
- **T08** 服务端错误 i18n

T06/T07/T08 都会改 `server/api.ts`、`store.ts` 或 Settings。本次按 **T08 → T07 → T06** 的顺序在同一个 `task/T06-T08` 分支上串行实现，避免三个 Agent 同时改同一个文件；每个任务的验收项和实现说明见对应文件。

### 第三波

- **T09** 测试与 CI：每合并一个任务补测试，最后统一流水线
- **T10** 部署：等 T01/T04 的接口稳定后再写

## 共享文件冲突规则

以下文件是热点，修改前先在任务分支里 rebase 最新 `master`，合并时优先保留已完成任务的行为：

| 文件 | 谁会改 | 规则 |
| --- | --- | --- |
| `server/api.ts` | T02/T04/T06/T07/T08 | 按路由段拆函数；避免重排无关代码；新增路由放在对应段 |
| `src/store.ts` | T01/T06/T07 | 新增 action 命名清晰；不要重写现有 action |
| `src/components/Settings.tsx` | T07/T08 | 语言/Agent 页面各自独立组件；不要互相覆盖 |
| `src/styles.css` | T02/T05/T06 | 用新 class 前缀；不要改无关的旧样式 |
| `src/components/CommandPalette.tsx` | T06/T07 | 先合并搜索，再让 Agent 平台加命令 |
| `shared/types.ts` | T01/T03/T07/T08 | 新增字段保持可选，兼容旧 state/旧布局 |

## 完成任务的定义

每个任务合并前必须满足：

- [ ] `pnpm typecheck` 通过；
- [ ] `pnpm test` 通过，且新增测试覆盖核心分支；
- [ ] `pnpm build` 通过；
- [ ] 手动验证至少包含成功路径、失败路径和一个边界条件；
- [ ] 更新对应 README / docs；
- [ ] 不删除或静默改变现有 API/布局字段；
- [ ] 不把 token、密钥、真实用户路径写进提交；
- [ ] 关闭/重启/刷新后行为可解释。

## 给 Agent 的通用 Prompt

把下面这段和任务文件一起发：

```text
你在 D:\workspace\hive-deck 工作，这是一个 Web-first 多 Agent 终端工作台。
先阅读：
- docs/STATUS.md
- docs/tasks/00-common-context.md
- docs/tasks/T0X-....md（你的任务）

要求：
1. 只做任务范围内的改动，不要顺手重构无关模块。
2. 先读现有实现和相关测试，再改代码。
3. 保持现有 API、布局 JSON、Settings 字段的向后兼容。
4. 完成后运行 pnpm typecheck、pnpm test、pnpm build，并在结果里说明手动验证步骤。
5. 只提交本任务相关文件；不要修改 docs 截图，除非任务明确要求。
6. 如果发现任务描述与代码不一致，先说明差异，不要假装完成。
```

## 任务文件

- [T01 · PTY 快照持久化与 crash recovery](T01-pty-recovery.md)
- [T02 · 文件树写操作、上传/下载](T02-file-operations.md)
- [T03 · Git 分支/历史/拉取/推送/hunk](T03-git-workflow.md)
- [T04 · token 硬化、限流、安全头](T04-auth-hardening.md)
- [T05 · 触摸/键盘/响应式/可访问性](T05-touch-a11y.md)
- [T06 · 全文搜索、编辑器多文件、跳转](T06-search-navigation.md)
- [T07 · Agent 注册表、包装器、版本探测](T07-agent-platform.md)
- [T08 · 服务端错误 i18n、按用户语言](T08-server-i18n.md)
- [T09 · API/E2E 测试与 CI](T09-testing-ci.md)
- [T10 · Docker/systemd/TLS/备份/观测](T10-deployment.md)
