# 单代理与多代理运行时

CyberStrikeAI 由 Rust `csai-server` 内的原生 Agent Runtime 承载单代理、多代理、工作流、批量任务与机器人执行；工具执行、HITL、执行回执、会话、上下文压缩与结果验收均由 Rust 链路完成。完整架构与配置见 [`rust/README.md`](../../rust/README.md) 和 [Agent Runtime](agent-runtime.md)。

## 入口与模式

- 单代理：`POST /api/agent`、`POST /api/agent/stream`、`POST /api/agent/runs`，模式值 `single`。
- 多代理：`POST /api/multi-agent`、`POST /api/multi-agent/stream`、`POST /api/multi-agent/runs`，模式 `deep`、`plan_execute`、`supervisor`。
- 机器人、批量任务及工作流 Agent 节点复用同一运行时调度入口。

旧 `/api/eino-agent` 路由和 `eino_single` 模式只作为输入兼容，实际执行统一进入 Rust Runtime。

## 分工

| 模式 | 行为 |
| --- | --- |
| single | 一个运行时会话调用被允许的工具完成当前工作 |
| deep | 主代理通过 task 委派专家，核对返回结果并综合交付 |
| plan_execute | 维护计划，逐步委派 executor，根据结果调整后续步骤，受规划轮数与 Agent 轮数限制 |
| supervisor | 按专家职责委派 task／transfer_to_agent，汇总后通过 exit 交付 |

主代理与专家定义继续位于 `agents/` 的 Markdown 文件。主代理提示文件为 `orchestrator.md`、`orchestrator-plan-execute.md`、`orchestrator-supervisor.md`。子代理绑定角色可以缩小工具范围，不得扩大主代理的工具集合。

## 工具与能力

Runtime 直接使用 `agent-builtin-tools`、YAML 工具配方、MCP 与工具注册表，并统一执行权限、HITL、JSON Schema 校验与持久化执行回执。工具较多时使用 `tool_search` 按需暴露定义，`codemode` 可批量编排工具调用。

## 生命周期

- 补充指令通过 steering 在工具批次后的安全点进入后续推理。
- 立即取消同时中止模型请求和当前工具。
- 中断后的未提交工具结果标记为不确定，恢复前必须核对执行记录，不能自动当作成功或直接重放。
- 会话、上下文压缩结果与异步 Run 事件持久化到 JSONL / SQLite；服务重启后恢复可读状态，未完成 Run 标记为 `interrupted`。
- 完成状态由宿主结果验收决定；存在待完成工具或缺少执行证据时不得升级为任务完成。
