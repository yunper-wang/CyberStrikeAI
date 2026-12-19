# Single and multi-agent runtime

Rust `csai-server` owns single-agent, multi-agent, workflow, batch, and robot execution, including tools, HITL, execution receipts, sessions, context compaction, and finalization. See [`rust/README.md`](../../rust/README.md) and [Agent Runtime](agent-runtime.md) for architecture and configuration.

Canonical single-agent endpoints are `/api/agent`, `/api/agent/stream`, and `/api/agent/runs`; the mode is `single`. Multi-agent endpoints retain `/api/multi-agent`, `/api/multi-agent/stream`, and `/api/multi-agent/runs`, and support `deep`, `plan_execute`, and `supervisor`. Older route/mode identifiers are input aliases only and cannot select a retired engine.

Deep delegates with `task`; Plan-Execute records a plan and delegates bounded executor steps; Supervisor selects specialists and finishes with `exit`. Markdown definitions under `agents/` remain supported. Child tool catalogs may narrow, never widen, their parent's allowed catalog.

The runtime directly uses `agent-builtin-tools`, YAML tool recipes, MCP tools, and the tool registry with shared permissions, HITL, JSON Schema validation, and persistent execution receipts. Large catalogs use `tool_search`; `codemode` can batch multiple tool calls.

Steering enters at a tool-batch boundary; cancellation stops inference and active tools. Uncertain effects after a crash remain unresolved and must not be replayed as successful. Sessions, compaction results, and async Run events persist to JSONL and SQLite; unfinished Runs become `interrupted` after restart. Final completion is accepted only when required evidence and tool outcomes are present.
