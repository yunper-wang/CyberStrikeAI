# 架构说明

[English](../en-US/architecture.md)

CyberStrikeAI 是一个以 Web 管理面为入口、以 Rust 原生 Agent Runtime 和工具链为执行核心的安全测试编排平台。`run.sh`、`upgrade.sh` 与 Docker 镜像统一使用 Rust 服务 `csai-server`。

## 总览

```mermaid
flowchart LR
    U["Web / Robot / API 用户"] --> R["Axum Router（csai-server）"]
    R --> H["业务 Handler 与权限中间件"]
    H --> DB["SQLite"]
    H --> A["Rust Agent Runtime"]
    A --> P["DeepSeek / OpenAI / Anthropic / Echo"]
    A --> T["Rust 内置工具 / MCP / 外部工具"]
    A --> S["JSONL 会话与执行回执"]
    H --> W["工作流与深度测评"]
    H --> C2["C2 / WebShell / 机器人"]
    H --> E["HTTP 证据 / 加密备份 / 运维健康"]
    H --> K["知识库与项目事实"]
```

## 默认 Rust 服务

服务入口位于 `rust/crates/csai-server/src/main.rs`，路由装配与共享状态在 `server.rs`，SQLite schema 和兼容初始化在 `db.rs` 与 `assets/application.sql`。`server.rs`、`compat.rs`、`asm.rs` 已按领域拆分为子模块，运行态状态（深测 worker、C2 watchdog/连接表、ASM 续跑任务、Plugin 租约、机器人登录态、系统更新作业）统一由 `AppState` 持有。主要组成：

- `agent-core`：消息、模型配置、工具定义、Run 请求/事件与错误。
- `agent-provider`：统一流式事件，以及 DeepSeek、OpenAI、Anthropic、Echo 和测试 Provider。
- `agent-tools`：工具注册表、HITL 策略、JSON Schema 校验、幂等执行回执与 JSONL 持久化。
- `agent-session`：内存与 JSONL 会话存储。
- `agent-runtime`：状态机、工具循环、取消、steering、压缩、虚拟工具、子代理和顺序 Workflow。
- `agent-builtin-tools`：受工作区约束的文件读写、目录枚举、检索及可选 Shell/HTTP 工具。
- `agent-tool-recipes`：加载 `tools/*.yaml` 本地安全工具配方并直接执行。
- `agent-host`：独立 stdio JSONL 与 HTTP 宿主适配层。
- `csai-server`：认证与 RBAC、业务 API、C2、WebShell、机器人、Plugin Hub、证据、备份、更新和静态前端托管。

前端源码位于 `web/frontend/`（React 19 + Semi Design，Vite 构建），构建产物位于 `web/static/app/`。`csai-server` 提供 SPA fallback、API 404 JSON 响应和 `/api-docs` 跳转。

## Agent Runtime

默认 Rust Runtime 直接持有内置工具、YAML 配方、Provider、HITL、会话与执行回执：

- `RunRequest` 生成 `RunHandle`，通过事件流输出文本增量、工具调用、工具结果、审批、压缩与终止状态。
- `RunControl` 支持 `cancel`、`steer`、`approve` 与 `deny`；审批可设置超时。
- 工具参数与输出均经过 JSON Schema 校验；`execution_id = "{run_id}:{call_id}"` 用于幂等恢复。
- 未完成或被取消的工具执行标记为 `uncertain`，重启后不会自动重放。
- 同一 `conversation_id` 串行执行，不同会话可并行。
- 上下文压缩与完整会话记录分离；完整 transcript 仍写入会话存储。
- `tool_search`、`codemode`、`SubagentTool` 与顺序 `Workflow` 由 Runtime 原生实现。
- 异步 Run 状态写入 `agent_async_runs`，事件写入 `agent_run_events`，支持幂等键与重启后回放。

## 业务与产品能力

`csai-server` 使用模块化 Handler 承载现有产品接口：

- `auth.rs` / `rbac.rs`：登录、持久化会话、角色权限与资源隔离。
- `server.rs` / `server/*`：路由装配、认证与 RBAC、对话与 Runtime 路由、配置、项目资产、漏洞、批量任务、知识库与 HITL 等分组 Handler。
- `compat.rs` / `compat/*`：Agent 任务、探针、计划与监控、项目凭据、存储终端与漏洞导出。
- `asm.rs` / `asm/*`：ASM 资源、任务、结果同步、截图、资产与漏洞导入及自动续跑。
- `c2.rs`：监听器、会话、任务、Profile、payload、HTTP/HTTPS Beacon 与多传输协议。
- `webshell.rs`：连接管理、执行历史、命令与文件操作。
- `robot.rs` / `robot_background.rs`：机器人绑定、回调验签、长连接与漏洞告警队列。
- `plugin.rs`：Plugin Hub 目录、安装操作、Embed 会话、代理与 LLM 网关。
- `evidence.rs`：HTTP 证据加密存储、重发、导入、权限分页、漏洞绑定与复盘时间线。
- `backup.rs`：Argon2id + AES-256-GCM 加密备份导出和中文校验。
- `system_update.rs` / `tls.rs`：自更新、回滚、TLS 与同端口 HTTP 重定向。

## 请求路径

以 `/api/agent/stream` 为例：

1. HTTP/HTTPS 请求进入 Axum 路由与认证中间件。
2. Handler 校验会话、项目、角色、附件和模型权限。
3. 组装历史消息、角色提示、项目事实与工具目录。
4. Rust Provider 以 SSE 调用模型并流式解析文本、推理和工具调用。
5. 工具调用进入权限检查、可选 HITL、JSON Schema 校验与执行回执。
6. 工具结果回传模型，Runtime 继续推理直至完成、取消或失败。
7. 业务事件映射为真实 SSE，包含文本增量、工具事件、HITL、响应、错误和完成事件。
8. 会话、工具执行、HTTP 证据与最终结果按各自存储策略持久化。

## 数据与安全

默认数据库为 `data/conversations.db`，保存业务记录、RBAC、会话、工具执行、证据、C2、WebShell、Plugin 与后台任务；知识库可使用独立数据库。敏感凭据与证据正文使用部署密钥加密，接口按权限脱敏。执行回执和 Agent 会话支持 JSONL 持久化与重启恢复。

高风险模块包括 Terminal、WebShell、C2、外部 MCP、插件、文件系统和可选 Shell。它们应结合 RBAC、HITL、目标范围、审批超时、审计与部署隔离使用。参数层范围校验不能替代网络层隔离；证据请求的 SSRF 校验也不能替代出站防火墙。

## 维护热点

- `rust/crates/csai-server/src/server.rs` 与 `server/*`：路由、认证、共享状态与业务 Handler 分组。
- `rust/crates/csai-server/src/{compat,asm}.rs` 与对应子目录：兼容接口与 ASM 领域实现。
- `rust/crates/csai-server/src/db.rs`：SQLite schema 与旧数据兼容。
- `rust/crates/agent-runtime/src/runtime.rs`：Agent 状态机、工具循环、审批与事件。
- `rust/crates/csai-server/src/{c2,robot,plugin}.rs`：外部协议、权限和持久化边界。
- `rust/crates/csai-server/src/{evidence,backup}.rs`：加密、路径安全、分页隔离与数据导出。

## 设计取舍

项目使用单体 Rust 服务、SQLite 与静态前端来降低部署门槛。其边界包括：

- SQLite 与进程内运行记录不天然支持多实例横向扩展。
- 运行态配置、密钥与本地文件需要一致备份。
- 高权限工具与 Web 管理面位于同一服务边界，部署隔离很重要。
- 外部插件、Docker、MCP、机器人和模型渠道依赖目标环境中的服务与凭据。
