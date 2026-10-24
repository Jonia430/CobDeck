# T04 · token 硬化、限流、安全头

- **优先级**：P0
- **依赖**：无
- **建议并行**：第一波，Agent D
- **主要文件**：`server/api.ts`（认证/中间件段）、`server/state.ts`、`server/config.ts`、`server/index.ts`、`server/events.ts`
- **共享文件**：`server/api.ts`（不要重排路由段）

## 背景

当前认证模型：

- 单 token，保存在状态目录 `token` 文件，首次启动随机生成；
- HTTP 用 `Authorization: Bearer` 或 `x-hive-token`；
- `timingSafeEqual` 比较；
- `/api/auth` 有按 IP 的 30 次/分钟限流；
- WebSocket 也要 token；
- token 等同于全部权限，没有账号体系。

这比裸奔好，但还不适合直接暴露公网。

## 目标

在**不引入完整账号系统**的前提下做一层实用硬化：

1. **token 不以明文写日志**：所有错误/审计输出脱敏。
2. **token 轮换**：
   - 设置里增加「轮换 token」；
   - 旧 token 立即失效；
   - 前端拿到新 token 后更新 localStorage，并提示其他设备需要重新登录。
3. **Origin / Host 校验**：
   - 对非本机监听，校验 `Origin`/`Host` 是否在白名单；
   - WebSocket 升级同样校验，防跨站劫持。
4. **安全响应头**：
   - `X-Content-Type-Options: nosniff`
   - `Referrer-Policy: no-referrer`
   - 合理的 `Content-Security-Policy`（Vite 生产产物；先 report-only 也可以）
   - `Cache-Control: no-store` 用于 API/auth。
5. **限流细化**：
   - `/api/auth` 保持严格；
   - 其他写操作加宽松限流（例如每 IP 120 次/分钟）；
   - 反向代理场景可配置 `HIVE_TRUST_PROXY=1` 读取 `X-Forwarded-For`，默认不信任。
6. **审计日志**：
   - 记录认证失败、token 轮换、敏感文件删除（T02 后）、Git 远端操作（T03 后）；
   - 不记录 token 明文。
7. **状态文件权限**：
   - Unix 上 `chmod 600` token/state；
   - Windows 提示 ACL 风险。
8. **可选**：只读 token，用于分享观察权限（不控制输入），但默认关闭。

## 不做

- 不做用户名/密码、OAuth、多租户；
- 不做 TLS 终止（交给反向代理，见 T10）；
- 不做 IP 封禁的持久化。

## 验收标准

- [ ] 轮换 token 后旧 token 的 HTTP 和 WS 都立即 401；
- [ ] 认证失败日志不包含 token；
- [ ] 非白名单 Origin 的浏览器请求被拒绝（可配置白名单）；
- [ ] 安全头出现在 API 和静态响应；
- [ ] 代理头默认不被信任，显式开启才生效；
- [ ] token 文件权限在 Unix 为 600；
- [ ] 现有登录流程、快捷键、语言、布局无回归；
- [ ] `pnpm typecheck`、`pnpm test`、`pnpm build` 通过。

## 测试

- 单元：token 轮换、脱敏、Origin 判断、限流窗口。
- 集成：错误 token 连续请求触发 429；正确 token 可恢复；WS 带旧 token 被拒。
- 手动：轮换后当前页需要重新登录，其他浏览器立即失效。

## 风险

- CSP 可能挡住内联样式/worker；先 report-only 并检查控制台。
- 轮换 token 会让所有客户端掉线，必须二次确认。
- 代理头处理错误会导致所有人共享同一个限流桶。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T04-auth-hardening.md。
当前已有 timingSafeEqual、/api/auth 30 次/分钟限流、HTTP+WS token 校验；不要重复造轮子。
重点做：token 轮换、日志脱敏、Origin/Host 校验、安全头、写操作限流、代理信任开关、Unix 文件权限、审计日志。
不要引入账号系统，不要做 TLS 终止。
补测试并运行 typecheck/test/build，给出手动轮换/旧 token 失效/WS 拒绝的验证记录。
```
