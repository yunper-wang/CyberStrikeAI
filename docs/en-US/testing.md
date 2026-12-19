# Testing Guide

[中文](../zh-CN/testing.md)

Automated testing centers on the Rust workspace; frontend and container configuration are verified separately.

## Required checks

```bash
cd rust
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cd ..
bash -n run.sh upgrade.sh
docker compose config --quiet
```

For one crate:

```bash
cargo test --locked -p csai-server
cargo test --locked -p agent-runtime
cargo test --locked -p agent-tool-recipes
```

## Layers

- `agent-core`: messages, Run types, and serialization.
- `agent-provider`: SSE parsing, tool-call assembly, images, retries, and failover.
- `agent-tools`: registry, approval policy, schema validation, receipts, and recovery.
- `agent-runtime`: tool loop, cancellation, steering, compaction, virtual tools, subagents, and workflows.
- `agent-tool-recipes`: repository recipe loading, argument construction, timeout, cancellation, and exit codes.
- `agent-host`: stdio and HTTP lifecycle.
- `csai-server`: real SQLite, routes, authentication, RBAC, product APIs, and restart recovery.

Service-level integration coverage lives in `rust/crates/csai-server/tests/server_api.rs`.

## High-risk regression

Changes in these areas must cover authorization, failures, and recovery:

- HITL approval, denial, timeout, cancellation, and idempotency.
- Schema rejection, non-zero exits, timeouts, truncation, receipt recovery, and no replay.
- Run idempotency conflicts, restart to `interrupted`, and event replay.
- C2 authentication, identity binding, encrypted payloads, task/file flow, and graceful stop.
- WebShell encoding, execution, file operations, and resource authorization.
- Robot signature checks, replay windows, AES, and permission isolation.
- Plugin Hub path safety, persistent Embed sessions, proxy auth, and operation idempotency.
- Backup encryption, manifest verification, path rejection, SQLite consistency, and restore checks.

## Frontend

```bash
npm ci --prefix web/frontend
npm run --prefix web/frontend build
node --test web/frontend/tests/*.test.mjs
npm run --prefix web/frontend test:ui -- --reporter=line
```

Install Chromium before browser tests:

```bash
cd web/frontend
npx playwright install chromium
```

## Containers

```bash
bash -n docker/entrypoint.sh
bash -n docker/healthcheck.sh
docker compose config --quiet
docker compose build
```

Container changes also require checking health, config initialization, volume permissions, and graceful shutdown.

## Data and artifacts

- Use temporary directories and temporary SQLite databases; never mutate real `data/`.
- Do not commit databases, uploads, logs, or API keys.
- Remove `rust/target/debug` after tests; never commit debug build artifacts.
- Release builds use `--release --locked` and the committed lockfile.

## Failure isolation

Run the narrowest failing test first, inspect input, migrations, and async timing, then expand to crate and workspace tests. Do not hide resource leaks, deadlocks, or state-machine bugs by ignoring tests or increasing timeouts.
