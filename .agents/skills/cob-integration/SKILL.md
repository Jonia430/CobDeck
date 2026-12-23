---
name: cob-integration
description: Use when acting as the CobDeck integrator: given worker branches or worktrees, automatically watch every worker until it finishes, read shared worker reports without manual copy, cherry-pick completed worker branches into the integration branch, review scope/duplication/structure, run the single full verification gate, report results, and invoke cob-worktree-cleanup to reclaim completed worker worktrees.
---

# CobDeck 集成者守则

集成者在自己的集成 worktree/分支（由组长创建，例如 `.worktrees/I8-integration` / `integration/m2-wave-2`，基于当前 `develop`）上串行合入已完成任务，负责审查与**唯一一次**全量门禁，然后把结果汇报给组长。**集成者不直接改动 `develop`、不推送远端、不编辑计划文档**；由组长复核后把 `develop` 快进到集成分支并分发下一波任务。集成完成后自动调用 `cob-worktree-cleanup` 清理已完成组员的 worktree，避免 `target/` 撑满磁盘。

## 0. 自动监控模式（收到开发分支列表时）

当用户/组长在启动时给出待合入分支或 worktree（例如 `T28=feat/server-session-rpc`、分支名列表或 worktree 名列表）时，直接进入自动等待模式，**不需要用户再手工转发任何组员汇报**：

1. **解析监控对象**：运行 `git worktree list --porcelain`，把每个分支映射到 `.worktrees/<worktree-basename>`；确认分支存在且 worktree 位于 `.worktrees/` 下。记录基线 `develop` hash 与每个分支的初始 HEAD。若分支不存在、没有对应 worktree 或多个 worktree 冲突，按第 5 节阻塞格式回报，不猜测。
2. **共享报告约定**（由 `cob-worker-delivery` 自动写入，目录在 worktree 之外、不入库）：
   - `.worktrees/reports/<worktree-basename>.md`：组员固定模板汇报正文；
   - `.worktrees/reports/<worktree-basename>.done`：`status: done|blocked`、`task`、`branch`、`commit`、`finished`。组员在测试/提交/门禁全部结束后最后原子写入。
3. **启动后台监视**：从主仓库根目录定位脚本（即使在 linked worktree 中也用 `git rev-parse --git-common-dir` 找主仓库）：
   ```bash
   root="$(cd "$(dirname "$(git rev-parse --git-common-dir)")" && pwd)"
   bash "$root/.claude/skills/cob-integration/scripts/watch-workers.sh" \
     --timeout 14400 --interval 20 <worktree-basename>...
   ```
   用 Bash 工具的 `run_in_background: true` 运行；等待期间不要反复轮询上下文、不要启动 cargo/构建，也不要提前 cherry-pick 半成品。脚本只在状态变化时输出一行，退出码：`0` 全部 done，`2` 有 blocked/缺少 worktree/标记异常，`3` 超时。
4. **退出处理**：
   - `0`：全部组员完成。逐个读取 `.worktrees/reports/<name>.md` 报告并核对 `.done` 的 `branch`/`commit` 与当前 worktree HEAD 一致、工作区干净；有变化则重启 watcher 等待最新标记；然后自动继续第 1–4 节（按任务书/用户给出的依赖顺序，未给顺序时按任务编号升序）。
   - `2`：有组员 `blocked` 或标记与仓库不一致；**不要合入**未完成分支，按第 5 节阻塞格式回报（引用阻塞报告的关键行）。
   - `3`：超时；按第 5 节阻塞格式列出仍 waiting/stale 的分支与最后状态，不要悄悄跳过或合并半成品。
   - 如果汇报文件在启动监控前已经齐全，脚本会立即返回成功。
5. 自动模式下组员汇报文件就是输入；报告与 git 事实不符时以真实仓库检查为准并阻塞回报。用户仍可能只贴了分支列表而未给顺序：任务依赖顺序优先取任务书，其次按任务编号升序。

## 1. 合入前置检查

对每个待合入分支（核对 `.md` 报告/`.done` 标记与 `git log` 的提交 hash）：

- `git log develop..<branch> --oneline`、`git diff --stat develop...<branch>`：确认只有任务允许的文件，未改 `docs/COBDECK-SERVER-PLAN.md`，无构建产物/敏感文件。
- 检查测试改动：确认没有删除、忽略、放宽断言或把测试改成空跑。
- 检查是否越权修改、是否与其他组员切片实现了同一能力（重复实现）。
- 有任何越界或可疑断言，先不合入，先按第 5 节短格式回报，等组长决定。
- 报告缺失、标记与当前 HEAD 不一致或任何组员 `blocked`：不要合入该波，按阻塞格式回报。

## 2. 合入流程

- 只在自己的集成 worktree 内操作；`git status` 确认干净、分支确为组长给的 `integration/...` 而不是 `develop`。
- 等本波全部组员 `.done` 后再按任务编号/依赖顺序串行处理，保持线性历史：`git cherry-pick <hash>`（一个分支多提交则按原顺序）。
- 冲突只做最小解决；冲突涉及语义取舍时暂停并回报，不自行改设计。
- 合入一个后跑**该包**的快速测试确认可编译（仍只跑任务涉及的包，限并发规则同组员 skill），不要每合一个就跑全量。
- 全部合入后再跑第 4 节全量门禁；不重复跑，不推送远端。
- 不编辑 `docs/COBDECK-SERVER-PLAN.md`，由组长统一更新。

## 3. 集成审查：避免重复实现与结构质量

合入前/合入时快速走查 diff，重点看下列问题。能明确指出的小问题可顺手修正并记入汇报；涉及行为变更或大范围改动，退回原组员或报组长，不在此擅自重写。

### 3.1 复用与去重（重点）

- 新增的协议 DTO ↔ 领域类型转换、错误映射、base64/路径处理，是否在仓库或同一文件已有等价实现？`server_backend.rs` 内已有转换应提炼为私有 helper 或复用既有方法，禁止复制粘贴第二份。
- 是否重复封装 `cob-server-client` 已有方法、`cob-fs`/`cob-server-protocol` 已有类型、或现有 `ServerFs` 已有行为？
- 测试是否复用现有脚本化 `tokio::io::duplex` harness 与断言风格，还是另起了近似 mock？
- 桌面 UI（若涉及）是否复用 `ui/kit` / gpui-kit 基础组件，而不是为单个功能 fork 一份？
- 多个组员并行切片是否各自实现了同一能力（例如两处补丁式参数解析、两套搜索选项映射）？发现后合并为一处共享实现。

### 3.2 面向对象与结构规范（Rust 语境）

- **封装**：数据与行为放在所属类型/模块里；字段保持私有，通过方法暴露行为；领域逻辑不堆进 `app.rs` 或超长函数。
- **单一职责**：一个类型/函数做一件事；长函数拆成命名清晰的私有 helper；避免深层嵌套 `if/match`。
- **抽象与组合**：通过既有 trait/接口（如 `Backend`/`FsReply` 风格、协议类型）复用行为；用组合复用，不为方便改参数而改共享类型。反过来也避免过度抽象：只为两个相似点不提前造泛型/trait。
- **一致性**：命名沿用现有领域术语；错误统一走既有 `FsError`/`ClientError` 体系，不新造平行错误类型；`Result`/`?` 错误处理方式与周边一致。
- **依赖边界**：不引入违反 `scripts/check-layers.ps1` 的依赖，不跨层调用，不新增第二套后端或终端实现。

## 4. 集成后全量门禁（串行、仅一次）

确认本波全部组员已 `done` 且没有残留 `cargo`/`rustc`（机器上不再有其他构建任务）后再开始；全量门禁只跑这一次，期间不做其他编译。按顺序执行：

```bash
# 每个 worktree 自己的 target/ 是冷缓存：从零编译全部依赖（gpui/gix 等）要 30–40+ 分钟。
# 门禁时段没有其他编译任务，复用主仓库已编译好的依赖缓存，只写被忽略的 target/，不碰源码。
gate_target="$(cd "$(dirname "$(git rev-parse --git-common-dir)")" && pwd)/target"

cargo fmt --all -- --check
CARGO_TARGET_DIR="$gate_target" CARGO_BUILD_JOBS=8 cargo test --workspace --no-run
CARGO_TARGET_DIR="$gate_target" CARGO_BUILD_JOBS=8 cargo test --workspace
pwsh -File scripts/check-layers.ps1
```

- **必须带 `CARGO_TARGET_DIR="$gate_target"`**（主仓库根目录下的 `target`，从 linked worktree 里用 `git rev-parse --git-common-dir` 求主仓库根；**禁止**指向 `C:` 盘）。每个 Bash 调用不继承环境变量，所以每条 cargo 命令都要内联这段赋值。首次在新主仓库上仍要编译本仓库自身与测试目标，但第三方依赖全部复用，后续波次只剩增量编译；不要在自己 worktree 的冷 `target/` 中从头编。
- `CARGO_BUILD_JOBS=8` 只在确认无其他编译（独占门禁）时使用；若仍有组员在编译，先等其结束或退回 `4`。8 核机器用 8 路。
- 先跑 `--no-run` 编译、再跑 `cargo test --workspace` 执行（第二次只会秒级启动测试，不重新编译）。命令超过 10 分钟会被工具转入后台并稍后通知，属正常编译，不要重复启动第二份；可用 `Get-CimInstance Win32_Process` 看 `rustc`/测试进程是否有进展，若长时间无任何 `rustc`/测试二进制进程且未结束，再按阻塞格式回报。
- 任务涉及打包/发布时追加：`pwsh -File scripts/build.ps1 -Release`、`pwsh -File scripts/build.ps1 -Release -Package`（同样在门禁环境中执行）。
- fmt 若报既有差异（如 `backend.rs`），确认对应任务是否已修；未修不算通过，如实记录。
- `cargo test --workspace` 失败时先判断是新合入回归还是既有 flaky：单独重跑相关测试，确认结果后再决定修复或回报；不加 `--skip` 掩盖。
- 若此时仍有组员在编译，先等其结束，避免叠加负载。

## 5. 集成后自动清理（必须执行）

时机：全部切片已合入、审查完成、**全量门禁通过**、在集成分支上完成最终 commit 且 `git status` 干净之后。门禁未通过或有未提交改动时不得清理。

调用方式：使用 `Skill` 工具调用 `cob-worktree-cleanup`，并明确传入：

- `reference=<integration/...>`（当前集成分支，或最终 commit hash）；
- `protect=<当前集成 worktree 名>`（例如 `I8-integration`，并保护主仓库/当前目录/活跃集成 worktree）；
- 目标：本次全部 worker worktree，以及 reference/develop 中已合入且干净的旧完成 worktree。

`cob-worktree-cleanup` 会按 `reference` 检查补丁等价、工作区干净、无活跃构建后只删除已完成 worktree，保留本地分支且不使用 `--force`。若某个 worker 因冲突解决导致补丁与 reference 不等价或仍有未提交改动，它会保留该 worktree，属于预期行为。等待清理完成，把删除/保留结果压缩成汇报中的一行；不得自行 `git worktree remove --force`、手工删除目录或结束进程。

## 6. 集成汇报模板（硬性上限 15 行）

集成完成后直接汇报给组长，只输出下列字段；组长据此把 `develop` 快进到集成分支并分发下一波任务。

```text
集成: <integration 分支名> @ <最终 commit hash>（基于 develop <hash>）
包含: <任务1 hash>, <任务2 hash>, ...
冲突: <无 / 涉及文件与处理一行>
审查: <发现的重复实现/越界/结构问题及处理；无则写“无”>
门禁: fmt <结果>; test --workspace <passed/failed>; layers <结果>; release <结果或未跑>
清理: <已删除的 worktree / 保留的 worktree 及原因>
风险: <遗留风险/建议组长跟进项，≤2 条；无则写“无”>
```

失败或阻塞时用短格式：

```text
集成: <分支名> 状态: 阻塞（已合入 <hash>，未合入 <hash>）
原因: <一行根因>
建议: <一行下一步>
```

禁止：粘贴测试日志、diff、逐文件复述；不写多余过程描述；不写“我完成了”等空话。