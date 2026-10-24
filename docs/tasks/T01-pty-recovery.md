# T01 · PTY 快照持久化与 crash recovery

- **优先级**：P0
- **依赖**：无
- **建议并行**：第一波，Agent A
- **主要文件**：`server/sessions.ts`、`server/state.ts`、`server/api.ts`（会话段）、`src/components/TerminalPane.tsx`、`src/store.ts`
- **共享文件**：`server/api.ts`（只动 session 路由，不要重排全文件）

## 背景

现在服务端重启后，`SessionManager` 从 JSON state 重建会话元信息，但 PTY 已经结束，会话显示为 `exited`，终端画面丢失。布局、名称、cwd、命令仍然保留，可以手动「重新启动」。

真正的进程复活需要外部 supervisor 或持久化 shell，当前架构做不到；但可以做到：

- 重启后恢复最后一段终端画面；
- 明确区分「进程仍活着」和「只剩快照」；
- 让用户知道恢复的是历史，不是运行中的进程；
- 避免把巨大快照无限写入 state。

## 目标

1. 每个会话定期把 **序列化后的终端快照**（ANSI，含 scrollback 上限）持久化到状态目录，而不是只放在内存 ring。
2. 服务端重启后，`Session` 用持久化快照初始化 headless terminal，客户端重连能看到最后一帧，并显示「已恢复历史画面，进程已结束」。
3. 快照写入有上限、原子写入、可清理：
   - 每会话最多 2 MB（或更小，可配置）；
   - 最多保留最近 N 个会话的快照；
   - 删除会话时删除对应文件。
4. 提供手动「重启命令」后清除旧快照/重新开始。
5. 增加单元测试：快照 round-trip、截断、损坏文件回退。

## 不做

- 不做进程复活 / PTY 迁移；
- 不引入数据库；
- 不改变布局 JSON 的语义；
- 不把完整 scrollback 永久写进主 `state.json`（避免 state 膨胀）。

## 建议实现

- 在 `PersistedSession` 增加可选 `snapshotFile?: string` 或 `snapshot?: string`；更推荐独立文件：
  ```
  .hive/snapshots/<sessionId>.ansi
  ```
- `Session` 每 1–2 秒或输出空闲 500ms 时序列化；不要每个 chunk 都写盘。
- 写入临时文件 + rename 原子替换；捕获错误只记录日志，不影响 PTY。
- 加载时如果快照文件存在但损坏，回退为空终端，并在 meta 中标记 `recovered: true` / `recovery: 'snapshot'`。
- 客户端在 `pane-exit` 覆盖层显示「历史画面已恢复，进程在服务器重启时结束」。
- 清理策略：启动时扫描 snapshots，删除不存在会话对应的文件；限制总大小。

## 验收标准

- [ ] 运行 `hive-demo` 产生输出后 kill 服务端，重启，打开会话能看到最后画面而不是空白。
- [ ] 快照超过上限时只保留尾部，不导致服务端 OOM。
- [ ] 删除会话后快照文件被删除。
- [ ] 重启命令后旧画面清除，新 PTY 正常输出。
- [ ] 损坏/截断的快照文件不会让服务端启动失败。
- [ ] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 验证步骤

1. 启服务，seed demo，等 demo 输出。
2. 记录会话画面。
3. 停止服务端（不是关闭浏览器）。
4. 重新启动，打开同一 URL。
5. 确认画面恢复、状态显示 exited/offline、重启按钮可用。
6. 点击重启，确认新 PTY 正常。

## 风险

- 快照包含终端里的敏感输出；状态目录权限要保持仅当前用户可读。
- 大输出/无限流会导致频繁序列化；用节流和大小上限。
- 不要在主线程同步写大文件；用异步写并合并。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T01-pty-recovery.md。
目标是服务端重启后恢复终端历史快照，而不是复活 PTY 进程。
先读 server/sessions.ts、server/state.ts、server/api.ts 的会话路由和 src/components/TerminalPane.tsx。
快照独立存文件、原子写、有大小上限和清理；不要改布局 JSON 语义。
完成后补 node:test，运行 typecheck/test/build，并给出 kill/restart 的手动验证记录。
```
