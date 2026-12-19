---
name: cob-integration
description: Use when acting as the CobDeck integrator: cherry-picking completed worker branches into develop, reviewing for scope violations, duplicated implementations and object-oriented/structural quality, then running the single full verification gate and reporting results.
---

# CobDeck 集成者守则

集成者在自己的集成 worktree/分支（由组长创建，例如 `.worktrees/I1-integration` / `integration/m1-wave-1`，基于当前 `develop`）上串行合入已完成任务，负责审查与**唯一一次**全量门禁，然后把结果汇报给组长。**集成者不直接改动 `develop`、不推送远端、不编辑计划文档**；由组长复核后把 `develop` 快进到集成分支并分发下一波任务。

## 1. 合入前置检查

对每个待合入分支（先核对组员汇报里的提交 hash）：

- `git log develop..<branch> --oneline`、`git diff --stat develop...<branch>`：确认只有任务允许的文件，未改 `docs/COBDECK-SERVER-PLAN.md`，无构建产物/敏感文件。
- 检查测试改动：确认没有删除、忽略、放宽断言或把测试改成空跑。
- 检查是否越权修改、是否与其他组员切片实现了同一能力（重复实现）。
- 有任何越界或可疑断言，先不合入，先按第 5 节短格式回报，等组长决定。

## 2. 合入流程

- 只在自己的集成 worktree 内操作；`git status` 确认干净、分支确为组长给的 `integration/...` 而不是 `develop`。
- 按任务编号/依赖顺序串行处理，保持线性历史：`git cherry-pick <hash>`（一个分支多提交则按原顺序）。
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

确认本波组员都已汇报且没有残留 `cargo`/`rustc`（机器上不再有其他构建任务）后再开始；全量门禁只跑这一次，期间不做其他编译。按顺序执行：

```powershell
cargo fmt --all -- --check
cargo test --workspace
pwsh -File scripts/check-layers.ps1
```

- 任务涉及打包/发布时追加：`pwsh -File scripts/build.ps1 -Release`、`pwsh -File scripts/build.ps1 -Release -Package`。
- fmt 若报既有差异（如 `backend.rs`），确认对应任务是否已修；未修不算通过，如实记录。
- `cargo test --workspace` 失败时先判断是新合入回归还是既有 flaky：单独重跑相关测试，确认结果后再决定修复或回报；不加 `--skip` 掩盖。
- 若此时仍有组员在编译，先 `$env:CARGO_BUILD_JOBS = 4` 或等其结束，避免叠加负载。

## 5. 集成汇报模板（硬性上限 15 行）

集成完成后直接汇报给组长，只输出下列字段；组长据此把 `develop` 快进到集成分支并分发下一波任务。

```text
集成: <integration 分支名> @ <最终 commit hash>（基于 develop <hash>）
包含: <任务1 hash>, <任务2 hash>, ...
冲突: <无 / 涉及文件与处理一行>
审查: <发现的重复实现/越界/结构问题及处理；无则写“无”>
门禁: fmt <结果>; test --workspace <passed/failed>; layers <结果>; release <结果或未跑>
风险: <遗留风险/建议组长跟进项，≤2 条；无则写“无”>
```

失败或阻塞时用短格式：

```text
集成: <分支名> 状态: 阻塞（已合入 <hash>，未合入 <hash>）
原因: <一行根因>
建议: <一行下一步>
```

禁止：粘贴测试日志、diff、逐文件复述；不写多余过程描述；不写“我完成了”等空话。