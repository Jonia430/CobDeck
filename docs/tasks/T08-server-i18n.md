# T08 · 服务端错误 i18n、按用户语言

- **优先级**：P1
- **依赖**：无（但 T07 会改 Settings/语言文件）
- **建议并行**：第二波
- **主要文件**：`src/locales/*`、`server/api.ts`、`server/util.ts`、`src/lib/i18n.ts`、`src/lib/api.ts`、`src/store.ts`、`src/components/Settings.tsx`（语言部分）
- **共享文件**：`server/api.ts`（错误格式）、`Settings.tsx`（与 T07 协调）

## 背景

当前 i18n 只覆盖客户端 UI：

- `src/locales/zh-CN.ts` / `en-US.ts`；
- key 是中文源字符串；
- 语言设置在服务端全局保存；
- 服务端错误仍返回中文（`HttpError` 的 `message`），英文界面下会出现中文 toast/错误。

同时没有多用户，所谓「按用户语言」只能是**按客户端**：每个浏览器带自己的语言偏好。

## 目标

1. **错误码 + 参数化消息**：
   - 服务端错误返回 `{ code, params?, message }`；
   - 客户端优先用 `code` 查本地词典，查不到再用服务端 `message`；
   - 不再要求服务端返回完整自然语言。
2. **共享词典**：
   - 把语言 key/值从 `src/locales` 移到 `shared/locales/`（或 JSON），客户端和服务端都能 import；
   - 保留 `t()` 兼容层，避免全量改组件；
   - key 从中文源字符串迁移到稳定语义 key（可渐进）。
3. **语言协商**：
   - 客户端请求带 `Accept-Language` 或 `x-hive-language`；
   - 服务端只用于错误消息/日志，不改变全局 Settings；
   - 不支持的语言回退 `zh-CN`。
4. **语言设置语义**：
   - 明确「默认语言」是服务端全局设置；
   - 每个浏览器可在 Settings 覆盖（localStorage），登录后以客户端选择优先；
   - 或保持全局，但文档写清楚；至少错误消息跟随客户端。
5. **可访问性与 RTL 准备**：
   - 布局尽量用 logical properties（`margin-inline` 等）；
   - 为未来 `ar` / `he` 留 `dir` 切换入口，不要求本次实现完整 RTL。
6. **翻译工作流**：
   - 新语言文件自动发现；
   - 缺失 key 回退中文；
   - 加一个脚本检查 en-US 与 zh-CN key 差集，CI 可选。

## 不做

- 不做完整账号/每用户服务端 profile；
- 不做机器翻译；
- 不翻译 Agent 自己输出到终端的内容；
- 不翻译 Git 原始输出（只翻译 UI 外壳/错误）。

## 验收标准

- [x] 英文界面下，错误 token、缺工作区、文件不存在、Git 失败等 toast 是英文；
- [x] 中文界面仍显示中文；
- [x] 未翻译 key 回退中文，不显示 key 本身；
- [x] 服务端日志不包含用户输入的大段敏感内容；
- [x] 语言设置刷新后保持；
- [x] 新增一个 locale 文件后重新构建可被自动发现；
- [x] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 实现说明（已完成）

- 语言文件从 `src/locales/` 移到 `shared/locales/`：`types.ts` 定义 `LocaleFile`（`messages` + `errors` + `meta.dir`），客户端 `import.meta.glob`、服务端启动时 `discoverLocales()` 扫描目录，新语言不需要改代码。
- `HttpError` 增加 `params`，响应统一为 `{ code, params?, error }`；`sendError(res, err, language)` 用共享 `errors` 字典生成回退消息，未知错误不再回传原始 message，日志只保留截断后的 stack。
- `server/i18n.ts`：`x-hive-language` 显式优先，其次解析 `Accept-Language` 的 q 值，按主语言匹配，未支持语言回退 `zh-CN`；`errorMessage()` 在目标语言缺 code 时回退中文，最后才用服务端原始 message。
- 客户端 `api.ts` 每次请求带 `x-hive-language` + `Accept-Language`；`ApiError` 解析 `code/params`，优先用本地 `translateError()`，查不到才用服务端 `error`。
- 语言语义：按浏览器存 localStorage 并同步服务器默认；`serverLanguage` / `languageOverride` 分开保存，Settings 可「跟随服务器默认」；`html.lang` 与 `html.dir` 随语言更新。
- 错误码已覆盖 token/限流/路径/工作区/文件/Git/布局/搜索/Agent/WS；Git 失败通过 `params.detail` 保留原始 stderr（不翻译）。
- `scripts/check-locales.ts`（`pnpm locales:check`）扫描源码 `t('…')` 报告 en-US 缺失 key，并检查两种语言的错误码差集；`--strict` 可用于 CI。
- 测试：`server/i18n.test.ts`（协商、回退、参数替换、sendError 序列化、运行时注册语言）、`shared/locales/locales.test.ts`（错误码对齐、模板格式）。手工验证：英文界面 BAD_REGEX 显示英文、中文恢复、刷新保持、新增 ja-JP 文件后构建与服务端启动均可发现。

## 测试

- `server/util.test.ts`：错误码映射、参数替换、未知语言回退。
- Playwright：英文模式下触发 404/401，检查 toast 文本不是中文。
- 脚本：`zh-CN` 与 `en-US` key 差集（允许 en 缺失但报告）。

## 风险

- 迁移 key 会触碰大量组件；先做错误码/共享词典，再逐步迁移 UI。
- `Accept-Language` 可能被代理改写；以显式 `x-hive-language` 优先。
- 不要因为 i18n 改动破坏现有 `t('中文')` 调用。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T08-server-i18n.md。
当前 UI 已支持 zh/en，但服务端错误只有中文；先做错误码 + 参数 + 客户端本地翻译，再做共享词典和 Accept-Language/x-hive-language 协商。
保持现有 t('中文源 key') 兼容，不要一次性重写所有组件；未翻译 key 回退中文。
补测试，运行 typecheck/test/build；不要做账号系统或机器翻译。
```
