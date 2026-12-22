# CyberStrikeAI Rust Runtime 与后端迁移

这里包含 CyberStrikeAI 的 Rust 原生 Agent Runtime，以及可直接启动的 Rust 后端服务 `csai-server`。`csai-server` 复用现有 SQLite 结构和 YAML 配置，提供主业务 API、Plugin Hub、C2、WebShell、机器人、凭据加密、终端、静态前端和系统更新等产品接口。`run.sh`、`upgrade.sh` 与 Docker 镜像均使用 Rust 实现，仓库不再包含旧版运行时路径。

## 结构

| crate | 职责 |
| --- | --- |
| `agent-core` | 消息、模型、工具、Run 请求、事件、错误 |
| `agent-provider` | `ModelProvider` 抽象、统一流式事件，以及 DeepSeek / OpenAI / Anthropic / Echo 与测试 Provider |
| `agent-tools` | `ToolExecutor`、工具注册表、HITL 审批策略、JSON Schema 校验、幂等执行回执与 JSONL 持久化 |
| `agent-session` | `SessionStore` 抽象、内存实现与 JSONL 会话持久化 |
| `agent-runtime` | Run 状态机、工具循环、取消、steering、压缩、工具证据账本、验收 Mission、虚拟工具、子代理与 Workflow |
| `agent-host` | JSONL stdio 与 HTTP 宿主适配层 |
| `agent-builtin-tools` | 受工作区约束的文件读写、目录枚举、正则检索，以及可选 shell / HTTP 工具 |
| `agent-tool-recipes` | `tools/*.yaml` 本地安全工具配方加载、Schema 生成与原生进程执行 |
| `csai-server` | 产品 HTTP 服务、SQLite 兼容数据层、认证/RBAC、会话与 Rust Runtime 执行闭环 |

## 外部宿主接入

`agent-host` 可作为独立进程或嵌入式 Rust 组件使用。独立进程支持 stdio JSONL 与 HTTP：

```sh
bash scripts/build-rust-runtime.sh
```

外部宿主可把 `RunRequest`、模型配置、历史消息与工具定义写入 `agent-host --stdio-bridge`，Rust 运行时通过 `tool_call` / `tool_result` 记录回传工具执行请求。独立运行 `csai-server` 时不经过外部桥接进程，Rust 服务直接持有 YAML 配方、内置工具注册表、HITL、执行回执、沙箱边界和模型渠道配置。

## 已实现

- 统一 `RunRequest` / `RunEvent` / `RunOutcome`
- `ModelProvider` 流式文本、推理、工具调用增量和 usage 事件
- `DeepSeekProvider`：Chat Completions SSE、`reasoning_content`、工具调用、usage、同源重定向限制
- `OpenAIProvider`：Chat Completions SSE、工具调用、usage，兼容 OpenAI API 与同源网关
- `AnthropicProvider`：Messages API SSE、工具调用、`tool_result` 合并、usage，以及 extended thinking 文本与 signature 的流式解析和后续请求往返
- 图片输入：DeepSeek / OpenAI 使用 `image_url` data URL，Anthropic 使用 base64 image block
- Provider 网络保护：请求响应头默认 120 秒超时，SSE 空闲默认 120 秒超时，可通过 `ModelSpec.extra.responseTimeoutMs` / `streamIdleTimeoutMs` 调整；HTTP 400/401/403/404 等确定性失败不再盲目重试，408/425/429/5xx 与传输错误仍进入重试和故障切换
- 模型重试与故障切换：同渠道指数退避重试，耗尽后按 `fallback_models` 顺序切换，并发出 `model_retry` / `model_failover` 事件；取消可打断退避
- 工具结果图片：`ToolResult.images` 经桥接转为 base64，OpenAI／DeepSeek `tool` 消息与 Anthropic `tool_result` 块在同一 Run 内回传给模型；`ModelSpec.image_input` 可关闭
- 原生工作流：`session_dir/native-session.json` 原子持久化，支持 `resume_required`、从宿主回执修复中断的工具调用、未确认调用保守占位、完成工具、收尾窗口与 `yielded` / `incomplete`
- 工具调用参数增量拼接与 JSON 校验
- 并发执行工具、按调用顺序回写结果
- HITL：`ToolApprovalPolicy` 与请求级审批工具列表标记需要审批的调用，Runtime 发出审批事件并等待控制通道回执；产品 Runtime 会同步写入 `hitl_interrupts`，HITL 页面批准/拒绝可反向驱动正在运行的 Run
- 工具审批超时：超时后自动拒绝且不执行工具，返回确定状态
- 工具执行幂等：`ToolExecutionStore` 按 `execution_id` 复用完成结果，禁止自动重放未完成调用
- `JsonlToolExecutionStore`：执行回执追加写入日志并 `fsync`，重启后恢复，自动修复截断尾行
- 工具 JSON Schema 校验：执行前校验 `ToolSpec.parameters`，执行后校验 `ToolSpec.output_schema`，非法结果作为错误回执保存且不会重放
- 取消令牌、流式取消、工具批次取消、partial text 保留；被中断的工具回执显式标记为 `uncertain`
- 同一 `conversation_id` 串行，不同会话可并行
- `SessionStore` 会话读写抽象
- `JsonlSessionStore`：按会话落盘 JSONL，重启后可恢复历史
- 上下文压缩：可插拔 `ContextCompactor`，提供模型驱动的 `ModelSummarizingCompactor` 和确定性 `SlidingWindowCompactor`，保留最近完整轮次并支持取消
- 工具输出安全：`ToolOutputPolicy` 将不可信工具输出包入 `<UNTRUSTED_TOOL_OUTPUT>` 边界，检测并标记指令覆盖、角色伪造、聊天模板令牌和 Envelope 逃逸；大输出按字节与行数裁剪，完整内容可写到隔离的 spill 文件，模型仅接收带路径的首尾预览
- 工具证据账本：每次真实工具执行按 `execution_id` 去重写入 `EvidenceStore`，提供内存与 JSONL 持久化实现；`JsonlEvidenceStore` 支持 `fsync`、截断尾行修复和重启恢复，并以 `EvidenceRecorded` 事件实时输出
- 独立验收 Mission：Worker 只负责执行与收集证据，独立 Reviewer 不持有工具、逐条判定验收标准并引用真实证据 ID；宿主门禁拒绝伪造证据、未知字段、缺项、重复项以及用失败回执证明 `met`，未通过时自动带反馈返工
- Mission checkpoint：每轮 Worker 结果与 Reviewer 结论追加保存到 JSONL；Worker 完成后、Reviewer 前中断可安全恢复且不会重跑 Worker，已完成 Mission 可直接返回持久化结果
- 上下文鲁棒性：向模型发送前自动移除没有对应 assistant tool call 的孤立 Tool 消息；未知工具会返回最接近的可用工具建议；字符串化 JSON 参数会自动归一
- 步数预算收尾：`step_wrapup` 在接近 `max_turns` 时发出 `StepBudgetWarning`，最后一轮移除工具并注入收尾指令，让模型基于已有证据输出最终结论而不是直接中止
- `tool_search`：工具数量达到阈值后按关键词动态暴露工具，减少系统提示体积；文件/执行工具、编排控制工具（`write_todos` / `Task*` / `subagent` / `transfer` / `exit`）与 `record_vulnerability` 等落库工具保持常驻，`tool_search_include_builtins` 开启时全部内置业务工具绕过检索直接可见
- 漏洞落库协议：只要当前对话具备 `record_vulnerability`，系统会在所有编排模式下明确要求模型在最终回答前把已确认、可复现的漏洞写入漏洞库，禁止只在回复正文中总结；漏洞管理直接显示按项目或对话归属的持久化记录
- `codemode`：一次调用顺序执行最多 20 个工具，并返回结构化结果数组
- `SubagentTool`：隔离的子 Run、每次委派独立会话键、递归深度限制与结果回传；支持结构化 `ScopedTaskSpec`（objective、scope、inputs、expected_outputs、parent_artifacts、engagement_id、constraints），向后兼容自由文本 `prompt`；`csai-server` 会将其注册为真实 `subagent` 工具，子代理动态继承父 Run 当前生效模型、工具白名单和内容安全边界。子代理的业务工具通过 `resource_conversation_id` 绑定到真实父对话，调用 `record_vulnerability`、`upsert_project_fact` 等工具时不会因 `:sub` 内部会话键被误拒
- `Workflow`：兼容顺序步骤，并支持显式 `depends_on` DAG、缺失依赖与循环检测、拓扑波次并行执行，以及 `{{input}}`、`{{previous}}`、`{{steps.<id>}}` 模板变量
- `agent-host`：stdio JSONL、HTTP 运行控制、NDJSON 事件订阅、`/healthz` / `/readyz`、可选 Bearer 鉴权、已完成 Run 的有界保留，以及收到 SIGINT / SIGTERM 后取消活动 Run 并优雅停机
- TLS 与会话安全：PEM 证书或自动复用自签证书，同端口嗅探 HTTP→HTTPS `308` 分流，`server.tls_http_redirect` 可关闭重定向
- 认证会话持久化：登录令牌仅以 SHA-256 摘要保存到 SQLite，服务重启和系统更新后保持有效；登出、改密、禁用用户与角色变更会立即撤销
- 系统更新闭环：Git 检查/快进、构建 Rust release、原子替换当前二进制、保留 `.previous` 回滚副本，以及源码与二进制双向回滚
- `run_id + call_id` 生成确定性 `execution_id`
- 本地工具配方：`agent-tool-recipes` 读取 `security.tools_dir` 下的 YAML 与 `security.tools` 内联配方，支持位置参数、flag、template、additional_args、allowed exit codes、超时、取消与输出截断；`query_execution_result` 直接查询持久化工具执行记录
- Run 持久化：异步 Run 写入 `agent_async_runs`，每个事件按序写入 `agent_run_events`；支持 `Idempotency-Key` 重放与请求指纹冲突检测，服务重启后将未完成 Run 标记为 `interrupted`，状态与事件接口可从 SQLite 回放；真实工具执行生命周期同步写入 `tool_executions`，异常结束的未完成调用标记为 `orphaned`

## Rust 主服务

`csai-server` 是后端迁移的服务入口。它读取现有 `config.yaml` 中的 `server`、`database`、`auth`、`ai`、`openai` 和 `agent` 配置，并直接打开现有 SQLite 数据库；首次连接空数据库时会载入完整产品 schema。

```sh
cargo run -p csai-server -- --config config.yaml
```

也可用 `--host`、`--port` 覆盖监听地址。`run.sh` 执行 release 构建并默认传入 `--https`；`./run.sh --http` 强制明文 HTTP。首次创建空数据库时，可通过 `CSAI_ADMIN_PASSWORD` 指定初始管理员密码；未设置时会生成一次性密码并输出到 stderr。忘记密码时可执行 `./run.sh --reset-admin-password`（或 `csai-server --reset-admin-password`）。密码哈希兼容现有 bcrypt 与旧版 `sha256` 格式。

已迁移的核心能力：

服务端架构：`server.rs`、`compat.rs` 与 `asm.rs` 已按领域拆分为 `server/*`、`compat/*`、`asm/*` 子模块，根文件只保留路由装配、共享类型与稳定重导出；C2、ASM、Plugin、机器人、系统更新、深测 worker 等运行态状态统一归入 `AppState` 持有，避免模块级静态状态在测试与多实例场景中互相污染；敏感配置与状态文件统一经同目录临时文件、`fsync`、权限设置和原子重命名发布，避免中断后留下半文件。

- 会话鉴权：`POST /api/auth/login`、`POST /api/auth/logout`、`GET /api/auth/validate`、`POST /api/auth/change-password`
- RBAC 身份与权限：`GET /api/rbac/me`，权限从现有 `rbac_*` 表读取，资源范围按 `all` / `assigned` 生效
- RBAC 管理：角色、用户与资源授权的完整 CRUD（`/api/rbac/roles`、`/api/rbac/users`、`/api/rbac/resource-assignments`），以及元数据、资源枚举接口
- RBAC 会话安全：修改密码、禁用/删除用户或调整角色后撤销受影响用户的现有会话；内置管理员与内置角色禁止删除
- 对话管理：`GET/POST /api/conversations`、`GET/PUT/DELETE /api/conversations/{id}`、置顶和项目绑定
- 项目工作区：`GET/POST /api/projects`、项目详情/更新/删除、仪表盘摘要、统计与项目会话列表
- 项目事实板：事实 CRUD、弃用/恢复、证据关联、事实关系边，以及按访问范围过滤的项目查询
- 运维能力与健康巡检：`GET/PUT /api/config/operations`、`GET /api/config/operations/sandbox`、`GET /api/config/operations/health`，持久化风险开关、正文上限、保留期、私网访问策略与任务容器资源限制，并返回 Docker 可用性、主密钥姿态及各执行入口控制状态
- HTTP 证据与重放：`GET /api/evidence`、`POST /api/evidence/request`、`POST /api/evidence/import`、`GET /api/evidence/review`、`GET/DELETE /api/evidence/{id}`、`GET /api/evidence/{id}/export`、`POST /api/evidence/{id}/bind`；原始正文使用部署密钥以 AES-256-GCM 加密落库并保存 SHA-256，认证头脱敏，列表权限过滤在 SQL 分页前完成，漏洞绑定批量查询复用同一可见性 SQL，不再逐记录鉴权，支持脱敏导出与会话复盘时间线
- 证据请求安全：仅允许 HTTP(S)，默认拒绝环回、私网、链路本地、CGNAT、保留地址、IPv4-mapped IPv6 与 `localhost.` 域名解析结果；显式开启 `allow_private_http` 才允许私网/本机目标，请求不自动跟随重定向
- 加密备份与校验：`GET /api/config/backup`、`POST /api/config/backup/export`、`POST /api/config/backup/inspect`；导出 `CSAIBKP1` 加密归档（Argon2id + 分块 AES-256-GCM），SQLite 使用 `VACUUM INTO` 一致性快照，普通文件记录大小与 SHA-256，拒绝路径穿越、重复项、符号链接和特殊文件，并排除本地 `secret.key` / `secrets.key`
- 资产库：批量导入与去重、分页筛选、统计、批量更新/删除、项目绑定和资产事实查询所需的数据接口
- 漏洞库：创建、筛选分页、严重度/状态统计、更新、归档、删除和批量筛选删除
- 系统配置：读取/合并更新现有 YAML，密钥递归脱敏与占位回填，保留未知业务配置段并原子写入备份；`secrets.key` 不永久缓存在进程中，每次使用时重新校验并修复 `0600` 权限，密钥文件替换后立即生效
- 配置辅助接口：工具发现与 schema、已配置模型列表，以及显式返回重启状态的配置应用接口
- 运行记录与审计：工具执行监控/统计/删除、Token 用量汇总与拆分、消息过程详情、审计日志筛选/汇总/导出，以及按轮次删除对话
- 知识库：Markdown 知识项文件与 SQLite 双写、分类分页、关键词与本地向量检索、索引补齐/重建、目录扫描、检索日志及统计
- 配置目录：角色配置 CRUD 与独立 YAML 文件、Markdown Agent front matter 管理、Skills 包创建/更新/删除、文件树与包内文件读写、统计清理
- 文件工作区：对话附件 multipart 上传、分页筛选、下载、带 SHA-256 版本冲突检测的文本编辑、重命名、目录创建、ZIP 导出删除；兼容 reduction、workspace 与 conversation artifact 虚拟路径，并按 `chat:read` / `chat:write` / `chat:delete` 授权以及目标对话访问权限校验
- 工作流基础：定义 CRUD 与版本递增、DAG/节点配置校验、确定性 Dry Run、规则草稿生成、运行详情、节点重放、待审批列表及审批结果恢复
- 通知中心：聚合 HITL 待审批、漏洞、失败工具执行与 C2 在线事件，按权限和资源范围过滤，持久化每用户已读状态
- OpenAPI 与结果聚合：动态提供 OpenAPI 3.0 规范，并按对话聚合消息、漏洞与执行结果
- 外部 MCP：配置 CRUD、HTTP/SSE 与 stdio 工具发现、启停状态、配置密钥脱敏，以及工具目录 SHA-256 信任基线和漂移检测
- 攻击链：基于真实工具执行和漏洞记录构建目标/工具/漏洞节点及关系边，持久化缓存并按对话权限重放或重建
- 工具守卫：可配置正则拦截规则、默认保护策略、嵌套参数与 URL 编码检查、ETag 并发版本控制、试匹配与配置持久化
- 联网搜索：DuckDuckGo、Brave、Tavily、DeepSeek 与 Keenable 适配，密钥脱敏与清除、出口代理校验、受限重定向与响应大小
- 资产测绘查询：FOFA、ZoomEye、Quake、Shodan 后端代理、分页与字段投影、环境变量密钥解析，以及自然语言到查询语法的确定性转换
- 工作流包：单工作流 ZIP 包的确定性导出、清单与 SHA-256 校验、安全预检、冲突摘要，以及带 UUID 幂等键的创建/覆盖/保留/另存导入；新建与另存工作流统一使用严格 ID 规则，历史包导入/导出保留不含路径分隔符和控制字符的安全兼容规则
- HITL：会话级审批配置、全局默认模式/审批方/超时、免审批工具白名单、审计 Agent 提示词、待审批列表、决策/忽略与审计日志
- 批量任务：队列与子任务持久化 CRUD、批量元数据/调度配置、按并发度调用 Rust Runtime 执行、暂停/重跑/单任务执行
- 单代理入口：`/api/agent`、`/api/agent/stream`、`/api/agent/runs` 复用 Rust Runtime
- 流式 Agent 接口：`/api/agent/stream`、`/api/multi-agent/stream` 返回真实 SSE，覆盖文本增量、工具调用、工具结果、HITL、最终响应、错误和完成事件
- 多代理执行：`deep` / `plan_execute` / `supervisor` 会加载对应 `agents/orchestrator*.md` 提示，实际挂载 `subagent`、`write_todos` / `Task*`、`transfer` 与 `exit` 控制工具；Plan Board 按对话原子持久化到 `.runtime/coordination`，强制单一 `in_progress`、无环依赖和 Run 隔离；`transfer` 真实调用隔离子代理并持久化 `running / completed / failed` 生命周期；`exit` 是 `plan_execute` / `supervisor` 的唯一完成出口，未完成计划、运行中的 transfer、过期 `planRevision` 或重复退出都会被拒绝，`exit.summary` 直接作为最终回复；子代理的阶段和工具进度会作为 `ToolProgress` 事件写入父 Run 与 `tool_executions.partial_output`，`/api/conversations/{id}/plan-tasks` 同时返回 `activeExecutions`，前端执行计划可显示实时子步骤；角色 YAML 的 `tools` 白名单必须显式允许所需控制工具，子代理不会继承控制工具，运行时还会拒绝未在当前 Run 暴露的已注册工具，机器人默认模式遵循 `multi_agent.robot_default_agent_mode`
- 资源隔离：非全局用户只能访问自己创建或通过 `rbac_resource_assignments` 获得授权的对话与项目
- Rust Runtime 同步执行：`POST /api/runtime/chat`
- Rust Runtime 异步执行：`POST /api/runtime/runs`，返回 `202` 与 `runId`
- 事件重放与实时输出：`GET /api/runtime/runs/{run_id}/events`，返回 `application/x-ndjson`，先重放历史事件再持续推送，最终输出 `completed` / `failed` / `timed_out`
- Run 控制：`POST /api/runtime/runs/{run_id}/control`，支持 `cancel`、`steer`、`approve`、`deny`
- 工具发现：`GET /api/runtime/tools`
- 验收 Mission：`GET/POST /api/runtime/missions` 列出或提交目标、验收标准与返工预算；`GET /api/runtime/missions/{mission_id}` 读取持久化 checkpoint；`GET /api/runtime/evidence?missionId=...` 查询该 Mission 的真实工具证据，普通 Run 仍可按 `runId` 或 `conversationId` 查询；前端入口为“智能体 → 任务验收”
- C2 管理：监听器、会话、任务、事件、Profile、结果文件和 payload API；`http_beacon`、`https_beacon`、`websocket`、`tcp_reverse` 均会真实监听并支持鉴权、任务领取、结果回传和优雅停止；HTTP/HTTPS 支持 AES-256-GCM 加密请求与响应、`X-Session-Token` 身份绑定、Profile 响应头、结果 blob 落盘以及 `/upload` / `/file` 文件任务，同时兼容 JSON/curl 明文客户端；HTTPS 支持自签或配置证书，监听器 implant token 以 AES-256-GCM 加密落库并兼容旧数据迁移；payload build 支持 `format: native`（原生 Rust，覆盖 HTTP/HTTPS、WebSocket、TCP）以及 Python/PowerShell bootstrap；原生版支持命令、目录、进程、上下行文件、截图、休眠、退出、端口转发、SOCKS5、内存加载与持久化任务，bash/Python/PowerShell/curl oneliner 仍可作为轻量部署方式
- C2 运行时保护：15 秒心跳 watchdog 将超时会话标为 `dead`，仅将离线 `exec`/`shell` 且超过原超时 30 秒的未完成任务标为 `failed`；`tcp_reverse` 同时只派发 1 个未审批阻塞任务；任务入队检查会话状态、`command_deny_regex` 与 `max_concurrent_tasks`；终态任务拒绝迟到结果覆写；运维设置的 `sleep_seconds`/`jitter_percent` 在心跳中保留不被 implant 默认值覆盖；WebSocket 连接注册表保证旧连接退出不会误退休新连接；事件列表、SSE 增量流和批量删除共享同一 SQL 权限过滤，支持多级别筛选，删除前整体鉴权且不再逐事件查询
- WebShell：连接 CRUD、连接测试、执行历史、命令执行、文件读写，支持 UTF-8、GBK、GB18030 与 base64 输出解码
- 机器人：一次性绑定码、绑定管理、消息测试、微信 iLink 配对状态、企业微信验签与 AES-256-CBC 加解密、钉钉/飞书回调入口；后台运行时覆盖 Telegram、微信 iLink、Slack Socket Mode、Discord Gateway、钉钉 Stream、飞书 Long Connection 与 QQ 官方机器人 Gateway，并持久化漏洞主动告警队列、指数退避和最多 5 次重试
- 项目凭据：AES-256-GCM 加密存储、随机 96-bit nonce、版本化密文格式、脱敏视图和撤销
- 终端与 MCP：终端执行、SSE 输出、WebSocket 会话，以及 `/api/mcp` 兼容入口
- Plugin Hub：内置/自定义目录、Manifest 与安装计划 JSON Schema 校验、GitHub 来源检查、Release/Git/容器安装驱动、后台操作队列与幂等键、Native 进程和 Docker Compose 生命周期、健康检查与日志 JSON/SSE、一次性 Embed ticket 与持久化 Cookie 会话路径代理、LLM 网关协议转换及供应商鉴权替换、模型绑定与并发/RPM/Token 配额；45 秒一次性 ticket 在 SQLite 中仅保存 SHA-256 摘要并通过原子删除消费，交换后的会话同样仅保存摘要，服务重启后仍可使用并在过期或 generation 变化时失效
- Plugin 生命周期保护：运行时租约与后台调度、操作幂等键 actor/digest 校验、升级 `data/` 快照与失败回滚、重启恢复与健康观察、容器/native 版本停止清理，以及 Bearer Token / JSON 凭据 / DSN 日志脱敏；插件密钥、secret file、配置模板和 Compose 文件均原子写入并限制为 `0600`，损坏的既有 `secrets.json` 会被拒绝而非静默覆盖
- 深度测评状态机：支持 `start`、`continue-stopped`、`reopen`、`restore`/`archive`、`pause`/`cancel`、`guidance`/`answer`、`runtime-config`、`retry`、`reconcile`、`resolve-deadlock` 与 `intent-pause`/`intent-resume`/`intent-priority`/`intent-guidance`/`intent-unblock`/`intent-retire`；步骤级依赖就绪、死锁诊断、人工暂停、撤下与回执核对均持久化在任务 `steps` 中；`reopen` 新意图会校验 ID、文本长度、依赖存在性、已撤下前置与重复方向，旧客户端带核对确认的 `retry` 统一转为只解除核对状态；运行中的自动执行只允许当前执行者补充或调整意图；worker 任务写入以 `revision` 条件更新（CAS）拒绝过期覆盖，每次执行携带随机 `run_token`，旧 worker 或过期回执不能提交到新一轮执行；`/intents` 与 `GET /api/deep-assessments/{id}?step_limit=...` 返回分页队列、状态计数、`stall` 诊断与 `review_count`
- 存储与更新：存储状态、去重清理预检/确认，以及系统更新检查、快进应用、Rust release 构建安装、二进制/源码回滚、来源配置、任务记录和优雅重启
- 静态前端：从 `server.static_dir` 托管现有前端资源，支持 SPA fallback、`/api-docs` 跳转和 API 404 JSON 响应
- 健康检查与监控：`GET /health`、`GET /healthz`、`GET /readyz`，以及 `GET /metrics` Prometheus 文本指标；设置 `CSAI_METRICS_TOKEN` 后指标接口要求 Bearer Token

Runtime 直接持有 Rust `agent-builtin-tools` 注册表及 `agent-tool-recipes` 配方工具。默认内置工具为 `read_file`、`write_file`、`list_files`、`grep`，全部限制在 `agent.workspace_root_dir` 内并阻止路径穿越与符号链接逃逸：

产品 Runtime 默认启用 80 条消息 / 160,000 字符的滑动窗口压缩、工具输出隔离与 `.tool-output` 落盘、`.runtime/tool-executions.jsonl` 持久化回执、`.runtime/evidence.jsonl` 证据账本、`.runtime/missions.jsonl` Mission checkpoint 以及步数收尾。`query_execution_result` 会读取 `tool_executions` 中的真实执行结果，并支持按行过滤和分页。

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

### 生产监控与验收

Prometheus 抓取示例和告警规则位于 `ops/prometheus/`：

- `ops/prometheus/scrape-example.yml`：抓取 `/metrics`，令牌通过受限文件传入；
- `ops/prometheus/cyberstrike-alerts.yml`：覆盖服务/数据库不可用、5xx 比例、平均延迟、高 in-flight、工具失败率、卡住的执行、Run 中断与失败率。

设置 `CSAI_METRICS_TOKEN` 后，抓取端必须发送相同 Bearer Token；`/healthz` 与 `/readyz` 保持公开。

本地完整质量门禁：

```sh
bash scripts/run-production-acceptance.sh
```

脚本依次运行 Rust workspace 测试、Clippy、两个原生 C2 重型测试、前端构建与多语言严格审计。针对已部署实例运行生产验收：

```sh
CSAI_ACCEPTANCE_PASSWORD='<admin-password>' \
  bash scripts/run-production-acceptance.sh --live \
  --base-url https://127.0.0.1:8080 --insecure --provider-smoke
```

生产验收脚本会检查 `/healthz`、`/readyz`、`/metrics`、登录、Mission 列表、并发负载与稳定性，执行一次 `CSAIBKP1` 导出和口令校验，并在 `--provider-smoke` 下通过当前默认模型执行一次真实 Runtime 对话。备份恢复采用离线模式：脚本验证归档可解密且清单完整，实际恢复前仍需停止服务、保留原 `data/` 与主密钥，再按清单恢复。

离线解包使用服务二进制，不需要启动数据库：

```sh
CSAI_BACKUP_PASSPHRASE='<backup-passphrase>' \
  ./rust/target/release/csai-server \
  --restore-backup backup.csai-backup \
  --restore-to /tmp/csai-restore
```

恢复目标必须是空目录或尚不存在；工具会校验归档头、口令、清单、逐文件 SHA-256 和路径安全，提取 `data/`、`workspace/` 等逻辑根并写出 `manifest.json`。确认内容后，停止目标服务，保留原 `data/` 与主密钥，再按清单中的 `roots` 映射离线替换。

### 迁移状态与边界

`csai-server` 已覆盖认证、RBAC、资源隔离、对话、项目/资产/漏洞、工作流、深度测评、ASM、C2、WebShell、机器人、深度测评报告接口、知识库、文件工作区、配置目录、通知、MCP、攻击链、终端、系统更新、审计监控、Plugin Hub、静态前端和原生 Agent 执行主链路。旧版运行代码、启动分支与专属脚本已从仓库移除。

以下能力保留明确的运行环境边界：

- Plugin 的 Release/Git 制品必须由插件仓库提供可验证的入口或资源；容器驱动要求本机可用 Docker 与 Docker Compose，服务不会代为安装或提供插件二进制。
- Plugin Embed 的一次性 ticket 固定 45 秒过期且只能原子消费一次；交换后的 Cookie 会话固定 7200 秒过期，并在插件 generation 变化后立即失效。
- `http_beacon` 不提供 TLS 链路加密，生产环境应使用 `https_beacon` 或前置 TLS；需要协议帧加密时可使用 `https_beacon`、`websocket`、`tcp_reverse`，HTTP/HTTPS 也支持 AES-256-GCM 加密载荷。
- C2 原生 Rust payload 构建要求服务运行环境同时具备 `rustc`、`cargo` 与目标工具链（交叉编译还需对应目标链接器）；`slim` / `kali` Docker 镜像不内置 Rust 工具链，默认使用 Python/PowerShell bootstrap，或为部署环境挂载/安装工具链后再选择 `format: native`。未安装目标时会返回明确错误，不会伪造构建成功。
- 系统更新要求服务从 Git worktree 运行且执行环境具备 Rust 工具链；更新只负责源码、release 二进制和进程内重启，容器编排、systemd/supervisor 等外部守护与主机级灾备仍由部署环境负责。
- 机器人长连接依赖各平台外网、应用凭据与订阅配置；主动漏洞告警只会向已启用且已绑定接收方的机器人平台投递。
- 备份接口只负责加密导出与清单校验/暂存，不在线替换数据库；恢复前应备份目标实例的 `data/` 与 `secret.key`（或保留 `CSAI_SECRET_KEY`），停止服务后按备份清单离线恢复并运行 `PRAGMA integrity_check`，且归档不包含外部 ASM、远端 MCP、第三方插件独立数据库或容器卷、MITM CA 及网卡级自动抓包。

因此，Rust 服务现在是完整后端 API、Agent 主链路、Plugin Hub 与 C2 的唯一运行时实现。

## 宿主协议

默认通过 stdio JSONL 运行：

```sh
cargo run -p agent-host -- --stdio
```

`--stdio-bridge` 是供外部宿主嵌入的模式：模型选择、凭据和网关地址随每次 Run 传入（`AGENT_PROVIDER=auto` 按 `model.provider` 路由到 DeepSeek / OpenAI / Anthropic），所有工具调用回传给嵌入进程执行，Rust 进程不直接执行工具。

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

## 验证

```sh
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p agent-runtime --example echo
cargo run -p csai-server -- --config ../config.yaml
```

两个需要真实编译并运行原生 payload 的重型测试默认标记为 `ignored`，发布验收时显式执行：

```sh
cd rust
cargo test -p csai-server --lib c2::tests::native_beacon_template_compiles_for_the_host --locked -- --ignored --nocapture
cargo test -p csai-server --test server_api native_rust_beacon_runs_real_encrypted_http_task --locked -- --ignored --nocapture
```

`DeepSeekProvider` 通过 `DEEPSEEK_API_KEY` 和可选的 `DEEPSEEK_BASE_URL` 接入真实模型：

```sh
DEEPSEEK_API_KEY=sk-xxx DEEPSEEK_MODEL=deepseek-chat \
  cargo run -p agent-runtime --example deepseek
```

默认示例仍使用 `EchoProvider` 和内存会话存储，不依赖网络和真实模型密钥。
