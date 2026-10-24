# hive-deck 项目现状

> 更新时间：2026-10-24（第一波 T01–T05 已在 `integration/first-wave` 合入）  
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
| Agent | 可用 | 扫描 PATH 和常见目录，自动发现已安装 Agent；命令回车后按命令识别 |
| 文件 | 可用 | 文件树浏览、文件名搜索、拖拽路径到终端、打开即编辑；新建/重命名/删除/上传（默认 20 MB）/下载 |
| 编辑器 | 可用 | CodeMirror 6、保存、冲突检测、全屏、unified diff、二进制/图片预览 |
| Git | 可用 | 状态、diff、暂存/提交/放弃；分支切换、最近提交、hunk 级暂存、fetch/pull/push |
| 设置 | 可用 | Agent 开关、快捷键录制、界面语言、访问 token 轮换、服务器信息 |
| 多语言 | 可用 | 中文 / English；语言文件在 `src/locales/`，自动发现 |
| 认证 | 基础 + 硬化 | 单 token；轮换、Origin/Host 校验、写操作限流、安全头、脱敏审计 |
| 远程 | 可用 | 默认只监听 `127.0.0.1`，通过 SSH 端口转发访问 |
| 状态 | 可用 | OSC 7501 / 133、输出活跃度、静默时间、确认提示正则 |
| 触摸 / 键盘 | 可用 | 长按菜单、「更多」热区、F2、Shift+F10、菜单键盘导航与焦点返回 |
| 响应式 / a11y | 可用 | `<900px` 侧栏 rail、右侧面板覆盖层、tab 横向滚动、`aria-label`、`prefers-reduced-motion` |

演示入口：

```text
http://127.0.0.1:7420/?token=demo-token
```

仓库内置 `hive-demo`，用于在没有真实 Agent 的机器上验证发现/识别/状态链路；它不会调用模型。

## 第一波交付（2026-10-24）

| 任务 | 分支 | commit | 交付摘要 |
| --- | --- | --- | --- |
| T01 | `task/T01-pty-recovery` | `52187d8` | 快照独立文件、2 MB 尾部截断、原子写、启动清理；重启后恢复画面并标记 `recovery: 'snapshot'` |
| T02 | `task/T02-file-operations` | `a9e4bd1` | 文件树新建/重命名/删除/上传/下载；realpath containment、原子写、上传上限 |
| T03 | `task/T03-git-workflow` | `e95950c` | 分支/ahead-behind/最近提交、分支切换、hunk 暂存、fetch/pull/push；Git 操作串行化 |
| T04 | `task/T04-auth-hardening` | `17940c2` | token 轮换、Origin/Host 校验、写操作限流、安全头、脱敏审计、代理信任开关 |
| T05 | `task/T05-touch-a11y` | `b953ef3` | 长按/更多热区、F2/Shift+F10、菜单焦点管理、三档响应式、aria-label、reduced-motion |

集成与验证：

- 分支 `integration/first-wave` 依次合并上述任务，并额外修正文件名校验（拒绝 Windows ADS 字符 `<>:"|?*`）。
- `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。
- `pnpm test`：55 个用例，53 pass，2 skipped（Windows 无文件符号链接权限、POSIX 0600 用例）。
- 浏览器冒烟：桌面 1440 / 平板 768 / 手机 375 三档，长按、F2、Shift+F10、菜单方向键、Esc 焦点返回、侧栏/dock 覆盖层、无横向溢出，共 22 项检查通过。
- 任务级验证：T01 kill/restart 恢复、T02 29 项 API + 7 项 UI、T03 10 个临时仓库测试 + HTTP smoke、T04 轮换/限流/Origin/WS 冒烟。

## 架构现状

```text
Browser (React + xterm.js + CodeMirror)
  │ HTTP REST：工作区 / 会话 / 文件 / Git / 布局 / 设置 / 认证
  │ WebSocket：PTY 字节流 + 会话状态事件
  ▼
Node.js 24 server
  ├── node-pty × N
  ├── @xterm/headless + serialize   重连快照 + 落盘快照（snapshots/）
  ├── status tracker                OSC + 活跃度 + 等待正则
  ├── agent registry                PATH 扫描 + 命令识别 + 自动命名
  ├── files / git                   realpath containment、原子写、porcelain v2、hunk patch、args 数组
  ├── auth                           token 轮换、Origin/Host、限流、安全头、审计
  └── JSON state                    工作区、布局、会话元信息、settings
```

关键约束：

- **一个会话一个 PTY**，同一会话多个客户端共享一个终端。
- **布局、会话元信息和终端快照持久化**，但 PTY 进程不会跨服务端重启保留；重启后恢复的是历史画面。
- **路径必须经过 realpath containment**，不能通过 `..`、符号链接或 junction 跳出工作区。
- **Git 操作不接受任意 shell 字符串**，只使用 argv 数组；hunk patch 由服务端生成并校验。
- **服务端设置是全局的**，当前没有多用户/每用户设置。
- **token 等同于全部权限**，但已支持轮换、限流、Origin/Host 校验和安全头。

## 质量状态

已通过：

- `pnpm typecheck`（`tsc --noEmit`）
- `pnpm build`（Vite 生产构建）
- `pnpm test`：55 个 Node 单元测试（路径、引用、token 比较、状态机、Agent 匹配、快捷键、快照、认证、文件操作、Git）
- 浏览器 / API 冒烟：三档响应式 + 键盘/触摸可达性，文件操作、Git hunk、token 轮换、快照恢复

尚未具备：

- 端到端测试尚未提交到仓库（当前为本地脚本）；
- 没有 CI/CD；
- 没有真实 Linux 上的 `claude` / `codex` / `vim` / `htop` 长跑回归；
- 没有真实移动设备/触摸屏回归（仅 Chromium 触摸模拟）；
- 没有 axe 自动化无障碍扫描。

## 已知限制与风险

| 优先级 | 问题 | 影响 | 对应任务 |
| --- | --- | --- | --- |
| P1 | 只能按文件名搜索，没有工作区内容全文搜索 | 大仓库定位代码效率低 | [T06](tasks/T06-search-navigation.md) |
| P1 | 编辑器一次只开一个文件/diff | 多文件来回切换效率低 | [T06](tasks/T06-search-navigation.md) |
| P1 | Agent 目录是静态表，识别是命令级启发式 | 新 Agent/包装脚本需要改代码 | [T07](tasks/T07-agent-platform.md) |
| P1 | 服务端错误只有中文；语言设置是全局的 | 英文界面会出现中文错误 | [T08](tasks/T08-server-i18n.md) |
| P1 | 没有 CI，没有提交的 E2E | 回归靠手工，合并风险高 | [T09](tasks/T09-testing-ci.md) |
| P1 | 部署只有手动 `pnpm start` | 没有 systemd/Docker/TLS/备份方案 | [T10](tasks/T10-deployment.md) |
| P2 | 多个客户端尺寸以最后一次 resize 为准 | 小窗口可能挤压其他观察者 | T01 附带处理 |
| P2 | Windows 用 ConPTY，部分 TUI 鼠标模式受限 | Windows 只建议做演示端 | T09 回归覆盖 |
| P2 | 快照与状态文件在 Windows 上无法强制 0600 | 依赖目录 ACL，需自行确认权限 | T04 已知限制 |

## 任务拆分

完整任务索引、并行建议和共享文件冲突说明在 [docs/tasks/README.md](tasks/README.md)。

| 任务 | 主题 | 优先级 | 状态 |
| --- | --- | --- | --- |
| [T01](tasks/T01-pty-recovery.md) | PTY 快照持久化 / crash recovery | P0 | 已完成 |
| [T02](tasks/T02-file-operations.md) | 文件树写操作、上传/下载 | P1 | 已完成 |
| [T03](tasks/T03-git-workflow.md) | 分支、历史、拉取/推送、hunk | P1 | 已完成 |
| [T04](tasks/T04-auth-hardening.md) | token 硬化、限流、安全头 | P0 | 已完成 |
| [T05](tasks/T05-touch-a11y.md) | 触摸/键盘/响应式/可访问性 | P1 | 已完成 |
| [T06](tasks/T06-search-navigation.md) | 全文搜索、编辑器多文件、跳转 | P1 | 待做 |
| [T07](tasks/T07-agent-platform.md) | Agent 注册表、包装器、版本探测 | P1 | 待做 |
| [T08](tasks/T08-server-i18n.md) | 服务端错误 i18n、按用户语言 | P1 | 待做 |
| [T09](tasks/T09-testing-ci.md) | E2E、API 测试、CI | P1 | 待做 |
| [T10](tasks/T10-deployment.md) | Docker/systemd/TLS/备份/观测 | P1 | 待做 |

## 多 Agent 协作建议

1. **第一波已完成**：T01–T05 分别在独立 worktree/branch 实现，再按 T01 → T04 → T02 → T03 → T05 合并；`server/api.ts` 是主要冲突点，按功能段保留双方改动即可。
2. **第二波做 T06 / T07 / T08**：这三个都会改 `server/api.ts`、`src/store.ts` 或 Settings，建议串行合并，不要三个 Agent 同时改同一个文件。
3. **T09 贯穿**：每合并一个任务，补对应测试；最后统一 CI。
4. **T10 最后**：部署形态确定后再写 Docker/systemd。

不要让多个 Agent 同时修改这些文件而不沟通：

- `server/api.ts`：T02 / T04 / T06 / T07 / T08
- `src/store.ts`：T01 / T06 / T07
- `src/components/Settings.tsx`：T07 / T08
- `src/styles.css`：T02 / T03 / T05 / T06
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

安全相关环境变量：

```text
HIVE_ALLOWED_ORIGINS=https://hive.example.com   # 反代/跨站白名单，逗号分隔
HIVE_TRUST_PROXY=1                              # 只有可信反代后才读取 X-Forwarded-For
HIVE_MAX_UPLOAD_MB=20                           # 上传大小上限
HIVE_TOKEN=...                                  # 固定 token（会覆盖 state 中的 token）
```

更多安全、远程和状态说明见 [README](../README.md)。
