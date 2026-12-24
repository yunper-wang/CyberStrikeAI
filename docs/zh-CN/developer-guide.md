# 开发者指南

[English](../en-US/developer-guide.md)

CyberStrikeAI 当前是纯 Rust 后端与 Agent Runtime，前端使用 React + Semi Design。旧版运行代码已删除。

## 项目结构

```text
rust/
  crates/
    agent-core/          消息、模型、工具与 Run 类型
    agent-provider/      DeepSeek / OpenAI / Anthropic / Echo Provider
    agent-tools/         工具注册、HITL、Schema 校验与执行回执
    agent-session/       内存与 JSONL 会话存储
    agent-runtime/       状态机、压缩、虚拟工具、子代理与 Workflow
    agent-builtin-tools/ 工作区受限文件、检索、Shell 与 HTTP 工具
    agent-tool-recipes/  YAML 本地安全工具配方
    agent-host/          stdio JSONL 与 HTTP 宿主
    csai-server/         产品 HTTP 服务、业务 API 与 SQLite 数据层
  Cargo.toml
web/
  frontend/              React 源码
  static/                已构建静态资源
tools/                   本地工具 YAML 配方
```

## 本地启动

```bash
cp config.example.yaml config.yaml
bash run.sh --http
```

也可以直接运行：

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p csai-server -- --config config.yaml --http
```

`run.sh` 会检查 Rust、构建 release 二进制、准备 Python 工具环境并启动 `csai-server`。`--https` 为默认行为，`--http` 强制明文 HTTP，`--reset-admin-password` 重置管理员密码。`--engine go` 已删除。

## 请求与业务模块

路由集中在 `rust/crates/csai-server/src/server.rs`，各领域按能力拆分为独立模块：

- 认证与权限：`auth.rs`、`rbac.rs`
- 业务与 Runtime：`server.rs`、`runtime.rs`、`runtime_tools.rs`、`batch.rs`
- 项目、资产与漏洞：`projects.rs`、`assets.rs`、`vulnerabilities.rs`
- 工作流与深度测评：`workflows.rs`、`workflow_packages.rs`、`deep_assessment.rs`
- C2、WebShell 与机器人：`c2.rs`、`webshell.rs`、`robot.rs`、`robot_background.rs`
- 证据、备份与运维：`evidence.rs`、`backup.rs`、`operations.rs`、`system_update.rs`
- Plugin Hub 与外部 MCP：`plugin.rs`、`external_mcp.rs`

新增业务接口时：

1. 在对应模块实现 Handler，并沿用现有 `ApiError`、认证与资源权限检查。
2. 在 `server.rs` 注册路由；需要 OpenAPI 时同步更新 `openapi.rs`。
3. 在 `tests/server_api.rs` 覆盖正常路径、权限拒绝、冲突与持久化。
4. 运行 `cargo test --workspace --locked` 与 Clippy。

## Agent Runtime

Runtime 位于 `rust/crates/agent-runtime`：

- `RunRequest` 创建 `RunHandle`，事件流输出文本、推理、工具、HITL、压缩和终态。
- `RunControl` 支持 `cancel`、`steer`、`approve`、`deny`。
- `execution_id = "{run_id}:{call_id}"` 对应幂等工具回执。
- `JsonlToolExecutionStore` 持久化执行状态；中断调用标记为 `uncertain`，禁止自动重放。
- 工具输入与输出均经过 JSON Schema 校验。
- `tool_search`、`codemode`、`SubagentTool` 与顺序 `Workflow` 在当前 Runtime 内实现。
- `ModelSummarizingCompactor` 与 `SlidingWindowCompactor` 可插拔。

`agent-host` 可独立运行 stdio JSONL 或 HTTP，详见 [`rust/README.md`](../../rust/README.md)。

## 工具配方

本地安全工具优先使用 `tools/*.yaml`，由 `agent-tool-recipes` 加载：

- `enabled: false` 的配方被忽略。
- 参数支持 `position`、`flag`、`template`、`additional_args`、`default`、`options`。
- 命令通过 `std::process::Command` 直接执行，不经过 shell 字符串拼接。
- 执行受超时、取消、退出码白名单与 stdout/stderr 截断约束。
- `query_execution_result` 由 Runtime 直接查询工具执行记录，不启动外部命令。

新增需要内部状态或结构化协议的工具时，在 Rust crate 中实现 `ToolExecutor` 并注册到工具注册表。

## Run 持久化

异步 Run 在创建时写入 `agent_async_runs`，事件写入 `agent_run_events`：

- 请求必须带 `Idempotency-Key`（1–200 字节，缺失或无效返回 `400`）；同键同请求返回原 Run，同键不同请求返回 `409`。
- 服务启动时把遗留的 `accepted/running/waiting` 状态改为 `interrupted`。
- 内存 Run 被淘汰或进程重启后，状态与事件接口从 SQLite 回放。
- 最终状态保存为 `completed`、`cancelled`、`failed`、`timeout` 或 `interrupted`。

## 更新机制

Web API 与 `upgrade.sh` 都采用 Rust 更新链路：

- Git 工作树：检查远端、快进合并、执行 Cargo release 构建、原子替换二进制并保留回滚副本。
- Release tarball：下载指定 tag 的源码归档，使用 `rsync --delete` 同步并保留配置、数据、工具和自定义目录。
- Git 回滚：`./upgrade.sh --rollback` 恢复上一二进制与提交。

更新前必须备份 `config.yaml`、`data/` 和自定义资源。数据库结构变更不能只靠替换二进制回滚。

## 配置与数据库

`AppConfig` 位于 `rust/crates/csai-server/src/config.rs`，同时保留原始 YAML 文档以支持脱敏、原子保存和未知字段保留。配置接口在 `compat.rs` 与 `server.rs` 中实现。

SQLite 初始化与幂等迁移位于 `db.rs`。变更 schema 时：

- 使用 `CREATE TABLE IF NOT EXISTS` 和对旧表可重复执行的检查。
- 新字段提供安全默认值。
- 更新后重启验证旧数据库可读。
- 高风险配置默认关闭。

## 前端

```bash
npm ci --prefix web/frontend
npm run --prefix web/frontend build
node --test web/frontend/tests/*.test.mjs
```

构建产物必须同步到 `web/static/app/`（`vite.config.mjs` 的 `outDir` 即 `../static/app`，`base=/static/app/`）。后端从 `server.static_dir` 托管静态资源并提供 SPA fallback。改完前端源码后必须重新 `npm run build` 并把 `web/static/app/` 的产物变更一并提交，否则线上仍是旧 UI；Docker 镜像默认使用仓库内预构建产物，只有 `--build-arg BUILD_FRONTEND=true` 时才在镜像内重编前端。

i18n 语言包在 `web/static/i18n/{zh-CN,en-US,ru-RU,ar-SA}.json`，前端经 `/static/i18n/` 加载（`web/frontend/src/lib/i18n.js`，语言存 `localStorage cyberstrike-language`，缺省按浏览器语言）。当前接入面为侧栏导航与登录页文案，页面内部文案仍以中文硬编码为主，逐页用 `t('section.key', fallback)` 迁移；缺键回退中文。

移动端校验脚本：`node scripts/mobile-shot.mjs --state=login|plain|drawer|chat` 与 `node scripts/mobile-tap-audit.mjs`（凭据经 `CSAI_AUDIT_USER/CSAI_AUDIT_PASS` 或 `--cookie`，Chrome 经 `CHROME_PATH` 或 Playwright 缓存发现）。两者针对当前 React UI，指向旧构建会以退出码 3 报 INCOMPATIBLE UI，不会假通过。

## 验证要求

提交前运行：

```bash
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cd ..
bash -n run.sh upgrade.sh
```

前端或容器改动还要运行对应构建和 `docker compose config --quiet`。提交前清理 `rust/target/debug`，只保留需要交付的 release 产物或构建缓存策略。

## 开发约定

- 使用 `apply_patch` 编辑文本，避免无关格式化。
- 只暂存当前任务相关文件，使用明确路径。
- 不提交真实密钥、数据库、上传文件或运行日志。
- API 错误使用稳定状态码和可操作消息。
- 高风险能力必须同时验证权限、审计、超时、取消与禁用开关。
