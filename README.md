> 本项目已迁移至 PanghuSec：https://github.com/yunper-wang/PanghuSec，后续更新在新仓库。

<div align="center">
  <img src="images/logo.png" alt="CyberStrikeAI" width="144">
  <h1>CyberStrikeAI</h1>
  <p><strong>Security agent workbench with a Rust backend, React frontend, and verifiable execution evidence.</strong></p>
  <p><a href="README_CN.md">中文</a> · <strong>English</strong></p>
</div>

CyberStrikeAI is a self-hosted security testing and operations workbench built around a Rust-native backend (`csai-server`), a Rust agent runtime, and a React 19 single-page frontend. It brings interactive security chat, goal-driven deep assessments, batch task queues, project assets, vulnerability records, evidence capture, tool governance, and operational tooling into one SQLite-backed application.

This repository contains the Rust backend and the rewritten frontend. `run.sh`, `upgrade.sh`, the Docker image, and the web workbench all run the Rust `csai-server`.

## Screenshots

| Dashboard | Deep Assessments |
| :---: | :---: |
| ![Dashboard](images/dashboard.png) | ![Deep Assessments](images/dark.png) |

| Exploration Graph | Chat Console |
| :---: | :---: |
| ![Exploration Graph](images/deep-assessment-graph.png) | ![Chat Console](images/web-console.png) |

| Vulnerability Management | MCP Management |
| :---: | :---: |
| ![Vulnerability Management](images/vulnerability-management.png) | ![MCP Management](images/mcp-management.png) |

| Task Management | Attack Chain |
| :---: | :---: |
| ![Task Management](images/task-management.png) | ![Attack Chain](images/attack-chain.png) |

| Plugin Hub | Knowledge Base |
| :---: | :---: |
| ![Plugin Hub](images/plugins.png) | ![Knowledge Base](images/knowledge-base.png) |

## Highlights

- **Rust agent runtime**: OpenAI-compatible, DeepSeek, Anthropic, and echo providers with streaming, tool-calling loops, context compaction, cancellation and steering, HITL approvals, JSON Schema validation, YAML tool recipes, subagents, workflows, missions, and Run persistence/recovery.
- **Multi-agent coordination**: `deep`, `plan_execute`, and `supervisor` modes with real `subagent`, `write_todos` / `Task*`, `transfer`, and `exit` tools. Plan Board, transfer state, and terminal exits are persisted per conversation and enforced by runtime gates.
- **Security workbench**: projects, assets, vulnerabilities, evidence, attack chains, ASM tasks, C2 listeners/sessions/tasks, WebShell management, knowledge base, skills, roles, agents, MCP federation, Plugin Hub, and chat bots.
- **Governance and operations**: RBAC with per-permission scopes, audit logs, token monitoring, scope discipline, tool call guards, encrypted backup/restore, system update with rollback, storage cleanup, and Prometheus metrics.
- **React 19 frontend**: Vite-built SPA using a small in-repo component layer and Cytoscape graphs. Domain pages are grouped into focused workspaces with deep links, permission-aware tabs, and shared drawers/tables.

## Feature Modules

| Module | Capabilities |
| --- | --- |
| Chat and Agent Runtime | Single-agent, Deep, Plan-Execute, and Supervisor modes; SSE/NDJSON streaming; cancel, steering, approvals, tool calls and results; session persistence and recovery |
| Deep Assessments | Goals, acceptance criteria, exploration graph, intent queue, operator Q&A, pause/resume/reopen/archive, step dependencies, deadlock diagnosis, and receipt checks |
| Batch Tasks | Task queue, subtasks, concurrency control, pause/resume/rerun, Cron schedules, and execution records |
| Projects and Assets | Projects, project facts, evidence links, asset library, bulk import/update/delete, and scope discipline |
| Vulnerabilities and Evidence | Vulnerability CRUD, filters and stats, verification levels, retesting, evidence request/import/export, and conversation/project links |
| Attack Chain | Nodes and edges built from real tool executions, evidence, and vulnerabilities; cache, replay, and permission-filtered views |
| ASM | Resource management, task create/sync/stop, continuation, result sync, screenshots, and asset/vulnerability imports |
| C2 | HTTP/HTTPS/WebSocket/TCP listeners, sessions, tasks, events, profiles, file transfer, native Rust payload builds, and runtime watchdog |
| WebShell | Connection CRUD, connection tests, command history, file read/write, and multi-encoding output decoding |
| MCP | External MCP config, HTTP/SSE/stdio tool discovery, start/stop, SHA-256 tool-catalog trust baseline, and drift detection |
| Knowledge Base | Markdown files plus SQLite dual-write, category pagination, keyword/local vector search, directory scan, index rebuild, and search logs |
| Skills and Roles | Role YAML, Markdown Agent front matter, Skills package create/update/delete, file tree, and file read/write |
| Workflows | Workflow definition CRUD, DAG/node validation, Dry Run, draft generation, run details, node replay, and approval resume |
| HITL and Tool Guard | Conversation-level approval policy, global defaults, bypass allowlist, approval logs, regex blocking, argument/URL encoding checks, and version control |
| Plugin Hub | Plugin catalog, manifest validation, install/upgrade/start/stop/uninstall, runtime lease, data snapshot rollback, health checks, Embed proxy, and LLM gateway |
| Bots | Single-use bind codes, WeChat iLink, WeCom, Telegram, Slack Socket Mode, Discord Gateway, DingTalk Stream, Feishu Long Connection, and QQ official bot Gateway |
| Notifications | Aggregate HITL, vulnerability, failed tool execution, and C2 online events; filter by permission and resource scope; persist read state |
| Backup and Updates | `CSAIBKP1` encrypted backup, manifest and per-file SHA-256 checks; Git update, Rust release build, atomic replacement, and rollback |
| RBAC and Audit | Users, roles, resource assignments, per-permission scopes, login failure limits, session revocation, audit logs, token usage, and Prometheus metrics |

## Architecture

| Component | Responsibility |
| --- | --- |
| `rust/crates/csai-server` | HTTP/SSE/NDJSON APIs, SQLite schema and migrations, RBAC, runtime execution, scheduler workers, Plugin Hub, C2/ASM/WebShell, updates, backup, and static frontend serving |
| `rust/crates/agent-runtime` | Run state machine, tool loop, compaction, steering, evidence ledger, missions, subagents, coordination state machines, and workflows |
| `rust/crates/agent-provider` | OpenAI-compatible, DeepSeek, Anthropic, and echo providers with streaming events, retries, and failover |
| `rust/crates/agent-tools`, `agent-builtin-tools`, `agent-tool-recipes` | Tool registry, workspace-bounded built-ins, YAML security tool recipes, HITL, and execution receipts |
| `rust/crates/agent-host` | Optional stdio JSONL and HTTP host for embedding the runtime |
| `web/frontend` | React 19 + Vite source; builds into `web/static/app` |
| `data/`, `config.yaml` | SQLite databases and YAML configuration |

### Repository Layout

```text
CyberStrikeAI/
├── rust/
│   └── crates/
│       ├── csai-server/          # Product backend service
│       ├── agent-runtime/        # Agent state machine and coordination
│       ├── agent-provider/       # Model providers
│       ├── agent-tools/          # Tool registry and approvals
│       ├── agent-builtin-tools/  # Workspace-bounded built-in tools
│       ├── agent-tool-recipes/   # YAML tool recipes
│       ├── agent-session/        # Session storage
│       ├── agent-host/           # Embedding host
│       └── agent-core/           # Shared types
├── web/
│   ├── frontend/                 # React 19 + Vite source
│   └── static/app/               # Prebuilt static assets
├── agents/                       # Agent prompts
├── roles/                        # Role configuration
├── skills/                       # Skill packages
├── tools/                        # Tool recipes
├── docs/                         # Bilingual documentation
├── scripts/                      # Build and acceptance scripts
├── plugins/                      # Browser and Burp extensions
├── config.example.yaml           # Configuration template
├── run.sh                        # Startup script
├── upgrade.sh                    # Upgrade script
├── Dockerfile
└── docker-compose.yml
```

## Quick Start

### Requirements

| Dependency | Requirement | Purpose |
| --- | --- | --- |
| Rust | Stable toolchain | Build and run `csai-server` and the agent runtime |
| Node.js + npm | Node.js 22+ | Rebuild the frontend (prebuilt assets are included) |
| Python | 3.10+ with `venv` | Local security tool dependencies |
| Git | On `PATH` | Source checkout and in-app system updates |

You also need a model channel that supports tool calling, plus any local security tools or external MCP servers your tasks require. The repository ships tool recipes, not the third-party security binaries themselves.

### Start Locally

```bash
cp config.example.yaml config.yaml
bash run.sh --http
```

`run.sh` builds the Rust release binary, prepares the Python virtual environment, and starts the server. Plain HTTP is selected with `--http`; without it, the server uses HTTPS with a persistent local self-signed certificate when no certificate is configured. The default port is `8080`; the actual URL and initial `admin` password are printed in the terminal.

Manual build:

```bash
cargo build --release --manifest-path rust/Cargo.toml -p csai-server
./rust/target/release/csai-server --config config.yaml --http
```

Frontend rebuild:

```bash
cd web/frontend
npm ci
npm run build
```

The build writes static assets to `web/static/app`, which `csai-server` serves directly.

### Docker Compose

Prebuilt images are published to GHCR, so no local build is needed:

```bash
git clone https://github.com/yunper-wang/CyberStrikeAI.git
cd CyberStrikeAI
cp .env.example .env
docker compose pull
docker compose up -d
docker compose logs -f cyberstrike-ai
```

Then open <https://127.0.0.1:8080/> (the certificate is self-signed, so continue past the browser warning). The first-startup logs print the randomly generated `admin` password.

The default image is `ghcr.io/yunper-wang/cyberstrikeai:slim`, which includes core tools such as `nmap`. For the full-tools Kali image, set `CSAI_IMAGE=ghcr.io/yunper-wang/cyberstrikeai:kali-kali` in `.env`, then run `docker compose pull && docker compose up -d` again.

To build locally from source instead, run `docker compose up -d --build` (the `slim` target by default; set `CSAI_DOCKER_TARGET=kali` in `.env` for the Kali target). Persistent data is stored under `./docker-data/` by default. Set `CYBERSTRIKE_HTTP=true` when TLS is terminated by a reverse proxy.

## Configuration

Use [`config.example.yaml`](config.example.yaml) as the reference. Main sections:

| Section | Purpose |
| --- | --- |
| `server` | Bind address, port, TLS certificate, HTTP-to-HTTPS redirect, static directory |
| `database` | SQLite database path |
| `auth` | Session lifetime, initial admin, and login policy |
| `ai.channels` / `ai.default_channel` | Model providers, base URLs, API keys, and default model |
| `openai` | Legacy OpenAI-compatible configuration entry |
| `agent` | Max iterations, task timeout, workspace root, shell/network tool switches |
| `security` | Tool directory, command policy, sandbox, and execution limits |
| `mcp` | Built-in MCP service and external MCP configuration |
| `knowledge` | Knowledge base enablement, storage paths, and retrieval settings |
| `update` | System update repository and build settings |

API keys and tokens stay in server-side configuration or environment variables. Model channels can also be configured under **Settings → Model Channels and Connection Tests**.

## Agent Runtime

The runtime owns the built-in tool registry and YAML tool recipes. Default built-ins are `read_file`, `write_file`, `list_files`, and `grep`, all bounded by `agent.workspace_root_dir` with path traversal and symlink escape protection. `shell` and `http_fetch` are disabled by default and must be enabled explicitly.

- **Providers**: OpenAI-compatible, DeepSeek, Anthropic, and echo; streaming text, reasoning, tool-call deltas, usage events, timeouts, retries, and `fallback_models` failover.
- **Tool safety**: incremental argument assembly and JSON validation, concurrent execution, cancellation, idempotent execution receipts, output isolation and spill files, and input/output JSON Schema validation.
- **Context and recovery**: sliding-window or model-summary compaction, orphan Tool message cleanup, step-budget wrap-up, atomic `native-session.json` persistence, and interrupted-run recovery.
- **HITL and evidence**: approval policy, approval timeout, persisted `hitl_interrupts`, tool evidence ledger, independent Reviewer Missions, and checkpoints.
- **Multi-agent coordination**:
  - `subagent`: isolated child Run inheriting the parent's active model and allowlisted tools with bounded recursion.
  - `write_todos` / `TaskCreate` / `TaskGet` / `TaskUpdate` / `TaskList`: operate on a per-conversation persisted Plan Board enforcing at most one `in_progress`, existing dependencies, acyclic graphs, and Run isolation.
  - `transfer`: available only to the `supervisor` root Run; invokes a real child agent and persists `running → completed/failed`.
  - `exit`: the only completion exit for `plan_execute` / `supervisor`; incomplete plans, running transfers, stale `planRevision`, or duplicate exits are rejected.
  - A role's YAML `tools` allowlist must explicitly permit required control tools; subagents do not inherit control tools.
- **Workflows**: sequential steps and `depends_on` DAGs, missing-dependency and cycle detection, topological parallel waves, template variables, and approval resume.

## Frontend Development

The frontend lives in `web/frontend` and uses React 19, Vite, and Cytoscape:

```bash
cd web/frontend
npm ci
npm run dev       # local development
npm run build     # builds into web/static/app
npm run audit:api # checks frontend calls against Rust routes
npm run test:unit
npm run test:ui
```

`npm run audit:api` treats the Rust `Router::route` as the source of truth and checks frontend API calls against the backend contract.

## Documentation

| Topic | Link |
| --- | --- |
| Documentation index | [English](docs/en-US/README.md) · [中文](docs/zh-CN/README.md) |
| Rust runtime and backend details | [`rust/README.md`](rust/README.md) |
| Agent runtime | [English](docs/en-US/agent-runtime.md) · [中文](docs/zh-CN/agent-runtime.md) |
| Multi-agent coordination | [English](docs/en-US/multi-agent-runtime.md) · [中文](docs/zh-CN/multi-agent-runtime.md) |
| Deployment | [English](docs/en-US/deployment.md) · [中文](docs/zh-CN/deployment.md) |
| Configuration | [English](docs/en-US/configuration.md) · [中文](docs/zh-CN/configuration.md) |
| API reference | [English](docs/en-US/api-reference.md) · [中文](docs/zh-CN/api-reference.md) |
| Security model | [English](docs/en-US/security-model.md) · [中文](docs/zh-CN/security-model.md) |
| Testing | [English](docs/en-US/testing.md) · [中文](docs/zh-CN/testing.md) |

## Testing and Quality Gates

```bash
cd rust
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

```bash
cd web/frontend
npm run build
npm run audit:api
npm run test:unit
npm run test:ui
```

Two ignored C2 tests compile and run a real native beacon:

```bash
cd rust
cargo test -p csai-server --lib c2::tests::native_beacon_template_compiles_for_the_host --locked -- --ignored --nocapture
cargo test -p csai-server --test server_api native_rust_beacon_runs_real_encrypted_http_task --locked -- --ignored --nocapture
```

`scripts/run-production-acceptance.sh` wraps the local acceptance checks and supports a `--live` mode for a deployed instance.

## Operations and Troubleshooting

- **Self-signed HTTPS**: browser certificate warnings are expected for a local self-signed certificate. Use a trusted certificate or terminate TLS at a reverse proxy in production.
- **Model request failures**: `provider transport error` and `error decoding response body` usually indicate an unreachable model gateway, proxy issue, malformed response, or timeout. Check Base URL, API key, model name, and connectivity under **Settings → Model Channels and Connection Tests**.
- **System updates**: the updater pulls the Git repository configured in `update.repo`, builds a Rust release binary, atomically replaces the running binary, and keeps the previous binary for rollback. It does not manage systemd, supervisor, or container orchestration.
- **Backup restore**: `CSAIBKP1` export and manifest checks are online; restoration is offline. Stop the service, preserve `data/` and the secret key, and restore according to the archive manifest.
- **Storage cleanup**: preview and confirm cleanup in the UI; deletion scope and permissions are validated by the backend.

## Runtime Boundaries

- Plugin Release/Git artifacts must be provided by the plugin repository with verifiable entrypoints; container drivers require local Docker and Docker Compose.
- Native Rust C2 payload builds require `rustc`, `cargo`, and the target toolchain; the `slim` / `kali` images do not bundle a Rust toolchain by default.
- System updates require the service to run from a Git worktree with a Rust toolchain; container orchestration and systemd/supervisor remain the deployment environment's responsibility.
- Automated tests do not replace live acceptance on a deployed instance; model compatibility, token cost, and real-target results depend on the actual configuration.
- Use this software only on systems you own or are explicitly authorized to test, within the agreed scope and applicable law.

## Browser and Proxy Extensions

- Burp Suite extension: [`plugins/burp-suite/cyberstrikeai-burp-extension`](plugins/burp-suite/cyberstrikeai-burp-extension)
- Chrome / Edge extension: [`plugins/browser-extension/cyberstrikeai-browser-extension`](plugins/browser-extension/cyberstrikeai-browser-extension)

## License

Licensed under the [Apache License 2.0](LICENSE). Original copyright notices and third-party licenses are preserved. Report security issues according to [SECURITY.md](SECURITY.md).
