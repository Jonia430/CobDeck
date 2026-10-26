# hive-deck

> 一个原生、GPU 加速的伪终端工作台。可以开本地 shell，也可以直接 SSH 到远程服务器；每个会话只有**一个**终端状态机，AI 输出再快、窗口随便拖，也不会重复或错乱。

![hive-deck overview](docs/overview.png)

## 技术栈

| 层 | 现在 | 说明 |
| --- | --- | --- |
| 语言 | Rust 2024 | 单一原生进程，无 Node、无浏览器运行时 |
| UI | [GPUI](https://gpui.rs) 0.2.2 | GPU 渲染（Windows 走 Direct3D 11 / DirectWrite），原生窗口、键盘与 IME 基础 |
| 终端内核 | `alacritty_terminal` 0.26 | VT 解析、网格、scrollback、**resize reflow** |
| 本地 PTY | `portable-pty` 0.9 | Windows ConPTY / Unix PTY |
| SSH | `russh` 0.64（ring） | 纯 Rust SSH，PTY + shell + resize；known_hosts 校验 |
| 异步 | Tokio | SSH 连接与通道任务 |
| 测试 | `cargo test` | 终端 reflow / 快速输出 + resize 压测；SSH 端到端回环 |

> 旧版是 Web-first 原型（React 19 + xterm.js + CodeMirror + Vite + Node 24 + node-pty + WebSocket）。它已经完整保留在 Git 里，不再位于工作树：标签 `archive/web-first-2026-10-24`。取回方式见 [docs/legacy-web.md](docs/legacy-web.md)。

## 为什么不再用 Web

旧版不是“页面不好看”，而是**同一个会话同时存在两个终端模拟器**：

- 浏览器里的 xterm.js；
- 服务端的 `@xterm/headless`，用于断线快照。

窗口拖动时，浏览器先 `fit()`，WebSocket 再把新尺寸发给服务端；服务端改自己的 headless 网格、序列化 ANSI 快照，客户端 `reset()` 后重放，同时实时字节还在继续到达。只要 AI 正在高速输出，重放和实时流就会交错，出现重复行、半行、错位。断线重连的快照机制也有同样的窗口。

新版把这个问题从架构上消掉，而不是调参数：

- **一个会话一个 actor 线程**，只有它持有 VT 状态；
- UI 只接收**完整快照帧**，从不解析、从不重放字节；
- resize 和输出进入**同一个有序队列**，resize 前先消化已到达的输出，再对网格做 reflow，最后通知 PTY/SSH；
- 帧发布是 latest-wins，快速输出时中间帧可以被丢弃，但字节永远不会被丢弃或重放。

更细的说明：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 和 [docs/RESIZE.md](docs/RESIZE.md)。

## 目录结构

```text
hive-deck/
├── apps/
│   └── desktop/                 # 原生应用入口、窗口、侧栏、tab、SSH 表单
│       └── src/
│           ├── main.rs
│           ├── app.rs
│           ├── runtime.rs       # 进程级 Tokio runtime（SSH 长任务）
│           └── ui/
│               ├── terminal.rs      # GPUI 终端绘制（只画 Frame）
│               ├── terminal_view.rs # 输入、滚动、剪贴板、焦点
│               └── text_field.rs    # SSH 表单的轻量输入框
├── crates/
│   ├── hive-agent/              # Agent catalog/发现/状态机（OSC 7501/133）
│   ├── hive-layout/             # tab、递归 split、ratio、序列化
│   ├── hive-workspace/          # workspace 列表、root 校验、state.json
│   ├── hive-fs/                 # workspace 相对路径、原子写、etag、文件树数据
│   ├── hive-git/                # status/diff/stage/unstage/commit/discard
│   ├── hive-config/             # settings：语言、字号、Agent 禁用、快捷键
│   ├── hive-search/             # 全文搜索（literal/regex、大小写、忽略规则）
│   ├── hive-term/               # 纯终端核心：VT、颜色、Frame、按键编码
│   ├── hive-session/            # 单写者 actor、本地 PTY、stream 传输桥
│   ├── hive-ssh/                # SSH 连接、共享 control、exec/SFTP、PTY/shell
│   └── hive-remote/             # SFTP 远程 workspace 文件系统
├── docs/                        # 架构、resize 说明、截图
├── scripts/                     # Windows GNU 构建脚本
├── Cargo.toml                   # workspace
├── rust-toolchain.toml
└── .cargo/config.toml           # Windows GNU 链接器
```

每个 crate 只负责一件事：`hive-term` 不知道 PTY/SSH，`hive-session` 不知道 GPUI，`hive-ssh` 不知道窗口。这样后续加分屏、文件树、Git 或换终端内核时，不需要再动终端正确性。

## 构建与运行

### Windows（推荐：Rust GNU，无需 Visual Studio）

需要：

1. **Rust GNU 工具链**
   ```powershell
   rustup toolchain install stable-x86_64-pc-windows-gnu
   rustup default stable-x86_64-pc-windows-gnu
   ```
2. **MinGW-w64 GCC + binutils**（`gcc.exe`、`dlltool.exe`）。安装 MSYS2 后：
   ```powershell
   C:\msys64\usr\bin\pacman.exe -S --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-binutils
   ```
   也支持绿色版目录，设置 `MINGW_PREFIX` 指向 `...\mingw64`。
3. **一键构建**
   ```powershell
   .\scripts\build.ps1 -Run
   ```
   如果执行策略阻止脚本：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1 -Run
   ```
   脚本会：
   - 把 MinGW 加入 `PATH`，设置 `CC` / `DLLTOOL`；
   - 把 `TEMP` 指到 `target\tmp`（cc-rs 在部分 Windows 账户下会拒绝写用户 Temp）；
   - 把 `libktmw32.a` 复制进 Rust GNU sysroot（GPUI 依赖的 `windows` crate 需要它）；
   - 调用 `cargo build -p hive-deck`。

   运行日志默认写到 `%LOCALAPPDATA%\hive-deck\hive.log`。

   或者手动（PowerShell）：
   ```powershell
   $env:PATH = "C:\msys64\mingw64\bin;$env:PATH"
   $env:CC = "gcc"
   $env:DLLTOOL = "dlltool"
   $env:TEMP = "$PWD\target\tmp"; $env:TMP = $env:TEMP
   cargo run -p hive-deck
   ```

> 为什么不用 WebView：Tauri/Electron 仍然把 HTML 终端塞进窗口，resize 重新排版仍由 xterm.js 负责；而且 Electron 体积与内存都不符合“轻量”。这里从窗口到 VT 都是原生代码。

> 当前这台 Windows 机器上，`--release` 产物约 **15.5 MB**，启动后工作集约 **61 MB**；不是 Electron 那种“一个窗口几百 MB”。

### MSVC 工具链

安装 Visual Studio Build Tools 的 “Desktop development with C++” 后：

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo run -p hive-deck
```

MSVC 路径不需要 `dlltool`、`libktmw32` 补丁和 MinGW 环境；`scripts/build.ps1` 检测到 MSVC 时会跳过这些步骤。

### Linux / macOS

```bash
cargo run -p hive-deck
```

- Linux 需要 X11/Wayland 开发库与显卡驱动（GPUI 的 Linux 后端）；
- macOS 需要 Xcode Command Line Tools；
- 本地 PTY 使用系统 PTY，SSH 逻辑与 Windows 相同。

## 使用

![SSH connect](docs/ssh.png)

- 启动后默认打开一个本地 PowerShell / `$SHELL` 会话；默认使用内置 Starship 的 `nerd-font-symbols` 预设（随应用内置 CaskaydiaMono Nerd Font Mono，无需系统安装字体），可在设置里切换 7 套 Starship 官方预设；
- 新建 tab 用标签栏的 **+**、`Ctrl+B c` 或命令面板；窗格标题栏有左右/上下分屏和关闭按钮；
- 右侧是独立纵向布局：打开文件时，编辑器在终端与 FILES/GIT 栏之间展开，不会替换 FILES/GIT；终端与编辑器之间是 6px 分隔条，鼠标在整条分隔条上都能拖动；最右侧竖条切换 FILES / GIT，点击已激活项可收起面板；
- 左侧栏、编辑器、FILES/GIT 栏之间都可以拖动分隔条调宽（双击分屏分隔条恢复 50%）；三个面板宽度都会写入 `settings.json`，下次启动恢复；
- 编辑器是可编辑即保存的：点击文本即可把光标放到点击位置并直接输入，停止输入约 350ms 自动写盘；关闭文件会先落盘；`Ctrl+S` 仍可手动强制保存；点击已打开的文件只会切回它的标签，不会重新读盘丢掉未保存内容；图片默认按可用区域等比缩放显示（整张图完整可见），`Ctrl+滚轮`以鼠标位置为中心缩放、滚轮/拖动平移，头部提供 `−` / `+` / `1:1` / 适应 按钮；图片/二进制只读；
- 编辑器支持跨文件的跳转历史：打开文件、点击文本、命令面板跳转都会记一个位置，窗口标题栏正中的 **← / →** 按钮回到上一个/下一个光标位置（没有可跳转的位置时按钮置灰不可点），`Alt+←` / `Alt+→` 与鼠标侧键效果相同，跨文件也能回去；两个组合键在 Settings → Shortcuts 里可以重绑，终端聚焦时 `Alt+←/→` 仍交给 shell；
- 编辑器头部有 **全屏 / 还原** 按钮，全屏时编辑器覆盖整个应用内容区域，`Esc` 或再次点击还原；
- 打开 `.md` 时编辑器头部多一个 **预览 / 编辑** 开关（`Ctrl+Shift+V`，终端聚焦时该组合键仍归终端粘贴）：预览按当前缓冲区渲染标题、段落、**粗体** / *斜体*、行内代码、链接、列表、引用、代码块、表格和分隔线，图片显示替代文字；预览里按面板宽度换行，滚轮滚动，切回编辑时光标位置不变；
- 底部状态栏最左侧 **⇄ SSH** 是连接入口：未连接时显示 `SSH`，当前窗格是 SSH 时显示 `user@host`；不再在侧栏放单独的连接按钮；
- 左侧是单一 **工作区树**：一个 workspace 就是一个本地目录；`+` 添加目录，点击工作区行切换并展开，`▸` / `▾` 折叠/展开该 workspace 下的会话，`×` 移除（只结束该 workspace 的标签页和终端会话，不删除目录）。每个 workspace 有独立的 tab/窗格/会话；新建 tab、分屏和恢复的本地 shell 都从当前 workspace 根目录启动；
- 工作区展开后直接列出会话，不再单独占用 **SESSIONS** 区域：每行显示状态点、会话标题和状态（`工作中` / `等待输入` / `出错`；`空闲` 只显示状态点），SSH 会话额外标记 `ssh`；点击其他 workspace 的会话会先切换 workspace。Agent 的安装/启停/自定义在 **Settings → Agents**，不占用侧栏；
- 右侧 **FILES** 是当前 workspace 的文件树：本地 workspace 用本地文件系统；选中 SSH 窗格时自动切换为远程 SFTP 文件树，支持浏览、打开文本/图片、保存回远端、新建/重命名/删除、上传、下载到 workspace；从系统拖文件到窗口会复制到本地 workspace（或上传到当前远程目录）；文件树会显示 Git 状态字母（M/A/U…）；头部只保留根路径，新建文件/目录、重命名、删除、插入路径、上传/下载、刷新、显示隐藏文件都在文件区域右键菜单里；GIT 面板在同一 SSH 连接上通过 `git -C` 执行远程状态/暂存/提交/分支/拉取；本地和 SSH 模式均支持这些操作；`Ctrl+Shift+E` 折叠/展开右侧栏；
- 右侧 **GIT** 顶部是 commit message 输入框和 **✓ Commit / Commit & Push** 两个按钮；下方显示分支、ahead/behind、staged/changes；逐文件 `+` stage、`−` unstage、`↺` discard，`▤` 查看并按 hunk 暂存/取消暂存，支持 stage all/unstage all、提交、提交并推送、点击文件查看 unified diff；点分支可切换分支，`F/P/↑` 分别 fetch/pull/push；下方 **RECENT** 列出最近 15 个提交，点击查看只读 `git show` diff；编辑器支持自动保存、`Ctrl+Z` / `Ctrl+Y` 撤销/重做；
- 每个 workspace 的 tab/分屏比例/窗格标题/本地 cwd/SSH 主机与公钥路径会写入 `layouts.json`，下次启动自动恢复（本地 shell 仍以当前 workspace 根目录为准，旧布局里记录的目录只作回退）；SSH 使用公钥认证时会重新连接（密码/带 passphrase 的私钥暂不自动重连，会回退成新的本地 shell）；窗口默认 1600×900，可自由缩放；窗口尺寸、侧栏/编辑器/右侧栏宽度写入 `settings.json`；
- `Ctrl+K` / `Ctrl+P` 打开命令面板：输入文件名快速打开，或输入 `?关键词` 做全文搜索（结果显示 `path:line`，Enter 跳到对应行；SSH 窗格下改为远端 `grep`）；命令面板也提供 new shell / split / git / SSH 等动作；
- `Ctrl+,` 或侧栏 **⚙ Settings**：切换 English/中文（主窗口、设置、对话框、文件/编辑器/Git/SSH 控件）、调整终端字号、从下拉框选择 Starship 官方提示符预设（Starship 默认 / Pure 极简双行 / Pastel Powerline / Tokyo Night / Gruvbox Rainbow / Catppuccin Powerline / 纯文本符号，原样使用 Starship 仓库的 TOML；内置 Nerd Font，切换后立即刷新当前本地终端；也可关闭回系统默认）、禁用/启用 Agent、注册自定义 Agent、点击快捷键行按新组合键重绑；设置写入 `settings.json`；
- 会话状态来自 OSC 7501/133 + 输出/静默启发式：`starting / working / thinking / waiting / blocked / idle / exited / error`，会显示在侧栏、窗格标题和状态栏；
- 拖动分隔条调整比例，双击分隔条恢复 50%；
- 标签/窗格标题双击或右键菜单重命名；右键菜单还提供关闭标签、分屏和关闭窗格；
- 前缀键 `Ctrl+B`：`%` 左右分屏、`"` 上下分屏、`x` 关闭窗格、`c` 新 tab、`n`/`p` 切换 tab、方向键切换窗格；终端聚焦时前缀改为 `Ctrl+Alt+B`（`Ctrl+B` 留给 shell 的光标左移）；`Ctrl+Shift+B` 折叠侧栏；前缀会显示在底部状态栏，1.8 秒后自动取消；
- 点击底部状态栏左侧 **⇄ SSH** 打开连接表单：
  - Password 或 Private key（支持 `~/.ssh/id_ed25519` 等路径，可带 passphrase）；
  - `known_hosts` 里的 host key 会正常校验；
  - 第一次连接未知主机时，需要勾选 **Trust a new host key**，才会追加到 `~/.ssh/known_hosts`；key 变化永远拒绝；
  - 密码不会持久化，只存在当前连接的内存里；
  - SSH Agent 认证暂未接入。
- 终端支持滚轮回看 scrollback、鼠标拖选后松开自动复制到剪贴板（复制后自动取消高亮）、右键单击直接粘贴（TUI 声明鼠标模式时右键/拖动会转成 xterm 鼠标序列发送给程序）；无选区时 `Ctrl+Shift+C` 复制整个可见区域，`Ctrl+Shift+V` 粘贴（Windows/Linux；macOS 用 `Cmd+C/V`）；`Ctrl+F` 打开可见区域搜索，Enter/Shift+Enter 跳转；`Ctrl+点击` 打开输出中的 http(s) 链接；
- 终端聚焦时把裸 `Ctrl+字母` 交给 shell，Linux/readline 键位可用：`Ctrl+A` 行首、`Ctrl+E` 行尾、`Ctrl+U` 清空到行首、`Ctrl+K` 清空到行尾、`Ctrl+W` 删除前一个词、`Ctrl+Y` 粘贴（yank）、`Ctrl+P/N` 历史、`Ctrl+R` 反向搜索等；本地 PowerShell 会自动启用 PSReadLine 的 Emacs 模式（默认历史文件不可写时自动改存到应用状态目录/TEMP，避免受限启动下每个命令都报历史文件错误）。命令面板在终端里用 `Ctrl+Shift+P` 打开；

## 验证

```bash
# 终端核心：基本输出、reflow、快速输出 + 连续 resize 不重复
cargo test -p hive-term

# SSH：进程内 russh server，真实走 TCP / host key / 公钥认证 / PTY / shell / 字节回显
cargo test -p hive-ssh --test ssh_e2e

# 全部
cargo test --workspace
```

终端核心的两个关键测试：

- `reflow_keeps_content_exactly_once`：300 行编号内容，连续 80→31→120→72 列 resize，每个编号恰好出现一次；
- `interleaved_resize_during_flood_never_duplicates`：8 个不同宽度，每轮 80 行输出后立即 resize，640 个编号全部恰好一次。

发布构建：

```powershell
.\scripts\build.ps1 -Release
# 产物：target\release\hive-deck.exe
```

`profile.release` 目前保留 `debug-assertions = true`，让 GPUI 走运行时 HLSL 编译，这样没有 Windows SDK 的 `fxc.exe` 也能出 release。装了 Windows SDK、想预编译 shader 的话，把 `Cargo.toml` 里该行改成 `false` 即可。

## 当前边界

旧版 Web 工作台的能力已经迁移到原生应用；下面这些仍是已知限制：

- IME 预编辑在当前 GPUI 版本不可用；编辑器鼠标选择/Shift 选择仍较基础；
- 密码 SSH、带 passphrase 的私钥 SSH 不会自动恢复（公钥 SSH 会）；
- SSH Agent 认证、ProxyJump、known_hosts 可视化管理还没有；
- 终端搜索只覆盖可见屏幕，不跨 scrollback；
- 少量诊断错误/提示仍为英文；
- 还没有安装包、签名、自动更新；
- Linux/macOS 的 GPUI 构建尚未在真实机器上回归。

## 路线图

1. **P1 终端体验**：IME、字体缩放、可配置快捷键、编辑器选择与自动滚动。
2. **P2 工作台细节**：可视化 known_hosts、SSH Agent、更多 Agent 元数据。
3. **P3 远程增强**：ProxyJump、多跳、端口转发。
4. **P4 发布**：Windows 安装包、Linux 包、自动更新、CI 矩阵。
5. **可选内核升级**：若引入 Zig 工具链，可把 `alacritty_terminal` 换成 Ghostty 的 `libghostty-vt`，UI 层不需要改。

## License

MIT，见 [LICENSE](LICENSE)。
