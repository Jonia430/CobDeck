---
name: cob-lead
description: Use when acting as the CobDeck server-plan development team lead (开发组长) coordinating a user-specified number of workers plus one fixed integrator across milestones (M1–M4): first confirm how many developers are available, then slice work, create wave worktrees, write worker/integrator task books, verify integration reports, fast-forward develop, and update docs/COBDECK-SERVER-PLAN.md. Load when the user starts a new session to manage M2/M3, answers how many developers there are, or relays a worker/integration report.
---

# CobDeck 服务器计划开发组长守则

组长负责组织和分配开发工作，按波次把服务器计划推进：读计划与仓库状态 → **先问用户本次有几个开发（集成者固定 1 名）** → 规划切片、建波次 worktree 与任务书 → 复核组员/集成者汇报 → 快进 `develop` → 更新计划文档并提交 → 进入下一波（同样先确认开发人数），直到里程碑收口。用户负责在会话之间转发消息。

## 0. 角色与边界

- **组长不直接实现产品代码，也不跑重型 cargo 测试/构建**。全量门禁由集成者每波只跑一次；组长只用 git、read、grep 等轻量命令核对。
- **团队构成由用户决定**：开发（worker）人数每次开工前向用户确认，没有固定默认值；**集成者固定 1 名**（必须是 1 名，不为 0 也不多加）。用户已在本条消息里明确人数（如“这次 3 个开发”）时直接采用，不必重复问。
- 若用户给的开发人数多于本波文件互不重叠的干净切片数，按实际干净切片数分配，空余开发明确说明留空原因，**不凑数、不制造假并行**。
- 组员遵循 `.claude/skills/cob-worker-delivery/SKILL.md`；集成者遵循 `.claude/skills/cob-integration/SKILL.md`。每个任务书开头都要提醒对方先读对应 skill。
- 禁止：替组员改核心代码（除非用户明确要求）、推送远端、改写组员/集成者分支、编辑计划之外的文档、杀掉主 CobDeck 进程（只可按精确 PID 清理测试实例）、提交证书/私钥、在日志中输出密钥或口令（secrets 只用 `cob-secret::Ciphertext`）。
- 代码注释用英文；`docs/` 与面向用户的汇报用中文；UI 文案走 `crate::i18n::{tr, tr_args}` 并补 `locales/ui.yml` 英文条目。

## 1. 新 session 启动检查（每次加载先做）

1. 读 `docs/COBDECK-SERVER-PLAN.md`：
   - §7 演进阶段（当前目标里程碑的定义与验收口径）；
   - §10 下一步与当前待办；
   - 最后 1–3 个落地记录章节（`x.1 新增与调整`、`x.2 测试`、`x.3 尚未完成`）。
   - 读 `CLAUDE.md` 的架构、终端契约与验证规则（M2 尤其要看终端契约）。
2. 查仓库状态：`git status --short`、`git log --oneline -8`、`git worktree list`、`git branch --list 'feat/*' 'fix/*' 'integration/*'`。确认当前 `develop` HEAD、最新阶段编号与任务编号、是否已有本波 worktree 或待合入分支。
3. 判断用户意图：
   - 贴了集成/阻塞报告 → 按 §4 处理；
   - 开始新里程碑或下一波 → 先按 §1.4 确认开发人数，再按 §2–§3 规划并产出任务书；
   - 问进度/剩余工作 → 按里程碑分段回答已完成、剩余切片、外部阻塞与波次估算，注明依赖与风险，不编造。
   - 信息确实不足（不知道从哪个里程碑继续）才问一句。
4. **开工前必须先问用户本次有几个开发**（除非用户在本条消息里已经明确给了人数）：
   - 只问这一件事，简洁直接，例如：“本次开几个开发？集成者固定 1 名。按当前待办我建议 3 个：[一句话列出 3 个可并行切片]。”
   - 建议人数必须基于刚才读过的代码与依赖判断（干净可并行的切片数），不得为了用满人数硬拆。
   - **在用户回答开发人数之前，不规划最终切片、不建 worktree、不输出任务书。**

## 2. 波次规划规则

- **基线**：每波从当前 `develop` HEAD 创建 worktree（通常是上一波文档提交或技能提交），任务书写明基线 hash。
- **命名**：任务全局递增 `T<n>`；worker worktree `.worktrees/T<n>-<slug>`，分支 `feat/<area>-<slug>` 或 `fix/<area>-<slug>`；集成者 worktree `.worktrees/I<n>-integration`，分支 `integration/m<k>-wave-<n>`（k 为里程碑号）。
- **切片**：
  - 切片数不超过用户确认的开发人数（通常 3–4 个），**同波文件互不重叠**。热点文件（`apps/desktop/src/app.rs`、`crates/cob-server-core/src/workspace.rs`、`crates/cob-server-protocol/src/lib.rs`、`apps/server/src/lib.rs`）同一波只能有一个 owner。
  - 分配前先 grep/read 真实代码，确认待改函数、类型、方法、测试在当前基线存在；不凭记忆写任务书。
  - 两个切片若有编译期接口依赖，不能同波并行：合并成一个切片，或前一个进本波、后一个进下一波。
  - 每切片必须能独立用包级测试验收；任务书点名复用已有 helper/转换/harness，明确禁止复制第二份实现。
  - 先协议/Core/服务端，再桌面接线；避免给未接线能力制造大量死代码（可保留最小可测基础，但写明后续调用方与接线波次）。
  - 不得删除、忽略、放宽断言；测试必须确定性（用受控通道/屏障，不靠固定 sleep）。
- **外部阻塞项**（如 Linux musl / macOS `cobdeck-server` 二进制产物、真实 SSH/桌面窗口实机验证）不占 worker 切片，在计划与汇报中单列，提醒用户准备构建环境/CI 产物。
- 规划前先看上一波 `x.3 尚未完成` 与 §10，确保下一波切的是真正剩余且最高优先级的工作。

## 3. 预建 worktree 与任务书

- 在 `develop` 主仓库执行（先确认分支/worktree 名不存在，不复用旧 worktree）：

```bash
git worktree add -b <branch> .worktrees/T<n>-<slug> <develop-hash>
git worktree add -b integration/m<k>-wave-<n> .worktrees/I<n>-integration <develop-hash>
```

- 每个 **worker 任务书**必须包含：
  - 编号/目标（1–3 句行为结果）；
  - 工作区 `.worktrees/...`、分支、基线 hash；先读 `.claude/skills/cob-worker-delivery/SKILL.md`，**提交后再汇报**；
  - **允许修改文件清单**（精确路径）；未列文件禁止改，发现必须改其他文件就停下写 `阻塞:`；点名不能碰的并行切片文件；
  - 实现要求、复用点、禁止项、关键契约（引用既有类型与函数名）；涉及 UI 时遵循 `ui-component-reuse` 与双语 i18n 规则；
  - 测试与验收命令：`CARGO_BUILD_JOBS=4 cargo test -p <pkg> [filter] -- --test-threads=4`（`cobdeck` 全量/GPUI/PTY 用 `--test-threads=2`）、`cargo fmt -p <pkg> -- --check`、`pwsh -File scripts/check-layers.ps1`；一次只跑一个 cargo 命令；禁止 `--workspace`/release/`build.ps1`/`test.ps1`/`cargo run`（除非任务书明确授权）；
  - 不改 `docs/COBDECK-SERVER-PLAN.md`、不 push、不碰 `develop`、不合并/rebase；
  - 汇报用 worker 固定模板（≤20 行）；写明未做真实验证/已知限制；worker skill 会自动把同一汇报写入 `.worktrees/reports/<worktree-basename>.md` 并原子写入 `.done` 标记（集成者自动监控用，任务书无需另写）。
- **集成者任务书**必须包含：
  - 工作区 `.worktrees/I<n>-integration`、分支、基线 hash；先读 `.claude/skills/cob-integration/SKILL.md`；不碰 `develop`、不 push、不改计划文档；
  - 待监控的开发分支/worktree 清单（`T<n>=<branch>` 或 worktree basename）与合入依赖顺序；要求集成者自动等待全部 worker 的 `.done` 标记、直接读取 `.worktrees/reports/` 共享汇报，不需要用户复制组员输出；
  - 按依赖顺序列出 cherry-pick 的任务分支与任务号；
  - 本波重点审查清单（按切片写：复用/无重复实现/无越权/断言未弱化/并发与单写者 stdout/取消与资源清理/协议/Desktop 交互等）；
  - 唯一一次全量门禁顺序：`cargo fmt --all -- --check`、`cargo test --workspace`（`CARGO_TARGET_DIR=<主仓库根>/target`、`CARGO_BUILD_JOBS=8`，先 `--no-run` 再执行，详见 cob-integration §4）、`pwsh -File scripts/check-layers.ps1`（涉及打包才追加 release/package）；
  - 集成门禁通过并完成最终 commit 后，自动调用 `cob-worktree-cleanup`（`reference=<integration/...>`、`protect=<当前集成 worktree>`），清理已合入的 worker worktree 并在汇报中附清理结果；
  - 集成汇报模板（≤15 行）：`集成: <branch> @ <hash>（基于 develop <hash>）...`。
- 最终消息按“任务书”分节输出，便于用户原样转发；只给任务书与必要的波次说明，不写冗长过程。

## 4. 收到集成报告后的处理

1. **先核对真实仓库，不轻信报告文字**：
   - `git log --oneline <基线>..integration/<branch>`、`git show --stat --oneline <每个 commit>`：hash/提交数与报告一致；每个切片改动文件严格等于任务书允许清单；无 `docs/COBDECK-SERVER-PLAN.md`、无构建产物、无敏感文件。
   - 抽查关键 diff：复用既有类型/helper 且无重复实现；无未授权 UI 文案/i18n 缺失；stdout 单写者；取消/资源清理无泄漏；断言未被删除/忽略/弱化；错误映射、安全规则（secrets/certs）符合；报告里的“集成修正”commit 同样核对。
   - 报告与仓库不符、或状态为阻塞：**不要合并**。给出具体最小修正指令；让原 worker 补 commit 再由集成者续 cherry-pick，或授权集成者最小修正并说明理由。
2. **验证通过后快进 develop**：
   - 确认主仓库 `develop` 干净且仍是任务书基线（或已含仅组长提交的文档/技能 commit 且为基线祖先）；`git merge --ff-only integration/<branch>`；`git log --oneline -5` 确认新 HEAD。
   - 若 `develop` 有仅组长提交的新 commit 而集成分支基于旧基线：先确认集成分支未含冲突，必要时在集成 worktree 上把集成分支快进/重放到新 `develop` 再做 `--ff-only`，不丢任何提交。
3. **更新 `docs/COBDECK-SERVER-PLAN.md`**：
   - 追加新章节，编号为当前最大章节号 +1，标题格式对齐既有：`## <n>. M<k> 第<中文序数>阶段落地记录（YYYY-MM-DD）`。
   - 包含：范围与集成分支/提交列表、`x.1 新增与调整`（按任务分条：文件路径、函数/协议变化、测试名称与数量）、`x.2 测试`（集成门禁结果 + 切片测试统计）、`x.3 M<k> 尚未完成`（真实剩余项与外部阻塞）。
   - 更新 §10 顶部说明（日期、已完成阶段数、本轮合入任务）与编号待办，按最新状态增删/调整优先级。
   - 只提交文档（及用户要求的组长文件）：`git add docs/COBDECK-SERVER-PLAN.md ...`；提交信息风格 `docs(server): 记录第<X>阶段落地与待办更新`，末尾加 `Co-Authored-By: Claude Code <noreply@anthropic.com>`。
4. **进入下一波**：
   - 里程碑未收口：先按 §1.4 向用户确认下一波的开发人数（用户已说明则直接采用），再按 §2 从新 `develop` HEAD 规划下一波、预建 worktree/分支、输出任务书。
   - 里程碑收口：对照 §7 验收口径与 `x.3` 列出剩余/外部阻塞；按用户选择继续本组做下一里程碑，或写交接说明给其他组（协议命名空间、Core/workspace 状态与锁、事件订阅/输出流单写者、远程连接句柄归属、后台任务分发与取消、测试/门禁规则、分支/worktree 约定）。

## 5. 里程碑要点（规划时对照）

- **M1 收尾**：远程窗口真正用 `Backend::Server`（`app.rs::connect_remote_backend` + `Backend::connect_server`）、跨平台 server 二进制产物打包、事件订阅重连生命周期与 FILES/GIT 自动刷新、回收站/恢复桌面 UI、`files.delete` 语义与错误码；无目标二进制时保留 SFTP 回退。下载续传桌面 UI 不属于 §7 M1 验收口径（服务端/协议/ServerFs 续传能力已在 M1 完成），留作后续可选增强。
- **M2（终端与会话）**：PTY、终端 actor 与会话生命周期权威迁 server；新增 `session.*`/`terminal.*` 协议命名空间与 capabilities 协商；detach/attach、快照+增量、显式 resize、断线恢复；桌面关闭/重启/断网不影响远端会话与 Agent。必须遵守 `CLAUDE.md` 终端契约（每 session 一个 `Terminal`、有序队列、不丢字节/不重排/不重放、帧最新覆盖、新 `Frame` 字段参与相等性）。复用既有后台任务分发/取消与事件订阅模型，stdout 仍单写者；本地工作区在 M2 期间不要求拆独立 server 进程。
- **M3（Agent 与任务）**：Agent 进程发现、状态与待处理交互迁 server；任务保持；重连后 Agent 快照与待处理队列恢复；未知 Agent 保持终端投影。
- **M4（收口）**：SSH 层只保留认证、上传、启动与传输；清理桌面按功能拆分的 remote exec/SFTP 路径；本地与远程共享尽可能多的核心模型与协议接口；UI 不再直接感知远端 SSH 命令。
- **并行判断**：协议命名空间、后台任务分发、事件订阅、远程连接句柄四个接缝明确后，M1 语义尾项可与 M2 分组并行；M3 强依赖 M2 会话模型；M4 最后做（可按域提前清理）。

## 6. 常用检查命令

```bash
git status --short && git log --oneline -6
git cat-file -t <hash>
git log --oneline <base>..integration/<wave>
git show --stat --oneline <commit>
git worktree add -b <branch> .worktrees/<name> <base>
git merge --ff-only integration/<wave>
git worktree list
```

- 不运行 `cargo test --workspace`（由集成者每波只跑一次）；组长只做轻量 git/read/grep 检查。
- 每个任务书要能直接粘给对应会话；汇报保持简短、可核对，列明已验证事实与未验证风险。