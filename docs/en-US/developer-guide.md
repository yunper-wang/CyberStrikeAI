# Developer Guide

[中文](../zh-CN/developer-guide.md)

CyberStrikeAI is now a Rust backend and Agent Runtime with a React + Semi Design frontend. The legacy runtime has been removed.

## Project layout

```text
rust/
  crates/
    agent-core/          messages, models, tools, and Run types
    agent-provider/      DeepSeek / OpenAI / Anthropic / Echo providers
    agent-tools/         registry, HITL, schema validation, and receipts
    agent-session/       in-memory and JSONL session stores
    agent-runtime/       state machine, compaction, virtual tools, subagents, workflows
    agent-builtin-tools/ workspace-bounded file, search, shell, and HTTP tools
    agent-tool-recipes/  local YAML security tool recipes
    agent-host/          stdio JSONL and HTTP host
    csai-server/         product HTTP service, APIs, and SQLite data layer
  Cargo.toml
web/frontend/            React source
web/static/              built static assets
tools/                   local YAML tool recipes
```

## Local startup

```bash
cp config.example.yaml config.yaml
bash run.sh --http
```

Or run the binary directly:

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p csai-server -- --config config.yaml --http
```

`run.sh` checks Rust, builds the release binary, prepares the Python tool environment, and starts `csai-server`. HTTPS is the default; `--http` forces plain HTTP, and `--reset-admin-password` resets the admin password. `--engine go` has been removed.

## Routes and modules

Routes are registered in `rust/crates/csai-server/src/server.rs`. Domain modules include:

- authentication/RBAC: `auth.rs`, `rbac.rs`
- business/runtime: `server.rs`, `runtime.rs`, `runtime_tools.rs`, `batch.rs`
- projects/assets/vulnerabilities: `projects.rs`, `assets.rs`, `vulnerabilities.rs`
- workflows/assessments: `workflows.rs`, `workflow_packages.rs`, `deep_assessment.rs`
- C2/WebShell/robots: `c2.rs`, `webshell.rs`, `robot.rs`, `robot_background.rs`
- evidence/backup/operations: `evidence.rs`, `backup.rs`, `operations.rs`, `system_update.rs`
- Plugin Hub/MCP: `plugin.rs`, `external_mcp.rs`

For a new API:

1. Implement the handler in its domain module using existing `ApiError`, authentication, and resource authorization.
2. Register the route in `server.rs` and update `openapi.rs` when public.
3. Add integration coverage in `tests/server_api.rs` for success, denial, conflict, and persistence.
4. Run workspace tests and Clippy.

## Agent Runtime

- `RunRequest` produces `RunHandle` with streamed text, reasoning, tools, HITL, compaction, and terminal events.
- `RunControl` supports `cancel`, `steer`, `approve`, and `deny`.
- `execution_id = "{run_id}:{call_id}"` maps to idempotent tool receipts.
- `JsonlToolExecutionStore` persists receipt state; interrupted calls stay `uncertain` and are not replayed.
- Tool inputs and outputs are validated with JSON Schema.
- `tool_search`, `codemode`, `SubagentTool`, and sequential `Workflow` are native runtime features.
- `ModelSummarizingCompactor` and `SlidingWindowCompactor` are pluggable.

`agent-host` supports standalone stdio JSONL and HTTP modes. See [`rust/README.md`](../../rust/README.md).

## Tool recipes

Prefer YAML recipes under `tools/*.yaml`, loaded by `agent-tool-recipes`:

- disabled recipes are ignored;
- parameters support `position`, `flag`, `template`, `additional_args`, defaults, and options;
- commands use `std::process::Command` directly without shell concatenation;
- execution enforces timeouts, cancellation, allowed exit codes, and output truncation;
- `query_execution_result` queries stored tool executions without spawning a command.

Tools requiring internal state or structured protocols should implement `ToolExecutor` in Rust.

## Run persistence

Async Runs create a row in `agent_async_runs` and append events to `agent_run_events`:

- `Idempotency-Key` is required (1–200 bytes; missing or invalid keys return `400`); it replays identical requests and returns `409` for a reused key with a different request.
- Startup marks stale `accepted/running/waiting` rows as `interrupted`.
- Status and event APIs replay persisted data after eviction or restart.
- Terminal states are `completed`, `cancelled`, `failed`, `timeout`, and `interrupted`.

## Updates

The Web API and `upgrade.sh` use the Rust update path:

- Git worktrees check the remote, fast-forward, build the release binary with Cargo, replace the binary atomically, and keep a rollback copy.
- Release tarballs download a tagged archive and synchronize with `rsync --delete` while preserving configuration, data, tools, and custom content.
- `./upgrade.sh --rollback` restores the previous binary and commit.

Back up `config.yaml`, `data/`, and custom directories before updating. Database schema changes require restoring data, not just replacing the binary.

## Configuration and database

`AppConfig` lives in `rust/crates/csai-server/src/config.rs`; the raw YAML document is retained for redaction, atomic saves, and unknown-field preservation. SQLite initialization and idempotent migrations live in `db.rs`.

Schema changes should be idempotent, default-safe, documented in `config.example.yaml`, and verified against an old database. High-risk capabilities must default off.

## Frontend

```bash
npm ci --prefix web/frontend
npm run --prefix web/frontend build
node --test web/frontend/tests/*.test.mjs
```

Sync built assets into `web/static/app/`. The backend serves `server.static_dir` with SPA fallback.

## Verification

```bash
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cd ..
bash -n run.sh upgrade.sh
```

Frontend and container changes also require their builds and `docker compose config --quiet`. Remove `rust/target/debug` before handoff when debug artifacts are not part of the deliverable.

## Conventions

- Use `apply_patch` for text edits and avoid unrelated formatting.
- Stage only task files with explicit paths.
- Never commit credentials, databases, uploads, or runtime logs.
- Return stable status codes and actionable API errors.
- Verify permissions, audit, timeout, cancellation, and disable switches for high-risk features.
