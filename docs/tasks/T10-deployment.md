# T10 · Docker / systemd / TLS / 备份 / 观测

- **优先级**：P1
- **依赖**：T01/T04 的接口稳定后再做
- **建议并行**：最后
- **主要文件**：`Dockerfile`、`docker-compose.yml`、`deploy/`、`docs/deploy.md`、`README.md`、`server/index.ts`（健康/日志）
- **共享文件**：`server/index.ts`、`server/config.ts`

## 背景

当前部署方式只有：

```bash
pnpm install && pnpm build
HIVE_HOST=127.0.0.1 HIVE_PORT=7420 HIVE_WORKSPACE=/srv/project pnpm start
```

缺少：

- 进程守护（systemd --user / Docker restart）；
- TLS 终止和反向代理示例；
- 状态/快照备份与恢复；
- 健康检查、日志轮转、指标；
- 多主机/多实例边界说明。

## 目标

### 1. 容器镜像

- Debian slim（不要 Alpine，node-pty 编译更麻烦）；
- 构建阶段安装 `python3 make g++`，运行阶段保留 node-pty 所需运行库；
- 非 root 用户；
- `HIVE_STATE_DIR=/data` 作为 volume；
- 健康检查 `GET /api/health`；
- 只监听 `127.0.0.1` 或容器内网；对外由反代。

### 2. systemd

- `deploy/hive-deck.service`（user unit 或 system unit）；
- `Restart=always`、`WorkingDirectory`、`EnvironmentFile`、`StateDirectory`；
- `KillMode=mixed`，让 PTY 子进程退出；
- 日志进 journald。

### 3. TLS / 反代

- `docs/deploy.md` 给 Caddy 和 Nginx 示例；
- WebSocket upgrade 配置；
- 只允许受控来源，保留 token；
- 不建议直接把 7420 暴露公网。

### 4. 备份与恢复

- 需要备份：`state.json`、`token`、`snapshots/`（T01 后）、`settings`；
- 不需要备份：`web/dist`、`node_modules`、`.hive/tmp`；
- 提供 `scripts/backup.sh` / `scripts/restore.sh`（停止服务或快照一致性说明）；
- token 备份要注意权限。

### 5. 观测

- 结构化日志（JSON 可选），不打印 token/终端内容；
- 请求日志：method/path/status/duration/ip（脱敏）；
- 指标先做文本 `/api/metrics` 或简单 Prometheus 文本：
  - 会话数、PTY 数、WS 连接数、内存、uptime；
- 日志轮转交给 journald/Docker，不在应用内做。
- 错误上报可选（Sentry 等），默认关闭。

## 不做

- 不做 Kubernetes operator；
- 不做多租户计费；
- 不内置 TLS 证书管理（交给 Caddy/Nginx/ACME）；
- 不把 Docker socket 挂进容器。

## 验收标准

- [ ] `docker compose up` 能启动，持久化 `/data`，健康检查通过；
- [ ] systemd unit 能在 Linux 上启动/重启/开机自启；
- [ ] Caddy/Nginx 反代下 WebSocket 正常；
- [ ] 备份/恢复脚本能恢复工作区、布局、设置、token；
- [ ] 日志不含 token 和终端输出；
- [ ] 文档说明单实例限制、端口、SSH 隧道；
- [ ] 构建镜像可重复，node-pty 正常 spawn。

## 风险

- Docker 中 node-pty/ConPTY 与宿主终端差异；优先 Linux。
- 备份时 PTY 运行中，state 可能正在写；先 flush 或停机备份。
- 反代超时/缓冲会破坏 WebSocket；文档给出配置。

## 可直接给 Agent 的 Prompt

```text
执行 docs/tasks/T10-deployment.md。
提供 Debian 多阶段 Dockerfile、compose、systemd unit、Caddy/Nginx WebSocket 反代示例、备份/恢复脚本和部署文档。
容器非 root，/data 持久化，健康检查 /api/health；日志不输出 token/终端内容。
先读 server/config.ts/index.ts 和 README 的远程章节；不要改业务逻辑，除非为健康检查/日志必要。
在 Linux 或 WSL 验证镜像构建和容器启动；给出命令与结果。
```
