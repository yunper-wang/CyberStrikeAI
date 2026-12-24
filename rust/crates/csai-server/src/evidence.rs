use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use chrono::{SecondsFormat, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite};
use uuid::Uuid;

use crate::server::{
    ApiError, AppState, Authenticated, ensure_permission as require,
};
use crate::server::config::persist_config_document;

const DEFAULT_RETENTION_DAYS: u32 = 7;
const DEFAULT_MAX_BODY_BYTES: u32 = 256 * 1024;
const MAX_BODY_BYTES_LIMIT: u32 = 2 * 1024 * 1024;
const EVIDENCE_PAGE_LIMIT: i64 = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OperationsConfig {
    pub fetch_enabled: bool,
    pub http_enabled: bool,
    pub record_http: bool,
    pub record_llm: bool,
    pub retention_days: u32,
    pub max_body_bytes: u32,
    pub allow_private_http: bool,
    pub script_review: bool,
    pub sandbox: SandboxConfig,
}

impl Default for OperationsConfig {
    fn default() -> Self {
        Self {
            fetch_enabled: false,
            http_enabled: false,
            record_http: false,
            record_llm: false,
            retention_days: DEFAULT_RETENTION_DAYS,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            allow_private_http: false,
            script_review: false,
            sandbox: SandboxConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxConfig {
    pub enabled: bool,
    pub image: String,
    pub network: String,
    pub memory_mib: u32,
    pub cpus: f64,
    pub pids: u32,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            image: "ghcr.io/sycun/cyberstrikeai:kali".into(),
            network: "none".into(),
            memory_mib: 1024,
            cpus: 1.0,
            pids: 128,
        }
    }
}

impl OperationsConfig {
    fn normalized(mut self) -> Self {
        if self.retention_days == 0 {
            self.retention_days = DEFAULT_RETENTION_DAYS;
        }
        if self.max_body_bytes == 0 {
            self.max_body_bytes = DEFAULT_MAX_BODY_BYTES;
        }
        if self.sandbox.image.trim().is_empty() {
            self.sandbox.image = SandboxConfig::default().image;
        }
        if self.sandbox.network.trim().is_empty() {
            self.sandbox.network = "none".into();
        }
        if self.sandbox.memory_mib == 0 {
            self.sandbox.memory_mib = 1024;
        }
        if self.sandbox.cpus <= 0.0 {
            self.sandbox.cpus = 1.0;
        }
        if self.sandbox.pids == 0 {
            self.sandbox.pids = 128;
        }
        self
    }

    fn validate(self) -> Result<Self, ApiError> {
        let normalized = self.normalized();
        if !(1..=365).contains(&normalized.retention_days)
            || !(4096..=MAX_BODY_BYTES_LIMIT).contains(&normalized.max_body_bytes)
        {
            return Err(ApiError::BadRequest(
                "记录保留期须为 1–365 天，正文限制须为 4 KiB–2 MiB".into(),
            ));
        }
        if !(128..=65_536).contains(&normalized.sandbox.memory_mib)
            || !(0.1..=64.0).contains(&normalized.sandbox.cpus)
            || !(16..=4096).contains(&normalized.sandbox.pids)
        {
            return Err(ApiError::BadRequest("沙箱资源限制无效".into()));
        }
        let image = normalized.sandbox.image.trim();
        if !valid_sandbox_image(image) {
            return Err(ApiError::BadRequest("沙箱镜像名称无效".into()));
        }
        let network = normalized.sandbox.network.trim();
        if !valid_sandbox_network(network) || matches!(network, "host" | "container") {
            return Err(ApiError::BadRequest(
                "禁止共享宿主或其他容器网络，或网络名称无效".into(),
            ));
        }
        Ok(normalized)
    }
}

fn valid_sandbox_image(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 241
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:@-".contains(&byte))
}

fn valid_sandbox_network(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 101
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct EvidenceProvenance {
    #[serde(skip_serializing_if = "String::is_empty")]
    capture_mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    importer: String,
    #[serde(default, skip_serializing_if = "is_false")]
    client_truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    headers_redacted: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    body_redacted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transforms: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    note: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EvidencePayload {
    request_headers: BTreeMap<String, Vec<String>>,
    request_body: String,
    response_headers: BTreeMap<String, Vec<String>>,
    response_body: String,
}

#[derive(Debug, Clone, Serialize)]
struct EvidenceBinding {
    vulnerability_id: String,
    role: String,
    note: String,
}

#[derive(Debug, Clone, Serialize)]
struct EvidenceRecord {
    id: String,
    owner_id: String,
    project_id: String,
    conversation_id: String,
    execution_id: String,
    kind: String,
    source: String,
    method: String,
    url: String,
    status: i64,
    duration_ms: i64,
    truncated: bool,
    sha256: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<EvidencePayload>,
    provenance: EvidenceProvenance,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bindings: Vec<EvidenceBinding>,
}

fn permission_scope(session: &crate::auth::Session, permission: &str) -> String {
    session
        .permission_scopes
        .get(permission)
        .cloned()
        .unwrap_or_else(|| session.scope.clone())
}

async fn ensure_conversation_access(
    state: &AppState,
    session: &crate::auth::Session,
    conversation_id: &str,
) -> Result<(), ApiError> {
    let scope = permission_scope(session, "monitor:read");
    crate::access::ensure_conversation_access(
        state,
        session,
        conversation_id,
        Some(&scope),
        crate::access::MissingResource::RejectIfPresent,
    )
    .await
}

async fn ensure_project_access(
    state: &AppState,
    session: &crate::auth::Session,
    project_id: &str,
) -> Result<(), ApiError> {
    let scope = permission_scope(session, "project:read");
    crate::access::ensure_project_access(
        state,
        session,
        project_id,
        Some(&scope),
        crate::access::MissingResource::RejectIfPresent,
    )
    .await
}

pub fn operations_config(state: &AppState) -> OperationsConfig {
    let section = state
        .config_document
        .read()
        .ok()
        .and_then(|document| document.get("operations").cloned());
    let Some(section) = section else {
        return OperationsConfig::default();
    };
    serde_json::to_value(section)
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .map(OperationsConfig::normalized)
        .unwrap_or_default()
}

pub async fn get_operations(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<OperationsConfig>, ApiError> {
    require(&authenticated.0, "config:read")?;
    Ok(Json(operations_config(&state)))
}

pub async fn update_operations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<OperationsConfig>,
) -> Result<Json<OperationsConfig>, ApiError> {
    require(&authenticated.0, "config:write")?;
    let next = payload.validate()?;
    let yaml = serde_yaml::to_value(&next).map_err(|error| {
        ApiError::Internal(format!("failed to encode operations config: {error}"))
    })?;
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    if !document.is_mapping() {
        *document = serde_yaml::Value::Mapping(Default::default());
    }
    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
    root.insert(serde_yaml::Value::String("operations".into()), yaml);
    persist_config_document(&state, &document)?;
    Ok(Json(next))
}

async fn docker_status() -> Value {
    let mut command = tokio::process::Command::new("docker");
    command
        .args(["version", "--format", "{{.Server.Version}}"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match tokio::time::timeout(Duration::from_secs(4), command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            json!({
                "available": true,
                "version": version,
                "instances": [],
                "host_bypass_note": "内置工具、外部 MCP 服务与宿主治理组件不经过任务容器网络命名空间"
            })
        }
        _ => json!({
            "available": false,
            "version": "",
            "instances": [],
            "host_bypass_note": "内置工具、外部 MCP 服务与宿主治理组件不经过任务容器网络命名空间"
        }),
    }
}

pub async fn sandbox_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let config = operations_config(&state);
    let mut status = docker_status().await;
    if let Some(object) = status.as_object_mut() {
        object.insert("network_mode".into(), json!(config.sandbox.network));
        object.insert("image".into(), json!(config.sandbox.image));
    }
    Ok(Json(status))
}

pub async fn operations_health(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let config = operations_config(&state);
    let prompt_guard_enabled = state
        .config_document
        .read()
        .ok()
        .and_then(|document| {
            document
                .get("multi_agent")
                .and_then(|section| section.get("runtime"))
                .and_then(|runtime| runtime.get("prompt_guard_tool_results"))
                .and_then(serde_yaml::Value::as_bool)
        })
        .unwrap_or(false);
    let mut sandbox = docker_status().await;
    if let Some(object) = sandbox.as_object_mut() {
        object.insert("network_mode".into(), json!(config.sandbox.network));
        object.insert("image".into(), json!(config.sandbox.image));
        object.insert(
            "host_bypass_note".into(),
            json!("Rust 宿主内置工具与外部 MCP 服务不经过任务容器网络命名空间"),
        );
    }
    let local_key = std::path::Path::new(&state.config.database.path)
        .parent()
        .map(|parent| parent.join("secret.key"))
        .is_some_and(|path| path.exists());
    let external_key = std::env::var("CSAI_SECRET_KEY")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let http_evidence_mode = if config.record_http {
        "enforced (manual HTTP requests)"
    } else {
        "off"
    };
    let sandbox_mode = if config.sandbox.enabled {
        format!("fail-closed ({})", config.sandbox.network)
    } else {
        "off".into()
    };
    let noise_governor = state.noise_governor.snapshot().await;
    let external_mcp_trust = crate::external_mcp::trust_summary(&state).await;
    let http_tool_evidence_mode = if config.record_http {
        "enforced (http_request / web_fetch)"
    } else {
        "off"
    };
    let entries = [
        ("chat", "普通对话", "runtime + host tools"),
        ("multi_agent", "多代理", "subagents inherit session authority"),
        ("workflow", "工作流", "runtime + host tools"),
        ("deep_assessment", "深度测评", "task + project scope"),
        ("batch_task", "批量任务", "bound project scope"),
        ("robot", "机器人入口", "single/multi-agent runtime"),
        ("direct_mcp", "内置/YAML MCP", "host tool authorization"),
        ("manual_repeater", "手动 HTTP 重发器", "agent:execute"),
        ("external_mcp", "外部 MCP", "external process or remote server"),
        ("plugin_import", "浏览器/Burp 证据导入", "passive evidence import"),
    ]
    .into_iter()
    .map(|(entry, label, note)| {
        json!({
            "entry": entry,
            "label": label,
            "rbac": match entry {
                "external_mcp" => "enforced (global)",
                "manual_repeater" | "plugin_import" => "enforced (agent:execute)",
                _ => "enforced",
            },
            "hitl": match entry {
                "external_mcp" => "enforced via runtime",
                "manual_repeater" => "human-initiated",
                "plugin_import" => "n/a (passive import)",
                _ => "enforced",
            },
            "scope_exclude": match entry {
                "plugin_import" => "n/a (passive import)",
                "external_mcp" => "host managed",
                _ => "enforced (bound project)",
            },
            "strict_targets": if entry == "plugin_import" { "n/a (passive import)" } else { "opt-in per project" },
            "noise_governor": match entry {
                "external_mcp" => "not enforced externally",
                "plugin_import" => "n/a",
                "manual_repeater" => "runtime (shared per-host)",
                _ => "runtime shared per host",
            },
            "http_evidence": match entry {
                "external_mcp" => "not captured automatically",
                "plugin_import" => "explicit import always saved",
                "chat" | "multi_agent" | "deep_assessment" | "workflow" | "batch_task" | "robot" | "direct_mcp" => http_tool_evidence_mode,
                _ => http_evidence_mode,
            },
            "sandbox": match entry {
                "external_mcp" => "host / remote (outside container)",
                "plugin_import" => "n/a",
                "manual_repeater" => "Rust host network",
                _ => sandbox_mode.as_str(),
            },
            "notes": note,
        })
    })
    .collect::<Vec<_>>();
    Ok(Json(json!({
        "checked_at": now_rfc3339(),
        "switches": {
            "fetch_enabled": config.fetch_enabled,
            "http_enabled": config.http_enabled,
            "record_http": config.record_http,
            "record_llm": config.record_llm,
            "script_review": config.script_review,
            "allow_private_http": config.allow_private_http,
            "sandbox_enabled": config.sandbox.enabled,
            "prompt_guard_tool_result": prompt_guard_enabled,
        },
        "backup_posture": {
            "encrypted_export_required": true,
            "secret_key_excluded": true,
            "external_secret_key": external_key,
            "local_secret_key_present": local_key,
        },
        "sandbox": sandbox,
        "noise_governor": noise_governor,
        "external_mcp_trust": external_mcp_trust,
        "entry_matrix": entries,
    })))
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn headers_to_map(headers: &axum::http::HeaderMap) -> BTreeMap<String, Vec<String>> {
    let mut output: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in headers {
        output
            .entry(name.as_str().to_owned())
            .or_default()
            .push(value.to_str().unwrap_or("").to_owned());
    }
    output
}

fn is_secret_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("authorization")
        || lower.contains("cookie")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.contains("password")
}

fn redact_headers(
    headers: &BTreeMap<String, Vec<String>>,
) -> (BTreeMap<String, Vec<String>>, bool) {
    let mut redacted = false;
    let output = headers
        .iter()
        .map(|(name, values)| {
            if is_secret_header(name) {
                redacted = true;
                (name.clone(), vec!["[REDACTED]".into()])
            } else {
                (name.clone(), values.clone())
            }
        })
        .collect();
    (output, redacted)
}

fn safe_url(raw: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(raw) else {
        return String::new();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(Some(""));
    parsed.set_fragment(None);
    let pairs = parsed
        .query_pairs()
        .map(|(key, value)| {
            if is_secret_header(&key) {
                (key.into_owned(), "[REDACTED]".to_owned())
            } else {
                (key.into_owned(), value.into_owned())
            }
        })
        .collect::<Vec<_>>();
    if !pairs.is_empty() {
        parsed.query_pairs_mut().clear().extend_pairs(pairs);
    }
    parsed.to_string()
}

fn parse_flexible_headers(value: &Value) -> BTreeMap<String, Vec<String>> {
    let mut output = BTreeMap::new();
    let Some(object) = value.as_object() else {
        return output;
    };
    for (key, value) in object {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let values = match value {
            Value::String(value) => vec![value.clone()],
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        if !values.is_empty() {
            output.entry(key.to_owned()).or_default().extend(values);
        }
    }
    output
}

fn record_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<EvidenceRecord, ApiError> {
    let provenance_raw: String = row.get("provenance");
    let provenance = if provenance_raw.trim().is_empty() {
        EvidenceProvenance::default()
    } else {
        serde_json::from_str(&provenance_raw).map_err(|error| {
            ApiError::Internal(format!("evidence provenance is invalid: {error}"))
        })?
    };
    Ok(EvidenceRecord {
        id: row.get("id"),
        owner_id: row.get("owner_id"),
        project_id: row.get("project_id"),
        conversation_id: row.get("conversation_id"),
        execution_id: row.get("execution_id"),
        kind: row.get("kind"),
        source: row.get("source"),
        method: row.get("method"),
        url: row.get("url"),
        status: row.get::<i64, _>("status"),
        duration_ms: row.get::<i64, _>("duration_ms"),
        truncated: row.get::<i64, _>("truncated") != 0,
        sha256: row.get("sha256"),
        created_at: row.get("created_at"),
        payload: None,
        provenance,
        bindings: Vec::new(),
    })
}

async fn bindings_for(
    state: &AppState,
    evidence_id: &str,
) -> Result<Vec<EvidenceBinding>, ApiError> {
    let rows = sqlx::query(
        "SELECT vulnerability_id, role, note FROM operation_evidence_bindings WHERE evidence_id = ? ORDER BY role, vulnerability_id",
    )
    .bind(evidence_id)
    .fetch_all(state.db.pool())
    .await?;
    Ok(rows
        .iter()
        .map(|row| EvidenceBinding {
            vulnerability_id: row.get("vulnerability_id"),
            role: row.get("role"),
            note: row.get("note"),
        })
        .collect())
}

async fn can_view_record(
    state: &AppState,
    session: &crate::auth::Session,
    record: &EvidenceRecord,
) -> Result<bool, ApiError> {
    if record.owner_id == session.user.id {
        return Ok(true);
    }
    if record.kind == "llm" {
        return Ok(false);
    }
    let scope = permission_scope(session, "monitor:read");
    if scope == "all" {
        return Ok(true);
    }
    if !record.conversation_id.is_empty()
        && state
            .db
            .user_can_access(
                &session.user.id,
                &scope,
                "conversation",
                &record.conversation_id,
            )
            .await?
    {
        return Ok(true);
    }
    if !record.project_id.is_empty()
        && session.has_permission("project:read")
        && state
            .db
            .user_can_access_project(
                &session.user.id,
                &permission_scope(session, "project:read"),
                &record.project_id,
            )
            .await?
    {
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Deserialize, Default)]
pub struct EvidenceQuery {
    kind: Option<String>,
    conversation_id: Option<String>,
    vulnerability_id: Option<String>,
    assessment_id: Option<String>,
    execution_id: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
}

pub async fn list_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<EvidenceQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let kind = query.kind.unwrap_or_default();
    let conversation_id = query.conversation_id.unwrap_or_default();
    let vulnerability_id = query.vulnerability_id.unwrap_or_default();
    let assessment_id = query.assessment_id.unwrap_or_default();
    let execution_id = query.execution_id.unwrap_or_default();
    let offset = query.offset.unwrap_or(0).max(0);
    let limit = query.limit.unwrap_or(50).clamp(1, EVIDENCE_PAGE_LIMIT);
    let mut builder = QueryBuilder::<Sqlite>::new(
        "SELECT e.id, e.owner_id, e.project_id, e.conversation_id, e.execution_id, e.kind, e.source, e.method, e.url, e.status, e.duration_ms, e.truncated, e.sha256, e.created_at, e.provenance FROM operation_evidence e WHERE ",
    );
    if kind.is_empty() {
        builder.push("1 = 1");
    } else {
        builder.push("e.kind = ").push_bind(kind);
    }
    if !conversation_id.is_empty() {
        builder
            .push(" AND e.conversation_id = ")
            .push_bind(conversation_id);
    }
    if !execution_id.is_empty() {
        builder
            .push(" AND e.execution_id = ")
            .push_bind(execution_id);
    }
    if !vulnerability_id.is_empty() {
        builder
            .push(" AND e.id IN (SELECT evidence_id FROM operation_evidence_bindings WHERE vulnerability_id = ")
            .push_bind(&vulnerability_id)
            .push(")");
    }
    if !assessment_id.is_empty() {
        builder
            .push(" AND (e.execution_id IN (SELECT execution_id FROM deep_assessment_calls WHERE task_id = ")
            .push_bind(assessment_id.clone())
            .push(" AND execution_id <> '') OR e.conversation_id IN (SELECT conversation_id FROM deep_assessment_sessions WHERE task_id = ")
            .push_bind(assessment_id.clone())
            .push(") OR e.id IN (SELECT b.evidence_id FROM operation_evidence_bindings b JOIN vulnerabilities v ON v.id = b.vulnerability_id WHERE v.id IN (SELECT vulnerability_id FROM vulnerability_assessment_sources WHERE assessment_id = ")
            .push_bind(assessment_id)
            .push(")))");
    }
    push_visibility_filter(&mut builder, &authenticated.0);
    builder
        .push(" ORDER BY e.created_at DESC, e.id LIMIT ")
        .push_bind(limit + 1)
        .push(" OFFSET ")
        .push_bind(offset);
    let rows = builder.build().fetch_all(state.db.pool()).await?;
    let mut items = Vec::new();
    let mut more = false;
    for (index, row) in rows.iter().enumerate() {
        if index >= limit as usize {
            more = true;
            break;
        }
        let mut record = record_from_row(row)?;
        if !can_view_record(&state, &authenticated.0, &record).await? {
            continue;
        }
        if !vulnerability_id.is_empty() {
            record.bindings = bindings_for(&state, &record.id).await?;
        }
        items.push(record);
    }
    Ok(Json(json!({
        "items": items,
        "next_offset": offset + items.len() as i64,
        "has_more": more,
    })))
}

fn push_visibility_filter(builder: &mut QueryBuilder<'_, Sqlite>, session: &crate::auth::Session) {
    let conversation_scope = permission_scope(session, "monitor:read");
    builder
        .push(" AND (e.owner_id = ")
        .push_bind(session.user.id.clone())
        .push(" OR (e.kind <> 'llm' AND (");
    if conversation_scope == "all" {
        builder.push("1 = 1");
    } else {
        builder
            .push("(e.conversation_id <> '' AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = e.conversation_id AND (COALESCE(c.owner_user_id, '') = ")
            .push_bind(session.user.id.clone())
            .push(" OR EXISTS (SELECT 1 FROM rbac_resource_assignments a WHERE a.user_id = ")
            .push_bind(session.user.id.clone())
            .push(" AND a.resource_type = 'conversation' AND a.resource_id = c.id))))");
    }
    if session.has_permission("project:read") {
        let project_scope = permission_scope(session, "project:read");
        builder
            .push(" OR (e.project_id <> '' AND EXISTS (SELECT 1 FROM projects p WHERE p.id = e.project_id");
        if project_scope != "all" {
            builder
                .push(" AND (COALESCE(p.owner_user_id, '') = ")
                .push_bind(session.user.id.clone())
                .push(" OR EXISTS (SELECT 1 FROM rbac_resource_assignments a WHERE a.user_id = ")
                .push_bind(session.user.id.clone())
                .push(" AND a.resource_type = 'project' AND a.resource_id = p.id))");
        }
        builder.push("))");
    }
    builder.push(")))");
}

async fn load_authorized_record(
    state: &AppState,
    session: &crate::auth::Session,
    id: &str,
    include_body: bool,
) -> Result<EvidenceRecord, ApiError> {
    let row = sqlx::query(
        "SELECT id, owner_id, project_id, conversation_id, execution_id, kind, source, method, url, status, duration_ms, truncated, sha256, created_at, provenance, payload FROM operation_evidence WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("记录不存在或无权访问".into()))?;
    let mut record = record_from_row(&row)?;
    if !can_view_record(state, session, &record).await? {
        return Err(ApiError::NotFound("记录不存在或无权访问".into()));
    }
    record.bindings = bindings_for(state, &record.id).await?;
    if include_body {
        let sealed: String = row.get("payload");
        let plain = crate::secrets::decrypt_for_state(state, &sealed)
            .map_err(|_| ApiError::Internal("记录解密失败".into()))?;
        let digest = hex::encode(Sha256::digest(plain.as_bytes()));
        if digest != record.sha256 {
            return Err(ApiError::Internal("记录校验失败".into()));
        }
        record.payload = Some(
            serde_json::from_str(&plain)
                .map_err(|error| ApiError::Internal(format!("记录内容无效: {error}")))?,
        );
    }
    Ok(record)
}

pub async fn get_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let record = load_authorized_record(&state, &authenticated.0, &id, true).await?;
    let payload = record.payload.clone();
    let request_text = payload
        .as_ref()
        .map(|payload| payload.request_body.clone())
        .unwrap_or_default();
    let response_text = payload
        .as_ref()
        .map(|payload| payload.response_body.clone())
        .unwrap_or_default();
    Ok(Json(json!({
        "record": record,
        "request_text": request_text,
        "response_text": response_text,
    })))
}

pub async fn export_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let record = load_authorized_record(&state, &authenticated.0, &id, true).await?;
    let filename = format!("evidence-{}.json", record.id);
    let body = serde_json::to_vec(&record)
        .map_err(|error| ApiError::Internal(format!("failed to encode evidence: {error}")))?;
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/json")
        .header(
            CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                .map_err(|_| ApiError::Internal("invalid evidence filename".into()))?,
        )
        .body(axum::body::Body::from(body))
        .map_err(|_| ApiError::Internal("failed to build evidence response".into()))
}

#[derive(Debug, Deserialize)]
pub(crate) struct EvidenceRequest {
    url: String,
    #[serde(default)]
    method: String,
    #[serde(default)]
    headers: Value,
    #[serde(default)]
    body: String,
    timeout_seconds: Option<u64>,
    #[serde(default)]
    insecure: bool,
    conversation_id: Option<String>,
    project_id: Option<String>,
    replay_of: Option<String>,
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_unspecified()
                || octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                || (octets[0] == 198 && matches!(octets[1], 18 | 19))
                || octets[0] >= 240
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| is_private_ip(IpAddr::V4(mapped)))
        }
    }
}

/// BE-001: 校验目标并返回已解析地址供 IP pinning；DNS 失败 fail-closed。
async fn validate_target(
    url: &reqwest::Url,
    allow_private: bool,
) -> Result<Vec<SocketAddr>, ApiError> {
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ApiError::BadRequest("仅支持有效的 http(s) 请求地址".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::BadRequest("请求地址不允许内嵌凭据".into()));
    }
    if allow_private {
        return Ok(Vec::new());
    }
    let raw_host = url.host_str().unwrap_or_default();
    let host = raw_host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(raw_host);
    let domain = host.trim_end_matches('.');
    if domain.eq_ignore_ascii_case("localhost")
        || domain.to_ascii_lowercase().ends_with(".localhost")
    {
        return Err(ApiError::Forbidden(
            "未开启 allow_private_http，禁止访问私网或本机地址".into(),
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private_ip(ip) {
            return Err(ApiError::Forbidden(
                "未开启 allow_private_http，禁止访问私网或本机地址".into(),
            ));
        }
        return Ok(Vec::new());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
        .await
        .map_err(|_| ApiError::BadRequest("目标域名解析失败，已拒绝请求".into()))?
        .collect();
    if addresses.is_empty() {
        return Err(ApiError::BadRequest("目标域名没有可用地址".into()));
    }
    if addresses.iter().any(|address| is_private_ip(address.ip())) {
        return Err(ApiError::Forbidden(
            "未开启 allow_private_http，目标域名解析到私网或本机地址".into(),
        ));
    }
    Ok(addresses)
}

/// BE-001: 用校验时解析的地址 pinning 发送，防 DNS rebinding；不自动跟随重定向。
fn pinned_client(
    url: &reqwest::Url,
    addresses: &[SocketAddr],
    timeout: Duration,
    insecure: bool,
) -> Result<reqwest::Client, ApiError> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(insecure)
        .timeout(timeout);
    if !addresses.is_empty()
        && let Some(host) = url.host_str()
    {
        builder = builder.resolve_to_addrs(host.trim_end_matches('.'), addresses);
    }
    builder
        .build()
        .map_err(|error| ApiError::Internal(format!("failed to build HTTP client: {error}")))
}

async fn store_evidence(
    state: &AppState,
    record: &mut EvidenceRecord,
    payload: EvidencePayload,
    provenance: EvidenceProvenance,
) -> Result<String, ApiError> {
    let plaintext = serde_json::to_string(&payload).map_err(|error| {
        ApiError::Internal(format!("failed to encode evidence payload: {error}"))
    })?;
    let digest = hex::encode(Sha256::digest(plaintext.as_bytes()));
    let sealed = crate::secrets::encrypt_for_state(state, &plaintext)?;
    let provenance_json = serde_json::to_string(&provenance)
        .map_err(|error| ApiError::Internal(format!("failed to encode provenance: {error}")))?;
    record.sha256 = digest;
    record.provenance = provenance;
    sqlx::query(
        r#"
        INSERT INTO operation_evidence
            (id, owner_id, project_id, conversation_id, execution_id, kind, source, method, url,
             status, duration_ms, truncated, sha256, created_at, payload, provenance)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&record.id)
    .bind(&record.owner_id)
    .bind(&record.project_id)
    .bind(&record.conversation_id)
    .bind(&record.execution_id)
    .bind(&record.kind)
    .bind(&record.source)
    .bind(&record.method)
    .bind(&record.url)
    .bind(record.status)
    .bind(record.duration_ms)
    .bind(i64::from(record.truncated))
    .bind(&record.sha256)
    .bind(&record.created_at)
    .bind(sealed)
    .bind(provenance_json)
    .execute(state.db.pool())
    .await?;
    Ok(record.id.clone())
}

async fn resolve_identity(
    state: &AppState,
    session: &crate::auth::Session,
    conversation_id: Option<&str>,
    project_id: Option<&str>,
) -> Result<(String, String), ApiError> {
    let conversation = conversation_id.unwrap_or_default().trim().to_owned();
    let mut project = project_id.unwrap_or_default().trim().to_owned();
    if !conversation.is_empty() {
        ensure_conversation_access(state, session, &conversation).await?;
        if let Some(row) = sqlx::query(
            "SELECT COALESCE(project_id, '') AS project_id FROM conversations WHERE id = ?",
        )
        .bind(&conversation)
        .fetch_optional(state.db.pool())
        .await?
        {
            let owner_project: String = row.get("project_id");
            if !project.is_empty() && !owner_project.is_empty() && project != owner_project {
                return Err(ApiError::Conflict("项目与会话归属不一致".into()));
            }
            if project.is_empty() {
                project = owner_project;
            }
        }
        // 未知 conversation_id 已在 ensure_conversation_access 显式报错，
        // 不再静默清空后假成功。
    }
    if !project.is_empty() {
        ensure_project_access(state, session, &project).await?;
    }
    Ok((conversation, project))
}

/// 流量标记头（增强第二轮第三批）：项目标记启用时，出站请求注入
/// engagement 标记头（覆盖用户自带同名头，防伪造），并复用
/// scope_guard 范围拦截——目标不在项目授权 targets 内或命中
/// exclude 时拒绝发送，标记不发往范围外。标记未启用时保持既有行为。
async fn engagement_marker_gate(
    state: &AppState,
    project_id: &str,
    url: &reqwest::Url,
) -> Result<Option<crate::engagement_lab::MarkerConfig>, ApiError> {
    let Some(marker) = crate::engagement_lab::active_marker(state.db.pool(), project_id).await
    else {
        return Ok(None);
    };
    let scope_json: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE(scope_json, '') FROM projects WHERE id = ?",
    )
    .bind(project_id)
    .fetch_optional(state.db.pool())
    .await?;
    let parsed = crate::project_context::parse_project_scope(scope_json.as_deref().unwrap_or(""));
    let target = url.as_str();
    if !parsed.exclude.is_empty()
        && crate::scope_guard::target_in_scope(target, &parsed.exclude)
    {
        return Err(ApiError::Forbidden(format!(
            "目标命中项目 exclude 范围，已拦截出站请求（engagement 标记不发往范围外）：{target}"
        )));
    }
    if !parsed.targets.is_empty() {
        let outside = crate::scope_guard::out_of_scope_targets(&[target], &parsed.targets);
        if !outside.is_empty() {
            return Err(ApiError::Forbidden(format!(
                "目标不在项目授权范围内，已拦截出站请求（engagement 标记不发往范围外）：{}",
                outside.join("、")
            )));
        }
    }
    Ok(Some(marker))
}

pub(crate) async fn send_request(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(request): Json<EvidenceRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let config = operations_config(&state);
    if !config.http_enabled {
        return Err(ApiError::Forbidden(
            "HTTP 请求工具未启用，请先在系统设置中开启".into(),
        ));
    }
    let url = reqwest::Url::parse(request.url.trim())
        .map_err(|_| ApiError::BadRequest("请求地址无效".into()))?;
    let pinned = validate_target(&url, config.allow_private_http).await?;
    let method = if request.method.trim().is_empty() {
        "GET"
    } else {
        request.method.trim()
    };
    if method.len() > 16 {
        return Err(ApiError::BadRequest("HTTP 方法无效".into()));
    }
    reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|_| ApiError::BadRequest("HTTP 方法无效".into()))?;
    let (conversation_id, project_id) = resolve_identity(
        &state,
        &authenticated.0,
        request.conversation_id.as_deref(),
        request.project_id.as_deref(),
    )
    .await?;
    if let Some(replay) = request
        .replay_of
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let original = load_authorized_record(&state, &authenticated.0, replay, false).await?;
        if original.kind != "http" {
            return Err(ApiError::Conflict("只能重发 HTTP 证据".into()));
        }
    }
    let marker = engagement_marker_gate(&state, &project_id, &url).await?;
    let noise_profile =
        crate::noise_governor::resolve_profile(&state, &conversation_id, &project_id).await;
    let request_host = url.host_str().unwrap_or_default().to_owned();
    let _noise_permit = state
        .noise_governor
        .acquire(&request_host, &noise_profile)
        .await;
    let mut request_headers = parse_flexible_headers(&request.headers);
    if let Some(marker) = &marker {
        request_headers.retain(|name, _| !name.eq_ignore_ascii_case(&marker.header_name));
        request_headers.insert(
            marker.header_name.clone(),
            vec![marker.marker_value.clone()],
        );
    }
    let timeout = request.timeout_seconds.unwrap_or(30).clamp(1, 120);
    let client = pinned_client(&url, &pinned, Duration::from_secs(timeout), request.insecure)?;
    let mut builder = client.request(
        reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| ApiError::BadRequest("HTTP 方法无效".into()))?,
        url.clone(),
    );
    for (name, values) in &request_headers {
        for value in values {
            builder = builder.header(name, value);
        }
    }
    if !request.body.is_empty() {
        builder = builder.body(request.body.clone());
    }
    let started = Instant::now();
    let response = builder
        .send()
        .await
        .map_err(|error| ApiError::BadGateway(format!("HTTP 请求失败: {error}")))?;
    let status = response.status().as_u16() as i64;
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    state
        .noise_governor
        .observe_response(&request_host, status as u16, &retry_after)
        .await;
    let response_headers = headers_to_map(response.headers());
    let max_bytes = config.max_body_bytes as usize;
    let mut response_body = Vec::new();
    let mut truncated = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|error| ApiError::BadGateway(format!("读取响应失败: {error}")))?;
        let remaining = max_bytes.saturating_sub(response_body.len());
        if chunk.len() > remaining {
            response_body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        response_body.extend_from_slice(&chunk);
        if response_body.len() >= max_bytes {
            truncated = true;
            break;
        }
    }
    let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let (redacted_request_headers, request_redacted) = redact_headers(&request_headers);
    let (redacted_response_headers, response_redacted) = redact_headers(&response_headers);
    let mut transforms = Vec::new();
    if truncated {
        transforms.push("truncated".into());
    }
    if request_redacted || response_redacted {
        transforms.push("headers_redacted".into());
    }
    if marker.is_some() {
        transforms.push("engagement_marker".into());
    }
    let provenance = EvidenceProvenance {
        capture_mode: "direct_http".into(),
        importer: String::new(),
        client_truncated: false,
        headers_redacted: request_redacted || response_redacted,
        body_redacted: false,
        transforms,
        note: String::new(),
    };
    let mut record = EvidenceRecord {
        id: Uuid::new_v4().to_string(),
        owner_id: authenticated.0.user.id.clone(),
        project_id,
        conversation_id,
        execution_id: String::new(),
        kind: "http".into(),
        source: "manual_repeater".into(),
        method: method.to_ascii_uppercase(),
        url: safe_url(url.as_str()),
        status,
        duration_ms,
        truncated,
        sha256: String::new(),
        created_at: now_rfc3339(),
        payload: None,
        provenance: EvidenceProvenance::default(),
        bindings: Vec::new(),
    };
    let payload = EvidencePayload {
        request_headers: redacted_request_headers,
        request_body: request.body,
        response_headers: redacted_response_headers,
        response_body: String::from_utf8_lossy(&response_body).into_owned(),
    };
    let evidence_id = store_evidence(&state, &mut record, payload, provenance).await?;
    Ok(Json(json!({
        "evidence_id": evidence_id,
        "status": status,
        "duration_ms": duration_ms,
        "truncated": truncated,
        "engagement_marker_applied": marker.is_some(),
        "engagement_marker_header": marker.as_ref().map(|m| m.header_name.clone()).unwrap_or_default(),
    })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct EvidenceImportRequest {
    #[serde(default)]
    source: String,
    #[serde(default)]
    method: String,
    url: String,
    #[serde(default)]
    status: i64,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default)]
    request_headers: Value,
    #[serde(default)]
    request_body: String,
    #[serde(default)]
    response_headers: Value,
    #[serde(default)]
    response_body: String,
    #[serde(default)]
    truncated: bool,
    conversation_id: Option<String>,
    project_id: Option<String>,
    #[serde(default)]
    note: String,
}

pub(crate) async fn import_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(request): Json<EvidenceImportRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&authenticated.0, "agent:execute")?;
    let url = reqwest::Url::parse(request.url.trim())
        .map_err(|_| ApiError::BadRequest("仅支持导入有效的 http(s) URL".into()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ApiError::BadRequest("仅支持导入有效的 http(s) URL".into()));
    }
    let method = if request.method.trim().is_empty() {
        "GET"
    } else {
        request.method.trim()
    };
    if method.len() > 16 {
        return Err(ApiError::BadRequest("HTTP 方法无效".into()));
    }
    let source = match request.source.trim() {
        "" | "external_import" => "external_import",
        "browser_extension" | "burp_suite" => request.source.trim(),
        _ => {
            return Err(ApiError::BadRequest(
                "不支持的导入来源（仅允许 browser_extension / burp_suite / external_import）"
                    .into(),
            ));
        }
    };
    if !(0..=999).contains(&request.status) {
        return Err(ApiError::BadRequest("HTTP 状态码无效".into()));
    }
    let (conversation_id, project_id) = resolve_identity(
        &state,
        &authenticated.0,
        request.conversation_id.as_deref(),
        request.project_id.as_deref(),
    )
    .await?;
    let (request_headers, request_redacted) =
        redact_headers(&parse_flexible_headers(&request.request_headers));
    let (response_headers, response_redacted) =
        redact_headers(&parse_flexible_headers(&request.response_headers));
    let mut transforms = Vec::new();
    if request.truncated {
        transforms.push("truncated".into());
    }
    if request_redacted || response_redacted {
        transforms.push("headers_redacted".into());
    }
    let note = request.note.trim().chars().take(2000).collect::<String>();
    let provenance = EvidenceProvenance {
        capture_mode: "external_import".into(),
        importer: source.into(),
        client_truncated: request.truncated,
        headers_redacted: request_redacted || response_redacted,
        body_redacted: false,
        transforms,
        note,
    };
    let mut record = EvidenceRecord {
        id: Uuid::new_v4().to_string(),
        owner_id: authenticated.0.user.id.clone(),
        project_id,
        conversation_id,
        execution_id: String::new(),
        kind: "http".into(),
        source: source.into(),
        method: method.to_ascii_uppercase(),
        url: safe_url(url.as_str()),
        status: request.status,
        duration_ms: request.duration_ms.max(0),
        truncated: request.truncated,
        sha256: String::new(),
        created_at: now_rfc3339(),
        payload: None,
        provenance: EvidenceProvenance::default(),
        bindings: Vec::new(),
    };
    let payload = EvidencePayload {
        request_headers,
        request_body: request.request_body,
        response_headers,
        response_body: request.response_body,
    };
    let evidence_id = store_evidence(&state, &mut record, payload, provenance).await?;
    record.id = evidence_id.clone();
    Ok((
        StatusCode::CREATED,
        Json(json!({ "evidence_id": evidence_id, "record": record })),
    ))
}

#[derive(Debug, Deserialize)]
pub(crate) struct BindRequest {
    vulnerability_id: String,
    role: String,
    #[serde(default)]
    note: String,
}

pub(crate) async fn bind_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(request): Json<BindRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    let record = load_authorized_record(&state, &authenticated.0, &id, false).await?;
    if !matches!(
        request.role.as_str(),
        "baseline" | "proof" | "verification" | "supporting"
    ) {
        return Err(ApiError::BadRequest("证据用途无效".into()));
    }
    if request.note.chars().count() > 2000 {
        return Err(ApiError::BadRequest("证据备注过长".into()));
    }
    let vulnerability = sqlx::query(
        "SELECT COALESCE(project_id, '') AS project_id, COALESCE(conversation_id, '') AS conversation_id, COALESCE(manually_archived, 0) AS archived FROM vulnerabilities WHERE id = ?",
    )
    .bind(request.vulnerability_id.trim())
    .fetch_optional(state.db.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    // BE-013: 绑定前校验漏洞访问权。
    if !state
        .db
        .user_can_access_vulnerability(
            &authenticated.0.user.id,
            authenticated.0.scope_for("vulnerability:write"),
            request.vulnerability_id.trim(),
        )
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    let vuln_project: String = vulnerability.get("project_id");
    let vuln_conversation: String = vulnerability.get("conversation_id");
    let archived = vulnerability.get::<i64, _>("archived") != 0;
    if record.kind != "http"
        || archived
        || (record.source == "web_fetch" && request.role != "supporting")
        || !((!record.project_id.is_empty() && record.project_id == vuln_project)
            || (!record.conversation_id.is_empty() && record.conversation_id == vuln_conversation))
    {
        return Err(ApiError::Conflict(
            "仅可关联同项目或同对话的 HTTP 证据，归档漏洞只读".into(),
        ));
    }
    sqlx::query(
        r#"
        INSERT INTO operation_evidence_bindings (evidence_id, vulnerability_id, role, note)
        VALUES (?, ?, ?, ?)
        ON CONFLICT(evidence_id, vulnerability_id, role)
        DO UPDATE SET note = excluded.note
        "#,
    )
    .bind(&record.id)
    .bind(request.vulnerability_id.trim())
    .bind(&request.role)
    .bind(request.note.trim())
    .execute(state.db.pool())
    .await?;
    Ok(Json(json!({ "success": true })))
}

#[derive(Debug, Deserialize)]
pub(crate) struct UnbindQuery {
    vulnerability_id: String,
    role: Option<String>,
}

/// 解除证据绑定（增强第三批）：只删绑定关系，不删证据记录本身。
/// role 缺省时解除该证据与该漏洞的全部角色绑定；无绑定记录返回 404，
/// 不假装解除成功。
pub(crate) async fn unbind_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<UnbindQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    let record = load_authorized_record(&state, &authenticated.0, &id, false).await?;
    let vulnerability_id = query.vulnerability_id.trim();
    if vulnerability_id.is_empty() {
        return Err(ApiError::BadRequest("vulnerability_id 不能为空".into()));
    }
    // BE-013: 解绑前校验漏洞访问权。
    if !state
        .db
        .user_can_access_vulnerability(
            &authenticated.0.user.id,
            authenticated.0.scope_for("vulnerability:write"),
            vulnerability_id,
        )
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    let role = query.role.unwrap_or_default();
    let role = role.trim();
    if !role.is_empty()
        && !matches!(role, "baseline" | "proof" | "verification" | "supporting")
    {
        return Err(ApiError::BadRequest("证据用途无效".into()));
    }
    let result = if role.is_empty() {
        sqlx::query(
            "DELETE FROM operation_evidence_bindings WHERE evidence_id = ? AND vulnerability_id = ?",
        )
        .bind(&record.id)
        .bind(vulnerability_id)
        .execute(state.db.pool())
        .await?
    } else {
        sqlx::query(
            "DELETE FROM operation_evidence_bindings WHERE evidence_id = ? AND vulnerability_id = ? AND role = ?",
        )
        .bind(&record.id)
        .bind(vulnerability_id)
        .bind(role)
        .execute(state.db.pool())
        .await?
    };
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("该证据未绑定此漏洞".into()));
    }
    Ok(Json(json!({ "success": true, "removed": result.rows_affected() })))
}

pub(crate) async fn execute_http_tool(
    state: &AppState,
    session: crate::auth::Session,
    name: &str,
    arguments: &Value,
) -> Result<Value, ApiError> {
    match name {
        "http_request" => {
            let request: EvidenceRequest = serde_json::from_value(arguments.clone())
                .map_err(|error| ApiError::BadRequest(format!("invalid arguments: {error}")))?;
            let Json(value) =
                send_request(State(state.clone()), Authenticated(session), Json(request)).await?;
            Ok(value)
        }
        "web_fetch" => web_fetch_tool(state, session, arguments).await,
        "read_http_evidence" => {
            require(&session, "agent:execute")?;
            let id = arguments
                .get("evidence_id")
                .or_else(|| arguments.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("evidence_id is required".into()))?;
            let record = load_authorized_record(state, &session, id, true).await?;
            let payload = record.payload.clone();
            let request_text = payload
                .as_ref()
                .map(|payload| payload.request_body.clone())
                .unwrap_or_default();
            let response_text = payload
                .as_ref()
                .map(|payload| payload.response_body.clone())
                .unwrap_or_default();
            Ok(json!({
                "record": record,
                "request_text": request_text,
                "response_text": response_text,
            }))
        }
        "bind_http_evidence" => {
            require(&session, "agent:execute")?;
            let id = arguments
                .get("evidence_id")
                .or_else(|| arguments.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("evidence_id is required".into()))?;
            let request = BindRequest {
                vulnerability_id: arguments
                    .get("vulnerability_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                role: arguments
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("proof")
                    .trim()
                    .to_owned(),
                note: arguments
                    .get("note")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(2000)
                    .collect(),
            };
            if request.vulnerability_id.is_empty() {
                return Err(ApiError::BadRequest("vulnerability_id is required".into()));
            }
            let Json(value) = bind_evidence(
                State(state.clone()),
                Authenticated(session),
                Path(id.to_owned()),
                Json(request),
            )
            .await?;
            Ok(value)
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported HTTP tool: {name}"
        ))),
    }
}

async fn web_fetch_tool(
    state: &AppState,
    session: crate::auth::Session,
    arguments: &Value,
) -> Result<Value, ApiError> {
    require(&session, "agent:execute")?;
    let config = operations_config(state);
    if !config.fetch_enabled {
        return Err(ApiError::Forbidden(
            "web_fetch is disabled; enable operations.fetch_enabled first".into(),
        ));
    }
    let url_text = arguments
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("url is required".into()))?;
    let url =
        reqwest::Url::parse(url_text).map_err(|_| ApiError::BadRequest("invalid url".into()))?;
    let conversation_arg = arguments
        .get("conversationId")
        .or_else(|| arguments.get("conversation_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let project_arg = arguments
        .get("projectId")
        .or_else(|| arguments.get("project_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (conversation_id, project_id) = resolve_identity(
        state,
        &session,
        Some(&conversation_arg),
        Some(&project_arg),
    )
    .await?;
    let marker = engagement_marker_gate(state, &project_id, &url).await?;
    let noise_profile =
        crate::noise_governor::resolve_profile(state, &conversation_id, &project_id).await;
    let request_host = url.host_str().unwrap_or_default().to_owned();
    let _noise_permit = state
        .noise_governor
        .acquire(&request_host, &noise_profile)
        .await;
    let timeout = arguments
        .get("timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 120);
    let started = Instant::now();
    // BE-001: 逐跳校验重定向目标（含私网/元数据地址），最多 5 跳。
    let mut current_url = url.clone();
    let mut hops = 0u32;
    let response = loop {
        // 重定向每一跳都复核 engagement 范围，标记不跟随到范围外。
        let hop_marker = engagement_marker_gate(state, &project_id, &current_url).await?;
        let pinned = validate_target(&current_url, false).await?;
        let client = pinned_client(
            &current_url,
            &pinned,
            Duration::from_secs(timeout),
            false,
        )?;
        let mut request_builder = client.get(current_url.clone()).header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (compatible; CyberStrikeAI/1.0)",
        );
        if let Some(hop_marker) = &hop_marker {
            request_builder =
                request_builder.header(&hop_marker.header_name, &hop_marker.marker_value);
        }
        let resp = request_builder
            .send()
            .await
            .map_err(|error| ApiError::BadGateway(format!("web fetch failed: {error}")))?;
        if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(location) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
        {
            let next = current_url
                .join(location)
                .map_err(|_| ApiError::BadGateway("重定向地址无效".into()))?;
            // 下一跳在循环顶部重新 validate_target；跳数由 URL 链长度限制
            if current_url.as_str() == next.as_str() {
                break resp;
            }
            hops += 1;
            if hops > 5 {
                return Err(ApiError::BadGateway("重定向次数过多".into()));
            }
            current_url = next;
            continue;
        }
        break resp;
    };
    let status = response.status().as_u16() as i64;
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    state
        .noise_governor
        .observe_response(&request_host, status as u16, &retry_after)
        .await;
    let response_headers = headers_to_map(response.headers());
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let max_bytes = config.max_body_bytes as usize;
    let mut body = Vec::new();
    let mut truncated = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| ApiError::BadGateway(format!("failed to read response: {error}")))?;
        let remaining = max_bytes.saturating_sub(body.len());
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
        if body.len() >= max_bytes {
            truncated = true;
            break;
        }
    }
    let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let (redacted_headers, headers_redacted) = redact_headers(&response_headers);
    let mut transforms = Vec::new();
    if truncated {
        transforms.push("truncated".into());
    }
    if headers_redacted {
        transforms.push("headers_redacted".into());
    }
    if marker.is_some() {
        transforms.push("engagement_marker".into());
    }
    let provenance = EvidenceProvenance {
        capture_mode: "web_fetch".into(),
        importer: String::new(),
        client_truncated: false,
        headers_redacted,
        body_redacted: false,
        transforms,
        note: String::new(),
    };
    let mut record = EvidenceRecord {
        id: Uuid::new_v4().to_string(),
        owner_id: session.user.id.clone(),
        project_id: project_id.clone(),
        conversation_id: conversation_id.clone(),
        execution_id: String::new(),
        kind: "http".into(),
        source: "web_fetch".into(),
        method: "GET".into(),
        url: safe_url(current_url.as_str()),
        status,
        duration_ms,
        truncated,
        sha256: String::new(),
        created_at: now_rfc3339(),
        payload: None,
        provenance: EvidenceProvenance::default(),
        bindings: Vec::new(),
    };
    let content = String::from_utf8_lossy(&body).into_owned();
    let mut fetch_request_headers = BTreeMap::new();
    if let Some(marker) = &marker {
        fetch_request_headers.insert(
            marker.header_name.clone(),
            vec![marker.marker_value.clone()],
        );
    }
    let payload = EvidencePayload {
        request_headers: fetch_request_headers,
        request_body: String::new(),
        response_headers: redacted_headers,
        response_body: content.clone(),
    };
    let evidence_id = store_evidence(state, &mut record, payload, provenance).await?;
    Ok(json!({
        "evidence_id": evidence_id,
        "url": record.url,
        "status": status,
        "content_type": content_type,
        "duration_ms": duration_ms,
        "truncated": truncated,
        "sha256": record.sha256,
        "content": content,
        "engagement_marker_applied": marker.is_some(),
        "engagement_marker_header": marker.as_ref().map(|m| m.header_name.clone()).unwrap_or_default(),
    }))
}

pub async fn delete_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:delete")?;
    let record = load_authorized_record(&state, &authenticated.0, &id, false).await?;
    let bindings: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operation_evidence_bindings WHERE evidence_id = ?",
    )
    .bind(&record.id)
    .fetch_one(state.db.pool())
    .await?;
    if bindings > 0 {
        return Err(ApiError::Conflict("已绑定漏洞的证据不能清理".into()));
    }
    sqlx::query("DELETE FROM operation_evidence WHERE id = ?")
        .bind(&record.id)
        .execute(state.db.pool())
        .await?;
    Ok(Json(json!({ "success": true })))
}

#[derive(Debug, Deserialize)]
pub struct ReviewQuery {
    conversation_id: Option<String>,
    limit: Option<i64>,
}

pub async fn review_timeline(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ReviewQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let conversation_id = query.conversation_id.unwrap_or_default().trim().to_owned();
    if conversation_id.is_empty() {
        return Err(ApiError::BadRequest("请提供 conversation_id".into()));
    }
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let limit = query.limit.unwrap_or(100).clamp(1, 300);
    let mut events = Vec::new();
    let mut summary = json!({
        "tool_executions": 0,
        "running_tools": 0,
        "blocked_tools": 0,
        "failed_tools": 0,
        "hitl_total": 0,
        "hitl_pending": 0,
        "hitl_rejected": 0,
        "http_evidence_count": 0,
        "vulnerabilities_count": 0,
        "all_stopped": true,
    });

    let rows = sqlx::query(
        "SELECT id, tool_name, status, COALESCE(error, '') AS error, start_time, COALESCE(duration_ms, 0) AS duration_ms FROM tool_executions WHERE conversation_id = ? ORDER BY start_time DESC LIMIT ?",
    )
    .bind(&conversation_id)
    .bind(limit)
    .fetch_all(state.db.pool())
    .await?;
    let mut running = 0_i64;
    let mut blocked = 0_i64;
    let mut failed = 0_i64;
    for row in &rows {
        let status: String = row.get("status");
        if status == "running" {
            running += 1;
        } else if status == "blocked" {
            blocked += 1;
        } else if status == "failed" {
            failed += 1;
        }
        let duration: i64 = row.get("duration_ms");
        let error: String = row.get("error");
        events.push(json!({
            "id": format!("exec:{}", row.get::<String, _>("id")),
            "category": "tool_execution",
            "timestamp": row.get::<String, _>("start_time"),
            "title": row.get::<String, _>("tool_name"),
            "status": status,
            "summary": if error.is_empty() && duration > 0 { format!("{duration} ms") } else { error },
            "detail": { "execution_id": row.get::<String, _>("id"), "duration_ms": duration },
        }));
    }
    let tool_total = rows.len() as i64;

    let rows = sqlx::query(
        "SELECT id, tool_name, mode, status, COALESCE(decision, '') AS decision, COALESCE(decision_comment, '') AS decision_comment, created_at FROM hitl_interrupts WHERE conversation_id = ? ORDER BY created_at DESC LIMIT ?",
    )
    .bind(&conversation_id)
    .bind(limit)
    .fetch_all(state.db.pool())
    .await?;
    let mut pending = 0_i64;
    let mut rejected = 0_i64;
    for row in &rows {
        let status: String = row.get("status");
        let decision: String = row.get("decision");
        if status == "pending" {
            pending += 1;
        }
        if matches!(decision.as_str(), "reject" | "deny") || status == "rejected" {
            rejected += 1;
        }
        events.push(json!({
            "id": format!("hitl:{}", row.get::<String, _>("id")),
            "category": "hitl_approval",
            "timestamp": row.get::<String, _>("created_at"),
            "title": row.get::<String, _>("tool_name"),
            "status": status,
            "summary": format!("{} {}", decision, row.get::<String, _>("decision_comment")).trim(),
            "detail": { "mode": row.get::<String, _>("mode"), "decision": decision },
        }));
    }
    let hitl_total = rows.len() as i64;

    let rows = sqlx::query(
        "SELECT id, method, url, status, created_at FROM operation_evidence WHERE conversation_id = ? ORDER BY created_at DESC LIMIT ?",
    )
    .bind(&conversation_id)
    .bind(limit)
    .fetch_all(state.db.pool())
    .await?;
    for row in &rows {
        events.push(json!({
            "id": format!("evidence:{}", row.get::<String, _>("id")),
            "category": "http_evidence",
            "timestamp": row.get::<String, _>("created_at"),
            "title": format!("{} {}", row.get::<String, _>("method"), row.get::<String, _>("url")),
            "status": row.get::<i64, _>("status").to_string(),
            "summary": "HTTP evidence",
            "detail": { "evidence_id": row.get::<String, _>("id") },
        }));
    }
    let evidence_count = rows.len() as i64;

    let rows = sqlx::query(
        "SELECT id, title, severity, status, created_at FROM vulnerabilities WHERE conversation_id = ? ORDER BY created_at DESC LIMIT ?",
    )
    .bind(&conversation_id)
    .bind(limit)
    .fetch_all(state.db.pool())
    .await?;
    for row in &rows {
        events.push(json!({
            "id": format!("vuln:{}", row.get::<String, _>("id")),
            "category": "vulnerability",
            "timestamp": row.get::<String, _>("created_at"),
            "title": row.get::<String, _>("title"),
            "status": row.get::<String, _>("status"),
            "summary": row.get::<String, _>("severity"),
            "detail": { "vulnerability_id": row.get::<String, _>("id") },
        }));
    }
    let vulnerability_count = rows.len() as i64;
    events.sort_by(|left, right| {
        right
            .get("timestamp")
            .and_then(Value::as_str)
            .cmp(&left.get("timestamp").and_then(Value::as_str))
    });
    events.truncate(limit as usize);
    if let Some(object) = summary.as_object_mut() {
        object.insert("tool_executions".into(), json!(tool_total));
        object.insert("running_tools".into(), json!(running));
        object.insert("blocked_tools".into(), json!(blocked));
        object.insert("failed_tools".into(), json!(failed));
        object.insert("hitl_total".into(), json!(hitl_total));
        object.insert("hitl_pending".into(), json!(pending));
        object.insert("hitl_rejected".into(), json!(rejected));
        object.insert("http_evidence_count".into(), json!(evidence_count));
        object.insert("vulnerabilities_count".into(), json!(vulnerability_count));
        object.insert("all_stopped".into(), json!(running == 0 && pending == 0));
    }
    Ok(Json(json!({ "summary": summary, "events": events })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_target_validation_blocks_ipv6_and_embedded_ipv4() {
        for target in [
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost.:8080/",
            "http://127.1/",
            "http://100.64.0.1/",
            "http://198.18.0.1/",
        ] {
            let url = reqwest::Url::parse(target).expect("test URL");
            assert!(
                validate_target(&url, false).await.is_err(),
                "{target} should be rejected"
            );
        }
        let loopback = reqwest::Url::parse("http://[::1]:8080/").expect("test URL");
        assert!(validate_target(&loopback, true).await.is_ok());
        // BE-001: DNS 解析失败 fail-closed（.invalid 保留域名）
        let unresolvable =
            reqwest::Url::parse("http://nonexistent.invalid/").expect("test URL");
        assert!(validate_target(&unresolvable, false).await.is_err());
        // BE-001: 元数据地址拒绝
        let metadata =
            reqwest::Url::parse("http://169.254.169.254/latest/meta-data/").expect("test URL");
        assert!(validate_target(&metadata, false).await.is_err());
    }
}
