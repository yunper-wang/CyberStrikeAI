# Agent Runtime

The only CyberStrikeAI runtime implementation lives in `rust/crates/agent-runtime` and is embedded directly in `csai-server`. The repository no longer contains a Go or Pi runtime path, and `run.sh --engine go` has been removed.

## Core capabilities

- Streaming model requests and tool loops for DeepSeek, OpenAI, Anthropic, and Echo providers.
- HITL approval, timeout denial, cancellation, steering, context compaction, `tool_search`, `codemode`, subagents, and sequential workflows.
- JSON Schema input/output validation, deterministic `execution_id`, idempotent tool receipts, and `JsonlToolExecutionStore`.
- Local security tool recipes under `tools/*.yaml` are loaded and executed by `agent-tool-recipes` without shell concatenation.
- Asynchronous Runs persist to SQLite: status in `agent_async_runs` and events in `agent_run_events`, with `Idempotency-Key` replay and restart recovery.
- `agent-host` exposes stdio JSONL and HTTP host protocols.

## Run and verify

```sh
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p csai-server -- --config ../config.yaml
```

See [`rust/README.md`](../../rust/README.md) for complete product capabilities, configuration, and runtime boundaries. See [Single and multi-agent runtime](multi-agent-runtime.md) for orchestration modes.
