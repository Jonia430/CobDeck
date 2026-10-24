# hive-deck 项目现状

> 更新时间：2026-10-24  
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
| 终端 | 可用 | `node-pty` + `@xterm/headless`，断线重连 ANSI 快照，2 MB ring buffer |
| 布局 | 可用 | tab、递归分屏、拖拽分隔条、拖动窗格交换；tab/窗格可重命名 |
| 右键菜单 | 可用 | tab 重命名/关闭；窗格右键重命名/分屏/交换/清屏/重启/结束/关闭 |
| Agent | 可用 | 扫描 PATH 和常见目录，自动发现已安装 Agent；命令回车后按命令识别 |
| 文件 | 可用 | 文件树浏览、文件名搜索、拖拽路径到终端、打开即编辑 |
| 编辑器 | 可用 | CodeMirror 6、保存、冲突检测、全屏、unified diff、二进制/图片预览 |
| Git | 可用 | 状态、暂存/取消暂存、提交、放弃修改；Git 面板显示 diff |
| 设置 | 可用 | Agent 开关、快捷键录制、界面语言、服务器信息 |
| 多语言 | 可用 | 中文 / English；语言文件在 `src/locales/`，自动发现 |
| 认证 | 基础 | 单 token；HTTP 和 WebSocket 都校验 |
| 远程 | 可用 | 服务端只监听 `127.0.0.1`，通过 SSH 端口转发访问 |
| 状态 | 可用 | OSC 7501 / 133、输出活跃度、静默时间、确认提示正则 |

演示入口：

```text
http://127.0.0.1:7420/?token=demo-token
```

仓库内置 `hive-demo`，用于在没有真实 Agent 的机器上验证发现/识别/状态链路；它不会调用模型。

## 架构现状

```text
Browser (React + xterm.js + CodeMirror)
  │ HTTP REST：工作区 / 会话 / 文件 / Git / 布局 / 设置
  │ WebSocket：PTY 字节流 + 会话状态事件
  ▼
Node.js 24 server
  ├── node-pty × N
  ├── @xterm/headless + serialize   重连快照
  ├── status tracker                OSC + 活跃度 + 等待正则
  ├── agent registry                PATH 扫描 + 命令识别 + 自动命名
  ├── files / git                   realpath 校验、porcelain v2、args 数组
  └── JSON state                    工作区、布局、会话元信息、settings
```

关键约束：

- **一个会话一个 PTY**，同一会话多个客户端共享一个终端。
- **布局和会话元信息持久化**，但 PTY 进程不会跨服务端重启保留。
- **路径必须经过 realpath containment**，不能通过 `..` 跳出工作区。
- **Git 操作不接受任意 shell 字符串**，只使用 argv 数组。
- **服务端设置是全局的**，当前没有多用户/每用户设置。

## 质量状态

已通过：

- `pnpm typecheck`（`tsc --noEmit`）
- `pnpm build`（Vite 生产构建）
- `pnpm test`：10 个 Node 单元测试（路径、引用、token 比较、状态机、Agent 匹配、快捷键归一化）
- 手工 Playwright 回归：tab/窗格右键菜单、重命名、语言切换、刷新恢复、布局持久化

尚未具备：

- 没有提交到仓库的端到端测试；
- 没有 CI/CD；
- 没有 API 层的自动化测试；
- 没有移动端/触摸屏回归；
- 没有真实 Linux 上的 `claude` / `codex` / `vim` / `htop` 长跑回归记录。

## 已知限制与风险

| 优先级 | 问题 | 影响 | 对应任务 |
| --- | --- | --- | --- |
| P0 | 单 token，无账号体系，token 泄露等于全部权限 | 不能安全暴露公网 | [T04](tasks/T04-auth-hardening.md) |
| P0 | 服务端重启后 PTY 结束，只剩离线会话记录 | Agent 任务会中断，需要手动重启 | [T01](tasks/T01-pty-recovery.md) |
| P1 | tab/窗格的重命名和关闭只支持右键 | 触摸屏/键盘用户不可用 | [T05](tasks/T05-touch-a11y.md) |
| P1 | 文件树只读，不能新建/重命名/删除/上传/下载 | 不能完全替代 IDE 文件管理 | [T02](tasks/T02-file-operations.md) |
| P1 | Git 只有 stage/commit/discard，没有分支/拉取/推送/历史/hunk 级操作 | 复杂工作流要回终端 | [T03](tasks/T03-git-workflow.md) |
| P1 | 只能按文件名搜索，没有工作区内容全文搜索 | 大仓库定位代码效率低 | [T06](tasks/T06-search-navigation.md) |
| P1 | Agent 目录是静态表，识别是命令级启发式 | 新 Agent/包装脚本需要改代码 | [T07](tasks/T07-agent-platform.md) |
| P1 | 服务端错误只有中文；语言设置是全局的 | 英文界面会出现中文错误；多用户不能各自选语言 | [T08](tasks/T08-server-i18n.md) |
| P1 | 没有 CI，没有提交的 E2E | 回归靠手工，合并风险高 | [T09](tasks/T09-testing-ci.md) |
| P1 | 部署只有手动 `pnpm start` | 没有 systemd/Docker/TLS/备份方案 | [T10](tasks/T10-deployment.md) |
| P2 | 编辑器一次只开一个文件/diff | 多文件来回切换效率低 | [T06](tasks/T06-search-navigation.md) |
| P2 | 多个客户端尺寸以最后一次 resize 为准 | 小窗口可能挤压其他观察者 | T01 附带处理 |
| P2 | Windows 用 ConPTY，部分 TUI 鼠标模式受限 | Windows 只建议做演示端 | T09 回归覆盖 |

## 任务拆分

完整任务索引、并行建议和共享文件冲突说明在 [docs/tasks/README.md](tasks/README.md)。

| 任务 | 主题 | 优先级 | 适合并行 |
| --- | --- | --- | --- |
| [T01](tasks/T01-pty-recovery.md) | PTY 快照持久化 / crash recovery | P0 | 是（server 为主） |
| [T02](tasks/T02-file-operations.md) | 文件树写操作、上传/下载 | P1 | 是 |
| [T03](tasks/T03-git-workflow.md) | 分支、历史、拉取/推送、hunk | P1 | 是 |
| [T04](tasks/T04-auth-hardening.md) | token 硬化、限流、安全头 | P0 | 是（先做） |
| [T05](tasks/T05-touch-a11y.md) | 触摸/键盘/响应式/可访问性 | P1 | 是（样式为主） |
| [T06](tasks/T06-search-navigation.md) | 全文搜索、编辑器多文件、跳转 | P1 | 第二阶段 |
| [T07](tasks/T07-agent-platform.md) | Agent 注册表、包装器、版本探测 | P1 | 第二阶段 |
| [T08](tasks/T08-server-i18n.md) | 服务端错误 i18n、按用户语言 | P1 | 第二阶段 |
| [T09](tasks/T09-testing-ci.md) | E2E、API 测试、CI | P1 | 建议贯穿 |
| [T10](tasks/T10-deployment.md) | Docker/systemd/TLS/备份/观测 | P1 | 最后 |

## 多 Agent 协作建议

1. **一个任务一个分支/worktree**：`task/T01-pty-recovery`。
2. 第一批并行做 **T01 / T02 / T03 / T04 / T05**；它们的主要文件基本分离。
3. 第二批做 **T06 / T07 / T08**；这三个都会改 `server/api.ts`、`src/store.ts` 或 Settings，需要按顺序合并。
4. **T09 贯穿**：每合并一个任务，补对应测试；最后统一 CI。
5. **T10 最后**：部署形态确定后再写 Docker/systemd，避免反复改。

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
pnpm build
pnpm dev
```

生产/演示：

```bash
HIVE_HOST=127.0.0.1 HIVE_PORT=7420 HIVE_WORKSPACE=/srv/project pnpm start
```

更多安全、远程和状态说明见 [README](../README.md)。
