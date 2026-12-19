# Single and multi-agent execution (Rust default / legacy Pi compatibility)

Rust `csai-server` owns the default single-agent, multi-agent, workflow, batch, and robot execution path, including tools, HITL, execution receipts, sessions, context compaction, and finalization. This guide retains the mode and orchestration details for the legacy Go + Pi compatibility path used by `run.sh --engine go`; that host can select Pi or the Rust bridge runtime. See [`rust/README.md`](../../rust/README.md) for the default implementation and [Agent runtime](pi-runtime.md) for the legacy path.

Canonical single-agent endpoints are `/api/agent`, `/api/agent/stream`, and `/api/agent/runs`; the mode is `single`. Multi-agent endpoints retain `/api/multi-agent` and support `deep`, `plan_execute`, and `supervisor`. Older route/mode identifiers are input aliases only and cannot select the retired Eino engine.

Deep delegates with `task`; Plan-Execute records a plan and delegates bounded executor steps; Supervisor selects specialists and finishes with `exit`. Markdown definitions under `agents/` remain supported. Child tool catalogs may narrow, never widen, their parent's allowed catalog.

`multi_agent.skills` configures skill loading and native host tools. `multi_agent.runtime` contains discovery, task-board, retry, failover and output-budget settings. Large catalogs use native `tool_search`; TaskCreate/Update/Get/List and write_todos remain compatible with the conversation progress UI.

Steering enters at a tool-batch boundary; cancellation stops inference and host tools. Uncertain effects after a crash are retained as unresolved results. Runtime completion does not bypass execution-evidence checks.
