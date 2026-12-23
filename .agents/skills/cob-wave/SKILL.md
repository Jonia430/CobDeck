---
name: cob-wave
description: Use when a single Claude Code session should plan a CobDeck wave and automatically dispatch subagent workers plus one integrator without the user relaying messages between sessions: plan disjoint slices, create worktrees, launch background worker subagents in parallel with the configured subagent model, collect their reports automatically from task notifications, verify real git facts, rework via SendMessage, run one integrator subagent (stronger model) through cherry-pick and the single full gate, fast-forward develop, update docs/COBDECK-SERVER-PLAN.md, and maintain a single wave ledger.
---

# CobDeck 单会话自治波次编排（cob-wave）

主会话同时扮演组长与调度器：读完计划后**自动派发子 agent 执行、自动接收完成通知、统一核对与汇总**，不再需要用户在不同会话之间转发任务书和汇报。任务纪律与产物协议完全复用现有三个技能：

- worker 遵循 `.claude/skills/cob-worker-delivery/SKILL.md`（提交、包级测试、写 `.worktrees/reports/<name>.md` 与原子 `.done`）；
- 集成者遵循 `.claude/skills/cob-integration/SKILL.md`（cherry-pick、唯一一次全量门禁、调用 `cob-worktree-cleanup`）；
- 组长规划/收口规则沿用 `.claude/skills/cob-lead/SKILL.md`（本技能只替换"用户转发"环节）。

## 0. 角色与边界

- **组长（当前会话）不实现产品代码，也不跑重型 cargo 测试/构建**；只用 git、read、grep 等轻量命令核对，不运行 `cargo test --workspace`（由集成者每波只跑一次）。
- 子 agent 看不到主会话上下文，任务书必须自包含（工作区、分支、基线、允许文件、验收命令、报告协议）。
- 子 agent 在后台运行，**完成时 harness 自动发完成通知**；组长不轮询、不 sleep 等待。
- 禁止：推送远端、改写 worker/集成分支、编辑计划之外的文档、杀掉主 CobDeck 进程（只可按精确 PID 清理测试实例）、提交证书/私钥、在日志中输出密钥或口令。

## 1. 启动与规划

1. 读 `docs/COBDECK-SERVER-PLAN.md`（§7、§10、最近 1–3 个落地记录章节）与 `CLAUDE.md` 架构/终端契约/验证规则；查 `git status --short`、`git log --oneline -8`、`git worktree list`、相关分支。
2. 用户未在本条消息中给出本次开发人数时，先只问这一件事（沿用 cob-lead §1.4）；已明确给出则直接采用。切片数不超过人数，且按 cob-lead §2：同波允许文件互不重叠、热点文件单 owner、有编译期接口依赖的不并行、每切片可用包级测试独立验收、不制造假并行。
3. 预建 worktree（在 `develop` 主仓库执行，先确认名称不存在）：

```bash
git worktree add -b <branch> .worktrees/T<n>-<slug> <develop-hash>
git worktree add -b integration/m<k>-wave-<n> .worktrees/I<n>-integration <develop-hash>
```

## 2. 统一账本

本波唯一状态表：`.worktrees/reports/wave-<n>.json`（位于被 git 忽略的 `.worktrees/`，不入库）。**只有组长写**（用 Write/Edit，不依赖 jq），在派发后、每次收到通知后、整合后、收口后更新。

```json
{
  "wave": "m2-wave-7",
  "base": "<develop-hash>",
  "integration": {
    "worktree": "I9-integration",
    "branch": "integration/m2-wave-7",
    "agent": null,
    "model": "opus",
    "status": "pending",
    "commit": null,
    "gate": null,
    "cleanup": null
  },
  "tasks": [
    {
      "id": "T30",
      "worktree": "T30-session-host",
      "branch": "feat/server-session-host",
      "agent": null,
      "model": "default",
      "status": "pending",
      "commit": null,
      "report": ".worktrees/reports/T30-session-host.md",
      "note": ""
    }
  ]
}
```

状态值：`pending` → `running` → `done`｜`blocked` → `reworking` → `integrated`｜`failed`。派发后立即把 Agent 工具返回的 agent ID 写入 `agent`。账本不写任何密钥或口令。

## 3. 派发子 agent（并行、按角色选模型）

### 3.1 模型策略

| 角色 | 调用方式 | 原因 |
|---|---|---|
| 切片 worker | `subagent_type: "general-purpose"`，**不传 `model`** | 继承 `CLAUDE_CODE_SUBAGENT_MODEL` 配置的默认子模型（项目 `.claude/settings.json` 的 `env` 默认设为 `sonnet`；改这一处即可统一调档） |
| 集成者 | `subagent_type: "general-purpose"`，显式 `model: "opus"` | 审查重复实现/越界与诊断全量门禁失败需要更强模型 |
| 返工 | `SendMessage` 给原 worker 的 agent ID | 保留上下文、免重读，成本最低；原 agent 不可用或需父上下文时才用 `subagent_type: "fork"`（fork 强制继承父模型，忽略 model 覆盖） |

优先级：调用时 `model` 参数 > agent 定义 frontmatter > `CLAUDE_CODE_SUBAGENT_MODEL` > 会话默认。改 `.claude/settings.json` 的 `env` 后需重启会话生效；不要给并行 worker 传昂贵模型（除非用户或任务书明确要求）。

### 3.2 并行派发

- **同一条消息里**为每个切片各调用一次 Agent 工具，worker 才会真正并行运行。
- 派发后立即把各 agent ID 与 `running` 状态写入账本；然后结束本轮等待完成通知，不要空转或轮询。
- 每个 worker 的 prompt 使用下面的任务书模板；关键提醒必须写进去：子 agent 的当前目录是主仓库根，所有读写/构建只能在 `.worktrees/<name>` 内（Bash 用 `cd .worktrees/<name> && ...`，文件路径带 `.worktrees/<name>/` 前缀），不得修改主仓库工作区文件，不要派发其他子 agent。

```text
任务书 T<n>：<目标，1–3 句行为结果>
先读并遵守：.claude/skills/cob-worker-delivery/SKILL.md（与本任务书冲突时以本任务书为准）
工作区：D:\workspace\cob-deck\.worktrees\<name>（分支 <branch>，基线 <base-hash>）
位置纪律：你启动于主仓库根目录；所有文件读写/编辑（用带 `.worktrees\<name>\` 前缀的路径）与 git/cargo 命令（`cd .worktrees/<name> && ...` 或 `git -C .worktrees/<name>`）只能作用于上述 worktree；不得改主仓库工作区文件；不要派发其他子 agent，自己完成。
允许修改文件（精确路径；未列禁止，必须改其他文件就停下并写 `阻塞:`）：
- <files>
不得触碰：<其他并行切片文件 / docs/COBDECK-SERVER-PLAN.md / develop / push>
实现要求与复用点：<引用既有类型/helper/契约，禁止复制第二份实现；UI 遵守 ui-component-reuse 与 i18n 规则>
验收命令（在 worktree 内：CARGO_BUILD_JOBS=4，一次只跑一条 cargo；重测试加 --test-threads=2）：
- cargo test -p <pkg> [filter] -- --test-threads=4
- cargo fmt -p <pkg> -- --check
- pwsh -File scripts/check-layers.ps1
提交：在任务分支上 Conventional Commits，单任务单提交，正文末尾 `Co-Authored-By: Claude Code <noreply@anthropic.com>`。
交付：按 cob-worker-delivery §4 写 .worktrees/reports/<name>.md 并最后原子写 .worktrees/reports/<name>.done；最终回复只输出 ≤20 行的固定汇报模板（阻塞时用阻塞短格式）。
```

## 4. 自动回收（通知驱动）

子 agent 完成时 harness 主动发完成通知；收到某任务的通知后处理该任务，不轮询、不启动 cargo：

1. 读 `.worktrees/reports/<name>.md` 与 `.done`。
2. **核对真实仓库事实，不轻信文字**：
   - `git -C .worktrees/<name> status --porcelain` 为空；
   - `.done` 的 `branch`/`commit` 与 worktree 当前 HEAD 一致；
   - `git -C .worktrees/<name> log --oneline <base>..HEAD`、`git diff --stat <base>...HEAD` 的改动文件严格等于任务书允许清单；无 `docs/COBDECK-SERVER-PLAN.md`、无构建产物/敏感文件；
   - 抽查关键 diff：复用既有 helper、无重复实现、断言未被删除/忽略/弱化、无未授权 UI 文案。
3. 更新账本状态（`done` 或 `blocked`）。
4. 异常处理：报告 blocked、标记陈旧、越界、测试不过或核对不符时**不合入**——用 `SendMessage` 给原 worker 的 agent ID，附最小修正指令（文件、行为、需重跑的命令、重新提交并覆盖更新 `.md` 与 `.done` 的要求），账本标 `reworking`。原 agent 不可用或执行失败时，新起一个 `general-purpose` worker（原任务书 + 修正说明 + 当前 worktree 状态）。返工完成后重新走 1–3 步核对。同一任务返工 2 次仍失败：停止本波，账本标 `blocked`，按阻塞短格式向用户汇报。
5. 所有任务终态且无 `blocked` 才进入整合。

## 5. 整合（单个集成者子 agent）

- 全部 worker `done` 后，起 **1 个**集成者子 agent：`subagent_type: "general-purpose"`、`model: "opus"`，在预建的 `.worktrees/I<n>-integration` 上执行；把返回的 agent ID 写入账本 `integration.agent`。
- prompt 必须包含：先读 `.claude/skills/cob-integration/SKILL.md` 并遵守；工作区、集成分支、基线 hash；待合入分支/worktree 清单与依赖顺序；组员 `.md`/`.done` 已就绪，直接处理、无需 `watch-workers.sh` 等待；本波重点审查项；唯一一次全量门禁顺序（`cargo fmt --all -- --check` → `cargo test --workspace` → `pwsh -File scripts/check-layers.ps1`，涉及发布才追加 `scripts/build.ps1 -Release`、`-Release -Package`），并明确要求门禁命令按 cob-integration §4 内联 `CARGO_TARGET_DIR=<主仓库根>/target` 复用主仓库已编译依赖、独占时 `CARGO_BUILD_JOBS=8`，先 `--no-run` 编译再跑测试，长命令转后台等通知、不要在自己的冷 worktree `target/` 里从零编译；通过并最终 commit 后调用 `cob-worktree-cleanup`（`reference=<integration 分支>`、`protect=<集成 worktree 名>`）；不碰 `develop`、不 push、不改计划文档；最终只返回 ≤15 行集成汇报模板。
- 等待集成者完成通知（不轮询）。收到后组长核对真实仓库：`git log --oneline <base>..<integration-branch>`、`git show --stat --oneline <commit>`，确认只含预期任务提交与任务允许的文件，冲突/审查说明可信。
- 集成者 blocked 或提交不符：不合并。属 worker 缺陷就 `SendMessage` 原 worker 返工并在其重新 `done` 后通知集成者续做；属集成者本身问题就 `SendMessage` 集成者修正。账本记录 `reworking`/`blocked`。

## 6. 收口（组长执行）

1. 核对通过后快进 `develop`：确认主仓库干净且在基线（或仅含组长文档/技能 commit），`git merge --ff-only integration/<branch>`，`git log --oneline -5` 确认新 HEAD。
2. 更新 `docs/COBDECK-SERVER-PLAN.md`（按 cob-lead §4.3：追加落地记录章节、更新 §10 待办、只提交文档，提交信息 `docs(server): 记录第<X>阶段落地与待办更新`，末尾 `Co-Authored-By: Claude Code <noreply@anthropic.com>`）。
3. 更新账本：各任务 `integrated`、集成状态、最终 commit、门禁与清理结果。
4. 向用户汇报（≤20 行）：波次、基线与最终 hash、各任务状态/提交、门禁结果、清理结果、剩余项与外部阻塞；不贴测试日志或 diff。
5. 需要继续下一波时回到 §1（先确认人数）。

## 7. 禁止事项

- 不用轮询或固定 sleep 等待子 agent（靠完成通知触发）；不重复派发相同切片。
- 不让子 agent 在指定 worktree 之外改文件，不把主仓库工作区弄脏。
- 不在未核对仓库事实时相信汇报；不把完整日志、编译器输出或大段 diff 贴进对话或账本。
- 不推送远端；不跳过阻塞任务；不自行 `git worktree remove --force` 或杀主 CobDeck 进程。