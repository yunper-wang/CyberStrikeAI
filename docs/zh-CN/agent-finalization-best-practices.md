# Rust Agent 运行收尾与任务验收

Rust Runtime 会为每个 Run 发出明确的终止事件。助手文本只是候选结果，不能用普通文本覆盖 `RunFailed` 或 `Cancelled` 状态。

## 单次运行

Rust Runtime 与 `csai-server` 统一处理单代理、子代理、机器人和相关任务入口：

- 迭代上限、失败、取消和等待状态不得被普通文本覆盖为完成。
- 未完成的工具 execution ID 会保留为 `in_flight` 或 `uncertain`，服务重启后不会静默重放。
- 需要实际执行的请求必须具有已完成的工具证据。
- 空文本和占位回复不能当成成功交付。
- 主代理汇总子代理结果；子代理一句“完成”不能替代原始执行记录。

过程事件、思考、工具输出与最终交付分开记录。退出工具的 final_result 仍经过宿主验收，不能绕过这些规则。

实现：`rust/crates/agent-runtime/src/runtime.rs`、`rust/crates/agent-core/src/event.rs`、`rust/crates/csai-server/src/runtime.rs`。
