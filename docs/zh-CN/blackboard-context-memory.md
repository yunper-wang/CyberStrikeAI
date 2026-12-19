# Rust 上下文与项目续接记录

[返回中文文档](README.md)

仓库中唯一的 Agent Runtime 实现是 Rust Runtime。

## 上下文分层

- 完整对话轨迹保持不变。Runtime 只向模型发送有界的上下文投影，不改写已保存的原始轨迹。
- `SlidingWindowCompactor` 提供确定性的裁剪与摘要；`ModelSummarizingCompactor` 调用已配置模型生成有界摘要，同时保留最近消息。
- 每次成功压缩都会发出 `RunEvent::ContextCompacted`，记录压缩前后的消息数量与摘要。`csai-server` 将 Run 事件持久化到 `agent_run_events`。
- `agent-session` 提供内存与 JSONL 会话存储；HTTP 服务还会把对话和消息持久化到 SQLite。

## 项目记忆

`note/context-*` 键保留给宿主生成的续接记录。项目事实接口禁止创建、改写或删除这些系统键。模型生成的摘要属于工作上下文，不是新的用户指令，也不会自动升级为已确认的项目事实。

## 恢复

服务重启后，未完成的异步 Run 会标记为 `interrupted`。已持久化的 Run 状态和事件仍可查询，但服务不会静默重新执行被中断的 Run。启用持久化工具执行存储时，未完成回执保持 `uncertain`，重试前必须核对实际结果。

## 源码锚点

- 上下文压缩：`rust/crates/agent-runtime/src/context.rs`
- Run 事件：`rust/crates/agent-core/src/event.rs`
- 会话存储：`rust/crates/agent-session/src`
- Run 持久化与回放：`rust/crates/csai-server/src/db.rs`、`runtime.rs`
- 保留的项目记忆键：`rust/crates/csai-server/src/server.rs`
