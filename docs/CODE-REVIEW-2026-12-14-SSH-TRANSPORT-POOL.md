# SSH Transport Pool 与按需终端恢复问题报告（2026-12-14）

> 初始审查基线：`07658ad`
>
> 第二次复核范围：当前未提交的 transport pool、按需终端恢复、100-terminal
> 回归、真实 SSH 回归及相关文档。
>
> 状态：**仍未通过最终验收**。原报告 26 项中 15 项已关闭，11 项仍存在或仅
> 部分修复；另外，`shutdown` 的修复引入了 1 个 SFTP 锁顺序反转风险。

## 1. 复核结论

“已认证 transport 优先复用，容量不足再扩展”的方向成立。当前实现已经能
在单主机上正确分布 100 个 shell，并覆盖并发扩容、瞬时 `ResourceShortage`、
`MaxSessions=1`、通道总预算和 `shutdown` 后拒绝新通道等核心路径。

但是当前版本仍不建议提交：

- transport 断链后，宿主状态和 deferred 占位符仍没有真正感知链路死亡，
  重试可能继续使用同一个已失效的 `SshControl`。
- 首条 link 超时时，后续 link 虽在循环中被访问，但共用的 caller deadline
  可能已经被第一条 link 耗尽，且超时 link 不会被标为不健康。
- 空闲/溢出 transport 没有收缩、总量策略或认证退避。
- “按需恢复”测试仍未经过实际 UI 激活路径，真实 100-terminal 测试也仍
  直接打开全部 shell。
- `shutdown()` 与 SFTP 缓存存在锁顺序反转，可能互相等待。
- `ARCHITECTURE.md` 第 174 行仍未拆分。

已关闭的 15 项：

- 功能：`#1`、`#2`、`#3`
- Transport pool：`#5`、`#6`、`#8`、`#9`、`#11`、`#12`、原 `#14` 竞态
- 验证：`#19`
- 文档：`#22`、`#23`、`#24`、`#25`

仍存在或部分修复的 11 项：

- 功能：`#4`
- Transport pool：`#7`、`#10`、`#13`
- 验证：`#15`、`#16`、`#17`、`#18`、`#20`、`#21`
- 文档：`#26`

## 2. 功能问题

| # | 当前状态 | 位置 | 复核结果 | 剩余动作 |
|--- |--- |--- |--- |--- |
| 1 | 已关闭 | `apps/desktop/locales/ui.yml:2-7`、`apps/desktop/src/pane_dock.rs:983` | “点击连接”和离线提示已加入 i18n；`locales_cover_every_ui_string` 已通过 | 无 |
| 2 | 已关闭 | `apps/desktop/src/app.rs:14108-14119` | deferred placeholder 优先使用保存的 `PaneRecord.title` | 无 |
| 3 | 已关闭 | `apps/desktop/src/pane_dock.rs:963-978`、`apps/desktop/src/app.rs:14185-14200` | 鼠标左键以及 Enter/Space 均调用统一的 `dock_pane_activate` | 无 |
| 4 | 部分修复 | `apps/desktop/src/app.rs:3943-3961`、`14124-14200`、`apps/desktop/src/terminal_pane.rs:424-433,999-1004` | 已增加离线文案和失败/重试 UI，但在线状态仍看 `self.remote.is_some()`。真实 transport 断开不会清空 `self.remote`，点击后仍会消费 deferred record 并使用同一个已失效的 `SshControl`；重试不会重新调用 `open_host()` | 用 `control.is_connected()` 判断在线状态；断链时保留 deferred record，并提供真正的宿主重连入口 |

## 3. Transport Pool 问题

| # | 当前状态 | 位置 | 复核结果 | 剩余动作 |
|--- |--- |--- |--- |--- |
| 5 | 已关闭 | `crates/cob-ssh/src/lib.rs:637-674` | `open_overflow_channel()` 在 grow lock 内重新扫描全部 link 后才决定认证新 transport | 无 |
| 6 | 已关闭 | `crates/cob-ssh/src/lib.rs:581-623` | `ResourceShortage` 只触发延迟重试，不再永久置为该 link 的 session limit；对应 E2E 已通过 | 无 |
| 7 | 仍存在 | `crates/cob-ssh/src/lib.rs:517-522`、`apps/desktop/src/app.rs:3943-3961` | `is_connected()` 仍只表示“至少一条 link 存活”，桌面宿主也仍主要按 `remote.is_some()` 显示已连接，无法表达部分故障或全部 link 已死但未清理状态 | 暴露 `Healthy / Degraded / Down`，并让宿主状态使用实际链路状态 |
| 8 | 已关闭 | `crates/cob-ssh/src/lib.rs:363,1130-1173` | SFTP 缓存已绑定具体 `Arc<SshLink>`，所属 link 不存活时会丢弃并重建缓存 | 仍需补 `#20` 的回归测试 |
| 9 | 已关闭 | `crates/cob-ssh/src/lib.rs:561-595` | 第一条 link 返回容量或通道错误后会继续扫描后续 link；最后一个错误才返回 | 无 |
| 10 | 部分修复 | `crates/cob-ssh/src/lib.rs:40,475-486,561-595` | 循环会尝试后续 link，但超时 link 不会被标记为不健康；所有尝试共用调用方 deadline。control/SFTP 的 10 秒 deadline 可被第一条半开 link 全部耗尽，后续健康 link 实际无法成功 | 对单个 link 使用受限探测超时，超时后标记不健康并优先尝试其他 link |
| 11 | 已关闭 | `crates/cob-ssh/src/lib.rs:414-435,566-571` | shell 容量同时检查 shell 分类 permit 和 total permit；对应单元测试已通过 | 无 |
| 12 | 已关闭 | `crates/cob-ssh/src/lib.rs:597-614` | 服务端报告 session limit 时，shell、SFTP、control 都可走 overflow transport；`MaxSessions=1` 测试已通过 | 无 |
| 13 | 部分修复 | `crates/cob-ssh/src/lib.rs:524-540,637-721` | 已清理死亡 link，但不再承载 channel 的存活 transport 永不收缩，也没有 transport 总量策略或认证退避 | 增加空闲收缩、可配置上限或限流，以及认证失败退避 |
| 14 | 原竞态已关闭，新增风险 | `crates/cob-ssh/src/lib.rs:350-353,547,643,688,704,1180-1193` | `lifecycle` 读写锁和 `closed` 复查已封住“shutdown 完成后仍返回新 channel”的竞态；但新增了 SFTP/shutdown 锁顺序反转风险，见第 6 节 | 修正锁顺序或避免持有 SFTP 缓存锁进行生命周期加锁 |

## 4. 验证缺口

| # | 当前状态 | 位置 | 复核结果 | 剩余动作 |
|--- |--- |--- |--- |--- |
| 15 | 仍存在 | `crates/cob-ssh/tests/ssh_e2e.rs:388-402` | 名称为 `on_demand` 的辅助函数仍先顺序调用 `open_shell()` 100 次再检查终端 | 改由真实 deferred 激活路径验证：未激活不建 shell，激活一个只建一个 |
| 16 | 仍存在 | `crates/cob-ssh/tests/real_ssh_regression.rs:45-56` | 真实主机回归仍立即打开全部 100 个 shell | 与 deferred UI/应用状态测试分开描述，避免把它当作按需恢复证明 |
| 17 | 仍存在 | `apps/desktop/src/app.rs:12238-12267` | 新测试只验证 `should_defer_remote_terminal` 和 `take_deferred_remote_terminal` 的记录计数，没有驱动 `DeckApp` 点击或断言只创建一条 shell | 增加应用状态级激活测试 |
| 18 | 仍存在 | `apps/desktop/src/pane_dock.rs:1779-1801` | 仅测试 `PaneDockContent::same_entity()` 的标题/在线状态变化，没有覆盖键盘激活、实际标题来源和失败后重连 | 增加 Enter/Space 激活与失败状态测试 |
| 19 | 已关闭 | `crates/cob-ssh/tests/ssh_e2e.rs:561-568,782-790` | 已断言 100 个 shell 使用 13 条 transport，且每条连接峰值通道数不超过 10 | 无 |
| 20 | 仍存在 | `crates/cob-ssh/tests/` | 代码已绑定 SFTP 缓存到 link，但没有“所属 link 死亡后旧 subsystem 失效并重建”的测试 | 增加部分 link 故障下的 SFTP 缓存回归测试 |
| 21 | 部分修复 | `crates/cob-ssh/tests/ssh_e2e.rs:607-677` | `MaxSessions=1` 的拒绝与扩池路径已覆盖；仍没有“第一条 link 出错后由第二条健康 link 成功承接”的 fallback 测试 | 增加首条 link 失败、后续 link 成功的 E2E |

## 5. 文档问题

| # | 当前状态 | 位置 | 复核结果 | 剩余动作 |
|--- |--- |--- |--- |--- |
| 22 | 已关闭 | `_bmad-output/plan-ssh-shared-probe-channel-budget.md:44,64,101` | 已统一为 shell 8、overflow transport 和当前测试/Fan-out 结果 | 无 |
| 23 | 已关闭 | `docs/PRODUCT.md:87-88` | 已改为窗口级 transport pool、按需 deferred 终端 | 无 |
| 24 | 已关闭 | `docs/ARCHITECTURE.md:175-177` | 已统一为多 transport pool，不再写成所有 pane 共用同一条连接 | 无 |
| 25 | 已关闭 | `docs/SSH-CONNECTION-REUSE.md:194-195,240` | 已删除“已实现池但阶段 4 再做池”的直接矛盾 | 无 |
| 26 | 仍存在 | `docs/ARCHITECTURE.md:174` | Deferred activation、cwd 探测和后台 workspace 规则仍挤在一个长句中 | 拆成恢复规则和启动目录规则 |

## 6. 新发现的风险

`shutdown()` 与 SFTP 缓存存在锁顺序反转：

1. `sftp()` 持有 `ControlInner.sftp` 缓存锁，然后调用 `open_session_at()`；
2. `open_session_at()` 首先等待 `ControlInner.lifecycle.read()`；
3. `shutdown()` 先获取 `ControlInner.lifecycle.write()`，再等待 `ControlInner.sftp` 缓存锁。

如果 shutdown 在空缓存 SFTP 初始化获取 read guard 之前取得 write guard，两者
会互相等待：SFTP 路径等 read guard，shutdown 等 SFTP 缓存锁。

建议不要在持有 SFTP 缓存锁期间获取 lifecycle 锁；或者统一锁顺序，并采用
“先加锁、再二次检查缓存”的方式避免重复握手。

## 7. 本次验证结果

| 命令 | 结果 |
|--- |--- |
| `cargo test -p cob-ssh` | 20 个单元测试、9 个 SSH E2E 全部通过；3 个 csh-wrapper、1 个 remote-probe 和 1 个 real-SSH 测试保持 ignored |
| `cargo test -p cobdeck` | 186 通过、1 失败 |
| `locales_cover_every_ui_string` | 通过，“点击连接”缺失已关闭 |
| `deferred_restore_tests`、`deferred_placeholder_repaints_when_its_title_or_connection_state_changes` | 通过 |
| 既有失败 | `diff_pane::dragging_a_diff_selection_past_the_right_edge_scrolls_and_extends`：Windows 临时目录 `PermissionDenied` |
| 真实 SSH 100-terminal 回归 | 本轮未重跑；按代码检查仍直接打开全部 pane，不能证明 deferred UI 行为 |

当前 `ssh_e2e` 证明的是：

> 已有 transport 可以在预算内复用，并在需要时扩展到多条 transport，承载
> 100 个顺序创建的 shell。

它仍未证明：

> 恢复 100 个历史 pane 时，默认只显示占位，用户激活哪个 pane 才启动哪个
> shell；并且链路失效后可以从占位状态真正重连宿主。

## 8. 剩余验收顺序

1. 让宿主和 deferred 占位符依据真实 `SshControl` 状态判断在线，并打通失效
   `SshControl` 的宿主重连入口。
2. 修复第一条 link 超时耗尽整个 deadline 的问题，并保证超时 link 不会被
   后续操作反复优先尝试。
3. 修复 `shutdown()` 与 SFTP 缓存的锁顺序反转。
4. 增加真正的应用状态级按需恢复测试，以及 SFTP 缓存失效、后续 link
   fallback 和首条 link 超时测试。
5. 增加空闲 transport 收缩、总量策略和认证退避。
6. 拆分 `docs/ARCHITECTURE.md:174` 的长句并同步最终验收状态。
