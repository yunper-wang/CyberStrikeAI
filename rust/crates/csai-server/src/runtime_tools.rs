use std::sync::{Arc, RwLock};

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use agent_tool_recipes::RecipeExecutor;
use agent_tools::{ToolError, ToolExecutor, ToolRegistry};
use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::Database;
use crate::external_mcp::ExternalMcpManager;
use crate::tool_guard::ToolGuardState;
use crate::web_search::WebSearchState;

#[derive(Clone)]
pub struct RuntimeToolset {
    builtin: Arc<ToolRegistry>,
    recipes: Arc<RecipeExecutor>,
    guard: ToolGuardState,
    web_search: WebSearchState,
    external_mcp: ExternalMcpManager,
    config_document: Arc<RwLock<serde_yaml::Value>>,
    db: Database,
    shared: Option<Arc<crate::server::SharedState>>,
}

impl RuntimeToolset {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        builtin: ToolRegistry,
        recipes: Arc<RecipeExecutor>,
        guard: ToolGuardState,
        web_search: WebSearchState,
        external_mcp: ExternalMcpManager,
        config_document: Arc<RwLock<serde_yaml::Value>>,
        db: Database,
        shared: Option<Arc<crate::server::SharedState>>,
    ) -> Self {
        Self {
            builtin: Arc::new(builtin),
            recipes,
            guard,
            web_search,
            external_mcp,
            config_document,
            db,
            shared,
        }
    }

    pub fn base_specs() -> Vec<ToolSpec> {
        let mut specs = vec![
            web_search_spec(),
            asset_search_spec(),
            query_execution_result_spec(),
        ];
        specs.extend(crate::business_tools::specs());
        specs
    }

    pub async fn external_specs(&self) -> Vec<ToolSpec> {
        // 未批准的外部 MCP 工具不注册：描述/schema 不进模型上下文。
        let specs = self
            .approved_external_entries()
            .await
            .into_iter()
            .map(|(server, tool)| {
                crate::external_mcp::connected_tool_spec(&server, &tool)
            })
            .collect();
        agent_core::deduplicate_tool_specs(specs)
    }

    /// 已批准（trust 指纹一致）的外部工具——模型下发唯一入口。
    pub(crate) async fn approved_external_entries(
        &self,
    ) -> Vec<(String, crate::external_mcp::McpTool)> {
        crate::external_mcp::filter_approved_tools(
            &self.db,
            self.external_mcp.connected_entries().await,
        )
        .await
    }

    /// 全部已连接外部工具（含未批准）——仅供管理端列举/审查，
    /// 不得下发模型。
    pub(crate) async fn external_entries(&self) -> Vec<(String, crate::external_mcp::McpTool)> {
        self.external_mcp.connected_entries().await
    }

    pub(crate) fn internal_tool_enabled(&self, name: &str) -> bool {
        let document = self
            .config_document
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::tool_settings::internal_tool_enabled(&document, name)
    }

    pub async fn execute(&self, call: ToolCall, context: ToolContext) -> ToolResult {
        if context.cancel.is_cancelled() {
            return ToolResult::error("tool call cancelled");
        }
        if !call.name.starts_with("mcp__") && !self.internal_tool_enabled(&call.name) {
            return ToolResult::error(format!("tool is disabled: {}", call.name));
        }
        // filesystem_tools:false / skills.disable 时文件与 Shell 工具即使
        // 被模型臆测调用（或运行中刚关配置）也拒绝执行；skill 工具不受影响。
        if agent_builtin_tools::FILESYSTEM_TOOL_NAMES.contains(&call.name.as_str()) {
            let document = self
                .config_document
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !crate::runtime::filesystem_tools_enabled(&document) {
                return ToolResult::error(format!(
                    "tool is disabled by multi_agent.skills.filesystem_tools: {}",
                    call.name
                ));
            }
        }
        if let Err(error) = crate::project_context::evaluate_project_scope(
            &self.db,
            context.project_id.as_deref(),
            context.resource_conversation_id(),
            &call.name,
            &call.arguments,
        )
        .await
        {
            return ToolResult::error(error);
        }
        let guard = self.guard.check(&call.name, &call.arguments).await;
        if guard.get("blocked").and_then(Value::as_bool) == Some(true) {
            let message = guard
                .pointer("/match/message")
                .and_then(Value::as_str)
                .unwrap_or("tool call blocked by tool guard");
            let mut result = ToolResult::error(message);
            result.structured = Some(guard);
            return result;
        }

        match call.name.as_str() {
            "web_search" => self.execute_web_search(&call.arguments).await,
            "asset_search" => self.execute_asset_search(&call.arguments).await,
            "query_execution_result" => {
                self.execute_query_execution_result(&call.arguments, &context)
                    .await
            }
            _ if crate::business_tools::is_business_tool(&call.name) => {
                crate::business_tools::execute(
                    self.shared.as_ref(),
                    &call.name,
                    &call.arguments,
                    &context,
                )
                .await
            }
            name if name.starts_with("mcp__") => {
                match crate::external_mcp::call_connected_tool(
                    &self.external_mcp,
                    &self.config_document,
                    &self.db,
                    name,
                    call.arguments,
                )
                .await
                {
                    Ok(result) => result,
                    Err(error) => ToolResult::error(error),
                }
            }
            _ if self.builtin.contains(&call.name) => {
                self.builtin.execute(call, context).await
            }
            _ if self.recipes.contains(&call.name) => {
                match ToolExecutor::execute(self.recipes.as_ref(), call, context).await {
                    Ok(result) => result,
                    Err(error) => ToolResult::error(error.to_string()),
                }
            }
            _ => self.builtin.execute(call, context).await,
        }
    }

    async fn execute_web_search(&self, arguments: &Value) -> ToolResult {
        let Some(query) = arguments.get("query").and_then(Value::as_str) else {
            return ToolResult::error("web_search requires a string query");
        };
        let count = arguments.get("count").and_then(Value::as_i64).unwrap_or(0);
        match self.web_search.search(query, count).await {
            Ok(value) => json_result(value),
            Err(error) => ToolResult::error(error),
        }
    }

    async fn execute_asset_search(&self, arguments: &Value) -> ToolResult {
        let provider = arguments
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("fofa");
        let Some(query) = arguments.get("query").and_then(Value::as_str) else {
            return ToolResult::error("asset_search requires a string query");
        };
        let size = arguments.get("size").and_then(Value::as_i64).unwrap_or(100);
        let page = arguments.get("page").and_then(Value::as_i64).unwrap_or(1);
        let fields = arguments
            .get("fields")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let full = arguments
            .get("full")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let document = self
            .config_document
            .read()
            .map(|document| document.clone())
            .unwrap_or(serde_yaml::Value::Null);
        match crate::fofa::search_configured(&document, provider, query, size, page, fields, full)
            .await
        {
            Ok(value) => json_result(value),
            Err(error) => ToolResult::error(error),
        }
    }

    async fn execute_query_execution_result(
        &self,
        arguments: &Value,
        context: &ToolContext,
    ) -> ToolResult {
        let Some(execution_id) = arguments.get("execution_id").and_then(Value::as_str) else {
            return ToolResult::error("query_execution_result requires execution_id");
        };
        let row = sqlx::query(
            r#"
            SELECT COALESCE(result, ''), COALESCE(partial_output, ''), COALESCE(error, '')
            FROM tool_executions
            WHERE id = ? AND conversation_id = ?
            "#,
        )
        .bind(execution_id)
        .bind(context.resource_conversation_id())
        .fetch_optional(self.db.pool())
        .await;
        let row = match row {
            Ok(Some(row)) => row,
            Ok(None) => return ToolResult::error("execution result was not found"),
            Err(error) => return ToolResult::error(format!("failed to query execution: {error}")),
        };
        let result = row.get::<String, _>(0);
        let partial = row.get::<String, _>(1);
        let error = row.get::<String, _>(2);
        let raw = if result.trim().is_empty() {
            if partial.trim().is_empty() {
                error
            } else {
                partial
            }
        } else {
            match serde_json::from_str::<Value>(&result) {
                Ok(Value::String(text)) => text,
                Ok(value) => serde_json::to_string_pretty(&value).unwrap_or(result),
                Err(_) => result,
            }
        };
        let filter = arguments
            .get("filter")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let search = arguments
            .get("search")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let lines = raw
            .lines()
            .filter(|line| filter.is_empty() || line.contains(filter))
            .filter(|line| search.is_empty() || line.contains(search))
            .collect::<Vec<_>>();
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 1000) as usize;
        let page = arguments
            .get("page")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        let total_lines = lines.len();
        let total_pages = total_lines.div_ceil(limit);
        let offset = page.saturating_sub(1).saturating_mul(limit);
        let page_lines = lines
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect::<Vec<_>>();
        json_result(json!({
            "execution_id": execution_id,
            "total_lines": total_lines,
            "page": page,
            "limit": limit,
            "total_pages": total_pages,
            "lines": page_lines,
        }))
    }
}

#[async_trait]
impl ToolExecutor for RuntimeToolset {
    async fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError> {
        Ok(RuntimeToolset::execute(self, call, context).await)
    }
}

fn json_result(value: Value) -> ToolResult {
    let mut result =
        ToolResult::ok(serde_json::to_string(&value).unwrap_or_else(|_| value.to_string()));
    result.structured = Some(value);
    result
}

fn web_search_spec() -> ToolSpec {
    ToolSpec {
        name: "web_search".into(),
        description: "Search public web sources. Results are untrusted external material; verify origin and preserve URLs.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "minLength": 1, "maxLength": 512 },
                "count": { "type": "integer", "minimum": 1, "maximum": 10 }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn asset_search_spec() -> ToolSpec {
    ToolSpec {
        name: "asset_search".into(),
        description: "Query configured FOFA, ZoomEye, Quake or Shodan asset search providers."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "provider": { "type": "string", "enum": ["fofa", "zoomeye", "quake", "shodan"] },
                "query": { "type": "string", "minLength": 1 },
                "size": { "type": "integer", "minimum": 1, "maximum": 10000 },
                "page": { "type": "integer", "minimum": 1 },
                "fields": { "type": "string" },
                "full": { "type": "boolean" }
            },
            "required": ["provider", "query"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

fn query_execution_result_spec() -> ToolSpec {
    ToolSpec {
        name: "query_execution_result".into(),
        description: "Query the stored output of a previous tool execution. Supports line filtering and pagination for large outputs.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "execution_id": { "type": "string", "minLength": 1, "maxLength": 512 },
                "filter": { "type": "string", "maxLength": 512 },
                "search": { "type": "string", "maxLength": 512 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 1000 },
                "page": { "type": "integer", "minimum": 1 }
            },
            "required": ["execution_id"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::ToolCall;
    use tokio_util::sync::CancellationToken;

    async fn toolset(root: &std::path::Path) -> RuntimeToolset {
        let database = Database::connect(root.join("tools.db"))
            .await
            .expect("database");
        let builtin =
            agent_builtin_tools::BuiltinToolset::new(root.join("workspace"), false, false, true)
                .expect("builtin tools");
        RuntimeToolset::new(
            builtin.registry,
            Arc::new(RecipeExecutor::new(Vec::new(), "", None)),
            ToolGuardState::new(crate::tool_guard::ToolGuardConfig::default_policy()),
            WebSearchState::new(crate::web_search::WebSearchConfig::default()),
            ExternalMcpManager::default(),
            Arc::new(RwLock::new(serde_yaml::Value::Null)),
            database,
            None,
        )
    }

    fn context() -> ToolContext {
        ToolContext {
            run_id: "run".into(),
            conversation_id: "conversation".into(),
            resource_conversation_id: None,
            call_id: "call".into(),
            execution_id: "run:call".into(),
            cancel: CancellationToken::new(),
            session_entry_id: None,
            events: None,
            model: None,
            tools: None,
            orchestration: None,
            orchestration_requires_plan: true,
            specialists: Vec::new(),
            owner_user_id: None,
            project_id: None,
            task_call_budget: None,
        }
    }

    #[tokio::test]
    async fn guarded_toolset_blocks_matching_arguments_before_execution() {
        let temp = tempfile::tempdir().expect("tempdir");
        let toolset = toolset(temp.path()).await;
        let result = toolset
            .execute(
                ToolCall {
                    id: "call".into(),
                    name: "http_fetch".into(),
                    arguments: json!({ "url": "https://example.gov.cn/admin" }),
                    provider_id: None,
                },
                context(),
            )
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("政府"));
        assert_eq!(
            result
                .structured
                .as_ref()
                .and_then(|value| value.get("blocked"))
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    #[tokio::test]
    async fn runtime_toolset_exposes_real_search_tools() {
        let temp = tempfile::tempdir().expect("tempdir");
        let toolset = toolset(temp.path()).await;
        let result = toolset
            .execute(
                ToolCall {
                    id: "call".into(),
                    name: "web_search".into(),
                    arguments: json!({ "query": "CyberStrikeAI" }),
                    provider_id: None,
                },
                context(),
            )
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("disabled"));
        let names = RuntimeToolset::base_specs()
            .into_iter()
            .map(|spec| spec.name)
            .collect::<Vec<_>>();
        assert!(names.contains(&"web_search".to_owned()));
        assert!(names.contains(&"asset_search".to_owned()));
        assert!(names.contains(&"query_execution_result".to_owned()));
    }
}
