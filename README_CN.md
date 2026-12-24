<div align="center">
  <img src="images/logo.png" alt="CyberStrikeAI" width="144">
  <h1>CyberStrikeAI</h1>
  <p><strong>Rust 后端 + React 前端的安全智能体工作台，强调可核查的执行证据。</strong></p>
  <p><strong>中文</strong> · <a href="README.md">English</a></p>
</div>

CyberStrikeAI 是一个自托管安全测试与安全运营工作台，由 Rust 原生后端 `csai-server`、Rust Agent Runtime 和 React 19 单页前端组成。它把交互式安全对话、目标驱动的深度测评、批量任务队列、项目资产、漏洞记录、证据采集、工具治理和运维能力整合在同一个 SQLite 支撑的应用中。

本仓库包含 Rust 后端与重写后的前端。`run.sh`、`upgrade.sh`、Docker 镜像和 Web 工作台全部运行 Rust `csai-server`，不再依赖旧版运行时。

## 界面预览

| 系统仪表盘 | 深度测评工作台 |
| :---: | :---: |
| ![系统仪表盘](images/dashboard.png) | ![深度测评](images/dark.png) |

| 深度测评 · 探索图谱 | 对话控制台 |
| :---: | :---: |
| ![探索图谱](images/deep-assessment-graph.png) | ![对话控制台](images/web-console.png) |

| 漏洞管理 | MCP 管理 |
| :---: | :---: |
| ![漏洞管理](images/vulnerability-management.png) | ![MCP 管理](images/mcp-management.png) |

| 任务管理 | 攻击链 |
| :---: | :---: |
| ![任务管理](images/task-management.png) | ![攻击链](images/attack-chain.png) |

| Plugin Hub | 知识库 |
| :---: | :---: |
| ![Plugin Hub](images/plugins.png) | ![知识库](images/knowledge-base.png) |

## 核心特性

- **Rust 智能体运行时**：支持 OpenAI 兼容、DeepSeek、Anthropic 与 echo Provider，具备流式输出、工具调用循环、上下文压缩、取消与 Steering、HITL 审批、JSON Schema 校验、YAML 工具配方、子代理、工作流、Mission 验收和 Run 持久化/恢复。
- **多代理协调**：`deep`、`plan_execute`、`supervisor` 模式挂载真实的 `subagent`、`write_todos` / `Task*`、`transfer`、`exit` 工具。Plan Board、transfer 状态和唯一终态 exit 按对话持久化，并由运行时门禁约束。
- **安全工作台**：项目、资产、漏洞、证据、攻击链、ASM 任务、C2 监听器/会话/任务、WebShell、知识库、技能、角色、智能体、MCP 联邦、Plugin Hub 和对话机器人。
- **治理与运维**：RBAC 与逐权限 scope、审计日志、Token 监控、范围纪律、工具调用守卫、加密备份/恢复、带回滚的系统更新、存储清理和 Prometheus 指标。
- **React 19 前端**：Vite 构建的单页应用，使用仓库内轻量组件层与 Cytoscape 图谱；页面按领域收敛为工作台，支持深链接、权限感知标签页以及共享抽屉/表格。

## 功能模块

| 模块 | 能力 |
| --- | --- |
| 对话与 Agent Runtime | 单代理、Deep、Plan-Execute、Supervisor 模式；流式 SSE/NDJSON；取消、Steering、审批、工具调用与结果展示；会话持久化与恢复 |
| 深度测评 | 目标、验收条件、探索图谱、意图队列、人工问答、暂停/恢复/重开/归档、步骤依赖、死锁诊断与回执核对 |
| 批量任务 | 任务队列、子任务、并发控制、暂停/恢复/重跑、Cron 调度与执行记录 |
| 项目与资产 | 项目、项目事实板、证据关联、资产库、资产批量导入/更新/删除与范围纪律 |
| 漏洞与证据 | 漏洞 CRUD、筛选与统计、验证等级、复测、证据请求/导入/导出、漏洞与会话/项目关联 |
| 攻击链 | 基于真实工具执行、证据和漏洞构建节点与关系，支持缓存、重放与按权限过滤 |
| ASM | 资源管理、任务创建/同步/停止、continuation、结果同步、截图与资产/漏洞导入 |
| C2 | HTTP/HTTPS/WebSocket/TCP 监听器、会话、任务、事件、Profile、文件传输、原生 Rust payload 构建与运行时 watchdog |
| WebShell | 连接 CRUD、连接测试、命令执行历史、文件读写、多编码输出解码 |
| MCP | 外部 MCP 配置、HTTP/SSE/stdio 工具发现、启停、工具目录 SHA-256 信任基线与漂移检测 |
| 知识库 | Markdown 文件与 SQLite 双写、分类分页、关键词/本地向量检索、目录扫描、索引重建与检索日志 |
| 技能与角色 | 角色 YAML、Markdown Agent front matter、Skills 包创建/更新/删除、文件树与文件读写 |
| 工作流 | 工作流定义 CRUD、DAG/节点校验、Dry Run、规则草稿、运行详情、节点重放与审批恢复 |
| HITL 与工具守卫 | 会话级审批策略、全局默认策略、免审批白名单、审批日志、正则拦截、参数/URL 编码检查与版本控制 |
| Plugin Hub | 插件目录、Manifest 校验、安装/升级/启停/卸载、运行时租约、数据快照回滚、健康检查、Embed 代理与 LLM 网关 |
| 机器人 | 一次性绑定码、微信 iLink、企业微信、Telegram、Slack Socket Mode、Discord Gateway、钉钉 Stream、飞书 Long Connection、QQ 官方机器人 Gateway |
| 通知中心 | 聚合 HITL、漏洞、失败工具执行与 C2 在线事件，按权限与资源范围过滤并持久化已读状态 |
| 备份与更新 | `CSAIBKP1` 加密备份、清单与逐文件 SHA-256 校验；Git 更新、Rust release 构建、原子替换与回滚 |
| RBAC 与审计 | 用户、角色、资源授权、逐权限 scope、登录失败限流、会话撤销、审计日志、Token 用量与 Prometheus 指标 |

## 架构

| 组件 | 职责 |
| --- | --- |
| `rust/crates/csai-server` | HTTP/SSE/NDJSON API、SQLite schema 与迁移、RBAC、运行时执行、调度 worker、Plugin Hub、C2/ASM/WebShell、更新、备份和静态前端托管 |
| `rust/crates/agent-runtime` | Run 状态机、工具循环、压缩、Steering、证据账本、Mission、子代理、协调状态机和 Workflow |
| `rust/crates/agent-provider` | OpenAI 兼容、DeepSeek、Anthropic 与 echo Provider，支持流式事件、重试和故障切换 |
| `rust/crates/agent-tools`、`agent-builtin-tools`、`agent-tool-recipes` | 工具注册表、工作区边界内置工具、YAML 安全工具配方、HITL 与执行回执 |
| `rust/crates/agent-host` | 可选的 stdio JSONL 与 HTTP 嵌入宿主 |
| `web/frontend` | React 19 + Vite 源码，构建产物写入 `web/static/app` |
| `data/`、`config.yaml` | SQLite 数据库与 YAML 配置 |

### 目录结构

```text
CyberStrikeAI/
├── rust/
│   └── crates/
│       ├── csai-server/          # 产品后端服务
│       ├── agent-runtime/        # Agent 状态机与协调
│       ├── agent-provider/       # 模型 Provider
│       ├── agent-tools/          # 工具注册表与审批
│       ├── agent-builtin-tools/  # 工作区内置工具
│       ├── agent-tool-recipes/   # YAML 工具配方
│       ├── agent-session/        # 会话存储
│       ├── agent-host/           # 嵌入宿主
│       └── agent-core/           # 公共类型
├── web/
│   ├── frontend/                 # React 19 + Vite 前端源码
│   └── static/app/               # 预构建静态资源
├── agents/                       # 智能体提示词
├── roles/                        # 角色配置
├── skills/                       # 技能包
├── tools/                        # 工具配方
├── docs/                         # 中英文文档
├── scripts/                      # 构建与验收脚本
├── plugins/                      # 浏览器与 Burp 扩展
├── config.example.yaml           # 配置模板
├── run.sh                        # 启动脚本
├── upgrade.sh                    # 升级脚本
├── Dockerfile
└── docker-compose.yml
```

## 快速上手

### 环境要求

| 依赖 | 要求 | 用途 |
| --- | --- | --- |
| Rust | 稳定工具链 | 编译并运行 `csai-server` 与 Agent Runtime |
| Node.js + npm | Node.js 22+ | 重新构建前端（仓库已包含预构建产物） |
| Python | 3.10+，支持 `venv` | 本地安全工具依赖 |
| Git | 已加入 `PATH` | 拉取源码与 Web 端系统更新 |

运行前还需准备支持工具调用（Tool Calling）的模型渠道，以及任务所需的本地安全工具或外部 MCP 服务。仓库提供工具配方，但不自带第三方安全二进制。

### 本地启动

```bash
cp config.example.yaml config.yaml
bash run.sh --http
```

`run.sh` 会构建 Rust release 二进制、准备 Python 虚拟环境并启动服务。使用 `--http` 启用明文 HTTP；不带该参数时，如果未配置证书，服务会使用可复用的本地自签证书启用 HTTPS。默认端口为 `8080`，实际访问地址与首次生成的 `admin` 密码会输出到终端。

手动构建：

```bash
cargo build --release --manifest-path rust/Cargo.toml -p csai-server
./rust/target/release/csai-server --config config.yaml --http
```

重新构建前端：

```bash
cd web/frontend
npm ci
npm run build
```

构建产物写入 `web/static/app`，由 `csai-server` 直接托管。

### Docker Compose

预构建镜像已发布到 GHCR，无需本地构建，直接拉取即可：

```bash
git clone https://github.com/yunper-wang/CyberStrikeAI.git
cd CyberStrikeAI
cp .env.example .env
docker compose pull
docker compose up -d
docker compose logs -f cyberstrike-ai
```

然后访问 <https://127.0.0.1:8080/>（自签名证书，浏览器提示时继续即可）。首次启动日志会打印随机生成的 `admin` 密码。

默认镜像为 `ghcr.io/yunper-wang/cyberstrikeai:slim`，含 `nmap` 等核心工具。如需全工具版 Kali 镜像，在 `.env` 中将 `CSAI_IMAGE` 改为 `ghcr.io/yunper-wang/cyberstrikeai:kali-kali`，再执行 `docker compose pull && docker compose up -d`。

如需从源码本地构建，执行 `docker compose up -d --build`（默认 `slim` 目标；在 `.env` 中设置 `CSAI_DOCKER_TARGET=kali` 可构建 Kali 目标）。默认数据持久化在 `./docker-data/`；由反向代理终止 TLS 时设置 `CYBERSTRIKE_HTTP=true`。

## 配置说明

完整配置项以 [`config.example.yaml`](config.example.yaml) 为准。常用配置段：

| 配置段 | 说明 |
| --- | --- |
| `server` | 监听地址、端口、TLS 证书、HTTP→HTTPS 重定向、静态目录 |
| `database` | SQLite 数据库路径 |
| `auth` | 会话有效期、初始管理员与登录策略 |
| `ai.channels` / `ai.default_channel` | 模型渠道、Provider、Base URL、API Key 与默认模型 |
| `openai` | 旧版 OpenAI 兼容配置兼容入口 |
| `agent` | 最大迭代次数、任务超时、工作区根目录、shell/网络工具开关 |
| `security` | 工具目录、命令策略、沙箱与执行限制 |
| `mcp` | 内置 MCP 服务与外部 MCP 配置 |
| `knowledge` | 知识库启用状态、存储路径与检索参数 |
| `update` | 系统更新仓库与构建配置 |

浏览器不会传入模型密钥；API Key 与令牌只保存在服务端配置或环境变量中。模型渠道可在界面的 **系统设置 → 模型通道与连接测试** 中配置。

## Agent Runtime 说明

Runtime 直接持有内置工具与 YAML 工具配方。默认内置工具为 `read_file`、`write_file`、`list_files`、`grep`，全部限制在 `agent.workspace_root_dir` 内，并阻止路径穿越与符号链接逃逸；`shell` 与 `http_fetch` 默认关闭，需显式启用。

- **Provider**：OpenAI 兼容、DeepSeek、Anthropic 与 echo；支持文本、推理、工具调用增量和 usage 事件，以及超时、重试和 `fallback_models` 故障切换。
- **工具安全**：参数增量拼接与 JSON 校验、并发执行、取消、幂等执行回执、输出隔离与 spill 文件、JSON Schema 输入/输出校验。
- **上下文与恢复**：滑动窗口/模型摘要压缩、孤立 Tool 消息清理、步数预算收尾、`native-session.json` 原子持久化与中断恢复。
- **HITL 与证据**：审批策略、审批超时、`hitl_interrupts` 持久化、工具证据账本、独立 Reviewer Mission 与 checkpoint。
- **多代理协调**：
  - `subagent`：隔离子 Run，继承父 Run 当前模型与白名单工具，限制递归深度。
  - `write_todos` / `TaskCreate` / `TaskGet` / `TaskUpdate` / `TaskList`：操作按对话持久化的 Plan Board，强制最多一个 `in_progress`、依赖存在且无环、Run 隔离。
  - `transfer`：仅 `supervisor` 根 Run 可用，真实调用子代理并持久化 `running → completed/failed` 状态。
  - `exit`：`plan_execute` / `supervisor` 的唯一完成出口；未完成计划、运行中的 transfer、过期 `planRevision` 或重复退出都会被拒绝。
  - 角色 YAML 的 `tools` 白名单必须显式允许模式所需的控制工具；子代理不继承控制工具。
- **Workflow**：顺序步骤与 `depends_on` DAG、缺失依赖/循环检测、拓扑波次并行、模板变量与审批恢复。

## 前端开发

前端位于 `web/frontend`，使用 React 19、Vite 和 Cytoscape：

```bash
cd web/frontend
npm ci
npm run dev       # 本地开发
npm run build     # 构建到 web/static/app
npm run audit:api # 校验前端调用与 Rust 路由契约
npm run test:unit
npm run test:ui
```

`npm run audit:api` 以 Rust `Router::route` 为唯一来源，检查前端 API 调用是否与后端契约匹配。

## 文档

| 主题 | 链接 |
| --- | --- |
| 文档索引 | [中文](docs/zh-CN/README.md) · [English](docs/en-US/README.md) |
| Rust 运行时与后端细节 | [`rust/README.md`](rust/README.md) |
| Agent 运行时 | [中文](docs/zh-CN/agent-runtime.md) · [English](docs/en-US/agent-runtime.md) |
| 多代理协调 | [中文](docs/zh-CN/multi-agent-runtime.md) · [English](docs/en-US/multi-agent-runtime.md) |
| 部署 | [中文](docs/zh-CN/deployment.md) · [English](docs/en-US/deployment.md) |
| 配置 | [中文](docs/zh-CN/configuration.md) · [English](docs/en-US/configuration.md) |
| API 参考 | [中文](docs/zh-CN/api-reference.md) · [English](docs/en-US/api-reference.md) |
| 安全模型 | [中文](docs/zh-CN/security-model.md) · [English](docs/en-US/security-model.md) |
| 测试 | [中文](docs/zh-CN/testing.md) · [English](docs/en-US/testing.md) |

## 测试与质量门禁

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

两项默认 `ignored` 的 C2 测试会真实编译并运行原生 beacon：

```bash
cd rust
cargo test -p csai-server --lib c2::tests::native_beacon_template_compiles_for_the_host --locked -- --ignored --nocapture
cargo test -p csai-server --test server_api native_rust_beacon_runs_real_encrypted_http_task --locked -- --ignored --nocapture
```

`scripts/run-production-acceptance.sh` 封装本地验收流程，并支持通过 `--live` 检查已部署实例。

## 运维与排障

- **HTTPS 自签证书**：浏览器提示证书不受信任属于自签证书正常现象；生产环境建议配置可信证书或由反向代理终止 TLS。
- **模型请求失败**：`provider transport error`、`error decoding response body` 通常与模型网关不可达、代理配置、响应格式或超时有关。先在 **系统设置 → 模型通道与连接测试** 检查 Base URL、API Key、模型名和网络连通性。
- **系统更新**：应用内更新会拉取 `update.repo` 配置的 Git 仓库、构建 Rust release 二进制、原子替换当前二进制，并保留上一版本用于回滚；它不负责 systemd、supervisor 或容器编排。
- **备份恢复**：`CSAIBKP1` 导出与清单检查可在线完成；恢复为离线流程，先停止服务、保留 `data/` 与主密钥，再按归档清单恢复。
- **存储清理**：可在界面预览后确认清理，删除范围与权限由后端校验。

## 运行边界

- Plugin 的 Release/Git 制品必须由插件仓库提供可验证入口；容器驱动要求本机 Docker 与 Docker Compose。
- C2 原生 Rust payload 构建要求运行环境具备 `rustc`、`cargo` 与目标工具链；`slim` / `kali` 镜像默认不内置 Rust 工具链。
- 系统更新要求服务从 Git worktree 运行并具备 Rust 工具链；容器编排与 systemd/supervisor 仍由部署环境负责。
- 自动化测试不替代真实部署环境的 live 验收；模型兼容性、Token 成本与真实目标效果取决于实际配置。
- 请仅在拥有或获得明确授权的系统上使用本软件，并遵守约定范围与适用法律。

## 浏览器与代理插件

- Burp Suite 扩展：[`plugins/burp-suite/cyberstrikeai-burp-extension`](plugins/burp-suite/cyberstrikeai-burp-extension)
- Chrome / Edge 扩展：[`plugins/browser-extension/cyberstrikeai-browser-extension`](plugins/browser-extension/cyberstrikeai-browser-extension)

## 许可证

本项目基于 [Apache License 2.0](LICENSE) 发布，保留原始版权声明与第三方许可证。安全问题请按 [SECURITY.md](SECURITY.md) 报告。
