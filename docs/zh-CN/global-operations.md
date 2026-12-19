# 全局研究、证据诊断、备份迁移与任务容器

`csai-server` 的 Rust 默认后端已提供全局研究、HTTP 原始证据与重发器、模型诊断、HITL、实例加密备份导出/校验及运维健康接口。本文中的 `internal/...`、`-restore-backup` 等实现细节仅适用于 `run.sh --engine go` 的旧 Go + Pi 兼容路径；默认 Rust 服务的接口、权限与离线恢复边界以 [`rust/README.md`](../../rust/README.md) 为准。

## 功能与入口

| 功能 | 用户入口 | 全局接入 |
| --- | --- | --- |
| 网页正文读取 | 系统设置 → 全局能力 → 网页读取 | `web_fetch`，普通对话、角色 Agent、Pi 多代理、批量任务、深度测评共用 |
| HTTP 证据与请求重发 | 对话顶栏「会话证据」；深度测评 → 证据「HTTP 原始证据」；漏洞详情 → HTTP 原始证据；MCP → 证据与诊断 | `http_request`、`http-framework-test`、`read_http_evidence`、`bind_http_evidence` 统一入库，并打通漏洞复测与报告导出 |
| 模型诊断 | 全局能力开启；证据与诊断中选择模型诊断 | Pi 原生 provider 回调（保留 `*_tokens` 指标字段）；Go OpenAI/Claude 及 TypeSafe HTTP transport |
| 备份与迁移 | 系统设置 → 备份迁移 | 同盘 `.backups` 导出与自动清理、上传校验；停机后 `-restore-backup` 执行恢复 |
| 审批脚本快照 | 全局能力 → 审批时审查脚本快照 | 普通对话与 Pi 全模式共用 HITL 快照与执行副本绑定，自动清理过期临时脚本 |
| 任务容器 | 全局能力 → 任务容器 | 共用 ShellSession、Pi 原生工具 operations（含 `skills/` 只读访问）、宿主机受控 `native-grep`、命令级取消不毁容器 |

新增开关默认关闭，避免升级时自动记录敏感正文或改变已有任务执行环境。示例配置见 `config.example.yaml` 的 `operations` 段。保存立即更新工具注册与服务配置；已开始的 HTTP 请求可能继续完成。

## Pi 原生优先

核对的是项目锁定并安装的 `@earendil-works/pi-coding-agent` / `pi-ai` **1.10.0** 导出 API，不假定其他版本行为。

- 文件读取、写入、编辑、目录列表、文件查找与 Shell 使用 `createReadTool`、`createWriteTool`、`createEditTool`、`createLsTool`、`createFindTool`、`createGrepTool`、`createBashTool`。保留 CSAI 工具名，复用 Pi 的 schema、编辑逻辑、图片处理、截断和结果格式。
- operations 委托给宿主；宿主继续执行权限、范围、取消、容器和 IO 校验。禁止 SDK 默认工具绕过主机边界。
- `native_grant → native_operation → native_result` 桥接把多次底层 IO 包在**一次审批、一条最终回执**内，避免深度测评恢复时拿到 stat/read 中间结果。重复 operation ID 不重复执行副作用，不同参数复用 ID 会被拒绝。
- Pi 原生 grep 的搜索主体固定调用本地 ripgrep，未提供远程进程 operations 接口。通过 `native-grep.ts` 在受管 Node 进程中执行原生 `createGrepTool`，统一纳入 ShellSession / 容器；Docker 镜像补齐 ripgrep。旧 Go 分支仅供兼容旧 worker，不是新 Pi 会话的默认实现。
- 模型诊断使用 `onPayload`、`onResponse`、`provider_stream_event` 和会话结束事件。保留调用方已有 callback，不重写 Pi 的重试、模型切换、会话、压缩或调度循环。
- Pi 记录的是实际 provider payload、响应状态、**解析后、归一化前的 provider 事件**及明确标记的最终会话结果（包含失败原因）。它不是逐字节 SSE，页面与数据来源都明确区分。Go 模型 HTTP transport 则保留有界原始响应。
- 当前 Pi 没有内置 WebFetch、HTTP 证据数据库或整个 CSAI 实例的备份恢复；这些作为宿主服务注册进入 Pi 的工具流水线。

关键文件：

- `runtime/pi/src/native-tools.ts`、`runtime/pi/src/native-grep.ts`、`runtime/pi/src/diagnostics.ts`、`runtime/pi/src/worker.ts`
- `internal/agentruntime/native.go`、`pool.go`、`types.go`
- `internal/multiagent/pi_native_io.go`、`pi_local_tools.go`

## 研究、HTTP 证据与权限

`internal/webresearch` 只接受 HTTP(S)，网页读取禁止环回、链路本地和私网目标。HTTP 请求工具可由全局管理员显式允许 RFC1918/ULA 私网，但仍禁止环回和链路本地。每次跳转重新校验 DNS；连接固定到校验后的 IP，HTTP/HTTPS 代理通过 CONNECT 连接固定地址，保留目标 Host / TLS SNI。没有代理失败后的直连回退。网页读取复用独立搜索出口；目标 HTTP 工具复用全局测试代理设置并遵守深度测评的动态出口覆盖。代理池每次只选择一个节点，连接失败进入冷却，不在同一次调用中重发请求。手动重发使用当前全局测试代理设置。

网页读取允许最多五次跳转，提取正文并去除脚本/样式等内容。HTTP 请求工具发送一次，不自动重试、不自动跟随跳转；重发器只有在用户点击「发送一次」后才发送。

`internal/evidence` 使用部署环境原有的凭据加密密钥，以 AES-GCM 保存有界正文，并保存 SHA-256。常见认证头（Authorization/Cookie/Token 等）不落盘；模型配置中的密钥和自定义鉴权头值在捕获时脱敏。业务自定义字段不能仅靠名称保证识别，因此正文仍按敏感数据加密和授权访问。新表的脱敏和保留期不替代现有会话、工具回执的日志治理；这些记录仍按原有项目权限和保留策略管理。诊断正文仍可能含业务上下文，因此开启是显式操作，模型记录仅同时具备全局 `config:read` 与全局 `monitor:read` 的用户可读。HTTP 记录检查 `monitor:read` 和会话/项目归属；权限过滤在分页之前执行。工具读取还会检查 Agent 和会话权限。导出是脱敏视图，不会恢复已移除的鉴权信息。

证据绑定只接受同项目或同对话的未归档漏洞，分别标明 baseline / proof / verification / supporting。已绑定证据不自动清理；删除会话或项目清理其记录，删除漏洞解除外键绑定。默认保留七天，清理在启动和活跃记录写入期间执行。

**录制覆盖边界与来源元数据**：本轮统一覆盖内置 `http_request`（直连抓包 `direct_http`）、现有主力工具 `http-framework-test`（输出解析桥接 `tool_stdout_bridge`）、`web_fetch`（公开网页抓取 `web_fetch`），并开放受 RBAC 校验的 `POST /api/evidence/import`（外部导入 `external_import`），支持浏览器扩展与 Burp Suite 插件将人工挑选的请求/响应直接写入同一 `operation_evidence` 证据库。每条记录均保留 `provenance`（采集方式、导入来源、客户端/服务端截断标记、脱敏转换标记及备注），便于区分直连包与解析/导入证据。仍未实现 MITM CA 或任意外部二进制扫描器的网卡级自动抓包。

## 全入口统一目标范围门禁

项目 `scope_json` 的目标边界由 `internal/project.TargetScopeGuard` 在所有主要执行入口统一强制校验，覆盖普通对话、Pi 多代理、工作流、批量任务、机器人、深度测评、直接 MCP、外部 MCP、Pi 本机 `execute` Shell 以及手动 HTTP 重发器（`POST /api/evidence/request`）：

- **默认强制黑名单（`exclude` / `deny`）**：项目配置了排除域名、通配符、IP、CIDR 或 `deny` 约束后，任何命中排除目标的调用均在执行前拦截。
- **可选白名单严格模式（`strict_targets: true`）**：可在项目设置页开启；开启且配置了 `targets` 后，除内部只读记录工具与公开检索（`web_search` / `web_fetch` 仍遵守 `exclude`）外，对不在 `targets` 内的主机或 IP 发起的工具调用将被程序拦截。
- 深度测评任务级排除范围（`Objective` / `Scope` / 任务 `deny` 约束）与项目级范围门禁共用同一套匹配引擎。
- 边界说明：参数层范围门禁不能替代网络层隔离，无法拦截脚本内部硬编码地址、DNS 解析后的真实 IP 或服务端 302 跳转。

## 运行时节奏治理、能力巡检与统一复盘

- **Go 宿主运行时节奏限速器（`NoiseGovernor`）**：`internal/project/noise_governor.go` 为所有绑定项目或深度测评的 `http_request` 与手动重发请求按目标主机共享令牌桶 RPS、在途并发上限（`quiet` 2 RPS/1 并发、`balanced` 5 RPS/2 并发、`aggressive` 20 RPS/5 并发），并在收到 `429`/`503` 时自动解析 `Retry-After`（或按指数退避）设置跨会话共享冷却窗口。
- **跨入口能力与边界巡检（`GET /api/config/operations/health`）**：在「系统设置 → 全局能力」可一键核查当前全局开关、备份加密与 `secret.key` 姿态、Docker 沙箱可用性、限速器实时状态，以及全平台各执行入口（对话、多代理、深度测评、工作流、批量、机器人、内置/外部 MCP、重发器、插件导入）的实际控制覆盖矩阵。
- **统一会话复盘时间线（`GET /api/evidence/review`）**：在「会话证据」视图切换至「会话复盘时间线」，按 RBAC 权限聚合展示单次会话的工具执行、HITL 审批、HTTP 原始证据与漏洞发现，并汇总是否仍有运行中任务或待审批项。
- **全局项目加密凭据库（`/api/projects/:id/credentials` + `project_credentials` 工具）**：将加密凭据从深度测评扩展到全项目入口，支持 AES-256-GCM 静态加密、用途白名单（`allowed_purposes`）、过期时间（`expires_at`）、目标范围校验（`target_scope`）与一键撤销（`revoke`），列表与审计绝不回显明文。
- **外部 MCP 工具变更信任管理（`/api/external-mcp/:name/trust` 与 `approve`）**：对外部 MCP 工具描述和 Schema 生成规范化 SHA-256 基线，检测新增、删除或描述/Schema 篡改漂移并在全局健康巡检中告警，需操作员显式复核批准后更新基线。

## 深度测评适配

新工具通过同一 MCP 目录进入普通对话、角色、主/子 Agent、批量和深度测评，不建立第二套 Agent 引擎。

- `web_search`、`web_fetch` 不自动把公开参考资料纳入目标资产图。
- 搜索、公开网页读取以及读取/绑定已有证据的回执，不能作为新漏洞的目标实测证明。
- 公开网页快照只能以 supporting 角色关联漏洞。
- Pi 原生工具最终结果仍走原有 BeforeTool / AfterTool 和会话回执机制。
- 深度测评证据页、漏洞复测与报告导出均按 `monitor:read` 与项目/会话归属联动展示脱敏 HTTP 原始证据。

## 审批快照

仅在本来就需要 HITL 审批时追加脚本审查，不覆盖已有白名单和用户审批策略。

可静态识别的入口脚本展示路径、内容、大小和 SHA-256。动态展开、复合命令、内联解释器/模块执行、无法读取或超限时转人工；超过自动审查完整输入范围也转人工。审批后核对原脚本是否改变，再执行与原文件同目录的已审查副本，保留同目录导入的基本行为。修改参数需要重新审批。

快照覆盖**入口脚本**，不是递归依赖分析。脚本的 `__file__` 会指向副本。审查副本保存在工作目录，随工作区归档/清理管理。

## 任务容器

容器与会话工作区对齐，命令通过已有 ShellSession 进入 Docker，原生文件工具通过宿主受限 operations 访问相同挂载目录。使用非 root 用户、只读根文件系统、独立 tmpfs、drop ALL capabilities、no-new-privileges、内存/CPU/PID 限额。文件操作用 `os.Root` 阻止越界符号链接。

默认网络 `none` 禁止联网；`bridge` 为容器直接联网，自定义网络由管理员预先配置。当前没有实现 ARTEX 的 TUN/gVisor 全协议透明网关，不能宣称配置 bridge 后存在强制代理出口。已有 `http-framework-test` 的独立代理配置会显式传递给容器工具。**网络隔离边界**：即使开启任务容器且 `network: none`，Go 宿主内置网络工具（`http_request`、`web_fetch`、`web_search`）、独立外部 MCP 服务与受限宿主机 `pi_native_grep` 仍在宿主机进程运行，不受容器网络命名空间隔离。

单条命令超时或取消仅终止容器内对应执行进程（保留当前会话容器与 `/tmp`），任务结束或整体取消时删除受管容器；启动在数据库实例锁内核对并清理本安装遗留容器（Docker 离线时仅记录告警，不阻塞主服务启动），使用安装标签隔离不同实例。Docker 或镜像不可用时任务明确失败，不静默退回宿主执行。容器覆盖 Agent 的本地文件（`skills/` 只读）、Shell 和 YAML 命令；独立外部 MCP 服务与管理员维护终端不自动迁入容器。

## 备份恢复

备份包含当前配置的 data、独立知识库数据库、Pi 会话、工作区、知识库、技能、角色、Agent 定义、上传、C2 产物、兼容 checkpoint 及 reduction 目录。SQLite 使用 `VACUUM INTO` 快照，跳过 WAL/SHM、实例锁、符号链接、特殊文件以及本地明文 `data/secret.key`。每个普通文件均有大小和 SHA-256 清单。**备份归档强制使用独立口令加密**（Argon2id 派生密钥 + 流式分块 AES-256-GCM，输出 `.csai-backup`，防止备份文件落地后明文泄露 `config.yaml` 与业务数据）。无论使用外部 `CSAI_SECRET_KEY` 还是本地 `data/secret.key`，主密钥均**绝不打包进备份**，仅记录 SHA-256 指纹并在离线恢复时校验。

导出需要实例空闲和定时任务停止。维护门禁阻止新的 Agent、MCP 工具和 HTTP 写操作，后台存储清理也遵守门禁。上传校验需提供备份口令，仅校验和暂存，**不会在线替换数据库**。

停机后运行页面给出的 `-restore-backup` 命令（交互式终端会无回显提示输入备份口令，非交互环境可通过环境变量 `CSAI_BACKUP_PASSPHRASE` 传入）。恢复取得同一数据库实例锁，解密并验证归档路径、类型、重复条目、总大小、哈希、主密钥指纹和 SQLite 完整性，且**不会删除目标目录既有的 `data/secret.key`**；任务保持暂停，定时任务关闭，C2 保持禁用以避免恢复后自动拉起监听器。按目标实例存储路径恢复，保留目标监听、数据库路径、Pi Node/worker 路径和工具目录，重定位 Pi 运行根、已知文件索引和会话 header；历史消息/回执保留原文。

恢复使用 `os.Root` 限制写入位置，原文件留在各存储区的 `.restore-previous-*`，新文件同步后原子替换；持久日志支持启动前回滚中断恢复。data / sessions / workspace / knowledge / uploads / reduction / C2 / 兼容 checkpoint 按快照恢复，skills / roles / agents 合并以保留目标版本新内置资源。

范围限制：不包含外部 ASM 服务、远端 MCP、第三方插件独立数据库/容器卷；配置范围之外的历史自定义目录不会被自动猜测加入。恢复后仍需检查目标环境所需的外部工具和网络连接。
