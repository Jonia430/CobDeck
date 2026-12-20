---
name: cob-worker-delivery
description: Use when executing a delegated CobDeck server-plan task as a worker in a worktree. Governs scope discipline, test resource limits, commit hygiene, and the fixed concise delivery report format that the lead and integrator consume. Workers publish the report and an atomic done/blocked marker under .worktrees/reports so the integrator can monitor them automatically.
---

# CobDeck 组员任务交付规范

收到组长任务书后，从实现到汇报都遵循本 skill。目标是：**改动不越界、测试不吃满机器、汇报极简可核对、自动通知集成者**。

## 1. 实现纪律

- 只改任务书列出的允许文件；发现必须改其他文件时，停下并在汇报里写 `阻塞:`，不要顺手改。
- 动手前先搜同类实现（同 crate 已有 helper、协议 DTO 转换、错误映射、测试 harness），优先复用，不复制一份相似逻辑。
- 遵循 `CLAUDE.md` 的架构与边界规则，不引入第二套实现或新后端。
- 不得编辑 `docs/COBDECK-SERVER-PLAN.md`；不得合并、rebase 到 develop、推送远端。
- 测试失败必须定位根因；禁止删除、`#[ignore]`、放宽断言或改任务前提来“通过”。修复 flaky 时用确定性同步替换固定 `sleep`。

## 2. 测试与资源控制（硬性，机器 20 核多人共享）

### 2.1 每个 cargo 调用都必须限并发

在会话开始、执行任何 cargo 命令之前设置，整个会话保持有效：

```powershell
$env:CARGO_BUILD_JOBS = 4      # 每个组员最多 4 个 rustc/链接任务并行
cargo test -p <pkg> <filter> -- --test-threads=4
```

```bash
export CARGO_BUILD_JOBS=4
cargo test -p <pkg> <filter> -- --test-threads=4
```

- 默认预算 **4**；任务书若写了别的值以任务书为准，不得自行调高。
- 凡是重测试（`cobdeck` 全量、涉及 GPUI/PTY）加 `--test-threads=2`。
- 同一会话一次只跑一条 cargo 命令，不并行启动多个 `cargo test`/`cargo build`，不后台常驻编译。
- 汇报前确认没有残留的 `cargo`/`rustc` 进程。

### 2.2 只允许跑任务书指定的包级切片测试

- 允许：`cargo test -p <任务指定包> [filter]`、`cargo fmt -p <任务指定包> -- --check`、`pwsh -File scripts/check-layers.ps1`。
- **禁止**（除非任务书明确授权）：
  - `cargo test --workspace`、`cargo check --workspace`、`cargo clippy --workspace`、`cargo build --workspace`；
  - 不带 `-Package` 的 `scripts/test.ps1`（它会跑 workspace 全量）；
  - `cargo build --release`、`scripts/build.ps1`、`scripts/build.ps1 -Release`、`-Release -Package`；
  - 任何 `cargo run` / 启动桌面应用。
- 任务书明确要求的**重测试**（例如 `cargo test -p cobdeck` 全量）必须单独执行：先等组长/集成者给窗口，期间不做其他编译，跑完即止；这是该 session 唯一的重任务。
- 全量门禁（`cargo fmt --all`、`cargo test --workspace`、release/package）只由集成者在合入后串行执行，组员不跑。
- 测试输出只取统计行（passed/failed 数量）；不要把完整日志或编译器输出贴进汇报。

## 3. 提交

- 在任务分支上提交，保持线性历史；提交信息用 Conventional Commits，风格对齐最近提交（如 `feat(server): ...`、`feat(desktop): ...`、`fix(desktop): ...`），正文末尾加：

  ```text
  Co-Authored-By: Claude Code <noreply@anthropic.com>
  ```

- 提交前 `git status` 确认没有无关文件、构建产物或敏感文件；一个任务一个提交（必要时最多两个，需在汇报说明）。
- 不推送远端。
- 提交后工作区必须保持干净（汇报/标记文件写到 worktree 目录之外，见第 4 节）。

## 4. 交付汇报：写入共享报告 + 会话输出（自动通知集成者）

汇报必须同时写入共享报告文件与会话输出；集成者自动监控报告文件，**不需要用户复制会话输出**。会话输出仍使用下面的固定模板（硬性上限 20 行）。

只输出下面的字段，不加标题外的寒暄、过程叙述、逐文件说明或大段 diff。细节留在提交里，组长和集成者会自己看代码。

```text
任务: <编号/名称>
分支: <branch>  提交: <short hash>
改动: <1-3 行，每行一句行为/契约变化；不逐步叙述>
文件: <改动文件路径，逗号分隔>
测试: <命令> -> <passed>/<failed>（新增 N 个）
门禁: fmt <通过/差异说明>; layers <通过/失败>
限制: <未覆盖点/已知限制，≤3 条；无则写“无”>
```

失败或阻塞时用更短格式：

```text
任务: <编号/名称>  状态: 阻塞
原因: <一行根因>
建议: <一行下一步>
```

### 4.1 发布共享报告与完成标记（必须在最终会话汇报之前）

汇报文件放在 **worktree 之外**的 `.worktrees/reports/`（该目录被 git 忽略，不会弄脏 worktree），文件名取 worktree 目录名（例如 `.worktrees/T28-server-session-rpc` → `T28-server-session-rpc.md` / `.done`）。在测试、fmt、layers、提交全部完成且确认没有残留 cargo/rustc 后，用 Git Bash 执行（把 `<任务编号/名称>`、状态和报告正文替换成实际内容；标记文件必须最后原子写入）：

```bash
worktree_root="$(git rev-parse --show-toplevel)"
reports_dir="$(dirname "$worktree_root")/reports"
name="$(basename "$worktree_root")"
mkdir -p "$reports_dir"

cat > "$reports_dir/$name.md.tmp" <<'EOF'
<按上方固定模板写汇报正文；阻塞时写阻塞短格式>
EOF

{
  printf 'status: done\n'          # 阻塞时改为 status: blocked
  printf 'task: %s\n' '<任务编号/名称>'
  printf 'branch: %s\n' "$(git rev-parse --abbrev-ref HEAD)"
  printf 'commit: %s\n' "$(git rev-parse --short HEAD)"
  printf 'finished: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} > "$reports_dir/$name.done.tmp"

mv "$reports_dir/$name.md.tmp" "$reports_dir/$name.md"
mv "$reports_dir/$name.done.tmp" "$reports_dir/$name.done"
```

- `status: blocked` 时也写报告和 `.done` 标记（commit 写当前 HEAD 或 `-`），让集成者能立即停止并回报；报告正文用阻塞短格式，且 `原因:` 行必须保留在 `.md` 文件里（不要只留在元数据里）。
- 如果提交后又 amend/追加提交，必须重新发布 `.md` 与 `.done` 更新 commit；不能在还需要改代码时提前写 `.done`。
- 不要在 worktree 内创建临时报告文件（会让 `git status` 变脏）；写完标记后最多在报告发布完成后再输出最终会话汇报。
- 若 worktree 布局不是 `.worktrees/<name>`（例如特殊环境），仍写到 worktree 父目录的 `reports/`，并确认集成者可知该 basename；不要改仓库内的 `.gitignore`。

### 禁止事项

- 不粘贴测试日志、编译输出、`git diff`、整段代码。
- 不复述任务书要求，不写“我已完成/我仔细检查了”等空话。
- 不逐函数解释实现；`改动` 只写对外行为、协议契约、修复的根因。
- 不贴长表格或多级列表；全文控制在 20 行内。
- 不用报告文件替代真实测试；`status: done` 只能在提交和所有门禁命令真的通过后写入。