# 能力迁移清单（Web → Native）

旧实现：`archive/web-first-2026-10-24`。本文件记录“旧版已实现能力”到原生 Rust 的映射、验收点与进度；外观精修后置。

## 进度总览

| 能力 | 状态 | 原生落点 |
| --- | --- | --- |
| 本地 shell / PTY / resize / scrollback | ✅ | `crates/cob-term-core`, `cob-session` |
| SSH（密码/私钥、known_hosts、PTY/shell/resize） | ✅ | `crates/cob-ssh` |
| 多 tab、新建/关闭/切换 | ✅ | `crates/cob-layout`, `apps/desktop` |
| 递归 split、拖拽 ratio、双击 50%、窗格关闭 | ✅ | `cob-layout`, `app.rs` |
| 标签/窗格双击或右键菜单重命名 | ✅ | `app.rs` + `TextField` |
| 前缀快捷键 + 侧栏折叠 | ✅ | `app.rs` |
| Agent catalog / 本地发现 / Settings 管理 | ✅ | `cob-agent` + Settings → Agents |
| 侧栏按 workspace 分组会话 | ✅ | `collect_sidebar_sessions` |
| 编辑器全屏 / 还原 | ✅ | fullscreen editor overlay |
| OSC 7501 / 133 / 等待正则 / activity / 状态机 | ✅ | `cob-agent` + session actor |
| Agent 自动识别（Enter 命令行） | ✅ | `cob-agent` + session actor |
| 工作区（本地） | ✅ | `cob-workspace` + sidebar |
| 工作区（SSH） | N/A | 旧 Web 本身运行在 SSH 隧道后的服务端；原生直接用 SSH pane 的远程 root 提供远程文件/Git/Agent |
| 布局持久化 / 启动恢复（本地 pane） | ✅ | `layouts.json` |
| 窗口尺寸持久化 / 布局启动恢复 | ✅ | `settings.json` + `layouts.json` |
| 侧栏 / 编辑器 / 右侧栏可拖拽宽度 | ✅ | `settings.json` 保存宽度 |
| 独立纵向编辑器（不替换 FILES/GIT） | ✅ | `app.rs` editor panel |
| 编辑器自动保存 / 关闭前落盘 | ✅ | 350ms debounce + close flush |
| Tab/Pane 右键菜单重命名 | ✅ | `ContextMenuState` + `begin_rename` |
| SSH 入口（工作区 `+` 菜单 / 空白处右键 / `Ctrl+Shift+S` / 命令面板） | ✅ | `shell.rs` + `context_menu.rs` + SSH form |
| SSH pane 布局恢复（公钥） | ✅ | `StoredSsh` + reconnect |
| 密码 SSH / 加密私钥自动恢复 | ⏳ | 需要凭据提示 |
| 文件树（基础浏览/打开） | ✅ | `cob-fs` + right dock |
| 原生编辑器（多 tab、保存、冲突、图片/二进制、撤销/重做） | ✅ | `app.rs` editor |
| 文件新建/重命名/删除 / 路径插入 | ✅ | `cob-fs` + FILES toolbar |
| 文件树 Git 装饰 | ✅ | status badges |
| 文件拖拽（本地复制 / 远程上传） | ⛔ 2026-11-07 移除 | 拖拽上传/下载连同 `ExternalPaths` 传输路径已删除 |
| SSH 远程文件上传/下载 | ⛔ 2026-11-07 移除 | 拖拽上传/下载与右键 Download 均已删除；远程文件仅剩编辑器打开/保存 |
| 全文搜索 / 命令面板 | ✅ | `cob-search` + palette |
| 终端鼠标选择 / 复制选中 / TUI 鼠标上报 | ✅ | `terminal_view` |
| 终端内搜索（可见区域） / 链接 / IME | ✅ / ✅ / ⏳ | `terminal_view` |
| Git（status/stage/unstage/commit/discard/diff） | ✅ | `cob-git` + right dock |
| Git 分支切换 / fetch / pull / push | ✅ | `cob-git` |
| Settings（语言/字号/Agent 禁用/快捷键展示） | ✅ | `cob-config` |
| 核心 UI 中英文（主窗口/设置/对话框/文件/编辑器/Git/SSH） | ✅ | `tr` |
| 工具提示/诊断错误本地化 | ⏳ | 少量英文 |
| 快捷键录制重绑（单组合键） | ✅ | Settings → Shortcuts |
| SSH 远程文件（SFTP 引擎 + e2e） | ✅ | `cob-remote` |
| SSH 远程 FILES 浏览 / 打开 / 保存 | ✅ | `cob-remote` + app |
| SSH 远程 Git 状态/暂存/提交/放弃/分支/远端 | ✅ | `git -C` over `SshControl::exec` |
| SSH 远程文件操作（新建/目录/重命名/删除） | ✅ | `cob-remote` + app |
| SSH 远程 Agent 发现/启动 | ✅ | `command -v` + SSH shell |
| Git 提交历史 / 单提交 diff | ✅ | `git show` |
| Git hunk 级 stage（本地/远程） | ✅ | `diff_hunks` + `git apply --cached -` / `exec_with_stdin` |
| 自定义 Agent 注册 | ✅ | Settings → Agents |
| SSH 远程全文搜索（`?query`） | ✅ | `grep -RInF` over exec |
| SSH 远程图片预览 | ✅ | SFTP bytes + local cache |

## 不可丢的语义（来自旧实现）

### 布局

- 叶子 `{pane_id, session}`；split `{split_id, dir: row|col, ratio 0.15..0.85, first, second}`。
- 新增 split 替换**目标叶子**，不是整个 tab root（旧版曾因此复制子树）。
- 关闭叶子：父 split 只剩一个孩子时折叠；最后一个叶子关闭 → tab 删除；全部 tab 关闭 → 空舞台。
- 每个 tab 记住 active pane；切换 tab 后焦点回到该 pane。
- 标签重命名 trim、空回退；窗格重命名独立于会话名。

### 会话元信息

- `name`、`workspace`、`cwd`、`command`、`createdAt`、`cols/rows`、`exitCode`、`title`、`status`、`statusSince`、`lastOutputAt/lastInputAt`、`bytesOut`、`activity[48]`、`agent`。
- 状态：`starting | working | thinking | waiting | blocked | idle | exited | error`。
- 退出 0 → `exited`；非 0 → `error`；dead 记录保留，可重启。
- 名称去重 `name #2/#3`；重命名 trim ≤80；Agent 自动识别只在 `autoName` 为真时生效。

### Agent

- 内置 catalog + 用户覆盖：覆盖内置时保留 command，union aliases，标记 overridden；自定义只按显式 aliases 识别。
- 发现：绝对路径、PATH、项目 `bin`/`node_modules/.bin`、`~/.local/bin`、`~/.npm-global/bin`、`%APPDATA%\npm`、Cursor、`/usr/local/bin`、`/opt/homebrew/bin`、`COBDECK_AGENT_PATH` × PATHEXT。
- 版本探测 `<exe> --version`，1800 ms，64 KB，最小 allowlist env；缓存 5 分钟；`.cmd/.bat` 和 launch 模板跳过。
- 启动：argv = tokenize(launch) + args，每个 token 按 shell 规则引用；env 只注入子进程，UI 只回显键名。
- 识别：只在 Enter 时，解析行编辑缓冲；支持 `&& \\|\\| ;`、反向扫描、`sudo/command/exec/env`、`npx|bunx|pnpx`、`pnpm|yarn dlx|exec`，剥 `.exe/.cmd/.bat/.ps1`；`exit/logout` 清除。
- 状态优先级：endedAt → exited/error；启动 <2.5 s → starting；OSC 7501 8 s 内优先；输出 <2.2 s → working；等待正则命中且静默 >45 s → blocked，否则 waiting；静默 <45 s → thinking；否则 idle。输入清除 waiting/blocked。
- OSC 7501 JSON `{state|status, task|label, progress}`；OSC 133 `A/C/D`；标题 0/1/2 清理控制字符。

### 文件 / 编辑器 / 搜索 / Git 安全规则

- API 边界只接受 workspace-relative；拒绝绝对路径、`..`、NUL；`realpath` containment，不能字符串前缀；写操作 lstat 不跟随最终 symlink。
- 文件名可移植性：无分隔符、`<>:\"|?*`、控制字符、尾随点/空格、Windows 保留名，≤255。
- 原子写：同目录临时文件 + rename；保留 mode；冲突用 `etag = floor(mtime)-size-sha1[:12]`，不匹配 409，除非 force。
- 2026-11-01 复核：以上三条现在**本地与远程同时成立**。`LocalFs` 与 `RemoteFs` 的 delete/rename/copy 都只解析父目录并用 `symlink_metadata` 判断末级（复制顶层链接直接报错），保存都是“临时文件 → rename 覆盖”，不再先删目标；远程 etag 与本地同构（内容哈希），`write_file_encoded` 带 `force`；Git 路径校验拒绝盘符、ADS 与 `..`，并对 `root.join(path)` 做 canonicalize containment。
- Git 全部 argv，pathspec 走 stdin/NUL，commit message 走 `-F -`，revision 只允许 `HEAD|[0-9a-f]{4,40}`，branch 名严格校验，index 操作串行化，输出脱敏。
- 搜索：忽略目录/隐藏规则、symlink containment、二进制跳过、1 MB/文件、200 字符 query、2 s 预算、取消语义要区分 cancelled 与 timeout。
- 编辑器：打开即 loading、dirty 用 CRLF 归一化比较、保存中继续输入不能被覆盖、冲突 Reload/Force/Cancel、二进制/图片只读、多 tab、全屏、跳转 line/column 高亮。

## 不移植的 Web 层

- token/Origin/限流/loopback 绑定（改为 OS 用户 + SSH host key）
- HTTP REST + 2 条 WebSocket + 3 s 轮询
- `@xterm/headless` + ANSI 快照重连（原生单进程直接持有终端）
- localStorage / 浏览器快捷键 / HTML5 DnD / `window.prompt`
- 服务端 `state.json` 的 token 字段与 `COBDECK_*` 部署配置

## 原生新增/修正

- 布局加载时校验并 normalize，而不是只在保存时拒绝。
- 每个 tab 独立 active pane（旧版切 tab 会丢 active pane）。
- 修复旧版已知 bug：`list truncated` 误报、porcelain 多空格路径、重复打开不刷新、commit diff reload 无效、取消被当成 timeout、编辑器最小宽度不一致。

## 下一阶段顺序

1. Agent Enter 识别 + 自动命名；Agent env/自定义覆盖的 Settings 编辑。
2. `cob-workspace` + config/persistence + 布局恢复。
3. `cob-fs` 本地后端 + 文件树 + 路径插入。
4. `cobdeck-editor`（先只读/diff，再可写）+ 冲突保存。
5. `cob-search` + 命令面板。
6. `cob-git` + Git 面板 + hunk。
7. Settings/快捷键/中英文。
8. `SshControl`（SFTP + exec）→ 远程文件/Git/搜索/Agent；并发/取消/超时测试。

## 验收基线

- `cargo test --workspace` 全绿；布局纯函数单测覆盖 split/remove/swap/serde。
- SSH e2e 回环测试保持通过。
- 每个 UI 能力至少有一个纯逻辑单测 + 一次真实窗口手工回归。
