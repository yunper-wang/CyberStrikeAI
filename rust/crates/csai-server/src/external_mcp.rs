use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use agent_core::{ToolResult, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::RwLock;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

const DEFAULT_MCP_PROTOCOL: &str = "2025-11-25";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalMcpConfig {
    pub servers: BTreeMap<String, ExternalMcpServerConfig>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalMcpServerConfig {
    pub r#type: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub disabled: bool,
    #[serde(rename = "autoApprove")]
    pub auto_approve: Vec<String>,
    pub max_retries: i64,
    pub terminate_duration: i64,
    pub keep_alive: i64,
    pub protocol: String,
    pub description: String,
    pub timeout: i64,
    pub external_mcp_enable: bool,
    pub tool_enabled: BTreeMap<String, bool>,
}

impl ExternalMcpServerConfig {
    fn transport(&self) -> &str {
        let explicit = self.r#type.trim();
        if !explicit.is_empty() {
            return explicit;
        }
        if !self.command.trim().is_empty() {
            "stdio"
        } else if !self.url.trim().is_empty() {
            "http"
        } else {
            ""
        }
    }

    fn enabled(&self) -> bool {
        self.external_mcp_enable && !self.disabled
    }

    fn validate(&self) -> Result<(), String> {
        match self.transport() {
            "stdio" if self.command.trim().is_empty() => {
                Err("stdio mode requires command".into())
            }
            "http" | "sse" if self.url.trim().is_empty() => {
                Err("http and sse modes require url".into())
            }
            "http" | "sse" => {
                let url = reqwest::Url::parse(self.url.trim())
                    .map_err(|error| format!("invalid external MCP url: {error}"))?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err("external MCP url must use http or https".into());
                }
                Ok(())
            }
            "stdio" => Ok(()),
            other => Err(format!(
                "unsupported external MCP transport {other:?}; expected http, sse or stdio"
            )),
        }
    }

    fn expand_environment(&mut self) {
        self.r#type = expand_env(&self.r#type);
        self.command = expand_env(&self.command);
        self.args = self.args.iter().map(|value| expand_env(value)).collect();
        self.env = self
            .env
            .iter()
            .map(|(key, value)| (key.clone(), expand_env(value)))
            .collect();
        self.url = expand_env(&self.url);
        self.headers = self
            .headers
            .iter()
            .map(|(key, value)| (key.clone(), expand_env(value)))
            .collect();
    }
}

fn expand_env(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let expression = &after[..end];
        let (name, fallback) = expression
            .split_once(":-")
            .map_or((expression, ""), |(name, fallback)| (name, fallback));
        output.push_str(
            &std::env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| fallback.to_owned()),
        );
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

#[derive(Debug, Clone)]
struct RuntimeStatus {
    status: String,
    error: String,
    tools: Vec<McpTool>,
}

impl Default for RuntimeStatus {
    fn default() -> Self {
        Self {
            status: "disconnected".into(),
            error: String::new(),
            tools: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExternalMcpManager {
    servers: Arc<RwLock<HashMap<String, RuntimeStatus>>>,
}

impl ExternalMcpManager {
    async fn get(&self, name: &str) -> Option<RuntimeStatus> {
        self.servers.read().await.get(name).cloned()
    }

    async fn put(&self, name: &str, status: RuntimeStatus) {
        self.servers.write().await.insert(name.to_owned(), status);
    }

    async fn remove(&self, name: &str) {
        self.servers.write().await.remove(name);
    }

    async fn connected_entries(&self) -> Vec<(String, McpTool)> {
        let servers = self.servers.read().await;
        let mut entries = Vec::new();
        for (server, status) in servers.iter() {
            if status.status != "connected" {
                continue;
            }
            for tool in &status.tools {
                entries.push((server.clone(), tool.clone()));
            }
        }
        entries.sort_by(|left, right| {
            exposed_tool_name(&left.0, &left.1.name)
                .cmp(&exposed_tool_name(&right.0, &right.1.name))
        });
        entries
    }

    pub async fn connected_specs(&self) -> Vec<ToolSpec> {
        self.connected_entries()
            .await
            .into_iter()
            .map(|(server, tool)| ToolSpec {
                name: exposed_tool_name(&server, &tool.name),
                description: tool.description,
                parameters: if tool.input_schema.is_object() {
                    tool.input_schema
                } else {
                    json!({ "type": "object", "properties": {} })
                },
                output_schema: None,
            })
            .collect()
    }

    async fn find_connected_tool(&self, exposed_name: &str) -> Option<(String, McpTool)> {
        self.connected_entries()
            .await
            .into_iter()
            .find(|(server, tool)| exposed_tool_name(server, &tool.name) == exposed_name)
    }
}

fn exposed_tool_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "inputSchema", default = "empty_object")]
    pub input_schema: Value,
}

fn empty_object() -> Value {
    json!({})
}

#[derive(Debug, Clone)]
struct TrustSnapshot {
    catalog_sha256: String,
    tools: Vec<ToolFingerprint>,
    approved_by: String,
    approved_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolFingerprint {
    name: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    description: String,
    description_sha256: String,
    schema_sha256: String,
    combined_sha256: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn fingerprint_tool(tool: &McpTool) -> ToolFingerprint {
    let name = tool.name.trim().to_owned();
    let description = tool.description.trim().to_owned();
    let description_sha256 = sha256_hex(description.as_bytes());
    let schema_bytes = serde_json::to_vec(&tool.input_schema).unwrap_or_else(|_| b"{}".to_vec());
    let schema_sha256 = sha256_hex(&schema_bytes);
    let combined_sha256 = sha256_hex(
        format!("{name}\0{description_sha256}\0{schema_sha256}").as_bytes(),
    );
    ToolFingerprint {
        name,
        description,
        description_sha256,
        schema_sha256,
        combined_sha256,
    }
}

fn catalog_fingerprint(tools: &[McpTool]) -> (String, Vec<ToolFingerprint>) {
    let mut items = tools.iter().map(fingerprint_tool).collect::<Vec<_>>();
    items.sort_by(|left, right| left.name.cmp(&right.name));
    let canonical = items
        .iter()
        .map(|item| format!("{}={}\n", item.name, item.combined_sha256))
        .collect::<String>();
    (sha256_hex(canonical.as_bytes()), items)
}

fn tool_diff(
    server_name: &str,
    approved: &[ToolFingerprint],
    current_tools: &[McpTool],
    snapshot: Option<&TrustSnapshot>,
) -> Value {
    let (current_sha, current) = catalog_fingerprint(current_tools);
    let approved_sha = snapshot
        .map(|value| value.catalog_sha256.clone())
        .unwrap_or_default();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let status = if approved_sha.is_empty() {
        added = current.clone();
        "unreviewed"
    } else {
        let approved_map = approved
            .iter()
            .map(|item| (item.name.clone(), item.clone()))
            .collect::<BTreeMap<_, _>>();
        let current_map = current
            .iter()
            .map(|item| (item.name.clone(), item.clone()))
            .collect::<BTreeMap<_, _>>();
        for item in &current {
            let Some(old) = approved_map.get(&item.name) else {
                added.push(item.clone());
                continue;
            };
            if old.combined_sha256 != item.combined_sha256 {
                modified.push(json!({
                    "name": item.name,
                    "description_changed": old.description_sha256 != item.description_sha256,
                    "schema_changed": old.schema_sha256 != item.schema_sha256,
                    "old_sha256": old.combined_sha256,
                    "new_sha256": item.combined_sha256,
                    "old_description": old.description,
                    "new_description": item.description,
                }));
            }
        }
        for old in approved {
            if !current_map.contains_key(&old.name) {
                removed.push(old.clone());
            }
        }
        if added.is_empty() && removed.is_empty() && modified.is_empty() && approved_sha == current_sha
        {
            "trusted"
        } else {
            "drifted"
        }
    };
    let mut value = json!({
        "server_name": server_name,
        "status": status,
        "current_catalog_sha256": current_sha,
        "tool_count": current.len(),
        "tools": current,
    });
    if !approved_sha.is_empty() {
        value["approved_catalog_sha256"] = json!(approved_sha);
    }
    if !added.is_empty() {
        value["added"] = json!(added);
    }
    if !removed.is_empty() {
        value["removed"] = json!(removed);
    }
    if !modified.is_empty() {
        value["modified"] = json!(modified);
    }
    if let Some(snapshot) = snapshot {
        value["approved_by"] = json!(snapshot.approved_by);
        value["approved_at"] = json!(snapshot.approved_at);
    }
    value
}

fn configured_servers(state: &AppState) -> Result<ExternalMcpConfig, ApiError> {
    configured_servers_from_document(&state.config_document)
}

fn configured_servers_from_document(
    document: &std::sync::RwLock<serde_yaml::Value>,
) -> Result<ExternalMcpConfig, ApiError> {
    let document = document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let Some(value) = document.get("external_mcp") else {
        return Ok(ExternalMcpConfig::default());
    };
    serde_yaml::from_value(value.clone())
        .map_err(|error| ApiError::Internal(format!("invalid external_mcp config: {error}")))
}

pub async fn call_connected_tool(
    manager: &ExternalMcpManager,
    document: &std::sync::RwLock<serde_yaml::Value>,
    db: &crate::db::Database,
    exposed_name: &str,
    arguments: Value,
) -> Result<ToolResult, String> {
    let (server, tool) = manager
        .find_connected_tool(exposed_name)
        .await
        .ok_or_else(|| format!("external MCP tool is not connected: {exposed_name}"))?;
    let config = configured_servers_from_document(document).map_err(|error| error.to_string())?;
    let cfg = config
        .servers
        .get(&server)
        .ok_or_else(|| format!("external MCP server is not configured: {server}"))?;
    if !cfg.enabled() {
        return Err(format!("external MCP server is disabled: {server}"));
    }
    let row = sqlx::query(
        "SELECT tools_json FROM external_mcp_trust_snapshots WHERE server_name = ?",
    )
    .bind(&server)
    .fetch_optional(db.pool())
    .await
    .map_err(|error| format!("failed to read MCP trust snapshot: {error}"))?
    .ok_or_else(|| format!("external MCP server has not been approved: {server}"))?;
    let snapshot_json: String = row.get("tools_json");
    let approved: Vec<ToolFingerprint> =
        serde_json::from_str(&snapshot_json).unwrap_or_default();
    let current = fingerprint_tool(&tool);
    if !approved
        .iter()
        .any(|candidate| candidate.name == current.name && candidate.combined_sha256 == current.combined_sha256)
    {
        return Err(format!(
            "external MCP tool catalog changed after approval: {server}"
        ));
    }
    let timeout = Duration::from_secs(cfg.timeout.max(1).clamp(1, 300) as u64);
    let result = tokio::time::timeout(timeout, call_tool(cfg, &tool.name, arguments))
        .await
        .map_err(|_| "external MCP tool call timed out".to_owned())?
        .map_err(|error| format!("external MCP tool call failed: {error}"))?;
    if result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(ToolResult::error(mcp_text_content(&result)));
    }
    let content = mcp_text_content(&result);
    let structured = result.get("structuredContent").cloned();
    let mut tool_result = ToolResult::ok(content);
    tool_result.structured = structured;
    Ok(tool_result)
}

fn mcp_text_content(result: &Value) -> String {
    let parts = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            item.get("type")
                                .and_then(Value::as_str)
                                .map(|kind| format!("[{kind} content]"))
                        })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if parts.is_empty() {
        serde_json::to_string(result).unwrap_or_default()
    } else {
        parts.join("\n")
    }
}

async fn call_tool(
    cfg: &ExternalMcpServerConfig,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, String> {
    match cfg.transport() {
        "stdio" => call_stdio_tool(cfg, tool_name, arguments).await,
        "http" | "sse" => call_http_tool(cfg, tool_name, arguments).await,
        other => Err(format!("unsupported external MCP transport: {other}")),
    }
}

fn persist_servers(state: &AppState, servers: &BTreeMap<String, ExternalMcpServerConfig>) -> Result<(), ApiError> {
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    if !document.is_mapping() {
        *document = serde_yaml::Value::Mapping(Default::default());
    }
    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration root is not a mapping".into()))?;
    let external_key = serde_yaml::Value::String("external_mcp".into());
    let external = root
        .entry(external_key)
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    if !external.is_mapping() {
        *external = serde_yaml::Value::Mapping(Default::default());
    }
    let servers_key = serde_yaml::Value::String("servers".into());
    let server_map = external
        .as_mapping_mut()
        .expect("external MCP value was normalized to mapping")
        .entry(servers_key)
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    *server_map = serde_yaml::to_value(ExternalMcpConfig {
        servers: servers.clone(),
    })
    .map_err(|error| ApiError::Internal(format!("failed to serialize external MCP config: {error}")))?
    .get("servers")
    .cloned()
    .unwrap_or_else(|| serde_yaml::Value::Mapping(Default::default()));
    crate::server::persist_config_document(state, &document)
}

fn response_config(cfg: &ExternalMcpServerConfig, writable: bool) -> Value {
    let mut value = serde_json::to_value(cfg).unwrap_or_else(|_| json!({}));
    if !writable {
        if let Some(headers) = value.get_mut("headers").and_then(Value::as_object_mut) {
            for value in headers.values_mut() {
                *value = json!("***");
            }
        }
        if let Some(environment) = value.get_mut("env").and_then(Value::as_object_mut) {
            for value in environment.values_mut() {
                *value = json!("***");
            }
        }
    }
    value
}

fn status_for(cfg: &ExternalMcpServerConfig, runtime: Option<&RuntimeStatus>) -> (String, String, usize) {
    if !cfg.enabled() {
        return ("disabled".into(), String::new(), 0);
    }
    if let Some(runtime) = runtime {
        return (
            runtime.status.clone(),
            runtime.error.clone(),
            runtime.tools.len(),
        );
    }
    ("disconnected".into(), String::new(), 0)
}

pub async fn list_external_mcps(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let config = configured_servers(&state)?;
    let writable = authenticated.0.has_permission("mcp:write");
    let mut servers = serde_json::Map::new();
    let (mut enabled, mut disabled, mut connected) = (0_usize, 0_usize, 0_usize);
    for (name, cfg) in &config.servers {
        if cfg.enabled() {
            enabled += 1;
        } else {
            disabled += 1;
        }
        let runtime = state.external_mcp.get(name).await;
        let (status, error, tool_count) = status_for(cfg, runtime.as_ref());
        if status == "connected" {
            connected += 1;
        }
        let mut item = json!({
            "config": response_config(cfg, writable),
            "status": status,
            "tool_count": tool_count,
        });
        if !error.is_empty() {
            item["error"] = json!(error);
        }
        servers.insert(name.clone(), item);
    }
    Ok(Json(json!({
        "servers": servers,
        "stats": {
            "total": config.servers.len(),
            "enabled": enabled,
            "disabled": disabled,
            "connected": connected,
        }
    })))
}

pub async fn get_external_mcp(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let config = configured_servers(&state)?;
    let cfg = config
        .servers
        .get(&name)
        .ok_or_else(|| ApiError::NotFound("external MCP config not found".into()))?;
    let runtime = state.external_mcp.get(&name).await;
    let (status, error, tool_count) = status_for(cfg, runtime.as_ref());
    let mut response = json!({
        "config": response_config(cfg, authenticated.0.has_permission("mcp:write")),
        "status": status,
        "tool_count": tool_count,
    });
    if !error.is_empty() {
        response["error"] = json!(error);
    }
    Ok(Json(response))
}

pub async fn upsert_external_mcp(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("name must not be empty".into()));
    }
    let raw_config = payload
        .get("config")
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("config is required".into()))?;
    let enable_present = raw_config.get("external_mcp_enable").and_then(Value::as_bool);
    let disabled_present = raw_config.get("disabled").and_then(Value::as_bool);
    let mut cfg: ExternalMcpServerConfig = serde_json::from_value(raw_config)
        .map_err(|error| ApiError::BadRequest(format!("invalid external MCP config: {error}")))?;
    cfg.expand_environment();
    cfg.validate().map_err(ApiError::BadRequest)?;
    let mut config = configured_servers(&state)?;
    let previous = config.servers.get(name);
    cfg.external_mcp_enable = if disabled_present == Some(true) {
        false
    } else if let Some(enabled) = enable_present {
        enabled
    } else if let Some(disabled) = disabled_present {
        !disabled
    } else {
        previous.is_none_or(ExternalMcpServerConfig::enabled)
    };
    cfg.disabled = !cfg.external_mcp_enable;
    config.servers.insert(name.to_owned(), cfg);
    persist_servers(&state, &config.servers)?;
    state.external_mcp.remove(name).await;
    Ok(Json(json!({ "message": "配置已更新" })))
}

pub async fn delete_external_mcp(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let mut config = configured_servers(&state)?;
    if config.servers.remove(&name).is_none() {
        return Err(ApiError::NotFound("external MCP config not found".into()));
    }
    persist_servers(&state, &config.servers)?;
    state.external_mcp.remove(&name).await;
    Ok(Json(json!({ "message": "配置已删除" })))
}

pub async fn start_external_mcp(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let mut config = configured_servers(&state)?;
    let cfg = config
        .servers
        .get_mut(&name)
        .ok_or_else(|| ApiError::NotFound("external MCP config not found".into()))?;
    cfg.external_mcp_enable = true;
    cfg.disabled = false;
    cfg.validate().map_err(ApiError::BadRequest)?;
    let launch = cfg.clone();
    persist_servers(&state, &config.servers)?;
    state
        .external_mcp
        .put(
            &name,
            RuntimeStatus {
                status: "connecting".into(),
                ..RuntimeStatus::default()
            },
        )
        .await;
    let manager = state.external_mcp.clone();
    tokio::spawn(async move {
        let timeout = Duration::from_secs(launch.timeout.max(1).clamp(1, 300) as u64);
        let result = tokio::time::timeout(timeout, discover_tools(&launch)).await;
        let runtime = match result {
            Ok(Ok(tools)) => RuntimeStatus {
                status: "connected".into(),
                error: String::new(),
                tools,
            },
            Ok(Err(error)) => RuntimeStatus {
                status: "error".into(),
                error,
                tools: Vec::new(),
            },
            Err(_) => RuntimeStatus {
                status: "error".into(),
                error: format!("external MCP discovery timed out after {} seconds", timeout.as_secs()),
                tools: Vec::new(),
            },
        };
        manager.put(&name, runtime).await;
    });
    Ok(Json(json!({
        "message": "外部MCP启动请求已提交，正在后台连接中",
        "status": "connecting"
    })))
}

pub async fn stop_external_mcp(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let mut config = configured_servers(&state)?;
    let cfg = config
        .servers
        .get_mut(&name)
        .ok_or_else(|| ApiError::NotFound("external MCP config not found".into()))?;
    cfg.external_mcp_enable = false;
    cfg.disabled = true;
    persist_servers(&state, &config.servers)?;
    state.external_mcp.remove(&name).await;
    Ok(Json(json!({ "message": "外部MCP已停止" })))
}

pub async fn external_mcp_stats(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let config = configured_servers(&state)?;
    let (mut enabled, mut disabled, mut connected) = (0_usize, 0_usize, 0_usize);
    for (name, cfg) in &config.servers {
        if cfg.enabled() {
            enabled += 1;
            if state
                .external_mcp
                .get(name)
                .await
                .is_some_and(|runtime| runtime.status == "connected")
            {
                connected += 1;
            }
        } else {
            disabled += 1;
        }
    }
    Ok(Json(json!({
        "total": config.servers.len(),
        "enabled": enabled,
        "disabled": disabled,
        "connected": connected,
    })))
}

async fn load_snapshot(state: &AppState, name: &str) -> Result<Option<TrustSnapshot>, ApiError> {
    let row = sqlx::query(
        "SELECT catalog_sha256, tools_json, approved_by, approved_at \
         FROM external_mcp_trust_snapshots WHERE server_name = ?",
    )
    .bind(name)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let tools_json: String = row.get("tools_json");
    let tools = serde_json::from_str(&tools_json).unwrap_or_default();
    Ok(Some(TrustSnapshot {
        catalog_sha256: row.get("catalog_sha256"),
        tools,
        approved_by: row.get("approved_by"),
        approved_at: row.get("approved_at"),
    }))
}

async fn live_tools(state: &AppState, name: &str) -> Result<(ExternalMcpServerConfig, Vec<McpTool>), ApiError> {
    let config = configured_servers(state)?;
    let cfg = config
        .servers
        .get(name)
        .cloned()
        .ok_or_else(|| ApiError::NotFound("external MCP config not found".into()))?;
    if let Some(runtime) = state.external_mcp.get(name).await {
        if runtime.status == "connected" {
            return Ok((cfg, runtime.tools));
        }
        if !runtime.error.is_empty() {
            return Err(ApiError::ServiceUnavailable(format!(
                "failed to list external MCP tools: {}",
                runtime.error
            )));
        }
    }
    let timeout = Duration::from_secs(cfg.timeout.max(1).clamp(1, 300) as u64);
    match tokio::time::timeout(timeout, discover_tools(&cfg)).await {
        Ok(Ok(tools)) => Ok((cfg, tools)),
        Ok(Err(error)) => Err(ApiError::ServiceUnavailable(format!(
            "failed to list external MCP tools: {error}"
        ))),
        Err(_) => Err(ApiError::ServiceUnavailable(
            "failed to list external MCP tools: request timed out".into(),
        )),
    }
}

pub async fn get_external_mcp_trust(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (_, tools) = live_tools(&state, &name).await?;
    let snapshot = load_snapshot(&state, &name).await?;
    Ok(Json(tool_diff(
        &name,
        snapshot
            .as_ref()
            .map(|value| value.tools.as_slice())
            .unwrap_or_default(),
        &tools,
        snapshot.as_ref(),
    )))
}

pub async fn approve_external_mcp_trust(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let (_, tools) = live_tools(&state, &name).await?;
    let (catalog_sha256, fingerprints) = catalog_fingerprint(&tools);
    let approved_at = chrono::Utc::now().to_rfc3339();
    let note = payload
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    sqlx::query(
        r#"
        INSERT INTO external_mcp_trust_snapshots
            (server_name, catalog_sha256, tools_json, approved_by, approved_at, note)
        VALUES (?, ?, ?, ?, ?, ?)
        ON CONFLICT(server_name) DO UPDATE SET
            catalog_sha256 = excluded.catalog_sha256,
            tools_json = excluded.tools_json,
            approved_by = excluded.approved_by,
            approved_at = excluded.approved_at,
            note = excluded.note
        "#,
    )
    .bind(&name)
    .bind(&catalog_sha256)
    .bind(serde_json::to_string(&fingerprints).unwrap_or_else(|_| "[]".into()))
    .bind(&authenticated.0.user.username)
    .bind(&approved_at)
    .bind(note)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let snapshot = TrustSnapshot {
        catalog_sha256: catalog_sha256.clone(),
        tools: fingerprints,
        approved_by: authenticated.0.user.username.clone(),
        approved_at,
    };
    Ok(Json(tool_diff(
        &name,
        &snapshot.tools,
        &tools,
        Some(&snapshot),
    )))
}

async fn discover_tools(cfg: &ExternalMcpServerConfig) -> Result<Vec<McpTool>, String> {
    match cfg.transport() {
        "stdio" => discover_stdio_tools(cfg).await,
        "http" | "sse" => discover_http_tools(cfg).await,
        other => Err(format!("unsupported external MCP transport: {other}")),
    }
}

async fn call_stdio_tool(
    cfg: &ExternalMcpServerConfig,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let mut command = Command::new(cfg.command.trim());
    command
        .args(&cfg.args)
        .envs(&cfg.env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start stdio MCP server: {error}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "stdio MCP server stdin is unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "stdio MCP server stdout is unavailable".to_owned())?;
    let mut lines = BufReader::new(stdout).lines();
    write_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": DEFAULT_MCP_PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
    )
    .await?;
    read_rpc_result(&mut lines, 1).await?;
    write_json_line(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await?;
    write_json_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": arguments }
        }),
    )
    .await?;
    let result = read_rpc_result(&mut lines, 2).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}

async fn call_http_tool(
    cfg: &ExternalMcpServerConfig,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(cfg.timeout.max(1).clamp(1, 300) as u64))
        .build()
        .map_err(|error| format!("failed to create MCP HTTP client: {error}"))?;
    let mut session_id = None;
    http_rpc(
        &client,
        cfg,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": DEFAULT_MCP_PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        &mut session_id,
    )
    .await?;
    http_rpc(
        &client,
        cfg,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        &mut session_id,
    )
    .await?;
    http_rpc(
        &client,
        cfg,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": arguments }
        }),
        &mut session_id,
    )
    .await?
    .ok_or_else(|| "MCP tools/call returned no JSON-RPC response".to_owned())
}

async fn discover_stdio_tools(cfg: &ExternalMcpServerConfig) -> Result<Vec<McpTool>, String> {
    let mut command = Command::new(cfg.command.trim());
    command
        .args(&cfg.args)
        .envs(&cfg.env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start stdio MCP server: {error}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "stdio MCP server stdin is unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "stdio MCP server stdout is unavailable".to_owned())?;
    let mut lines = BufReader::new(stdout).lines();

    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": DEFAULT_MCP_PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    write_json_line(&mut stdin, &initialize).await?;
    read_rpc_result(&mut lines, 1).await?;
    write_json_line(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await?;
    let tools = list_stdio_tools(&mut stdin, &mut lines).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    tools
}

async fn write_json_line(
    stdin: &mut tokio::process::ChildStdin,
    message: &Value,
) -> Result<(), String> {
    let mut encoded =
        serde_json::to_vec(message).map_err(|error| format!("failed to encode MCP request: {error}"))?;
    encoded.push(b'\n');
    stdin
        .write_all(&encoded)
        .await
        .map_err(|error| format!("failed to write MCP request: {error}"))?;
    stdin
        .flush()
        .await
        .map_err(|error| format!("failed to flush MCP request: {error}"))
}

async fn read_rpc_result(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: u64,
) -> Result<Value, String> {
    loop {
        let Some(line) = lines
            .next_line()
            .await
            .map_err(|error| format!("failed to read MCP response: {error}"))?
        else {
            return Err("MCP server closed stdout before responding".into());
        };
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) != Some(expected_id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            return Err(format!("MCP JSON-RPC error: {error}"));
        }
        return message
            .get("result")
            .cloned()
            .ok_or_else(|| "MCP response did not include result".into());
    }
}

async fn list_stdio_tools(
    stdin: &mut tokio::process::ChildStdin,
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
) -> Result<Vec<McpTool>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for request_id in 2..22_u64 {
        let params = cursor
            .as_ref()
            .map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
        write_json_line(
            stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "tools/list",
                "params": params
            }),
        )
        .await?;
        let result = read_rpc_result(lines, request_id).await?;
        tools.extend(parse_tools_result(&result)?);
        cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            return Ok(tools);
        }
    }
    Err("external MCP tools/list exceeded 20 pages".into())
}

fn parse_tools_result(result: &Value) -> Result<Vec<McpTool>, String> {
    let entries = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| "MCP tools/list result did not include tools".to_owned())?;
    entries
        .iter()
        .map(|entry| {
            serde_json::from_value(entry.clone())
                .map_err(|error| format!("invalid MCP tool descriptor: {error}"))
        })
        .collect()
}

async fn discover_http_tools(cfg: &ExternalMcpServerConfig) -> Result<Vec<McpTool>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(cfg.timeout.max(1).clamp(1, 300) as u64))
        .build()
        .map_err(|error| format!("failed to create MCP HTTP client: {error}"))?;
    let mut session_id = None;
    http_rpc(
        &client,
        cfg,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": DEFAULT_MCP_PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "CyberStrikeAI", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        &mut session_id,
    )
    .await?;
    http_rpc(
        &client,
        cfg,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        &mut session_id,
    )
    .await?;
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for request_id in 2..22_u64 {
        let params = cursor
            .as_ref()
            .map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
        let result = http_rpc(
            &client,
            cfg,
            &json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "tools/list",
                "params": params
            }),
            &mut session_id,
        )
        .await?;
        if let Some(result) = result {
            tools.extend(parse_tools_result(&result)?);
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if cursor.is_none() {
                return Ok(tools);
            }
        } else {
            return Err("MCP tools/list returned no JSON-RPC response".into());
        }
    }
    Err("external MCP tools/list exceeded 20 pages".into())
}

async fn http_rpc(
    client: &reqwest::Client,
    cfg: &ExternalMcpServerConfig,
    body: &Value,
    session_id: &mut Option<String>,
) -> Result<Option<Value>, String> {
    let mut request = client
        .post(cfg.url.trim())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .json(body);
    for (name, value) in &cfg.headers {
        request = request.header(name, value);
    }
    if let Some(session_id) = session_id.as_deref() {
        request = request.header("Mcp-Session-Id", session_id);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("external MCP request failed: {error}"))?;
    if let Some(value) = response.headers().get("mcp-session-id") {
        *session_id = value.to_str().ok().map(str::to_owned);
    }
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let text = response
        .text()
        .await
        .map_err(|error| format!("failed to read external MCP response: {error}"))?;
    if !status.is_success() {
        return Err(format!(
            "external MCP HTTP error {status}: {}",
            text.chars().take(500).collect::<String>()
        ));
    }
    if body.get("id").is_none() || text.trim().is_empty() {
        return Ok(None);
    }
    let expected_id = body.get("id").and_then(Value::as_u64).unwrap_or_default();
    let message = if content_type.contains("text/event-stream") {
        parse_sse_rpc(&text, expected_id)?
    } else {
        serde_json::from_str::<Value>(&text)
            .map_err(|error| format!("invalid external MCP JSON response: {error}"))?
    };
    if let Some(error) = message.get("error") {
        return Err(format!("MCP JSON-RPC error: {error}"));
    }
    Ok(message.get("result").cloned())
}

fn parse_sse_rpc(body: &str, expected_id: u64) -> Result<Value, String> {
    for data in body.lines().filter_map(|line| line.strip_prefix("data:")) {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(message);
        }
    }
    Err("external MCP SSE stream did not contain the expected response".into())
}
