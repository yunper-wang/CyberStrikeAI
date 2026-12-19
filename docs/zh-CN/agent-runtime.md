# Agent Runtime

CyberStrikeAI 的唯一运行时实现位于 `rust/crates/agent-runtime`，并由 `csai-server` 直接承载。仓库不再包含 Go 或 Pi 运行路径，`run.sh --engine go` 已移除。

## 核心能力

- 流式模型请求与工具循环，支持 DeepSeek、OpenAI、Anthropic 和 Echo Provider。
- 工具审批（HITL）、超时拒绝、取消、steering、上下文压缩、`tool_search`、`codemode`、结构化子代理和 DAG 并行 Workflow。
- 工具输出隔离与 prompt-injection 风险标记、孤立 Tool 消息修复、未知工具近似建议及步数预算收尾。
- JSON Schema 输入／输出校验、确定性 `execution_id`、幂等工具回执、`JsonlToolExecutionStore` 和持久化 `EvidenceStore`。
- 验收 Mission 闭环：Worker 收集真实证据，独立 Reviewer 按验收标准输出 `met` / `unmet` / `unresolved`；宿主校验证据引用并拒绝伪造 ID、失败回执或非法结构，未通过时自动返工。
- Mission checkpoint 持久化：每轮保存 Worker 与 Reviewer 结果，中断恢复不会重跑已完成 Worker。
- `tools/*.yaml` 本地安全工具配方通过 `agent-tool-recipes` 加载并直接执行，不经过 shell 拼接。
- 异步 Run 持久化到 SQLite：状态写入 `agent_async_runs`，事件写入 `agent_run_events`；支持 `Idempotency-Key` 重放与重启恢复。
- 产品 API：`POST /api/runtime/missions`、`GET /api/runtime/missions/{mission_id}`、`GET /api/runtime/evidence?missionId=...`。
- stdio JSONL 与 HTTP 宿主协议由 `agent-host` 提供。

## 运行与验证

```sh
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p csai-server -- --config ../config.yaml
```

产品服务完整能力、配置项与已知运行边界见 [`rust/README.md`](../../rust/README.md)。多代理模式见 [单代理与多代理运行时](multi-agent-runtime.md)。
