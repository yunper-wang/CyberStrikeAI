# Tool Execution Governance

[Back to English docs](README.md)

This document describes how the Rust Agent Runtime validates, approves, records, cancels, and recovers tool calls.

## Execution model

The Runtime runs a model tool loop:

1. The provider returns assistant text and zero or more tool calls.
2. The Runtime validates each tool name and JSON arguments against the tool's input schema.
3. The approval policy and HITL flow resolve `approve`, `deny`, timeout, or cancellation.
4. The Runtime creates a stable `execution_id` (`{run_id}:{call_id}`), records `in_flight`, executes the tool, and validates the structured output schema.
5. A successful or failed result is stored as `completed`; cancellation or an interrupted process leaves an `uncertain` outcome. The tool result is returned to the model and the loop continues.

Invalid arguments are rejected before approval, execution, or receipt creation. Invalid structured output is returned as a failed tool result and is not re-executed under the same `execution_id`.

## Execution receipts

`agent-tools` defines the `ToolExecutionStore` contract and an append-only JSONL implementation:

- records use `in_flight`, `completed`, and `uncertain`;
- writes are flushed and synchronized before execution continues;
- a truncated final JSONL record is repaired without discarding completed receipts;
- reopening a store turns unfinished `in_flight` records into `uncertain`;
- the Runtime refuses to automatically replay an `uncertain` execution and asks the caller to verify the external effect first.

The Runtime exposes `with_execution_store`; callers that require durable receipts should enable `JsonlToolExecutionStore` explicitly.

## Approval, cancellation, and timeout

`ApprovalPolicy` and HITL controls support approve, deny, and configurable approval timeout. Cancelling a Run stops waiting immediately. If cancellation occurs while a tool may already have side effects, the receipt is marked `uncertain` rather than `completed`.

## Command recipes

Local security tools can be loaded from YAML recipes through `agent-tool-recipes`. Recipes support mapped arguments, JSON Schema generation, argument templates, allowlisted exit codes, timeouts, cancellation, and bounded stdout/stderr capture (2 MiB per stream). `query_execution_result` reads persisted execution data and never starts an external command.

## Boundaries

- Remote MCP cancellation is best effort and does not prove that the remote server stopped work. Verify external state before retrying.
- The Rust service does not perform per-task Linux cgroup or Windows Job Object isolation. Production deployments should use container and OS-level isolation for untrusted tool processes.
- Run state and events are persisted by `csai-server` and survive restart, but interrupted Runs are marked `interrupted`; they are not automatically resumed or replayed.

## Source anchors

- Runtime loop, approval, cancellation: `rust/crates/agent-runtime/src/runtime.rs`
- Execution store contract: `rust/crates/agent-tools/src/lib.rs`
- JSONL receipt store: `rust/crates/agent-tools/src/jsonl.rs`
- JSON Schema validation: `rust/crates/agent-tools/src/lib.rs`
- YAML tool recipes: `rust/crates/agent-tool-recipes/src/lib.rs`
- Run persistence: `rust/crates/csai-server/src/db.rs`, `runtime.rs`
