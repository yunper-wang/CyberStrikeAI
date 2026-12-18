# CyberStrikeAI Rust Agent Runtime

这是 Rust 原生 Agent Runtime 的第一阶段骨架。Go 业务和现有 Pi Worker 暂不受影响。

## 结构

| crate | 职责 |
| --- | --- |
| `agent-core` | 消息、模型、工具、Run 请求、事件、错误 |
| `agent-provider` | `ModelProvider` 抽象、统一流式事件、测试用协议脚本 Provider |
| `agent-tools` | `ToolExecutor`、工具注册表和未知工具错误归一化 |
| `agent-session` | `SessionStore` 抽象和内存实现 |
| `agent-runtime` | 单次 Run 的状态机、工具循环、取消、steering 队列、会话串行化 |

## 已实现

- 统一 `RunRequest` / `RunEvent` / `RunOutcome`
- `ModelProvider` 流式文本、推理、工具调用增量和 usage 事件
- `DeepSeekProvider`：Chat Completions SSE、`reasoning_content`、工具调用、usage、同源重定向限制
- 工具调用参数增量拼接与 JSON 校验
- 并发执行工具、按调用顺序回写结果
- HITL：`ToolApprovalPolicy` 标记需要审批的调用，Runtime 发出审批事件并等待控制通道回执
- 工具执行幂等：`ToolExecutionStore` 按 `execution_id` 复用完成结果，禁止自动重放未完成调用
- `JsonlToolExecutionStore`：执行回执追加写入日志并 `fsync`，重启后恢复，自动修复截断尾行
- 工具参数 JSON Schema 校验：执行前校验 `ToolSpec.parameters`，错误作为工具结果回给模型
- 取消令牌、流式取消、工具取消、partial text 保留
- 同一 `conversation_id` 串行，不同会话可并行
- `SessionStore` 会话读写抽象
- `JsonlSessionStore`：按会话落盘 JSONL，重启后可恢复历史
- `run_id + call_id` 生成确定性 `execution_id`

## 还没实现

- OpenAI / Anthropic Provider
- 工具审批超时策略与超时后的确定状态
- 上下文压缩和压缩恢复点（JSONL 会话事件日志已实现）
- `tool_search`、`codemode`、图片输入
- 多 Agent 委派和 Workflow
- 与 Go 宿主的 HTTP / stdio 适配层

## 验证

```sh
cd rust
cargo test --workspace
cargo run -p agent-runtime --example echo
```

`DeepSeekProvider` 通过 `DEEPSEEK_API_KEY` 和可选的 `DEEPSEEK_BASE_URL` 接入真实模型：

```sh
DEEPSEEK_API_KEY=sk-xxx DEEPSEEK_MODEL=deepseek-chat \
  cargo run -p agent-runtime --example deepseek
```

默认示例仍使用 `EchoProvider` 和内存会话存储，不依赖网络和真实模型密钥。
