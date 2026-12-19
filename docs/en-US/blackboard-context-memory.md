# Rust context and project checkpoints

[Back to English docs](README.md)

The Rust Agent Runtime is the only runtime implementation in the repository.

## Context layers

- The canonical conversation transcript remains intact. The runtime sends a bounded projection to the model and does not rewrite the stored transcript.
- `SlidingWindowCompactor` provides deterministic dropping and summarization. `ModelSummarizingCompactor` asks the configured model for a bounded summary while retaining recent messages.
- Each successful compaction emits `RunEvent::ContextCompacted`, including the original and compacted message counts and the generated summary. `csai-server` persists Run events in `agent_run_events`.
- `agent-session` provides both in-memory and JSONL session stores. The HTTP server additionally persists conversations and messages in SQLite.

## Project memory

`note/context-*` keys are reserved for host-generated continuation records. The project-fact API rejects creating, rewriting, or deleting them. Generated summaries are working context, not new user instructions, and are not promoted into confirmed project facts.

## Recovery

After a process restart, unfinished asynchronous Runs are marked `interrupted`. Stored Run state and events can be queried again, but an interrupted Run is not silently re-executed. When a persistent tool execution store is enabled, incomplete receipts remain `uncertain` and must be verified before retrying.

## Source anchors

- Context compaction: `rust/crates/agent-runtime/src/context.rs`
- Run events: `rust/crates/agent-core/src/event.rs`
- Session stores: `rust/crates/agent-session/src`
- Run persistence and replay: `rust/crates/csai-server/src/db.rs`, `runtime.rs`
- Reserved project memory keys: `rust/crates/csai-server/src/server.rs`
