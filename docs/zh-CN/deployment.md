# 部署指南

[English](../en-US/deployment.md)

CyberStrikeAI 使用单一 Rust 服务 `csai-server`，可本地运行、以 Docker 部署或由 systemd/supervisor 托管。生产环境请先阅读 [安全模型](security-model.md)。

## 部署前准备

- Rust 1.90+：源码构建与运行。
- Python 3.10+：部分 MCP 与工具脚本的依赖。
- SQLite：默认文件数据库，无需独立服务。
- 安全工具：`tools/*.yaml` 只是配方，实际 `nmap`、`sqlmap`、`nuclei` 等必须安装到 `PATH`。
- 模型渠道：至少配置一个 `ai.channels`；`openai_compatible` 或 `claude` 均由 Rust Provider 处理。

必须备份的持久化内容：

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

## 快速启动

```bash
cp config.example.yaml config.yaml
bash run.sh
```

`run.sh` 会构建 Rust release 二进制、准备 Python 工具环境并启动服务。默认启用 HTTPS；本地明文运行：

```bash
bash run.sh --http
```

默认配置会生成并复用 `data/tls/self-signed.pem` 自签证书。长期运行应使用 Docker Compose 或 systemd/supervisor，而不是前台 shell。

## Docker 部署

仓库提供 `slim` 与 `kali` 两种镜像，均使用同一个 Rust 服务和 `csai-server` 二进制：

| 档位 | 镜像或 target | 内容 |
| --- | --- | --- |
| `slim`（默认） | `ghcr.io/sycun/cyberstrikeai:latest` / `slim` | Debian Bookworm Slim、Rust 服务、Python venv、基础网络工具 |
| `kali` | `ghcr.io/sycun/cyberstrikeai:kali` / `kali` | Kali Rolling 与常见安全工具 |

```bash
cp .env.example .env
docker compose up -d
```

本地构建：

```bash
CSAI_DOCKER_TARGET=slim docker compose up -d --build
docker compose logs -f cyberstrike-ai
```

可选镜像加速：

```dotenv
PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple
NPM_REGISTRY=https://registry.npmmirror.com
```

### 持久化目录

`docker-compose.yml` 默认把数据写入 `./docker-data/`，可用 `CSAI_DATA_DIR` 修改：

- `config/ -> /app/config`：`config.yaml`
- `data/ -> /app/data`：SQLite、Rust 会话、自签证书
- `chat_uploads/`：上传附件
- `knowledge_base/`：知识库文档
- `log/`、`tmp/`：日志与任务工作区
- 自定义 `roles/skills/tools/agents` 可通过取消对应挂载注释持久化

### 容器运维

- 反向代理终结 TLS：设置 `CSAI_BIND_HOST=127.0.0.1` 与 `CYBERSTRIKE_HTTP=true`。
- 访问宿主机模型：使用 `http://host.docker.internal:11434/v1` 等地址。
- 重置管理员密码：

  ```bash
  docker compose exec -it cyberstrike-ai cyberstrike-ai --reset-admin-password
  ```

- 升级镜像：

  ```bash
  docker compose pull && docker compose up -d
  ```

## 源码与二进制

开发运行：

```bash
cargo run --locked --manifest-path rust/Cargo.toml -p csai-server -- --config config.yaml --http
```

构建 release：

```bash
cargo build --release --locked --manifest-path rust/Cargo.toml -p csai-server
./rust/target/release/csai-server --config config.yaml
```

发布目录至少需要 `csai-server`、`config.yaml`、`web/static/` 与自定义资源目录。`agent-host` 是独立宿主组件，可通过 `bash scripts/build-rust-runtime.sh` 构建。

## HTTPS

本地自签：

```yaml
server:
  tls_enabled: true
  tls_auto_self_sign: true
```

生产证书：

```yaml
server:
  host: 0.0.0.0
  port: 8080
  tls_enabled: true
  tls_cert_path: /etc/letsencrypt/live/example.com/fullchain.pem
  tls_key_path: /etc/letsencrypt/live/example.com/privkey.pem
```

启用 TLS 后，同端口 HTTP 请求默认收到 `308` 跳转；`server.tls_http_redirect: false` 可关闭。

## 反向代理

Nginx 需要关闭 SSE 缓冲并支持 WebSocket：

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

反向代理已终结 HTTPS 时，让其转发到 `CYBERSTRIKE_HTTP=true` 的明文上游。

## systemd

示例单元文件：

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

systemd 托管时应使用 `./upgrade.sh --no-stop`，完成升级后由 systemd 重启服务。

## 备份与恢复

停写后同时复制配置、`data/`、上传和自定义目录，可得到一致备份。在线单库快照使用 SQLite `.backup`：

```bash
backup_dir=$(mktemp -d)
sqlite3 -readonly data/conversations.db ".backup '$backup_dir/conversations.db'"
sqlite3 "$backup_dir/conversations.db" 'PRAGMA integrity_check;'
```

结果应为 `ok`。凭据加密依赖数据库旁的 `secret.key` 或外部 `CSAI_SECRET_KEY`，恢复时必须一并保留或提供原值。

控制台导出的加密 `.csai-backup` 可先用同一个 `csai-server` 离线解包到空目录，再做人工确认与恢复：

```bash
CSAI_BACKUP_PASSPHRASE='<backup-passphrase>' \
  ./rust/target/release/csai-server \
  --restore-backup backup.csai-backup \
  --restore-to /tmp/csai-restore
```

该命令不启动服务，不会覆盖已有目录；它会校验口令、归档清单、逐文件 SHA-256 与路径安全，并将 `data/`、`workspace/` 等逻辑根恢复到目标目录。恢复完成后先检查 `manifest.json` 中的 `roots` 映射与 `PRAGMA integrity_check`，再停止目标实例并替换相应目录。

## 升级与回滚

Git 工作树：

```bash
./upgrade.sh --check
./upgrade.sh
```

脚本会 fetch、fast-forward、执行 Cargo release 构建并替换 `cyberstrike-ai`，上一二进制保存到 `.upgrade-backup/`。

回滚：

```bash
./upgrade.sh --rollback
```

Release tarball 安装使用：

```bash
./upgrade.sh --tag vX.Y.Z --repo Sycun/CyberStrikeAI
```

升级前始终备份 `config.yaml`、`data/` 和自定义资源。若新版本修改数据库结构，需要同时恢复数据目录，不能只回滚二进制。

## 验收清单

1. 访问 `/` 无 TLS 跳转循环。
2. `GET /healthz` 返回正常。
3. 管理员登录与改密。
4. 模型渠道测试与流式输出。
5. 工具列表、YAML 配方和 MCP。
6. 批量任务、工作流与深度测评。
7. C2/WebShell/Terminal 按需启用且权限正确。
8. 日志、审计、备份与更新接口可用。
