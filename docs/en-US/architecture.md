# Architecture

[中文](../zh-CN/architecture.md)

CyberStrikeAI is a web workbench backed by a Rust-native Agent Runtime and toolchain. `run.sh` and the Docker image start the Rust `csai-server` by default; the legacy Go + Pi implementation remains available through `--engine go` for compatibility and rollback.

## Overview

```mermaid
flowchart LR
    U["Web / Robot / API users"] --> R["Axum Router (csai-server)"]
    R --> H["Business handlers and authorization"]
    H --> DB["SQLite"]
    H --> A["Rust Agent Runtime"]
    A --> P["DeepSeek / OpenAI / Anthropic / Echo"]
    A --> T["Built-in tools / MCP / external tools"]
    A --> S["JSONL sessions and execution receipts"]
    H --> W["Workflows and deep assessments"]
    H --> C2["C2 / WebShell / robots"]
    H --> E["HTTP evidence / encrypted backup / operations health"]
    H --> K["Knowledge base and project facts"]
```

## Default Rust service

The entry point is `rust/crates/csai-server/src/main.rs`; routing and shared state live in `server.rs`, while SQLite schema and compatibility setup live in `db.rs` and `assets/application.sql`.

- `agent-core`: messages, model configuration, tools, Run requests/events, and errors.
- `agent-provider`: unified streaming events plus DeepSeek, OpenAI, Anthropic, Echo, and test providers.
- `agent-tools`: registry, HITL policy, JSON Schema validation, idempotent receipts, and JSONL persistence.
- `agent-session`: in-memory and JSONL session stores.
- `agent-runtime`: state machine, tool loop, cancellation, steering, compaction, virtual tools, subagents, and sequential workflows.
- `agent-builtin-tools`: workspace-bounded file, directory, search, optional shell, and HTTP tools.
- `agent-host`: standalone stdio JSONL and HTTP host adapters.
- `csai-server`: authentication, RBAC, business APIs, C2, WebShell, robots, Plugin Hub, evidence, backup, updates, and static frontend hosting.

Frontend source lives in `web/frontend/` and is built into `web/static/app/`. `csai-server` provides SPA fallback, JSON API 404 responses, and `/api-docs` redirects.

## Agent Runtime

The default Rust runtime owns built-in tools, providers, HITL, sessions, and execution receipts without Go callbacks:

- `RunRequest` returns a `RunHandle` whose event stream carries text deltas, tool calls/results, approvals, compaction, and terminal states.
- `RunControl` supports `cancel`, `steer`, `approve`, and `deny`; approvals can time out.
- Tool arguments and outputs are validated with JSON Schema; `execution_id = "{run_id}:{call_id}"` provides deterministic idempotency.
- Unfinished or cancelled tool executions are marked `uncertain` and are not automatically replayed after restart.
- The same `conversation_id` runs serially while different conversations can run concurrently.
- Context compaction is separate from the complete transcript, which remains in the session store.
- `tool_search`, `codemode`, `SubagentTool`, and sequential `Workflow` are native runtime features.

## Product modules

`csai-server` is split into focused modules:

- `auth.rs` / `rbac.rs`: login, persisted sessions, roles, permissions, and resource scope.
- `server.rs`: conversations, messages, Agent and Runtime APIs, configuration, static hosting, and compatibility routes.
- `c2.rs`: listeners, sessions, tasks, profiles, payloads, HTTP/HTTPS beacons, and multiple transports.
- `webshell.rs`: connection management, execution history, command execution, and file operations.
- `robot.rs` / `robot_background.rs`: bindings, callback verification, long-lived gateways, and vulnerability alert queues.
- `plugin.rs`: Plugin Hub catalog, operations, Embed sessions, proxy, and LLM gateway.
- `evidence.rs`: encrypted HTTP evidence, replay, import, scoped pagination, vulnerability binding, and review timelines.
- `backup.rs`: Argon2id + AES-256-GCM encrypted export and validation.
- `system_update.rs` / `tls.rs`: self-update, rollback, TLS, and same-port HTTP redirects.

## Legacy Go + Pi path

The Go host starts only with `run.sh --engine go`. Its `internal/agentruntime/Runner` can select the Pi worker or the Rust `agent-host --stdio-bridge`; `agent_runtime.engine` is read only by this legacy host. It uses the same SQLite and YAML configuration as a compatibility and rollback path. The default Rust service does not run a Go process.

## Request path

For `/api/agent/stream`:

1. HTTP/HTTPS enters an Axum route and authentication middleware.
2. The handler checks conversation, project, role, upload, and model permissions.
3. History, role prompt, project facts, and tool catalog are assembled.
4. The Rust provider consumes model SSE and parses text, reasoning, and tool calls.
5. Tool calls pass through authorization, optional HITL, JSON Schema validation, and execution receipts.
6. Results return to the model until completion, cancellation, or failure.
7. Business events are exposed as real SSE for deltas, tools, HITL, response, error, and done.
8. Sessions, tool executions, HTTP evidence, and final results use their configured stores.

## Data and security

The default database is `data/conversations.db`, storing business state, RBAC, sessions, tool executions, evidence, C2, WebShell, Plugin Hub, and background jobs. The knowledge base may use a separate database. Credentials and evidence payloads are encrypted with the deployment key and redacted by API permission. Execution receipts and Agent sessions support JSONL persistence and restart recovery.

High-risk modules include Terminal, WebShell, C2, external MCP, plugins, filesystem access, and optional shell tools. Use RBAC, HITL, target scope, approval timeouts, audit, and deployment isolation together. Parameter-level scope checks do not replace network isolation, and evidence SSRF validation does not replace an egress firewall.

## Maintenance hotspots

- `rust/crates/csai-server/src/server.rs`: routes, authentication, and handler assembly.
- `rust/crates/csai-server/src/db.rs`: SQLite schema and legacy-data compatibility.
- `rust/crates/agent-runtime/src/runtime.rs`: Agent state machine, tool loop, approvals, and events.
- `rust/crates/csai-server/src/{c2,robot,plugin}.rs`: external protocols, permissions, and persistence boundaries.
- `rust/crates/csai-server/src/{evidence,backup}.rs`: encryption, path safety, authorization filters, and export.

## Design trade-offs

The project uses one Rust service, SQLite, and a static frontend to keep deployment simple. Its boundaries:

- SQLite and in-process runtime state do not provide automatic multi-instance scale-out.
- Runtime configuration, keys, and local files require consistent backups.
- High-privilege tools and the web control plane share a service boundary, so deployment isolation matters.
- Plugins, Docker, MCP servers, robots, and model channels depend on services and credentials in the target environment.
