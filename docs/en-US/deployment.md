# Deployment Guide

[中文](../zh-CN/deployment.md)

CyberStrikeAI runs as a single Rust service, `csai-server`, locally, in Docker, or under systemd/supervisor. Read the [Security Model](security-model.md) before production deployment.

## Prerequisites

- Rust 1.90+ for source builds and execution.
- Python 3.10+ for some MCP servers and tool scripts.
- SQLite is file-backed by default; no external database is required.
- Security tools such as `nmap`, `sqlmap`, and `nuclei` must be installed in `PATH`; YAML recipes only describe commands.
- At least one `ai.channels` entry. Both `openai_compatible` and `claude` are handled by Rust providers.

Persistent paths to back up:

```text
config.yaml
data/
chat_uploads/
tools/
roles/
skills/
agents/
knowledge_base/
```

## Quick start

```bash
cp config.example.yaml config.yaml
bash run.sh
```

`run.sh` builds the Rust release binary, prepares the Python tool environment, and starts the server. HTTPS is the default. For local plain HTTP:

```bash
bash run.sh --http
```

The default configuration creates and reuses `data/tls/self-signed.pem`. Use Docker Compose or systemd/supervisor for long-running deployments.

## Docker

Two flavors share the same Rust server:

| Flavor | Image or target | Contents |
| --- | --- | --- |
| `slim` (default) | `ghcr.io/sycun/cyberstrikeai:latest` / `slim` | Debian Bookworm Slim, Rust server, Python venv, basic network tools |
| `kali` | `ghcr.io/sycun/cyberstrikeai:kali` / `kali` | Kali Rolling and common security tools |

```bash
cp .env.example .env
docker compose up -d
```

Local build:

```bash
CSAI_DOCKER_TARGET=slim docker compose up -d --build
docker compose logs -f cyberstrike-ai
```

Optional mirrors:

```dotenv
PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple
NPM_REGISTRY=https://registry.npmmirror.com
```

### Persistent volumes

`docker-compose.yml` stores state under `./docker-data/` by default; override with `CSAI_DATA_DIR`:

- `config/ -> /app/config`: `config.yaml`
- `data/ -> /app/data`: SQLite, Rust sessions, self-signed certificate
- `chat_uploads/`: uploaded attachments
- `knowledge_base/`: knowledge files
- `log/`, `tmp/`: logs and task workspace
- Uncomment the `roles/skills/tools/agents` mounts to persist custom resources

### Operations

- Terminate TLS at a reverse proxy: set `CSAI_BIND_HOST=127.0.0.1` and `CYBERSTRIKE_HTTP=true`.
- Reach a host model: use `http://host.docker.internal:11434/v1`.
- Reset admin password:

  ```bash
  docker compose exec -it cyberstrike-ai cyberstrike-ai --reset-admin-password
  ```

- Upgrade:

  ```bash
  docker compose pull && docker compose up -d
  ```

## Source and binary

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p csai-server -- --config config.yaml --http
```

Release build:

```bash
cargo build --release --locked --manifest-path rust/Cargo.toml -p csai-server
./rust/target/release/csai-server --config config.yaml
```

A release directory needs `csai-server`, `config.yaml`, `web/static/`, and custom resource directories. Build the standalone host with `bash scripts/build-rust-runtime.sh`.

## HTTPS

Local self-signed:

```yaml
server:
  tls_enabled: true
  tls_auto_self_sign: true
```

Production certificate:

```yaml
server:
  host: 0.0.0.0
  port: 8080
  tls_enabled: true
  tls_cert_path: /etc/letsencrypt/live/example.com/fullchain.pem
  tls_key_path: /etc/letsencrypt/live/example.com/privkey.pem
```

With TLS enabled, same-port HTTP receives a `308` redirect by default; set `server.tls_http_redirect: false` to disable it.

## Reverse proxy

Nginx must disable SSE buffering and forward WebSocket upgrades:

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_buffering off;
    proxy_cache off;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_read_timeout 3600s;
}
```

When TLS terminates at the proxy, forward to an upstream started with `CYBERSTRIKE_HTTP=true`.

## systemd

```ini
[Unit]
Description=CyberStrikeAI
After=network.target

[Service]
Type=simple
WorkingDirectory=/opt/CyberStrikeAI
Environment=CSAI_ADMIN_PASSWORD=
ExecStart=/opt/CyberStrikeAI/rust/target/release/csai-server --config /opt/CyberStrikeAI/config.yaml
Restart=on-failure
RestartSec=5
User=cyberstrike

[Install]
WantedBy=multi-user.target
```

Use `./upgrade.sh --no-stop` under systemd, then restart the unit yourself.

## Backups

Stop writers and copy configuration, `data/`, uploads, and custom resources together for a consistent backup. For a live single-database snapshot:

```bash
backup_dir=$(mktemp -d)
sqlite3 -readonly data/conversations.db ".backup '$backup_dir/conversations.db'"
sqlite3 "$backup_dir/conversations.db" 'PRAGMA integrity_check;'
```

The result must be `ok`. Credential encryption uses `secret.key` beside the database or the external `CSAI_SECRET_KEY`; retain or restore that key with the database.

## Upgrade and rollback

Git worktree:

```bash
./upgrade.sh --check
./upgrade.sh
```

The script fetches, fast-forwards, builds with Cargo, and replaces `cyberstrike-ai` while saving the previous binary under `.upgrade-backup/`.

Rollback:

```bash
./upgrade.sh --rollback
```

For a Release tarball install:

```bash
./upgrade.sh --tag vX.Y.Z --repo Sycun/CyberStrikeAI
```

Always back up `config.yaml`, `data/`, and custom resources first. If a release changes the database schema, restore data as well as the binary.

## Acceptance checklist

1. `/` opens without a TLS redirect loop.
2. `GET /healthz` succeeds.
3. Admin login and password change work.
4. Model channel test and streaming chat work.
5. Tool catalog, YAML recipes, and MCP work.
6. Batch tasks, workflows, and deep assessments work.
7. C2/WebShell/Terminal are enabled only as intended with correct permissions.
8. Logs, audit, backups, and update APIs work.
