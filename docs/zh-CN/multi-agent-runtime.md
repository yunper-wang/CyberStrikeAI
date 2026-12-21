# 单代理与多代理运行时

CyberStrikeAI 由 Rust `csai-server` 内的原生 Agent Runtime 承载单代理、多代理、工作流、批量任务与机器人执行；工具执行、HITL、执行回执、会话、上下文压缩与结果验收均由 Rust 链路完成。完整架构与配置见 [`rust/README.md`](../../rust/README.md) 和 [Agent Runtime](agent-runtime.md)。

## 入口与模式

- 单代理：`POST /api/agent`、`POST /api/agent/stream`、`POST /api/agent/runs`，模式值 `single`。
- 多代理：`POST /api/multi-agent`、`POST /api/multi-agent/stream`、`POST /api/multi-agent/runs`，模式 `deep`、`plan_execute`、`supervisor`。
- 机器人、批量任务及工作流 Agent 节点复用同一运行时调度入口。

所有入口统一进入 Rust Runtime，不再保留原版兼容路由别名。

## 分工

| 模式 | 行为 |
| --- | --- |
| single | 一个运行时会话调用被允许的工具完成当前工作 |
| deep | 主代理通过真实 `subagent` 委派隔离调查；需要多步组织时使用 Plan Board，核对返回结果并综合交付 |
| plan_execute | 使用持久化 Plan Board 维护任务依赖和执行状态，通过 `subagent` 委派执行步骤，并强制执行 `exit` 终态门禁 |
| supervisor | 通过真实 `transfer` 动态分派专家子代理，记录 transfer 生命周期，最终只能通过 `exit` 提交终态结果 |

主代理与专家定义继续位于 `agents/` 的 Markdown 文件。主代理提示文件为 `orchestrator.md`、`orchestrator-plan-execute.md`、`orchestrator-supervisor.md`。角色 YAML 的 `tools` 白名单会真正收窄可用工具；选择多代理模式时，白名单必须显式包含该模式所需的控制工具，宿主不会绕过白名单偷偷追加。子代理继承父 Run 当前模型和已允许的工具，但宿主会移除所有 orchestration 控制工具，避免子代理篡改主代理的计划、transfer 或 exit 状态。

每次子代理委派都使用唯一的内部会话键，避免并行子代理共享上下文；该键只用于隔离运行时会话，业务工具通过 `resource_conversation_id` 绑定到真实父对话，因此子代理可以正常调用 `record_vulnerability`、`upsert_project_fact` 等业务工具，同时仍接受父对话的访问权限校验。子代理轮次、工具调用结果和嵌套子代理进度会转换为 `ToolProgress` 事件写入父 Run、SSE 流和 `tool_executions.partial_output`。

## Plan Board、transfer 与 exit 状态机

- **Plan Board 持久化**：每个对话写入 `<workspace_root>/.runtime/coordination/<safe-conversation-id>/plan-board.json`，记录所属 `runId`、递增 `revision`、更新时间和任务列表。`write_todos` 可创建或替换当前 Run 的计划，`TaskCreate` / `TaskGet` / `TaskUpdate` / `TaskList` 提供细粒度操作；新 Run 不能修改旧 Run 的看板。
- **计划约束**：最多 64 个任务；`blockedBy` 只能引用已有任务且依赖图必须无环；同一时刻最多一个 `in_progress` 任务；未满足依赖的任务不能开始或完成；删除仍被依赖的任务会被拒绝。失败修改不会推进 revision 或写入磁盘。
- **transfer 生命周期**：`transfer` 仅在 `supervisor` 根 Run 可用，实际调用 `subagent` 并把子 Run 的完整任务上下文传入隔离会话。每次调用持久记录 `running` → `completed` 或 `failed`、child `runId`、响应摘要、错误和起止时间；transfer 运行期间禁止 `exit`。
- **exit 终态**：`exit` 只在 `plan_execute` / `supervisor` 根 Run 可用，每个 Run 只能成功记录一次。`plan_execute` 必须先建立非空 Plan Board，`status=completed` 时所有任务必须完成，`blocked` / `needs_input` 必须提供 `remainingGaps`；传入 `planRevision` 时必须与当前 revision 一致。`exit.summary` 会成为用户可见的最终回复，并立即结束 Run。
- **Native Workflow 门禁**：`plan_execute` 与 `supervisor` 会把 `exit` 设为宿主要求的完成工具；普通助手文本不能提前结束 Run，达到轮次预算后会要求模型保留进度并提交 `exit`。
- **Plan API**：`GET /api/conversations/{id}/plan-tasks` 直接读取持久化 Plan Board，并返回 `tasks`、`total`、`completed`、`inProgress`、`pending`、`activeStep`、`allCompleted`、`revision`、`runId`、当前 `running` 状态与 `activeExecutions`（含 `toolName` 和 `partialOutput`）。前端执行计划在运行期间显示子代理和工具的最新进度，而不是长期停留在 0%。

## 工具与能力

Runtime 直接使用 `agent-builtin-tools`、YAML 工具配方、MCP 与工具注册表，并统一执行权限、HITL、JSON Schema 校验与持久化执行回执。工具较多时使用 `tool_search` 按需暴露定义，`codemode` 可批量编排工具调用。

## 生命周期

- 补充指令通过 steering 在工具批次后的安全点进入后续推理。
- 立即取消同时中止模型请求和当前工具。
- 中断后的未提交工具结果标记为不确定，恢复前必须核对执行记录，不能自动当作成功或直接重放。
- 会话、上下文压缩结果与异步 Run 事件持久化到 JSONL / SQLite；服务重启后恢复可读状态，未完成 Run 标记为 `interrupted`。
- 完成状态由宿主结果验收决定；存在待完成工具或缺少执行证据时不得升级为任务完成。
