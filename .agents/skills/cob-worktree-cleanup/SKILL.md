---
name: cob-worktree-cleanup
description: Use when asked to clean up, prune, or delete stale, completed, or merged Git worktrees, or to reclaim disk space from worktrees in the CobDeck repository (or any repo with many .worktrees checkouts). Verifies each branch is actually integrated into the reference branch (default develop; cob-integration may pass an integration branch, including cherry-picked branches that are not ancestry-merged), checks for uncommitted work and active builds or in-progress waves, protects the current integration worktree, removes only finished worktrees with git worktree remove, prunes metadata, and reports what was removed and what was kept and why.
---

# CobDeck Worktree 清理守则

清理 `.worktrees/` 下已完成的 worktree，目标是释放存储（每个 worktree 的 `target/` 往往有数 GB），同时**绝不删除未合入、未提交或正在开发的成果**，也不打断正在跑的组长 / 组员 / 集成者。删除是不可逆的，宁可保留并向用户说明，也不要猜。

## 0. 调用参数（可选）

- `reference=<ref>`：核对“已合入”的参照分支/提交；默认 `develop`。由 `cob-integration` 在集成后自动调用时会传入当前 `integration/...` 分支（此时该分支可能尚未被组长快进到 `develop`，见 1.3）。
- `protect=<worktree-basename>...`：明确禁止删除的 worktree（例如当前集成 worktree `I8-integration`）。无论如何都保护主仓库 worktree、当前工作目录及活跃集成 worktree。
- 不使用强制删除、不删本地分支（除非用户明确要求）；只按精确 PID 处理自己启动的进程，绝不按进程名杀进程。

## 1. 什么算“已完成”

一个 worktree 只有**同时**满足下面三点才可删除：

1. **分支内容已经进入 `develop`**；
2. **工作区里没有 `develop` 中不存在的改动**；
3. **没有活跃开发**（不在当前波次、没有进程在用）。

### 1.1 合入判断：不要只用 ancestry

CobDeck 的工作流是集成者把组员分支 **cherry-pick / 重放**到集成分支，再由组长快进 `develop`。因此已完成的分支**不是** `develop` 的祖先，`git branch --merged`、`git merge-base --is-ancestor` 会把它误判为未合入。

用 `REF` 表示参照分支（默认 `develop`，自动清理时为传入的 `integration/...`），用 `git cherry "$REF" <branch>` 检查补丁等价性：

- 输出里全是 `-`（或为空）→ 分支的提交已在 `REF` 有等价内容；
- 出现 `+` → 有不在 `REF` 的独立提交，**默认保留**（例如集成时解决冲突改了补丁，需保留 worktree 并报告原因）。

同时对照 `docs/COBDECK-SERVER-PLAN.md` 末尾的最新阶段记录（“经集成分支 `integration/...` …… 合入 `develop`”一节会列出本波合入的提交与分支）。当 `REF=develop` 时文档确认已合入、且 `git cherry` 也显示补丁等价时最稳妥；若文档说已合入但 `git cherry` 仍有 `+`（集成时解决过冲突），先核对差异内容，不确定就保留。

### 1.2 活跃判断：避免删掉正在进行的波次

- **有未合入的独立提交（`+`）**：属于当前波次，保留。
- **`NO_NEW_COMMITS`（分支正好在 `REF`/`develop` HEAD）不一定空闲**：组长可能提前建好集成 worktree，集成者随后才开始提交。看目录创建时间、`target/` 的 mtime、当前是否有正在进行的集成；刚建不久或波次未收口时保留或问用户；`protect` 列出的 worktree 一律保留。
- **未提交改动**：若分支本身未合入，几乎可以肯定是在开发，保留。若分支已合入，则按第 2 节核对这些改动是否已在 `REF`/`develop`。
- **运行中的构建**：检查是否有 `cargo` / `rustc` 进程；`target/` 最近被修改（例如几十分钟内）的 worktree 视为活跃。
- 清理期间活跃 worktree 可能继续产生新提交或推进 HEAD。删除前如果离上次检查过了一段时间，重新确认一遍。

### 1.3 集成后自动清理模式（由 cob-integration 调用）

`cob-integration` 在切片全部合入、全量门禁通过并在 `integration/...` 上完成最终 commit 后会调用本 skill，传入 `reference=<integration/...>` 和 `protect=<当前集成 worktree>`。此时 `reference` 尚未被组长快进到 `develop`，因此：

- 允许以该 `reference` 作为补丁等价基准（`git cherry "$reference" "$branch"` 全为 `-` 或为空才算已合入）；不要求文档已经记录本波落地，但调用方必须已确认门禁通过并完成最终 commit。
- 仍必须满足：worktree 干净（`git status --porcelain` 为空）、没有正在运行的 `cargo`/`rustc` 或最近活跃的 `target/`、不在 `protect`/当前集成 worktree/主仓库/当前工作目录中；删除前重新核对一次分支与 HEAD 未变。
- 只删除满足条件的已合入 worker worktree（以及已在 `REF`/`develop` 中合入且干净的旧完成 worktree）；补丁不等价（有 `+`）、dirty、未合入、活跃或受保护的 worktree 保留并在报告中列出原因，禁止使用 `--force`。
- 不删除本地分支 ref（分支名是落地记录来源）；如调用方需要清理分支，必须另行征得用户明确同意。

## 2. 清点与分类（只读）

在仓库根目录用 Git Bash 执行（`REF` 默认 `develop`；自动清理时设为 `reference` 参数传入的集成分支）：

```bash
REF="develop"   # 自动清理时替换为传入的 reference=<integration/...>
git worktree list --porcelain

for d in .worktrees/*/; do
  [ -d "$d" ] || continue
  n=$(basename "$d")
  br=$(git -C "$d" rev-parse --abbrev-ref HEAD 2>/dev/null)
  head=$(git -C "$d" rev-parse --short HEAD 2>/dev/null)
  if git merge-base --is-ancestor "$head" "$REF" 2>/dev/null; then
    base=MERGED
  else
    out=$(git cherry "$REF" "$br" 2>/dev/null)
    if echo "$out" | grep -q '^+'; then base=UNMERGED
    elif [ -z "$out" ]; then base=NO_NEW_COMMITS
    else base=PATCH_EQ; fi
  fi
  dirty=$(git -C "$d" status --porcelain 2>/dev/null | wc -l)
  printf "%-26s %-42s %-8s %-14s dirty=%s\n" "$n" "$br" "$head" "$base" "$dirty"
done
```

辅助检查：

```bash
# 最新阶段记录与已合入的提交/分支
tail -n 80 docs/COBDECK-SERVER-PLAN.md

# 是否有正在跑的 Rust 构建
pwsh -NoProfile -Command 'Get-CimInstance Win32_Process | Where-Object { $_.Name -match "cargo|rustc" } | ForEach-Object { "{0} {1} {2}" -f $_.ProcessId, $_.Name, $_.CommandLine }'

# 各 worktree 的 target 最近修改时间（最近几十分钟内有变化 = 活跃）
for d in .worktrees/*/; do [ -d "$d/target" ] && stat -c '%n %y' "$d/target"; done
```

### 分类规则

| 状态 | 处理 |
| --- | --- |
| 干净 + `MERGED` / `PATCH_EQ` | 删除（不在 `protect` 且不是当前/活跃集成 worktree） |
| 干净 + `NO_NEW_COMMITS` | 已无独有提交；确认不是当前波次预建的活跃集成 worktree 后删除，否则保留 |
| `UNMERGED`（有 `+`） | 保留（未合入/补丁不等价） |
| dirty + 分支未合入 | 保留（正在开发） |
| dirty + 分支已合入 | 核对改动是否已在 `REF`/`develop`；全部已有才可强制删除且先征得用户同意（见 2.1） |
| `protect` 指定 / 当前集成 worktree / 主仓库 / 当前目录 | 一律保留 |

另外，长期存在但已合并、干净、`target/` 很久未动的 worktree（如 `libghostty-vt` 这类历史分支）同样按“已完成”处理。

### 2.1 核对 dirty 改动是否已在 develop

`develop` 在分支合入后可能又前进了，所以直接比文件 hash 可能不同；对每个未提交文件：

```bash
git -C .worktrees/<name> diff           # 看具体改了什么
grep -n "<新增的关键行>" <repo-root>/<file>   # 确认关键改动已在 develop 中
git hash-object .worktrees/<name>/<file>
git rev-parse develop:<file>            # 文件完全相同时两者一致
```

全部改动都能在 `develop` 中找到对应内容，才说明是合入后的残留；此时普通 `git worktree remove` 会因 dirty 拒绝，需要 `--force`。**强制删除前必须得到用户明确同意**（自动模式也可能拦截），并说明：改动已在 develop 中，删除不会丢内容。若有任何一处改动不在 `develop`，保留并把差异告诉用户。

## 3. 删除

- 只用 `git worktree remove <path>`，不要手工 `rm -rf`：它会同时清理 `.git/worktrees` 元数据。先不带 `--force` 执行，让 git 的 dirty 检查作为最后一道保险。
- **Windows 上删除很慢**：每个 worktree 的 `target/` 有大量小文件，单个可能要几十秒到几分钟。把批量删除放在后台任务或长超时里跑，顺序执行，不要同时启动多个删除循环。不要对 `.worktrees` 跑 `du` 统计精确大小——它同样会被 `target/` 拖到极慢；用 `df -h /d`（或对应盘符）在清理前后看剩余空间即可。
- 删除后执行 `git worktree prune -v`，再 `git worktree list` 确认只剩主 worktree 与活跃 worktree。
- **本地分支默认保留**：分支 ref 几乎不占空间，且 `docs/COBDECK-SERVER-PLAN.md` 记录了分支名作为来源；用户明确要求时再删除（已 cherry-pick 的分支需要 `git branch -D`，属于破坏性操作，先确认）。

## 4. 汇报

清理结束后用简洁格式报告：

- 删除了哪些 worktree，以及归类依据（已合入 / 补丁等价 / 干净 / 历史合并分支）；
- 保留了哪些、各自原因（未合入的当前波次、dirty、刚创建的集成 worktree 等）；
- 当前 `git worktree list` 剩余情况与所在盘符的剩余空间；
- 本地分支是否保留。

## 禁止事项

- 不删除主仓库 worktree（`git worktree list` 第一行）或当前工作目录。
- 不因 `git branch --merged` 没列出就认定分支未合入（cherry-pick 集成不会出现在里面）。
- 不因 worktree 位于 `.worktrees/` 且“看起来旧”就直接删，必须走完第 1、2 节检查。
- 不未经用户同意使用 `git worktree remove --force`、`git branch -D` 或手工递归删除。
- 不结束任何用户进程（尤其是正在运行的 `cobdeck.exe`）；代理自己就跑在 CobDeck 里。