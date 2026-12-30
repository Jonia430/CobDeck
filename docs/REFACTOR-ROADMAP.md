# CobDeck 全仓库重构路线图

2026-12-30 · develop · 基线 `32b2991` · 供独立重构会话执行

## 结论与范围

建议首先从命令面板路径解析切出一个可独立验证的小模块，再按功能逐步收缩桌面壳。服务端最值得先验证的是文件事件的交付时机和漏报恢复。终端单写者、SSH 连接池和协议兼容性放在最后，除非有可复现缺陷。每次提交只处理一个边界，行为修复与文件搬迁分开。

对 30 个 Cargo 包的依赖、209 个受 Git 跟踪的 Rust 文件做了结构统计，共 186,387 行，含测试、注释、空行和构建脚本。重点抽查了下列调用链以及 Windows 构建、测试和 CI 入口。属于静态架构审查，未逐行证明正确性，未审计第三方库、打包二进制或工具配置。已实际运行 `scripts/check-layers.ps1`，结果通过。本轮没有跑全量测试或性能基准。此前桌面测试结果不能替代新基线。

阅读顺序为 [架构](ARCHITECTURE.md)、[服务协议](SERVER-API.md)、[本地服务迁移](LOCAL-SERVER-MIGRATION.md)、[终端尺寸](RESIZE.md)、[SSH 复用](SSH-CONNECTION-REUSE.md)。旧的 [1.0 计划](1.0-REFACTOR.md) 记录了历史迁移，执行时以当前代码为准。下文行号均指基线，可用符号名重新定位。

## 重要发现与验证方法

### 1 · 文件变更可能延迟或漏掉，优先验证

`crates/cob-server-core/src/workspace.rs` 的 `run_watch_loop`（2516）在每条消息后重新等 350 ms 安静期，超时才发批次。持续到来的消息会推迟通知，路径集合的上限只限制收集数量。2464 附近使用无界通道，慢消费者下积压量需实测。索引在回调里已经单独失效，不能据此推断索引也一直不刷新。

另一个可独立验证的问题是回调处理了 `need_rescan()` 和错误，但 `collect_watch_event`（2556）只记录错误日志，未将无路径重扫标志转成 overflow。2541 处会跳过空批次。文件树与 Git 消费者可能收不到重新同步信号。

- 先构造合成事件，分别覆盖无路径 rescan、错误、纯访问、内容修改、结构变化、超过路径上限及 Stop。断言重扫能传到订阅者，纯访问无刷新，普通内容变化仍跳过树重建。
- 将批次判断提取成可传入时间的纯函数。模拟每 100 ms 输入一次、持续 5 秒，要求输入结束前已有刷新且最后一批不丢。建议先试 1 秒最大等待，实测后再定，保留原安静期。分别记录消息量、首次刷新延迟和队列峰值。
- 复用现有 overflow 恢复语义。调整通道容量前验证关闭与慢消费者，避免在 notify 回调里阻塞。此项单独修复，可独立回退。

### 2 · 桌面状态和副作用集中

`apps/desktop/src/app.rs` 有 27,177 行，18 个内联测试模块约 5,906 行。6732 开始的一个 `impl DeckApp` 同时处理主机连接、标签关闭、事件接收、搜索和设置。只移走测试仍有约 2.1 万行。现有 `app/repository`、`session_tree`、`workspace_picker`、`theme_picker` 可作为子模块先例。

`prefs.rs` 的 `update`（1084）对所有偏好变更都执行归一化、保存、语言设置和主题应用。保存路径经过 `cob-persist::write_atomic` 的 `sync_all`。同步调用已确认，用户可感知卡顿尚未测量。先统计修改无关设置时的保存和重绘次数，检测相同值、快捷键、字号、语言、主题和窗口尺寸。先分离归一化与变更判定，再按依赖应用外观。若要异步保存，另行验证最后一次修改、退出刷盘、写入失败和多窗口冲突。

### 3 · 服务端路由和事件状态需要分别维护

从 `cob-server-protocol/src/lib.rs` 的 METHOD_GIT_STATUS / DIFF，经桌面 `server_backend.rs` 499、客户端、`apps/server/src/lib.rs` 471 和 986 的读写分派，到 `cob-server-core/src/workspace.rs` 456、1353 和 `git.rs`。新增方法需要跨处检查分类、取消、缓存和返回方式。存在遗漏风险，尚未发现已错分的方法。

先用表驱动测试列出现有方法、读写类别、取消时机、是否流式、未知方法错误。保留协议层的常量与 DTO，调度策略归服务端。再按事件流、文件监听、Git 写队列、工作区状态拆分 Core。保持每仓库写入顺序、幂等、断线重放与 lagged 恢复。用大 diff 分帧、取消后重试、客户端断开、重复请求和双订阅者做回归。不得恢复旧的 diff 截断。

### 4 · 文件行数高估了部分模块的生产复杂度

| 文件 | 总行数 | 主测试模块起始行 | 建议 |
|---|---:|---:|---|
| apps/desktop/src/server_backend.rs | 4,823 | 1,662 | 先分离夹具，再按文件、Git 和订阅拆接口 |
| crates/cob-server-client/src/lib.rs | 3,883 | 1,276 | 保留 Client 门面，隔离握手、续传和命令连接测试 |
| apps/server/src/lib.rs | 4,694 | 1,845 | 分离连接测试、取消注册和分派 |
| crates/cob-server-core/src/workspace.rs | 6,402 | 2,620 | 先锁定监听和重放行为，再搬代码 |
| crates/cob-session/src/actor.rs | 4,045 | 2,157 | 先移测试，保留单写者事件循环 |

起始行仅作定位。保留原 `#[cfg(test)] mod tests;` 名称和私有访问，使用相邻子目录的 tests.rs。避免为了迁移测试扩大公开 API。对同名 lib.rs 模块核对 Rust 的实际查找路径。

### 5 · 依赖与自动检查

本仓库其他包的 Cargo.toml 未直接引用 cob-explorer、cob-scm、cob-remote、cob-theme。桌面自有主题实现，远程工作区走 Server。先检查工作区外用户、示例、发布目标、测试和文档，逐包决定保留、标记历史用途或移除。不能仅凭入度删包，也不应为了复用让桌面依赖 cob-remote。

`scripts/check-layers.ps1` 已检查内核不引入 GPUI 等七组约束。可补充 protocol/client 不反向引入 UI 或 server-core 的检查，先核对正常与开发依赖。现有 terminal-kernel 工作流按内核路径触发，server-assets 侧重资产验证，普通桌面或服务代码修改缺少等价的全链路测试保障。建议增加按路径触发的 Windows 桌面、服务 IPC 和分层检查，根清单、锁文件变化同时触发。沿用 scripts/test.ps1 的服务二进制预构建。发布验证继续由 build.ps1、verify-portable.ps1、verify-server-assets.ps1 负责，重构期间不改签名、安装器和版本策略。

## 实施顺序

| 批次 | 范围与边界 | 完成证据 |
|---|---|---|
| A1 | 只抽取 app.rs 的命令面板路径解析，见下节 | 路径测试、桌面测试、分层检查 |
| A2 | 设置视图和字段迁入 app/settings，复用 theme_picker。依次拆快捷键、命令注册、侧栏、标签页、浮层和关闭保护，每项独立提交 | 焦点恢复、Esc、快捷键、右键菜单和关闭风险测试 |
| A3 | 按 host、workspace、session 划分状态和操作，复用已有 server_actions 与 session_tree。区分本地 UI 标识与服务端 ID | 两主机同名目录、切换主机、后台响应晚到、重连和会话恢复 |
| B1 | 独立处理第 1 节，先写失败用例，再修复 | 事件序列与订阅者端状态断言 |
| B2 | 按第 4 节迁出服务夹具，逐步执行第 3 节。分离 cob-git 的补丁生成、选区操作和读取逻辑，保留 gitcmd 命令边界 | stdio 集成测试、二进制文件、重命名、部分暂存、大结果及取消 |
| C | 设置副作用、持久化与依赖检查分开实施。核对 config、prefs、connections、workspace、layout_store 的格式与迁移职责 | 旧配置往返、损坏数据保留、多窗口合并、密文不入日志 |
| D | 根据实测决定是否继续拆终端、SSH 和 Agent。优先拆输入映射、绘制、诊断与测试 | 输出和 resize 顺序、滚动位置、IME、断网重连、通道租约释放、Agent 退出与状态恢复 |

A 与 B 可独立回退。优先验证 B1，不必等桌面全部拆完。每次迁移后检查模块是否只依赖必要类型，逐步将通配导入换成显式导入。独立焦点和生命周期明确时才考虑 GPUI Entity。不要用新增 crate 或固定行数作为验收目标。

### 新会话第一项任务 A1

1. 读根 AGENTS.md，检查分支、HEAD、未提交改动。基线后如有变化按符号定位，保留其他人的修改。
2. 在 app.rs 搜索 `palette_path_text`、`palette_local_path`、`PalettePath`、`normalize_posix_absolute`、`posix_relative_to`、`palette_remote_path` 和 `command_palette_path_tests`。先记录原测试名称和结果。
3. 新建 `apps/desktop/src/app/palette_path.rs`，移动纯路径判定、所需类型及对应测试。只对父模块需要的入口使用 pub(super)。保留 PaletteLookup、异步探测和 UI 调度在原处，不要整段剪切 432–592 行。
4. 验证带引号路径、Windows 本地路径、POSIX 归一化、远程 home 和工作区内外路径。比较迁移前后测试清单，过滤运行显示 0 项时查明原因。命令面板仍使用单图标与 Ctrl+Shift+P。
5. 检查 diff 仅含模块接线、移动和必要可见性变化，单独提交。记录基线、结果、跳过项及下一批次。回滚使用该提交的反向变更，避免覆盖同期工作。

## 验证入口

在仓库根目录的 PowerShell 中执行，先根据改动选包，阶段结束跑全量。使用独立构建和状态目录，避免覆盖用户正在运行的程序。

```powershell
. ./scripts/env.ps1
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target/refactor-a1'
$env:COBDECK_STATE_DIR = Join-Path $env:CARGO_TARGET_DIR 'state'
cargo build --locked -p cobdeck-server --bin cobdeck-server
cargo test --locked -p cobdeck command_palette_path_tests
./scripts/test.ps1 -Package cobdeck
./scripts/test.ps1 -Package cob-server-core
./scripts/test.ps1 -Package cobdeck-server
./scripts/test.ps1
git diff --check
```

每条命令单独检查退出码。全量前确认工具链和依赖可用，真实 SSH、压力与 GUI 用例单列，未运行必须说明。GUI 仅用任务专属状态目录，记录本次启动的 PID、路径、工作目录和启动时间，按 AGENTS.md 验证后才可关闭。禁止按名称清理进程。每个 UI 表面只保留一个右键菜单定义，目标只改变操作对象、选择数量和可用性。

## 附录 · 全部工作区包

按根 Cargo.toml 成员顺序，用 git ls-files 选取各包内 .rs 文件，按物理行统计。测试标记按独占行开头的 #[test] 或带命名空间的 test 属性计数，含忽略项，仅用于定位测试分布。scripts/fxc-shim.rs 在包外。建议列表示后续审查或保留边界。

| 包 | 文件 | 行数 | 测试标记 | 最长文件 | 建议 |
|---|---:|---:|---:|---|---|
| cobdeck | 74 | 70,899 | 475 | src/app.rs (27,177) | 缩小 DeckApp 调度范围 |
| cobdeck-server | 15 | 12,469 | 97 | src/lib.rs (4,694) | 拆连接分派与取消 |
| cob-brand | 3 | 353 | 11 | src/lib.rs (162) | 保留品牌常量入口 |
| cob-term-gpui | 4 | 6,990 | 73 | src/lib.rs (4,591) | 输入与绘制分离，保留快照消费 |
| cob-agent | 10 | 9,575 | 151 | src/status.rs (2,383) | 区分进程识别和状态推断 |
| cob-config | 1 | 1,879 | 31 | src/lib.rs (1,879) | 保留版本迁移与默认值测试 |
| cob-fs | 4 | 4,560 | 60 | src/lib.rs (2,467) | 区分路径校验、文件写入与传输 |
| cob-fsops | 1 | 388 | 7 | src/lib.rs (388) | 保留文件操作原语 |
| cob-git | 2 | 5,418 | 79 | src/lib.rs (5,245) | 按补丁、查询和写入分组 |
| cob-gitcmd | 1 | 1,172 | 13 | src/lib.rs (1,172) | 集中命令执行和错误映射 |
| cob-history | 1 | 283 | 7 | src/lib.rs (283) | 保留历史容量边界 |
| cob-scm | 1 | 870 | 11 | src/lib.rs (870) | 确认外部消费者 |
| cob-explorer | 3 | 2,504 | 39 | src/lib.rs (1,746) | 核查与桌面文件树职责重叠 |
| cob-layout | 1 | 1,429 | 23 | src/lib.rs (1,429) | 保持布局计算可纯测试 |
| cob-persist | 1 | 94 | 2 | src/lib.rs (94) | 保留原子替换，不承担合并 |
| cob-remote | 2 | 2,439 | 9 | src/lib.rs (1,272) | 确认 SFTP 使用范围 |
| cob-search | 5 | 4,182 | 63 | src/lib.rs (1,579) | 测试索引失效和取消 |
| cob-control-protocol | 7 | 2,115 | 22 | src/tests.rs (1,046) | 与 Server 协议分开演进 |
| cob-control-cli | 3 | 550 | 6 | src/lib.rs (238) | 保留参数解析与协议转换 |
| cob-server-client | 6 | 4,822 | 43 | src/lib.rs (3,883) | 分离续传、连接与夹具 |
| cob-server-bootstrap | 2 | 1,481 | 15 | src/lib.rs (1,402) | 核对远端资产版本及启动失败清理 |
| cob-server-core | 20 | 18,606 | 163 | src/workspace.rs (6,402) | 分离事件、监听与写队列 |
| cob-server-protocol | 8 | 5,069 | 33 | src/lib.rs (2,138) | 按方法族组织，保留线格式 |
| cob-secret | 1 | 487 | 8 | src/lib.rs (487) | 保留平台密钥边界 |
| cob-session | 11 | 7,593 | 82 | src/actor.rs (4,045) | 隔离夹具，维持单写者 |
| cob-ssh | 7 | 7,738 | 59 | src/lib.rs (3,518) | 拆连接池与租约测试，保留认证退避 |
| cob-connections | 1 | 1,631 | 25 | src/lib.rs (1,631) | 分离资料迁移和凭据访问 |
| cob-term-core | 11 | 6,442 | 75 | src/ghostty/terminal.rs (1,835) | 保持 FFI 生命周期和快照边界 |
| cob-theme | 2 | 2,135 | 26 | src/doc.rs (1,665) | 确认和桌面主题的关系 |
| cob-workspace | 1 | 2,214 | 31 | src/lib.rs (2,214) | 保留多窗口合并及删除语义 |
