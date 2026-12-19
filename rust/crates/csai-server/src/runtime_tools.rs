use std::sync::{Arc, RwLock};

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use agent_tools::{ToolError, ToolExecutor, ToolRegistry};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::db::Database;
use crate::external_mcp::ExternalMcpManager;
use crate::tool_guard::ToolGuardState;
use crate::web_search::WebSearchState;

#[derive(Clone)]
pub struct RuntimeToolset {
    builtin: Arc<ToolRegistry>,
    guard: ToolGuardState,
    web_search: WebSearchState,
    external_mcp: ExternalMcpManager,
    config_document: Arc<RwLock<serde_yaml::Value>>,
    db: Database,
}

impl RuntimeToolset {
    pub fn new(
        builtin: ToolRegistry,
        guard: ToolGuardState,
        web_search: WebSearchState,
        external_mcp: ExternalMcpManager,
        config_document: Arc<RwLock<serde_yaml::Value>>,
        db: Database,
    ) -> Self {
        Self {
            builtin: Arc::new(builtin),
            guard,
            web_search,
            external_mcp,
            config_document,
            db,
        }
    }

    pub fn base_specs() -> Vec<ToolSpec> {
        vec![web_search_spec(), asset_search_spec()]
    }

    pub async fn external_specs(&self) -> Vec<ToolSpec> {
        self.external_mcp.connected_specs().await
    }

    pub async fn execute(&self, call: ToolCall, context: ToolContext) -> ToolResult {
        if context.cancel.is_cancelled() {
            return ToolResult::error("tool call cancelled");
        }
        let guard = self
            .guard
            .check(&call.name, &call.arguments)
            .await;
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
        match crate::fofa::search_configured(
            &document, provider, query, size, page, fields, full,
        )
        .await
        {
            Ok(value) => json_result(value),
            Err(error) => ToolResult::error(error),
        }
    }
}

#[async_trait]
impl ToolExecutor for RuntimeToolset {
    async fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        Ok(RuntimeToolset::execute(self, call, context).await)
    }
}

fn json_result(value: Value) -> ToolResult {
    let mut result = ToolResult::ok(serde_json::to_string(&value).unwrap_or_else(|_| value.to_string()));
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
        description: "Query configured FOFA, ZoomEye, Quake or Shodan asset search providers.".into(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::ToolCall;
    use tokio_util::sync::CancellationToken;

    async fn toolset(root: &std::path::Path) -> RuntimeToolset {
        let database = Database::connect(root.join("tools.db"))
            .await
            .expect("database");
        let builtin = agent_builtin_tools::BuiltinToolset::new(
            root.join("workspace"),
            false,
            false,
        )
        .expect("builtin tools");
        RuntimeToolset::new(
            builtin.registry,
            ToolGuardState::new(crate::tool_guard::ToolGuardConfig::default_policy()),
            WebSearchState::new(crate::web_search::WebSearchConfig::default()),
            ExternalMcpManager::default(),
            Arc::new(RwLock::new(serde_yaml::Value::Null)),
            database,
        )
    }

    fn context() -> ToolContext {
        ToolContext {
            run_id: "run".into(),
            conversation_id: "conversation".into(),
            call_id: "call".into(),
            execution_id: "run:call".into(),
            cancel: CancellationToken::new(),
            session_entry_id: None,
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
    }
}
