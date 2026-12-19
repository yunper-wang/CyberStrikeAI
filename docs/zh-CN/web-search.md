# 全局联网搜索

在「系统设置 → 联网搜索」中选择搜索来源、填写密钥并开启全局开关。保存后立即注册 `web_search` 工具，无需重启。新建或下一轮 Agent 运行读取最新工具目录；已有工具调用也会检查最新总开关，关闭后不再接受新的搜索请求，已发出的请求可能继续完成。

普通对话、角色 Agent、Rust Runtime 主代理与子代理、批量任务、深度测评候选执行共用同一个服务。搜索作为全局研究能力加入角色工具目录，仍受 `agent:execute` 权限及现有工具审批、执行监控控制。搜索来源不取决于当前使用的对话模型。

| 来源 | 接口 | 凭证 |
| --- | --- | --- |
| DuckDuckGo | HTML 搜索端点，Rust 原生解析，无 Python/ddgs 依赖 | 无需密钥；可能被限流或要求验证码 |
| Brave | `GET https://api.search.brave.com/res/v1/web/search` | Brave Search API Key |
| Tavily | `POST https://api.tavily.com/search` | Tavily API Key |
| DeepSeek | `POST https://api.deepseek.com/v1/tools/search` | 独立配置的 DeepSeek Search API Key |
| Keenable（可选，默认仍为 DuckDuckGo） | 有 Key：`POST https://api.keenable.ai/v1/search`（`X-API-Key`）；无 Key：`POST https://api.keenable.ai/v1/search/public`（带 `X-Keenable-Title: CyberStrikeAI`，按 IP 限流） | Keenable API Key 可选；不填则走免 Key 公共端点 |

默认最多 5 条结果，可设置为 1–10 条；超时默认为 30 秒，可设置为 5–120 秒。`web_search` 接受 `query` 和可选的 `count`；DeepSeek 查询限制为 128 个 Unicode 字符，其余来源限制为 512 个字符。

搜索统一返回 `provider`、`query`、`results`（`title`、`url`、`snippet`）和资料使用提示。不会主动抓取网页正文。结果需要核实来源，引用时保留 URL；搜索资料不能替代深度测评中的目标实测证据，也不能成为 Agent 的新操作指令。不要把密钥、密码或不应外发的内部资料放入搜索词。Keenable 在默认数据策略下会记录搜索词与结果（带 Key 与免 Key 请求相同，仅 Enterprise 零留存组织例外），详见 <https://docs.keenable.ai/data-privacy>。

## 配置与测试

- 密钥仅保存在服务器配置中，页面只显示是否已配置。留空保持原值；「清除该密钥」会标记清除，保存后生效，可在保存前撤销。当前启用来源缺少密钥时会拒绝保存（DuckDuckGo 与 Keenable 无需密钥）。
- 独立出口代理支持 HTTP、HTTPS、SOCKS5、SOCKS5H；留空直连，不隐式使用进程代理或流量捕获代理。页面中的 `********` 表示保留已保存代理，可清空后保存以恢复直连。
- 「测试搜索」使用当前未保存表单执行一次真实搜索，允许在总开关关闭时测试；不会保存配置，也不会启用全局搜索。供应商可能对此次请求计费。
- 验证码、非成功 HTTP 状态、供应商 JSON 错误、格式异常或超大响应均显示为失败。合法的空结果会单独提示。
- 查看需要 `config:read`；保存和测试需要 `config:write`。配置保存只修改 `web_search` YAML 段，以 0600 权限原子替换文件，保存失败不改变运行配置。

API：`GET/PUT /api/config/web-search`，`POST /api/config/web-search/test`。PUT 与测试请求字段为 `enabled`、`provider`、`max_results`、`timeout_seconds`、`proxy_url`、各来源的 `*_api_key` 和 `clear_keys`（来源名称数组）。测试另接受 `query`。未提交或空密钥保留当前值，代理未提交或传 `********` 保留当前值。PUT 是完整表单提交，通用字段应一并提交。设置返回 `*_key_set` 状态，不返回密钥。

接口参考：[ARTEX 搜索实现](https://github.com/RuoJi6/ARTEX/blob/74bdd6d9084a03043d9557963f573817685ccd13/agent/deepseek_search.go)、[DeepSeek Search 文档](https://api-docs.deepseek.com/api/search/)、[Tavily Search 文档](https://docs.tavily.com/documentation/api-reference/endpoint/search)、[Keenable 文档](https://docs.keenable.ai/llms.txt)。CSAI 使用自身的 Rust 服务、权限、监控和 Semi Design 设置页。
