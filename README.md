# CobDeck

> 一个原生、GPU 加速的伪终端工作台。可以开本地 shell，也可以直接 SSH 到远程服务器；每个会话只有**一个**终端状态机，AI 输出再快、窗口随便拖，也不会重复或错乱。
>
> 从旧版升级：首次启动会把旧配置目录 `hive-deck` 复制到 `cobdeck`（便携模式 `.hive-deck` → `.cobdeck`），旧目录保留不动；已保存的 SSH 密码仍可解密。
>
> 产品目标见 [docs/PRD.md](docs/PRD.md)，已确认的产品意图与架构取舍见 [docs/PRODUCT.md](docs/PRODUCT.md)：让 Windows 用户在一个原生工作台里使用远程 Linux 上的 AI Agent 编程。本文描述的是当前实现形态。

![CobDeck overview](docs/overview.png)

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
CobDeck/
├── apps/
│   └── desktop/                 # 原生应用入口与全部 UI
│       ├── src/
│       │   ├── main.rs          # 窗口、日志、启动恢复
│       │   ├── app.rs           # 应用 shell（state/new/i18n/Render）
│       │   ├── app/             # files/scm/search/editor/settings/ssh/remote/
│       │   │                    # dock/keys/modals/panes/palette 等功能模块
│       │   ├── editor_model.rs  # 编辑器 tab / diff 模型
│       │   ├── image_model.rs   # 图片缩放/平移几何
│       │   ├── nav.rs           # Alt+Left/Right 跳转历史
│       │   ├── storage.rs       # 状态文件名（唯一来源）
│       │   ├── clipboard.rs     # Windows CF_HDROP
│       │   └── ui/              # 终端绘制、输入、共用输入框
│       └── resources/           # 内嵌字体、Starship、图标
├── crates/
│   ├── cob-brand/               # 产品名/可执行名/目录名/环境变量的唯一来源
│   ├── cob-agent/               # Agent 目录、进程归属、屏幕清单、状态机
│   ├── cob-layout/              # tab、递归 split、ratio、序列化
│   ├── cob-workspace/           # workspace 列表、root 校验、state.json
│   ├── cob-connections/         # 最近工作区 & 已保存 SSH 会话
│   ├── cob-secret/              # Windows DPAPI 加密的密码/口令
│   ├── cob-fs/                  # workspace 相对路径、原子写、etag
│   ├── cob-fsops/               # 本地/SFTP 共用的文件变更与保存决策
│   ├── cob-git/                 # status/diff/stage/unstage/commit/discard
│   ├── cob-gitcmd/              # 本地/SSH Git 命令构造与参数校验
│   ├── cob-scm/                 # SCM 分组/资源/视图模型
│   ├── cob-explorer/            # 懒加载文件树、嵌套、glob
│   ├── cob-search/              # 全文搜索（literal/regex、大小写、忽略规则）
│   ├── cob-term/                # 纯终端核心：VT、颜色、Frame、按键编码
│   ├── cob-session/             # 单写者 actor、PTY、stream 传输桥、进程探测
│   ├── cob-ssh/                 # SSH 连接、control、exec/SFTP、PTY/shell
│   ├── cob-remote/              # SFTP 远程 workspace 文件系统
│   ├── cob-config/              # settings：语言、主题、字号、快捷键、Agent
│   └── cob-persist/             # 原子 JSON 读写
├── docs/                        # 架构、产品、截图
├── scripts/                     # 构建/运行/测试/签名/dev 脚本
├── Cargo.toml                   # workspace
├── rust-toolchain.toml
└── .cargo/config.toml           # Windows GNU 链接器
```

每个 crate 只负责一件事：`cob-term` 不知道 PTY/SSH，`cob-session` 不知道 GPUI，`cob-ssh` 不知道窗口。`app.rs` 保留为约 4 千行的应用 shell，功能 UI 和动作在 `apps/desktop/src/app/` 的对应模块里。产品名、可执行文件名、配置目录名和环境变量名只在 `cob-brand` 中定义一次。这样后续加分屏、文件树、Git 或换终端内核时，不需要再动终端正确性。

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
   - 调用 `cargo build -p cobdeck`。

   运行日志默认写到 `%LOCALAPPDATA%\cobdeck\cobdeck.log`。

   **改代码后快速看效果**：用 `dev.ps1`，它复用同一套环境，直接 `cargo run`（只重编改动过的 crate，不会整包重来）：
   ```powershell
   .\scripts\dev.ps1               # 编译变化的部分并启动
   .\scripts\dev.ps1 -NoBuild      # 不编译，直接启动上一次生成的 exe（改的是配置/数据时用）
   .\scripts\dev.ps1 -Watch        # 保存即重编重启动（需要 cargo install cargo-watch）
   .\scripts\dev.ps1 -Release      # 用 release 构建
   ```
   Rust 是提前编译的，没有“解释执行”模式，所以改源码必然要重新编译；但增量编译只重编改动的 crate 再链接，不需要单独“先构建 exe、再手动运行”。

   或者手动（PowerShell）：
   ```powershell
   $env:PATH = "C:\msys64\mingw64\bin;$env:PATH"
   $env:CC = "gcc"
   $env:DLLTOOL = "dlltool"
   $env:TEMP = "$PWD\target\tmp"; $env:TMP = $env:TEMP
   cargo run -p cobdeck
   ```

> 为什么不用 WebView：Tauri/Electron 仍然把 HTML 终端塞进窗口，resize 重新排版仍由 xterm.js 负责；而且 Electron 体积与内存都不符合“轻量”。这里从窗口到 VT 都是原生代码。

### 可选：给 exe 签名

```powershell
.\scripts\sign.ps1 -SelfSigned              # 开发用自签名证书（CN=CobDeck Dev）
.\scripts\sign.ps1 -Pfx .\certs\cobdeck.pfx # CA 签发的证书，会提示输入密码
.\scripts\build.ps1 -Release -Sign          # 构建后自动签 target\release\cobdeck.exe
```

签名只证明“谁构建的、文件没被改过”，**不等于**能跳过 SmartScreen：SmartScreen 的信誉是另一套机制，只认受公开信任的 CA 签发、且已有下载信誉的证书（EV 证书建立信誉最快）。所以自签名证书照样会弹“Windows 已保护你的电脑”。开发机上要消掉这个提示，只能关闭 Windows 安全中心 → 应用和浏览器控制 → 基于声誉的保护里的“检查应用和文件”，或者从终端启动 exe（不经过 Explorer 的 SmartScreen 检查）。证书文件（`*.pfx`、`*.cer`、`certs/`）已在 `.gitignore` 里，私钥不要提交。

> 当前 release 的 `cobdeck.exe` 约 **43 MB**（含内嵌字体、Starship 和图标）；不是 Electron 那种“一个窗口几百 MB”，首次启动的内存占用没有重新基准测试。

### MSVC 工具链

安装 Visual Studio Build Tools 的 “Desktop development with C++” 后：

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo run -p cobdeck
```

MSVC 路径不需要 `dlltool`、`libktmw32` 补丁和 MinGW 环境；`scripts/build.ps1` 检测到 MSVC 时会跳过这些步骤。

### Linux / macOS

```bash
cargo run -p cobdeck
```

- Linux 需要 X11/Wayland 开发库与显卡驱动（GPUI 的 Linux 后端）；
- macOS 需要 Xcode Command Line Tools；
- 本地 PTY 使用系统 PTY，SSH 逻辑与 Windows 相同。

## 使用

![CobDeck SSH 连接](docs/ssh.png)

- 启动后先恢复上次的窗口/工作区；首次使用或没有恢复的会话时，点击标签栏 **+**（或 `Ctrl+B c` / 命令面板）新建本地 shell。默认使用内置 Starship 的 `nerd-font-symbols` 预设（随应用内置 CaskaydiaMono Nerd Font Mono，无需系统安装字体），可在设置里切换 7 套 Starship 官方预设；
- 新建 tab 用标签栏的 **+**、`Ctrl+B c` 或命令面板：默认标题按 Herdr 的编号规则取当前工作区里最小的空闲正整数（`1`、`2`、`3`…），本地与 SSH tab 都如此；双击标签可重命名。窗格标题栏只显示当前 shell 类型（如 `bash` / `fish` / `zsh` / `PowerShell 7`，手动重命名时显示新名称），右侧是左右/上下分屏和关闭按钮；
- 右侧是独立纵向布局：打开文件时，编辑器在终端与 FILES/SEARCH/GIT 栏之间展开，不会替换面板；终端与编辑器之间是 1px 分隔线（拖动热区约 9px），鼠标在分隔线附近都能拖动；最右侧竖条切换 FILES / SEARCH / GIT，点击已激活项可收起面板；
- 左侧栏、编辑器、FILES/GIT 栏之间都可以拖动分隔条调宽（双击分屏分隔条恢复 50%）；三个面板宽度都会写入 `settings.json`，下次启动恢复；
- 编辑器标签页：右键标签提供 **关闭标签 / 关闭其他 / 关闭右侧 / 关闭左侧 / 关闭已保存 / 全部关闭**，以及 **复制路径 / 复制相对路径 / 在文件树中显示 / 固定预览标签**；标签过多时只在可见区域显示，鼠标滚轮在标签行上下滚动即左右移动标签（横向滚动也可），最右侧 `▾` 展开已打开文件列表，点击直接切换；关闭最后一个标签时焦点回到终端；
- 编辑器是可编辑即保存的：点击文本即可把光标放到点击位置并直接输入，默认停止输入约 350ms 自动写盘（Settings 可切换 off / after delay / on focus change / on window change 并调整延迟）；关闭文件会先落盘；`Ctrl+S` 仍可手动强制保存；点击已打开的文件只会切回它的标签，不会重新读盘丢掉未保存内容；打开时检测并保留 UTF-8 BOM / UTF-16LE/BE 编码与 LF/CRLF 行尾，状态栏显示当前编码；可选的 preview tab 单击预览、双击固定；外部修改会提示 Reload / Keep / Overwrite（远程文件同样检测：etag 里含内容哈希，同秒同长度的改动也能发现，Reload / Force 在本地和远程都可用），删除后保留为 orphan；退出时所有本地工作区的未保存 buffer 写入 `backups/`，下次启动恢复；图片默认按可用区域等比缩放显示（整张图完整可见），`Ctrl+滚轮`以鼠标位置为中心缩放、滚轮/拖动平移，头部提供 `−` / `+` / `1:1` / 适应 按钮；图片/二进制只读；
- 编辑器支持跨文件的跳转历史：打开文件、点击文本、命令面板跳转都会记一个位置，窗口标题栏正中的 **← / →** 按钮回到上一个/下一个光标位置（没有可跳转的位置时按钮置灰不可点），`Alt+←` / `Alt+→` 与鼠标侧键效果相同，跨文件也能回去；两个组合键在 Settings → Shortcuts 里可以重绑，终端聚焦时 `Alt+←/→` 仍交给 shell；
- 编辑器头部有 **全屏 / 还原** 按钮，全屏时编辑器覆盖整个应用内容区域，`Esc` 或再次点击还原；
- 打开 `.md` 时编辑器头部多一个 **预览 / 编辑** 开关（`Ctrl+Shift+V`，终端聚焦时该组合键仍归终端粘贴）：预览按当前缓冲区渲染标题、段落、**粗体** / *斜体*、行内代码、链接、列表、引用、代码块、表格和分隔线，图片显示替代文字；预览里按面板宽度换行，滚轮滚动，切回编辑时光标位置不变；
- 编辑器里 `Ctrl+F` 打开查找框，`Ctrl+H` 打开并直接展开替换行：支持大小写敏感（`Aa`）、全词匹配（`ab`）、正则（`.*`）和保留大小写（`AB`），`Enter` / `Shift+Enter`（或 ↑ / ↓）逐个跳转，`Esc` 关闭；替换支持 `$1..$99` 捕获组和 `\u/\l/\U/\L` 大小写指令，一次替换（含全部替换）用 `Ctrl+Z` 可整体撤回；匹配项在正文里高亮、当前项用强调色；终端聚焦时 `Ctrl+F` / `Ctrl+H` 仍交给终端（自己的搜索 / 退格）；
- 应用里所有输入框（工作区重命名、Git 提交信息、命令面板、文件搜索、查找/替换）共用同一个输入控件，按键规则一致：`Ctrl+A` 全选、`←` / `→` 移动光标（有选区时先折叠到选区两端）、`Shift+←/→` 扩选、`Home` / `End` 跳到首尾、`Backspace` / `Delete` 删除选区或相邻字符、`Ctrl+C` / `Ctrl+X` / `Ctrl+V` 复制、剪切、粘贴；选中状态下直接输入即可整体替换；
- 底部状态栏最左侧 **⇄ SSH** 是远程入口，行为对齐 VS Code：本地窗口里点它先弹出**远程主机快速选择**（已保存主机 + `Connect to Host…`；远程窗口里额外提供 **打开本地窗口…**）。有已保存密码/私钥的主机点击即重连，否则打开表单补密码；点 `Connect to Host…` 进入主机/用户/端口/认证表单。连接成功会**新开一个绑定该主机的远程窗口**，不在当前本地工作区里加 SSH tab；新窗口优先复用该主机上次 active 的 workspace，主机还没有工作区时才打开登录目录（`~`）作为第一个 workspace，只有无法解析该目录时才回退到远程目录选择器。一个窗口只属于本地或一台远程主机，二者不混用；远程窗口里要回到本地 shell，点 ⇄ 选 **打开本地窗口…**，或按 `Ctrl+Shift+N` / 命令面板 **新建本地窗口** 另开一个本地窗口；不再在侧栏放单独的连接按钮；
- **启动恢复上次场景**（`last-session.json`）：上次最后使用的是本地窗口，启动就恢复本地工作区；上次是远程窗口，启动时直接用已保存凭据重连该主机，并打开该主机上次 active 的远程工作区（不再先落到 local）。重连期间显示 “正在恢复远程会话” 的加载层，可按 `Esc` 或 `留在本地` 取消；缺少已保存凭据或连接失败时回到本地窗口，并打开预填好主机/用户/端口的 SSH 表单；
- 左侧是 **工作区树**：本地窗口里一个 workspace 就是一个本地目录；远程窗口里一个 workspace 是一个远程绝对路径，列表和布局按连接保存到 `remote/<user>@<host>-<port>/` 下，窗口内可像本地一样新建、切换、删除工作区。`+` 添加目录，点击工作区行切换并展开，`▸` / `▾` 折叠/展开该 workspace 下的会话，`×` 移除（只结束该 workspace 的标签页和终端会话，不删除目录；该工作区仍有未保存的本地文件时会拒绝移除，先保存或关闭它们）。每个 workspace 有独立的 tab/窗格/会话；新建 tab 从当前 workspace 根目录启动；分屏以源 pane 当前 shell 所在目录为准（本地读取 shell 进程 cwd，远程通过独立 exec 通道探测登录 shell 的 cwd，失败时回退到 workspace 根）；远程 workspace 根与登录目录不同时，会在新 shell 里写入一行 `cd` 进入该目录（新主机的 `~` 工作区不写命令）；
- 点 `+` 打开添加工作区对话框：本地窗口列出最近打开的 **10 个工作区路径**（`recents.json`）；远程窗口里输入远程目录时会异步列出子目录，点击即可进入下一层，点 `打开` 时先用 SFTP 确认目录存在并把服务器返回的规范路径存为 workspace。SSH 会话在本地列表里显示为 `user@host:/远程目录 (ip)`，用括号里的 IP 区分同名主机，有已保存凭据时点击会直接重连并打开远程窗口。同一个路径重复打开只保留一条并移到最前；
- 工作区展开后直接列出会话，不再单独占用 **SESSIONS** 区域：默认只列出 **正在运行的 Agent 会话**（普通终端 pane 不显示，侧栏因此是一块 Agent 监控面板）；在工作区标题上右键可切换 **显示终端**，该开关按工作区保存到 `state.json`，默认关闭，开启后列出该工作区的全部 pane。Agent 行优先显示 Agent 自己发布的**会话主题**（Claude Code 会把主题写进终端标题，状态符号如 `✳` / `◐` / `⠋` 会被去掉），没有主题、主题等于 Agent 名称或仍是 shell 默认标题时回退为 Agent 名称（如 `Claude Code`），此时不再重复显示 Agent 徽标。每行只显示状态指示灯和标题（不再显示 `工作中` / `等待输入` / `空闲` 等文字状态）；点击其他 workspace 的会话会先切换 workspace。Agent 状态来自多层信号：本地 pane 的后代进程识别（含 `node`/`bun`/python 脚本宿主和 shell 包装链）、SSH pane 的远端进程树探测（在 `sh -c` 中执行 `echo $$` + `ps`，向上定位连接 sshd 为根）、屏幕清单（Claude Code / Codex / Gemini / OpenCode / Cursor / Amp 的 working / blocked / idle 界面）和 OSC 7501/133 集成上报。**进程是唯一的 Agent 归属来源**：输入命令本身不会显示 Agent，只有本地进程树或 SSH 远端探测确认后才出现；没装 CLI 的服务器上输入 `claude` 不会留下假会话。探测不可用（macOS 本地、远端缺 `sh` 或 `ps`）时该 pane 暂时不显示 Agent，也不会回退到输入命令。屏幕上的审批/确认界面会优先标为等待确认。不采集 token 或工具调用历史。Agent 的安装/启停/自定义在 **Settings → Agents**（列出内置 Agent 目录并标注是否已安装，**刷新** 会重新扫描当前本地或 SSH 主机的 PATH），不占用侧栏；
- 右侧 **FILES** 是当前 workspace 的文件树；本地 workspace 用本地文件系统；选中 SSH 窗格时自动切换为远程 SFTP 文件树，支持浏览、打开文本/图片、保存回远端、新建/重命名/删除、上传、下载到 workspace；新建和重命名直接嵌入树行输入（Enter 提交、Esc 取消；点击别处时名称为空则取消、已输入则提交，不会卡在“请输入名称”），文件树获得焦点后支持 `F2` 重命名、`Delete` 删除、`Ctrl+A` 全选可见行、`Ctrl+C/X/V` 复制/剪切/粘贴（本地复制同时写入 Windows 系统剪贴板，可直接粘贴到资源管理器/其他应用），以及 `Ctrl+Z` 撤销本地新建/重命名/复制/移动，Windows/Linux 上删除也能通过 `Ctrl+Z` 从系统回收站还原（macOS 没有可用的回收站还原 API），远程删除永久生效；删除的文件或目录仍被编辑器中未保存的缓冲区占用时会拒绝删除并提示先保存或关闭；树内可把选中行拖到目录/文件/根标题移动，按住 Ctrl/Cmd 拖为复制，目标文件夹自动展开；本地移动遇到同名文件会弹出覆盖/取消/保留两者，复制自动生成 `copy` 名称（远程移动遇到同名文件同样弹出覆盖/取消/保留两者，覆盖会先把目标改名备份、换入失败时回滚；远程新建/上传/拖放遇到同名文件会报错，不会静默覆盖；远程删除仍永久生效，没有回收站）；远程目录复制递归执行，非空目录删除也支持递归；FILES 只渲染可见行（虚拟化），并读取 `.gitignore` 与 `.git/info/exclude`（远程 FILES 不读取远程 `.gitignore`，也不再有额外的 “文件排除” 设置）；从系统拖文件到窗口会复制到本地 workspace（或上传到当前远程目录）；文件树会显示 Git 状态字母（M/A/U…）；开启 `explorer.file_nesting` 后，`explorer.file_nesting_patterns` 里匹配到的相关文件会收进父文件下（VS Code 语法，支持 `${capture}` 和多级嵌套，默认带官方规则），`explorer.badges` 可用 glob 自定义文件角标文字/颜色；排序方式（名称/混合/目录优先/类型/修改时间）和隐藏文件开关在文件区右键菜单里，树上方不再保留过滤行；文件树显示当前编辑器文件（`explorer.autoReveal`）；新建文件/目录、重命名、删除、插入路径、上传/下载、刷新、显示隐藏文件都在文件区域右键菜单里；GIT 面板在同一 SSH 连接上通过 `git -C` 执行远程状态/暂存/提交/分支/拉取；本地和 SSH 模式均支持这些操作；`Ctrl+Shift+E` 折叠/展开右侧栏；
- 把 **FILES 或 GIT** 里的文件行拖到任意终端窗格，会把绝对路径插入该 shell/Agent 的输入行（多选按空格分隔；本地按平台 shell 加引号，SSH 用 POSIX 引号；远程路径拼远程根，Git 路径拼仓库根），并自动聚焦该窗格；拖拽只传路径，不移动或复制文件；
- 右侧 **SEARCH** 是独立的内容搜索视图：输入框左侧 `▸` / `▾` 展开或收起替换行，右侧是 `Aa` / `ab` / `.*` / `AB` 选项和 include/exclude 详情、multiline、context lines 和 maxResults；结果按文件分组并显示每文件命中数，可折叠；`F4` / `Shift+F4` 在命中之间跳转，`Enter` 打开；Replace / Replace All 在本地和远程都可用，替换后结果栏提供一步 **撤销**；远程 context lines 降级（grep 输出无法区分上下文行）；
- 右侧 **GIT** 顶部是 commit message 输入框和 Commit 下拉（Commit / Commit & Push / Sync / Publish / Continue）；提交支持 `Ctrl+Enter`、空消息/长度提示、smart commit、amend、sign-off、提交后 push/sync；下方显示分支、upstream、ahead/behind、staged/changes；逐文件 `+` stage、`−` unstage、`↺` discard（staged 行也支持一键取消暂存并还原整个文件；未跟踪文件按设置移入回收站；点 `↺` 会先弹出确认框），`▤` 打开 hunk 弹窗并按 hunk 暂存/取消暂存，支持 stage all/unstage all；Merge 组提供 `O` / `T` 接受 ours/theirs，`✓` 暂存即标记解决；编辑器 gutter 显示 Quick Diff 标记（新增/修改/删除），点击标记打开 diff；点击文件打开 VS Code 风格的**并排 diff**：左侧是原内容（unstaged 为暂存区、staged 为 HEAD），右侧是当前内容（unstaged 为工作区、staged 为暂存区），两侧按行对齐，新增/删除行使用浅绿/浅红底色，改动字符（包括空格、Tab）用深绿/深红底色块标出；unstaged diff 的右侧就是工作区文件，可直接点击定位光标并输入，停止输入后自动保存并重新对齐 hunk（staged diff 与左侧始终只读）；头部 `↑` / `↓`（或 `F7` / `Shift+F7`、`Alt+↑` / `Alt+↓`）在改动之间快速跳转，每处改动中间的 `→` 可单独撤销这一处，两处改动之间的“N 行未更改”可点击展开上下文；提交后刷新 Git 状态时，对应的并排 diff、hunk 弹窗会自动关闭；点分支可切换、`+` 新建、`×` 删除，右上角 `⋯` 菜单提供 fetch / pull / push / stash；**STASHES** 支持 stash / apply / pop / drop，点击储藏行可在编辑器中查看它的完整 diff（包含 `-u` 储藏进去的未跟踪文件）；下方 **RECENT** 列出最近 15 个提交，点击查看只读 `git show` diff；编辑器支持 `Ctrl+Z` / `Ctrl+Y` 撤销/重做；
- 每个本地 workspace 的 tab/分屏比例/窗格标题/本地 cwd 会写入 `layouts.json`，下次启动自动恢复（本地 shell 仍以当前 workspace 根目录为准，旧布局里记录的目录只作回退；旧版遗留的 SSH pane 不会再在本地窗口恢复）；远程窗口的 workspace 列表按连接写入 `remote/<user>@<host>-<port>/state.json`，启动恢复时打开该主机上次 active 的 workspace 并建立一个新 Shell tab，其他远程工作区从侧栏切换时各自建立新的 SSH 连接；打开的文件、active file 与光标位置写入 `workspace-state.json`，切换 workspace 或重启后恢复；密码/带 passphrase 的私钥可通过添加工作区里的最近 SSH 条目或 SSH 表单顶部的已保存会话一键重连；窗口默认按当前显示器约 70% 的宽高打开（至少 1600×900，并受屏幕可用区域约束），可自由缩放；窗口尺寸、侧栏/编辑器/右侧栏宽度写入 `settings.json`；
- `Ctrl+Shift+P` / `Ctrl+P` 打开命令面板：输入文件名快速打开，或输入 `?关键词` 做全文搜索（结果显示 `path:line`，Enter 跳到对应行；SSH 窗格下改为远端 `grep`）；命令面板也提供 new shell / split / git / SSH / Explain agent state 等动作（Explain agent state 只读展示当前窗格的 agent 来源、状态判定层、命中的屏幕规则、可见证据和集成上报，便于排查误判）；
- `Ctrl+,` 或状态栏左下角 SSH 入口左侧的 **⚙**：切换 English/中文（主窗口、设置、对话框、文件/编辑器/Git/SSH 控件）、调整终端字号、在 **主题** 下选择 UI 主题（终端单元格的前景/背景、ANSI 16 色与光标颜色随主题生效，已经不是固定内置暗色）和 Starship 官方提示符预设、禁用/启用 Agent、注册自定义 Agent、点击快捷键行按新组合键重绑，快捷键页也提供 **恢复默认**（弹窗确认后生效）；**Agent** 页的目录对齐 Herdr 支持的 Agent（Claude Code、Codex、GitHub Copilot CLI、Cursor Agent CLI、OpenCode、Pi、OMP、Droid、Devin CLI、Kimi Code CLI、Kilo Code CLI、Hermes、Qoder CLI、Qwen Code、Letta Code、MastraCode、Grok CLI、Antigravity CLI、Amp、Kiro CLI、Maki、Gemini CLI、Cline、Command Code、Crush、Muse Code、Prime Agent；不再列出内置 demo），未安装的显示 “未安装”，点 **刷新** 重新扫描当前机器/当前 SSH 主机的 PATH，运行中新装的 Agent 无需重启；**Editor & Source Control** 只保留日常会用到的 auto save 模式、删除确认、自动定位、preview tab 和搜索使用 `.gitignore`，并有一键 **恢复默认**（先弹窗确认；其余选项固定使用内置默认值）；设置写入 `settings.json`；文件嵌套与 badge 规则只在 `settings.json` 里配置：`explorer.file_nesting_patterns` 是 `{ "parent": "*.ts", "children": "${capture}.js" }` 数组（`children` 逗号分隔，规则按数组顺序生效），`explorer.badges` 是 `{ "pattern": "*.lock", "label": "L", "color": "#ff8800" }` 数组（`color` 省略则用主题强调色）；
- 会话状态来自 OSC 7501/133 + 输出/静默启发式：`starting / working / thinking / waiting / blocked / idle / exited / error`，只在左侧工作区用彩色指示灯表示，不在窗格标题和状态栏重复显示文字；
- 拖动分隔条调整比例，双击分隔条恢复 50%；
- 标签/窗格标题双击或右键菜单重命名；右键菜单还提供关闭标签、分屏和关闭窗格；
- 前缀键 `Ctrl+B`：`%` 左右分屏、`"` 上下分屏、`x` 关闭窗格、`c` 新 tab、`n`/`p` 切换 tab、方向键切换窗格；终端聚焦时前缀改为 `Ctrl+Alt+B`（`Ctrl+B` 留给 shell 的光标左移）；`Ctrl+Shift+B` 折叠侧栏；前缀会显示在底部状态栏，1.8 秒后自动取消；
- 点击底部状态栏左侧 **⇄ SSH** 先打开远程主机快速选择（已保存主机 / `Connect to Host…`；远程窗口内还有 **打开本地窗口…**）。选择已保存且凭据可用的主机会直接重连，否则进入表单补密码：
  - 用户名默认 **`root`**（可改成任意用户，或从已保存会话带入）；认证方式为 Password、Private key（支持 `~/.SSH/id_ed25519` 等路径，可带 passphrase）或 SSH Agent（使用 OpenSSH agent 中已加载的密钥，Windows 上可回退 Pageant；不保存密码）；
  - `known_hosts` 里的 host key 会正常校验；
  - 第一次连接未知主机时，需要勾选 **Trust a new host key**，才会追加到 `~/.SSH/known_hosts`；key 变化永远拒绝；如果 `known_hosts` 不可写（只读配置、杀毒软件/受控文件夹访问、文件被占用），密钥会改写到应用状态目录下的 `known_hosts`（与 `settings.json` 同级），下次连接直接命中，不再反复询问；两个位置都不可写时本次会话仍按已信任的 key 连接，并在界面上提示"未能保存"；
  - 表单顶部和远程主机快速选择里列出 **已保存会话**（`ssh-sessions.json`），点击会话行即用保存的配置直接连接（不会先弹出配置表单；连接失败时才打开表单显示错误；没有保存密码/私钥的会话会打开表单定位到密码框）；会话行末尾的 `(ip)` 是最近一次连接解析到的对端地址；`🖉` 打开表单编辑该会话（密码/口令留空保留原值，输入新值则替换；改主机/用户/端口会把配置移到新身份），`×` 删除该已保存会话，点击后还有一次确认（密码/口令密文会一并删除，私钥文件本身不动）；
  - 勾选 **保存此会话（密码加密）** 后，连接成功才会写入；密码 / 私钥 passphrase 用 Windows DPAPI 按当前用户和机器加密，文件里只有密文，界面也不会回显已保存的密码；密码输入框留空时自动使用已保存的密码；取消勾选后新连接不再保存密码，但已有会话仍可从列表删除；
  - SSH Agent 认证已接入：Unix 读取 `SSH_AUTH_SOCK`，Windows 先连 OpenSSH 的 `\\.\pipe\openssh-ssh-agent`，不可用时回退 Pageant；依次尝试 agent 里的全部身份。密码服务器如果只提供 keyboard-interactive（PAM 常见），会用同一密码自动应答；需要一次性验证码的交互仍没有独立输入界面。`~/.ssh/config` 的 Host 别名暂不解析。
- 终端支持滚轮回看 scrollback、鼠标拖选后松开自动复制到剪贴板（复制后自动取消高亮）、右键单击直接粘贴（TUI 声明鼠标模式时右键/拖动会转成 xterm 鼠标序列发送给程序）；无选区时 `Ctrl+Shift+C` 复制整个可见区域；粘贴在 Windows/Linux 上用 `Ctrl+V`，macOS 用 `Cmd+V`（`Ctrl+Shift+V` / `Shift+Insert` 在所有平台都始终粘贴）；`Ctrl+V` 采用保守规则：shell 提示符下和 claude/codex 等行内 TUI 里直接粘贴，进入全屏程序（vim、less、nano、emacs、tmux 等切换了备用屏幕）时 `Ctrl+V` 交还给程序自己（vim 的块选择等），要粘贴仍用 `Ctrl+Shift+V` / `Shift+Insert` 或右键；`Ctrl+F` 打开可见区域搜索，Enter/Shift+Enter 跳转；`Ctrl+点击` 打开输出中的 http(s) 链接；
- 终端聚焦时把裸 `Ctrl+字母` 交给 shell（Windows/Linux 上 shell 提示符下的 `Ctrl+V` 例外，用作粘贴；全屏程序里仍原样交给程序），Linux/readline 键位可用：`Ctrl+A` 行首、`Ctrl+E` 行尾、`Ctrl+U` 清空到行首、`Ctrl+K` 清空到行尾、`Ctrl+W` 删除前一个词、`Ctrl+Y` 粘贴（yank）、`Ctrl+P/N` 历史、`Ctrl+R` 反向搜索等；本地 PowerShell 会自动启用 PSReadLine 的 Emacs 模式（默认历史文件不可写时自动改存到应用状态目录/TEMP，避免受限启动下每个命令都报历史文件错误）。命令面板默认就是 `Ctrl+Shift+P`（不用裸 `Ctrl+字母`，因此终端聚焦时也能打开；快捷键可在设置里改，这组组合键始终可用）；
- shell 输入行支持鼠标定位与连续按键：在光标所在行单击（不拖动）会把 shell 自己的光标移到点击处，字符左半格落在字符前、右半格落在字符后，中文/emoji 等宽字符按一个字计算，点击输入行右侧空白则到行尾；焦点不在该窗格时的第一次点击只负责聚焦，全屏程序、声明了鼠标上报的 TUI、向上翻看 scrollback 时不会发送光标移动。按住 `Backspace`、`Delete`、方向键等会按系统键重复率连续生效（文本编辑器同理）。`Ctrl+←` / `Ctrl+→` 按词移动光标，空格和标点都是分词边界（和 cmd / Emacs 一致），按住可连续跳词：本地 PowerShell 由 PSReadLine 绑定，bash/zsh 使用标准 xterm 序列，SSH 到 Linux 时同样可用；中文/emoji 按单元格网格绘制，宽字符不会再把光标和文字挤开；

## 验证

```bash
# 终端核心：基本输出、reflow、快速输出 + 连续 resize 不重复
cargo test -p cob-term

# SSH：进程内 ruSSH server，真实走 TCP / host key / 公钥认证 / PTY / shell / 字节回显
cargo test -p cob-ssh --test ssh_e2e

# 最近工作区 + 已保存 SSH 会话：容量/去重、IP 显示、DPAPI 加密落盘
cargo test -p cob-connections -p cob-secret

# 全部
cargo test --workspace
```

终端核心的两个关键测试：

- `reflow_keeps_content_exactly_once`：300 行编号内容，连续 80→31→120→72 列 resize，每个编号恰好出现一次；
- `interleaved_resize_during_flood_never_duplicates`：8 个不同宽度，每轮 80 行输出后立即 resize，640 个编号全部恰好一次。

发布构建：

```powershell
.\scripts\build.ps1 -Release
# 产物：target\release\cobdeck.exe
```

`profile.release` 目前仍保留 `debug-assertions = true`，GPUI 会走运行时 HLSL 编译，并从**构建机的 Cargo registry 绝对路径**读取 `shaders.hlsl`；因此 `target/release/cobdeck.exe` 不能直接复制到没有该路径的机器，否则会报 `Error creating DirectWriteTextSystem`。正式分发应把 `debug-assertions` 改成 `false`，在构建机安装 Windows SDK 的 `fxc.exe`（或设置 `GPUI_FXC_PATH`），让 shader 在构建时嵌入 exe；临时 shader 补丁和安装程序待办见 [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md)。

## 当前边界

旧版 Web 工作台的能力已经迁移到原生应用；下面这些仍是已知限制：

- IME 预编辑在当前 GPUI 版本不可用；编辑器鼠标选择/Shift 选择仍较基础；
- 远程窗口会在启动时自动重连上次的主机并打开上次 active 的 workspace，但远程 tab/分屏布局不会逐窗格恢复：每个远程 workspace 启动时打开一个新的 Shell tab，其余 tab 需手动新建；远程编辑器也不跨启动恢复；
- 密码加密目前只在 Windows 上使用 DPAPI；其他平台会保存会话但不会保存密码/passphrase，需要重新输入；
- ProxyJump、known_hosts 可视化管理、`~/.ssh/config` 解析还没有；SSH Agent 已支持（OpenSSH agent / Pageant），keyboard-interactive 目前用同一密码自动应答，一次性验证码仍需单独输入界面；
- Agent 状态屏幕清单目前覆盖 Claude Code / Codex / Gemini / OpenCode / Cursor / Amp，其他 agent 使用通用启发式；不做 token 消耗/工具调用历史（已确认的产品取舍）；
- Agent 归属：本地 pane 按 shell 的后代进程识别（Windows ConPTY 没有 Unix 前台进程组，采用与 Herdr Windows 版相同的后代扫描，无法区分同 shell 下的旧 agent 进程）；SSH pane 每 2 秒通过 exec 通道在 `sh -c` 中执行 `echo $$` + `ps`，向上找到连接 sshd 作为根枚举进程（fish 登录 shell 同样可用），探测失败时保持现有状态且不回退到输入命令；主机需提供 `sh` 与可用的 `ps`，且依赖 sshd 每通道 fork 的常见布局，不满足时该 pane 暂时没有 Agent 归属；macOS 本地暂未做进程枚举，本地 pane 不显示 Agent（SSH pane 不受影响）；在本地 pane 里手动 `ssh` / `wsl` / `docker exec` 进入另一层环境后启动的 Agent 不在宿主进程树里，也不会显示（远程场景请用 CobDeck 的 SSH pane）；
- 终端搜索只覆盖可见屏幕，不跨 scrollback；
- 分屏目录：Windows / Linux 本地读取 shell 进程的实时 cwd，跟随手动 `cd`；macOS 本地无法读取进程 cwd，回退到 pane 创建目录。远程分屏需要在服务器上找到交互 shell 并读取其 cwd（Linux `readlink /proc/<pid>/cwd`，或 `lsof` / `pwdx`），探测失败时回退到 workspace 根；
- 终端高度增大时会从 scrollback 回拉行；本地 ConPTY 与 SSH 行为一致，尚未实现 Ghostty 的 ConPTY no-pull（`alacritty_terminal` 未暴露该策略，见 `docs/RESIZE.md`）；
- 远程 FILES 只使用内置依赖目录过滤，不读取远程 `.gitignore`；远程搜索的 context lines 明确降级，因为 grep 输出无法区分上下文行与命中行；
- 系统文件剪贴板：本地 FILES 的**复制**（`Ctrl+C` 或右键 Copy）会同时写入 Windows `CF_HDROP`，可直接粘贴到资源管理器/其他应用；**剪切**（`Ctrl+X`）与 SSH 远程文件只在本应用内部生效（远程路径在本机不存在，剪切到资源管理器还需要 `CFSTR_PREFERREDDROPEFFECT`）；
- SSH 文件拖拽：本地文件拖入窗口只会按当前选中的远程目录上传，不能精确落到悬停目录；远程文件也还不能拖出窗口直接下载到资源管理器。目标见 [docs/PRODUCT.md](docs/PRODUCT.md) 3.2（已记录，未实现）；
- 多仓库/多根 workspace、diff 已暂存侧的 undo 尚未实现；GIT 面板只保留变更/暂存、提交、分支和提交历史，工作树与单文件时间线已移除；
- hot exit 备份覆盖所有本地工作区（包括被 stash 的非活动工作区），备份写入是原子的（临时文件 + fsync + rename），删除工作区时会一并删除它的备份；关闭仍有未保存文件的本地工作区会被拒绝，先保存或关闭这些文件；远程工作区不写本地 hot exit 备份；macOS 没有回收站 restore API，删除撤销会给出明确的不支持提示；
- 少量诊断错误/提示仍为英文；
- 还没有安装包和自动更新；已有自签名/CA PFX 的签名脚本，但正式分发尚未使用受信任证书签名；
- 当前 release 仍依赖构建机的 GPUI shader 源码路径，不能只拷 exe 到干净机器；需要 shader 补丁，或改成 `debug-assertions=false` 后重新构建（Inno Setup 安装包见 TODO）；
- Linux/macOS 的 GPUI 构建尚未在真实机器上回归。

## 路线图

> 近期执行清单以 [docs/VSCODE-PARITY-TODO.md](docs/VSCODE-PARITY-TODO.md) 的 P0–P8 和末尾“待排期”项为准；下面是更长期的产品路线图。

1. **P1 终端体验**：IME、字体缩放、可配置快捷键、编辑器选择与自动滚动。
2. **P2 工作台细节**：可视化 known_hosts、SSH Agent、更多 Agent 元数据。
3. **P3 远程增强**：ProxyJump、多跳、端口转发。
4. **P4 发布**：Windows 安装包、Linux 包、自动更新、CI 矩阵。
5. **可选内核升级**：若引入 Zig 工具链，可把 `alacritty_terminal` 换成 Ghostty 的 `libghostty-vt`，UI 层不需要改。

## License

MIT，见 [LICENSE](LICENSE)。
