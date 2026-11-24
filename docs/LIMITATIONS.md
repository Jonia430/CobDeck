# 当前边界

本文是 [README](../README.md) 中“当前边界”的完整列表。

当前已知限制：

- IME 预编辑在当前 GPUI 版本不可用；编辑器鼠标选择/Shift 选择仍较基础；
- **（Windows，gpui 0.2.2 及更早）搜狗等 off-the-spot 输入法在组合态下无法用 Backspace/Enter 等键编辑拼音**（2026-11-24 定位；2026-11-25 已随 gpui-fast 0.1.19 修复）：搜狗把拼音画在自己的候选窗，不向应用发送 `WM_IME_COMPOSITION` / marked text，`TerminalView` 的 `ime_composition_active` 兜底因此不会触发。根因在 GPUI 0.2.2 的 Windows 窗口过程：IME 想拦截的按键以 `WM_KEYDOWN` + `VK_PROCESSKEY` 送达，GPUI 用 `ImmGetVirtualKey` 还原真实 VK 后派发给应用；CobDeck 把 Backspace/Enter/Escape/方向键当终端按键消费并 `stop_propagation`，GPUI 就不再调用 `TranslateMessage`，按键永远到不了 IME。表现为组合拼音时按 Backspace 删不掉拼音（反而可能删掉终端里已有的字），Enter 直接把当前输入发给 shell 而不是提交候选。应用层拿不到“本次按键是 `VK_PROCESSKEY`”这一信息，无法可靠绕过；临时规避是改用微软拼音（on-the-spot，会发送组合串，走现有 `is_composing` 路径），或先用空格/Esc 提交组合再编辑。上游已在 [zed#41259](https://github.com/zed-industries/zed/pull/41259)（commit `2ead8c4`，2025-11-05，修复 [zed#36736](https://github.com/zed-industries/zed/issues/36736)）改为忽略 `VK_PROCESSKEY`、始终让 `TranslateMessage` 把键交给 IME；crates.io 上 gpui 最新仍是 0.2.2（2025-10-22），不含该修复。升级到含修复的 gpui，或按 `vendor/alacritty_terminal` 的做法给 gpui 打最小补丁（Windows `events.rs` 的 `handle_keydown_msg` / `handle_syskeydown_msg`）后删除此条。**现状（2026-11-25）**：master 已换用 gpui-fast 0.1.19，其 `gpui-fast-windows` 不再用 `ImmGetVirtualKey` 还原 `VK_PROCESSKEY`（等同 zed#41259 的行为）；在虚拟机 dev 构建中已人工确认组合态 Backspace 正常，Enter / 微软拼音 / 英文键盘仍列在 `LIBGHOSTTY-VT-TODO.md` 的回归清单里。旧 gpui 0.2.2 构建（`backup/gpui-official`）上仍需切微软拼音或先用空格/Esc 提交；
- 远程窗口会在启动时自动重连上次的主机并打开上次 active 的 workspace，但远程 tab/分屏布局不会逐窗格恢复：每个远程 workspace 启动时打开一个新的 Shell tab，其余 tab 需手动新建；远程编辑器也不跨启动恢复；
- 密码加密目前只在 Windows 上使用 DPAPI；其他平台会保存会话但不会保存密码/passphrase，需要重新输入；
- `~/.ssh/config` 已支持 `Host` / `HostName` / `User` / `Port` / `IdentityFile`（含通配与否定）；ProxyJump、`Match` 块、known_hosts 可视化管理还没有。SSH 认证支持密码、私钥和 OneKey（可复用的标签 + 用户名 + 加密密码），不再支持 SSH Agent；keyboard-interactive 目前用同一密码自动应答，一次性验证码仍需单独输入界面；
- Agent 状态屏幕清单目前覆盖 Claude Code / Codex / Gemini / OpenCode / Cursor / Amp，其他 agent 使用通用启发式；不做 token 消耗/工具调用历史（已确认的产品取舍）；
- Agent 归属：本地 pane 按 shell 的后代进程识别（Windows ConPTY 没有 Unix 前台进程组，采用与 Herdr Windows 版相同的后代扫描，无法区分同 shell 下的旧 agent 进程）；SSH pane 每 2 秒通过 exec 通道在 `sh -c` 中执行 `echo $$` + `ps`，向上找到连接 sshd 作为根枚举进程（fish 登录 shell 同样可用），探测失败时保持现有状态且不回退到输入命令；主机需提供 `sh` 与可用的 `ps`，且依赖 sshd 每通道 fork 的常见布局，不满足时该 pane 暂时没有 Agent 归属；macOS 本地暂未做进程枚举，本地 pane 不显示 Agent（SSH pane 不受影响）；在本地 pane 里手动 `ssh` / `wsl` / `docker exec` 进入另一层环境后启动的 Agent 不在宿主进程树里，也不会显示（远程场景请用 CobDeck 的 SSH pane）；
- 终端搜索（`Ctrl+F`）覆盖可见屏幕与 scrollback，按行匹配、大小写不敏感；结果上限 2000 条，输出持续滚动时最多每 250 ms 重新扫描一次，刚到达的输出在极短时间内可能尚未反映到高亮和计数。命中可以跨越软折行（`vt-ghostty` 后端，高亮覆盖所有涉及的屏幕行）；大小写折叠在 `vt-ghostty` 后端对非 ASCII 用 lower/upper/title 变体近似（库只折叠 ASCII），混合大小写的非 ASCII 词（如 `éCOLE`）可能搜不到；
- shell 历史补全记录在 CobDeck pane 里按 Enter 提交的单行命令（本机 `history/local.json`，每个 SSH 主机 `history/<user>@<host>-<port>.json`）；启动时导入 PowerShell PSReadLine 历史，SSH 窗口首次连接时导入该主机的 bash/zsh/fish 历史（一次，之后的新命令靠 Enter 记录）。多行粘贴和在外部终端里*之后*执行的命令不会进入列表；不同主机、本机与远端之间互不混用。补全前缀来自对输入行的镜像，遇到镜像无法复现的编辑（shell 自己的反向搜索、行内预测接受等）时会改从网格重新读取；仍无法确定时 `Tab` 退回 shell 自己的补全。全屏程序 / tmux / **Agent 界面在屏幕上** / shell 下仍有子进程运行（例如 `npx`、`npm init`、REPL 或安装器提示）时不启用，Tab 和输入始终交给该进程；被禁用时每个 pane 第一次按 Tab 会在日志里写一行 `history completion disabled in this pane: 原因 (agent=…, status=…, rule=…)`；
- 终端响铃是可视的（面板边框短暂闪烁），不发声；像素尺寸查询只支持 CSI 14 t（文本区），CSI 16 t（单元格）底层 alacritty_terminal 不解析；
- 分屏目录：Windows / Linux 本地读取 shell 进程的实时 cwd，跟随手动 `cd`；macOS 本地无法读取进程 cwd，回退到 pane 创建目录。远程分屏需要在服务器上找到交互 shell 并读取其 cwd（Linux `readlink /proc/<pid>/cwd`，或 `lsof` / `pwdx`），探测失败时回退到 workspace 根并提示；窗格标题栏的 **以此目录打开工作区** 使用同一套探测和超时预算，但探测失败时会提示错误，不会误开 workspace 根；
- 终端高度增大时会从 scrollback 回拉行；默认的 alacritty 后端本地 ConPTY 与 SSH 行为一致，尚未实现 Ghostty 的 ConPTY no-pull（`alacritty_terminal` 未暴露该策略，见 `RESIZE.md`）；`vt-ghostty` 后端本地 ConPTY 已按 no-pull 接线；
- **（`vt-ghostty` 后端）收窄到 20 列以下时的顶部折行**：pane 比 `PTY_MIN_COLS` 更窄时，PTY 仍保持 20 列，ConPTY 的 20 列重绘在更窄的网格里折行并上滚，提示符开头会被推进 scrollback。alacritty 后端用 `reveal_wrapped_top_line` 把视图边界往回移一行，libghostty-vt 1.0.1 没有对应的网格改写接口，所以 Ghostty 后端只保证内容不丢失（向上滚动可见、拉宽后提示符完整）。宽度不小于 20 列时两个后端一致；
- Claude Code 的 classic（内联）渲染器在宽度变化后会把整段对话重放进 scrollback（两份内容折行宽度不同），这是上游行为（[#84247](https://github.com/anthropics/claude-code/issues/84247) / [#98411](https://github.com/anthropics/claude-code/issues/98411) / [#46834](https://github.com/anthropics/claude-code/issues/46834)），Windows Terminal 等同样复现；CobDeck 只保证字节不重复、不丢失，不能用去重掩盖它。需要 resize 也不重复时，在 Claude 里执行 `/tui fullscreen`（或 `CLAUDE_CODE_NO_FLICKER=1 claude`），详见 `RESIZE.md`；
- FILES 列表如实显示磁盘内容：不读取 `.gitignore` / `.git/info/exclude`，也不按 `target`/`node_modules` 等依赖构建目录过滤（唯一过滤是「显示隐藏文件」开关、`.git`/`.hg`/`.svn` 元数据目录和每目录 2,000 项上限；搜索、快速打开和文件 watcher 仍跳过依赖目录）。远程 FILES 因此不再为列表读取 ignore 文件、也不再应用设置里的搜索排除项（省掉每次列目录的 SFTP 往返）；远程**搜索**仍不读取 `.gitignore`，只使用内置依赖目录与设置排除项。远程搜索的 context lines 已通过 `grep -C` 返回并解析（`./path-line-text`），与本地使用同一套结果渲染；
- 系统文件剪贴板：本地 FILES 的**复制**（`Ctrl+C` 或右键 Copy）会同时写入 Windows `CF_HDROP`，可直接粘贴到资源管理器/其他应用；**剪切**（`Ctrl+X`）额外写入 `Preferred DropEffect = DROPEFFECT_MOVE`，从资源管理器/桌面粘贴时移动文件；SSH 远程文件只在本应用内部生效（远程路径在本机不存在）；
- 远程删除（FILES 删除、剪切/移动覆盖、GIT 丢弃未跟踪文件）是永久的：SFTP 没有回收站，也没有可用的撤销记录。GIT 面板在“丢弃未跟踪文件到回收站”开启时会拒绝远程 `git clean` 并提示改用 FILES 删除（该对话框会明确说明不可恢复）。SSH 窗口的储藏（stash）界面暂不可用，菜单会标记并在操作时给出提示；
- Markdown 预览中的链接点击后用系统浏览器打开；GIF/APNG/动画 WebP 预览上限为 500 帧且总解码像素不超过 3200 万，超出时拒绝预览而不是交给解码器；
- **SFTP 传输入口已全部移除**（2026-11-07 产品决定）：不再支持从资源管理器拖文件进 FILES 上传、把远程文件拖出到资源管理器/桌面，也不再提供 FILES 右键 **Download file…**。远程文件仍可在编辑器中打开/保存，文件树、Git 与搜索正常使用；FILES/GIT 行拖到终端 pane 插入路径、树内拖动移动/复制等应用内拖拽保留。SFTP 的读写原语仍在库层（编辑器保存、文件创建等使用），但没有面向用户的批量上传/下载入口；
- 多仓库/多根 workspace 尚未实现；GIT 面板只保留变更/暂存、提交、分支和提交历史，工作树与单文件时间线已移除；
- hot exit 备份覆盖所有本地工作区（包括被 stash 的非活动工作区），备份写入是原子的（临时文件 + fsync + rename），删除工作区时会一并删除它的备份；关闭仍有未保存文件的本地工作区会被拒绝，先保存或关闭这些文件；远程工作区不写本地 hot exit 备份；macOS 没有回收站 restore API，删除撤销会给出明确的不支持提示；
- 应用自己生成的提示与错误均已通过 `tr` 本地化；Git/SSH/文件系统等后端直接返回的错误文本（如 `git` 的 stderr、russh 的错误）可能仍为英文；
- 提示符完全由系统 shell 决定：CobDeck 不内置、也不注入 Starship；系统里已安装的 Starship / oh-my-posh 等由 shell 自己的配置加载，未安装时显示系统原有提示符；
- 还没有安装包和自动更新；已有自签名/CA PFX 的签名脚本，但正式分发尚未使用受信任证书签名。下载的 zip 解压出的 exe 会带 Mark-of-the-Web，双击时由 Windows SmartScreen 提示“未知发布者”（exe 清单本身是 `asInvoker`，不需要管理员）。开发机可对解压后的 exe 执行 `Unblock-File`，或从终端启动以跳过 Explorer 的 SmartScreen；要彻底消除提示只能使用受信任 CA 的代码签名证书；
- 本地删除默认移入系统回收站。若当前进程写不了 `$Recycle.Bin`（沙箱/低完整性、网络盘、安全软件阻止写探测），CobDeck 不会静默永久删除：删除会失败并提示，或由 Windows 在真正永久删除前再确认一次；探测只是提示，最终以 Shell 的结果为准；
- Linux/macOS 的 GPUI 构建尚未在真实机器上回归。
