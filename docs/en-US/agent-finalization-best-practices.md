# Rust Agent finalization and task acceptance

The Rust Runtime emits an explicit terminal event for each Run. Assistant text is a candidate result and never overwrites `RunFailed` or `Cancelled`.

Unfinished tool calls keep their persisted execution receipt in `in_flight` or `uncertain` state. A restart reports interrupted runs instead of silently replaying them, and execution evidence remains the source of truth for task acceptance.

A completed model run is distinct from a completed long-running objective.

Implementation: `rust/crates/agent-runtime/src/runtime.rs`, `rust/crates/agent-core/src/event.rs`, and `rust/crates/csai-server/src/runtime.rs`.
