# Release Process

[中文](../zh-CN/release-process.md)

Use this guide for releases, upgrades, and rollbacks.

## Preparation

- Update `README.md`, `README_CN.md`, and `docs/`.
- Document new fields in `config.example.yaml`.
- Keep OpenAPI and bilingual frontend text aligned.
- Document security and upgrade notes for high-risk changes.
- Ensure the worktree has no keys, databases, logs, or debug build artifacts.

## Build and test

```bash
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --release --locked -p csai-server
cd ..
bash -n run.sh upgrade.sh
docker compose config --quiet
```

Build the standalone host when needed:

```bash
bash scripts/build-rust-runtime.sh
```

For frontend changes:

```bash
npm ci --prefix web/frontend
npm run --prefix web/frontend build
node --test web/frontend/tests/*.test.mjs
```

## Release contents

Include:

- `csai-server` or source and lockfiles used by `run.sh`
- `config.example.yaml`
- `web/static/`
- `tools/`, `roles/`, `skills/`, `agents/`, `knowledge_base/`
- `docker/`, `Dockerfile`, `docker-compose.yml`
- `docs/`, `README.md`, `README_CN.md`, `LICENSE`

Exclude local `data/`, live `config.yaml`, keys, uploads, logs, and `rust/target/debug`.

## Upgrade checks

Before:

1. Stop the service.
2. Back up `config.yaml`, `data/`, and custom resources.
3. Record the version and launch method.

After:

1. Start and check health.
2. Verify login, model tests, and streaming chat.
3. Verify tool discovery and YAML recipe execution.
4. Verify knowledge base, external MCP, batch tasks, and deep assessments.
5. Verify C2/WebShell/Terminal permissions and enable switches.
6. Review logs, audit, and persisted Runs.

## Rollback

For Git installs:

```bash
./upgrade.sh --rollback
```

Otherwise restore code/binary, `config.yaml`, and `data/` together. If the new version changed the database schema, replacing only the binary is not a safe rollback.

## Risk tiers

| Change | Risk | Must test |
| --- | --- | --- |
| Docs/assets | low | links and rendering |
| Frontend | medium | login, states, API errors |
| HTTP APIs | medium | OpenAPI, permissions, errors |
| Runtime/providers | high | streaming, tools, approvals, cancellation, retries |
| Tool recipes | high | arguments, timeout, exit codes, cancellation |
| Config/database | high | old data, idempotent migrations, backup restore |
| C2/WebShell/Terminal | critical | authorization, audit, permission, disable switch |

## Compatibility

- New config fields require safe defaults and old-config startup.
- SQLite migrations must be repeatable and preserve old data.
- Persisted Run events and tool receipts remain backward-readable.
- High-risk features default off, with explicit upgrade notes.
