# CyberStrikeAI Rust Agent Runtime

这是 CyberStrikeAI 的 Rust 原生 Agent Runtime。Go 业务和现有 Pi Worker 暂不受影响。

## 结构

| crate | 职责 |
| --- | --- |
| `agent-core` | 消息、模型、工具、Run 请求、事件、错误 |
| `agent-provider` | `ModelProvider` 抽象、统一流式事件、测试用协议脚本 Provider |
| `agent-tools` | `ToolExecutor`、工具注册表、HITL 审批策略、JSON Schema 校验、幂等执行回执与 JSONL 持久化 |
| `agent-session` | `SessionStore` 抽象、内存实现与 JSONL 会话持久化 |
| `agent-runtime` | Run 状态机、工具循环、取消、steering、压缩、虚拟工具、子代理与 Workflow |
| `agent-host` | JSONL stdio 与 HTTP 宿主适配层 |

## 已实现

- 统一 `RunRequest` / `RunEvent` / `RunOutcome`
- `ModelProvider` 流式文本、推理、工具调用增量和 usage 事件
- `DeepSeekProvider`：Chat Completions SSE、`reasoning_content`、工具调用、usage、同源重定向限制
- `OpenAIProvider`：Chat Completions SSE、工具调用、usage，兼容 OpenAI API 与同源网关
- `AnthropicProvider`：Messages API SSE、工具调用、`tool_result` 合并、usage
- 图片输入：DeepSeek / OpenAI 使用 `image_url` data URL，Anthropic 使用 base64 image block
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

## 宿主协议

默认通过 stdio JSONL 运行：

```sh
cargo run -p agent-host -- --stdio
```

stdin 接受两类记录：

```json
{"type":"run","request":{ }}
{"type":"control","run_id":"run-1","action":"approve","execution_id":"run-1:call-1"}
```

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
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p agent-runtime --example echo
```

`DeepSeekProvider` 通过 `DEEPSEEK_API_KEY` 和可选的 `DEEPSEEK_BASE_URL` 接入真实模型：

```sh
DEEPSEEK_API_KEY=sk-xxx DEEPSEEK_MODEL=deepseek-chat \
  cargo run -p agent-runtime --example deepseek
```

默认示例仍使用 `EchoProvider` 和内存会话存储，不依赖网络和真实模型密钥。
