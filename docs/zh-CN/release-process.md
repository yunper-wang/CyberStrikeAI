# 发布流程

[English](../en-US/release-process.md)

本文用于维护者发布、升级和回滚 CyberStrikeAI。

## 版本准备

- 更新 `README.md`、`README_CN.md` 与 `docs/`。
- 同步 `config.example.yaml` 的新字段。
- 确认 OpenAPI 与中英文前端文案一致。
- 高风险模块准备安全说明和升级注意事项。
- 检查工作区不包含密钥、数据库、日志或 debug 构建产物。

## 构建与测试

```bash
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --release --locked -p csai-server
cd ..
bash -n run.sh upgrade.sh
docker compose config --quiet
```

需要独立宿主时再构建 `agent-host`：

```bash
bash scripts/build-rust-runtime.sh
```

前端改动运行：

```bash
npm ci --prefix web/frontend
npm run --prefix web/frontend build
node --test web/frontend/tests/*.test.mjs
```

## 发布包

至少包含：

- `csai-server` 或通过 `run.sh` 构建的源码与锁文件
- `config.example.yaml`
- `web/static/`
- `tools/`、`roles/`、`skills/`、`agents/`、`knowledge_base/`
- `docker/`、`Dockerfile`、`docker-compose.yml`
- `docs/`、`README.md`、`README_CN.md`、`LICENSE`

不要包含本地 `data/`、真实 `config.yaml`、密钥、上传附件、日志或 `rust/target/debug`。

## 升级检查

升级前：

1. 停止服务。
2. 备份 `config.yaml`、`data/` 与自定义资源。
3. 记录当前版本和启动方式。

升级后：

1. 启动服务并检查健康接口。
2. 登录、模型测试和流式对话。
3. 工具列表与 YAML 配方执行。
4. 知识库、外部 MCP、批量任务和深度测评。
5. C2/WebShell/Terminal 的启用状态与权限。
6. 检查日志、审计和 Run 持久化状态。

## 回滚

Git 安装可使用：

```bash
./upgrade.sh --rollback
```

也可以手动同时恢复旧代码/二进制、`config.yaml` 与 `data/`。如果新版本修改了数据库结构，只替换二进制不足以回滚。

## 风险分级

| 改动 | 风险 | 必测 |
| --- | --- | --- |
| 文档、图片 | 低 | 链接和渲染 |
| 前端页面 | 中 | 登录、页面状态、API 错误 |
| HTTP API | 中 | OpenAPI、权限、错误码 |
| Runtime/Provider | 高 | 流式、工具、审批、取消、重试 |
| 工具配方 | 高 | 参数构造、超时、退出码、取消 |
| 配置/数据库 | 高 | 旧数据兼容、幂等迁移、备份恢复 |
| C2/WebShell/Terminal | 极高 | 授权环境、审计、权限和禁用开关 |

## 兼容策略

- 新配置字段必须有安全默认值，旧配置仍可启动。
- SQLite 迁移必须可重复执行，不破坏旧数据。
- 运行级事件与工具回执保持向后可读。
- 高风险能力默认关闭，升级说明明确变更。
