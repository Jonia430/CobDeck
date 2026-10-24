# 00 · 公共上下文

每个 Agent 开始任务前先读这一页，避免重复问环境、架构和约定。

## 工作目录与仓库

```text
D:\workspace\hive-deck
remote: git@gitee.com:coding-research/hive-deck.git
branch: master
```

- Node.js 24，pnpm 11。
- 前端是 Vite + React 19；服务端是 TypeScript + Node ESM（`tsx` 直接跑 `.ts`）。
- 生产构建产物在 `web/dist`，服务端 `--serve` 同时提供 API 和静态文件。
- 默认端口 `7420`；开发时 Vite 在 `5173`。
- 当前服务端示例：`HIVE_WORKSPACE=D:\workspace\hive-deck`，token `demo-token`（仅本地演示，不要提交真实 token）。

## 目录

```text
server/        HTTP / WS / PTY / 状态 / 文件 / Git / Agent 发现 / JSON state
shared/        前后端共享类型、默认快捷键、默认设置
src/           React 客户端（store、components、locales、styles.css）
bin/           hive-demo 演示 Agent
scripts/       seed / screenshot / demo agent
docs/          截图、项目状态、任务
web/dist/      Vite 构建产物
```

## 核心不变量

1. **一个会话一个 PTY**。布局和会话元信息持久化，但 PTY 进程不会跨服务端重启保留。
2. **所有文件路径必须做 realpath containment**，不能通过 `..`、符号链接跳出工作区。
3. **Git 命令必须用 argv 数组**，不能把用户输入拼成 shell 字符串。
4. **布局 JSON 的旧字段必须兼容**；新增字段用可选属性。
5. **服务端 Settings 是全局的**；当前没有登录用户概念，token 等同于全部权限。
6. **右键菜单是当前 tab/窗格操作入口**；触摸屏和键盘可达性是已知缺口。
7. **语言 key 是中文源字符串**；`en-US.ts` 映射到英文，缺失 key 回退中文。
8. **状态来自 PTY 层**：OSC 7501/133、输出活跃度、静默时间、确认提示正则；不要假装能拿到 token 消耗。

## 常用命令

```bash
pnpm install
pnpm typecheck
pnpm test
pnpm build
pnpm dev
```

单独跑服务端：

```bash
HIVE_STATE_DIR=./.hive \
HIVE_TOKEN=demo-token \
HIVE_WORKSPACE=$(pwd) \
HIVE_PORT=7420 \
pnpm start
```

演示数据：

```bash
pnpm demo:seed
```

截图（本机 Edge）：

```bash
pnpm screenshot -- docs/overview.png
```

## 代码约定

- TypeScript `strict`；不要用 `any` 绕过类型错误。
- 服务端 import 要带 `.ts` 后缀（Node ESM）。
- 客户端共享类型使用 `@shared/types`，不要复制一份。
- 新增客户端可见文案用 `t('中文源 key')`，同时更新 `shared/locales/en-US.ts`。
- 新增 API 路由放在 `server/api.ts` 对应功能段，避免重排无关代码。
- 服务端错误用 `new HttpError(status, message, code, extra?, params?)`，`code` 必须先在 `shared/locales/zh-CN.ts` / `en-US.ts` 的 `errors` 里登记；客户端按 code 翻译，不依赖中文 message。
- 新增 Agent 相关逻辑放 `shared/agents.ts`（纯校验/转换）或 `server/agents.ts`（发现/匹配），不要在 UI 里重复校验。
- Store action 命名清晰，不重写现有 action 的行为。
- 样式用现有 CSS 变量；新增 class 加任务前缀（例如 `.file-ops-*`）；新组件尽量用 logical properties。
- 单个文件改动尽量小；任务相关的重构要和功能分开提交。

## 任务分支与 worktree

```bash
git fetch origin
git worktree add ../hive-deck-t01 -b task/T01-pty-recovery
cd ../hive-deck-t01
```

- 一个任务一个分支，不要把多个任务混在一个 commit。
- 合并前 rebase `origin/master`。
- 如果任务碰到共享文件（见 [README](README.md#共享文件冲突规则)），先和主分支对齐，不要覆盖别人的新逻辑。

## 测试与验收

最低要求：

```bash
pnpm typecheck
pnpm test
pnpm build
```

手动验证要写清楚：

- 成功路径；
- 失败路径（无权限、路径不存在、网络断开等）；
- 一个边界条件（空列表、超长名称、重复操作、刷新/重启）。

有服务端逻辑的改动，优先加 `node:test` 单元测试；涉及 HTTP/WS 的，加集成测试或先写可重复的手动 curl 脚本。

## 提交前检查

- 不提交 `.hive`、`web/dist`、`.server.log`、本地 token、真实用户路径。
- 不删除现有 API 字段或布局字段；需要废弃时先兼容。
- 不修改 `docs/*.png`，除非任务明确要求更新截图。
- commit message 用 `feat: ...` / `fix: ...` / `docs: ...` / `test: ...`。
- 说明改了什么、怎么验证、还有什么没做。

## 与当前版本的边界

以下能力当前**没有**，不要假设已有：

- 没有多用户/账号系统；
- 没有 TLS 终止、限流、审计日志；
- 没有服务端 PTY crash recovery；
- 没有文件上传/下载、文件树写操作；
- 没有 Git 分支/推送/历史面板；
- 没有移动端专用交互；
- 没有 CI；
- 没有容器化。

已经具备（T06/T07/T08 之后）：工作区内容全文搜索、编辑器多文件 tab、可持久化的自定义 Agent 注册表、服务端错误码 i18n 与按浏览器语言。

对应任务见 [TASKS](README.md)。
