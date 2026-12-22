# Agent Runtime

CyberStrikeAI 的唯一运行时实现位于 `rust/crates/agent-runtime`，并由 `csai-server` 直接承载。仓库不再包含旧版运行路径，`run.sh --engine go` 已移除。

## 核心能力

- 流式模型请求与工具循环，支持 DeepSeek、OpenAI、Anthropic 和 Echo Provider；Anthropic extended thinking 文本与 signature 可跨工具轮次完整回传。
- Provider 网络保护：响应头与 SSE 空闲超时均可配置，默认 120 秒；确定性 4xx 错误不再进入无意义重试，限流、超时和 5xx 错误继续按 Runtime 策略退避与故障切换。
- 工具审批（HITL）、超时拒绝、取消、steering、上下文压缩、`tool_search`、`codemode`、结构化子代理和 DAG 并行 Workflow。
- `tool_search` 不会隐藏文件/执行工具、编排控制工具或 `record_vulnerability` 等落库工具；内置业务工具在配置允许时直接可见。所有编排模式下，模型收到已确认漏洞后必须在最终回答前调用 `record_vulnerability`，漏洞管理读取持久化记录。
- 工具输出隔离与 prompt-injection 风险标记、孤立 Tool 消息修复、未知工具近似建议、工具暴露白名单强制执行及步数预算收尾。
- 多代理控制面：持久化 Plan Board（`write_todos` / `Task*`）、真实 `transfer` 生命周期、唯一终态 `exit` 与 Native Workflow 完成门禁；`exit.summary` 直接成为最终回答；子代理使用独立会话键但绑定真实父对话资源，并通过 `ToolProgress` 向父级流和计划 API 汇报当前步骤。
- JSON Schema 输入／输出校验、确定性 `execution_id`、幂等工具回执、`JsonlToolExecutionStore` 和持久化 `EvidenceStore`。
- 验收 Mission 闭环：Worker 收集真实证据，独立 Reviewer 按验收标准输出 `met` / `unmet` / `unresolved`；宿主校验证据引用并拒绝伪造 ID、失败回执或非法结构，未通过时自动返工。
- Mission checkpoint 持久化：每轮保存 Worker 与 Reviewer 结果，中断恢复不会重跑已完成 Worker。
- `tools/*.yaml` 本地安全工具配方通过 `agent-tool-recipes` 加载并直接执行，不经过 shell 拼接。
- 异步 Run 持久化到 SQLite：状态写入 `agent_async_runs`，事件写入 `agent_run_events`；支持 `Idempotency-Key` 重放与重启恢复。
- 对话过程详情持久化到 `process_details`：工具调用、工具结果、思考、规划、迭代与 HITL 事件在刷新后仍按时间线展示；`include_process_details=summary` 返回延迟加载摘要，展开时再读取完整参数与结果。
- 产品 API：`GET/POST /api/runtime/missions`、`GET /api/runtime/missions/{mission_id}`、`GET /api/runtime/evidence?missionId=...`。
- 产品前端：`智能体 → 任务验收` 展示 Mission 列表、持久化 checkpoint、独立复核 verdict 和真实工具证据，并支持提交新的验收 Mission。
- 生产观测：`GET /readyz` 检查 SQLite，`GET /metrics` 输出 Prometheus 指标；可选 `CSAI_METRICS_TOKEN` 保护指标端口。抓取与告警示例位于 `ops/prometheus/`。
- stdio JSONL 与 HTTP 宿主协议由 `agent-host` 提供；HTTP 模式公开 `/healthz` / `/readyz`，并在 SIGINT / SIGTERM 时取消活动 Run、优雅停机。

## 运行与验证

```sh
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p csai-server -- --config ../config.yaml
```

完整质量门禁与已部署实例验收：

```sh
bash scripts/run-production-acceptance.sh
CSAI_ACCEPTANCE_PASSWORD='<admin-password>' \
  bash scripts/run-production-acceptance.sh --live \
  --base-url https://127.0.0.1:8080 --insecure --provider-smoke
```

验收脚本覆盖并发负载、稳定性、`CSAIBKP1` 导出/解密校验，以及可选的默认模型真实 Runtime 对话。两个原生 C2 重型测试会真实编译并运行 payload，发布前需执行 `rust/README.md` 中的 `--ignored` 命令。

产品服务完整能力、配置项与已知运行边界见 [`rust/README.md`](../../rust/README.md)。多代理模式见 [单代理与多代理运行时](multi-agent-runtime.md)。
