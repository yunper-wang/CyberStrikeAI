# CyberStrikeAI Rust Runtime 与后端

本目录包含 CyberStrikeAI 的 Rust Agent Runtime 和产品后端 `csai-server`。`run.sh`、`upgrade.sh` 与 Docker 镜像均使用 `csai-server`；仓库中的旧版运行时代码已移除。根目录的 [README](../README.md) 提供部署与配置入口，本文聚焦 Rust workspace 的结构、运行方式和边界。

## Workspace 结构

| crate | 职责 |
| --- | --- |
| `agent-core` | 消息、模型、工具、Run 请求、事件与错误类型 |
| `agent-provider` | `ModelProvider` 抽象与统一流式事件；OpenAI 兼容、DeepSeek、Anthropic、echo Provider |
| `agent-tools` | 工具注册表、HITL 审批策略、JSON Schema 校验、幂等执行回执与 JSONL 持久化 |
| `agent-session` | 会话存储抽象、内存实现与 JSONL 会话持久化 |
| `agent-runtime` | Run 状态机、工具循环、取消、Steering、压缩、证据账本、Mission、子代理、协调状态机与 Workflow |
| `agent-host` | stdio JSONL 与 HTTP 嵌入宿主 |
| `agent-builtin-tools` | 受工作区约束的文件读写、目录枚举、正则检索，以及可选的 shell / HTTP 工具 |
| `agent-tool-recipes` | YAML 安全工具配方加载、Schema 生成与本地进程执行 |
| `csai-server` | 产品 HTTP 服务、SQLite 数据层、认证/RBAC、调度 worker、Plugin Hub、C2/ASM/WebShell、更新与备份 |

`csai-server` 的源码按领域拆分：

- `server.rs` 与 `server/*`：路由装配、共享状态、配置、认证 RBAC、项目/资产、漏洞、对话/审计、知识库/HITL、批量任务、运行时路由。
- `compat.rs` 与 `compat/*`：Agent 任务、探测、Plan 监控、项目凭据、存储/终端、漏洞导出等兼容路由。
- `asm.rs` 与 `asm/*`：ASM 资源、任务、结果、导入与工具执行。
- 其余领域模块：`c2.rs`、`plugin.rs`、`robot.rs`、`deep_assessment*.rs`、`knowledge.rs`、`workflows.rs`、`system_update*.rs`、`backup.rs` 等。

运行态状态（C2 监听器/WebSocket/watchdog、ASM continuation、Plugin 租约与进程、机器人登录态、系统更新作业、深测 worker）统一由 `AppState` 持有，避免模块级静态状态在测试和多实例场景中互相污染。

## 启动与配置

```sh
cargo run -p csai-server -- --config ../config.yaml --http
```

`run.sh` 会先构建 release 二进制，默认启用 HTTPS；`./run.sh --http` 使用明文 HTTP。`--host`、`--port` 可覆盖监听地址与端口。首次创建空数据库时，可通过 `CSAI_ADMIN_PASSWORD` 指定初始管理员密码；未设置时会生成一次性密码并输出到 stderr。忘记密码时可执行：

```sh
./run.sh --reset-admin-password
```

配置沿用 `config.yaml` 的 `server`、`database`、`auth`、`ai`、`openai`、`agent`、`security`、`mcp` 等配置段。模型渠道优先读取 `ai.channels` / `ai.default_channel`，其次读取 `openai`，都没有配置时使用 `echo`。API Key 只在服务端读取。

前端静态资源由 `server.static_dir` 托管（默认 `web/static/app`）。修改 `web/frontend` 后执行：

```sh
cd ../web/frontend
npm ci
npm run build
```

## Agent Runtime

Runtime 直接持有内置工具与 YAML 工具配方。默认内置工具为 `read_file`、`write_file`、`list_files`、`grep`，全部限制在 `agent.workspace_root_dir` 内，并阻止路径穿越与符号链接逃逸；`shell` 与 `http_fetch` 默认关闭，需显式启用。

主要能力：

- **Provider 与流式事件**：文本、推理、工具调用增量和 usage 事件；请求/流空闲超时可配置；408/425/429/5xx 与传输错误进入指数退避和 `fallback_models` 故障切换。
- **工具循环与安全**：参数增量拼接、JSON 校验、并发执行与顺序回写、取消、partial text 保留、幂等执行回执、工具输出隔离与 spill 文件。
- **上下文与恢复**：滑动窗口或模型摘要压缩、孤立 Tool 消息清理、步数预算收尾、`native-session.json` 原子持久化与中断恢复。
- **HITL 与证据**：工具审批策略、审批超时、`hitl_interrupts` 持久化、工具证据账本、独立 Reviewer Mission 与 checkpoint。
- **多代理协调**：`deep` / `plan_execute` / `supervisor` 会加载对应 `agents/orchestrator*.md`，并挂载真实控制工具：
  - `subagent`：隔离子 Run，继承父 Run 当前模型与白名单工具，限制递归深度。
  - `write_todos` / `TaskCreate` / `TaskGet` / `TaskUpdate` / `TaskList`：操作按对话持久化的 Plan Board，强制最多一个 `in_progress`、依赖存在且无环、Run 隔离。
  - `transfer`：仅 `supervisor` 根 Run 可用，真实调用子代理并持久化 `running → completed/failed` 状态。
  - `exit`：`plan_execute` / `supervisor` 的唯一完成出口；`plan_execute` 需非空计划，`completed` 需全部任务完成，`blocked` / `needs_input` 需提供剩余缺口，`planRevision` 必须匹配当前版本，有运行中 transfer 时拒绝退出。
  - 角色 YAML 的 `tools` 白名单必须显式允许模式所需的控制工具；子代理不继承控制工具。
- **Workflow**：顺序步骤与 `depends_on` DAG、缺失依赖/循环检测、拓扑波次并行、模板变量与审批恢复。

## 持久化与文件安全

- 敏感配置和状态文件通过同目录临时文件、`fsync`、权限设置和原子重命名发布。
- 插件密钥、secret file、配置模板、Compose 文件、上传附件、C2 结果与 payload 使用原子写入；私有文件保持 `0600`。
- 对话附件上传在数据库事务中写入附件记录与归属关系，失败会删除已落盘文件。
- 认证令牌仅以 SHA-256 摘要存入 SQLite；登出、改密、禁用用户与角色变更会立即撤销。不存在用户的登录路径执行真实 cost-12 dummy bcrypt，撤销摘要表按 token 过期时间清理。
- 系统更新保留 `.previous` 回滚副本；备份使用 `CSAIBKP1`（Argon2id + 分块 AES-256-GCM）并校验逐文件 SHA-256。

## 运维模块

- **C2**：`http_beacon`、`https_beacon`、`websocket`、`tcp_reverse` 监听器；任务队列、结果回传、文件任务、原生 Rust payload 构建；15 秒 watchdog、TCP 串行派发、并发限制、命令拒绝正则、终态保护与 WebSocket 连接所有权。
- **Plugin Hub**：目录与 Manifest 校验、安装/升级/启停/卸载状态机、运行时租约、升级数据快照与失败回滚、重启恢复、健康观察、日志脱敏、Embed 会话代理与 LLM 网关限额。
- **ASM**：资源、任务、continuation、结果同步与导入。
- **机器人**：一次性绑定码、微信 iLink、企业微信、Telegram、Slack Socket Mode、Discord Gateway、钉钉 Stream、飞书 Long Connection、QQ 官方机器人 Gateway。
- **系统更新**：Git 检查/快进、Rust release 构建、原子替换二进制、源码/二进制回滚。

## 本地验证

```sh
cd rust
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

两项默认 `ignored` 的重型 C2 测试：

```sh
cargo test -p csai-server --lib c2::tests::native_beacon_template_compiles_for_the_host --locked -- --ignored --nocapture
cargo test -p csai-server --test server_api native_rust_beacon_runs_real_encrypted_http_task --locked -- --ignored --nocapture
```

前端验证：

```sh
cd ../web/frontend
npm run build
npm run audit:api
npm run test:unit
npm run test:ui
```

完整的部署、协议与验收说明见 [文档索引](../docs/zh-CN/README.md) 和 [English docs](../docs/en-US/README.md)。

## 运行边界

- Plugin 的 Release/Git 制品必须由插件仓库提供可验证入口；容器驱动要求本机 Docker 与 Docker Compose。
- C2 原生 Rust payload 构建要求运行环境具备 `rustc`、`cargo` 与目标工具链；`slim` / `kali` 镜像默认不内置 Rust 工具链。
- 系统更新要求服务从 Git worktree 运行并具备 Rust 工具链；容器编排与 systemd/supervisor 仍由部署环境负责。
- 备份恢复为离线流程：先停止服务并保留原 `data/` 与主密钥，再按归档清单恢复。
- 本仓库的自动化测试不替代真实部署环境的 live 验收；模型兼容性、Token 成本与真实目标效果取决于实际配置。
