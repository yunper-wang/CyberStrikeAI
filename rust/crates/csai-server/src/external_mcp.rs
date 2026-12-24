use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use agent_core::ToolResult;
use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

pub(crate) use crate::external_mcp_manager::{
    ExternalMcpManager, ExternalMcpResilienceConfig, RuntimeStatus, connected_tool_spec,
};

pub(crate) const DEFAULT_MCP_PROTOCOL: &str = "2025-11-25";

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
    /// Accepted alias on input (`enabled: false` means disabled); never
    /// persisted or echoed back — activation is normalized into
    /// `external_mcp_enable` / `disabled` on save.
    #[serde(rename = "enabled", default, skip_serializing)]
    pub enabled_alias: Option<bool>,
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
    pub(crate) fn transport(&self) -> &str {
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

    pub(crate) fn enabled(&self) -> bool {
        self.external_mcp_enable && !self.disabled && self.enabled_alias != Some(false)
    }

    fn validate(&self) -> Result<(), String> {
        match self.transport() {
            "stdio" if self.command.trim().is_empty() => Err("stdio mode requires command".into()),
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

    pub(crate) fn expand_environment(&mut self) {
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
    let combined_sha256 =
        sha256_hex(format!("{name}\0{description_sha256}\0{schema_sha256}").as_bytes());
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
        if added.is_empty()
            && removed.is_empty()
            && modified.is_empty()
            && approved_sha == current_sha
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

pub(crate) fn configured_servers_from_document(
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
    if !cfg.tool_enabled.get(&tool.name).copied().unwrap_or(true) {
        return Err(format!("external MCP tool is disabled: {server}::{}", tool.name));
    }
    let row =
        sqlx::query("SELECT tools_json FROM external_mcp_trust_snapshots WHERE server_name = ?")
            .bind(&server)
            .fetch_optional(db.pool())
            .await
            .map_err(|error| format!("failed to read MCP trust snapshot: {error}"))?
            .ok_or_else(|| format!("external MCP server has not been approved: {server}"))?;
    let snapshot_json: String = row.get("tools_json");
    let approved: Vec<ToolFingerprint> = serde_json::from_str(&snapshot_json).unwrap_or_default();
    let current = fingerprint_tool(&tool);
    if !approved.iter().any(|candidate| {
        candidate.name == current.name && candidate.combined_sha256 == current.combined_sha256
    }) {
        return Err(format!(
            "external MCP tool catalog changed after approval: {server}"
        ));
    }
    let result = manager
        .call_tool(&server, &tool.name, arguments)
        .await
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

fn persist_servers(
    state: &AppState,
    servers: &BTreeMap<String, ExternalMcpServerConfig>,
) -> Result<(), ApiError> {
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
    .map_err(|error| {
        ApiError::Internal(format!("failed to serialize external MCP config: {error}"))
    })?
    .get("servers")
    .cloned()
    .unwrap_or_else(|| serde_yaml::Value::Mapping(Default::default()));
    crate::server::config::persist_config_document(state, &document)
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

fn status_for(
    cfg: &ExternalMcpServerConfig,
    runtime: Option<&RuntimeStatus>,
) -> (String, String, usize) {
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

static MCP_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Editing metadata must not change activation unless the request says so:
/// omission of every activation field preserves the previous state (a
/// stopped server stays stopped) and a brand-new server defaults to
/// enabled.
///
/// `enabled` is accepted as an alias of `external_mcp_enable`, so
/// `enabled: false` disables just like `disabled: true`. When fields
/// conflict, an explicit request to stop always wins over a request to
/// start, in this order:
/// 1. `disabled: true` — highest priority, stops the server;
/// 2. `enabled: false` or `external_mcp_enable: false` — also stops it,
///    even if the other enable field (or `disabled: false`) says start;
/// 3. `enabled: true` or `external_mcp_enable: true` — starts it;
/// 4. `disabled: false` alone — starts it;
/// 5. no activation field — preserve the previous state (new: enabled).
fn mcp_activation(
    enabled_present: Option<bool>,
    enable_present: Option<bool>,
    disabled_present: Option<bool>,
    previous: Option<&ExternalMcpServerConfig>,
) -> bool {
    if disabled_present == Some(true)
        || enabled_present == Some(false)
        || enable_present == Some(false)
    {
        false
    } else if enabled_present == Some(true) || enable_present == Some(true) {
        true
    } else if let Some(disabled) = disabled_present {
        !disabled
    } else {
        previous.is_none_or(ExternalMcpServerConfig::enabled)
    }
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
    let _write_guard = MCP_WRITE_LOCK.lock().await;
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("name must not be empty".into()));
    }
    let raw_config = payload
        .get("config")
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("config is required".into()))?;
    let enabled_present = raw_config.get("enabled").and_then(Value::as_bool);
    let enable_present = raw_config
        .get("external_mcp_enable")
        .and_then(Value::as_bool);
    let disabled_present = raw_config.get("disabled").and_then(Value::as_bool);
    let mut cfg: ExternalMcpServerConfig = serde_json::from_value(raw_config)
        .map_err(|error| ApiError::BadRequest(format!("invalid external MCP config: {error}")))?;
    // BE-036: 落盘保留 ${VAR} 占位符，展开只用于校验与启动，避免密钥明文落盘
    let mut expanded = cfg.clone();
    expanded.expand_environment();
    expanded.validate().map_err(ApiError::BadRequest)?;
    let mut config = configured_servers(&state)?;
    let previous = config.servers.get(name);
    cfg.external_mcp_enable = mcp_activation(
        enabled_present,
        enable_present,
        disabled_present,
        previous,
    );
    cfg.disabled = !cfg.external_mcp_enable;
    // Normalized into the two fields above; do not carry the alias along.
    cfg.enabled_alias = None;
    let launch = cfg.clone();
    config.servers.insert(name.to_owned(), cfg);
    persist_servers(&state, &config.servers)?;
    state.external_mcp.remove(name).await;
    if launch.enabled() {
        state.external_mcp.start(name, launch).await;
    }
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
    let _write_guard = MCP_WRITE_LOCK.lock().await;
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
    let _write_guard = MCP_WRITE_LOCK.lock().await;
    let mut config = configured_servers(&state)?;
    let cfg = config
        .servers
        .get_mut(&name)
        .ok_or_else(|| ApiError::NotFound("external MCP config not found".into()))?;
    cfg.external_mcp_enable = true;
    cfg.disabled = false;
    let mut expanded = cfg.clone();
    expanded.expand_environment();
    expanded.validate().map_err(ApiError::BadRequest)?;
    let launch = cfg.clone();
    persist_servers(&state, &config.servers)?;
    state.external_mcp.start(&name, launch).await;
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
    let _write_guard = MCP_WRITE_LOCK.lock().await;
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

async fn live_tools(
    state: &AppState,
    name: &str,
) -> Result<(ExternalMcpServerConfig, Vec<McpTool>), ApiError> {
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
        if runtime.status == "error" && !runtime.error.is_empty() {
            return Err(ApiError::ServiceUnavailable(format!(
                "failed to list external MCP tools: {}",
                runtime.error
            )));
        }
    }
    if cfg.enabled() {
        state.external_mcp.start(name, cfg.clone()).await;
    }
    let timeout = Duration::from_secs(cfg.timeout.max(1).clamp(1, 300) as u64);
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(runtime) = state.external_mcp.get(name).await {
            if runtime.status == "connected" {
                return Ok((cfg, runtime.tools));
            }
            if runtime.status == "error" && !runtime.error.is_empty() {
                return Err(ApiError::ServiceUnavailable(format!(
                    "failed to list external MCP tools: {}",
                    runtime.error
                )));
            }
        }
        if !cfg.enabled() {
            return Err(ApiError::ServiceUnavailable(format!(
                "external MCP server is disabled: {name}"
            )));
        }
        if Instant::now() >= deadline {
            return Err(ApiError::ServiceUnavailable(
                "failed to list external MCP tools: request timed out".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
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

pub async fn trust_summary(state: &AppState) -> Value {
    let configured = configured_servers(state)
        .map(|config| config.servers)
        .unwrap_or_default();
    let mut trusted = 0_usize;
    let mut drifted = 0_usize;
    let mut unreviewed = 0_usize;
    let mut drifted_servers = Vec::new();
    for name in configured.keys() {
        let snapshot = load_snapshot(state, name).await.ok().flatten();
        let Some(status) = state.external_mcp.get(name).await else {
            if snapshot.is_some() {
                trusted += 1;
            } else {
                unreviewed += 1;
            }
            continue;
        };
        if status.status != "connected" || status.tools.is_empty() {
            if snapshot.is_some() {
                trusted += 1;
            } else {
                unreviewed += 1;
            }
            continue;
        }
        let diff = tool_diff(
            name,
            snapshot
                .as_ref()
                .map(|value| value.tools.as_slice())
                .unwrap_or_default(),
            &status.tools,
            snapshot.as_ref(),
        );
        match diff
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unreviewed")
        {
            "trusted" => trusted += 1,
            "drifted" => {
                drifted += 1;
                drifted_servers.push(name.clone());
            }
            _ => unreviewed += 1,
        }
    }
    drifted_servers.sort();
    json!({
        "configured": configured.len(),
        "trusted": trusted,
        "drifted": drifted,
        "unreviewed": unreviewed,
        "drifted_servers": drifted_servers,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn server(enabled: bool) -> ExternalMcpServerConfig {
        ExternalMcpServerConfig {
            external_mcp_enable: enabled,
            disabled: !enabled,
            ..Default::default()
        }
    }

    #[test]
    fn editing_stopped_external_mcp_does_not_restart_it() {
        // Shape emitted by the edit UI: enable fields omitted, metadata changed.
        assert!(!mcp_activation(None, None, None, Some(&server(false))));
        // Editing a running server likewise keeps it running.
        assert!(mcp_activation(None, None, None, Some(&server(true))));
        // Brand-new servers default to enabled.
        assert!(mcp_activation(None, None, None, None));
        // Explicit fields win over the previous state; disabled beats enable.
        assert!(mcp_activation(None, Some(true), None, Some(&server(false))));
        assert!(!mcp_activation(None, Some(false), None, Some(&server(true))));
        assert!(!mcp_activation(None, None, Some(true), Some(&server(true))));
        assert!(mcp_activation(None, None, Some(false), Some(&server(false))));
        assert!(!mcp_activation(
            None,
            Some(true),
            Some(true),
            Some(&server(true))
        ));
    }

    #[test]
    fn enabled_false_disables_external_mcp_like_disabled_true() {
        // Creating with `enabled: false` must not fall through to the
        // new-server default of enabled (and must not try to connect).
        assert!(!mcp_activation(Some(false), None, None, None));
        // `enabled: true` starts a stopped server / keeps a new one enabled.
        assert!(mcp_activation(Some(true), None, None, Some(&server(false))));
        assert!(mcp_activation(Some(true), None, None, None));
        // Stopping a running server via the alias.
        assert!(!mcp_activation(Some(false), None, None, Some(&server(true))));
    }

    #[test]
    fn conflicting_activation_fields_prefer_stopped() {
        // disabled: true is the highest priority.
        assert!(!mcp_activation(Some(true), Some(true), Some(true), None));
        // enabled: false beats external_mcp_enable: true and disabled: false.
        assert!(!mcp_activation(Some(false), Some(true), None, None));
        assert!(!mcp_activation(Some(false), None, Some(false), None));
        // external_mcp_enable: false beats enabled: true and disabled: false.
        assert!(!mcp_activation(Some(true), Some(false), None, None));
        assert!(!mcp_activation(None, Some(false), Some(false), None));
        // Agreeing start fields start the server.
        assert!(mcp_activation(Some(true), Some(true), Some(false), None));
        assert!(mcp_activation(
            Some(true),
            None,
            Some(false),
            Some(&server(false))
        ));
    }

    #[test]
    fn enabled_alias_in_stored_config_disables_without_being_persisted() {
        // Hand-written/imported config carrying only `enabled: false`
        // (plus a stale enable flag) must read as disabled, e.g. so the
        // background reconciler does not connect to it.
        let cfg: ExternalMcpServerConfig = serde_json::from_value(json!({
            "type": "http",
            "url": "http://127.0.0.1:9/mcp",
            "external_mcp_enable": true,
            "enabled": false
        }))
        .expect("parse config with enabled alias");
        assert!(!cfg.enabled());
        let stored = serde_json::to_value(&cfg).expect("serialize config");
        assert!(stored.get("enabled").is_none(), "{stored}");
    }
}
