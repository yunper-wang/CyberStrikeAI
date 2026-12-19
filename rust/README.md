# CyberStrikeAI Rust Runtime 与后端迁移

这里包含 CyberStrikeAI 的 Rust 原生 Agent Runtime，以及可直接启动的 Rust 后端服务 `csai-server`。`csai-server` 复用现有 SQLite 结构和 YAML 配置，已覆盖 Go 主路由表中的全部 HTTP API，并提供 C2、WebShell、机器人、凭据加密、终端和系统更新等产品接口；Go 实现继续作为 Plugin Hub 运行时、静态前端和兼容回滚路径保留。

## 结构

| crate | 职责 |
| --- | --- |
| `agent-core` | 消息、模型、工具、Run 请求、事件、错误 |
| `agent-provider` | `ModelProvider` 抽象、统一流式事件、测试用协议脚本 Provider |
| `agent-tools` | `ToolExecutor`、工具注册表、HITL 审批策略、JSON Schema 校验、幂等执行回执与 JSONL 持久化 |
| `agent-session` | `SessionStore` 抽象、内存实现与 JSONL 会话持久化 |
| `agent-runtime` | Run 状态机、工具循环、取消、steering、压缩、虚拟工具、子代理与 Workflow |
| `agent-host` | JSONL stdio 与 HTTP 宿主适配层 |
| `agent-builtin-tools` | 受工作区约束的文件读写、目录枚举、正则检索，以及可选 shell / HTTP 工具 |
| `csai-server` | 产品 HTTP 服务、SQLite 兼容数据层、认证/RBAC、会话与 Rust Runtime 执行闭环 |

## Go 宿主接入

Go 宿主通过 `internal/agentruntime/Runner` 在 `pi` 与 `rust` 之间切换，配置项为 `agent_runtime.engine`：

```yaml
agent_runtime:
  engine: rust
  rust_binary: "" # 留空自动探测 rust/target/{release,debug}/agent-host 或 runtime/rust/agent-host
```

构建：

```sh
bash scripts/build-rust-runtime.sh
```

Go 侧把 `RunRequest`、模型配置、历史消息与工具定义写入 Rust `agent-host --stdio-bridge`，Rust 运行时通过 `tool_call` / `tool_result` 记录把工具执行回调给 Go。工具执行、HITL、沙箱、证据和模型渠道配置仍由 Go 持有。

## 已实现

- 统一 `RunRequest` / `RunEvent` / `RunOutcome`
- `ModelProvider` 流式文本、推理、工具调用增量和 usage 事件
- `DeepSeekProvider`：Chat Completions SSE、`reasoning_content`、工具调用、usage、同源重定向限制
- `OpenAIProvider`：Chat Completions SSE、工具调用、usage，兼容 OpenAI API 与同源网关
- `AnthropicProvider`：Messages API SSE、工具调用、`tool_result` 合并、usage
- 图片输入：DeepSeek / OpenAI 使用 `image_url` data URL，Anthropic 使用 base64 image block
- 模型重试与故障切换：同渠道指数退避重试，耗尽后按 `fallback_models` 顺序切换，并发出 `model_retry` / `model_failover` 事件；取消可打断退避
- 工具结果图片：`ToolResult.images` 经桥接转为 base64，OpenAI／DeepSeek `tool` 消息与 Anthropic `tool_result` 块在同一 Run 内回传给模型；`ModelSpec.image_input` 可关闭
- 原生工作流：`session_dir/native-session.json` 原子持久化，支持 `resume_required`、从宿主回执修复中断的工具调用、未确认调用保守占位、完成工具、收尾窗口与 `yielded` / `incomplete`
- 工具调用参数增量拼接与 JSON 校验
- 并发执行工具、按调用顺序回写结果
- HITL：`ToolApprovalPolicy` 标记需要审批的调用，Runtime 发出审批事件并等待控制通道回执
- 工具审批超时：超时后自动拒绝且不执行工具，返回确定状态
- 工具执行幂等：`ToolExecutionStore` 按 `execution_id` 复用完成结果，禁止自动重放未完成调用
- `JsonlToolExecutionStore`：执行回执追加写入日志并 `fsync`，重启后恢复，自动修复截断尾行
- 工具 JSON Schema 校验：执行前校验 `ToolSpec.parameters`，执行后校验 `ToolSpec.output_schema`，非法结果作为错误回执保存且不会重放
- 取消令牌、流式取消、工具批次取消、partial text 保留；被中断的工具回执显式标记为 `uncertain`
- 同一 `conversation_id` 串行，不同会话可并行
- `SessionStore` 会话读写抽象
- `JsonlSessionStore`：按会话落盘 JSONL，重启后可恢复历史
- 上下文压缩：可插拔 `ContextCompactor`，提供模型驱动的 `ModelSummarizingCompactor` 和确定性 `SlidingWindowCompactor`，保留最近完整轮次并支持取消
- `tool_search`：工具数量达到阈值后按关键词动态暴露工具，减少系统提示体积
- `codemode`：一次调用顺序执行最多 20 个工具，并返回结构化结果数组
- `SubagentTool`：隔离的子 Run、独立会话、递归深度限制与结果回传
- `Workflow`：顺序步骤执行，支持 `{{input}}` 与 `{{previous}}` 模板变量
- `agent-host`：stdio JSONL、HTTP 运行控制、NDJSON 事件订阅、健康检查、可选 Bearer 鉴权与已完成 Run 的有界保留
- `run_id + call_id` 生成确定性 `execution_id`

## Rust 主服务

`csai-server` 是后端迁移的服务入口。它读取现有 `config.yaml` 中的 `server`、`database`、`auth`、`ai`、`openai` 和 `agent` 配置，并直接打开现有 SQLite 数据库；首次连接空数据库时会载入完整产品 schema。

```sh
cargo run -p csai-server -- --config config.yaml
```

也可用 `--host`、`--port` 覆盖监听地址。首次创建空数据库时，可通过 `CSAI_ADMIN_PASSWORD` 指定初始管理员密码；未设置时会生成一次性密码并输出到 stderr。密码哈希兼容现有 bcrypt 与旧版 `sha256` 格式。

已迁移的核心能力：

- 会话鉴权：`POST /api/auth/login`、`POST /api/auth/logout`、`GET /api/auth/validate`、`POST /api/auth/change-password`
- RBAC 身份与权限：`GET /api/rbac/me`，权限从现有 `rbac_*` 表读取，资源范围按 `all` / `assigned` 生效
- RBAC 管理：角色、用户与资源授权的完整 CRUD（`/api/rbac/roles`、`/api/rbac/users`、`/api/rbac/resource-assignments`），以及元数据、资源枚举接口
- RBAC 会话安全：修改密码、禁用/删除用户或调整角色后撤销受影响用户的现有会话；内置管理员与内置角色禁止删除
- 对话管理：`GET/POST /api/conversations`、`GET/PUT/DELETE /api/conversations/{id}`、置顶和项目绑定
- 项目工作区：`GET/POST /api/projects`、项目详情/更新/删除、仪表盘摘要、统计与项目会话列表
- 项目事实板：事实 CRUD、弃用/恢复、证据关联、事实关系边，以及按访问范围过滤的项目查询
- 资产库：批量导入与去重、分页筛选、统计、批量更新/删除、项目绑定和资产事实查询所需的数据接口
- 漏洞库：创建、筛选分页、严重度/状态统计、更新、归档、删除和批量筛选删除
- 系统配置：读取/合并更新现有 YAML，密钥递归脱敏与占位回填，保留未知业务配置段并原子写入备份
- 配置辅助接口：工具发现与 schema、已配置模型列表，以及显式返回重启状态的配置应用接口
- 运行记录与审计：工具执行监控/统计/删除、Token 用量汇总与拆分、消息过程详情、审计日志筛选/汇总/导出，以及按轮次删除对话
- 知识库：Markdown 知识项文件与 SQLite 双写、分类分页、关键词与本地向量检索、索引补齐/重建、目录扫描、检索日志及统计
- 配置目录：角色配置 CRUD 与独立 YAML 文件、Markdown Agent front matter 管理、Skills 包创建/更新/删除、文件树与包内文件读写、统计清理
- 文件工作区：对话附件 multipart 上传、分页筛选、下载、带 SHA-256 版本冲突检测的文本编辑、重命名、目录创建、ZIP 导出删除；兼容 reduction、workspace 与 conversation artifact 虚拟路径
- 工作流基础：定义 CRUD 与版本递增、DAG/节点配置校验、确定性 Dry Run、规则草稿生成、运行详情、节点重放、待审批列表及审批结果恢复
- 通知中心：聚合 HITL 待审批、漏洞、失败工具执行与 C2 在线事件，按权限和资源范围过滤，持久化每用户已读状态
- OpenAPI 与结果聚合：动态提供 OpenAPI 3.0 规范，并按对话聚合消息、漏洞与执行结果
- 外部 MCP：配置 CRUD、HTTP/SSE 与 stdio 工具发现、启停状态、配置密钥脱敏，以及工具目录 SHA-256 信任基线和漂移检测
- 攻击链：基于真实工具执行和漏洞记录构建目标/工具/漏洞节点及关系边，持久化缓存并按对话权限重放或重建
- 工具守卫：可配置正则拦截规则、默认保护策略、嵌套参数与 URL 编码检查、ETag 并发版本控制、试匹配与配置持久化
- 联网搜索：DuckDuckGo、Brave、Tavily、DeepSeek 与 Keenable 适配，密钥脱敏与清除、出口代理校验、受限重定向与响应大小
- 资产测绘查询：FOFA、ZoomEye、Quake、Shodan 后端代理、分页与字段投影、环境变量密钥解析，以及自然语言到查询语法的确定性转换
- 工作流包：单工作流 ZIP 包的确定性导出、清单与 SHA-256 校验、安全预检、冲突摘要，以及带 UUID 幂等键的创建/覆盖/保留/另存导入
- HITL：会话级审批配置、全局默认模式/审批方/超时、免审批工具白名单、审计 Agent 提示词、待审批列表、决策/忽略与审计日志
- 批量任务：队列与子任务持久化 CRUD、批量元数据/调度配置、按并发度调用 Rust Runtime 执行、暂停/重跑/单任务执行
- 旧 Agent 入口兼容：`/api/agent`、`/api/eino-agent` 及 `runs` 提交/状态查询复用 Rust Runtime
- 流式 Agent 接口：`/api/agent/stream`、`/api/eino-agent/stream`、`/api/multi-agent/stream` 返回真实 SSE，覆盖文本增量、工具调用、工具结果、HITL、最终响应、错误和完成事件
- 资源隔离：非全局用户只能访问自己创建或通过 `rbac_resource_assignments` 获得授权的对话与项目
- Rust Runtime 同步执行：`POST /api/runtime/chat`
- Rust Runtime 异步执行：`POST /api/runtime/runs`，返回 `202` 与 `runId`
- 事件重放与实时输出：`GET /api/runtime/runs/{run_id}/events`，返回 `application/x-ndjson`，先重放历史事件再持续推送，最终输出 `completed` / `failed` / `timed_out`
- Run 控制：`POST /api/runtime/runs/{run_id}/control`，支持 `cancel`、`steer`、`approve`、`deny`
- 工具发现：`GET /api/runtime/tools`
- C2 管理：监听器、会话、任务、事件、Profile、结果文件和 payload API；`http_beacon` 会在配置地址真实监听并支持 token 鉴权、任务领取、结果回传和优雅停止，鉴权使用 SHA-256 摘要，payload 所需凭据以 AES-256-GCM 加密保存；生成的 bash/Python/PowerShell/curl oneliner 可直接完成鉴权 check-in
- WebShell：连接 CRUD、连接测试、执行历史、命令执行、文件读写，支持 UTF-8、GBK、GB18030 与 base64 输出解码
- 机器人：一次性绑定码、绑定管理、消息测试、微信 iLink 配对状态、企业微信验签与 AES-256-CBC 加解密、钉钉/飞书回调入口
- 项目凭据：AES-256-GCM 加密存储、随机 96-bit nonce、版本化密文格式、脱敏视图和撤销
- 终端与 MCP：终端执行、SSE 输出、WebSocket 会话，以及 `/api/mcp` 兼容入口
- 存储与更新：存储状态、去重清理预检/确认，以及系统更新检查、快进应用、回滚、来源配置和任务记录
- 健康检查：`GET /health`、`GET /healthz`

Runtime 直接持有 Rust `agent-builtin-tools` 注册表，不再依赖 Go 工具回调。默认工具为 `read_file`、`write_file`、`list_files`、`grep`，全部限制在 `agent.workspace_root_dir` 内并阻止路径穿越与符号链接逃逸：

```yaml
agent:
  max_iterations: 32
  task_timeout_minutes: 10
  workspace_root_dir: tmp/rust-agent-workspace
  enable_shell: false
  enable_network_tools: false
```

`shell` 与 `http_fetch` 默认关闭，只有显式开启后才注册给 Runtime。开启 shell 后会使用工作区作为当前目录、强制超时、限制输出大小，并响应 Run 的取消信号。

模型渠道沿用现有配置：`ai.channels` + `ai.default_channel` 优先，其次是 `openai`，都没有配置时使用 `echo`。API Key 只在服务端读取，不接受浏览器在请求中传入。

### 迁移状态与边界

`csai-server` 已覆盖认证、RBAC、资源隔离、对话、项目/资产/漏洞、工作流、深度测评、ASM、C2、WebShell、机器人、深度测评报告接口、知识库、文件工作区、配置目录、通知、MCP、攻击链、终端、系统更新、审计监控和原生 Agent 执行主链路。对 `internal/app/app.go` 主路由表做静态对比后，381 条 Go 路由均有对应 Rust 路由；`/api-docs` 是前端页面跳转，仍由前端托管。

以下能力保留明确的产品边界，不与主路由表混淆：

- Plugin Hub 通过独立的 `PluginHandler.Register` 挂载 `/api/plugins/*`，涉及插件仓库检查、制品安装、进程租约、Web proxy、模型网关和容器隔离，仍由 Go Plugin Hub 提供；Rust 主服务未声称兼容这组接口。
- C2 监听器管理 API 和 HTTP Beacon 已落地；`tcp_reverse`、`https_beacon`、`websocket` 监听器当前会返回明确的不可启动错误，不能视为完整传输实现。
- C2 payload build 当前生成 bootstrap 文本制品；二进制编译、上传下载和高级 beacon 协议仍属于后续独立安全能力。
- 系统更新可执行 Git 检查、快进和回滚，但进程重启交由部署侧 supervisor；静态前端仍由现有 Go/前端资源层提供。

因此，当前适合以 Rust 服务承担 API 与 Agent 主链路，同时保留 Go 作为 Plugin Hub 和回滚路径；在上述边界闭合前，不应删除 Go 实现。

## 宿主协议

默认通过 stdio JSONL 运行：

```sh
cargo run -p agent-host -- --stdio
```

`--stdio-bridge` 是 Go 宿主使用的模式：模型选择、凭据和网关地址随每次 Run 传入（`AGENT_PROVIDER=auto` 按 `model.provider` 路由到 DeepSeek / OpenAI / Anthropic），所有工具调用回传给嵌入进程执行，Rust 进程不直接执行工具。

stdin 接受两类记录：

```json
{"type":"run","request":{ }}
{"type":"control","run_id":"run-1","action":"approve","execution_id":"run-1:call-1"}
```

桥接模式额外接受：

```json
{"type":"tool_result","execution_id":"run-1:call-1","result":{"content":"ok","is_error":false}}
```

桥接模式 stdout 额外输出：

```json
{"type":"tool_call","run_id":"run-1","call_id":"call-1","execution_id":"run-1:call-1","session_entry_id":"call-1","provider_id":"call-1","call":{"id":"call-1","name":"echo","arguments":{}}}
```

嵌入进程可把 `tool_result` 写到 stdin，Rust 运行时等待对应 `execution_id` 的结果后才继续下一轮模型调用；`result.images` 使用 `{"mime_type":"image/png","data":"<base64>"}` 数组回传图片。进程退出或 stdin 关闭时未完成的 Run 会被取消。

`action` 支持 `cancel`、`steer`、`approve`、`deny`；`steer` 使用 `text`，`deny` 可使用 `reason`。stdout 每条记录为：

```json
{"type":"event","run_id":"run-1","event":{"type":"text_delta","turn":1,"text":"..."}}
```

HTTP 模式：

```sh
cargo run -p agent-host -- --http 127.0.0.1:8787
```

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/healthz` | 无需鉴权的健康检查，返回 `{"status":"ok"}` |
| `POST` | `/runs` | 请求体为 `RunRequest`，返回 `202` 与 `{"run_id":"..."}` |
| `GET` | `/runs/{run_id}/events` | `application/x-ndjson` 事件流，重放已发生事件后持续推送 |
| `POST` | `/runs/{run_id}/control` | 控制体与 stdio `control` 字段一致，成功返回 `204` |

设置 `AGENT_HOST_TOKEN` 后，所有 `/runs` 路由要求 `Authorization: Bearer <token>`；`/healthz` 保持公开。宿主默认保留最近 256 个 Run 的事件历史，超过上限时优先淘汰最早完成的 Run；嵌入方可使用 `Host::with_max_retained_runs` 调整。

宿主通过环境变量选择 Provider：

| `AGENT_PROVIDER` | 凭据 | 可选端点变量 |
| --- | --- | --- |
| `echo`（默认） | 无 | 无 |
| `deepseek` | `DEEPSEEK_API_KEY` | `DEEPSEEK_BASE_URL` |
| `openai` | `OPENAI_API_KEY` | `OPENAI_BASE_URL` |
| `anthropic` | `ANTHROPIC_API_KEY` | `ANTHROPIC_BASE_URL` |

设置 `AGENT_SESSION_DIR` 后，宿主使用 `JsonlSessionStore`；否则使用内存会话。宿主二进制默认挂载空工具注册表，嵌入方可通过 `Host::new` 注入带工具、审批策略和执行回执存储的 `AgentRuntime`。

Go 的历史消息结构目前只保存文本与推理内容，不保存工具结果图片，因此跨 Run 续跑时不能从 Go 数据库恢复历史图片；同一 Run 内的图片回传不受影响。

## 验证

```sh
cd rust
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p agent-runtime --example echo
cargo run -p csai-server -- --config ../config.yaml
```

`DeepSeekProvider` 通过 `DEEPSEEK_API_KEY` 和可选的 `DEEPSEEK_BASE_URL` 接入真实模型：

```sh
DEEPSEEK_API_KEY=sk-xxx DEEPSEEK_MODEL=deepseek-chat \
  cargo run -p agent-runtime --example deepseek
```

默认示例仍使用 `EchoProvider` 和内存会话存储，不依赖网络和真实模型密钥。
