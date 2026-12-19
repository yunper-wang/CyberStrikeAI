# Agent runtime (Rust default / legacy Go + Pi compatibility)

CyberStrikeAI now runs the native Rust Agent Runtime inside `csai-server` by default, including model loops, tools, sessions, compaction, evidence persistence, and finalization. This guide describes the legacy Go + Pi compatibility path, the Pi worker used by `--engine go`, and the option for the Go host to call Rust `agent-host` over the stdio bridge. See [`rust/README.md`](../../rust/README.md) for the default service architecture, providers, built-in tools, and host protocols.

For the legacy path, prefer public APIs from the pinned Pi SDK. Add host or worker logic where project permissions, business records, or compatibility require it.

## Legacy Go path build

Node.js >=22.19 and the Go version in go.mod are required:

```sh
bash scripts/build-pi-runtime.sh
go build -o cyberstrike-ai ./cmd/server
```

The launcher and self-update build prepare the worker. The new server also prepares a missing matching bundle at startup and checks the worker handshake before accepting requests. This covers the first upgrade from Eino, whose old updater only builds Go. Preparation requires Node.js >=22.19, npm and access to the locked npm dependencies; failures stop startup with an actionable error. An existing matching bundle starts without npm or dependency downloads. Dependency installation uses the lockfile with lifecycle scripts disabled. Complete bundles are published under `runtime/pi/.builds/<source fingerprint>`; running workers keep their original dependencies, and source rollback selects the corresponding old bundle. Retain the runtime sources and matching bundle when deploying, or rebuild on the destination. A Go binary alone is insufficient for Pi.

After pulling a worker fix into a source installation, run `bash scripts/build-pi-runtime.sh` in that installation before restarting the service. If `agent_runtime.worker_path` is set, make sure it points to the rebuilt worker. Keep existing session files: the worker corrects interrupted OpenAI-compatible tool batches when preparing model requests.

Chat Completions channels outside the native OpenAI service send instructions with the `system` role. This prevents Pi from switching to an unsupported `developer` role when thinking is enabled. Reasoning wire parameters are generated natively by Pi through `compat.thinkingFormat` (`deepseek`, `openai`, `qwen`, `qwen-chat-template`, `chat-template`, `zai`, `openrouter`, `together`, `string-thinking`, with `output_config_effort` remaining an `extra_request_fields` extension) and `thinkingLevelMap` (preserving `xhigh`/`max` passthrough and `off -> none` on supported official OpenAI models); `mode: auto` without an explicit `effort` omits reasoning parameters so the provider's server default applies. Primary models, fallback models and background generation share this mapping. Native OpenAI channels and the Responses/Anthropic protocols keep the SDK's role and reasoning handling. External MCP tools carry their server `namespace` into Pi for `codemode` (`api()` lookup and deferred namespace listings) and `tool_search`.

## Configuration

`agent_runtime.engine` accepts `pi` (default) or `rust`. Optional `node_path`, `worker_path`, `rust_binary`, and `session_dir` control deployment. The retired `agent_runtime.purge` key is ignored on load and removed when system settings are saved.

The legacy Go host can also run the Rust-native agent loop instead of the Node worker:

```sh
bash scripts/build-rust-runtime.sh
```

```yaml
agent_runtime:
  engine: rust # read only by the legacy Go host; pi remains its default
  rust_binary: "" # empty: auto-detect rust/target/release/agent-host or runtime/rust/agent-host
```

In the legacy Go host's Rust bridge mode, Go still owns model channel configuration, tool execution, HITL, sandboxing, and evidence; `agent-host` only runs the agent loop and exchanges model requests and tool callbacks over stdio JSONL. Per-run model credentials are sent with the run request, not stored in the Rust process environment. Standalone `csai-server` does not use this bridge and owns the built-in Rust tool registry and runtime directly.

The Rust engine covers DeepSeek, OpenAI-compatible Chat Completions, and Anthropic Messages; model calls support same-channel exponential-backoff retries and backup-channel failover. `native_workflow` persists sessions in `native-session.json` under the session directory, repairs unresolved tool results from host receipts after restart, and supports completion tools and wrapup windows. Tool-result images are returned to models that support image input within the same run. Go history does not persist tool images, so they are not restored from database history across runs.

### Canary rollout and rollback

`run.sh` starts Rust `csai-server` by default; the legacy Go host is selected only with `--engine go`. During legacy-host rollout, keep both the Pi worker and Rust `agent-host` binary available:

1. Build with `bash scripts/build-rust-runtime.sh` and verify that both runtimes start. Smoke-test `engine: rust` with the echo provider and synthetic tools, then compare retries, failover, approvals, cancellation, and execution receipts.
2. Enable `agent_runtime.engine: rust` in a canary environment only, restart, and monitor `auto_retry_start`, `model_failover`, `segment_wrapup_start`, `yielded`/`incomplete`, and uncertain tool-result events. A successful HTTP request alone is not sufficient validation.
3. To roll back, set `agent_runtime.engine: pi` and restart. No Rust-specific database migration is involved. Pi keeps its existing session files, while Rust uses `native-session.json` and does not overwrite `session.jsonl`.
4. Before continuing work after rollback, inspect unresolved tool receipts; the system never replays an unknown outcome automatically. Resume from Go history with Pi, or keep `engine: rust` and resume the native workflow session.

The model worker uses HTTP/1.1 and respects the service's `HTTP_PROXY`, `HTTPS_PROXY`, and `NO_PROXY` environment variables. Model redirects stay on the original origin to protect credentials.

For Chat Completions gateways that omit `finish_reason`, the worker adds a text completion event only after receiving text and an explicit SSE `[DONE]` marker. The added event carries `_cyberstrike_compat: done_without_finish_reason` for diagnostics. Bare EOF, empty or reasoning-only responses, refusals, tool calls and error events do not qualify. Existing finish reasons such as `length` and `content_filter` are preserved. If `Stream ended without finish_reason` persists, inspect the actual stream; a successful non-streaming API check does not establish stream completeness.

Deleting a conversation turn removes all of its persisted Pi mode/child sessions and advances a database revision; the next request imports the remaining database history. A running conversation must be stopped before deleting a turn. Session roots are retained in the database across configuration changes and restarts so deletion cleans both old and new locations.

Pi's `SessionManager` opens `session.jsonl` directly for new conversations. Existing conversations keep using the file referenced by their `current-session` pointer, preserving saved evidence paths. If rolled back to an older worker, it rebuilds the context for new-format sessions from the history supplied by the host without loading their Pi compaction records.

Chat agents, specialists and workflow Agent nodes use Pi. User steering goes through Pi's native queue.

Workflow now uses a native DAG and versioned JSON checkpoints. Old Eino Workflow binary checkpoints cannot be resumed by this version; finish those runs before upgrading, or export their material and start new Pi tasks. Knowledge retrieval and indexing use native domain types and HTTP embeddings. Old configuration keys are read as data migration only; saving emits the native skills/runtime keys. Legacy URL aliases call the same Pi handlers and cannot select a different engine.

See the [Chinese implementation and validation guide](../zh-CN/pi-runtime.md) for protocol, recovery and test details. Local fixtures establish functional behavior, not live-provider reliability, refusal-rate improvements or production acceptance.

The example configuration follows Sycun/CyberStrikeAI. Existing installations retain their own update source, which must be checked separately; this source migration does not deploy or change a running production configuration.
