# T09 · API/E2E 测试与 CI

- **优先级**：P1
- **依赖**：各任务接口；可先搭基础设施
- **建议并行**：贯穿，最后收口
- **主要文件**：`server/*.test.ts`、`tests/`、`package.json`、`playwright.config.*`、CI 配置、`scripts/ci.sh`
- **共享文件**：`package.json`（脚本/依赖）、`server/api.ts`（测试可能暴露问题）

## 背景

当前只有 10 个 Node 单元测试：

- `server/util.test.ts`
- `server/agents.test.ts`

已验证：

- `tsc --noEmit`
- Vite build
- 手工 Playwright（未提交）

缺口：

- 没有 HTTP API 集成测试；
- 没有可重复的浏览器 E2E；
- 没有 CI；
- 测试依赖本机 Edge 路径；
- 没有临时 state/端口隔离，容易污染 `.hive`。

## 目标

1. **API 集成测试**：
   - 用临时目录 `mkdtemp` 作为 `HIVE_STATE_DIR`；
   - 随机端口启动 server（或直接调用 handler）；
   - 覆盖：auth、workspace、session 创建/输入/resize、layout PUT/GET、file read/write、git status（临时仓库）、settings 更新；
   - 测试结束关闭 PTY/server，删除临时目录。
2. **浏览器 E2E**：
   - 把现有手工脚本整理成 `tests/e2e/*.spec.ts`；
   - 使用 Playwright，允许 `HIVE_BROWSER_PATH` 指定 Edge/Chromium，CI 用 `playwright install chromium`；
   - 覆盖：
     - 登录；
     - 新建 shell、分屏；
     - tab/窗格右键菜单、重命名、关闭；
     - 语言切换 + 刷新持久化；
     - 文件打开编辑保存；
     - Git stage/commit（临时 repo）；
   - 每个测试独立 state，不依赖 demo 预设。
3. **CI**：
   - Node 24 + pnpm 11；
   - `pnpm install --frozen-lockfile`；
   - `pnpm typecheck`、`pnpm test`、`pnpm build`；
   - E2E 作为独立 job，允许手动触发/夜间跑；
   - 上传失败截图和日志。
   - 仓库在 Gitee：优先 Gitee Go；同时提供 `scripts/ci.sh` 让 GitHub Actions/GitLab CI 也能复用。
4. **稳定性**：
   - 固定端口范围/随机端口；
   - 等待选择器而不是 `sleep`；
   - 测试超时和重试上限；
   - 不依赖网络和真实 Agent 安装（用 `hive-demo`）。

## 不做

- 不追求 100% 覆盖率；
- 不做视觉回归像素比对（先截图留档）；
- 不测试真实 Claude/Codex 订阅；
- 不把 token 写入 CI 日志。

## 验收标准

- [ ] `pnpm test` 包含 API 集成测试，且在干净机器可跑；
- [ ] `pnpm test:e2e` 可在本机/CI 跑，失败有截图；
- [ ] CI 在 push/PR 上跑 typecheck/test/build；
- [ ] E2E 使用临时 state，不污染开发者 `.hive`；
- [ ] 测试可以并行且端口不冲突；
- [ ] 失败日志能定位到具体步骤；
- [ ] README 增加测试说明。

## 风险

- Windows 上 node-pty/ConPTY 在 CI 可能不稳定；CI 优先 Linux，Windows 作为可选矩阵。
- Playwright 浏览器下载体积大；E2E job 独立缓存。
- 不要为了让测试通过而放宽核心安全校验。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T09-testing-ci.md。
先搭临时 state + 随机端口的 API 测试骨架，再把现有手工 Playwright 流程整理成 e2e；提供 scripts/ci.sh 和 Gitee 可用的 CI 配置。
测试必须使用临时目录、hive-demo，不依赖真实 Agent/网络；失败上传截图。
运行 typecheck/test/build/e2e，说明哪些场景仍未覆盖。
```
