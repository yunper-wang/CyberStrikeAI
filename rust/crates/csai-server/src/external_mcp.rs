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

/// 掩码占位符：列表/详情/配置视图统一用 `***` 代替凭据值（与渠道
/// headers 同级策略），保存时回填已存值，绝不把 `***` 落盘。
pub(crate) const MASKED_SECRET: &str = "***";

pub(crate) fn is_masked_secret(value: &str) -> bool {
    matches!(value.trim(), "***" | "********" | "[REDACTED]")
        || value.trim().starts_with("••••")
}

/// 参数名/查询键是否疑似凭据。按词段匹配避免 `author`、`monkey`
/// 这类包含子串的误报，同时覆盖 api-key / access_token / X-Api-Key。
pub(crate) fn is_sensitive_name(name: &str) -> bool {
    let normalized = name.trim().trim_start_matches('-').to_ascii_lowercase();
    let compact: String = normalized
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    if [
        "apikey",
        "accesskey",
        "secretkey",
        "privatekey",
        "sessionkey",
        "authkey",
        "accesstoken",
        "refreshtoken",
        "clientsecret",
        "password",
        "passwd",
        "credential",
        "credentials",
        "authorization",
        "cookie",
        "secret",
        "token",
    ]
    .iter()
    .any(|needle| compact.contains(needle))
    {
        return true;
    }
    normalized
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|part| {
            matches!(
                part,
                "key" | "auth" | "pwd" | "pass" | "sig" | "signature" | "session" | "bearer"
            )
        })
}

/// 裸参数值本身是否疑似密钥（已知前缀，或长随机串）。
/// 路径（含 `/`、`.`）与普通标识符不误伤。
fn looks_like_secret_value(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || is_masked_secret(value) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("bearer ")
        || [
            "sk-",
            "sk_live_",
            "sk_test_",
            "ghp_",
            "gho_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "xoxa-",
            "xoxr-",
            "xoxs-",
            "akia",
            "AIza",
            "glpat-",
        ]
        .iter()
        .any(|prefix| value.starts_with(prefix) || lower.starts_with(prefix))
    {
        return true;
    }
    // 长随机串：>=32 字符、仅 [A-Za-z0-9+_=-]、字母数字混合。
    value.len() >= 32
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '+' | '_' | '=' | '-'))
        && value.chars().any(|character| character.is_ascii_digit())
        && value.chars().any(|character| character.is_ascii_alphabetic())
        && value.chars().filter(|character| character.is_ascii_digit()).count() >= 4
}

/// 掩码 URL 中的 userinfo 密码与敏感查询参数值，其余原样保留
/// （手工拼接，避免 URL 规范化改写用户配置）。
pub(crate) fn mask_url_secrets(url: &str) -> String {
    let (before_fragment, fragment) = match url.split_once('#') {
        Some((head, tail)) => (head, Some(tail)),
        None => (url, None),
    };
    let (head, query) = match before_fragment.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (before_fragment, None),
    };
    let mut masked_head = head.to_owned();
    if let Some(scheme_end) = head.find("://") {
        let authority_start = scheme_end + 3;
        let authority_end = head[authority_start..]
            .find('/')
            .map(|offset| authority_start + offset)
            .unwrap_or(head.len());
        let authority = &head[authority_start..authority_end];
        if let Some(at) = authority.rfind('@')
            && let Some(colon) = authority[..at].find(':')
        {
            masked_head = format!(
                "{}{}:{}@{}",
                &head[..authority_start],
                &authority[..colon],
                MASKED_SECRET,
                &head[authority_start + at + 1..]
            );
        }
    }
    let mut output = masked_head;
    if let Some(query) = query {
        output.push('?');
        let pairs = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((name, _)) if is_sensitive_name(name) => {
                    format!("{name}={MASKED_SECRET}")
                }
                _ => pair.to_owned(),
            })
            .collect::<Vec<_>>();
        output.push_str(&pairs.join("&"));
    }
    if let Some(fragment) = fragment {
        output.push('#');
        output.push_str(fragment);
    }
    output
}

/// 保存时把 URL 里敏感参数的 `***` 回填为已存值（同名参数/userinfo
/// 密码）；无已存值可回填时报错，绝不把 `***` 落盘。主机等其余部分
/// 以提交值为准，改主机不被旧 URL 覆盖。
pub(crate) fn refill_url_secrets(submitted: &str, previous: Option<&str>) -> Result<String, String> {
    if !submitted.contains(MASKED_SECRET) {
        return Ok(submitted.to_owned());
    }
    let previous = previous.unwrap_or_default();
    let previous_query = previous
        .split_once('?')
        .map(|(_, query)| query.split('#').next().unwrap_or_default())
        .unwrap_or_default();
    let previous_param = |name: &str| {
        previous_query.split('&').find_map(|pair| {
            pair.split_once('=')
                .filter(|(key, _)| *key == name)
                .map(|(_, value)| value.to_owned())
        })
    };
    let previous_password = previous
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next())
        .and_then(|authority| authority.rsplit_once('@').map(|(userinfo, _)| userinfo))
        .and_then(|userinfo| userinfo.split_once(':').map(|(_, password)| password.to_owned()));

    let (before_fragment, fragment) = match submitted.split_once('#') {
        Some((head, tail)) => (head.to_owned(), Some(tail.to_owned())),
        None => (submitted.to_owned(), None),
    };
    let (head, query) = match before_fragment.split_once('?') {
        Some((head, query)) => (head.to_owned(), Some(query.to_owned())),
        None => (before_fragment, None),
    };
    let mut head = head;
    if let Some(scheme_end) = head.find("://") {
        let authority_start = scheme_end + 3;
        let authority_end = head[authority_start..]
            .find('/')
            .map(|offset| authority_start + offset)
            .unwrap_or(head.len());
        let authority = head[authority_start..authority_end].to_owned();
        if let Some(at) = authority.rfind('@')
            && authority[..at].ends_with(&format!(":{MASKED_SECRET}"))
        {
            let password = previous_password.ok_or_else(|| {
                "url 中的密码是掩码占位符，但没有已保存的值可沿用，请填写真实值".to_owned()
            })?;
            head = format!(
                "{}{}:{}@{}",
                &head[..authority_start],
                &authority[..authority[..at].len() - MASKED_SECRET.len() - 1],
                password,
                &head[authority_start + at + 1..]
            );
        }
    }
    let mut output = head;
    if let Some(query) = query {
        output.push('?');
        let mut pairs = Vec::new();
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some((name, value)) if is_sensitive_name(name) && is_masked_secret(value) => {
                    let stored = previous_param(name).ok_or_else(|| {
                        format!(
                            "url 查询参数 {name} 是掩码占位符，但没有已保存的值可沿用，请填写真实值"
                        )
                    })?;
                    pairs.push(format!("{name}={stored}"));
                }
                _ => pairs.push(pair.to_owned()),
            }
        }
        output.push_str(&pairs.join("&"));
    }
    if let Some(fragment) = fragment {
        output.push('#');
        output.push_str(&fragment);
    }
    Ok(output)
}

/// 掩码 args 中的疑似凭据：
/// - `--api-key=VALUE` / `TOKEN=VALUE`（键名敏感）→ 值换 `***`
/// - `--api-key VALUE`（敏感 flag 的下一个参数）→ `***`
/// - URL 型参数 → 查询参数脱敏
/// - 裸疑似密钥值 → `***`
pub(crate) fn mask_args(args: &[String]) -> Vec<String> {
    let mut masked = Vec::with_capacity(args.len());
    let mut mask_next = false;
    for arg in args {
        if mask_next {
            masked.push(MASKED_SECRET.to_owned());
            mask_next = false;
            continue;
        }
        if let Some((name, _)) = arg.split_once('=')
            && !name.contains("://")
            && is_sensitive_name(name)
        {
            masked.push(format!("{name}={MASKED_SECRET}"));
            continue;
        }
        if arg.starts_with('-') && is_sensitive_name(arg) && !arg.contains('=') {
            masked.push(arg.clone());
            mask_next = true;
            continue;
        }
        if arg.contains("://") {
            masked.push(mask_url_secrets(arg));
            continue;
        }
        if looks_like_secret_value(arg) {
            masked.push(MASKED_SECRET.to_owned());
            continue;
        }
        masked.push(arg.clone());
    }
    masked
}

/// 保存时回填 args 掩码：提交值与已存值的掩码形态逐项相同（或裸
/// `***` 位于已存参数位置）时恢复已存值；敏感键的 `=***` 无已存
/// 对应项时报错，不落盘占位符。
pub(crate) fn refill_args(
    submitted: &[String],
    previous: Option<&[String]>,
) -> Result<Vec<String>, String> {
    let previous = previous.unwrap_or_default();
    let masked_previous = mask_args(previous);
    let mut output = Vec::with_capacity(submitted.len());
    for (index, arg) in submitted.iter().enumerate() {
        if let Some(stored) = previous.get(index)
            && (masked_previous.get(index) == Some(arg) && arg != stored
                || (is_masked_secret(arg) && !is_masked_secret(stored)))
        {
            output.push(stored.clone());
            continue;
        }
        if let Some((name, value)) = arg.split_once('=')
            && !name.contains("://")
            && is_sensitive_name(name)
            && is_masked_secret(value)
        {
            // 同名已存参数（位置变了也能回填）
            if let Some(stored) = previous.iter().find(|candidate| {
                candidate
                    .split_once('=')
                    .is_some_and(|(stored_name, _)| stored_name == name)
            }) {
                output.push(stored.clone());
                continue;
            }
            return Err(format!(
                "args 中的 {name} 是掩码占位符，但没有已保存的值可沿用，请填写真实值"
            ));
        }
        if arg.contains("://") && arg.contains(MASKED_SECRET) {
            let stored_url = previous
                .get(index)
                .filter(|candidate| candidate.contains("://"))
                .map(String::as_str);
            output.push(refill_url_secrets(arg, stored_url)?);
            continue;
        }
        output.push(arg.clone());
    }
    Ok(output)
}

/// headers/env 掩码回填：`***` 沿用已存同名值（headers 大小写不敏感），
/// 无已存值报错。
fn refill_masked_map(
    submitted: &mut BTreeMap<String, String>,
    previous: Option<&BTreeMap<String, String>>,
    label: &str,
    case_insensitive: bool,
) -> Result<(), String> {
    for (name, value) in submitted.iter_mut() {
        if !is_masked_secret(value) {
            continue;
        }
        let stored = previous.and_then(|map| {
            map.iter()
                .find(|(stored_name, _)| {
                    if case_insensitive {
                        stored_name.eq_ignore_ascii_case(name)
                    } else {
                        *stored_name == name
                    }
                })
                .map(|(_, stored_value)| stored_value.clone())
        });
        match stored {
            Some(stored) => *value = stored,
            None => {
                return Err(format!(
                    "{label}.{name} 是掩码占位符，但没有已保存的值可沿用，请填写真实值"
                ));
            }
        }
    }
    Ok(())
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

/// 只保留已批准（trust 快照指纹一致）的外部 MCP 工具。
///
/// 未批准/已漂移工具的描述与 schema 不得进入模型上下文——工具描述
/// 是提示注入面，批准前只能出现在管理端 trust 审查界面。调用侧
/// `call_connected_tool` 本就校验指纹，这里把注册/下发侧对齐：
/// 未批准即不注册。快照读取失败时 fail-closed（全部不下发）。
pub(crate) async fn filter_approved_tools(
    db: &crate::db::Database,
    entries: Vec<(String, McpTool)>,
) -> Vec<(String, McpTool)> {
    if entries.is_empty() {
        return entries;
    }
    let rows = match sqlx::query(
        "SELECT server_name, tools_json FROM external_mcp_trust_snapshots",
    )
    .fetch_all(db.pool())
    .await
    {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    let mut approved: BTreeMap<String, Vec<ToolFingerprint>> = BTreeMap::new();
    for row in rows {
        let server: String = row.get("server_name");
        let tools_json: String = row.get("tools_json");
        approved.insert(
            server,
            serde_json::from_str(&tools_json).unwrap_or_default(),
        );
    }
    entries
        .into_iter()
        .filter(|(server, tool)| {
            let current = fingerprint_tool(tool);
            approved.get(server).is_some_and(|fingerprints| {
                fingerprints.iter().any(|candidate| {
                    candidate.name == current.name
                        && candidate.combined_sha256 == current.combined_sha256
                })
            })
        })
        .collect()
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

/// 列表/详情统一脱敏（与渠道 headers 同级，不分读写权限）：
/// headers/env 全部值、args 疑似凭据、url 敏感查询参数与 userinfo
/// 密码。保存时掩码回填已存值（见 upsert_external_mcp），故编辑
/// 界面拿到掩码视图也能安全回写。
fn response_config(cfg: &ExternalMcpServerConfig) -> Value {
    let mut value = serde_json::to_value(cfg).unwrap_or_else(|_| json!({}));
    if let Some(headers) = value.get_mut("headers").and_then(Value::as_object_mut) {
        for value in headers.values_mut() {
            *value = json!(MASKED_SECRET);
        }
    }
    if let Some(environment) = value.get_mut("env").and_then(Value::as_object_mut) {
        for value in environment.values_mut() {
            *value = json!(MASKED_SECRET);
        }
    }
    value["args"] = json!(mask_args(&cfg.args));
    value["url"] = json!(mask_url_secrets(&cfg.url));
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
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let config = configured_servers(&state)?;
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
            "config": response_config(cfg),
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
    _authenticated: Authenticated,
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
        "config": response_config(cfg),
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
    let mut config = configured_servers(&state)?;
    let previous = config.servers.get(name).cloned();
    // 掩码回填：列表/详情返回的 *** 保存回写时沿用已存凭据
    // （headers/env/args/url），无已存值则拒绝，绝不把 *** 落盘。
    refill_masked_map(
        &mut cfg.headers,
        previous.as_ref().map(|cfg| &cfg.headers),
        "headers",
        true,
    )
    .map_err(ApiError::BadRequest)?;
    refill_masked_map(
        &mut cfg.env,
        previous.as_ref().map(|cfg| &cfg.env),
        "env",
        false,
    )
    .map_err(ApiError::BadRequest)?;
    cfg.args = refill_args(&cfg.args, previous.as_ref().map(|cfg| cfg.args.as_slice()))
        .map_err(ApiError::BadRequest)?;
    cfg.url = refill_url_secrets(&cfg.url, previous.as_ref().map(|cfg| cfg.url.as_str()))
        .map_err(ApiError::BadRequest)?;
    // BE-036: 落盘保留 ${VAR} 占位符，展开只用于校验与启动，避免密钥明文落盘
    let mut expanded = cfg.clone();
    expanded.expand_environment();
    expanded.validate().map_err(ApiError::BadRequest)?;
    let previous = previous.as_ref();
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

    #[test]
    fn masks_args_and_url_credentials() {
        let args = vec![
            "--api-key".to_owned(),
            "arg-secret-1".to_owned(),
            "--config".to_owned(),
            "/tmp/mcp.json".to_owned(),
            "TOKEN=arg-secret-2".to_owned(),
            "--endpoint=https://example.com/mcp?api_key=arg-secret-3&mode=fast".to_owned(),
            "sk-1234567890abcdef".to_owned(),
            "plain-positional".to_owned(),
        ];
        let masked = mask_args(&args);
        assert_eq!(
            masked,
            vec![
                "--api-key",
                "***",
                "--config",
                "/tmp/mcp.json",
                "TOKEN=***",
                "--endpoint=https://example.com/mcp?api_key=***&mode=fast",
                "***",
                "plain-positional",
            ]
        );
        assert_eq!(
            mask_url_secrets(
                "https://user:url-secret@example.com:8443/mcp?token=url-secret-2&x=1&session_id=abc#frag"
            ),
            "https://user:***@example.com:8443/mcp?token=***&x=1&session_id=***#frag"
        );
        // 非敏感参数与普通路径不误伤
        assert_eq!(
            mask_url_secrets("https://example.com/mcp?author=me&monkey=see"),
            "https://example.com/mcp?author=me&monkey=see"
        );
    }

    #[test]
    fn masked_args_and_url_refill_stored_values_on_save() {
        let stored_args = vec![
            "--api-key".to_owned(),
            "arg-secret-1".to_owned(),
            "TOKEN=arg-secret-2".to_owned(),
        ];
        let submitted = mask_args(&stored_args);
        assert_eq!(
            refill_args(&submitted, Some(&stored_args)).expect("refill args"),
            stored_args
        );
        // 无已存值时掩码占位符拒绝落盘
        assert!(refill_args(&submitted, None).is_err());
        assert!(refill_args(&["TOKEN=***".to_owned()], Some(&[])).is_err());

        let stored_url = "https://user:url-secret@example.com/mcp?token=url-secret-2&x=1";
        assert_eq!(
            refill_url_secrets(&mask_url_secrets(stored_url), Some(stored_url))
                .expect("refill url"),
            stored_url
        );
        // 改主机保留新主机、回填旧凭据
        assert_eq!(
            refill_url_secrets(
                "https://user:***@other.example.com/mcp?token=***&x=2",
                Some(stored_url)
            )
            .expect("refill moved url"),
            "https://user:url-secret@other.example.com/mcp?token=url-secret-2&x=2"
        );
        assert!(refill_url_secrets("https://example.com/mcp?token=***", None).is_err());
    }

    #[test]
    fn response_config_masks_every_credential_field() {
        let cfg = ExternalMcpServerConfig {
            args: vec!["--token".into(), "arg-secret".into()],
            url: "https://example.com/mcp?api_key=url-secret".into(),
            headers: BTreeMap::from([("X-Custom".into(), "header-secret".into())]),
            env: BTreeMap::from([("WHATEVER".into(), "env-secret".into())]),
            ..Default::default()
        };
        let value = response_config(&cfg);
        let rendered = value.to_string();
        for secret in ["arg-secret", "url-secret", "header-secret", "env-secret"] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
        assert_eq!(value["args"][1], "***");
        assert_eq!(value["headers"]["X-Custom"], "***");
        assert_eq!(value["env"]["WHATEVER"], "***");
    }
}
