# T07 · Agent 注册表、包装器、版本探测

- **优先级**：P1
- **依赖**：T08 的错误格式建议；无硬依赖
- **建议并行**：第二波（会改 `server/agents.ts`、`Settings.tsx`、`shared/types.ts`）
- **主要文件**：`server/agents.ts`、`server/state.ts`、`shared/types.ts`、`src/components/Settings.tsx`、`src/components/Sidebar.tsx`、`src/locales/en-US.ts`
- **共享文件**：`Settings.tsx`、`shared/types.ts`

## 背景

当前 Agent 发现是：

- 静态 `AGENT_CATALOG`（Claude Code、Codex、Aider、Gemini、OpenCode、Crush、Cursor、Amp、Goose、Qwen、hive-demo）；
- 扫描 PATH、`~/.local/bin`、`%APPDATA%\npm`、项目 `bin/`；
- 命令回车后用别名匹配；
- Settings 可禁用已安装 Agent；
- 版本探测调用 `--version`，1.8s 超时。

问题：

- 新 Agent 必须改代码重新构建；
- 自定义包装脚本/私有 CLI 无法注册；
- 无法配置启动参数、环境变量、图标、颜色；
- 版本探测不稳定，且没有健康状态；
- 识别只到命令级。

## 目标

1. **可持久化的 Agent 注册表**：
   - `AppSettings.agents?: AgentDefinition[]` 或独立 `agents.json`；
   - 字段：`id`、`name`、`bin`、`aliases[]`、`args[]`、`env{}`、`description`、`color`、`icon`、`enabled`、`workspaceId?`；
   - 兼容内置 catalog：内置作为默认，用户定义覆盖同 id。
2. **Settings UI**：
   - 新增「添加自定义 Agent」表单；
   - 可编辑/删除用户 Agent；
   - 内置 Agent 只允许启用/禁用；
   - 显示检测到的可执行路径和版本；探测失败显示「未检测到」而不是空白。
3. **启动与识别**：
   - 命令别名匹配支持用户定义；
   - 可选 `launch` 模板（例如 `npx -y @scope/agent`），但服务端只做 argv 拆分，不执行 shell；
   - 自定义 env 在 PTY 环境中注入。
4. **健康检查**：
   - 可手动刷新路径/版本；
   - 缓存 5 分钟，失败不阻塞 UI；
   - 不因为一次探测超时就把 Agent 标成不可用。
5. **可选**：包装器脚本发 OSC 7501 的示例，放在 `scripts/`，不作为强依赖。

## 不做

- 不做 Agent 商店/远端下载；
- 不做模型 API key 管理（交给 Agent 自己的配置/环境变量）；
- 不做 token 用量/成本统计（PTY 层拿不到）；
- 不自动安装 Agent。

## 验收标准

- [ ] 能添加一个自定义 Agent（name/bin/alias/color），保存后 Settings 和侧栏出现；
- [ ] 在终端输入自定义 alias，会话自动识别并改名为该 Agent；
- [ ] 重启服务端后自定义 Agent 仍在；
- [ ] 用户定义可覆盖内置同 id 的展示名/颜色/别名；
- [ ] 禁用后命令不再识别；
- [ ] 探测失败显示明确状态，不阻塞页面；
- [ ] 旧 `disabledAgents` 设置可迁移/兼容；
- [ ] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 测试

- `server/agents.test.ts`：自定义 alias、覆盖内置、禁用、env、非法 argv。
- 手动：建一个 `bin/my-agent` 脚本，注册为 Agent，输入命令验证标记和自动命名。
- 迁移：载入旧 state（只有 disabledAgents）不崩。

## 风险

- 自定义 env 可能泄露密钥；Settings 只显示 key，不回显 value。
- 用户输入 `launch` 不能拼 shell；只允许数组/安全 tokenizer。
- 与 T08 同时改 Settings/语言文件，合并时注意组件拆分。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T07-agent-platform.md。
先读 server/agents.ts、state.ts、Settings.tsx 和 shared/types.ts。
把静态 catalog 扩展为可持久化用户注册表，保留内置默认和 disabledAgents 兼容；支持 aliases、env、颜色、版本/路径健康状态。
Settings 中增加自定义 Agent 表单和禁用开关；启动只走 argv，不执行 shell。
补测试，运行 typecheck/test/build；不要实现自动安装或 API key 管理。
```
