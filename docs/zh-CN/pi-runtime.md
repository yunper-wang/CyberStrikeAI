# Agent 运行时（Rust 默认 / 旧 Go + Pi 兼容）

CyberStrikeAI 默认由 `csai-server` 内置的 Rust 原生 Agent Runtime 执行模型循环、工具循环、会话、压缩与证据链路。本文继续说明旧 Go + Pi 兼容路径、`--engine go` 下的 Pi Worker，以及 Go 宿主通过 stdio bridge 调用 Rust `agent-host` 的选项。默认 Rust 服务的完整架构、Provider、内置工具与宿主协议见 [`rust/README.md`](../../rust/README.md)。

旧路径维护时优先使用当前锁定版本的 Pi SDK 公共接口。只有需要项目权限、业务记录或兼容行为时，才在宿主或 Worker 增加逻辑。

## 旧 Go 路径构建与使用

需要 Go（版本见 go.mod）和 Node.js >=22.19。

```sh
bash scripts/build-pi-runtime.sh
go build -o cyberstrike-ai ./cmd/server
```

`run.sh` 和服务自更新的构建步骤都会准备 Pi。构建使用锁文件和 `npm ci --ignore-scripts`；发布到 `runtime/pi/.builds/<源码指纹>/` 后才会被选用。正在运行的 Worker 使用原来的依赖目录；源码回滚时选择对应旧指纹的包。缓存属于构建产物，不提交到 Git。部署时需保留运行时源码和已构建的匹配包，或在目标机器重新构建；只复制 Go 二进制不足以运行 Pi。

```yaml
agent_runtime:
  engine: pi
  node_path: node
  worker_path: ""
  session_dir: data/pi-sessions
```

`worker_path` 是管理员的显式覆盖，适合开发或独立打包。留空使用源码指纹校验后的构建包。

旧 Go 宿主也可以把执行内核切换为 Rust 原生 Runtime：

```sh
bash scripts/build-rust-runtime.sh
```

```yaml
agent_runtime:
  engine: rust # 仅旧 Go 宿主读取；--engine go 时默认 pi
  rust_binary: "" # 留空自动探测 rust/target/release/agent-host 或 runtime/rust/agent-host
```

旧 Go 宿主的 Rust 桥接模式下，Go 仍负责模型渠道配置、工具执行、HITL、沙箱和证据；`agent-host` 只运行 Agent 循环，通过 stdio JSONL 把模型请求和工具回调转回 Go。模型凭据按每次 Run 传入 Rust，不写入 Rust 进程环境。`engine` 只影响旧 Go 宿主，支持 `pi` 与 `rust`，其默认值仍为 `pi`。独立运行的 `csai-server` 不经过该桥接，而是直接持有 Rust 内置工具和运行链路。

Rust 引擎支持 DeepSeek、OpenAI 兼容 Chat Completions 与 Anthropic Messages；模型请求支持同渠道指数退避重试与备用渠道切换；`native_workflow` 会把会话写入会话目录下的 `native-session.json`，重启后用宿主执行回执修复未落盘的工具结果，并支持完成工具与收尾窗口；工具结果图片会在同一 Run 内回传给声明支持图片输入的模型。Go 的历史消息结构暂不持久化工具图片，因此跨 Run 续跑时图片不会从数据库历史恢复。

### 灰度与回滚

`run.sh` 默认启动 Rust `csai-server`；只有显式使用 `--engine go` 时才进入旧 Go 宿主。旧宿主灰度时保持 Pi Worker 与 Rust `agent-host` 同时可用：

1. 先用 `bash scripts/build-rust-runtime.sh` 构建，确认二进制与 Pi Worker 都能启动；用 `engine: rust` 的回声模型和合成工具做一轮烟雾验证，再抽样对比重试、备用渠道、审批、取消与执行回执。
2. 只在试点环境切换 `agent_runtime.engine: rust` 并重启，观察 `auto_retry_start`、`model_failover`、`segment_wrapup_start`、`yielded`／`incomplete` 与工具结果不确定事件；不要仅按“请求成功”判断健康。
3. 出现兼容性或稳定性问题时，把 `agent_runtime.engine` 改回 `pi` 并重启即可回滚。Go 数据库、权限、工具记录与证据结构没有为 Rust 另建迁移；Pi 会话文件仍使用原有目录，Rust 的原生会话文件名为 `native-session.json`，不会覆盖 `session.jsonl`。
4. 回滚后继续任务前，先核对遗留的未提交工具回执；系统不会自动重放状态未知的调用。确认后可从 Go 会话历史重建 Pi 上下文，或在保持 `engine: rust` 的情况下恢复原生工作流会话。

源码安装拉取 Worker 修复后，请在该安装目录执行 `bash scripts/build-pi-runtime.sh` 再重启服务。如果设置了 `agent_runtime.worker_path`，请确认它指向新构建。保留原有会话文件：Worker 会在发送 OpenAI 兼容请求时整理被插话打断的工具批次。

模型请求使用 HTTP/1.1，遵循服务进程环境里的 `HTTP_PROXY`、`HTTPS_PROXY` 和 `NO_PROXY`。重定向只允许在原站点内跳转，避免模型凭据外传。

针对部分 Chat Completions 网关省略 `finish_reason` 的情况，Worker 在已经收到文本且 SSE 明确发送 `[DONE]` 时补充文本结束事件，避免 Pi 将其误报为 `Stream ended without finish_reason`。补充事件带有 `_cyberstrike_compat: done_without_finish_reason` 标记，便于在模型诊断记录中区分。连接直接关闭、空响应、仅思考、拒答、工具调用或错误事件不会据此补全；原有 `length`、`content_filter` 等结束原因保持不变。若仍报错，需要检查实际流式响应是否完整，仅验证非流式 API 可用不足以排除断流。

非 OpenAI 官方渠道的 Chat Completions 请求使用 `system` 发送系统指令，避免启用思考后被 Pi 自动改成部分兼容接口不支持的 `developer` 角色。推理控制参数由 Pi 原生按协议与 `compat.thinkingFormat`（如 `deepseek`、`openai`、`qwen`、`qwen-chat-template`、`chat-template`、`zai`、`openrouter`、`together`、`string-thinking`；`output_config_effort` 继续经 `extra_request_fields` 下发 `output_config`）以及 `thinkingLevelMap`（保留 `xhigh`/`max` 原样下发，已知支持 `none` 的官方 OpenAI 模型在关闭时映射 `off -> none`）统一生成，Go 不再重复双写 `thinking` 或 `reasoning_effort`；`mode: auto` 且未配置 `effort` 时不附加推理参数，沿用服务端默认行为。主模型、备用模型及后台生成共用同一套映射。OpenAI 官方渠道和 Responses／Anthropic 原生协议保留 SDK 的角色与推理处理。外部 MCP 工具在传入 Pi 时携带服务器 `namespace`，供 `codemode`（`api()` 与延迟工具命名空间清单）及 `tool_search` 原生分组。

新服务会在接受请求前补建缺失的匹配 Worker 并检查启动握手，因此首次从 Eino 升级时，即使旧更新器只编译 Go，也能准备运行组件。补建需要 Node.js >=22.19、npm 和锁定的 npm 依赖下载渠道；失败会阻止启动并提示修复方法。已有匹配构建包时不再安装依赖。

## 执行边界

- 聊天、机器人、批量任务、工作流 Agent 节点通过统一调度入口进入配置的运行时（默认 Pi，可切换 Rust）。正式单代理路由为 `/api/agent`、模式值为 `single`；旧路由与模式只做输入兼容，执行不再固定为 Pi。
- Go 管理每次调用的 Worker／Rust 进程，转发流式事件和工具回调；补充指令进入运行时队列，取消由运行时和 Go 分别停止模型请求和宿主工具。同一进程中的相同会话存储串行访问，不同会话独立运行。
- Worker 使用显式模型、内存凭据和资源加载器，不自动发现个人 Pi 配置、全局插件或默认文件／Shell 工具。
- 工具较多时使用 Pi 原生 tool_search 按需加载，减少模型一次接收的工具定义。TaskCreate／Update／Get／List 和 write_todos 继续写入现有对话任务板。
- MCP、文件和 Shell 工具回到 Go，经角色过滤、HITL 和现有执行监控处理。子代理工具集合受主代理集合约束。
- Deep 使用任务委派；Supervisor 提供专家委派和 exit；Plan-Execute 使用计划记录与执行子代理。最终文本仍需通过既有证据验收。
- 上下文窗口和输出上限沿用渠道设置，包括 local profile；输入预算用于 Pi 压缩阈值。压缩后的模型上下文和完整会话记录分别保留。

## 数据与兼容

- 旧配置中的 `agent_runtime.purge` 在加载时忽略，在保存系统设置时移除。
- Pi 的 `SessionManager` 直接读写模型会话及压缩记录。新会话使用固定的 `session.jsonl`；已有会话沿用 `current-session` 指向的原文件，已有证据路径仍可使用。回滚到旧 Worker 时，新格式会话的上下文会从宿主传入的历史重建，原有 Pi 压缩记录不会加载。
- SQLite 保存业务状态、工具记录和交付证据。删除轮次时清除该对话所有模式及子代理的 Pi 会话，并递增数据库会话版本；后续请求从剩余消息重建上下文，旧 Worker 迟到写回的文件不会被恢复。运行中的任务须先停止再删轮次。
- 会话目录变更会在数据库保留历次目录，重启后删除对话或轮次仍会清理新旧目录；清理失败不会报告删除成功。
- 每次实际调用都有独立的运行期传输 ID；模型复用自身的 tool-call ID 不会吞掉新调用。同一个传输 ID 重发时复用已完成结果；不同参数复用同一个传输 ID 会被拒绝。
- 进程中断后，未提交结果的调用标记为结果不确定。系统不把它自动当成成功，也不直接重放它；继续前须核对执行记录。这不是跨所有外部系统的“恰好一次”保证。
- Eino 执行内核、模型适配、桥接和依赖已全部删除。`engine` 接受 `pi`（默认）或 `rust`；旧 `eino_skills`／`eino_middleware` 配置可迁移读取，保存使用 `skills`／`runtime`，旧 callbacks 设置删除。
- Workflow 已使用原生 DAG 和 JSON 检查点。旧 Eino Workflow 二进制检查点不能由新版直接恢复；升级前应完成旧工作流，或导出材料后建立新的 Pi 任务。新检查点记录图指纹和执行中的节点，拒绝用已修改的图或结果不确定的节点自动续跑。
- 知识库使用自身 Document、切分、Embedding HTTP、向量检索、查询扩展和重排流程。向量与表结构保持兼容，新索引准备成功后在事务中替换旧行。
- 本地测试和源码集成不等于真实模型、真实任务的长时验收。当前尚无拒答率、发现率或成本改进的实测结论。

## 回归

```sh
cd runtime/pi
npm ci --ignore-scripts
npm run build
npm test
cd ../..
go test -race ./internal/agentruntime ./internal/multiagent ./internal/workflow ./internal/knowledge
go test ./...
npm run --prefix web/frontend build
```

SDK 集成测试使用本地模拟模型和无副作用的工具夹具，覆盖 OpenAI／Claude 动作建议、审批编辑、子代理工具边界、流式输出、取消、进程中断及备用模型切换。

2026-11-11 已用现有默认模型完成一次隔离回声工具闭环：模型调用 echo，Go 执行后返回 PONG，Pi 正常结束。该验证只使用合成消息和回声工具，未执行安全测试或更改生产服务；不代表长任务、全部模型渠道或效果指标已验收。

新安装示例的 update.repo 指向 Sycun/CyberStrikeAI；现有安装需单独核对更新来源。本次源码迁移不修改运行中的生产配置。
