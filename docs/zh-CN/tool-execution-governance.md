# 工具执行治理

[返回中文文档](README.md)

本文说明 Rust Agent Runtime 如何校验、审批、记录、取消和恢复工具调用。

## 执行模型

Runtime 按以下循环执行模型工具调用：

1. Provider 返回助手文本和零个或多个工具调用。
2. Runtime 校验工具名称，并按工具输入 JSON Schema 校验参数。
3. 审批策略与 HITL 流程给出 `approve`、`deny`、超时或取消结果。
4. Runtime 生成稳定 `execution_id`（`{run_id}:{call_id}`），记录 `in_flight`，执行工具并校验结构化输出 Schema。
5. 成功或普通失败记为 `completed`；取消或进程中断记为 `uncertain`。工具结果回传模型后继续循环。

非法参数会在审批、执行和回执写入前被拦截。非法结构化输出会作为失败工具结果回传，并且不会在相同 `execution_id` 下重新执行。

## 执行回执

`agent-tools` 定义 `ToolExecutionStore` 契约及追加式 JSONL 实现：

- 状态包括 `in_flight`、`completed`、`uncertain`；
- 写入执行 `flush` 与同步后再继续；
- JSONL 尾部截断可在不丢失已完成回执的前提下修复；
- 重新打开存储时，未完成的 `in_flight` 会恢复为 `uncertain`；
- Runtime 不会自动重放 `uncertain` 执行，而是要求先核对真实副作用。

Runtime 提供 `with_execution_store`；需要持久化回执的调用方应显式启用 `JsonlToolExecutionStore`。

## 审批、取消与超时

`ApprovalPolicy` 与 HITL 控制支持批准、拒绝和可配置审批超时。取消 Run 会立即停止等待；若工具可能已经产生副作用，回执会标记为 `uncertain`，而不是虚报 `completed`。

## 命令配方

本地安全工具可通过 `agent-tool-recipes` 加载 YAML 配方。配方支持参数映射、JSON Schema 生成、参数模板、退出码白名单、超时、取消，以及有界的 stdout/stderr 捕获（每路 2 MiB）。`query_execution_result` 只读取持久化执行数据，不会启动外部命令。

## 当前边界

- 远端 MCP 取消只是尽力通知，不能证明远端已停止工作；重试前应核对远端状态。
- Rust 服务不提供按任务创建 Linux cgroup 或 Windows Job Object 的进程隔离。生产环境应使用容器与操作系统隔离不可信工具进程。
- `csai-server` 会持久化 Run 状态和事件以便重启后查询，但中断的 Run 会标记为 `interrupted`，不会自动恢复或重放。

## 源码锚点

- Runtime 循环、审批与取消：`rust/crates/agent-runtime/src/runtime.rs`
- 执行存储契约：`rust/crates/agent-tools/src/lib.rs`
- JSONL 回执存储：`rust/crates/agent-tools/src/jsonl.rs`
- JSON Schema 校验：`rust/crates/agent-tools/src/lib.rs`
- YAML 工具配方：`rust/crates/agent-tool-recipes/src/lib.rs`
- Run 持久化：`rust/crates/csai-server/src/db.rs`、`runtime.rs`
