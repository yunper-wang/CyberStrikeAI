# 测试指南

[English](../en-US/testing.md)

CyberStrikeAI 的自动化测试以 Rust workspace 为主，前端和容器配置单独验证。

## 必跑检查

```bash
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cd ..
bash -n run.sh upgrade.sh
docker compose config --quiet
```

单个 crate：

```bash
cargo test --locked -p csai-server
cargo test --locked -p agent-runtime
cargo test --locked -p agent-tool-recipes
```

## 测试分层

- `agent-core`：消息、Run 类型与序列化。
- `agent-provider`：SSE 解析、工具调用拼接、图片输入、重试与故障切换。
- `agent-tools`：注册表、审批策略、Schema 校验、执行回执与恢复。
- `agent-runtime`：工具循环、取消、steering、压缩、虚拟工具、子代理、Workflow。
- `agent-tool-recipes`：仓库配方加载、参数构造、超时、取消与退出码。
- `agent-host`：stdio 与 HTTP 生命周期。
- `csai-server`：真实 SQLite、路由、认证、RBAC、业务 API 与重启恢复。

服务级测试集中在 `rust/crates/csai-server/tests/server_api.rs`，覆盖认证、项目、资产、漏洞、工作区、C2、WebShell、机器人、Plugin Hub、备份与 Runtime。

## 高风险回归

修改以下区域时必须覆盖权限、失败和恢复路径：

- HITL：批准、拒绝、超时、取消与幂等。
- 工具执行：Schema 拒绝、非零退出码、超时、截断、回执恢复与禁止重放。
- Run：幂等键冲突、服务重启、未完成状态转 `interrupted`、事件回放。
- C2：鉴权、身份绑定、加密载荷、任务领取、文件上传下载与优雅停止。
- WebShell：编码、命令执行、文件操作与资源权限。
- 机器人：验签、重放窗口、AES 解密与权限隔离。
- Plugin Hub：路径穿越、Embed 会话持久化、代理鉴权与操作幂等。
- 备份：加密、清单校验、路径拒绝、SQLite 一致性与恢复前检查。

## 前端

```bash
npm ci --prefix web/frontend
npm run --prefix web/frontend build
node --test web/frontend/tests/*.test.mjs
npm run --prefix web/frontend test:ui -- --reporter=line
```

前端浏览器测试需要先安装 Chromium：

```bash
cd web/frontend
npx playwright install chromium
```

## 容器

```bash
bash -n docker/entrypoint.sh
bash -n docker/healthcheck.sh
docker compose config --quiet
docker compose build
```

容器改动要额外验证健康检查、配置初始化、数据卷权限和优雅停止。

## 测试数据与产物

- 测试使用临时目录和临时 SQLite 数据库，不写入真实 `data/`。
- 不提交测试生成的数据库、上传文件、日志或 API Key。
- 测试完成后删除 `rust/target/debug`，不要把 debug 编译产物误提交。
- Release 构建使用 `--release --locked`，并与锁文件保持一致。

## 故障定位

先运行最窄的失败测试，确认输入、数据库迁移和异步时序，再扩大到 crate 与 workspace。不要通过忽略测试或扩大超时掩盖资源泄漏、死锁和状态机错误。
