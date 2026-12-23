<div align="center">
  <img src="images/logo.png" alt="CyberStrikeAI" width="144">
  <h1>CyberStrikeAI</h1>
  <p><strong>Security agent workbench with a Rust backend, React frontend, and verifiable execution evidence.</strong></p>
  <p><a href="README_CN.md">中文</a> · <strong>English</strong></p>
</div>

CyberStrikeAI is a self-hosted security workbench built around a Rust-native backend (`csai-server`), a Rust agent runtime, and a React 19 single-page frontend. It brings interactive security chat, goal-driven deep assessments, batch task queues, project assets, vulnerability records, evidence capture, tool governance, and operational tooling into one SQLite-backed application.

> This repository contains the Rust backend and the rewritten frontend. `run.sh`, `upgrade.sh`, the Docker image, and the web workbench all run the Rust `csai-server`.

## Highlights

- **Rust agent runtime**: multi-provider streaming (OpenAI-compatible, DeepSeek, Anthropic, echo), tool-calling loops, context compaction, cancellation and steering, HITL approvals, JSON Schema validation, tool recipes, subagents, workflows, missions, and Run persistence/recovery.
- **Multi-agent coordination**: `deep`, `plan_execute`, and `supervisor` modes with real `subagent`, `write_todos` / `Task*`, `transfer`, and `exit` tools. Plan Board, transfer state, and terminal exits are persisted per conversation and enforced by runtime gates.
- **Security workbench**: projects, assets, vulnerabilities, evidence, attack chains, ASM tasks, C2 listeners/sessions/tasks, WebShell management, knowledge base, skills, roles, agents, MCP federation, Plugin Hub, and chat bots.
- **Governance and operations**: RBAC with per-permission scopes, audit logs, token monitoring, scope discipline, tool call guards, encrypted backup/restore, system update with rollback, storage cleanup, and Prometheus metrics.
- **React 19 frontend**: Vite-built SPA using a small in-repo component layer and Cytoscape graphs. Domain pages are grouped into focused workspaces with deep links, permission-aware tabs, and shared drawers/tables.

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

## Quick start

### Requirements

| Dependency | Requirement | Purpose |
| --- | --- | --- |
| Rust | Stable toolchain | Build and run `csai-server` and the agent runtime |
| Node.js + npm | Node.js 22+ | Rebuild the frontend (prebuilt assets are included) |
| Python | 3.10+ with `venv` | Local security tool dependencies |
| Git | On `PATH` | Source checkout and in-app system updates |

You also need a model channel that supports tool calling, plus any local security tools or external MCP servers your tasks require. The repository ships tool recipes, not the third-party security binaries themselves.

### Start locally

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

```bash
cp .env.example .env
docker compose up -d --build
docker compose logs -f cyberstrike-ai
```

The compose file supports a local `slim` build and a `kali` target with additional security tools. To use a prebuilt image, set `CSAI_IMAGE` in `.env` to an image you trust and run `docker compose pull && docker compose up -d`. Persistent data is stored under `./docker-data/` by default. Set `CYBERSTRIKE_HTTP=true` when TLS is terminated by a reverse proxy.

## Configuration

Use [`config.example.yaml`](config.example.yaml) as the reference for server, database, auth, model channels, agent limits, tools, MCP, knowledge, C2, robots, and update settings. In the UI, configure model channels under **Settings → Model Channels and Connection Tests**.

Important operational settings:

- `server.host` / `server.port`: bind address and port (default `0.0.0.0:8080`; use `127.0.0.1` for local-only access).
- `server.tls_http_redirect`: same-port HTTP-to-HTTPS redirect behavior.
- `ai.channels` / `ai.default_channel`: model providers and API keys.
- `agent.workspace_root_dir`: workspace boundary for file tools.
- `security.tools_dir`: YAML tool recipe directory.
- `update.repo`: set this to your actual Git repository when using in-app updates.

Secrets are never accepted from the browser; API keys and tokens stay in server-side configuration or environment variables.

## Documentation

| Topic | Link |
| --- | --- |
| Documentation index | [English](docs/en-US/README.md) · [中文](docs/zh-CN/README.md) |
| Rust runtime and backend details | [`rust/README.md`](rust/README.md) |
| Agent runtime | [English](docs/en-US/agent-runtime.md) · [中文](docs/zh-CN/agent-runtime.md) |
| Multi-agent coordination | [English](docs/en-US/multi-agent-runtime.md) · [中文](docs/zh-CN/multi-agent-runtime.md) |
| Deployment | [English](docs/en-US/deployment.md) · [中文](docs/zh-CN/deployment.md) |
| API reference | [English](docs/en-US/api-reference.md) · [中文](docs/zh-CN/api-reference.md) |
| Security model | [English](docs/en-US/security-model.md) · [中文](docs/zh-CN/security-model.md) |
| Testing | [English](docs/en-US/testing.md) · [中文](docs/zh-CN/testing.md) |

## Verification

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

## Browser and proxy integrations

- Burp Suite extension: [`plugins/burp-suite/cyberstrikeai-burp-extension`](plugins/burp-suite/cyberstrikeai-burp-extension)
- Chrome / Edge extension: [`plugins/browser-extension/cyberstrikeai-browser-extension`](plugins/browser-extension/cyberstrikeai-browser-extension)

## Updates and backup

The in-app updater pulls the configured Git repository, builds a Rust release binary, atomically replaces the running binary, and keeps the previous binary for rollback. It does not manage external service supervisors or container orchestration.

Backups use the `CSAIBKP1` encrypted archive format. Export and inspection are online; restoration is offline: stop the service, preserve `data/` and the secret key, and restore according to the archive manifest. See [`rust/README.md`](rust/README.md) and [deployment](docs/en-US/deployment.md).

## License and responsible use

Licensed under the [Apache License 2.0](LICENSE). Original copyright notices and third-party licenses are preserved.

Use this software only on systems you own or are explicitly authorized to test, within the agreed scope and applicable law. Report security issues according to [SECURITY.md](SECURITY.md).
