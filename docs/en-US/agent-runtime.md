# Agent Runtime

The only CyberStrikeAI runtime implementation lives in `rust/crates/agent-runtime` and is embedded directly in `csai-server`. The repository no longer contains a Go or Pi runtime path, and `run.sh --engine go` has been removed.

## Core capabilities

- Streaming model requests and tool loops for DeepSeek, OpenAI, Anthropic, and Echo providers.
- HITL approval, timeout denial, cancellation, steering, context compaction, `tool_search`, `codemode`, structured subagents, and DAG workflows with parallel waves.
- Untrusted tool-output isolation with prompt-injection markers, orphaned tool-result repair, unknown-tool suggestions, and step-budget wrap-up.
- JSON Schema input/output validation, deterministic `execution_id`, idempotent tool receipts, `JsonlToolExecutionStore`, and a persistent `EvidenceStore`.
- Acceptance-gated missions: a worker collects real evidence and an independent reviewer returns `met`, `unmet`, or `unresolved` per criterion. The host rejects invented IDs, failed receipts used as `met` evidence, and malformed output, then triggers repair rounds.
- Persistent mission checkpoints save each worker and reviewer result so interruption before review does not rerun a completed worker.
- Local security tool recipes under `tools/*.yaml` are loaded and executed by `agent-tool-recipes` without shell concatenation.
- Asynchronous Runs persist to SQLite: status in `agent_async_runs` and events in `agent_run_events`, with `Idempotency-Key` replay and restart recovery.
- Product APIs: `POST /api/runtime/missions`, `GET /api/runtime/missions/{mission_id}`, and `GET /api/runtime/evidence?missionId=...`.
- `agent-host` exposes stdio JSONL and HTTP host protocols.

## Run and verify

```sh
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p csai-server -- --config ../config.yaml
```

See [`rust/README.md`](../../rust/README.md) for complete product capabilities, configuration, and runtime boundaries. See [Single and multi-agent runtime](multi-agent-runtime.md) for orchestration modes.
