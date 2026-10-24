# hive-deck 项目现状

> 更新时间：2026-10-24（T01–T08 已在 `integration/all` 合入）  
> 版本：0.1.0  
> 代码目录：`D:\workspace\hive-deck`  
> 远程仓库：`git@gitee.com:coding-research/hive-deck.git`

## 一句话

hive-deck 是一个 **Web-first 的多 Agent 终端工作台**：Agent 跑在 Linux 服务器上，浏览器通过 PTY/WebSocket 操作，关闭浏览器后会话继续运行。

这一版的目标是先跑通交互和状态模型，不是最终桌面端形态；详细取舍见 [README](../README.md) 的「与 TECH_DESIGN.md 的关系」。

## 当前已经可用

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| 工作区 | 可用 | 多个服务器目录，文件、Git、终端都以工作区为根 |
| 终端 | 可用 | `node-pty` + `@xterm/headless`；断线重连 ANSI 快照；服务端重启后恢复最后一帧（标注为历史画面，PTY 进程不复活） |
| 布局 | 可用 | tab、递归分屏、拖拽分隔条、拖动窗格交换；tab/窗格可重命名 |
| 右键菜单 | 可用 | tab 重命名/关闭；窗格右键重命名/分屏/交换/清屏/重启/结束/关闭 |
| Agent | 可用 | 内置 catalog + 用户自定义注册表；扫描 PATH 和常见目录；别名识别、argv 启动、env 注入、路径/版本健康状态 |
| 文件 | 可用 | 文件树浏览、文件名搜索、拖拽路径到终端、打开即编辑；新建/重命名/删除/上传（默认 20 MB）/下载 |
| 搜索 | 可用 | 命令面板 `?` 全文搜索；异步扫描、忽略目录/二进制/大文件、100 条上限、2s 预算、取消旧请求 |
| 编辑器 | 可用 | CodeMirror 6、多文件 tab、未保存标记、保存、冲突检测、全屏、unified diff、二进制/图片预览、跳转到行/列并高亮 |
| Git | 可用 | 状态、diff、暂存/提交/放弃；分支切换、最近提交、hunk 级暂存、fetch/pull/push |
| 设置 | 可用 | Agent 注册表（新增/编辑/删除/覆盖内置）、快捷键、界面语言、访问 token 轮换、服务器信息 |
| 多语言 | 可用 | 中文 / English；语言文件和错误码在 `shared/locales/`，客户端/服务端自动发现；按浏览器保存并同步服务器默认 |
| 错误 i18n | 可用 | 服务端返回 `{code, params, error}`；客户端按 code 本地翻译，`x-hive-language` 优先于 `Accept-Language` |
| 认证 | 基础 + 硬化 | 单 token；轮换、Origin/Host 校验、写操作限流、安全头、脱敏审计；默认不信代理头 |
| 远程 | 可用 | 默认只监听 `127.0.0.1`，通过 SSH 端口转发访问 |
| 状态 | 可用 | OSC 7501 / 133、输出活跃度、静默时间、确认提示正则 |
| 触摸 / 键盘 | 可用 | 长按菜单、「更多」热区、F2、Shift+F10、菜单键盘导航与焦点返回 |
| 响应式 / a11y | 可用 | `<900px` 侧栏 rail、右侧面板覆盖层、tab 横向滚动、aria-label、prefers-reduced-motion |

演示入口：

```text
http://127.0.0.1:7420/?token=demo-token
```

仓库内置 `hive-demo`，用于在没有真实 Agent 的机器上验证发现/识别/状态链路；它不会调用模型。

## 架构现状

```text
Browser (React + xterm.js + CodeMirror)
  │ HTTP REST：工作区 / 会话 / 文件 / 搜索 / Git / 布局 / 设置 / Agent
  │ WebSocket：PTY 字节流 + 会话状态事件
  ▼
Node.js 24 server
  ├── node-pty × N
  ├── @xterm/headless + serialize   重连快照 + 落盘快照（snapshots/）
  ├── status tracker                OSC + 活跃度 + 等待正则
  ├── agent registry                catalog + 用户定义合并 + 版本/健康探测 + argv 启动
  ├── content search                异步扫描、忽略目录/二进制/大文件、结果与时间上限
  ├── files / git                   realpath containment、原子写、porcelain v2、hunk patch、args 数组
  ├── auth                          token 轮换、Origin/Host、限流、安全头、审计
  ├── error i18n                    code + params + shared/locales 字典
  └── JSON state                    工作区、布局、会话元信息、settings、用户 Agent
```

关键约束：

- **一个会话一个 PTY**，同一会话多个客户端共享一个终端。
- **布局、会话元信息和终端快照持久化**，但 PTY 进程不会跨服务端重启保留；重启后恢复的是历史画面。
- **路径必须经过 realpath containment**，不能通过 `..`、符号链接或 junction 跳出工作区。
- **Git 操作不接受任意 shell 字符串**，只使用 argv 数组；hunk patch 由服务端生成并校验。
- **自定义 Agent 的 launch/args 只做 argv 拆分**，每个 token 转义后才写入 PTY；env 只注入 PTY，值不回传浏览器。
- **服务端错误必须带稳定 code**；客户端按 code 本地翻译，`x-hive-language` 优先。
- **服务端设置是全局的**；语言偏好按浏览器保存在 localStorage，同时同步服务器默认。
- **token 等同于全部权限**，但已支持轮换、限流、Origin/Host 校验和安全头。

## 质量状态

已通过：

- `pnpm typecheck`（`tsc --noEmit`）
- `pnpm build`（Vite 生产构建）
- `pnpm test`：86 个 Node 单元测试（路径、引用、token/认证、状态机、Agent 匹配/注册表/argv、错误 i18n/语言协商、state 迁移、全文搜索、快照、文件操作、Git）
- `pnpm locales:check`：所有 `t('…')` 字面量都有 en-US 翻译，两种语言的错误码一致
- 浏览器 / API 集成冒烟（T01–T08）：
  - 内容搜索 `?needle` 命中并跳转、3 个编辑器 tab、dirty 状态、关闭确认；
  - Git 分支/提交/hunk 面板、hunk 暂存、篡改 patch 返回 409；
  - 文件 mkdir/touch/rename/upload/download/delete、二进制字节一致、ADS/路径逃逸拒绝；
  - 自定义 Agent 创建后侧栏 chip 出现；
  - 英文界面切换、`x-hive-language` 错误翻译；
  - token 轮换后旧 token HTTP/WS 401、新 token 可用；
  - 服务端 kill/restart 后快照恢复、重启会话清空恢复标记；
  - 1440/768/375 三档响应式与触摸长按/键盘焦点返回。

尚未具备：

- 没有提交到仓库的端到端测试（本次用手工 Playwright 脚本验证，脚本在 `.scratch/`，未入库）；
- 没有 CI/CD；
- 没有 HTTP 层的自动化测试（错误码/路由只有单元测试 + 手工 curl）；
- 没有移动端/触摸屏回归；
- 没有真实 Linux 上的 `claude` / `codex` / `vim` / `htop` 长跑回归记录。

## 已知限制与风险

| 优先级 | 问题 | 影响 | 对应任务 |
| --- | --- | --- | --- |
| P1 | 没有 CI，没有提交的 E2E | 回归靠手工，合并风险高 | [T09](tasks/T09-testing-ci.md) |
| P1 | 部署只有手动 `pnpm start` | 没有 systemd/Docker/TLS/备份方案 | [T10](tasks/T10-deployment.md) |
| P2 | 全文搜索是纯 Node 扫描，没有符号索引/LSP、搜索结果替换 | 大仓库定位仍不如 IDE，超大仓库受 2s 预算限制 | T06 后续 |
| P2 | 编辑器切换 tab 会重建 CodeMirror 视图，撤销历史不跨 tab；未保存内容不跨刷新 | 长时间编辑体验受限 | T06 后续 |
| P2 | 自定义 Agent 只按显式别名识别，包装脚本的首个 token 可能识别不到 | 特殊包装器需要在别名里声明 | T07 后续 |
| P2 | 服务端语言只覆盖错误消息，UI 文案按浏览器语言；RTL 只预留 `dir` | 新语言需要补 `errors` 字典 | T08 后续 |
| P2 | 多个客户端尺寸以最后一次 resize 为准 | 小窗口可能挤压其他观察者 | T01 附带处理 |
| P2 | Windows 用 ConPTY，部分 TUI 鼠标模式受限 | Windows 只建议做演示端 | T09 回归覆盖 |
| P2 | 快照与状态文件在 Windows 上无法强制 0600 | 依赖目录 ACL，需自行确认权限 | T04 已知限制 |

## 任务拆分

完整任务索引、并行建议和共享文件冲突说明在 [docs/tasks/README.md](tasks/README.md)。

> ✅ **T01–T08 已完成**：第一波 PTY 快照/文件操作/Git 工作流/认证硬化/触摸与可访问性，第二波全文搜索+多文件编辑器/Agent 注册表/服务端错误 i18n。对应任务文档的验收项已勾选，实现说明见各任务文件底部。

| 任务 | 主题 | 优先级 | 状态 |
| --- | --- | --- | --- |
| [T01](tasks/T01-pty-recovery.md) | PTY 快照持久化 / crash recovery | P0 | ✅ 已完成 |
| [T02](tasks/T02-file-operations.md) | 文件树写操作、上传/下载 | P1 | ✅ 已完成 |
| [T03](tasks/T03-git-workflow.md) | 分支、历史、拉取/推送、hunk | P1 | ✅ 已完成 |
| [T04](tasks/T04-auth-hardening.md) | token 硬化、限流、安全头 | P0 | ✅ 已完成 |
| [T05](tasks/T05-touch-a11y.md) | 触摸/键盘/响应式/可访问性 | P1 | ✅ 已完成 |
| [T06](tasks/T06-search-navigation.md) | 全文搜索、编辑器多文件、跳转 | P1 | ✅ 已完成 |
| [T07](tasks/T07-agent-platform.md) | Agent 注册表、包装器、版本探测 | P1 | ✅ 已完成 |
| [T08](tasks/T08-server-i18n.md) | 服务端错误 i18n、按用户语言 | P1 | ✅ 已完成 |
| [T09](tasks/T09-testing-ci.md) | E2E、API 测试、CI | P1 | 待做 |
| [T10](tasks/T10-deployment.md) | Docker/systemd/TLS/备份/观测 | P1 | 待做 |

## 多 Agent 协作建议

1. **一个任务一个分支/worktree**：T01–T05 在 `task/T0X-*` 上并行实现，T06–T08 在 `task/T06-T08` 上串行实现。
2. **第一波** T01–T05 已合并为 `integration/first-wave`；**第二波** T06–T08 已合并为 `integration/all`。
3. 合并顺序建议保持 **T01 → T04 → T02 → T03 → T05**，再把 `task/T06-T08` 合到最前或最后；`server/api.ts`、`src/store.ts`、`src/components/Settings.tsx`、`src/styles.css` 是主要冲突点，按功能段保留双方改动。
4. **T09**：把 `.scratch/` 里的浏览器冒烟和 API 脚本整理成 `tests/e2e`，补 CI。
5. **T10**：部署形态确定后再写 Docker/systemd。

不要让多个 Agent 同时修改这些文件而不沟通：

- `server/api.ts`：T02 / T04 / T06 / T07 / T08
- `src/store.ts`：T01 / T06 / T07
- `src/components/Settings.tsx`：T07 / T08
- `src/styles.css`：T05 / T06 / T02
- `src/components/CommandPalette.tsx`：T06

## 运行与验证

```bash
cd D:\workspace\hive-deck
pnpm install
pnpm typecheck
pnpm test
pnpm locales:check
pnpm build
pnpm dev
```

> 升级到本版本后需要重启已在运行的服务端：新增了 `/api/fs/search`、`/api/fs/mkdir|touch|rename|upload|download`、`POST/DELETE /api/agents`、`/api/git/branches|log|show|hunks|switch|stage-hunk|unstage-hunk|fetch|pull|push`、`/api/auth/rotate`、`agentId` 会话参数和错误码格式，旧进程不会自动加载这些路由。

生产/演示：

```bash
HIVE_HOST=127.0.0.1 HIVE_PORT=7420 HIVE_WORKSPACE=/srv/project pnpm start
```

安全与文件相关环境变量：

```text
HIVE_ALLOWED_ORIGINS=https://hive.example.com   # 反代/跨站白名单，逗号分隔
HIVE_TRUST_PROXY=1                              # 只有可信反代后才读取 X-Forwarded-For
HIVE_MAX_UPLOAD_MB=20                           # 上传大小上限
HIVE_TOKEN=...                                  # 固定 token（会覆盖 state 中的 token）
```

更多安全、远程和状态说明见 [README](../README.md)。
