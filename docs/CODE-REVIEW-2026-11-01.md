# CobDeck 全仓代码评审报告

| 项 | 值 |
|---|---|
| 日期 | 2026-11-01 |
| 分支 | `feat/vscode-parity` |
| 基线提交 | `ca57fe6`（工作树内容，含未提交修改） |
| 范围 | 67 个 `.rs` 文件 + Cargo 清单 + `rust-toolchain.toml` + `.cargo/config.toml` + `scripts/*.ps1`，共 8 组约 57,300 行 |
| 评审模式 | no-spec（不启用 Acceptance Auditor），重点：**代码封装/分层** + **潜在 bug** |
| 方法 | 8 组 × 4 个独立评审层：blind hunter、edge-case hunter、verification-gap、encapsulation auditor；共 32 个评审员 |
| 结果 | 原始发现 500+；按根因归并后台账 452 条；本报告收录 210 个可行动问题簇 |

### 证据等级

- ✅ **已复核**：父会话读取了实际代码，确认坏结果会发生。
- ☑ **层证据**：评审员给出了精确 `file:line` 与触发条件，父会话未二次逐行复核。
- ⚠ **未决**：证据不足以确认，需复现或进一步检查。

> 行号基于评审时的工作树快照；后续修改可能造成偏移。

---

# 0. 结论摘要

1. **有 25 个 P0 级问题**，其中 3 个可直接让应用崩溃/冻结，多个可静默丢失用户数据（文件、未保存缓冲区、远程保存结果）。
2. **远程与本地是两套实现，不是一套实现 + 两种传输**。两者已经漂移：stage 语义、smart commit、Commit & Push、搜索选项、搜索结果范围、stash、冲突检测、错误处理均不一致。
3. **封装问题集中在 7 个根因**：双实现、god shell、多源真相、不变量靠约定、安全边界分裂、生命周期归属不清、UI 线程阻塞。
4. **测试无法发现上述回归**：resize 并发、远程命令、编辑器保存竞态、布局恢复、热退出、图片守卫、快捷键优先级等关键路径均无测试。

---

# 1. 修复路线图

| 阶段 | 内容 | 包含 |
|---|---|---|
| **Phase 1** | 崩溃与数据丢失 | P0-01 ~ P0-13 |
| **Phase 2** | 安全与远程一致性 | P0-14 ~ P0-25 |
| **Phase 3** | 封装重构（先抽公共层，再修漂移） | ENC-01 ~ ENC-07 |
| **Phase 4** | 测试补齐与低危清理 | TEST-01 ~ TEST-25、P1 表中的低危项 |

**原则：** Phase 1 每一项都必须附带回归测试；Phase 3 的重构不要与 Phase 1/2 的功能修复混在同一个提交里。

---

# 2. P0 详细（必须立即修）

## P0-01 Markdown 预览死循环 ✅

- **位置：** `apps/desktop/src/markdown.rs:427-459`
- **触发：** 文档中出现以 `|` 开头、但下一行不是表格分隔符的行（例如 `| a |`，或文件末尾的孤立表格行）。
- **机制：** 表格分支要求“首行 `|` + 下一行分隔符”；不满足时进入段落分支。段落循环在 `line.starts_with('|')` 处 `break`，但 `index` 没有前进，外层 `while index < lines.len()` 永远在同一行循环。
- **后果：** `parse()` 在 UI 线程由 `render_markdown_preview` 调用，整个窗口冻结，无法恢复。
- **修复：** 段落分支在 break 前若自己没消费任何行，至少消费当前行（或让外层统一 `index += 1`）；更稳妥的是把“块起始判定”抽成单一函数，分派与终止共用。
- **回归测试：** `parse("| not a table\nplain\n")` 必须在有限时间内返回；表头不带前导 `|` 的 GFM 表格也返回有限结果。

## P0-02 终端搜索中文必崩 ✅

- **位置：** `apps/desktop/src/ui/terminal_view.rs:287-321`
- **触发：** 搜索词或终端行含非 ASCII 字符（例如搜索“中”）。
- **机制：** `offset` 是字节偏移，但每次前进 `needle.chars().count()`；`lower[offset..]` 落在多字节字符中间即 panic。列号又用 `chars().count()` 计算，与网格列不是同一坐标。
- **后果：** GUI 进程 panic 退出。
- **修复：** 用 `lower.match_indices(&needle)` 或 `find` 后按 `needle.len()` 前进；字节偏移转列号时按 `frame.cell()` 的字符/宽字符规则换算。
- **回归测试：** 搜索“中”不得 panic；含宽字符的行中高亮列必须与 `Selection` 网格坐标一致。

## P0-03 编辑器查找大小写折叠越界崩溃 ✅

- **位置：** `apps/desktop/src/find.rs:33-39`
- **触发：** 文本同时包含“缩短”和“增长”的小写映射，且总字节长度恰好不变（如 `ẞ`→`ß` 少 1、`İ`→`i̇` 多 1）。
- **机制：** `lowered.len() == text.len()` 被当作“偏移可直接复用”的充分条件；实际上边界会移动。返回的 range 应用到原文后不在 char boundary 上。
- **后果：** `cursor_line_column` 的 `&self.text[..cursor]` 或 `StyledText` 在下一帧 panic（当时 release 仍开 debug-assertions；2026-11-04 起 release 已关闭）。
- **修复：** 复用前校验每个匹配端点都是原文字符边界；否则走 `scan_ignore_case`。简单做法：只在 `text.is_ascii()` 时启用快路径。
- **回归测试：** `find_matches("ẞİ", "i", false, false, false)` 的所有 range 必须 `is_char_boundary`。

## P0-04 本地删除/重命名/复制跟随符号链接 ✅

- **位置：** `crates/cob-fs/src/lib.rs:673-712,812-831,902-920`
- **触发：** 对工作区内指向文件/目录的符号链接执行 `delete`、`rename`、`copy`。
- **机制：** 三者都调用 `resolve_read`，它会 `fs::canonicalize` 末级组件。`delete` 随后 `symlink_metadata` 看到的是真实目标（非链接）。递归删除链接会 `remove_dir_all` 真实目录。
- **后果：** 删除一个链接 = 永久删除其目标内容；重命名链接 = 移动目标并留下悬空链接；复制链接 = 复制目标数据。模块文档“末级组件从不跟随”与实现相反。
- **旁证：** `delete_to_trash` 使用 `resolve_parent`，行为正确，说明两套语义并存。
- **修复：** 变更类操作统一使用 `resolve_parent` + `symlink_metadata`；链接本身用 `remove_file`/`rename` 处理。读操作保留 `resolve_read`。
- **回归测试：** 分别创建“链接指向工作区内文件/目录/外部/悬空”四种情况，断言删除只删链接、重命名只移动链接、复制复制链接本身或明确拒绝。

## P0-05 本地保存“先删后改名”导致丢文件 ✅

- **位置：** `crates/cob-fs/src/lib.rs:558-564`
- **触发：** 写入已有文件时，`remove_file(target)` 成功、`fs::rename(temp,target)` 失败（权限、杀软锁定、磁盘满）。
- **后果：** 原文件已删除、新内容仍留在 temp；用户数据丢失。仅 `flush()`，无 `sync_all`，崩溃时还可能留下空文件。
- **修复：** Unix 直接 `rename` 覆盖；Windows 用 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` 或 `ReplaceFileW`；失败时保留原文件并清理 temp。写入后 `sync_all`（或明确不做持久性承诺）。
- **回归测试：** 模拟 rename 失败（只读目标/只读父目录），断言原文件仍存在。

## P0-06 远程删除/重命名/复制跟随符号链接 ✅

- **位置：** `crates/cob-remote/src/lib.rs:605-617,478-526,528-562`
- **触发：** 远程路径末级是符号链接。
- **机制：** `resolve_read` 先 `sftp.canonicalize(abs)`，返回的是链接目标；`delete/rename/copy` 都基于该目标操作。
- **后果：** 与 P0-04 相同，且远程无回收站；`copy` 的文档声称“符号链接被跳过”，实际已跟随。
- **修复：** 变更类操作解析父目录并 `lstat` 末级；链接本身用 `remove_file`/`rename`。
- **回归测试：** `sftp_e2e` 增加“链接指向目录/文件/悬空”的删除、重命名、复制用例。

## P0-07 远程保存“先删后改名” ✅

- **位置：** `crates/cob-remote/src/lib.rs:448-463`
- **触发：** `sftp.remove_file(target)` 后 `sftp.rename(temp,target)` 失败。
- **后果：** 原文件消失；`try_exists(...).unwrap_or(false)` 把权限错误当作“不存在”。
- **修复：** 优先使用服务器支持的 `posix-rename@openssh.com`；否则保留备份，rename 失败时回滚；不要把 `Err` 折叠成 `false`。
- **回归测试：** 假服务器的 rename 失败路径必须保留目标。

## P0-08 远程编辑器保存先返回成功 ✅

- **位置：** `apps/desktop/src/app/editor.rs:1342-1390`
- **触发：** 远程文件有未保存修改，用户按 Ctrl+S/关闭标签/关闭窗口，SFTP 写入尚未完成或失败。
- **机制：** `save_file_at` 启动异步写后立即 `return true`；`close_editor_at` 依据该 `true` 移除标签。完成回调按 `path` 查找编辑器，找不到就静默丢弃失败。同名文件若已重开，回调会把旧保存结果写到新标签的 `original/etag`。
- **后果：** 关闭远程脏标签会永久丢失内容；重开同名文件的缓冲区可能被旧快照覆盖。
- **修复：** 以标签唯一 id + 保存代次匹配；增加 in-flight 标记；关闭前等待保存完成或显式提示；失败必须保留标签并显示错误。
- **回归测试：** 保存失败 + 关闭标签，断言标签仍在且内容未丢；保存完成前重开同名文件，断言旧结果不覆盖新标签。

## P0-09 远程“新建文件”截断已有文件 ✅

- **位置：** `apps/desktop/src/app/files.rs:1631-1634`
- **触发：** 远程 FILES 中新建一个已存在的文件名。
- **机制：** 远程分支用 `fs.write_file(&path, b"")`；`RemoteFs::write_bytes` 无存在性检查，直接删除后改名。本地分支用 `create_file`，返回 `Exists`。
- **后果：** 同名远程文件被清零且无提示。
- **修复：** 远程分支改用 `create_file`/`create_new` 语义（SFTP `create_new` 或先 `lstat`），已存在则报错。
- **回归测试：** 新建同名文件必须返回 Exists 且原内容不变。

## P0-10 远程上传/拖放静默覆盖 ✅

- **位置：** `apps/desktop/src/app/files.rs:279-283,335-341`
- **触发：** 上传或拖放的文件名在远程已存在。
- **后果：** 静默覆盖；本地路径会先检查并提示。
- **修复：** 上传/拖放统一走“存在性检查 + 冲突命名/确认”的共享函数。
- **回归测试：** 远程同名文件上传必须提示或生成 `copy` 名，不能覆盖。

## P0-11 删除文件丢弃未保存缓冲区 ✅

- **位置：** `apps/desktop/src/app/files.rs:1818-1822,1931-1934,1987`
- **触发：** 删除一个在编辑器中打开且有未保存修改的文件/目录。
- **机制：** `forget_editors_under` 只做 `retain`，不检查 `dirty()`、不尝试保存、不提示。
- **后果：** 唯一副本被删除；之后无法恢复。
- **修复：** 删除前对脏缓冲区走“保存/放弃/取消”流程；至少拒绝删除并提示。
- **回归测试：** 脏编辑器 + 删除，断言编辑器内容保留或操作被取消。

## P0-12 关闭工作区丢失未保存内容 ✅

- **位置：** `apps/desktop/src/app/workspaces.rs:611-652,292-325`
- **触发：** 关闭当前工作区；或退出应用时存在已 stash 的其他工作区。
- **机制：** `remove_workspace` 直接清 `workspace_states`、杀 pane、清编辑器，从不调用 `write_hot_exit_backups`；热备份只处理 `active_id`。
- **后果：** 非活动工作区的未保存缓冲区全部丢失；删除工作区时连备份文件都不存在。
- **修复：** 工作区切换/关闭/退出前对所有空间执行热备份；删除工作区时删除对应备份；备份写入原子化。
- **回归测试：** 两个工作区各有脏文件 → 关闭其中一个 → 另一个的内容重启后可恢复。

## P0-13 Actor 正常退出被二次标记为 killed ✅

- **位置：** `crates/cob-session/src/actor.rs:556-557,679,792-814`
- **触发：** 子进程正常退出，actor 收到 `Feed::Exit(code)`。
- **机制：** `handle_feed` 调用 `finish(code,false)` 并返回 `false` 结束循环；`run` 循环后又无条件 `publish_now()` + `finish(None,true)`。第二次 `tracker.exit(None,true)` 把状态覆盖为 killed，并多发一次 Meta/Frame（`Exited` 事件有 `exited` 保护只发一次）。
- **后果：** 正常退出的 pane 被显示为 killed；状态/事件重复。
- **修复：** `finish` 幂等化：已 `exited` 时直接返回；`run` 末尾只在未 finished 时调用。
- **回归测试：** 正常退出断言 Meta 的 exit code 与 killed=false；事件计数为 1。

## P0-14 远程 SCM 与本地语义分裂 ✅

- **位置：** `apps/desktop/src/app/scm.rs:1801-1809,2135-2141,2169-2172`
- **已验证的四处：**
  1. 远程 stage 执行 `git -C <root> add -- <paths>`，本地 `GitRepo::stage` 是 `git add -A -- <paths>`。含删除的 section 在远程会 “pathspec did not match”，整段失败。
  2. 远程 smart commit 的 `StageTracked` 执行 `git add -u`，而不是只 stage `smart_commit_decision` 过滤后的路径；`git add -u` 会把未解决的冲突标记为已解决。
  3. 远程 commit 在结果返回前就清空 `git_message`/`git_amend`；失败时用户输入的消息丢失。
  4. 远程分支 `return` 在 `post_commit_command` 之前；`git_commit_and_push` 临时改设置后调用 `git_commit`，但因提前 return，**Commit & Push 在远程只 commit 不 push**。
- **修复：** 先抽一个“SCM 动作”层（本地/远程只提供传输原语），让 stage/commit/discard 的成功后处理共享。
- **回归测试：** 远程删除文件 stage；冲突下 smart commit；commit 失败保留消息；Commit & Push 产生 push 调用。

## P0-15 多窗口连接/设置整文件互相覆盖 ✅

- **位置：** `apps/desktop/src/app/connections.rs:21-27,118-152`；`apps/desktop/src/app.rs:1967`
- **触发：** 同时打开本地窗口与 SSH 窗口（或多本地窗口）。
- **机制：** 每个窗口在构建时 `Connections::load` 一次，之后任何 `remember/update_ip/remove/save_recent` 都把整份内存快照写回；`recents.json`/`ssh-sessions.json` 是全局文件。
- **后果：** 一个窗口保存的 recent/SSH 配置会被另一个窗口的旧快照抹掉；settings/theme 同样（`settings.rs:54-78,312`）。
- **修复：** 采用 `workspaces.rs` 的 merge-write 模式（读盘 → 合并 → 写盘），或加文件锁/单写者。
- **回归测试：** 两个 `Connections` 实例交替保存，断言双方条目都保留。

## P0-16 SSH 连接无超时，取消无效 ✅

- **位置：** `apps/desktop/src/app/ssh.rs:107-190,673-676`
- **触发：** 连接被黑洞/认证卡住；或用户点 Cancel。
- **机制：** `connect_session` 无 deadline（restore 路径有 20s）；`close_ssh` 只改 UI 标志，不取消已 spawn 的任务。
- **后果：** 表单永久 busy；取消后仍会打开远程窗口。
- **修复：** 给 `connect_session` 加整体超时；连接任务持有 cancellation token/generation，取消后丢弃结果。
- **回归测试：** 连接挂起时 Cancel 必须清理 `busy` 且不打开窗口。

## P0-17 主题调色板到不了终端单元格 ✅

- **位置：** `crates/cob-term-core/src/terminal.rs:97,111,259`；`apps/desktop/src/ui/terminal.rs` 渲染 `cell.fg/bg`
- **触发：** 切换到任意非默认主题。
- **机制：** `Terminal::new` 固定 `Palette::default()`；`set_palette` 全仓无调用者；`Command` 无调色板变体。`frame()` 用内置调色板预解析每个单元格颜色，主题只影响画布填充与光标。
- **后果：** 13/14 个主题的终端文字/背景仍是内置暗色；程序查询 OSC 4/10/11 得到用户未选择的调色板。
- **修复：** 增加 `Command::SetPalette` 或把调色板放入 `SessionConfig`；主题切换时推送到 actor。或者让 `FrameCell` 携带语义色、由渲染层解析（二选一，见 ENC-03）。
- **回归测试：** 非默认 `Palette` 下断言 `frame().cell()` 的 fg/bg；主题切换后断言单元格颜色变化。

## P0-18 Git 包含校验是词法黑名单 ✅

- **位置：** `crates/cob-git/src/lib.rs:1987-1998`
- **触发：** 调用者传入 `C:/x`、`C:\x`、`file:stream`，或仓库内符号链接目录。
- **机制：** `check_rel` 只拒绝 `..`、前导 `/`/`\`/`-`、NUL；无 canonicalize。`root.join("C:/x")` 在 Windows 直接替换根；符号链接组件可逃逸。
- **后果：** hunk revert/file read 可读写删工作区外文件；安全策略比 `cob-fs` 弱。
- **修复：** 复用 `cob-fs` 的 canonicalize + `is_inside`；对变更路径解析父目录后校验。不要两套包含策略。
- **回归测试：** 绝对盘符、ADS、符号链接组件三种输入必须 BadPath。

## P0-19 远程工作区根为 `/` 时完全不可用 ✅

- **位置：** `crates/cob-remote/src/lib.rs:686-691`
- **机制：** `"/etc".strip_prefix("/")` 得到 `"etc"`，不以 `/` 开头 → `is_inside` 恒假。
- **后果：** 选择 `/` 作为远程工作区后所有操作报 BadPath。
- **修复：** 增加 `root == "/"` 分支；补一个 `is_inside("/", "/etc") == true` 的单测。

## P0-20 `sign.ps1` 会删除用户既有证书 ✅

- **位置：** `scripts/sign.ps1:40-42,76-79`
- **触发：** 传入 `-Pfx`，且该证书此前已存在于 `Cert:\CurrentUser\My`。
- **机制：** `Import-PfxCertificate` 总会给 `$imported` 赋值；`finally` 无条件删除该 thumbprint。
- **后果：** 用户原本安装的代码签名证书被永久移除。
- **修复：** 导入前记录 thumbprint 是否已存在；只删除本次新建的证书。

## P0-21 远程 Replace All 只改显示结果且不刷新编辑器 ✅

- **位置：** `apps/desktop/src/app/search.rs:568-583,825`
- **后果：** 远程“全部替换”只处理当前结果集（≤100 条）；本地重扫全工作区。已打开的远程编辑器不重载，下一保存撞 etag 冲突。
- **修复：** 远程 Replace All 复用 `cob_search::replace_all` 的语义（在远程执行等价的全量替换），成功后重载受影响的远程编辑器。
- **回归测试：** 结果被截断时 Replace All 仍覆盖全部匹配；打开的远程文件替换后缓冲区更新。

## P0-22 远程冲突检测弱且无法解决 ✅

- **位置：** `crates/cob-remote/src/lib.rs:403-446`；`apps/desktop/src/app/editor.rs:1347-1351`
- **问题：**
  - etag = 秒级 mtime + size，同秒同大小编辑检测不到。
  - `RemoteFsError::Conflict` 被转成字符串，从不设置 `file.conflict`，没有 Reload/Force 横幅。
  - 远程 `write_file_encoded` 无 `force` 参数，Force 按钮无效。
- **修复：** 统一 etag 生成（抽到 `cob-fs` 共享）；远程 API 增加 `force`；编辑器远程分支映射 `Conflict` → `ConflictState`。
- **回归测试：** 读 → 改 → 带旧 etag 写返回 Conflict → Force 写入成功；冲突横幅出现。

## P0-23 模态与快捷键状态机分裂 ✅

- **位置：** `apps/desktop/src/app/panes.rs:27-45`；`apps/desktop/src/app/keys.rs:321-338`
- **问题：** `modal_is_open()` 漏掉 `pending_move_conflict`、`context_menu`、`theme_menu_open`、`prompt_menu_open`、`branch_input`、`recording_shortcut`。快捷键门控只抑制 5 个 editor-only 动作，其余快捷键在模态下照常执行。
- **后果：** 对话框后可以新建 shell、保存、切换 dock；移动冲突框后 FILES 快捷键仍作用于树。
- **修复：** 建立单一“键盘所有者”状态机；`modal_is_open` 由同一个枚举派生，而不是手写布尔组合。
- **回归测试：** 对每个模态断言 `capture_key` 只路由给它，快捷键不执行。

## P0-24 命令面板从聚焦终端默认不可达 ✅

- **位置：** `apps/desktop/src/app/keys.rs:319-323`
- **机制：** `is_readline_control_key` 在终端聚焦时吞掉所有 Ctrl+字母；默认只绑定 `Ctrl+K`/`Ctrl+P`；`Ctrl+Shift+P` 因精确修饰符匹配不命中。
- **后果：** 文档/注释宣称的 `Ctrl+Shift+P` 实际不可用；终端用户无法打开命令面板。
- **修复：** 为命令面板绑定终端可用的 chord（如 `Ctrl+Alt+P`），或让 `Ctrl+Shift+P` 在部分匹配时优先于 readline 透传。
- **回归测试：** 终端聚焦时按快捷键能打开面板。

## P0-25 热退出备份非原子且泄漏明文 ✅

- **位置：** `apps/desktop/src/app/workspaces.rs:292-325`
- **问题：** `std::fs::write` + `let _`（写入中途失败会截断备份）；删除工作区不删除 `backups/<id>.json`，已移除工作区的脏文件明文永久留在磁盘。
- **修复：** temp + fsync + rename；工作区删除时删除对应备份；必要时加密或收紧权限。
- **回归测试：** 备份写入失败不破坏旧备份；删除工作区后备份不存在。

---

# 3. P1 分类清单

> 证据列：✅ 已复核 / ☑ 层证据 / ⚠ 未决。修复方向只给出关键点，具体实现按 ENC 章节的统一方案进行。

## 3.1 终端 / 会话核心（TERM）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| TERM-01 | 背压契约未实现：feed/command 使用无界 channel | `crates/cob-session/src/actor.rs:326,365,366,403` | 内存无上限增长，“actor 慢时背压到达 PTY”不成立；改为有界队列，读取线程阻塞 | ✅ |
| TERM-02 | `SessionHandle` 公开可变状态 | `actor.rs:47-87` | 任何持有者可改写 meta、替换 frames、偷走事件；字段私有 + 方法 + 单一消费者约束 | ☑ |
| TERM-03 | `Feed::Eof` 是空操作；Exit 可能先于尾部字节 | `actor.rs:603,678,214,487` | 尾部输出丢失；Eof 应触发 finish 或在 Exit 后 drain | ✅ |
| TERM-04 | 命令与输出不是同一有序队列 | `actor.rs:505-521,579-601` | `select!` 公平性决定顺序；Paste/Focus 可能读到过期 modes；统一队列或为每个命令加 drain | ✅ |
| TERM-05 | 尺寸钳制三处不一致 | `actor.rs:602-604`；`cob-term-core/terminal.rs:171-173`；`cob-ssh/lib.rs:692-696` | 网格 2×1、PTY 0×0；让 Terminal 成为唯一钳制者并返回实际尺寸 | ✅ |
| TERM-06 | `frame()` 消费 bell 且不改 generation | `cob-term-core/terminal.rs:259,334` | latest-wins 丢弃帧时 bell 丢失；不能靠 generation 判断新帧；bell 双路径且 UI 不消费 | ☑ |
| TERM-07 | OSC 颜色索引映射错误 | `cob-term-core/terminal.rs:153-161` | 256/257/258 应映射 fg/bg/cursor，当前全返回 fg | ☑ |
| TERM-08 | 宽字符光标未校正 | `cob-term-core/terminal.rs` frame() | 光标画在 spacer 半边；参考 alacritty RenderableCursor | ☑ |
| TERM-09 | `Frame` 丢 hyperlink / underline_color；零宽字符截断为 2 | `cob-term-core/frame.rs` | OSC 8 链接、SGR 58 无法渲染；渲染文本与检测文本不一致 | ☑ |
| TERM-10 | `FrameCell.style` 与已解析颜色重复应用 | `cob-term-core/frame.rs` | dim/inverse/hidden 可能被应用两次；明确“颜色已解析”或移除字段 | ☑ |
| TERM-11 | 括号粘贴注入 | `cob-term-core/input.rs:232-242` | 文本含 `ESC[201~` 可提前结束粘贴并注入按键；过滤 ESC | ☑ |
| TERM-12 | 鼠标编码缺修饰符、模式折叠、坐标钳 255 | `cob-term-core/input.rs` | Ctrl/Shift 点击丢失；经典协议上限 223 | ☑ |
| TERM-13 | 单元格像素尺寸恒为 0 | `cob-term-core/terminal.rs:145-153` | CSI 14/16 回复 0×0；由 UI 提供 metrics | ☑ |
| TERM-14 | `publish_now` 绕过 8ms 节流（Scroll） | `actor.rs:614-622,805-815` | 滚轮每事件分配整帧；统一走 publish | ✅ |
| TERM-15 | `FrameSink.wake` 投递无测试 | `actor.rs:72-75`；`terminal_view.rs:51-67` | 删除 wake 后 UI 冻结但测试全绿 | ☑ |
| TERM-16 | reader/waiter 线程 spawn 错误被丢弃；读错误当 EOF | `actor.rs:447-476` | pane 无输出/永无 Exited；处理错误并 kill backend | ☑ |
| TERM-17 | 滚轮滚动无效果断言 | `cob-term-core/terminal.rs:240-253` | 方向写反测试仍绿 | ☑ |
| TERM-18 | kitty 键盘协议文档与实现不符 | `cob-term-core/input.rs` 模块文档 | 文档声称已识别但未实现；修正文档或实现 | ☑ |
| TERM-19 | OSC 标题/OSC 52 端到端无测试 | `cob-term-core/terminal.rs:50-64,126-166` | 标题驱动 Agent 状态与复制可静默失效 | ☑ |

## 3.2 Agent 状态（AGT）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| AGT-01 | 本地 pane 忽略用户 Agent 设置 | `actor.rs:331` | 自定义 Agent 永不标记、禁用项仍标记；把 registry 放入 SessionConfig | ✅ |
| AGT-02 | 进程 watcher 3 次失败永久停止，且 Err 与 shell-gone 混算 | `crates/cob-session/src/process.rs:65-84` | 瞬时错误后本会话再无归因；分开计数并只对 shell 缺失停止 | ☑ |
| AGT-03 | watcher 每会话全表扫描；BFS 只取前 128 个 | `process.rs` | N 个 pane = N 次全量扫描；深层 Agent 不可见 | ☑ |
| AGT-04 | 非 Windows/Linux 静默不支持 | `process.rs` | macOS 永远无本地归因，无日志/文档 | ☑ |
| AGT-05 | 状态三份副本 | `actor.rs:86,484,552-559` | tracker/meta/事件不同步；单一来源或明确权威 | ✅ |
| AGT-06 | 两套 OSC 标题解析器 | `cob-term-core/terminal.rs`；`cob-agent/status.rs` | 标题与终端显示可不同；从 cob-term-core 消费事件 | ☑ |
| AGT-07 | `waiting` 被每个非空 chunk 覆盖 | `cob-agent/status.rs` feed | 5 分钟 latch 失效 | ☑ |
| AGT-08 | OSC 7501 task 未过滤控制字符 | `cob-agent/status.rs` parse_osc | 终端输出可注入换行/控制字符到状态 | ☑ |
| AGT-09 | `set_agent` 无条件清空 screen 检测/诊断 | `cob-agent/status.rs` | 进程扫描每次清空状态；无变化时提前返回 | ☑ |
| AGT-10 | `probe_version` 先取首行后看退出码；读线程不 drain | `cob-agent/discover.rs` | 非零退出被当成有效版本；子进程可阻塞 | ☑ |
| AGT-11 | `find_executable` 相对路径按 CWD；绝对路径不试 PATHEXT | `discover.rs` | Windows 找不到 `claude.exe` | ☑ |
| AGT-12 | detect 规则 30/41 无断言；alias 表硬编码 | `cob-agent/detect.rs` | 删除规则/改别名不失败；从 catalog 派生 | ☑ |
| AGT-13 | `demo` 永不为 true；demo 路径不可达 | `definition.rs`、`discover.rs` | 死路径 | ☑ |
| AGT-14 | `AGENT_LIMITS.id/env_key` 不可达 | `definition.rs` | 改常量无效 | ☑ |
| AGT-15 | `validate_definition` 不校验 icon 控制字符；非法颜色静默替换 | `definition.rs:149-150` | 控制字符进入渲染；设置无法定位错误字段 | ☑ |
| AGT-16 | `quote_shell_token`：cmd 的 `%`/`!`；POSIX 反斜杠 | `definition.rs:151,346` | 参数被展开/吞掉 | ☑ |
| AGT-17 | catalog 描述仅中文，label 仅英文 | `definition.rs`、`status.rs` | 中英文 UI 各显示一半；改为稳定 key + tr | ☑ |
| AGT-18 | `recognition` 不跳过 `env` 标志 | `recognition.rs:86-88` | `env -i claude` 不归因 | ☑ |
| AGT-19 | `status.exit()` 不清 visible_* / screen_rule | `status.rs:429-431` | 退出后仍显示 working/blocked 证据 | ☑ |
| AGT-20 | Agent 启用状态两源 | `definition.rs:70`；`cob-config:536,679` | `enabled:false` 无法从 UI 重新启用 | ✅ |

## 3.3 编辑器 / FILES / Markdown / 查找（EDT）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| EDT-01 | diff 标签保存重写为 LF/UTF-8 | `editor.rs:1333-1351`；`app.rs:885-886` | 改一行导致整文件换行/编码变化 | ✅ |
| EDT-02 | staged diff 的 Index 侧可编辑 | `editor.rs:3669` | 保存把 index 快照写回工作树 | ☑ |
| EDT-03 | Markdown 预览可输入/IME | `editor.rs:2519-2523,3391-3405` | 修改隐藏缓冲区并自动保存 | ☑ |
| EDT-04 | 异步 diff/reload 完成调用 `set_active_file` | `editor.rs:444-454,653,710,889,976` | 抢走当前标签、复活已关闭标签 | ☑ |
| EDT-05 | hunk 回退按渲染时 tab index 定位 | `editor.rs:3667,4044-4060,755-761` | 标签移动后回退另一文件的 hunk | ☑ |
| EDT-06 | diff 重载/撤销用当前 backend 而非标签记录 | `editor.rs:307,469,625-687` | 切换工作区后对错误仓库应用补丁 | ☑ |
| EDT-07 | `set_active_file` 无条件替换同名标签 | `editor.rs:4586-4592` | Reload/load_diff 丢弃未保存编辑 | ☑ |
| EDT-08 | `close_editor_at` 只 clamp 不递减 | `editor.rs:4780-4781` | 关闭前置标签后激活错误标签 | ✅ |
| EDT-09 | 工作区切换残留 clipboard/pending_move/diff_undo | `files.rs:62-104` | 旧工作区路径应用到新工作区 | ☑ |
| EDT-10 | 拖放不比较 `drag.remote` 与 pane 类型 | `files.rs:2070-2101` | 本地路径插入远程 shell，反之亦然 | ☑ |
| EDT-11 | 远程下载/上传在 UI 线程/运行时 worker 做 fs IO | `files.rs:235-303,305-391,409-457` | 大文件卡帧；统一到专用 worker | ☑ |
| EDT-12 | 远程 copy/move/delete 无 undo/回收站/冲突提示 | `files.rs:1177-1267` | 本地可撤销，远程永久删除 | ☑ |
| EDT-13 | 重命名/删除不更新 diff 标签 | `files.rs:1726-1746,1818` | 保存重建旧路径；删除后仍可写回 | ☑ |
| EDT-14 | 覆盖式移动不记录被回收的目标 | `files.rs:1017-1035` | 撤销无法恢复；rename 失败半完成 | ☑ |
| EDT-15 | 无效正则静默返回空；匹配上限静默截断 | `find.rs:43-66` | 显示“无结果”而非“正则错误” | ✅ |
| EDT-16 | `open_find` 不取选区；无 Escape；Replace All 无计数 | `editor.rs:1597-1628,1888-2028` | 操作不可预期/不可撤销感 | ☑ |
| EDT-17 | 每帧 clone 整个缓冲区；Markdown 每帧重渲染 | `editor.rs:2795,1585-1593` | 大文件掉帧 | ☑ |
| EDT-18 | diff 行无横向滚动 | `editor.rs:3963-4044` | 长行不可见/不可达 | ☑ |
| EDT-19 | 头部无 Save All/Revert；dirty 即显示 saving… | `editor.rs:3030-3044` | 状态误导 | ☑ |
| EDT-20 | Markdown 列表编号/表格多余列/链接不可点/ATX 尾 # | `markdown.rs:183-223,253-272,541-595` | 保真度问题 | ☑ |
| EDT-21 | `EditorLineIndex::fits` 不校验 char boundary；注释过期 | `editor.rs:79-86,2536` | 复用索引时仍可 panic | ☑ |
| EDT-22 | 粘贴无上限 | `editor.rs:2490-2517` | 大剪贴板冻结渲染 | ☑ |
| EDT-23 | 移动冲突框无 Escape/点击外部/焦点陷阱 | `files.rs:2745-2861` | 快捷键作用到背景 | ✅ |
| EDT-24 | 远程 reveal 不加载祖先目录 | `files.rs:4690-4704` | “在资源管理器中显示”无效 | ☑ |
| EDT-25 | `open_git_file` 用 `remote_git.is_some()`；无 fs/git 时静默失败 | `editor.rs:242-253`；`files.rs:1269-1311` | 路由错误/无反馈 | ☑ |
| EDT-26 | 同一“读盘→OpenFile→set_active_file”实现 4 份 | `editor.rs:1289,1515,3284`；`files.rs:1294` | 语义已漂移（preview/cursor/conflict） | ☑ |
| EDT-27 | 编辑器 4,969 行混合 4 个功能 | `app/editor.rs` | 应拆 editor/find/diff/image/navigation | ☑ |

## 3.4 远程 / SSH / 连接（REM）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| REM-01 | 远程搜索忽略 smart_case/multiline/use_gitignore；含 `/` 的 glob 被丢弃 | `search.rs:264-323` | 本地有结果、远程无结果 | ✅ |
| REM-02 | 远程搜索固定排除目录，与本地不同；`grep -R` 跟随链接；stderr 丢弃 | `search.rs:264-323` | 越界读取/错误不可见 | ☑ |
| REM-03 | 远程结果上限 1500/80/60 与设置无关 | `search.rs:312-322`；`app.rs:3303` | 设置的最大结果数无效 | ✅ |
| REM-04 | 远程 git 忽略 exit_status/rejected/timed_out | `scm.rs:1466-1479,1654-1689` | 非 Git 目录显示空仓库；失败 diff 打开空 hunk | ☑ |
| REM-05 | `git_discard_staged` 的 `reset && restore || clean -f` | `scm.rs:1934-1939` | reset 失败仍执行破坏性 clean | ✅ |
| REM-06 | 远程未跟踪丢弃永远 `git clean -f` | `scm.rs:1890` | 忽略回收站设置、无 undo、确认文案错误 | ☑ |
| REM-07 | stash 与 ahead/behind 仅本地 | `scm.rs:2439,1420-1492` | 远程静默无操作，未标记 gap | ☑ |
| REM-08 | `sync_git` 不递增 `remote_git_generation` | `scm.rs:1256-1266` | 旧工作区结果覆盖新面板 | ✅ |
| REM-09 | `remote_git` 缓存不随活动 pane 失效 | `scm.rs:1801-2187` | 对错误 root 执行 stage | ☑ |
| REM-10 | 远程动作跳过 `reload_open_diff` 等后处理 | `scm.rs:1801-1943` | 打开的 diff 显示旧内容 | ☑ |
| REM-11 | SSH 端口 `unwrap_or(22)` | `ssh.rs:113-120` | 非法端口静默连 22 | ✅ |
| REM-12 | 修改 profile 改身份且密码留空 → 空密码连接；重存无 secret | `ssh.rs:125-160` | 认证失败/配置损坏 | ☑ |
| REM-13 | `scan_remote_agents` 早退，新增 Agent 不刷新 | `ssh.rs:383` | 需手动 Refresh | ☑ |
| REM-14 | `SshSession.warning` 仅首个 pane 显示 | `remote.rs:496` | 后续标签的 known_hosts 写入失败不可见 | ☑ |
| REM-15 | 文件夹选择器无 generation | `remote.rs:998,1049,845` | 旧校验结果覆盖新选择 | ☑ |
| REM-16 | 选择器每键一次 SFTP 往返，渲染中 notify | `app.rs:2502` | 卡顿/额外帧 | ☑ |
| REM-17 | `split_remote_query("//")` 返回空 | `remote.rs:1352` | `/` 不可选 | ☑ |
| REM-18 | `remote_state_path` 字符替换碰撞；大小写主机分裂 | `remote.rs:66-82` | 状态串台；IPv6 碰撞 | ☑ |
| REM-19 | 每个窗口在 render 中写共享 settings.json | `remote.rs:91`；`settings.rs:54-78` | 互相覆盖 + 每次 focus/尺寸同步磁盘写 | ✅ |
| REM-20 | `finish_remote_connection` 不 `persist_layouts` | `remote.rs:618` | 慢连接期间关闭窗口丢标签 | ☑ |
| REM-21 | `ensure_remote_workspace` 失败不重试 | `remote.rs` | FILES/GIT 长期不可用 | ☑ |
| REM-22 | 三条 SSH 连接流程重复（超时/终端尺寸不同） | `ssh.rs:107`；`remote.rs:267,570` | 行为不一致，修复需三处 | ☑ |
| REM-23 | SFTP 缓存 check-then-open 竞态；shutdown 不清缓存 | `cob-ssh/lib.rs:428-465` | 重复 subsystem；关闭后返回死会话 | ☑ |
| REM-24 | 信号量只限制并发打开，不限制存活 channel | `cob-ssh/lib.rs:255,274-286` | 可超出服务器 MaxSessions | ✅ |
| REM-25 | PTY/shell 请求拒绝不可见 | `cob-ssh/lib.rs` connect_session | 假连接、永不输出 | ☑ |
| REM-26 | `ExitStatus` 立即 break，尾部数据丢失 | `cob-ssh/lib.rs` run_channel | 退出尾输出丢失 | ☑ |
| REM-27 | connect/auth/pty/shell 无 deadline | `cob-ssh/lib.rs` | 挂起 | ✅ |
| REM-28 | `exec_with_stdin` 先写完再读，可死锁 | `cob-ssh/lib.rs:346-383` | 大输入 + 输出阻塞整条连接 | ☑ |
| REM-29 | 不支持 keyboard-interactive/ssh-agent/ssh_config | `cob-ssh/lib.rs` authenticate | SSH 优先产品的显著缺口 | ☑ |
| REM-30 | `SshConfig::label` 不含端口 | `cob-ssh/lib.rs` | 同主机不同端口不可区分 | ☑ |
| REM-31 | `start_dir` 在连接/PTY/shell 之后才校验 | `cob-ssh/lib.rs` connect_session | 无效配置丢弃已建立连接 | ☑ |
| REM-32 | 主 known_hosts 格式错误中止 fallback | `cob-ssh/lib.rs` check_known_hosts_paths | 无法回退 | ☑ |
| REM-33 | `normalize_rel` 把 `\` 改为 `/` | `cob-remote/lib.rs:654-676` | POSIX 合法文件名不可访问 | ✅ |
| REM-34 | 远程 copy 整文件读入内存 | `cob-remote/lib.rs:495-526` | 大目录 OOM | ☑ |
| REM-35 | 远程 copy 中途失败留部分目标 | `cob-remote/lib.rs:495-526` | 重试被 Exists 阻塞 | ☑ |
| REM-36 | 远程 `list` 2000 上限在 read_dir 全量之后；truncated 无消费 | `cob-remote/lib.rs:136-155,267-305` | 上限不省内存；静默截断 | ☑ |
| REM-37 | 远程 `has_children = is_dir` | `cob-remote/lib.rs:305` | 空目录显示展开箭头 | ✅ |
| REM-38 | 远程 read_file 尺寸检查 TOCTOU；truncated 未用于写保护 | `cob-remote/lib.rs:331-334` | 超限读取；截断缓冲可写回 | ☑ |
| REM-39 | 远程写入不保留权限 | `cob-remote/lib.rs:417-466` | 0600 文件变默认权限 | ☑ |
| REM-40 | `set_excludes` 无调用者 | `cob-remote/lib.rs:237-243` | 用户排除设置对远程无效 | ✅ |
| REM-41 | 远程 rename 错误类型不统一、无子树防护 | `cob-remote/lib.rs:528` | 调用者无法分类；可移入自身子树 | ☑ |
| REM-42 | 远程列表直接信任 readdir attrs | `cob-remote/lib.rs:267-305` | attrs 缺失时全为 0 字节非目录 | ☑ |
| REM-43 | `next_id` 溢出 panic | `cob-connections/lib.rs:580` | 恶意/损坏文件可崩溃 | ☑ |
| REM-44 | 连接存储 version 不校验 | `cob-connections/lib.rs` | 新版本被静默降级覆盖 | ☑ |
| REM-45 | 损坏只 log::warn，UI 不知情 | `cob-connections/lib.rs` | 用户丢失配置无提示 | ☑ |
| REM-46 | `upsert` 丢弃调用者提供的新密码；接受空 host/port 0；`set_ip` 无法清空 | `cob-connections/lib.rs` | 配置行为反直觉 | ☑ |
| REM-47 | `same_path` 字符串比较未规范化 | `cob-connections/lib.rs` | 同一路径多条记录 | ☑ |
| REM-48 | `LEGACY_ENTROPY` 在 cob-brand 之外 | `cob-secret/lib.rs` | 品牌迁移遗漏 | ☑ |
| REM-49 | DPAPI 明文未清零；SshConfig 长期持有明文 | `cob-secret/lib.rs` | 内存中明文可被转储 | ☑ |
| REM-50 | legacy 重试掩盖真实错误 | `cob-secret/lib.rs` | 诊断误导 | ☑ |

## 3.5 配置 / 工作区 / 布局（CFG）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| CFG-01 | `state.json` version 写入不读；`WorkspaceSet` 另有未版本化 serde | `cob-workspace/lib.rs:95-103,280-344` | schema 变更不可检测；字段重命名导致空集覆盖 | ✅ |
| CFG-02 | 加载不校验重复 id / 非法 root；`next_id` 忽略非 `w<N>` | `cob-workspace/lib.rs:280-307` | 两行同 id；远程 `../` 进入 SFTP | ☑ |
| CFG-03 | 本地/远程 root 共用 `PathBuf` | `cob-workspace/lib.rs:15-62` | POSIX 路径在 Windows 语义下判断错误 | ☑ |
| CFG-04 | 所有持久化都是先删后改名 | `cob-config:694-724`；`cob-workspace:326-344`；`cob-connections:611-628`；`app.rs:3068` | 崩溃丢文件；固定 tmp 名双实例冲突 | ✅ |
| CFG-05 | 布局不变量未强制；恢复时不 `normalize` | `cob-layout/lib.rs:21-34,387-415,484-498`；`app/workspaces.rs:432` | 越界 ratio、失效 active_pane、重复 pane id | ✅ |
| CFG-06 | 主题 key `"cobdeck"` 在 cob-brand 之外；legacy 拼写不一致 | `cob-config/lib.rs:24-30,65-91` | 品牌重命名后序列化不跟随 | ✅ |
| CFG-07 | `AppSettings::normalize` 可选；save 规范化副本 | `cob-config/lib.rs:610-724` | 内存与磁盘不一致 | ☑ |
| CFG-08 | Hot exit 只覆盖活动工作区；写入非原子；备份泄漏 | `app/workspaces.rs:292-325,611-652` | 见 P0-12/P0-25 | ✅ |
| CFG-09 | 状态文件名在 4 个模块各自推导 | `connections.rs:21-27`；`workspaces.rs:36-38`；`app.rs:3060` | 改名需 4 处同步 | ☑ |
| CFG-10 | 恢复光标不检查 char boundary | `app/workspaces.rs:160,210` | 重启后渲染 panic | ✅ |
| CFG-11 | 热备份恢复重排标签，active_editor 只 clamp | `app/workspaces.rs:210-288` | 重启后活动标签改变 | ☑ |
| CFG-12 | 主窗口/远程窗口尺寸与状态目录策略重复 | `main.rs:58-158`；`app.rs:3149-3226`；`remote.rs:163-176` | 首窗 1600×900、后续 1500×900；日志与状态不同目录 | ☑ |

## 3.6 Git（GIT）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| GIT-01 | `check_rel` 词法校验 | `cob-git/lib.rs:1987-1998` | 见 P0-18 | ✅ |
| GIT-02 | 文件名直接拼进 patch 文本 | `cob-git/lib.rs:1240-1245,355-371` | 控制字符/换行可注入 patch 结构 | ☑ |
| GIT-03 | 安全封装私有，远程无法复用 | `cob-git/lib.rs` vs `scm.rs` | 远程绕过校验；双实现 | ✅ |
| GIT-04 | `GitError` 是字符串；靠 stderr 文本判断 | `cob-git/lib.rs:33-42,1196-1210,1476-1517` | 权限错误变“文件不在索引”；push 任意失败都重试 `-u` | ☑ |
| GIT-05 | hunk 操作接受调用者自建结构 | `cob-git/lib.rs:116-171,335,1143` | 过期 hunk 改错行 | ☑ |
| GIT-06 | 文档称 pathspec 走 stdin，实际 argv | `cob-git/lib.rs:1-4,1566-1623` | 大路径列表受命令行长度限制 | ☑ |
| GIT-07 | porcelain v2 重命名 `splitn(9)` 错误 | `cob-git/lib.rs:752-766,1752` | path 变成 `R100 new.txt`；stage/diff 失败 | ☑ |
| GIT-08 | `patch_for_hunk` 无 no-newline 标记、模式硬编码、无引号、忽略 CRLF | `cob-git/lib.rs:335-402` | git apply 拒绝 | ☑ |
| GIT-09 | `update_working_text` 对截断 diff 置 truncated=false | `cob-git/lib.rs:270-290` | 全部显示为新增 | ☑ |
| GIT-10 | `worktree_matches` 忽略 CRLF/BOM | `cob-git/lib.rs` | 陈旧 diff 通过检查后写回错误编码 | ☑ |
| GIT-11 | `unstage_all` 任何 reset 错误都回退 `rm --cached -r -- .` | `cob-git/lib.rs` | 重写整个索引 | ☑ |
| GIT-12 | 仓库子目录工作区读取旧侧用仓库根相对路径 | `cob-git/lib.rs:112-117` | 取错文件内容 | ☑ |
| GIT-13 | 未提交仓库 unstage/discard-staged 失败 | `cob-git/lib.rs:1254-1255,1353` | 新仓库不可用 | ☑ |
| GIT-14 | `orig_path` 未用于 stage/unstage/discard | `cob-git/lib.rs` | 重命名只处理一半 | ☑ |
| GIT-15 | 非 UTF-8 路径 `from_utf8_lossy` | `cob-git/lib.rs:838` | 路径不可操作 | ☑ |
| GIT-16 | stash 按位置 apply/drop | `cob-git/lib.rs:1459-1471` | 应用/删除错误 stash | ☑ |
| GIT-17 | 不检测 `REVERT_HEAD` | `cob-git/lib.rs:1030-1042` | 无 Continue/Abort | ☑ |
| GIT-18 | 未固定 GIT_EDITOR，无超时 | `cob-git/lib.rs` run_bytes/run_stdin | rebase/hook/网络命令挂起 | ☑ |
| GIT-19 | diff 调用构建 3 次；两个 2 MiB 常量 | `cob-git/lib.rs` | 视图路径漂移 | ☑ |
| GIT-20 | 测试在缺 git 时静默 return | `cob-git/lib.rs` temp_repo | CI 绿灯但未执行 | ✅ |

## 3.7 界面 / 交互 / 其他（UI）

| ID | 问题 | 位置 | 后果 / 修复方向 | 证据 |
|---|---|---|---|---|
| UI-01 | 命令面板选中越过第 12 行 | `modals.rs:531`；`keys.rs:418-428` | Enter 执行不可见项 | ✅ |
| UI-02 | 面板实现放在 modals.rs，palette.rs 另建 | `modals.rs`、`palette.rs` | 模块归属错误 | ☑ |
| UI-03 | 上下文菜单几何双真相 | `context_menu.rs` open_context_menu | 锚点偏移/高度错误 | ☑ |
| UI-04 | 上下文菜单无键盘导航 | `keys.rs` | 仅鼠标可用 | ☑ |
| UI-05 | 重命名/自定义 Agent/Hunk 弹窗无 Enter/Escape | `context_menu.rs:9-20`；`keys.rs:530` | 仅鼠标可完成 | ✅ |
| UI-06 | 快捷键冲突不检测；未知动作吞掉 chord；空格 chord 永不触发 | `keys.rs:610-665` | 静默不可达 | ☑ |
| UI-07 | 命令分发三处已漂移 | `palette.rs:195-234`；`keys.rs:622-665`；`dock.rs:199-213` | ToggleFiles 不切 tab | ☑ |
| UI-08 | 隐藏 dock 仍完整构建 | `dock.rs`、`app.rs` render | 默认关闭时每帧浪费 | ☑ |
| UI-09 | dock 硬编码 6.0 分隔条 | `dock.rs` | 与 `SPLITTER_WIDTH` 漂移 | ☑ |
| UI-10 | FILES→SEARCH 保留隐藏的内联编辑并吞键 | `dock.rs:209`；`keys.rs:155-186` | 输入被吞、名称丢失 | ✅ |
| UI-11 | `keys.rs` 过期内联编辑分支丢弃输入、忽略 busy | `keys.rs` | 竞态决定是否创建文件 | ☑ |
| UI-12 | 图片守卫 fail-open；只限画布不限帧；JPEG 填充字节 | `image_info.rs:29-49,108-138` | 解压炸弹/超大图进入加载器 | ✅ |
| UI-13 | WebP 解析与 `limit_for_path` 无测试 | `image_info.rs` | 守卫可静默失效 | ☑ |
| UI-14 | 图片解析/文件探测放在 UI 二进制 | `image_info.rs` | 无法复用/绕过 cob-fs 包含检查 | ☑ |
| UI-15 | starship 二进制仅按字节长度信任；配置原地重写 | `starship.rs:130-200` | 被替换/半写配置 | ☑ |
| UI-16 | starship 在非 Windows 仍安装嵌入 exe | `starship.rs` | Exec format error | ☑ |
| UI-17 | 剪贴板路径 `to_string_lossy`；无 SAFETY | `clipboard.rs` | 非法 Unicode 文件名损坏 | ☑ |
| UI-18 | 复制名 1000 耗尽后返回已存在路径 | `app.rs:3506-3551` | 静默覆盖 | ☑ |
| UI-19 | `parse_hex_color` 按字节切片；3/6/8 位与 agent 校验不一致 | `app.rs:3764-3772` | 非 ASCII 崩溃/颜色静默失效 | ✅ |
| UI-20 | UNC `\\?\UNC\...` 显示错误 | `app.rs` display_path | 路径展示/拖入 shell 错误 | ☑ |
| UI-21 | 最近工作区不可删除；打开失败静默 | `connections.rs`、`modals.rs` | 死条目永久存在 | ☑ |
| UI-22 | 已存密钥 profile 不显示是否保存了口令；提示可能说谎 | `connections.rs` | 用户无法判断是否需输入 | ☑ |
| UI-23 | 已存会话每帧排序；最近列表无上限/虚拟化 | `connections.rs` | 每帧浪费 | ☑ |
| UI-24 | `is_generated_pane_title` 接受任意尾随数字 | `shell.rs:1185` | 用户改名 `bash2` 被当自动生成 | ☑ |
| UI-25 | 打开本地窗口与远程窗口的尺寸/titlebar 重复 | `remote.rs` | 两处漂移 | ☑ |
| UI-26 | 产品标识硬编码在 config/shell/search/sign/starship | 多处 | 品牌重命名遗漏 | ✅ |
| UI-27 | `COBDECK_FRAME_BUDGET` / `__COBDECK_FILE_SEARCH__` 跨进程协议 | `app.rs`、`search.rs` | 改名即破坏远程搜索 | ✅ |

---

# 4. 封装与分层专项

> 这一节回答“代码封装是否合理”。每条给出根因、证据、将来会在哪里造成问题。

## ENC-01 远程/本地是两套实现（最高风险）

**现状：**
- Git：本地 `cob-git`（argv、`check_rel`、分支/修订校验、`GIT_LITERAL_PATHSPECS`、env 固定）；远程在 `scm.rs` 拼 shell，绕过全部校验，并复制 hunk patch 生成器。
- 搜索：本地 `cob-search` + `cob-fs`；远程 `search.rs` 手写 `find|grep`；命令在 `search.rs`、解析器在 `app.rs`。
- 命令面板：`palette.rs` 第三套 grep，排除目录与 SEARCH 不同。
- 文件：`cob-fs` / `cob-remote` / `cob-search` 各自维护限制与排除常量。
- 会话：本地/远程对 Agent 注册表、尺寸钳制、超时处理不同。

**已造成的漂移：** P0-14、P0-21、REM-01~07、REM-24~28、CFG-04。
**将来：** 任何安全/编码/冲突/超时修复都要改 2–4 处。
**建议：** 抽出三个可测试的纯层：
1. `GitCommand`：建立命令字符串与校验（本地 exec / 远程 SSH 共用）。
2. `SearchPlan`：把搜索选项编译成“本地 walker 参数 / 远程 grep 参数”两种后端。
3. `FsOps`：文件写/拷贝/删除的语义与冲突策略，本地与 SFTP 各自实现同一 trait。

## ENC-02 `app.rs` 仍是 god shell，子模块 `use super::*`

**证据：** `CobDeckApp` 约 129 个字段；21 个子模块通配导入；`active_editor` 在 3 个模块以不同方式 clamp；模态清单 3 份；编辑器模型/测试、diff 渲染、图片查看、导航历史仍在 `app.rs`；`next_id`/`unique_title` 住在 editor 模块却被 panes/remote 调用。
**将来：** 新增模态需改 5 处；编辑器测试必须编译整个 shell。
**建议：** 先建立“键盘所有者”枚举与 `SpaceRuntime` 全量状态，再逐步把 editor/diff/image/navigation 移到 `app/` 子模块。

## ENC-03 多源真相

| 事物 | 副本 | 已造成的后果 |
|---|---|---|
| 终端调色板 | `Terminal::palette` / `theme::TerminalPalette` | 13/14 主题不生效（P0-17） |
| 会话状态 | tracker / meta mutex / Meta 事件 | 同刻读到不同状态（AGT-05） |
| 会话标题 | vte title / agent OscScanner / Frame.title | 侧栏与终端可不同（AGT-06） |
| Agent 启用 | `enabled` / `disabled_agents` | 无法重新启用（AGT-20） |
| 模态/快捷键 | `modal_is_open` / `keys.rs` / render | 按键穿透（P0-23） |
| 命令分发 | palette / keys / dock rail | ToggleFiles 不切 tab（UI-07） |
| 持久化文件名 | connections / workspaces / app | 改名需 4 处（CFG-09） |

**建议：** 每个概念只保留一个权威结构；派生视图只读；禁止跨模块直接写。

## ENC-04 不变量只靠约定

- `SessionHandle` 公开可变状态；`Frame` 全 `pub` 且 `row_text` 无长度检查。
- `ExplorerState` 公开 `nodes/selection/find_mut`，可绕过排序/剪枝。
- `Layout`、`WorkspaceSet`、`AppSettings` 可被 `Deserialize` 直接构造，`normalize` 是可选方法。
- `DiffHunk`/`GitHunk` 可自建，无法证明“属于此 diff”。
- `TerminalElement` 持有 session 并在 `prepaint` 中 resize，违反“只画 Frame”。
- `SavedAuth` 的 `secret: Option<String>` 与密文同型。

**将来：** 每新增一个调用点就多一个绕过不变量的人口。
**建议：** 私有字段 + 构造函数/方法；加载路径强制 `normalize`；用 newtype 区分明文/密文；hunk 用索引或 token 绑定。

## ENC-05 安全边界分裂

- 路径包含：`cob-fs` canonicalize、`cob-git` 词法、`cob-remote` normalize —— 三套规则三套漏洞（P0-04/06/18）。
- 写文件：本地/远程/Replace All 三条路径，只有两条原子替换，只有本地保留权限。
- Shell 引用：`posix_quote` / `shq` / `shell` 三份，约 50 个远程命令在调用点手工引用。
- Secret：`RemoteWindow` 长期持有含明文密码的 `SshConfig`（且 `pub(super)` 实际整 crate 可见），每个新标签再 clone；`backup_broken` 把 serde 错误写入日志。
- 品牌：config serde rename、`COBDECK_*` 环境变量、stash 消息、签名 Subject 都在 `cob-brand` 之外。

**建议：** 单一 `SafePath` 类型贯穿 fs/git/remote；单一 `shell_quote`；`SshConfig` 只保留非敏感目标信息，认证材料封装在连接函数内部。

## ENC-06 生命周期与所有权

- SSH 连接靠最后一个 `SshControl` 克隆丢弃关闭；`shutdown()` 无调用者；SFTP 缓存 shutdown 后不清。
- `remote_fs_pending` 是窗口级单槽 + 只查活动工作区。
- 多窗口各自持有 `Connections`/`AppSettings` 快照并整文件写回。
- 工作区关闭/退出不覆盖非活动工作区；删除工作区不删备份。
- 异步完成回调按 path/全局 generation 匹配，而非发起时身份。

**建议：** 为每个异步操作携带 `(workspace_id, pane_id, tab_id, generation)`；连接所有权显式化（引用计数 + 显式 close）。

## ENC-07 UI 线程与重复工作

- `starship::install` 首帧前同步写嵌入二进制；FILES 复制同步重试剪贴板；远程下载/上传在 UI/运行时 worker 做 fs IO。
- 每按键起线程做搜索，generation 只丢结果不取消。
- 隐藏 dock 每帧完整构建；`render_editor` 每帧 clone 缓冲；markdown 每帧重渲染；`render_git_panel_row` 每行重收集路径。

**建议：** 统一后台执行器 + 取消 token；渲染前先判可见性；缓存按 revision 失效。

---

# 5. 测试与验证缺口

| ID | 缺口 | 位置 | 建议 |
|---|---|---|---|
| TEST-01 | resize 与在途输出并发 | `cob-session/actor.rs:938-953` | 发送输出后立即 resize，断言 token 恰好一次 |
| TEST-02 | `FrameSink.wake` 投递 | `actor.rs:72-75` | 阻塞 `wake.recv()` 后断言 frame |
| TEST-03 | 主题调色板进入 `FrameCell` | `cob-term-core/terminal.rs` | 非默认 Palette 断言 cell fg/bg |
| TEST-04 | OSC 标题 / OSC 52 | `cob-term-core/terminal.rs` | 投喂 OSC 0/2/52 断言输出 |
| TEST-05 | 终端滚动效果 | `cob-term-core/terminal.rs:240-253` | 断言 display_offset |
| TEST-06 | 远程 `--untracked-files=all` | `scm.rs:1432` | 抽取命令构建函数并断言 |
| TEST-07 | 远程带匹配 etag 写入 | `sftp_e2e.rs` | read → write(etag) → 返回 etag → 再写 |
| TEST-08 | known_hosts fallback | `cob-ssh/lib.rs:513-527` | 抽取候选列表函数单测 |
| TEST-09 | 真实 probe_agent | `cob-ssh/lib.rs:412-426` | 假服务器返回合成 `ps` |
| TEST-10 | 远程列表/选择器 | `cob-remote/lib.rs:136-186` | 文件路径拒绝、目录规范化 |
| TEST-11 | 远程复制自包含/链接跳过 | `cob-remote/lib.rs:478-526` | 复制到自身子树必须失败 |
| TEST-12 | porcelain v2 重命名 | `cob-git/lib.rs:752` | 投喂 type-2 行断言 path/orig |
| TEST-13 | 未提交仓库 unstage | `cob-git/lib.rs` | 空仓库 `git rm --cached` |
| TEST-14 | merge/rebase 检测 | `cob-git/lib.rs:1030` | 构造冲突状态断言 operation |
| TEST-15 | ahead/behind 解析 | `cob-git/lib.rs:1851` | 字面 track 字符串 |
| TEST-16 | 补丁 no-newline/CRLF | `cob-git/lib.rs:335` | `git apply --cached --reverse` |
| TEST-17 | `merge_roots` 状态保留 | `cob-explorer/lib.rs:238` | 第二次列表保留展开/子节点 |
| TEST-18 | 4 种排序 | `cob-explorer/lib.rs:677` | Mixed/FilesFirst/Type/Modified |
| TEST-19 | 回收站恢复 | `cob-fs/lib.rs:769` | 删除→恢复往返 |
| TEST-20 | `close_editor_scope` 脏过滤 | `editor.rs:4714` | 混合脏/净标签 |
| TEST-21 | diff 展开行导航 / revert hunk 索引 | `editor.rs:217-239,206-211` | 断言行序与 hunk index |
| TEST-22 | 布局/工作区状态往返 | `app.rs:3060-3104` | save→load 字段相等 |
| TEST-23 | 热退出备份往返 | `workspaces.rs:194-324` | 脏文件重启可见 |
| TEST-24 | 模态优先级 | `keys.rs` | 成对断言 Escape/Enter 归属 |
| TEST-25 | 图片 WebP / 文件限制 | `image_info.rs` | VP8/VP8L/VP8X + 超限临时文件 |

---

# 6. 已排除 / 证据不足

## Rejected

| ID | 原始说法 | 结论 |
|---|---|---|
| REJ-01 | 远程根为 `/` 时递归删除可清空服务器 | **false**：`is_inside` 在根为 `/` 时对所有子路径返回 false，操作报 BadPath 而非删除。真实缺陷是“`/` 工作区不可用”（P0-19） |
| REJ-02 | `publish(force)` 的 force 分支可被触发 | **false**：唯一调用点恒传 `false`（`actor.rs:817-822`），属于死参数（低危） |

## 未决（需复现后定级）

| ID | 问题 | 需要验证的内容 |
|---|---|---|
| MAYBE-01 | `clipboard` 的 `to_string_lossy` 对 NTFS 未配对代理项的影响 | 在 Windows 上创建此类文件并复制 |
| MAYBE-02 | `parse_hex_color` 非 ASCII 崩溃 | 构造 3/8 字节的非 ASCII 颜色值走设置 UI |
| MAYBE-03 | `validate_name` 在 Linux/macOS 上隐藏合法文件名 | 在 macOS/Linux 上列出含 `:` 或尾随点的文件 |
| MAYBE-04 | 本地 watcher 的 `fs.stat` 权限错误被当成“已删除” | 撤销目录读权限后观察编辑器状态 |
| MAYBE-05 | 远程 `readdir` attrs 缺失导致全 0 条目 | 找一台返回 longname-only 的 SFTP 服务器 |

---

# 7. 后续执行建议

1. **先做 Phase 1（P0-01 ~ P0-13）**，每一项附回归测试；这些是崩溃与数据丢失，不应与重构混合。
2. **Phase 2** 处理远程一致性：先修 P0-14、P0-21、P0-22，再处理 REM 表中的错误吞没与超时。
3. **Phase 3** 按 ENC-01 抽 `GitCommand`/`SearchPlan`/`FsOps` 三个纯层；抽层前不要继续在远程分支上叠加功能。
4. **Phase 4** 按 TEST 表补齐；优先补“删除/保存/恢复/快捷键”这些已经出过问题的路径。
5. 每完成一个阶段，重新跑 `cargo test --workspace`，并对 P0 项做一次手动复现。

---

# 8. 原始台账

评审过程中按组保存了 8 份逐条台账（含每条的文件:行号与评审层证据）：

```
C:\Users\20407\AppData\Local\Temp\cobdeck-review-SsDnkX\
├── findings-g1.md  终端核心 / 会话 Actor
├── findings-g2.md  SSH / 远程文件 / 密钥 / 连接
├── findings-g3.md  本地文件 / Explorer / 搜索 / SCM 模型
├── findings-g4.md  Git / Agent / 工作区 / 布局 / 配置 / 品牌
├── findings-g5.md  桌面壳 / UI / 主题 / 构建
├── findings-g6.md  编辑器 / FILES / Markdown / 查找
├── findings-g7.md  SCM / SEARCH / 远程窗口 / 设置 / SSH
└── findings-g8.md  弹窗 / 快捷键 / 连接 / 工作区 / 面板
```

> 临时目录可能被系统清理；本报告已收录所有可行动问题簇。若需要把 8 份台账一并移入仓库（例如 `docs/review-ledgers/`），可在后续提交中完成。

---

# 9. 修复状态（2026-11-01 复核 + 修复）

> 本节记录对上述发现的逐条复核和实际落地的修改。正文 §1–§8 保持评审时的原貌，未改写。

## 9.1 复核结论

- **P0-01 ~ P0-25 全部属实**，都能按报告给出的触发路径复现，没有误报。
- **需要修正报告描述的一条：P0-13。** `run` 尾部的无条件 `finish(None, true)` 确实会造成重复发布帧和重复 `Meta` 事件，但「状态被覆盖为 killed」不成立：`StatusTracker::exit` 有 `ended_ms.is_some()` 提前返回，退出码和状态不会被第二次调用改写。实际修复按「幂等 + 只发一次事件」进行。

## 9.2 已修复（P0 全部 25 条）

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| P0-01 | 段落分支在未消费任何行时消费当前行，外层循环必然前进 | `markdown::tests::lone_pipe_line_terminates_parsing` |
| P0-02 | 搜索按字符构建「字节偏移 → 网格列」映射，跳过宽字符 spacer、保留零宽字符 | `terminal_view::tests::searching_non_ascii_text_does_not_panic` / `search_columns_skip_wide_character_spacers` |
| P0-03 | 快路径只在每个匹配端点都是原文 char boundary 时复用，否则走 `scan_ignore_case` | `find::tests::case_folding_that_changes_length_keeps_char_boundaries` |
| P0-04 | `LocalFs` delete/rename/copy 只解析父目录 + `symlink_metadata`；复制顶层链接明确报错 | `cob-fs::tests::mutations_do_not_follow_a_symlink` |
| P0-05 | 保存改为 `sync_all` + 直接 `rename` 覆盖；失败保留原文件并清理临时文件 | `cob-fs::tests::failed_save_keeps_the_original_bytes` |
| P0-06 | `RemoteFs` delete/rename/copy 同本地语义（父目录 + lstat） | `sftp_e2e` 链接删除/重命名/复制段 |
| P0-07 | 远程保存改为「旧文件先改名备份 → 换入新文件 → 失败回滚」 | `sftp_e2e` 同文件保存段 |
| P0-08 | `OpenFile` 增加稳定 `id`、`saving`、`close_after_save`；回调按 id 匹配，写入中关闭会等待结果，失败保留标签 | —（UI 路径，靠编译期类型与行为评审） |
| P0-09 | 远程新建改走新的 `RemoteFs::create_file`（存在即 `Exists`） | `sftp_e2e` |
| P0-10 | 远程上传/拖放先 `exists` 检查，同名报错而不是覆盖 | — |
| P0-11 | 删除前检查 `dirty_editors_under`，有脏缓冲区直接拒绝并提示 | — |
| P0-12 | 热退出覆盖活动 + 所有 stashed 工作区；关闭有脏缓冲区的工作区被拒绝 | — |
| P0-13 | `finish` 幂等并只发一次 `Exited`；循环尾部只在未结束时兜底 | `actor::tests::a_normal_exit_is_reported_once` |
| P0-14 | 远程 stage 用 `add -A --`；smart commit 只 stage 过滤路径；失败保留消息；Commit & Push 在成功后真正 push；命令构建抽成纯函数 | `scm::tests`（3 条） |
| P0-15 | `Connections` 每次写入前读盘合并；`write_json` 改为唯一临时文件 + rename | `connections::tests`（2 条） |
| P0-16 | SSH 连接 20s 整体超时 + 取消代次，取消后丢弃结果 | — |
| P0-17 | 新增 `Command::SetPalette`，`SessionConfig.palette`；切换主题/新建 pane/SSH pane 都推送调色板 | `actor::tests::a_palette_change_recolors_the_next_frame` |
| P0-18 | `check_rel` 拒绝盘符与 ADS；新增 `check_escape` 对最深存在祖先做 canonicalize containment | `cob-git::tests::rejects_unsafe_paths` / `a_path_outside_the_worktree_is_refused` |
| P0-19 | `is_inside` 支持根为 `/` | `cob-remote::tests::a_root_workspace_contains_every_absolute_path` |
| P0-20 | 只有本次运行新导入的证书才在 `finally` 删除 | — |
| P0-21 | 远程 Replace All 先 `grep -RIl` 枚举全目录，再逐个 SFTP 读改写；成功后重载打开的远程编辑器 | — |
| P0-22 | 远程 etag 加入内容哈希（16 MB 以内）；写前置校验可 `force`；`Conflict` 携带 mtime/size 并映射为冲突横幅；Reload 支持远程与 diff 标签 | `sftp_e2e` 同长度同秒编辑、force 写入 |
| P0-23 | `modal_is_open` 补齐 6 个遗漏状态；快捷键分派整体门控 | — |
| P0-24 | 默认快捷键改为 `Ctrl+Shift+P`，并作为别名恒可用 | — |
| P0-25 | 备份写入改为临时文件 + fsync + rename；删除工作区时删除其备份 | — |

## 9.3 顺带修复的 P1

- **崩溃/数据**：CFG-10（恢复光标 char boundary）、EDT-01（diff 标签保存保留编码/行尾/etag，远程 diff 保存也带前置校验）、EDT-08（关闭标签后的 active 索引）、UI-19（`parse_hex_color` 非 ASCII 切片 panic）、UI-18（复制名耗尽后不再返回已存在路径）。
- **终端**：TERM-05（PTY 收到网格实际尺寸）、TERM-06（删除 `Frame.bell` 这条丢失路径）、TERM-07（OSC 256/257/258）、TERM-11（括号粘贴过滤 ESC）、TERM-14（滚动走 8ms 节流）、TERM-16（reader/waiter spawn 失败与读错误上报）、TERM-17（滚动效果测试）。
- **远程/SCM**：REM-08（切换时递增 `remote_git_generation`）、REM-11（非法端口报错而不是连 22）、GIT-07（porcelain v2 rename 字段错位）。
- **Agent**：AGT-02（快照瞬时失败与 shell 消失分开计数）、AGT-09（同一 agent 重复上报不再清空屏幕证据）、AGT-19（`exit` 清空可见证据）、AGT-20（自定义 agent 的 `enabled` 与禁用列表同步）。
- **界面/骨架**：UI-01（命令面板结果与可见行一致）、UI-24（`bash2` 不再被当成自动生成标题）、EDT-15（无效正则显示错误原因而不是「无结果」）、CFG-04（`cob-connections` 原子写）。

## 9.4 未修复

Phase 3（ENC-01 ~ ENC-07 抽 `GitCommand` / `SearchPlan` / `FsOps`）与 §3、§5 中其余条目未动，包括但不限于：`EDT-02~07/09~14/16~27`、`GIT-01~06/08~20`、`REM-12~50`、`TERM-08/09/12/13/15/18/19`、`AGT-01/03~08/10~18`、`UI-02~17/20~23`、`CFG-01~03/05~09/11/12`、`TEST-01~25` 的大部分、以及 §6 的 5 条 MAYBE。

## 9.5 验证

- `cargo test --workspace`：38 个测试套件全部通过（新增 20 余条回归测试）。
- `cargo clippy --workspace --all-targets`：无错误，仅保留既有的风格类 warning。
- 本机为 Windows GNU，测试需要 `scripts/build.ps1` 那套 MinGW 环境并把 `TEMP` 指到 `target\tmp`。

## 9.6 第二轮：内存 / 执行效率 / 函数封装（2026-11-02）

按「内存泄露、执行效率、封装」三类继续处理，全部附回归测试。

### 内存

| ID | 落地修复 | 说明 / 测试 |
| --- | --- | --- |
| TERM-01 | 输出队列改为有界（`FEED_CAPACITY = 128` 块 × ≤64 KiB）；读取线程在队列满时阻塞 | 背压真正到达 PTY/SSH，actor 落后不再无界占用内存。`actor::tests::a_flood_larger_than_the_feed_queue_arrives_completely` 用 600 个 2 KB 块验证不丢字节 |
| AGT-10 | `probe_version` 排空 stdout/stderr（只保留前 64 KiB），并以退出码判定成功 | 之前读满上限后停住，子进程写满管道会被超时杀掉；非零退出还会把首行当版本。`discover::tests::the_version_probe_drains_past_its_cap` |
| REM-23 | `SshControl::sftp()` 在缓存锁内完成创建（check-then-open 竞态）；`shutdown()` 清掉缓存与信号量许可 | 并发首用不会再打开两个子系统并泄漏一个；关闭后不再返回死会话。`sftp_e2e` 末尾断言 shutdown 后 `sftp()` 失败 |
| REM-24 | 通道许可（`OwnedSemaphorePermit`）与通道同生命周期返回并一直持有 | 之前许可在 `open_session` 返回时释放，只限制“同时打开”，突发时可超过服务器 `MaxSessions`；现在 shell/SFTP 各占一个许可直到结束 |
| AGT-03 | 进程表在 pane 之间共享（1s TTL），命令行按 PID 缓存（2s），每个 pane 只复制自己的子树 | N 个 pane 由 N 次全表枚举降为约每秒一次；`subtree` 有单测 |
| AGT-02（延续） | 快照瞬时失败单独计数（40 次），不再与 shell 消失共用阈值 | 短暂枚举失败不会让 pane 永久失去 Agent 归属 |

### 执行效率

| ID | 落地修复 |
| --- | --- |
| ENC-07 / GIT 面板 | `GitPanelRow::File` 自带 `Rc<GitFile>` 和所在 section 的 `Rc<Vec<String>>`：绘制一行不再 O(文件数) 扫描 `git_status.files`，也不再为每行克隆整段路径列表（原实现是每帧 O(可见行 × 文件数)） |
| ENC-07 / GIT 面板 | `visible_sections()` 与 `file_by_path` 只在行模型重建（revision 变化）时构造，普通重绘不再分配 |
| ENC-07 / SSE 会话列表 | 已保存会话排序改为对引用排序，不再每帧克隆全部配置 |
| TERM（屏幕轮询） | 只有终端 `generation` 变化时才把视口交给 Agent 检测器；静止画面不再每 100 ms 为每行分配 `String` |
| REM-23/24 | SFTP 会话与许可复用，避免重复子系统握手 |

### 函数封装

| ID | 落地修复 |
| --- | --- |
| ENC-05 | POSIX 引用只剩一处：`cob_session::posix_quote`；`apps/desktop` 的 `shq` 改为委托，shell 集成脚本与所有远程命令共用同一规则 |
| ENC-04 / TERM-02 | `SessionHandle` 的 `frames` / `wake` / `events` / `meta` 改为私有，提供只读访问器；外部无法替换帧流或抢走事件 |
| UI-07 | Dock 命令统一入口：`toggle_dock_tab` / `show_dock_tab` / `toggle_dock_visible`（`app/dock.rs`）；侧栏按钮、命令面板、快捷键共用，修复「命令面板 Toggle Files 只翻转显示、不切换 tab」 |
| P0-14（延续） | 远程提交命令由纯函数 `remote_commit_command` 生成，便于断言 |

### 第二轮（续）：逐帧开销（2026-11-02）

这一批针对"每一帧都重做一遍"的路径，全部以 revision 缓存或借用消除。

| 位置 | 问题 | 修复 |
| --- | --- | --- |
| `app/editor.rs` `render_editor` | 每帧 `active_file().cloned()`：`OpenFile` 自带缓冲区、`original` 和最多 100 份 undo 快照，等于每帧复制整段编辑历史 | 改为借用 `&OpenFile`；只有列表器需要修改时走 `this.editors` |
| `app/files.rs` FILES 行 / `app/scm.rs` GIT 行 | 多选时每个选中行都 `selected_paths()` / `paths_in()` 一次，绘制是 O(可见行 × 选中数 × 路径长度) | `FileDrag` 的 `root` / `paths` 改为 `Rc`；FILES 行与 GIT 行模型都携带共享好的 `Rc<FileDrag>`（GIT 的每 section 只收集一次选择） |
| `app/dock.rs` `render_dock` | dock 收起时仍构建整个 body（FILES 树逐节点遍历、GIT/SEARCH 行模型） | 收起时返回空 body |
| `app.rs` `sidebar` | 侧栏收起时仍遍历所有 workspace/tab/pane 并逐会话分配字符串 | 仅在 `sidebar_open` 时构建 |
| `app/search.rs` `render_search` | 每帧对每个命中做 `groups.iter_mut().find()`，是 O(命中 × 文件) 的字符串比较，且每个命中 `path().to_string()` | 新增 `view_revision`（结果或折叠集合变化时递增）与 `SearchRowsCache`；分组改为 `HashMap` 索引，O(命中) |
| `markdown.rs` 预览 | 每帧重新解析整篇 Markdown（最大 512 KB） | `PreviewCache` 按 (标签 id, version, 长度) 缓存 `Rc<Vec<Block>>`，超限文档不解析；关闭预览/标签时清空 |
| `app/editor.rs` diff | 每帧重建 `diff_list_rows`（遍历全部 hunk），且处理器内每片都 `working_lines(&file.text)` 切整个文件 | 行模型按 `DiffView::rows_revision` 缓存；右侧工作区文本改用缓存的 `EditorLineIndex`（`editor_line_index` 由普通编辑器与 diff 共用），语义与原 `split` 完全一致并有单测 |
| `app/editor.rs` `editor_line_element` | 每条可见行线性扫描全部 find 命中与全部 quick-diff 标记 | 两者都已按位置排序，改用 `partition_point` 二分 |
| `image_cache` | 远程图片的临时副本（`%TEMP%/<slug>-remote/`）永不清理，随打开的图片无限增长 | 新增 `image_cache` 模块：路径唯一来源 `dir()`，启动时 `prune` 删除 24 小时前的副本（运行中的标签副本总是新的） |

其余已识别但未改动（代价大、需专门设计）：`ui/text_field.rs` 多行框每帧两次 shaping、hunk 暂存对话框每帧重建行、`render_diff_row` 元素重建（GPUI 每帧重建元素树的结构性成本）。

### 验证

- `cargo test --workspace`：全部测试套件通过（新增 flood 背压、快照子树、probe 排空、SFTP 关闭、预览缓存、diff 行缓存等用例）。
- `cargo clippy --workspace --all-targets`：无 error；剩余为既有风格 warning。

## 9.7 总览：已办 / 待办（2026-11-02）

> 每完成一项，回到 §9.2–§9.6 对应小节补一行「落地修复 + 回归测试名」，并在下面勾掉。

### 已办

| 提交 | 范围 | 结果 |
| --- | --- | --- |
| `7d3f169` | 评审 P0 全部 25 条、顺带 P1（§9.3）、文档 | 数据安全（符号链接、原子写、远程保存/新建/上传）、会话生命周期、SSH 通道许可、远程 etag、快捷键与模态、热退出备份 |
| `c84e1b7` | 第二轮（内存 / 执行效率 / 封装，§9.6）与第三轮（逐帧开销，§9.6 续） | 有界输出队列、进程快照共享、SFTP 缓存、Git/搜索/markdown/diff 行模型缓存、`FileDrag` 共享、远程图片临时目录清理 |
| `55181fc` | 逐帧性能（§9.7 性能待办前四项） | 多行输入框按修订缓存换行与 `ShapedLine`、hunk 预览随 `HunkView` 缓存、SSH 已保存会话排序缓存、上下文菜单选择用 `Rc` 共享 |
| `3a46e0d` | 第四轮：P1 数据丢失 / 崩溃（§9.8） | 脏标签保护、diff 标签身份与仓库归属、Git 换行/BOM/索引安全、状态文件版本与重复 id、非 Unicode 剪贴板路径、退出尾部输出 |
| `7e96585` | 第五轮：ENC-01 / FsOps（§9.9） | 新增 `cob-fsops`，本地与 SFTP 共用变更 / 保存决策 |
| `7e96585` | 第六轮：ENC-01 / GitCommand（§9.10） | 新增 `cob-gitcmd`，本地 argv 与远程 SSH 共用命令构建、路径 / 分支 / 修订校验与 hunk patch |
| `7e96585` | 第七轮：ENC-01 / SearchPlan（§9.11） | `cob-search::plan` 编译本地 / 远程两种搜索后端，远程解析只剩一份 |
| `3182ca1` | 第八轮：ENC-03（部分）/ CFG-09（§9.12） | `storage.rs` 统一状态目录下所有文件名与 sanitize 规则 |
| `3182ca1` | 第九轮：ENC-02 / ENC-03 / ENC-04（§9.13） | 会话标题与状态各只剩一份；键盘所有者枚举；`SpaceRuntime` 整体搬移；editor/diff/image/navigation 模型移入子模块；`ExplorerState` 私有化；`Frame::row_text` 长度校验；`Layout` 反序列化强制归一化 |
| `10d91fb` | 第十轮：ENC-04 收口（§9.14） | `Ciphertext` newtype 区分明文/密文；`GitHunk` 绑定来源路径与侧；`DiffHunk` 私有字段 + 索引 API；`TerminalElement` 只画 `Frame`，resize 回到 `TerminalView` |
| `10d91fb` | 第十一轮：高危 P1（§9.15） | 远程丢弃失败不再触发 clean、stash 按 commit、首次提交前取消暂存/丢弃、Git 编辑器与超时、无 final newline 的 patch、宽字符光标、鼠标修饰符与模式、等待锁存、热退出标签顺序、设置合并写、远程复制流式与清理、截断文件只读、上传下载移出 UI 线程 |
| `ec23b5c` | 第十一轮续：第二批高危（§9.15） | 子目录工作区路径、Git 测试不再静默跳过、index hunk 新鲜度、本地 pane 使用用户 Agent 注册表、图片头 fail-closed、远程 grep 不跟随链接、`exec_with_stdin` 并发写、GIT-08 CRLF、TERM-12 悬停 |
| `3255e3f` | 第十一轮续：第三批高危（§9.15） | REVERT_HEAD / revert continue、重命名同时暂存旧路径、OSC 7501 控制字符过滤、POSIX 反斜杠文件名、连接 id 饱和、Dock 切换清理内联编辑 |
| `1ab966d` | 第十一轮续：第四批高危（§9.15） | Paste/Focus 前排空 feed、Agent 颜色/icon 校验、POSIX 参数反斜杠引用、颜色正则与解析器一致 |
| `4d87cd7` | REM-29（§9.15） | `SshAuth::Agent`（OpenSSH agent / Pageant）、`SavedAuth::Agent` 持久化、SSH 表单第三种认证方式、keyboard-interactive 密码应答 |
| `7aa8b48` | EDT-12（§9.15） | 远程移动同名冲突弹窗、覆盖前备份并失败回滚、远程确认文案明确永久删除 |
| `c856e12` | GIT-14（§9.15） | 丢弃重命名时同时处理新路径与旧路径，本地/远程一致 |
| `1de995c` | 第十二轮：A 类数据安全 / 正确性（§9.16） | 异步编辑器打开的票据与原地刷新、移动后的标签路径、覆盖移动的撤销、远程状态根校验与目录防碰撞、远程写入保留权限、连接库版本/空档案/密钥合并、starship 内容校验与非 Windows 路径、POSIX 合法文件名 |
| `b1b4639` | 第十三轮：B 类远程一致性 / 功能缺陷（§9.17） | SSH 各阶段超时与密钥明文擦除、远程 Git 退出码与后处理、远程 Agent 扫描指纹、文件夹选择器与每标签告警、远程搜索根路径、终端超链接/下划线色/像素尺寸、Agent `env` 包装与 PATHEXT、拖放同侧校验、diff 横向滚动、远程 reveal、快捷键冲突与未知动作、UNC 路径、最近条目删除、重命名 Enter/Escape |
| `5c7668d` | 第十四轮：C 类性能（§9.18） | FILES 行模型按修订缓存、远程选择器防抖、截断目录提示、编辑器粘贴上限 |
| `cdf8909` | 第十四轮续：本地 Git 路径分批（§9.19） | `stage` / `unstage` / `discard` 按 24 KB 命令行预算分批 |
| `c47d82d` | 第十五轮：D 类测试补齐（§9.20） | §5 的 `TEST-01 ~ 25` 全部有回归测试；同时修复 CRLF 且末行无换行时 hunk 补丁无法应用的问题，并关闭 `TERM-15` / `TERM-19` / `UI-13` |
| `5f7c2c0` | 第十六轮：zoom 点击延迟（§9.21） | zoom 按钮按下不再触发 header 的同步 Git 激活；`activate_pane` / `activate_tab` 在目标已激活时只聚焦；尺寸探针改用 `defer` 在绘制后立即发 resize，不再依赖 paint 中无效的 `refresh` |
| 待提交（工作区） | 第十七轮：交互延迟 `PERF-01 ~ 03`（§9.21） | 切 tab / 点 pane 改为异步刷新 Git（worker + generation），分支/日志/储藏只在 GIT 面板可见时取；布局持久化改为 250 ms 去抖，退出和删除工作区时同步 flush；终端 paint 计时实测 0.52 ms 均值，P3 不做 |
| `438bb5d` + 2026-11-10 提交串 | 无 GPU（WARP）性能审计与第一批修复 | 见 [`PERF-AUDIT-2026-11-10.md`](PERF-AUDIT-2026-11-10.md)：Markdown 行内解析进缓存、编辑器每帧 O(n) 扫描、动图重绘、软渲染毛玻璃、终端底色/分配、Git 动作异步、本地保存异步、隐藏 pane、FILES 选中、搜索去抖、行展示串；本轮补 P0-05 / P1-09 / P2-16 / P2-17。同时更正 §9.7「元素树复用」的结论：GPUI 0.2.2 的 `refreshing` 门控使拆 `Entity` 无法启用 `AnyViewState` 复用，该条仍按「接受」处理 |
| 2026-11-12（工作区） | 无 GPU 逐帧成本：消除整窗过量绘制（审计第四批） | 见 [`PERF-NO-GPU-2026-11-12.md`](PERF-NO-GPU-2026-11-12.md)：场景覆盖面积 3.20→1.67 个整窗（内容井底色与 root 底色重复、终端 pane 底色与底色重复、root 整窗底色本身都是纯过量绘制）；2400×1300 + 6 万行洪水下 `frame interval` 67.9 ms→38–42 ms（≈15→25 fps），洪水期进程 CPU 386%→289%，空闲 CPU 不变。同时记录本机（Schannel 全坏、无 Rust/MinGW）的构建引导方式。反例：减少边框 quad、`radius=0` 两个实验无可测收益，未采用 |
| 2026-11-12 晚（工作区） | 分割线拖动只做归因（审计第五批 §11.4c） | 见 [`PERF-NO-GPU-2026-11-12.md`](PERF-NO-GPU-2026-11-12.md) §4：一次 30 步拖动在 2400×1300 为 **3.4–4.4 s CPU / 1.1 s 墙 / 34–45 帧**（~300% CPU），1600×900 为 **0.5–0.9 s CPU**；成本 = 每移动一次整窗 present（空 `on_drag_move`、夹紧不 notify、整场景 vs 满窗色块三种对照都相同）。**减少帧数的三种做法（手动拖动节流、拖动期保持网格、只画标记线）实测帧数减半而 CPU/墙钟不变，全部回退**；新增 `COBDECK_FRAME_TRACE=1` 逐帧日志（`cob_brand::FRAME_TRACE_ENV`），用来区分"一帧很贵"和"一次输入触发多帧" |
| `a6417a4` / `c56c7ab`（2026-11-11 提交串） | 无 GPU 审计后续批次 | P0-01 第二步（Markdown 预览按块虚拟化 + `link_offsets` 前缀和）、P1-01 第三步（终端逐行 shape 缓存）、P1-04（watcher 批次上限 + 编辑器 stat/read 搬 worker）、P1-06（协作取消 + 面板 `?term` 去抖）、P1-07（`Arc<SessionMeta>` 读侧）、P1-10/12、P2-06/11/12/13/19；`scripts/smoke.ps1` 新增 preview/bigfile fixture 与 phase。审计进度（2026-11-11）**31 完成 / 1 部分 / 9 未动 / 1 接受**，剩余清单见审计 §11 |

- P0：25 / 25 已修，全部有触发路径复核（P0-13 的报告描述已更正，见 §9.1）。
- P1：已修 60 余条、部分修复 40 余条（§9.3–§9.15 相加）；2026-11-02 已按当前代码逐条复核，§9.7 第 3 项改为精确清单；2026-11-04 第十二轮再关闭 11 个 A 类 ID（§9.16）。 2026-11-05 第十五轮补齐 §5 的全部测试缺口（§9.20），`TEST-01 ~ 25` 已无待办，并同时关闭 `TERM-15` / `TERM-19` / `UI-13`。
- 第四轮（§9.8，`3a46e0d`）：EDT-05 / 06 / 07 / 09 / 13 / 21、GIT-09 / 10 / 11、CFG-01 / 02、UI-17、TERM-03 / REM-26。
- 基线：`cargo test --workspace` 全绿，`cargo fmt --all -- --check` 通过，clippy 无新增 warning。

### 待办

按建议顺序排列。

**1. 封装重构 Phase 3（ENC-01 ~ ENC-04 已完成）**

- [x] `GitCommand`：本地 `cob-git` 与远程 `scm.rs` 共用命令字符串构建 + 修订/路径校验（当前远程分支绕过 `check_rel`，hunk patch 生成器有两份）→ 见 §9.10：`cob-gitcmd`
- [x] `SearchPlan`：把搜索选项编译成「本地 walker 参数 / 远程 grep 参数」两种后端，解析器只留一份（现在 `search.rs`、`app.rs`、`palette.rs` 三处各有一套 grep）→ 见 §9.11：`cob-search::plan`
- [x] `FsOps`：写 / 拷贝 / 删除的语义与冲突策略收敛成 trait，本地与 SFTP 各实现一次（P0-04~07 已各自修过，抽层用来锁住不变量）→ 见 §9.9：`cob-fsops`，`cob-fs` / `cob-remote` 共用 `FsOps`
- [x] `ENC-02`：键盘所有者枚举、`SpaceRuntime` 整体搬移，以及 editor / diff / image / navigation 模型移入 `app/editor_model.rs`、`app/image_model.rs`、`app/nav.rs`（§9.13）
- [x] `ENC-03`：会话标题只剩 `SessionMeta.title`（§9.13），会话状态只剩 `SessionHandle::meta()` 一份；持久化文件名见 §9.12
- [x] `ENC-04`：`ExplorerState` 私有化、`Frame::row_text` 长度校验、`Layout` 反序列化强制 `normalize`（§9.13）；本轮补完 hunk 归属（`GitHunk` 绑定来源、`DiffHunk` 索引 API）、`TerminalElement` 只画 `Frame`、`cob-secret::Ciphertext` 区分明文/密文（§9.14）

**2. 性能（2026-11-10 审计接手；剩余项见审计 §11）**

本清单原有条目已全部收口。2026-11-10 的无 GPU 审计另立了 41 条，2026-11-11 追加 P1-14，共 42 条（含本清单之外的终端/编辑器/搜索/遥测项）；截至 2026-11-11 为 **31 完成、1 部分（P2-16 cells 复用）、9 未动（P1-14 与 8 条 P2）、1 接受（P2-15，`uniform_list` 在 GPUI 内部）**。计数与逐条状态以 [`PERF-AUDIT-2026-11-10.md`](PERF-AUDIT-2026-11-10.md) §11 为准，本节不再单独维护。

- [x] `ui/text_field.rs::render_multiline` 每帧两次 shaping 且逐行 `to_string()`；Git 提交信息框常驻时最明显 → 按 `(value revision, 宽度, 字体, 颜色)` 缓存换行与 `ShapedLine`，paint/点击复用；值与字形文本用 `SharedString` 共享，不再每帧复制整个缓冲区
- [x] `app/modals.rs::hunk_modal` 每帧重建全部 hunk 预览 → `HunkView::new` 时一次性拆分、分类并缓存（`HunkPreview`），行文本为 `SharedString`
- [x] `app/ssh.rs::ssh_picker_modal` 每帧克隆并排序全部 `SavedSession`；`connections.rs::ssh_saved_section` 每行克隆配置 → `Connections::sorted_sessions()` 缓存 `Rc<Vec<SavedSessionRow>>`（含预格式化标签），点击时才克隆单个会话
- [x] `app/context_menu.rs` 的 Files / GitResource 菜单每帧再克隆 `selected_paths()` → 用 `Rc` 在菜单项间共享，点击时才克隆
- [x] FILES 行模型每帧重建：`ExplorerState::revision` + `file_rows_cache`，见 §9.18
- [x] `render_diff_row` / `render_editor` 的元素树每帧重建：**接受**（GPUI 结构性成本；缓冲区与解析缓存已修，`scripts/smoke.ps1` 的构造耗时远低于帧预算，按 §9.19 的“先测量再动”原则关闭，见 §9.22）

**3. 评审未修的 P1（§3、§5；2026-11-02 逐条复核，2026-11-07 收口）**

以下条目在 2026-11-07 的第十九轮中逐条处理，落地内容与测试见 §9.22。标记为“接受”的条目是按产品/成本决定关闭，不是修复。

- [x] `EDT-19 / 20 / 26`：Save All/Revert、dirty 文案、列表编号/表格宽列/可点击链接/ATX 尾 `#`、reload 路径统一
- [x] `REM-20 / 21 / 22 / 30 / 32 / 37 / 40 / 42 / 45 / 47 / 48 / 50`：tab 落盘、SFTP 重试、共享尺寸/超时、label 端口、known_hosts 回退、真实 has_children、exclude 接线、attrs 回退、损坏告警、路径规范化、品牌熵、主错误保留
- [x] `CFG-03 / 07 / 12`：本地/远程根分离访问器、反序列化即规范化、`storage.rs` 单一目录策略
- [x] `GIT-04 / 15`：类型化 `GitErrorKind`、`status --porcelain=v2 -z` 与原始字节路径（远程受 SFTP 字符串限制，见 §9.22）
- [x] `UI-02 / 04 / 14 / 22 / 25`：palette 模块归属、右键菜单键盘导航、图片探测进 `cob-fs`、口令提示、共享窗口选项
- [x] 全部 `TEST-01 ~ 25` 已有对应测试，见 §9.20
- [x] `MAYBE-04 / 05`：watcher 只把 `NotFound` 当删除；远程 attrs 缺失回退 `metadata`

- [x] `TERM-01 / 02 / 10`：命令队列有界背压、句柄字段私有与单消费者事件流、颜色风格去重
- [x] `REM-02`：去掉 `2>/dev/null`，排除目录来自 `IGNORE_DIRS` 与设置
- [x] `AGT-03 / 04 / 12 / 14 / 16 / 17`：最深优先分类、平台告警、规则表由 catalog 派生、限额生效、cmd `%`/`!` 转义、双语内置目录
- [x] `EDT-15 / 16 / 23`；`EDT-17` 见 §9.22 的接受说明；`EDT-27` 拆分为 `app/editor/{mod,diff,find,image,...}.rs`
- [x] `EDT-12`：接受 SFTP 无回收站的永久删除（明确的确认文案；GIT 远程丢弃在“丢弃到回收站”开启时拒绝 `clean -f`）
- [x] `REM-06 / 07 / 29`：远程丢弃安全拒绝、SSH 窗口把 stash 标记为不可用、`~/.ssh/config` 已接入（一次性验证码 UI 仍缺，见 §9.22）
- [x] `CFG-05 / 06`：id 唯一性修复、主题 key 跟随 `cob-brand`
- [x] `GIT-08 / 19`：真实文件模式、单一 `FILE_LIMIT`
- [x] `UI-05 / 11 / 12 / 26 / 27`：对话框 Enter、图片动画帧上限、品牌常量与签名脚本
- [x] `REM-36`：接受库层限制，保留截断提示

已由 §9.17 关闭：`TERM-06 / 09 / 13`、`AGT-11 / 18`、`EDT-10 / 18 / 24 / 25`、`REM-01 / 03 / 04 / 10 / 13 / 14 / 15 / 17 / 27 / 49`、`UI-03 / 06 / 20 / 21`。

已由 §9.18 关闭：`REM-16`、`EDT-22`；FILES 行模型改为按修订缓存。

已由 §9.19 关闭：`GIT-06`（本地 Git 路径按命令行预算分批）。

已由 §9.20 关闭：`TEST-01 ~ 25` 的全部测试缺口（本轮补完 `02 / 03 / 04 / 09 / 10 / 11 / 14 / 15 / 16 / 17 / 18 / 19 / 20 / 22 / 23 / 24 / 25`，其余此前已有覆盖）；同轮测试同时关闭 `TERM-15`（wake 契约）、`TERM-19`（OSC 标题 / OSC 52 端到端）、`UI-13`（WebP 头部与字节上限）。

已由 §9.15 关闭：`REM-05 / 12 / 19 / 28 / 33 / 34 / 35 / 38 / 43`、`GIT-05 / 12 / 13 / 14 / 16 / 17 / 18 / 20`、`TERM-04 / 08 / 12 / 18`、`AGT-01 / 07 / 08 / 15`、`CFG-11`、`EDT-11`、`UI-10 / 19`。

**4. 并行工作（已随 `3a46e0d` 合入）**

- [x] `apps/desktop/src/ui/terminal_view.rs`（滚动条拖拽、历史区方向键）、`crates/cob-session/src/actor.rs`（`Command::ScrollTo`）、`crates/cob-term-core/src/terminal.rs`（`Terminal::scroll_to`）：已随 `3a46e0d` 合入并跑过全量测试

**5. 交互延迟（§9.21，2026-11-06 记录）**

- [x] `PERF-01`（P1）pane / tab 真实切换仍同步跑 6–8 个 git 子进程（实测 453 ms，GIT 面板打开时约翻倍）→ 激活路径改用 `sync_git_async`（worker + generation），分支/日志/储藏只在 GIT 面板可见时取；实测切 tab 1.14 ms（§9.21）
- [x] `PERF-02`（P2）`persist_layouts` 的读 + 序列化 + `fsync` 在 UI 线程（实测 2.3–3.6 ms，冷启动 155 ms）→ 250 ms 去抖合并写；`Drop` 与删除工作区同步 `flush_layouts`
- [x] `PERF-03`（P3，先测量）`TerminalElement::paint` 每帧重新 shape 可见行，无 `ShapedLine` 缓存 → 已加 paint 计时；145×42 网格、持续输出下平均 0.52 ms、最差 3.20 ms（600 帧），远低于帧预算，**决定不做缓存**

### 建议顺序

1. ~~`FsOps`~~、~~`GitCommand`~~、~~`SearchPlan`~~、~~ENC-02 / ENC-03 / ENC-04~~：Phase 3 已完成（§9.9–§9.14）。
2. ~~剩余 P1 中「数据丢失 / 崩溃」类~~：已完成一轮（§9.8），剩余行为漂移类按 §9.7 待办继续。
3. ~~`§5` 的测试缺口~~：第十五轮已全部补齐（§9.20）。
4. `render_diff_row` / `render_editor` 的元素树复用（需要子实体或增量 diff，单独设计）。
5. 剩余 P1 行为项（`VSCODE-PARITY.md:1025` 的 FilesService 门面属于 S6，不在评审轮次内）。H 类文档漂移已于 2026-11-05 修正：`VSCODE-PARITY.md:1002` 的 `app.rs` 拆分、`VSCODE-PARITY-TODO.md:194` 的帧预算父项、已暂存侧 undo 的过期注记，以及本节的 REM-02 归类。
6. 交互延迟：先 `PERF-01`（激活时的同步 Git，用户能直接感知的 450 ms），再 `PERF-02`（布局持久化 fsync），最后按测量结果决定是否做 `PERF-03`（终端逐帧 shaping 缓存）。见 §9.21。

## 9.8 第四轮：P1 数据丢失 / 崩溃类（2026-11-02）

按 §9.7 的建议顺序第 2 项，先处理剩余 P1 中会造成数据丢失或崩溃的条目。

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| EDT-21 | `EditorLineIndex::fits` 逐段校验字符边界与行尾 `\n`；同字节长度的重载不再在多字节字符中间切片 | `editor_line_index_rejects_a_same_length_buffer_with_a_split_character` |
| EDT-07 | `set_active_file` 不再用新载入的 `OpenFile` 覆盖同路径脏标签；冲突 / 外部变更横幅的显式 Reload 改走 `replace_active_file` | `a_dirty_tab_survives_a_reload_of_the_same_path` |
| EDT-05 | hunk 回退按点击时绘制的 `Rc<RefCell<DiffView>>` 定位标签，标签顺序变化不再回退到另一文件 | —（UI 路径，类型 + 行为评审） |
| EDT-06 | 本地 hunk 回退 / 撤销用 `DiffView.repo_root` 重新打开仓库，不再使用当前活动工作区的 `self.git` | —（UI 路径） |
| EDT-09 | 切换或删除工作区时清空文件剪贴板、移动冲突、内联编辑、文件撤销栈与 diff 回退补丁，旧根路径不会应用到新工作区 | —（UI 路径） |
| EDT-13 | 重命名同步 diff 标签的真实路径并重建标签；删除按 `save_path` 移除 diff 标签 | `a_renamed_diff_tab_rebuilds_its_label_from_the_file_path`（标签）；路径匹配为 UI 路径 |
| GIT-09 | `update_working_text` 不再无条件把 `truncated` 置 false，重算后重新套用行数上限 | 随 GIT-10 的两条测试 |
| GIT-10 | `worktree_matches` 同时比较行尾与 BOM；`update_working_text` 保留工作树原有 CRLF/BOM（编辑缓冲区恒为 LF） | `worktree_matches_rejects_an_eol_or_bom_only_change` / `editing_working_text_preserves_the_files_line_endings` |
| GIT-11 | `unstage_all` 仅在 `HEAD` 不存在（首次提交前）时才退回 `rm --cached -r`；其它 reset 失败原样返回 | `unstage_all_works_before_the_first_commit` |
| CFG-01 | `state.json` 版本高于本构建时保留原文件（重命名为 `broken` 备份）并拒绝加载，避免旧版本降级覆盖新结构 | `a_newer_state_version_is_preserved_instead_of_downgraded` |
| CFG-02 | 加载时丢弃空 id / 空 root 与重复 id，列表不再出现两行同一工作区 | `duplicate_or_empty_workspace_ids_are_dropped_on_load` |
| UI-17 | `CF_HDROP` 用 `OsStr::encode_wide` 原样写入；非 Unicode 文件名不再被替换成 U+FFFD | `a_non_unicode_name_keeps_its_original_wide_units` |
| TERM-03 / REM-26 | `Feed::Exit` 先挂起，排空 `Feed::Eof` 之前的尾部字节后只 finish 一次；SSH 在 Exit 后补发 Eof；EOF 先到则 Exit 立即完成；2 秒兜底防止永不结束 | `output_queued_after_an_exit_is_parsed_before_finishing` / `an_exit_after_eof_finishes_without_waiting_for_the_drain_timeout` / `a_normal_exit_is_reported_once`（改为也发 Eof） |

### 验证

- `cargo test --workspace`：全部测试套件通过（新增 11 条回归测试；`cobdeck` 130 条、`cob-session` 32 条）。
- `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets` 无 error、无新增 warning（剩余为既有的 `collapsible_if` 等风格类）。

## 9.9 第五轮：ENC-01 / FsOps（2026-11-02）

把本地与 SFTP 的文件「变更 / 保存」语义收敛到新 crate `crates/cob-fsops`。IO 仍分别留在 `cob-fs` 与 `cob-remote`，两边只实现同一个 `FsOps` trait 的路径大小写规则，其余决策全部是默认方法，避免再次各写一套。

| 决策 | 收敛前 | 收敛后 |
| --- | --- | --- |
| 同路径 / 大小写 | 本地 `from_path == to_path`；远程 `source == target` | `MutationCheck { no_op }`；Windows 仅允许大小写改名，POSIX 不允许 |
| 目录移入自身 | 本地 `Path::starts_with`；远程字符串 `starts_with("{source}/")` | 统一的组件级 `is_under`（`src` 与 `src-old` 不误判） |
| 目标已存在 | 本地 / 远程各一段 `Exists` 判断 | `DestinationPolicy::MustNotExist / Replace` |
| 复制符号链接源 | 本地 `Unsupported`；远程 `Sftp` | 统一 `SymlinkCopySource`，由各后端映射错误 |
| 保存 etag | 本地 / 远程各一段 `expected != current` | `WriteDecision::Proceed / Missing / Conflict` |
| 临时文件名 | 两处 `.{slug}-tmp-{pid}-{counter}` | `FsOps::temp_file_name`（同一计数器） |

落地改动：

- 新增 `crates/cob-fsops`：`FsOps` trait、`MutationKind` / `DestinationPolicy` / `MutationProblem` / `WriteDecision`、7 条纯单元测试。
- `cob-fs::LocalFs`：`rename` / `copy` / `write_file_encoded` 改走 trait；`case_insensitive_paths` 在 Windows 为 true。
- `cob-remote::RemoteFs`：`copy` / `rename` / `write_bytes` 改走 trait；`case_insensitive_paths` 恒为 false。
- `docs/ARCHITECTURE.md`、`CLAUDE.md` 的 crate 清单补上 `cob-fsops` 与 `cob-persist`。
- 删除语义本地 / 远程已经一致（都只解析父目录、对最终项 `symlink_metadata`），没有可抽的决策，故意不再套一层空 trait 方法。

### 验证

- `cargo test -p cob-fsops`：7 通过。
- `cargo test -p cob-fs`：20 通过（符号链接变更、失败保存保留原文件等既有回归仍绿）。
- `cargo test -p cob-remote`：5 + `sftp_e2e` 1 通过。
- `cargo test --workspace` 全绿；`cargo fmt --all -- --check` 通过；clippy 无新增 warning。
- 后续：`GitCommand` 见 §9.10；`SearchPlan` 尚未开始。

## 9.10 第六轮：ENC-01 / GitCommand（2026-11-02）

本地 `cob-git` 与远程 `scm.rs` 原先各自拼 Git 命令；远程路径完全不经过 `check_rel`，hunk patch 生成器也有两份。现在统一到新 crate `crates/cob-gitcmd`。

| 能力 | 收敛前 | 收敛后 |
| --- | --- | --- |
| 路径校验 | `cob-git::check_rel` 私有；远程直接拼接 | `check_path(path, PathPlatform)`：Windows 拒绝盘符 / ADS / `..`，POSIX 保留 `:` 与 `\`，两边都拒绝 `-` 开头与控制字符 |
| 分支 / 修订 | 本地私有校验；远程不校验 | `check_branch` / `check_revision`（`git check-ref-format` 规则），远程 `switch` / `branch -d` / `push -u` 也走这里 |
| 命令构建 | 本地 argv + 远程格式化字符串 | `GitCommand` 同时渲染 argv 与 POSIX shell；字面量原样输出，数据经唯一引用规则 `shq` 转义 |
| 远程命令 | `scm.rs` 16 处手写 `git -C ...` | `status` / `branch_list` / `log` / `diff` / `apply` / `stage_paths` / `unstage_paths` / `restore_worktree` / `clean` / `checkout_side` / `switch` / `switch_create` / `branch_delete` / `push` / `push_upstream` / `pull` / `fetch` / `continue` / `show_file` / `show_commit` / `stash_show` / `commit` |
| hunk patch | `app.rs::hunk_patch` 与 `cob-git::stage_hunk` 内联格式各一份 | `cob_gitcmd::hunk_patch`，本地按钮与远程 SSH 共用；行模型版 `FileDiff::patch_for_hunk` 保留（带 `new file mode` 等额外头） |
| 本地接入 | 全部手写 argv | `GitRepo::run_command` / `run_stdin_command` / `run_bytes_command` 使用同一构建器；status / diff / hunk / stage / unstage / commit / branches / switch / continue / fetch / pull / push 已迁移 |

落地改动：

- 新增 `crates/cob-gitcmd`：`PathPlatform`、`GitCommand`、`CommitFlags`、路径 / 分支 / 修订校验、命令构造器与 8 条单元测试。
- `cob-git`：`check_rel` / `check_branch_name` 委托给共享层；关键命令改用 `run_command`；`stage_hunk` 复用 `hunk_patch`。
- `scm.rs` / `editor.rs`：所有 `git -C` 字符串改由 `cob-gitcmd` 生成，验证失败在 SCM 面板报错而不是发给 shell。
- `CLAUDE.md`、`docs/ARCHITECTURE.md` 的 crate 清单补上 `cob-gitcmd`。

### 验证

- `cargo test -p cob-gitcmd`：8 通过；`-p cob-git`：30 通过；`-p cobdeck`：130 通过（含 smart commit 的三条既有断言）。
- `cargo test --workspace` 全绿；clippy 无新增 warning。
- 剩余：`SearchPlan` 尚未开始。

## 9.11 第七轮：ENC-01 / SearchPlan（2026-11-02）

把搜索选项编译成「本地 walker / 远程 grep」两种后端，并把远程输出的解析收敛到 `cob-search::plan`。

| 能力 | 收敛前 | 收敛后 |
| --- | --- | --- |
| 选项编译 | `search.rs` 手拼 `grep` 参数；palette 另拼一套 | `SearchPlan::remote_command`：同一 `SearchOptions` 同时服务本地 walker 与远程 grep |
| 大小写 | 远程只看 `case_sensitive`，忽略 `smart_case` | 用 `effective_case_sensitive(query)`，大小写折叠规则与本地一致 |
| 隐藏文件 | 远程不过滤隐藏文件（名称列表除外） | `hidden=false` 时加 `--exclude='.*'`，与本地 walker 一致 |
| 解析器 | `app.rs::parse_remote_file_search` + `palette.rs` 内联解析两份 | `parse_remote` / `parse_grep_lines` / `parse_file_list` 一份 |
| 命令面板 | 自建 `grep -RInF`、固定排除、区分大小写、100 行上限 | 复用 `SearchPlan`（Content 模式），共享 include/exclude/隐藏规则 |
| Replace All | 自行按行切分 `grep -l` 输出 | `parse_file_list` |

落地改动：

- `crates/cob-search/src/plan.rs`：`SearchMode`（Matches / Content / Files）、`SearchPlan`、`ParseCaps`、远程命令构造与 6 条解析/命令测试。
- `apps/desktop/src/app/search.rs`：远程搜索、Replace All 改用 plan；删除 `RemoteSearchMode`、`remote_search_command` 与私有常量和解析。
- `apps/desktop/src/app/palette.rs`：命令面板的 `?` 搜索改用 `Content` 模式与 `parse_grep_lines`。
- `apps/desktop/src/app.rs`：删除 `parse_remote_file_search` / `path_is_hidden` 及其测试（测试迁入 `cob-search::plan`）。
- `docs/ARCHITECTURE.md` 的 `cob-search` 说明补上 plan 模块。

仍然存在的远程差异（记录，不在本轮范围）：`grep` 无法表达 `multiline` 的跨行语义，也不读取 `.gitignore`；路径形 include/exclude glob（含 `/`）仍被跳过，`grep --include` 只匹配 basename。这些属于 REM-01/REM-02 的后续条目。

### 验证

- `cargo test -p cob-search`：22 通过（新增 6 条 plan 测试）。
- `cargo test -p cobdeck`：129 通过（原远程解析测试已迁走）。
- `cargo test --workspace` 全绿；clippy 无新增 warning。

## 9.12 第八轮：ENC-03（部分）/ CFG-09 持久化文件名单一权威（2026-11-02）

`state.json` 及其兄弟文件原先在 `app.rs`、`connections.rs`、`workspaces.rs`、`remote.rs` 四处各自推导，改一个名字要同步四个模块。新增 `apps/desktop/src/storage.rs`，作为状态目录下所有文件名的唯一来源。

| 文件 / 目录 | 收敛前 | 收敛后 |
| --- | --- | --- |
| `state.json` | `state_path_under` / `migrate_legacy_state` / 测试各自 `join` | `storage::state(dir)` |
| `layouts.json` | `workspaces.rs::layouts_path`、`app.rs::load_layout_store` | `storage::layouts(state_path)` |
| `workspace-state.json` | `app.rs` 内联 | `storage::workspace_state` |
| `last-session.json` | `load/save_last_session` 各写一次 | `storage::last_session` |
| `recents.json` / `ssh-sessions.json` | `connections.rs` 两处 | `storage::recents` / `ssh_sessions` |
| `known_hosts` 回退 | `app.rs` 内联 | `storage::known_hosts` |
| `backups/` 与热退出文件 | `workspaces.rs` 自带 sanitize | `storage::backup(state_path, workspace_id)` |
| `remote/<user>@<host>-<port>/` | `remote.rs::remote_state_path` | `storage::remote_state_path(global, user, host, port)` |

- 文件名的 sanitize 规则也随之一处化：workspace id 只保留字母数字、`-`、`_`；远程主机名额外保留 `.` 与 `@`，`/` 等字符替换为 `_`，因此主机名无法逃出 `remote/` 子树。
- 新增 3 条纯路径测试（兄弟文件、备份 sanitize、远程作用域）。
- ENC-03 的其余两项（会话标题、会话状态的多源真相）本轮未动。

### 验证

- `cargo test -p cobdeck`：131 通过（原远程路径测试迁入 `storage`）。
- `cargo test --workspace` 全绿；clippy 无新增 warning。

## 9.13 第九轮：ENC-02 / ENC-03 / ENC-04 收口（2026-11-02）

### ENC-03 会话标题：只剩 `SessionMeta.title`

原先同一份 OSC 0/2 标题被解析三次、存三份：`cob-term-core::Terminal`（vte/alacritty）、`cob-agent::OscScanner`（进 `SessionMeta.title`）、`Frame.title`（随帧下发）。侧栏读 `SessionMeta`，终端测试读 `Frame`，两处可能不同。

| 改动 | 结果 |
| --- | --- |
| `cob-term-core` 删除 `Terminal::title`、`Terminal.title`、`TerminalOutput.title`、`Frame.title`、`EventListener` 的标题存储 | 模拟器不再保存第二份标题；OSC 0/2 仍被完整消费 |
| `SessionEvent::Title` 删除 | 没有消费者；事件枚举不再携带重复标题 |
| `cob-agent::StatusTracker` 增加 `title()` 访问器 | actor 的屏幕检测 `Screen.title` 也改用 tracker 标题 |
| 新增 actor 测试 `the_session_title_comes_from_the_meta_tracker` | `spawn_stream` 写入 OSC 标题后，`SessionHandle::meta().title` 是唯一可见结果 |

### ENC-03 会话状态：`SessionHandle` 的元数据互斥量是唯一副本

`SessionEvent::Meta` 原先携带整份 `SessionMeta`，与 `SessionHandle.meta` 互斥量并存；事件队列满时 UI 的副本会落后。现在：

- `SessionEvent::Meta` 变成无载荷的「已变化」通知；actor 只更新互斥量，不再克隆快照入队。
- `TerminalView` 删除 `pub meta: SessionMeta` 缓存；按键判断、侧栏、Explain 弹窗都直接读 `pane.session.meta()`。
- `sync_meta` 少一次 `SessionMeta` 克隆（含标题/任务/agent 字符串）。

### ENC-02 键盘所有者与空间状态

- 新增 `KeyboardOwner` 枚举与 `CobDeckApp::keyboard_owner()`（`app/panes.rs`）：对话框、菜单、弹窗只在这一处列出，顺序与按键分发一致；`modal_is_open()` 变为 `keyboard_owner().is_modal()`。
- `keys.rs` 中编辑器全屏的 Esc 判断原先手写一份部分模态清单，现改用 `modal_is_open()`，新增模态不会再漏。
- `SpaceRuntime` 增加 `take_active` / `install`：布局、窗格、编辑器、活动编辑器与导航历史必须整体搬移，`switch_workspace` 不会只换一半；`nav` 也改为按工作区隔离，Alt+← 不会跳到另一个工作区的路径。
- editor / diff / image / navigation 模型已从 `app.rs` 搬入子模块：`app/editor_model.rs`（`OpenFile`、`DiffView`、`DiffRevertUndo`、`DiffWorkingFile`、quick-diff、`EditorCloseScope`）、`app/image_model.rs`（查看器几何、缩放/平移、动画时钟）、`app/nav.rs`（`NavigationHistory`）。diff 渲染助手移入 `app/editor.rs`，diff 工作区文本/标签助手移入 `editor_model.rs`。类型与字段以 `pub(super)` 暴露给 `app` 子树，`app.rs` 从 4.86k 行降到约 4.0k 行。

### ENC-04 不变量

| 位置 | 改动 |
| --- | --- |
| `cob-explorer::ExplorerState` | `nodes / selection / anchor / sort / filter / show_hidden / nesting / nested_collapsed / badges` 改为私有；新增 `nodes()`、`is_empty()`、`show_hidden()`、`single_selection()`、`set_show_hidden()`、`set_filter()`、`set_nesting()`、`set_badges()`；`find_mut` 删除，排序与选择剪枝不能再被绕过 |
| `cob-term-core::Frame::row_text` | 逐行用 `get(start..start + cols)` 校验单元格缓冲区长度；畸形帧（截断的测试帧或未来的生产者 bug）返回空串而不是越界 panic，新增 `a_truncated_cell_buffer_reads_as_empty_instead_of_panicking` |
| `cob-layout::Layout` | 改为手写 `Deserialize`，反序列化后强制 `normalize()`：不存在的活动 tab/pane 被修复、split 比例被夹到 `MIN_RATIO..MAX_RATIO`；新增 `deserialization_normalizes_stale_tabs_and_panes`。`AppSettings::load` 与 `WorkspaceSet::load` 原本就归一化 |

### 验证

- `cargo test -p cob-term-core -p cob-agent -p cob-explorer -p cob-layout`：全部通过（cob-layout 6 条，含新的反序列化归一化用例）。
- `cargo test -p cob-session`：33 通过（新增标题来源测试）。
- `cargo test -p cobdeck`：131 通过。
- `cargo fmt --all -- --check` 通过；clippy 仅剩既有风格 warning。

## 9.14 第十轮：ENC-04 收口（2026-11-02）

§9.13 已把 `ExplorerState`、`Frame::row_text` 和 `Layout` 反序列化收紧；本轮把 ENC-04 剩下的三项从不变量约定改成类型或 API 强制。

| 位置 | 改动 |
| --- | --- |
| `cob-secret::Ciphertext` | 新增 newtype：`protect` 返回它，`unprotect` 只接受它，字段私有、`Debug` 输出 `Ciphertext(***)`。`SavedAuth` 的 `secret` / `passphrase` 改为 `Option<Ciphertext>`，明文与密文不再同型；`#[serde(transparent)]` 保证 `ssh-sessions.json` 的格式不变 |
| `cob-git::GitHunk` | 字段私有，新增 `path()` / `staged()` / `header()` / `body()` 等访问器；`parse_hunks(path, staged, text)` 在解析时记录来源，`patch()` 与 `GitRepo::stage_hunk(hunk)` 直接使用绑定值，hunk 不能再被应用到另一个文件或另一侧 |
| `cob-git::DiffHunk` / `FileDiff` | 字段私有、只读访问器；`reverted_worktree_bytes` / `patch_for_hunk` / `revert_worktree_hunk` / `revert_index_hunk` 改为接收 `hunk_index`，越界返回错误，调用方无法构造或传入“不属于此 diff”的 hunk |
| `apps/desktop/src/ui/terminal.rs` | `TerminalElement` 不再持有 `SessionHandle`，也不再在 `prepaint` 中 resize，只按 `Frame` 绘制；新增纯函数 `grid_size`，绘制与 resize 共用同一套网格计算 |
| `apps/desktop/src/ui/terminal_view.rs` | 绘制期的尺寸探针把 bounds 与单元格网格交给 `TerminalView::apply_bounds`，由视图发起有序的 `SessionHandle::resize`；`bounds` / `last_size` 不再需要共享 `Mutex` |

### 验证

- `cargo test --workspace`：全绿（新增 `parsed_hunks_are_bound_to_their_path_and_side`、`diff_hunk_operations_require_an_existing_hunk`、`grid_size_fits_the_bounds_and_stays_usable`、`ciphertext_debug_redacts_the_blob`、`ciphertext_newtype_keeps_the_stored_json_shape`）。
- `stage_single_hunk` 改为从 staged 侧重新解析 hunk 来验证“取消暂存”，与新 API 的来源绑定一致。
- `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets` 无新增 warning。

## 9.15 第十一轮：高危 P1 修复（2026-11-02）

按 §9.7 待办第 3 项，先处理会造成数据破坏、错误操作或 UI 卡死的条目。每项都尽量抽成纯函数并附回归测试。

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| REM-05 | 远程 `discard_staged` 组合改为 `reset && (restore \|\| clean)`：reset 失败时不再执行破坏性的 `clean -f`。组合抽成 `remote_discard_staged_command` | `scm::tests::a_failed_remote_reset_never_reaches_the_destructive_clean` |
| REM-06 | 丢弃确认框按“远程未跟踪 / 本地回收站 / 永久删除 / 跟踪文件”分别说明后果，不再对未跟踪文件谎称“恢复到 HEAD” | —（UI 文案，行为不变） |
| REM-12 | 密码认证下，身份改到没有已存密钥的主机且密码为空时直接报错，不再以空密码连接并保存无密钥档案；密钥认证仍允许空口令 | —（UI 路径） |
| REM-19 | 新增 `AppSettings::merge_foreign_changes` + `load_for_merge`；`save_settings` 先读盘合并再写，窗口尺寸等局部改动不再抹掉另一窗口刚改的设置 | `cob-config::tests::a_settings_save_keeps_another_windows_changes` |
| REM-34 / 35 | 远程复制改为 64 KiB 分块流式读写，不再整文件进内存；复制失败时递归清理半写目标，允许重试 | 既有 `sftp_e2e` 复制用例 |
| REM-38 | 读取后再校验 `READ_LIMIT`（TOCTOU）；截断缓冲区一律 `read_only`，保存路径也拒绝 `truncated`，避免把前 5 MB 写回覆盖整个文件 | —（模型 + UI 路径） |
| GIT-08 | `patch_for_hunk` 补 `\ No newline at end of file` 标记、按 Git 的 C 风格规则引用路径、按各侧保留 CRLF；文件 mode 仍是固定 100644 | `a_patch_keeps_the_missing_final_newline_markers` / `patch_headers_quote_paths_git_would_misparse` / `a_crlf_patch_keeps_carriage_returns` |
| GIT-13 | 无 HEAD 时 `unstage` / `discard_staged` 改用 `git rm --cached -r`，首次提交前也能取消暂存和丢弃 | `unstage_works_before_the_first_commit` / `discard_staged_works_before_the_first_commit` |
| GIT-16 | `GitStash` 记录 commit id；apply / pop / drop / show 在操作时把 commit 解析成当前 `stash@{n}`，位置变化不会再操作错条目 | `a_stash_is_applied_by_commit_after_its_position_shifts` |
| GIT-18 | 所有 Git 子进程固定 `GIT_EDITOR=true`；`run_bytes` / `run_stdin` 统一超时（120 s），超时 kill 并报错 | `git_editor_is_pinned_so_a_command_never_opens_one` / `a_hung_command_is_killed_at_its_deadline` |
| TERM-08 | 光标落在宽字符 spacer 时左移到字形列 | `a_cursor_on_a_wide_character_spacer_uses_the_glyph_column` |
| TERM-12 | `encode_mouse` 接收 Shift/Alt/Ctrl 修饰位；`Modes` 新增 `MouseMode`（Click/Drag/Motion），1000 模式不再收到 drag；1003 上报无按键悬停（code 35）；经典协议坐标上限改为 223 | `mouse_modifiers_and_motion_modes` / `classic_mouse_coordinates_are_capped_at_223` |
| TERM-18 | 模块文档不再声称支持 Kitty 键盘协议 | —（文档） |
| AGT-07 | 只有命中等待规则的输出才刷新 `waiting` 锁存；无关输出不再提前清除 5 分钟窗口 | `unrelated_output_does_not_clear_a_pending_wait` |
| CFG-11 | 热退出恢复按原位置替换标签，不再把脏标签移到末尾；活动标签按路径恢复，索引不会因跳过条目而错位 | —（UI 路径） |
| EDT-11 | 远程上传用 `tokio::fs::read`；下载的本地写入移到运行时任务，UI 回调只更新状态 | —（行为路径） |

### 第二批（同日）

逐条复核 §3 与 §5 后补上第二批高危项：

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| GIT-12 | `status` 固定 `status.relativePaths=true`；工作区在仓库子目录时状态、`diff -- path`、`root.join(path)` 现在共用工作区相对路径；`show` 改用 `HEAD:./path` / `:./path`，子目录工作区能读取自己的 index/HEAD；状态里 `../` 开头的仓库外条目被丢弃 | `a_subdirectory_workspace_keeps_paths_relative_to_the_workspace` |
| GIT-20 | `temp_repo` / `temp_repo_unborn` 改为创建或 git 命令失败时 panic，不再静默跳过（此前 TEMP 不可写时所有相关测试假装通过） | 全部 `cob-git` 用例现在真正执行 |
| GIT-05 | `revert_index_hunk` 先读当前 index blob 与 diff 的 new 侧比较，index 在 diff 加载后被重新暂存时直接报“重新打开”，不再把过期 hunk 交给 `git apply` | `reverting_a_stale_index_hunk_is_refused` |
| AGT-01 | `SessionConfig.agents: Option<Vec<RegistryAgent>>`；本地 pane 使用 UI 解析出的注册表（含自定义与禁用），`None` 才回退内置默认 | —（actor 装配，类型保证） |
| UI-12 | 已知图片格式但头部无法解析时返回 `ImageLimit::Unreadable` 并拒绝预览（不再 fail-open）；本地文件读/打开失败同样拒绝；JPEG 填充字节 `0xFF` 正确跳过 | `a_malformed_known_format_is_refused_instead_of_decoded` / `jpeg_fill_bytes_before_a_marker_are_skipped` / `a_missing_local_file_is_refused` |
| REM-02 | 远程 grep 从 `-R` 改为 `-r`，不再跟随工作区内的符号链接读到根外文件（stderr 仍被丢弃，排除目录仍是固定列表 → 条目保持部分修复） | `remote_grep_does_not_follow_symlinks` |
| REM-28 | `exec_with_stdin` 把 stdin 写入放到独立任务，与 stdout/stderr 排空并行；大 patch + 大量输出不再互等死锁，退出时 abort 写任务 | —（并发路径，靠行为评审） |

### 第三批（同日）

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| GIT-17 | `GitOperation` 增加 `Revert`，`operation()` 检测 `REVERT_HEAD`，Continue 按钮执行 `git revert --continue`（本地与远程同一构建器） | `an_in_progress_revert_is_detected` |
| GIT-14 | 暂存/取消暂存/丢弃一个重命名时同时带上 `orig_path`：本地 `discard` 同时恢复旧路径、清理新路径；远程按路径组合 `(restore \|\| clean)`，暂存侧再前置 `reset &&` | `staging_a_rename_includes_the_old_path` / `a_failed_remote_reset_never_reaches_the_destructive_clean` |
| AGT-08 | OSC 7501 的 task/status 文本过滤全部控制字符并截断 160 字符，终端输出不能向侧栏注入换行或转义 | `osc7501_task_drops_control_characters` |
| REM-33 | `normalize_rel` 不再把 `\` 改写为 `/`；POSIX 服务器上含反斜杠的合法文件名恢复可访问 | `normalize_rel` 既有单测已改 |
| REM-43 | `next_id` 与 `max(id)+1` 改为饱和加法，损坏文件里的 `s18446744073709551615` 不再导致 panic | `an_exhausted_id_counter_does_not_panic` |
| UI-10 | 切到 SEARCH/GIT 或隐藏 dock 时清除 FILES 内联编辑；隐藏的输入框不再吞键（`show_dock_tab` 同样处理） | —（UI 路径） |
| TERM-04 | `Paste` / `Focus` 处理前先排空已到达的 feed（64 KiB），括号粘贴与焦点上报使用程序刚设置的 modes；Resize 仍按 512 KiB 契约排空 | —（并发顺序，行为评审） |
| AGT-15 | 非法颜色返回 `AgentField::Color`（不再静默替换默认色）；icon 过滤控制字符并返回 `AgentField::Icon` | `invalid_color_and_icon_are_reported` |
| AGT-16 | `SAFE_TOKEN_RE` 不再把反斜杠当作安全字符，POSIX 参数会正确单引号包裹；cmd 的 `%` / `!` 展开仍是残留 | `quoting_per_shell`（新增反斜杠断言） |
| UI-19 | 颜色正则收紧为 3/6/8 位，与 `parse_hex_color` 完全一致，4/5/7 位不再通过校验后被静默替换 | `invalid_color_and_icon_are_reported` |
| REM-29 | 新增 `SshAuth::Agent`：Unix 走 `SSH_AUTH_SOCK`，Windows 走 OpenSSH named pipe 并回退 Pageant；依次尝试 agent 身份（普通公钥与 OpenSSH 证书）。密码认证失败后自动尝试 keyboard-interactive 并用同一密码应答。`SavedAuth::Agent` 可持久化，SSH 表单新增第三种认证方式。`~/.ssh/config` 与一次性验证码输入仍缺 | `agent_auth_round_trips_without_a_secret` |
| EDT-12 | 远程移动遇到同名目标时与本地一样弹出覆盖/取消/保留两者；覆盖先把目标改名为 `.cobdeck-old-<ts>` 备份，源移动失败时回滚，成功后删除备份；确认框对远程明确写“永久删除”。远程删除仍无回收站/撤销（SFTP 无回收站，未做本地暂存回收） | `a_remote_move_conflicts_only_with_a_different_existing_name` |

仍未处理的高危项：`EDT-12`（远程复制/移动/删除无撤销、无回收站、无冲突确认，属于功能设计）、`REM-29`（keyboard-interactive / ssh-agent / ssh_config，属于连接能力缺口）、`GIT-08` 的 file mode、`GIT-18` 的超时只能兜底不能取消、`GIT-14` 的丢弃路径仍只带新路径。

### 验证

- `cargo test --workspace`：全绿（480 通过、0 失败、3 ignored；新增 7 条回归测试）。
- `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets` 无新增 warning。

## 9.16 第十二轮：A 类数据安全 / 正确性（2026-11-04）

按“只做 bug 与性能问题”的取舍，先从剩余待办中挑出数据丢失、状态串台和明确错误行为的 A 类条目。新功能与纯重构不在本轮。

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| EDT-04 | 新增 `CobDeckApp::editor_open_seq` 打开票据。显式打开（`open_at`、`open_commit`、`open_stash`、无 `focus_hunk` 的 diff 打开）在异步完成后只有仍是最新请求才激活标签；后台 diff 重建通过 `load_diff_inner(..., None, ...)` 原地刷新，不抢当前标签、不复活已关闭标签。工作区切换递增票据，旧工作区的迟到结果不会落进新工作区 | —（UI 路径，行为评审） |
| EDT-13 | 本地粘贴/移动、覆盖式移动、远程粘贴/移动、远程覆盖移动成功后都调用 `rename_open_editor`，普通标签、diff 标签的 `save_path` 与目录下所有后代路径一起更新；删除仍走 `forget_editors_under` | —（UI 路径） |
| EDT-14 | 覆盖式本地移动把被回收的目标记为 `FileUndo::Trashed`，并按 Batch 逆序先移回源、再从回收站恢复；只在 `DeleteOutcome::Recycled` 时记录。目标移入回收站后 rename 失败会立即恢复目标，不再留下半完成状态 | —（UI 路径） |
| GIT-02 | 复核确认 §9.15 的 `quote_patch_path` 已对 patch 头做 Git C 风格引用（引号、反斜杠、控制字符、八进制），无需再改 | 既有 `patch_headers_quote_paths_git_would_misparse` |
| CFG-02 | 新增 `WorkspaceSet::load_remote`：远程状态里 root 必须是绝对 POSIX 路径且不含 `..`，否则丢弃该 workspace；重复/空 id 已在 `load` 中丢弃 | `a_remote_state_file_cannot_smuggle_a_relative_root` |
| REM-18 | 远程状态目录先按小写主机名生成身份；字符被替换时追加 FNV-1a 哈希，`a/b` 与 `a_b`、`::1` 与 `__1` 不再共用状态，混合大小写主机落到同一目录 | `remote_state_is_scoped_to_the_account_and_port` |
| REM-39 | 远程覆盖写先记录目标文件权限，写临时文件后 `SETSTAT` 再 rename；服务器拒绝 `SETSTAT` 时保存仍成功，但会 `log::warn` 权限可能被放宽 | 既有 `sftp_e2e` 覆盖写用例 |
| REM-44 | `recents.json` / `ssh-sessions.json` 的 version 高于当前构建时不再静默降级覆盖：保留为 `.broken-<ts>` 备份并返回空表 | `a_newer_store_version_is_backed_up_instead_of_downgraded` |
| REM-46 | `SavedSessions::upsert` 返回 `Result`，空 host/user 或 port 0 直接拒绝；调用方提供的密码/passphrase 覆盖旧值，`None` 才表示保留；`set_ip` 支持用 `None` 清除 | `upsert_refuses_a_profile_without_host_user_or_port` / `a_newly_supplied_secret_replaces_the_stored_one` |
| UI-15 | 嵌入的 starship 不再只比长度：长度相同也逐字节比较，内容不同才重装；`current.toml`、预设和禁用标记改用 `cob_persist::write_atomic` | `a_same_length_but_a_different_binary_is_not_trusted` |
| UI-16 | 非 Windows 不再解包 PE 版 starship，改为在 `PATH` 中寻找系统 `starship`；找不到时返回 `None`，提示符回退 | —（平台路径） |
| MAYBE-03 | `validate_name` / `normalize_rel` 区分平台：`:`、尾随点/空格、Win32 保留名、反斜杠分隔和驱动器前缀只在 Windows 拒绝；POSIX 上这些合法名称重新可见、可创建 | `validates_portable_names` / `rejects_traversal_and_absolute_paths` |

### 验证

- `cargo test --workspace`：全绿（exit 0；cobdeck 149 通过、1 ignored，其余 crate 全部通过）。
- `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets` 无新增 warning。
- 注意：远程状态目录对需要替换字符的主机名（如 IPv6 字面量）会换新目录名；旧目录保留但不再读取。当前尚未发布安装包，接受该一次性迁移。

## 9.17 第十三轮：B 类远程一致性 / 功能缺陷（2026-11-04）

第二轮按“只做 bug 与性能问题”的取舍处理远程与桌面行为缺陷。

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| TERM-06 | BEL 已是独立的 `SessionEvent::Bell`（不再随帧丢弃）；终端视图消费该事件显示 120 ms 的强调色边框作为可视响铃，用覆盖层绘制以避免网格位移 | —（UI 路径） |
| TERM-09 | `FrameCell` 新增已解析的 `underline_color`（SGR 58）；`Frame` 新增按单元格索引排序的 OSC 8 `hyperlinks` 表与 `hyperlink(row, col)` 查询，渲染时优先使用显式链接、退回行文本 URL 检测 | `sgr_58_underline_colour_reaches_the_frame` / `osc8_hyperlinks_cover_only_the_span` |
| TERM-13 | `Terminal` 记录 UI 实测的单元格像素尺寸；`SessionHandle::set_cell_size` 把 `TerminalView` 每帧测得的宽高送入 actor，CSI 14 t 回复真实像素而不是 0×0（alacritty_terminal 不解析 CSI 16 t，该查询仍无回复） | `size_queries_report_the_painted_cell_metrics` |
| AGT-11 | 显式路径在 Windows 上没有扩展名时也按 `PATHEXT` 依次尝试（`...\npm\claude` 能找到 `claude.cmd`） | `an_absolute_path_without_extension_finds_the_pathext_binary` |
| AGT-18 | `env` 包装先跳过 `-i`、`-u NAME`、`--chdir`、`--` 等自身参数，再识别命令（`env -i claude` 可归因） | `env_options_do_not_hide_the_agent` |
| EDT-10 | 拖入终端的路径必须与面板同侧：本地路径进本地 shell、远程路径进 SSH shell，跨侧拖放给出提示而不是插入不存在的路径 | —（UI 路径） |
| EDT-18 | diff 两个半栏共享 `DiffView::h_scroll`；Shift+滚轮或横向触摸板位移平移长行，点击列号按偏移换算 | —（UI 路径） |
| EDT-24 | 远程 reveal 通过统一的 `FilesService` 逐级加载缺失的祖先目录（异步等待 SFTP 结果），不再只对已加载的树生效 | —（UI 路径） |
| EDT-25 | 打开文件统一走 `FilesService`；没有可用后端时给出错误提示，读取失败显示在应用横幅而不是静默 | —（UI 路径） |
| REM-04 | 远程 `git status` / `branch` / `log` 要求 `exit_status == 0`；非 Git 目录失败时清空旧快照并保留 stderr，不再显示空仓库 | —（行为评审） |
| REM-10 | 远程 stage / unstage / discard / discard-staged 成功后按受影响路径调用 `reload_open_diff`，与本地分支一致 | —（行为评审） |
| REM-13 | 远程 Agent 扫描按注册表指纹（id、bin、enabled）判定缓存；启用或修改 Agent 后自动重新探测，标签切换不再重复探测 | —（行为评审） |
| REM-14 | 每个远程标签的 `SshSession.warning` 都写入应用错误横幅，不再只有首个 pane 可见 | —（行为评审） |
| REM-15 | 文件夹校验结果与列表一样受选择器 generation 保护（列表侧已有），旧结果不会覆盖新选择 | —（行为评审） |
| REM-17 | `split_remote_query("//")` 把连续斜杠规范化为根 `/`，根目录重新可选 | `remote_queries_split_into_parent_and_prefix` |
| REM-27 | `cob-ssh::connect_session` 的连接、认证、PTY、shell 请求各有独立超时（20 s / 20 s / 10 s / 10 s），服务器不应答时错误返回而不挂起 | —（传输路径） |
| REM-49 | `cob-secret::SecretString` 在 drop 时用易失写清零明文；`SshAuth::Password` / `Key.passphrase` 改用它，远程窗口存活期间持有的配置不再长期保留可读密码。DPAPI 解出的缓冲区在 `LocalFree` 前清零 | `secret_string_derefs_to_the_plaintext_but_redacts_in_debug` |
| UI-03 | 上下文菜单宽度/高度估算收敛到 `context_menu_size()`，锚点钳制与面板宽度使用同一来源 | —（UI 路径） |
| UI-05 | 重命名对话框支持 Enter 提交（IME 组合中不提交）与 Escape 取消 | —（UI 路径） |
| UI-06 | 快捷键录制把空格写成 `SPACE`（`Ctrl+Space` 不再被前缀判定吞掉）；未知动作的绑定不再吞按键；设置页把两个动作绑定同一单键和弦标黄并加 `(!)` | —（UI 路径） |
| UI-20 | `display_path` 把 `\?\UNC\server\share` 还原为 `\server\share`，而不是留下相对形式的 `UNC\server\share` | `extended_length_paths_display_without_the_prefix` |
| UI-21 | 最近工作区/主机的每一行新增 × 删除按钮（`RecentStore::forget` + 写回），打不开的死条目可以移除 | `a_recent_entry_can_be_forgotten` |

### 验证

- `cargo test --workspace`：全绿（cobdeck 150 通过、1 ignored；cob-agent 78；cob-term-core 26；其余 crate 全部通过）。
- `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets` 无新增 warning。
- 未做 GUI 冒烟：可视响铃、diff 横向滚动、远程 reveal 与快捷键冲突标记都是绘制/交互路径，只有单元测试覆盖底层模型。

## 9.18 第十四轮：C 类性能（先测量，2026-11-04）

按约定先测量再动手。用 `cob-explorer` 的真实模型做 100,200 行（200 目录 × 500 文件，全部展开）的 release 计时：

| 操作 | 修复前 | 说明 |
| --- | --- | --- |
| `ExplorerState::visible_rows()` | 9.4–10.2 ms | 每次调用都克隆全部路径 |
| `ExplorerState::select_all_visible()` | 17.6 ms | `visible_rows` + 再克隆进选择集 |
| `selected_paths()` | 2.1 ms | 克隆全部选中路径 |

FILES 面板此前在 `file_list_view` 里每帧调用 `build_file_rows`，即每帧至少一次 `visible_rows`（10 ms）+ 逐行构造 `FileListRow`（额外的 Rc / 字符串 / badge 查找）。窗口里任何 `cx.notify()`（编辑器每次按键、每次 Git 刷新、图片动画）都会付这笔成本，单独就超过 16.7 ms 帧预算。

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| （FILES 行模型） | `ExplorerState` 新增 `revision`，所有公开变更方法（节点、展开、排序、过滤、嵌套、badge、选择、装饰）都会递增；`CobDeckApp` 新增 `file_rows_cache`，键覆盖 `remote`、`tree.root`、explorer 修订、`git_status_revision`、语言、主题和内联编辑位置。`file_list_view` 复用 `Rc<Vec<FileListRow>>`，只在输入真正变化时重建；`git_status` 的所有赋值改走 `set_git_status`，保证 badge 不会落后于仓库刷新 | `every_model_mutation_bumps_the_revision` |
| REM-16 | 远程工作区选择器的目录列举延迟 160 ms；快速输入只在停顿时发一次 SFTP 请求，旧 generation 的定时任务直接退出 | —（行为评审） |
| REM-36 | 远程 `read_dir` 仍是库内一次性读取（russh-sftp 2.4 的 `SftpSession::read_dir` 先读完整个目录才返回迭代器），无法在库层提前截断；改为记录被截断的目录并在 FILES 面板显示“只显示前 2,000 项”，不再静默丢弃尾部 | —（UI 路径） |
| EDT-22 | 编辑器粘贴上限 8 MB：撤销会保留整段缓冲区的快照，过大粘贴可能占用数 GB；超限时拒绝并在横幅说明，而不是冻结窗口 | —（UI 路径） |

### 仍未处理（记录）

- `render_diff_row` / `render_editor` 的 GPUI 元素树每帧重建（结构性成本，需要子实体或增量 diff，单独设计）。
- `UI-12`：图片守卫限制的是单帧画布与文件大小，不限制动画帧数。GIF/APNG/动画 WebP 的解码总量是 `帧数 × 画布`，仍可能超过守卫；要修需要自行解析帧头，暂不在本轮。

（GIT-06 已在 §9.19 处理：本地路径按命令行预算分批。）

### 验证

- `cargo test --workspace` 全绿；`cargo fmt --all -- --check` 通过；clippy 无新增 warning。
- 上述计时来自临时 release 基准（已删除），只用于确定优化对象；仓库里保留的验收基线仍是 `scripts/smoke.ps1` 的帧预算输出。

## 9.19 第十四轮续：本地 Git 路径分批（2026-11-04）

| ID | 落地修复 | 回归测试 |
| --- | --- | --- |
| GIT-06 | `cob-git` 按 24,000 字节的命令行预算把路径切成批次：`stage`、`unstage`（`reset` 与首次提交前的 `rm --cached`）、`discard`（`restore` / `clean`）与 `discard_staged` 都逐批执行。2000 个变更文件一次性 stage 在 Windows 上会超过 `CreateProcess` 的 32,767 单元限制并直接失败；分批后每次调用都落在限制内。顺序保持不变，失败时前面已完成的批次仍会出现在状态里（可恢复），而不是整次操作不可用 | `arg_batches_keeps_each_batch_within_one_command_line` / `a_long_path_list_stages_and_unstages_in_batches` |

### 本轮不做的剩余项（附理由）

- **元素树复用（`render_diff_row` / `render_editor`）**：现有 `scripts/smoke.ps1` 的 release 基线是 0.12–0.31 ms（100k 文件树、2001 个变更、20k 搜索命中、10k 行 diff），远低于 16.7 ms 预算；两个视图都通过 `uniform_list` 只构造可见行。没有测量证据支持在 GPUI 里引入子实体/增量 diff 的重构，按“只做有证据的性能问题”留待有实际卡顿报告时再做。
- **`UI-12` 动画帧数上限**：GPUI 的 `ImgResourceLoader` 一次性解码全部帧，守卫只能看到画布和文件大小。要给“帧数 × 画布”设上限，必须在打开前自行解析 GIF/APNG/动画 WebP 的块结构（GIF 还需顺序遍历子块），或改为自带解码器；这属于图片查看器的重新设计，不在性能轮次内。
- **远程批量路径**：远程分支仍把路径放在一条 `sh -c` 命令里。Linux 的 `ARG_MAX` 约为 2 MiB，当前 2000 个路径（约 80 KiB）远低于上限；只有几十万个变更文件才可能触发，届时可按本地同样的 24 KB 分批拼进 `&&` 链。

### 验证

- `cargo test --workspace` 全绿（cob-git 45 通过，含新增两个用例）；`cargo fmt --all -- --check` 通过；clippy 无新增 warning。

## 9.20 第十五轮：D 类测试补齐（2026-11-05）

按 §5 的测试缺口逐条补测；除一处真实缺陷外不改变用户可见行为。补测过程中发现并修复了「CRLF 文件末行无换行时 hunk 补丁无法应用」的问题（见 TEST-16）。

| ID | 落地内容 | 回归测试 |
| --- | --- | --- |
| TEST-02 | `FrameSink` 的「最新帧 + 一次性唤醒」契约直接断言：`publish` 必定唤醒一次，连续两帧只留一次唤醒且 `take` 取到最新帧，`take` 取走后槽位为空；另有一条端到端用例只在该唤醒到达时才取帧，证明输出帧与唤醒严格成对 | `a_published_frame_wakes_the_ui_and_latest_wins` / `stream_output_wakes_the_ui_with_the_matching_frame` |
| TEST-03 | 非默认 `Palette` 写入 `Terminal` 后，默认前景/背景、ANSI 31、粗体 ANSI 31 与未触碰单元格的底色都来自新调色板；`set_palette` 递增 generation，保证视图重绘 | `a_custom_palette_reaches_every_frame_cell` |
| TEST-04 | OSC 0/2 不进入网格、不产生应答（标题的单一权威仍是 `cob-agent::StatusTracker`）；OSC 52 的 `c` / `p` 存储解码后进入 `TerminalOutput::clipboard`，未知目标被丢弃，两者都不会画到网格上 | `osc_titles_leave_the_grid_and_the_title_to_the_session_tracker` / `osc52_stores_reach_the_clipboard_and_never_the_grid` |
| TEST-09 | in-process SSH 服务器对 `PS_COMMAND` 返回合成 `ps`（sshd → 交互 shell → claude），走真实的 exec 通道与 `identify_agent_from_ps` 归因到 claude / pid 300 / Direct；原 `control_exec` 用例仍验证没有进程树时保持 `Unavailable` | `probe_agent_attributes_a_process_from_the_remote_ps` |
| TEST-10 | SFTP e2e：`list` 拒绝文件路径，`./src//` 规范化为 `src`；选择器只列目录并按名称排序、拒绝相对路径，`canonical_remote_dir` 返回服务端规范路径 | `sftp_list_read_write_rename_delete`（新增断言） |
| TEST-11 | 复制到自身子树返回 `BadPath` 且不创建任何条目；目录内的链接被跳过而不是跟随；链接作为复制源被拒绝。测试服务器把 `*.link` 名字报告为链接，因此在**不能创建符号链接**的 Windows 账户上也能覆盖这两条规则（真实 `symlink_file` 分支保留） | 同上 |
| TEST-14 | 覆盖 merge、cherry-pick 与 rebase 的两种后端（`rebase-merge` / `rebase-apply`）；另用真实 git 制造一次冲突合并，验证 `MERGE_HEAD` 与 `status().operation` 一致 | `an_in_progress_merge_and_cherry_pick_are_detected` / `an_in_progress_rebase_is_detected_in_both_backends` / `a_conflicted_merge_reports_the_merge_operation` |
| TEST-15 | `%(upstream:track)` 的 ahead/behind/gone/单侧/畸形计数解析 | `branches_carry_ahead_and_behind_from_the_track_string` |
| TEST-16 | CRLF + 无末尾换行的 hunk 补丁：上下文行保留 `\r\n`，末行不带 `\r` 并附 `\ No newline` 标记；`git apply --cached --reverse` 与正向应用都成功。**本轮修复**：`push_patch_line` 之前无条件给 CRLF 补丁行加 `\r`，任何「CRLF 且末行无换行」的文件 hunk 都会被 `git apply` 拒绝 | `a_hunk_patch_handles_crlf_and_a_missing_final_newline` |
| TEST-17 | `merge_roots` 保留仍存在的根目录的展开状态、已加载子节点、装饰与选择，移除关闭的工作区并加入新的 | `merging_roots_keeps_state_of_surviving_workspaces` |
| TEST-18 | Mixed / FilesFirst / Type / Modified 四种排序，根与嵌套子节点同时校验；无 mtime 的文件排最后 | `every_sort_order_orders_siblings_and_nested_children` |
| TEST-19 | 删除进系统回收站 → 恢复往返，并验证恢复后再次恢复报告 `NotFound`；主机没有可写回收站时跳过 | `a_recycled_file_can_be_restored` |
| TEST-20 | `editor_close_targets` 接受 dirty 判定：`Saved` 只关闭干净标签，其余作用域不受影响 | `closing_saved_tabs_leaves_dirty_buffers_open` / `editor_close_scopes_list_the_remaining_tabs` |
| TEST-22 | layouts 与 workspace-state 写读往返（分屏、SSH pane、光标、preview），损坏文件回落默认 | `layouts_and_open_editors_roundtrip_through_the_state_files` |
| TEST-23 | `write_backup_file` 的筛选与 `load_hot_exit_backups` 的合并决策抽成 `backup_entries` / `restore_backup_entry` / `orphan_from_backup`，测试覆盖：脏缓冲区写读往返（二进制、只读、干净缓冲区被排除）、重启后原位替换同一标签、磁盘已变更时保留备份文本、文件已删除时成为保留文本的孤儿、无差异条目不恢复、非字符边界的游标被下取整 | `a_dirty_buffer_roundtrips_through_the_hot_exit_file` 等 6 条 |
| TEST-24 | `keyboard_owner` 的优先级表抽成 `ModalSurfaces::owner()`：每个模态面一个标志位，`keyboard_owner` 只负责打包实时状态。顺序已与 `capture_key` 的早退顺序对齐（启动恢复与退出确认最前、命令面板其次、设置内的主题/提示词菜单先于设置本身） | `every_surface_owns_the_keyboard_on_its_own` / `two_open_surfaces_resolve_in_the_key_handler_order` / `a_layout_with_nothing_open_owns_no_modal_keys` |
| TEST-25 | WebP VP8 / VP8L / VP8X 头部尺寸与像素炸弹；超过字节上限的本地文件在读取内容前被拒（稀疏文件，不分配 32 MB 内存） | `reads_dimensions_from_each_webp_header` / `a_webp_bomb_is_refused_in_every_webp_layout` / `a_file_over_the_byte_limit_is_refused_without_reading_it` |

`TEST-01 / 05 / 06 / 07 / 08 / 12 / 13 / 21` 此前已有覆盖（重排/洪水回归、滚动视口、远程 status 参数、带 etag 写入、known_hosts 只读回退、porcelain v2 重命名、未提交仓库 unstage、diff 行与 hunk 索引），本轮复核后确认无需追加。

### 说明

- 未引入 GPUI 的 test-support：`CobDeckApp` 的构造需要真实窗口，现有测试套件也不依赖显示环境。TEST-24 因此断言的是键处理器的「决策输入」（哪个界面拥有 Escape/Enter），而不是模拟按键事件；`capture_key` 的分支与 `ModalSurfaces` 的顺序仍需人工保持一致，两处都写明了这一点。
- TEST-23 的读取闭包注入让测试不需要构造 `CobDeckApp` 或写入真实 SFTP；`write_backup_file` 仍用真实的临时文件与原子写路径。
- TEST-19 会真实使用系统回收站（通过 `can_recycle` 探测），并在测试内立即恢复，不留残留。
- TEST-11 的 `*.link` 夹具只存在于测试服务器中：它让「链接跳过 / 链接源拒绝」在无符号链接权限的账户上也能运行，真实链接分支在具备权限时同样执行。
- TEST-22 给 `StoredPane` / `StoredSsh` / `StoredSpace` / `LayoutStore` 补了 `Debug`，仅为断言相等。

### 验证

- `cargo test --workspace`：542 passed / 0 failed / 3 ignored（本轮新增 12 条，另在 SFTP e2e 中追加断言）。
- `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets` 无新增 warning。

## 9.21 第十六轮：zoom 点击延迟（2026-11-06）

`zoom` 按钮（pane 标题栏，`apps/desktop/src/app/shell.rs`）上线后报告「点击到铺满 pane 明显卡」。用真实窗口（`scripts/ui.ps1` + 隔离 `COBDECK_STATE_DIR`，debug build，Intel UHD）加临时计时日志复现：两处阻塞都在点击路径上，与 zoom 的渲染无关。

| 阶段（2 窗格，zoom 左侧窗格） | 修复前 | 修复后 |
| --- | --- | --- |
| 按下 → zoom 状态生效 | 先付 header 激活的 `sync_git` **453 ms**，再 2.3 ms 持久化 | **2.3 ms**（含 `persist_layouts`） |
| 点击 → 铺满 pane 的渲染 | ≈460 ms（= 453 + 持久化 + 一帧） | **2.4 ms** |
| 点击 → 终端 grid resize 发出 | **215 ms**（A/B；等下一次无关重绘，空闲时可能一直不发） | **≤10.6 ms**（绘制后立即应用） |
| 点击 → 新 grid 的画面 | 382 ms | ≈23 ms |

根因：

1. **header 的 mouse-down 会在 zoom 之前跑激活。** `render_pane` 的 header 挂着 `on_mouse_down → activate_pane`，后者同步执行 `sync_git()`：`GitRepo::new` 的 `rev-parse --is-inside-work-tree`、`status` 的 `rev-parse --absolute-git-dir` + `git status`、`branches`、`branches_detailed`、`log`、`stash_list`，共 6–8 个 `git` 进程（本机实测 status 134 ms、for-each-ref 80 ms、log 84 ms、stash 76 ms）。header 里还有一句多余的 `set_active_pane`，而 `Layout::set_active_pane` 对合法 pane 恒返回 `true`，于是 `activate_pane` 的「是否真的切换」判断永远成立——每次点 header（含 zoom / 分屏 / 关闭按钮）都重跑一遍。
2. **`Window::refresh()` 在 paint 里是空操作。** `TerminalView` 的尺寸探针量到新 bounds 后调 `window.refresh()`，但 GPUI 0.2.2 的 `Window::refresh` 开头是 `if self.invalidator.not_drawing()`，paint 阶段（`DrawPhase::Paint`）直接返回。于是 zoom 后 pane 区域立刻变大，但 grid 的 resize 要等下一次无关重绘才发出。

落地修复：

| 位置 | 修复 |
| --- | --- |
| `app/shell.rs` zoom 按钮 | 按下时 `stop_propagation`（仅 `can_zoom`），不进入 header 的激活路径；焦点仍由 `toggle_pane_zoom` 的 `focus_pending` 负责 |
| `app/panes.rs::activate_pane` / `activate_tab` | 已是当前 pane / tab 时只聚焦，跳过 `sync_git` / `sync_tree` / `persist_layouts` |
| `app/shell.rs` header | 删除多余的 `set_active_pane`（它让 `activate_pane` 的变更判断失效） |
| `ui/terminal_view.rs` 尺寸探针 | 新增 `painted_bounds` 去重；几何变化时 `window.defer` 在本次绘制后立即 `apply_bounds`（发 `Command::Resize`），用 `WeakEntity` 防止 pane 已关闭时 panic；不再依赖 paint 中无效的 `refresh` |

### 验证

- 真实窗口：zoom 后铺满、tab 标题后出现粗体 **Z**、状态栏 `108×31`；再点一次还原 `54×31`；单窗格按钮仍置灰无效。
- `cargo test -p cobdeck --bins`：175 passed / 2 ignored；`cargo test -p cob-layout`：10 passed；改动文件 clippy 无新增 warning；`cargo fmt --all` 已跑。

### 2026-11-06 落地（本轮完成 PERF-01 ~ 03）

| ID | 落地修复 | 证据 |
| --- | --- | --- |
| PERF-01 | `app/scm.rs::sync_git_async`：激活只做上下文选择（远程连接 / 本地 repo 复用），`GitRepo::new`、status、branches、branch details、log、stashes 全部进后台线程；`git_async_generation` 丢弃过期结果。分支/日志/储藏只在本窗口 GIT 面板可见时取（`git_panel_visible`）；打开 GIT 面板与 `Ctrl+Shift+E` 显示面板改走 `refresh_git_visible_async`，不再阻塞点击。同步 `sync_git` 仍用于工作区切换与显式操作，`refresh_git` 仍用于提交/暂存等需要立即反馈的动作 | 2 tab、隔离状态目录、debug build：点击 tab 2 → `tab switch: 1.14 ms`（旧路径为 453 ms 同步 git + 2.3 ms 持久化）。回归测试 `branch_log_and_stash_are_only_fetched_for_the_visible_git_panel` |
| PERF-02 | `persist_layouts(cx)` 只更新内存快照并调度 250 ms 去抖写；`flush_layouts` 立即读最新文件、按「本窗口自上次写入以来的差异」合并后原子写；`Drop` 与删除工作区时同步 flush。连续布局变更只产生一次 fsync | 回归测试 `a_debounced_layout_write_merges_other_windows_and_its_own_removals`（另一窗口的条目保留、本窗口删除的条目移除） |
| PERF-03 | 新增 `ui/terminal.rs::paint_stats`（与 `FrameBudget` 同一开关：debug 总是启用，release 需 `COBDECK_FRAME_BUDGET=1`），每 300 帧输出 `terminal paint: avg … ms, max … ms` | 145×42 网格、持续输出、2710×1525 物理 / 144 DPI、debug build：600 帧平均 0.52 ms、最差 3.20 ms，远低于 16.7 ms 帧预算，因此**不实现** `ShapedLine` 缓存（README/PERF-03 的验收条件“先测量再动”已满足） |

说明：

- 修复只改点击路径与尺寸交接，不改 zoom 的持久化语义（`zoomed_pane` 仍写 `layouts.json`）。
- 剩下的 ≈180 ms 是 shell 收到新 PTY 尺寸后重画提示符（`docs/RESIZE.md` 的 150 ms quiet 设计），属于会话管线成本，不是按钮路径。

## 9.22 第十九轮：§9.7 剩余 P1 收口（2026-11-07）

按 §9.7「待办」逐条复核了当前代码（EDT-15、UI-11 已在更早轮次修好），本轮关闭剩余条目；少数条目按产品/成本决定标记为「接受」，理由见本节末尾。

验证：`cargo test --workspace` 全绿（cobdeck 185 通过、4 ignored；cob-session 43、cob-agent 94、cob-term-core 34、cob-git 55、cob-gitcmd 10、cob-config 19、cob-layout 13、cob-workspace 14、cob-fs 44、cob-search 28、cob-ssh 18 通过 / 1 ignored、cob-remote 8），`cargo fmt --all -- --check` 通过。

| 范围 | 落地修复 | 回归测试 |
| --- | --- | --- |
| TERM-01 | 命令队列有界：本地 UI→actor `crossbeam_channel::bounded(256)`，SSH actor→transport `tokio::mpsc::channel(256)`；写入保持阻塞发送，字节不丢弃、不重排；`SessionHandle::drop` 用 `try_send(Kill)` 避免析构阻塞 | `a_slow_actor_backpressures_the_command_queue` / `a_stalled_stream_transport_backpressures_the_actor` |
| TERM-02 | `id`/`label`/`kind`/`shell_pid` 私有并提供访问器；事件流改为不可克隆的 `SessionEvents`（`recv`/`try_recv`），单消费者由类型保证 | 现有 actor/会话测试 |
| TERM-10 | 删除 `Style` 的 `dim`/`inverse`/`hidden`（颜色已在 `cob-term-core` 解析），保留一份表示 | `dim_inverse_and_hidden_are_resolved_into_the_cell_colors` / `dim_inverse_and_hidden_paint_from_resolved_colors` |
| AGT-03 | 进程后代按 BFS 逆序、最深优先分类后再应用 128 上限，深层脚本宿主不再被浅层进程挤掉 | `the_deepest_descendant_is_classified_despite_the_cap` |
| AGT-04 | 不支持的平台只告警一次（`Once`），不再静默 | 现有平台分支 |
| AGT-12 | `detect` 的 id/别名→清单映射由 `builtin_catalog()` 派生；规则 #30（`progress_bar_working`）与 #41（Amp `osc_title_idle`）按规则 id 断言 | `manifest_rules_are_asserted_by_id` / `every_manifest_is_reachable_from_the_catalog` |
| AGT-14 | `ID_RE`/`ENV_KEY_RE` 由 `AGENT_LIMITS` 构造，限额可升可降 | `id_and_env_key_limits_come_from_the_limits_struct` |
| AGT-16 | cmd 引号把 `%`/`!` 移出引号段，阻止变量展开；POSIX 反斜杠规则不变 | `cmd_quoting_moves_expansion_sigils_outside_the_quotes` |
| AGT-17 | 内置目录补齐 `name_zh`/`description_zh`，新增 `localized_name`/`localized_description`；设置页按语言显示 | `builtin_catalog_carries_both_languages` / `validation_keeps_localized_fields` |
| GIT-04 | `GitError` 增加 `GitErrorKind`（NotInIndex/PermissionDenied/UnknownRevision/Io/Git），按退出码优先、文本兜底分类；权限错误不再被当作“不在索引”；push 只在确有 upstream 时才重试 `-u` | `an_unknown_revision_is_classified_from_the_failure` / `a_permission_denied_blob_read_is_not_reported_as_missing`（Unix） |
| GIT-08 | `FileDiff` 携带 `old_mode`/`new_mode`，hunk patch 输出真实模式；`git diff --raw -z` 解析模式，未跟踪文件用工作树权限兜底 | `a_new_executable_file_gets_its_real_mode` / `a_mode_change_is_carried_into_the_patch` |
| GIT-15 | 本地 status 改用 `git status --porcelain=v2 -z` 并按字节解析，非 UTF-8 路径用可逆转义保存，所有路径操作以原始字节构建 argv；工作区前缀用 `rev-parse --show-prefix` 剥离 | `status_keeps_utf8_paths_and_escapes_invalid_ones` / `a_non_utf8_path_is_staged_and_read_back_exactly`（Unix）等 |
| GIT-19 | `DIFF_LIMIT` 与 `SIDE_LIMIT` 合并为单一 `FILE_LIMIT = 2 MiB` | 现有 diff/大文件测试 |
| REM-02 | 远程 find/grep 去掉 `2>/dev/null`；排除目录由 `cob_search::IGNORE_DIRS` 与 `SearchOptions.exclude` 编译，设置排除项对远程生效 | `remote_commands_do_not_redirect_stderr` / `settings_excludes_promote_plain_directories_only` |
| REM-06 | “丢弃未跟踪文件到回收站”开启时，远程丢弃拒绝无条件 `git clean -f` 并提示改用 FILES 删除（该流程明确告知不可恢复） | 行为评审 |
| REM-07 | SSH 窗口的 stash 菜单标记为不可用并在操作时给出提示，不再静默无操作；ahead/behind 已远程可用 | 行为评审 |
| REM-20 | 远程新 tab 插入后也调用 `persist_layouts`（含非活动 `spaces`），慢连接期间关窗不再丢 tab | 现有布局落盘测试 |
| REM-21 | 首次 SFTP 建立失败按 500/1000/2000 ms 退避重试最多 3 次，切换 pane 重置 | 行为评审 |
| REM-22 | 三种 SSH 流程共用 `SSH_TERMINAL_COLS/ROWS` 与 `SSH_CONNECT_TIMEOUT`；连接流程本身仍保留各自的取消语义 | — |
| REM-29 | 新增 `~/.ssh/config` 解析（Host/HostName/User/Port/IdentityFile、通配/否定/全局项），三条连接路径在连接前 `resolve_alias`；一次性验证码 UI 仍缺（见“接受”） | `ssh_config.rs` 8 条单测 |
| REM-30 / 32 | label 在非 22 端口追加端口；known_hosts 主文件损坏时记录错误并继续回退，密钥变更仍立即失败 | `malformed_primary_known_hosts_falls_back_to_the_next_candidate` / `a_changed_host_key_is_fatal_even_with_a_fallback` |
| REM-37 / 40 / 42 | `has_children` 真实探测；`set_excludes` 接入远程 FILES 并在设置保存时刷新全部 pane；readdir attrs 缺失/零值时回退 `symlink_metadata` | sftp e2e 的空目录、exclude、`*.noattrs` 断言 |
| REM-45 / 47 / 48 / 50 | 损坏连接库返回 `LoadWarning` 并在应用启动时显示（含备份路径）；`same_path` 词法规范化；legacy 熵移入 `cob-brand`；DPAPI 主错误不再被 legacy 错误覆盖 | `a_primary_and_legacy_failure_reports_the_primary_error` 等 |
| CFG-03 | `Workspace.root` 私有，新增 `local_root`/`remote_root`/`active_local_root`/`active_remote_root`；远程根不再经过本地 `PathBuf` 访问器，状态文件保留 `remote` 标记并向后兼容 | `a_remote_root_is_never_exposed_as_a_local_path` |
| CFG-05 | `Layout::normalize` 修复空/重复的 tab、split、pane id：重复 pane 只保留第一次出现（其保存配置仍匹配），其余移除 | `duplicate_pane_ids_are_dropped_so_one_runtime_cannot_alias_two_leaves` 等 3 条 |
| CFG-06 / 07 | 主题序列化走 `Theme::key()`（跟随 `cob-brand`），legacy `hive`/`hive-deck` 都可读；`AppSettings` 反序列化即 `normalize`，`save(&mut self)` 原地规范化后再写 | `every_theme_key_matches_its_serde_name` / `legacy_theme_key_still_loads` / 现有配置测试 |
| CFG-12 | 状态目录、`COBDECK_STATE_DIR`、可写探测、legacy 迁移全部移入 `storage.rs`；`state_path()` 与 `runtime_file()` 共用一套策略，日志仍按文档留在 local data 目录 | 迁移/覆盖测试移到 `storage.rs` 后保持通过 |
| EDT-16 | Find 打开时用单行选区预填并全选；Replace All 在结果栏显示替换计数，查询或文档变化后清除 | 行为评审 |
| EDT-19 | 编辑器头部新增 **Save All** 与 **Revert**；dirty 显示“unsaved/未保存”，只有 `saving` 才显示“saving…” | 行为评审 |
| EDT-20 | 有序列表保留源起始编号；表格按最宽行渲染；链接用 `InteractiveText` 点击后交给系统浏览器；ATX 标题剥离尾部 `#` | `ordered_lists_keep_their_source_start_and_closing_hashes_are_removed` / `table_columns_cover_the_widest_row` 等 |
| EDT-23 | 移动冲突框支持点击遮罩取消、面板阻止穿透、Enter 执行非破坏性的“保留两者” | `keyboard_navigation_...`（UI-04 同文件） |
| EDT-26 | 抽出 `reloaded_open_file` 与 `replace_open_file_from_content`，外部修改、冲突重载与搜索替换后的重载共用一个版本号/光标策略 | 现有编辑器/搜索测试 |
| EDT-27 | `app/editor.rs` 拆为 `app/editor/{mod,diff,find,image,...}.rs`，方法原样迁移，测试仍在 `mod.rs` | `cargo test -p cobdeck` 计数不变 |
| UI-02 | `palette_modal` 移入 `app/palette.rs`，palette 的模型与视图同属一个模块 | 现有 palette 测试 |
| UI-04 | 右键菜单渲染时按可视顺序收集 `ContextMenuAction`，支持 Up/Down 跳过禁用项、Enter 执行；`next_enabled_index` 为纯函数并带单测 | `keyboard_navigation_skips_disabled_rows_and_stops_at_the_edges` |
| UI-05 | 自定义 Agent 表单 Enter 提交（IME 组合中不提交）；hunk 弹窗支持 Up/Down 选择与 Enter 应用，选中行高亮 | 行为评审 |
| UI-12 / 14 | 图片探测移入 `cob-fs::image`，本地文件经 `LocalFs` 包含校验后探测；GIF/APNG/动画 WebP 解析帧数，限制 500 帧且总解码像素 ≤ 3200 万 | cob-fs `image.rs` 22 条测试 |
| UI-22 | 已保存的私钥资料显示“私钥 + 已保存口令 / 私钥（需要口令）”，SSH Agent 单独标注 | 行为评审 |
| UI-25 | 本地/远程窗口共用 `CobDeckApp::window_options`（尺寸、titlebar、最小尺寸） | 现有窗口测试 |
| UI-26 / 27 | `sign.ps1` 的 slug/名称集中为变量；`FRAME_BUDGET_ENV` 与 `FILE_SEARCH_MARKER` 移入 `cob-brand`，app、终端 paint 统计与搜索计划统一引用 | `cob-brand` 常量测试 |
| MAYBE-04 / 05 | watcher 只把 `FsError::NotFound` 当删除，权限/I/O 错误保留缓冲区并显示错误；远程 readdir attrs 缺失回退 `metadata` | 行为评审 / sftp e2e |

### 接受 / 延期

- **EDT-12（远程删除撤销）**：SFTP 没有回收站，远程删除保持永久，删除对话框与 GIT 面板文案已明确说明；GIT 远程未跟踪丢弃在“丢弃到回收站”开启时拒绝 `clean -f`。本地回收站与 `Ctrl+Z` 不受影响。见 `LIMITATIONS.md`。
- **EDT-17（Markdown 元素树每帧重建）**：缓冲区克隆与解析缓存已修；剩余的是 GPUI 元素树构造，`scripts/smoke.ps1` 的构造耗时远低于帧预算，按 §9.19 的“先测量再动”原则接受。**2026-11-11 更新**：无 GPU 审计的 P0-01 已把预览改为按块虚拟化（`gpui::list`），本条不再适用于 Markdown 预览。
- **REM-29 的一次性验证码 UI**：`~/.ssh/config` 与 SSH Agent/keyboard-interactive 已可用，但 keyboard-interactive 仍用保存的密码自动应答；要支持 OTP 需要 `cob-ssh` 增加提示回调并在 SSH 表单里加输入框，作为独立功能排期。
- **REM-36**：`russh-sftp` 2.4 的 `read_dir` 在库内一次性读完目录，无法提前截断；保留 FILES 面板的“只显示前 2000 项”提示，不 fork 依赖。
- **GIT-15 远程**：SFTP 文件名在 `russh-sftp` 中是 UTF-8 字符串，远程 non-UTF-8 路径无法表示；本地实现已完整。
- **REM-22**：三种连接流程的取消/进度语义不同，本轮只统一了尺寸与超时；进一步合并需要在 SSH 表单、启动恢复与新 tab 之间统一生命周期，收益不足。
- **`render_diff_row` / `render_editor` 元素树复用**：与 EDT-17 相同，按 §9.19 的测量结论接受。

### 文档

- `docs/LIMITATIONS.md` 已更新：`~/.ssh/config` 支持范围、远程删除/储藏限制、远程搜索排除项与 Markdown 链接/动画上限。
