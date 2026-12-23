<div align="center">
  <img src="images/logo.png" alt="CyberStrikeAI" width="144">
  <h1>CyberStrikeAI</h1>
  <p><strong>Rust 后端 + React 前端的安全智能体工作台，强调可核查的执行证据。</strong></p>
  <p><strong>中文</strong> · <a href="README.md">English</a></p>
</div>

CyberStrikeAI 是一个自托管安全测试工作台，由 Rust 原生后端 `csai-server`、Rust Agent Runtime 和 React 19 单页前端组成。它把交互式安全对话、目标驱动的深度测评、批量任务队列、项目资产、漏洞记录、证据采集、工具治理和运维能力整合在同一个 SQLite 支撑的应用中。

> 本仓库包含 Rust 后端与重写后的前端。`run.sh`、`upgrade.sh`、Docker 镜像和 Web 工作台全部运行 Rust `csai-server`。

## 核心能力

- **Rust 智能体运行时**：OpenAI 兼容、DeepSeek、Anthropic 与 echo Provider，流式输出、工具循环、上下文压缩、取消与 Steering、HITL 审批、JSON Schema 校验、YAML 工具配方、子代理、工作流、Mission 验收和 Run 持久化/恢复。
- **多代理协调**：`deep`、`plan_execute`、`supervisor` 模式，挂载真实的 `subagent`、`write_todos` / `Task*`、`transfer`、`exit` 工具。Plan Board、transfer 状态和唯一终态 exit 按对话持久化，并由运行时门禁约束。
- **安全工作台**：项目、资产、漏洞、证据、攻击链、ASM 任务、C2 监听器/会话/任务、WebShell、知识库、技能、角色、智能体、MCP 联邦、Plugin Hub 和对话机器人。
- **治理与运维**：RBAC 与逐权限 scope、审计日志、Token 监控、范围纪律、工具调用守卫、加密备份/恢复、带回滚的系统更新、存储清理和 Prometheus 指标。
- **React 19 前端**：Vite 构建的单页应用，使用仓库内轻量组件层与 Cytoscape 图谱；页面按领域收敛为工作台，支持深链接、权限感知标签页以及共享抽屉/表格。

## 架构

| 组件 | 职责 |
| --- | --- |
| `rust/crates/csai-server` | HTTP/SSE/NDJSON API、SQLite schema 与迁移、RBAC、运行时执行、调度 worker、Plugin Hub、C2/ASM/WebShell、更新、备份和静态前端托管 |
| `rust/crates/agent-runtime` | Run 状态机、工具循环、压缩、Steering、证据账本、Mission、子代理、协调状态机和 Workflow |
| `rust/crates/agent-provider` | OpenAI 兼容、DeepSeek、Anthropic 与 echo Provider，支持流式事件、重试和故障切换 |
| `rust/crates/agent-tools`、`agent-builtin-tools`、`agent-tool-recipes` | 工具注册表、工作区边界内置工具、YAML 安全工具配方、HITL 与执行回执 |
| `rust/crates/agent-host` | 可选的 stdio JSONL 与 HTTP 嵌入宿主 |
| `web/frontend` | React 19 + Vite 源码，构建产物写入 `web/static/app` |
| `data/`、`config.yaml` | SQLite 数据库与 YAML 配置 |

## 快速上手

### 环境要求

| 依赖 | 要求 | 用途 |
| --- | --- | --- |
| Rust | 稳定工具链 | 编译并运行 `csai-server` 与 Agent Runtime |
| Node.js + npm | Node.js 22+ | 重新构建前端（仓库已包含预构建产物） |
| Python | 3.10+，支持 `venv` | 本地安全工具依赖 |
| Git | 已加入 `PATH` | 拉取源码与 Web 端系统更新 |

运行前还需准备支持工具调用（Tool Calling）的模型渠道，以及任务所需的本地安全工具或外部 MCP 服务。仓库提供工具配方，但不自带第三方安全二进制。

### 本地启动

```bash
cp config.example.yaml config.yaml
bash run.sh --http
```

`run.sh` 会构建 Rust release 二进制、准备 Python 虚拟环境并启动服务。使用 `--http` 启用明文 HTTP；不带该参数时，如果未配置证书，服务会使用可复用的本地自签证书启用 HTTPS。默认端口为 `8080`，实际访问地址与首次生成的 `admin` 密码会输出到终端。

手动构建：

```bash
cargo build --release --manifest-path rust/Cargo.toml -p csai-server
./rust/target/release/csai-server --config config.yaml --http
```

重新构建前端：

```bash
cd web/frontend
npm ci
npm run build
```

构建产物写入 `web/static/app`，由 `csai-server` 直接托管。

### Docker Compose

```bash
cp .env.example .env
docker compose up -d --build
docker compose logs -f cyberstrike-ai
```

compose 配置支持本地 `slim` 构建，以及预装更多安全工具的 `kali` 目标。若使用预构建镜像，请在 `.env` 中将 `CSAI_IMAGE` 设置为可信镜像后执行 `docker compose pull && docker compose up -d`。默认数据持久化在 `./docker-data/`；由反向代理终止 TLS 时设置 `CYBERSTRIKE_HTTP=true`。

## 配置

完整配置项以 [`config.example.yaml`](config.example.yaml) 为准，覆盖服务、数据库、认证、模型渠道、Agent 限制、工具、MCP、知识库、C2、机器人和更新设置。模型渠道可在界面的 **系统设置 → 模型通道与连接测试** 中配置。

常用配置：

- `server.host` / `server.port`：监听地址与端口（默认 `0.0.0.0:8080`；仅本机访问可改为 `127.0.0.1`）。
- `server.tls_http_redirect`：同端口 HTTP 到 HTTPS 重定向。
- `ai.channels` / `ai.default_channel`：模型 Provider 与 API Key。
- `agent.workspace_root_dir`：文件工具的工作区边界。
- `security.tools_dir`：YAML 工具配方目录。
- `update.repo`：使用应用内更新时，设为实际 Git 仓库地址。

浏览器不会传入模型密钥；API Key 与令牌只保存在服务端配置或环境变量中。

## 文档

| 主题 | 链接 |
| --- | --- |
| 文档索引 | [中文](docs/zh-CN/README.md) · [English](docs/en-US/README.md) |
| Rust 运行时与后端细节 | [`rust/README.md`](rust/README.md) |
| Agent 运行时 | [中文](docs/zh-CN/agent-runtime.md) · [English](docs/en-US/agent-runtime.md) |
| 多代理协调 | [中文](docs/zh-CN/multi-agent-runtime.md) · [English](docs/en-US/multi-agent-runtime.md) |
| 部署 | [中文](docs/zh-CN/deployment.md) · [English](docs/en-US/deployment.md) |
| API 参考 | [中文](docs/zh-CN/api-reference.md) · [English](docs/en-US/api-reference.md) |
| 安全模型 | [中文](docs/zh-CN/security-model.md) · [English](docs/en-US/security-model.md) |
| 测试 | [中文](docs/zh-CN/testing.md) · [English](docs/en-US/testing.md) |

## 验证

```bash
cd rust
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

```bash
cd web/frontend
npm run build
npm run audit:api
npm run test:unit
npm run test:ui
```

两项默认 `ignored` 的 C2 测试会真实编译并运行原生 beacon：

```bash
cd rust
cargo test -p csai-server --lib c2::tests::native_beacon_template_compiles_for_the_host --locked -- --ignored --nocapture
cargo test -p csai-server --test server_api native_rust_beacon_runs_real_encrypted_http_task --locked -- --ignored --nocapture
```

`scripts/run-production-acceptance.sh` 封装本地验收流程，并支持通过 `--live` 检查已部署实例。

## 浏览器与代理插件

- Burp Suite 扩展：[`plugins/burp-suite/cyberstrikeai-burp-extension`](plugins/burp-suite/cyberstrikeai-burp-extension)
- Chrome / Edge 扩展：[`plugins/browser-extension/cyberstrikeai-browser-extension`](plugins/browser-extension/cyberstrikeai-browser-extension)

## 更新与备份

应用内更新会拉取 `update.repo` 配置的 Git 仓库、构建 Rust release 二进制、原子替换当前二进制，并保留上一版本用于回滚；它不负责 systemd、supervisor 或容器编排等外部守护。

备份使用 `CSAIBKP1` 加密归档格式。导出与清单检查可在线完成；恢复为离线流程：停止服务、保留 `data/` 与主密钥，并按归档清单恢复。详见 [`rust/README.md`](rust/README.md) 与[部署指南](docs/zh-CN/deployment.md)。

## 许可证与使用边界

本项目基于 [Apache License 2.0](LICENSE) 发布，保留原始版权声明与第三方许可证。

请仅在拥有或获得明确授权的系统上使用本软件，并遵守约定范围与适用法律。安全问题请按 [SECURITY.md](SECURITY.md) 报告。
