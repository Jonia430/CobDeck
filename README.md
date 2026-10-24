# hive-deck · Agent Workspace

> **hive-deck** 是一个多 Agent 终端工作台。Agent 跑在 Linux 服务器上，Windows / macOS / 浏览器里操作。
> 这是根据 `PRD.md` 落地的第一版可运行原型：先把交互和状态模型跑通，再看效果。

![hive-deck overview](docs/overview.png)

## 它是什么

一个面向 **Claude Code / Codex / Aider / shell** 的终端工作台：

- **多工作区**：每个工作区是 agent 服务器上的一个目录，文件、Git、终端都以它为根。
- **多 Agent**：一个工作区里同时跑多个 CLI Agent，每个会话绑定独立 PTY。
- **Agent 自动发现 + 自定义注册表**：Settings 扫描 PATH / 常见安装目录 / 项目 `bin`，自动注册已安装的 Claude Code、Codex、Aider、Gemini、OpenCode 等；也可以注册自己的 CLI / 包装脚本，配置别名、参数、启动模板和环境变量。
- **可拖拽分屏**：tab + 递归 split 树，拖动分隔条调整比例；拖动窗格标题可交换。分屏只打开新的 shell，Agent 由你自己在 shell 里启动。
- **状态跟踪**：运行中 / 思考中 / 等待确认 / 需要你 / 空闲 / 已退出，左侧列表和状态面板实时更新。
- **断线不丢**：关掉浏览器、断网、刷新，Agent 进程继续运行；重连时服务端把无头终端序列化成 ANSI 快照，画面立刻恢复。
- **文件与 Git**：懒加载文件树、像 VS Code 一样直接编辑、全屏查看、unified diff、暂存/取消暂存/提交/放弃修改。
- **内容搜索**：命令面板输入 `?` 搜索工作区全文，结果带路径 / 行号 / 命中预览，回车跳到对应行列并高亮。
- **编辑器多标签**：同时打开多个文件或 diff，可切换、关闭；未保存的 tab 显示标记，关闭前确认。
- **路径拖拽**：把文件树节点拖到终端窗格，插入服务端计算好的绝对路径（带 shell 引号，不回车）。
- **远程访问**：服务端只需要 Node.js，浏览器通过 SSH 隧道访问 `127.0.0.1`，不需要在 Windows 上装 Linux 工具链。

## Agent 发现、注册与识别

1. 打开 Settings → Agents，hive-deck 自动扫描 `PATH`、`~/.local/bin`、`%APPDATA%\npm` 和项目 `bin/`，把已安装的 Agent 自动注册（可单独关闭），并显示可执行路径、版本和健康状态；探测失败不会把 Agent 标成不可用。
2. 内置 Agent 只允许启用 / 禁用；点击铅笔可以覆盖展示名、颜色、别名、参数和启动模板。
3. 「添加自定义 Agent」可以注册私有 CLI / 包装脚本：`name`、`bin`、`aliases`、默认参数、`launch` 模板（如 `npx -y @scope/agent`）和环境变量。服务端只把参数拆成 argv 并逐个转义，不拼 shell；环境变量的值只保存在服务器，界面只显示键名，留空表示保持原值。
4. 侧栏 Agents 区域会出现已启用 Agent 的快捷启动 chip；点击它以该 Agent 直接启动新会话。你也可以继续点 `+` 打开普通 shell，输入 `claude`、`codex`、自定义别名等命令。
5. 命令回车后，hive-deck 识别到这是已注册 Agent，会把会话自动命名（如果还是默认的 `shell` 名字）并打上 Agent 标记；左侧、窗格标题、状态面板都能看到。
6. Agent 退出后可以右键「清除 Agent 识别」，也可以让标记留着做历史提示。

识别规则：内置 Agent 必须实际安装才会匹配；自定义 Agent 只匹配显式别名（避免 `node` 这类通用 bin 吞掉所有命令）。版本探测缓存 5 分钟，Settings 里的「重新扫描」会强制刷新。

仓库内置了一个 `hive-demo`（`bin/hive-demo`）脚本化演示 Agent，用来在没有安装任何真实 Agent 的机器上验证发现/识别/启动链路；它不会调用模型。

![Agent discovery](docs/settings-agents.png)

## 快速开始

要求：Node.js ≥ 20，Linux / macOS / Windows 均可运行服务端。

> Linux 上 `node-pty` 没有内置预编译包时会用 `node-gyp` 编译，需要 `python3 make g++`。如果目标机完全没有编译工具，可以先把 `node_modules` 一起打包上传，或等后续换成预编译分支。

```bash
pnpm install
pnpm dev
```

- 前端：http://127.0.0.1:5173
- 服务端：http://127.0.0.1:7420
- 首次启动会在状态目录生成访问 token（默认 `~/.local/state/hive/token`，Windows 为 `%LOCALAPPDATA%\hive\token`；可用 `HIVE_STATE_DIR` 覆盖），终端里也会打印。登录页粘贴 token 即可。
- 默认把启动目录注册为第一个工作区（可用 `HIVE_WORKSPACE=/path/to/project` 覆盖）。

生产模式（单进程同时提供 API 和前端）：

```bash
pnpm build
HIVE_PORT=7420 pnpm start
# 打开 http://127.0.0.1:7420（token 在启动日志或状态目录的 token 文件）
```

想直接看演示效果（需要服务端已启动）：

```bash
node scripts/seed-demo.mjs
# 脚本会打印带 token 的 URL；三个 demo Agent + 双 tab 布局
```

> 演示脚本只用于展示交互：`scripts/demo-agent.mjs` 是一个脚本化的假 Agent，不会调用任何模型。

## 远程 Linux：核心使用方式

Agent 服务器（Linux）只需要 Node 20+，不需要图形库、不需要浏览器：

```bash
# Linux 服务器
git clone git@gitee.com:coding-research/hive-deck.git && cd hive-deck
pnpm install && pnpm build
HIVE_HOST=127.0.0.1 HIVE_PORT=7420 HIVE_WORKSPACE=/srv/my-project pnpm start
```

Windows 侧只开一个 SSH 隧道，然后用本地浏览器访问：

```powershell
ssh -N -L 7420:127.0.0.1:7420 you@linux-box
# 浏览器打开 http://127.0.0.1:7420
```

服务端默认只监听 `127.0.0.1`；所有远程访问都经过 SSH，不额外暴露端口。token 是每个部署独立的 32 字节随机串，HTTP 和 WebSocket 都要校验。

> 局域网直连可以设 `HIVE_HOST=0.0.0.0`，但请放在受控网络里，或自己加 TLS 反向代理。当前版本没有账号体系，token 等同于全部权限。

## 第一波新增（T01–T05）

- **终端快照恢复（T01）**：每个会话把最后一帧 ANSI 画面写到 `<状态目录>/snapshots/<sessionId>.ansi`（单文件上限 2 MB、原子写、启动清理）。服务端重启后，会话仍显示为已退出，但重连能看到最后一帧，并标注「已恢复历史画面，进程在服务端重启时结束」；点「重新启动」会清掉旧快照并起新 PTY。PTY 进程本身不会被复活。
- **文件管理（T02）**：文件树右键菜单和工具栏支持新建文件/目录、重命名、删除（二次确认）、上传、下载。所有写操作做工作区 realpath containment，拒绝 `..`、绝对路径、符号链接/junction 逃逸和 Windows 保留名/ADS 字符；上传默认上限 20 MB，可用 `HIVE_MAX_UPLOAD_MB` 调整；写入与上传都走临时文件 + rename。
- **Git 工作流（T03）**：Git 面板显示当前分支、ahead/behind、最近 20 条提交，可切换本地分支（脏工作区会拒绝）、按 hunk 暂存/取消暂存、查看某次提交的 diff；配置远端后可 fetch / pull `--ff-only` / push。所有 Git 操作走 argv 数组并串行化，hunk patch 由服务端生成并校验，不接受客户端任意 patch，也不保存凭据。
- **认证硬化（T04）**：Settings 可轮换访问 token，旧 token 的 HTTP 和 WS 立即失效（在线 WS 以 4401 关闭）；新增 Origin/Host 校验、写操作限流、安全响应头（CSP 目前 Report-Only）、脱敏审计日志；`HIVE_ALLOWED_ORIGINS` 配置白名单，默认不信任 `X-Forwarded-For`，只有 `HIVE_TRUST_PROXY=1` 才读取。
- **触摸 / 键盘 / 响应式（T05）**：tab 和窗格标题支持长按（约 500 ms）打开右键菜单，触摸设备有「更多」热区；`F2` 重命名、`Shift+F10`/菜单键打开上下文菜单、方向键/Home/End/Enter 操作菜单、`Esc` 关闭并把焦点还给触发元素；`<900px` 侧栏收成 rail、右侧面板改为可关闭覆盖层、编辑器全宽、tab 横向滚动；补齐 icon-only 按钮的 `aria-label` 和 `prefers-reduced-motion`。

## 界面与交互

```
┌────────┬──────────────────────────────┬───────────────┬────┐
│ 工作区  │ tab: main | build | +        │ 编辑器 / diff  │ 文 │
│ ────── ├──────────────────────────────┤ （可全屏）     │ 件 │
│ ●claude│ ┌──────────┬───────────────┐ │               │ Gi │
│ ●shell │ │ xterm    │ xterm         │ │               │ 状 │
│ ●build │ └──────────┴───────────────┘ │               │ 态 │
└────────┴──────────────────────────────┴───────────────┴────┘
```

- 左侧：工作区、Agent 列表、状态点、运行时长、输出活跃度；底部可以收起成图标栏，也放 Settings 入口。
- 中间：tab + 分屏树；每个窗格标题带状态、耗时、当前标题。分屏/新标签都打开 shell，不弹窗。tab 上不再放编辑/关闭按钮，窗格标题栏也不再放 `...`。
- 重命名与关闭：双击 tab、右键 tab →「重命名 / 关闭标签页」；双击窗格标题，或右键窗格任意位置 →「重命名」。名字随布局持久化，命令面板里可以直接搜到并跳转。
- 右侧：文件 / Git / Agent 状态三个面板，宽度可拖。
- 编辑器：打开即可编辑，像 VS Code 一样；顶部是文件 tab，可同时打开多个文件/diff，`Ctrl+S` 保存；未保存的 tab 带标记，关闭前会确认。保存前比对 `mtime + size + sha1`，冲突会提示「重新载入 / 强制覆盖」。
- 全屏：编辑器右上角或 `Ctrl+B z`；全屏作用于整个编辑器面板，切换 tab 不退出全屏。
- 文件树节点 `draggable`，拖到任意终端窗格松手，路径写入该会话的 PTY（不回车）。
- 命令面板（`Ctrl+K`）：默认搜文件名 / tab / 窗格 / 命令；输入 `?` 切换为工作区内容搜索，支持 `Aa` 大小写与 `.*` 正则开关，回车打开命中文件并滚动到行/列、短暂高亮。
- Settings（左下角齿轮或 `Ctrl+,`）：界面语言、Agent 注册表、快捷键自定义、服务器信息。

### 界面细节

**右键菜单：tab 的重命名 / 关闭，窗格的整套操作**

![Context menu](docs/context-menu.png)

**标签 / 窗格重命名，名字可直接在命令面板里搜到**

![Rename tabs and panes](docs/rename.png)

**Settings · 界面语言 / Agent 发现 / 快捷键**

<p>
  <img src="docs/language.png" width="49%" alt="界面语言" />
  <img src="docs/settings-agents.png" width="49%" alt="Agent 发现" />
</p>

![Shortcuts](docs/settings-shortcuts.png)

**收起后的图标栏**

![Sidebar rail](docs/sidebar-rail.png)

**Git diff 与暂存**

![Git diff](docs/git-diff.png)

**登录 / 全屏阅读**

<p>
  <img src="docs/login.png" width="49%" alt="登录" />
  <img src="docs/editor-fullscreen.png" width="49%" alt="全屏阅读" />
</p>

### 多语言与错误消息

界面文案和错误码字典都放在 `shared/locales/` 下，客户端与服务端共用：

- `zh-CN.ts`：中文源文案（`messages` 的键就是中文本身；`errors` 是中文错误模板）。
- `en-US.ts`：英文翻译，`messages` / `errors` 使用同一组键。
- 新增语言时复制 `en-US.ts`，改 `meta.code / meta.name / meta.dir` 和翻译值即可；前端用 `import.meta.glob`、服务端启动时扫描目录自动发现，新增文件后重新构建即可出现在 Settings → 常规 → 语言里。
- 缺少的 `messages` 键回退中文；服务端错误先按 `code` 查本地 `errors` 字典，查不到再用服务端返回的 `message`，不会显示原始 key。
- 语言选择按浏览器保存在 localStorage，并同步为服务器默认；Settings 里可以清除本机覆盖，重新跟随服务器默认。请求会带 `x-hive-language`，其次才是 `Accept-Language`，代理改写不会影响响应语言。
- `locale.meta.dir` 已预留 `rtl`，新增阿拉伯语等语言时只需设置该字段；布局逐步改用 logical properties。
- `pnpm locales:check` 会扫描源码里的 `t('…')`，报告 en-US 缺失的 key，并检查两种语言的错误码是否对齐（`--strict` 可作为 CI 门禁）。

### 快捷键

以下是默认值。窗格/标签操作使用 `Ctrl+B` 前缀，避免和 Agent / shell 抢组合键；所有值都能在 Settings → 快捷键里改：

| 快捷键 | 动作 |
| --- | --- |
| `Ctrl+B` `%` | 向右分屏（新 shell） |
| `Ctrl+B` `"` | 向下分屏（新 shell） |
| `Ctrl+B` `x` | 关闭窗格（保留会话） |
| `Ctrl+B` `c` | 新建 Shell 标签 |
| `Ctrl+B` `n` / `p` | 下一个 / 上一个标签 |
| `Ctrl+B` `方向键` | 切换窗格 |
| `Ctrl+B` `z` | 编辑器全屏 |
| `Ctrl+F` | 终端内查找 |
| `Ctrl+Shift+C/V` | 终端复制 / 粘贴 |
| `Ctrl+P` / `Ctrl+K` | 快速打开文件 / 命令面板（也可搜 tab / 窗格名称；输入 `?` 搜内容） |
| `Ctrl+S` | 保存当前编辑文件 |
| `Ctrl+,` | 打开 Settings |
| `Ctrl+Shift+B` | 收起 / 展开侧栏 |

## 状态是怎么来的

PTY 层能拿到的信息只有四层，按可信度合并：

| 层 | 来源 | 用途 |
| --- | --- | --- |
| L1 | OSC 7501 | Agent 自报 `state` / `task`，最准（demo agent 支持） |
| L2 | OSC 133 | shell integration 的命令开始/结束/退出码 |
| L3 | 输出活跃度 + 静默 | 兜底：持续输出 = 运行中，静默 > 45s = 空闲 |
| L4 | OSC 0/2 标题、确认提示正则 | 补充当前任务、等待确认 |

`blocked` 判定刻意保守：静默超过 45 秒且尾部出现 `[y/N]`、`Allow` 等模式才升级为红色「需要你」。**token 消耗与工具调用明细在 PTY 层拿不到**，当前版本不提供；要拿到需要给 Agent 套一层发 OSC 7501 的包装脚本。

## 架构

```
Browser (React + xterm.js + CodeMirror)
   │  HTTP REST：工作区 / 会话 / 文件 / 搜索 / Git / 布局 / 设置 / Agent
   │  WebSocket：PTY 字节流、会话状态事件
   ▼
Node.js server (Linux / macOS / Windows)
   ├── node-pty × N        每个会话一个 PTY
   ├── @xterm/headless     服务端无头终端，重连时序列化 ANSI 快照
   ├── status tracker      OSC 扫描 + 活跃度 + 确认提示
   ├── agent registry      内置 catalog + 用户定义合并、版本/健康探测、argv 启动
   ├── search              异步工作区内容扫描（忽略目录 / 二进制 / 大文件 / 时间预算）
   ├── files / git         路径 realpath 校验、porcelain v2、args 数组
   ├── i18n                错误码 + 客户端语言协商（shared/locales 共用字典）
   └── JSON state          工作区、布局、会话元信息、Settings（默认 ~/.local/state/hive）
```

关键实现：

- **快照重连**：服务端维护 `@xterm/headless`，attach 时用 `@xterm/addon-serialize` 输出 ANSI，客户端 `reset()` 后写入，再接收实时字节。比原始字节回放可靠，不会从半个转义序列中间开始。
- **PTY 在服务端**：浏览器断开关闭 WebSocket，PTY 继续跑，输出进 2 MB 环形缓冲。
- **路径安全**：所有文件 API 先 `realpath`，再判断是否落在已注册工作区内，不做字符串前缀比较。
- **Git 安全**：`LANG=C`、`--no-optional-locks`、`GIT_LITERAL_PATHSPECS`、路径走 stdin + NUL 分隔、commit 走 `-F -`，从不拼 shell 字符串。
- **搜索安全**：结果路径只来自工作区相对路径；默认跳过 `.git`、`.hive`、`node_modules`、`dist` 等目录、二进制和超过 1 MB 的文件；命中上限 100（可调）、扫描预算 2 秒，客户端输入变化会 abort 旧请求，服务端检测到断连后提前停止。
- **Agent 启动**：用户定义的 `launch` / `args` 只做 argv 拆分，每个 token 按目标 shell 转义后再写入 PTY；env 只注入 PTY 环境，`HIVE_*` 保留，值不会回传浏览器。
- **错误 i18n**：`HttpError` 携带稳定的 `code` 与可选 `params`，响应体是 `{ code, params, error }`；客户端优先用共享 `errors` 字典翻译，服务端只按 `x-hive-language` 生成回退消息。
- **布局持久化**：服务端保存 tabs / split 树 / 比例 / 会话绑定；跨设备打开会先 reconcile 已失效的会话。
- **Agent 识别**：Settings 发现已安装的可执行文件，终端回车后按 shell 命令的首个可执行名匹配；内置 Agent 只标记已安装且未被禁用的，自定义 Agent 匹配显式别名，不改写输入。

## 与 `TECH_DESIGN.md` 的关系

`TECH_DESIGN.md` v3 的最终形态是 **GPUI 客户端 + Rust agentd + SSH 二进制协议**。这一版**没有**照那个架构实现，原因很直接：

1. 当前环境没有 Rust / GPUI 工具链，先要「做一版看看效果」；
2. 交互层（分屏、拖拽、编辑器、状态语义）用 Web 迭代最快，PRD 的「自研路线」也把 Node + WebSocket + React + xterm.js 列为可行起点；
3. `TECH_DESIGN.md` 里真正值钱的部分——PTY 生命周期、OSC 状态聚合、快照重连、路径/Git 安全规则——已经在这一版里跑通，后续可以迁移到 Rust 内核而不推翻产品决策。

明确未实现/未对齐的部分：

- 没有 alacritty `Processor` / `Term` 引擎，终端渲染是 xterm.js；
- 没有 GPUI 桌面壳、没有 `ssh -W` 二进制协议，远程走浏览器 + SSH 端口转发；
- 服务端是 Node，不是 musl 静态 `agentd`，目标机需要 Node 20+。

## 已知限制

- **服务端重启不保留 PTY 进程**：客户端断开不影响 Agent；服务端进程重启后，会话仍会变成离线记录，但最后一帧终端画面会从快照恢复（T01），布局和名称保留，可一键重启命令。
- **Agent 识别是命令级启发式**：只解析输入行本身，不解析 Agent 内部的工具调用；自定义 Agent 只匹配显式别名。不同 shell / 包装脚本的首个 token 仍可能识别不到。
- **内容搜索不是 IDE 索引**：纯 Node 流式扫描（不依赖 ripgrep），没有符号索引 / LSP、没有替换、没有跨文件全局替换；超大仓库会受命中上限和 2 秒预算限制。
- **多客户端尺寸**：同一会话多个观察者时，PTY 尺寸以最后一次 resize 为准。
- **编辑器多标签是轻量实现**：切换 tab 会重建 CodeMirror 视图，撤销历史不跨 tab 保留；未保存内容在刷新页面后丢失（服务端只持久化布局和会话）。
- **无账号体系**：单 token；已支持轮换、Origin/Host 校验、限流、安全头和脱敏审计，但仍不要直接监听公网地址（T04）。
- **服务端语言只覆盖错误消息**：UI 语言按浏览器保存；新语言需要同时提供 `errors` 字典才能本地化服务端错误，RTL 只预留了 `dir` 入口。
- **Windows 演示 shell**：默认用系统 PowerShell；ConPTY 下部分 TUI 的鼠标模式支持有限，生产建议在 Linux 上跑。
- **Windows 文件权限**：token/快照/state 在 Unix 上设置为 0600，Windows 只能依赖目录 ACL，需自行确认状态目录权限。

## 开发

```bash
pnpm dev          # 服务端 watch + Vite dev server
pnpm typecheck    # tsc
pnpm build        # 产物在 web/dist
pnpm test         # 单元测试（node:test，86 个）
pnpm locales:check # 报告未翻译的 key / 错误码差集
pnpm screenshot   # 用本机 Edge 生成 docs/overview.png
```

目录：

```
server/        HTTP / WS / PTY / 状态 / 文件 / 搜索 / Git / Agent 注册表 / 错误 i18n / 持久化
shared/        前后端共享类型、默认快捷键、Agent 定义校验、语言与错误码字典
shared/locales/  zh-CN / en-US 语言文件（客户端与服务端共用）
src/           React 客户端（store、组件、样式）
bin/           hive-demo 演示 Agent 启动器
scripts/       demo agent、seed、截图、locale 检查
web/dist/      构建产物
```

## 下一步（按 PRD 优先级）

当前版本的状态、已知限制和可并行任务已经拆到：

- [项目现状](docs/STATUS.md)
- [任务索引](docs/tasks/README.md)

路线图摘要：

- **已完成**：T01–T08（快照恢复、文件管理、Git 工作流、认证硬化、触摸/键盘/响应式、全文搜索+多文件编辑器、Agent 注册表、服务端错误 i18n）。
- **P1 待办**：E2E/CI（T09）、Docker/systemd/TLS/备份（T10）、Linux 真实 Agent 长跑回归。
- **P2**：并排 diff、文件树多选、编辑器撤销历史、符号索引、移动端体验打磨。
- **P3**：多主机管理、TLS、systemd/Docker 自启、可选桌面壳（Tauri / Electron）。

## License

MIT。演示脚本与 UI 都是原创；xterm.js、CodeMirror、React 等依赖遵循各自许可证。
