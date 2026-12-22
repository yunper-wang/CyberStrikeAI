# Agent Runtime

The only CyberStrikeAI runtime implementation lives in `rust/crates/agent-runtime` and is embedded directly in `csai-server`. The repository no longer contains a legacy runtime path, and `run.sh --engine go` has been removed.

## Core capabilities

- Streaming model requests and tool loops for DeepSeek, OpenAI, Anthropic, and Echo providers; Anthropic extended-thinking text and signatures round-trip across tool turns.
- Provider network guards use configurable 120-second response-header and SSE-idle timeouts by default. Deterministic 4xx failures are not retried blindly, while rate limits, timeouts, and 5xx failures continue through Runtime backoff and failover.
- HITL approval, timeout denial, cancellation, steering, context compaction, `tool_search`, `codemode`, structured subagents, and DAG workflows with parallel waves.
- `tool_search` never hides file/execution tools, orchestration controls, or persistence tools such as `record_vulnerability`; when built-in inclusion is enabled, business tools are exposed directly. In every orchestration mode, confirmed vulnerabilities must be persisted with `record_vulnerability` before the final response, and Vulnerability Management reads the durable records.
- Untrusted tool-output isolation with prompt-injection markers, orphaned tool-result repair, unknown-tool suggestions, enforced per-run tool exposure, and step-budget wrap-up.
- Multi-agent control plane: a durable Plan Board (`write_todos` / `Task*`), real `transfer` lifecycle tracking, a single terminal `exit` state, and Native Workflow completion gates; `exit.summary` becomes the final answer. Child agents use isolated session keys while binding business tools to the real parent conversation, and forward `ToolProgress` events to the parent stream and plan API.
- JSON Schema input/output validation, deterministic `execution_id`, idempotent tool receipts, `JsonlToolExecutionStore`, and a persistent `EvidenceStore`.
- Acceptance-gated missions: a worker collects real evidence and an independent reviewer returns `met`, `unmet`, or `unresolved` per criterion. The host rejects invented IDs, failed receipts used as `met` evidence, and malformed output, then triggers repair rounds.
- Persistent mission checkpoints save each worker and reviewer result so interruption before review does not rerun a completed worker.
- Local security tool recipes under `tools/*.yaml` are loaded and executed by `agent-tool-recipes` without shell concatenation.
- Asynchronous Runs persist to SQLite: status in `agent_async_runs` and events in `agent_run_events`, with `Idempotency-Key` replay and restart recovery.
- Conversation process details persist to `process_details`: tool calls, results, thinking, planning, iterations, and HITL events survive refreshes; `include_process_details=summary` defers large payloads and fetches them on demand.
- Product APIs: `GET/POST /api/runtime/missions`, `GET /api/runtime/missions/{mission_id}`, and `GET /api/runtime/evidence?missionId=...`.
- Product UI: **Agents → Mission acceptance** lists mission checkpoints, independent review verdicts, and real tool evidence, and submits new acceptance missions.
- Production observability: `GET /readyz` checks SQLite and `GET /metrics` exposes Prometheus metrics; `CSAI_METRICS_TOKEN` optionally protects the metrics endpoint. Scrape and alert examples live under `ops/prometheus/`.
- `agent-host` exposes stdio JSONL and HTTP host protocols; HTTP mode publishes `/healthz` and `/readyz`, cancels active Runs on SIGINT / SIGTERM, and shuts down gracefully.

## Run and verify

```sh
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p csai-server -- --config ../config.yaml
```

Full quality gates and deployed-instance acceptance:

```sh
bash scripts/run-production-acceptance.sh
CSAI_ACCEPTANCE_PASSWORD='<admin-password>' \
  bash scripts/run-production-acceptance.sh --live \
  --base-url https://127.0.0.1:8080 --insecure --provider-smoke
```

The acceptance script covers concurrent load, stability, `CSAIBKP1` export/decryption verification, and an optional live Runtime exchange through the configured default model. The two native C2 release tests compile and run real payloads and must be executed with the `--ignored` commands documented in `rust/README.md`.

See [`rust/README.md`](../../rust/README.md) for complete product capabilities, configuration, and runtime boundaries. See [Single and multi-agent runtime](multi-agent-runtime.md) for orchestration modes.
