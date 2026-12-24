use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Form, FromRequestParts, Path, Query, Request, State};
use axum::http::header::{
    ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, LOCATION, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, patch, post};
use axum::{Json, Router};
use base64::Engine;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use url::Url;
use uuid::Uuid;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated};

const MANIFEST_SCHEMA: &str = include_str!("../assets/plugins/manifest-v1.json");
const PLAN_SCHEMA: &str = include_str!("../assets/plugins/install-plan-v1.json");
const ARTEX_MANIFEST: &str = include_str!("../assets/plugins/artex.yaml");
const SENTINEL_MANIFEST: &str = include_str!("../assets/plugins/sentinel.yaml");
const MAX_DOCUMENT_BYTES: usize = 128 * 1024;
const MAX_INSTALL_LOG_LINES: usize = 2000;
const MAX_SNAPSHOT_BYTES: u64 = 1 << 30;
const MAX_SNAPSHOT_FILES: usize = 12_000;
const PLUGIN_LEASE_SECONDS: i64 = 30;

struct RunningProcess {
    child: Child,
    ready_token: Option<String>,
}

pub struct PluginRuntimeState {
    wake: tokio::sync::Notify,
    owner: String,
    active: AtomicBool,
    processes: tokio::sync::Mutex<HashMap<String, RunningProcess>>,
}

impl Default for PluginRuntimeState {
    fn default() -> Self {
        Self {
            wake: tokio::sync::Notify::new(),
            owner: Uuid::new_v4().to_string(),
            active: AtomicBool::new(false),
            processes: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
}

fn plugin_log_regex() -> &'static regex::Regex {
    static SENSITIVE: OnceLock<regex::Regex> = OnceLock::new();
    SENSITIVE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(bearer\s+|(?:authorization|api[_-]?key|token|password|secret|cookie)["']?\s*[:=]\s*["']?(?:bearer\s+)?)[^\s,;"']+"#,
        )
        .expect("valid plugin log redaction regex")
    })
}

fn plugin_uri_credentials_regex() -> &'static regex::Regex {
    static URI_CREDENTIALS: OnceLock<regex::Regex> = OnceLock::new();
    URI_CREDENTIALS.get_or_init(|| {
        regex::Regex::new(r"(://)[^\s/@]+:[^\s/@]+@").expect("valid plugin URI credential regex")
    })
}

fn sanitize_plugin_log(line: &str) -> String {
    let sanitized = plugin_log_regex().replace_all(line, "${1}[redacted]");
    let sanitized = plugin_uri_credentials_regex().replace_all(&sanitized, "${1}[redacted]@");
    sanitized
        .chars()
        .filter(|character| (*character >= ' ' || *character == '\t') && *character != '\u{7f}')
        .collect()
}

fn plugin_lease_expiry() -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(PLUGIN_LEASE_SECONDS))
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

async fn acquire_plugin_lease(state: &AppState) -> Result<bool, DatabaseError> {
    let now = sqlite_time_now();
    let expires = plugin_lease_expiry();
    let result = sqlx::query(
        "INSERT INTO plugin_runtime_leases (id, owner, expires_at) VALUES (1, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET owner = excluded.owner, expires_at = excluded.expires_at \
         WHERE plugin_runtime_leases.owner = excluded.owner \
            OR plugin_runtime_leases.expires_at <= ?",
    )
    .bind(&state.plugin_runtime.owner)
    .bind(&expires)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(result.rows_affected() == 1)
}

async fn ensure_plugin_lease(state: &AppState) -> Result<bool, ApiError> {
    if !acquire_plugin_lease(state).await? {
        return Err(ApiError::ServiceUnavailable(
            "plugin_runtime_unavailable".into(),
        ));
    }
    Ok(state.plugin_runtime.active.load(Ordering::SeqCst))
}

async fn release_plugin_lease(state: &AppState) {
    let _ = sqlx::query("DELETE FROM plugin_runtime_leases WHERE owner = ?")
        .bind(&state.plugin_runtime.owner)
        .execute(state.db.pool())
        .await;
}

pub async fn start_runtime(state: AppState) -> Result<(), String> {
    if state.plugin_runtime.active.load(Ordering::SeqCst) {
        return Ok(());
    }
    if !acquire_plugin_lease(&state)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("plugin_runtime_unavailable".into());
    }
    state.plugin_runtime.active.store(true, Ordering::SeqCst);
    reconcile_plugin_runtime(&state, true).await;
    tokio::spawn(plugin_runtime_loop(state));
    Ok(())
}

pub async fn stop_runtime(state: &AppState) {
    state.plugin_runtime.active.store(false, Ordering::SeqCst);
    release_plugin_lease(state).await;
    state.plugin_runtime.wake.notify_waiters();
}

async fn plugin_runtime_loop(state: AppState) {
    let mut poll = tokio::time::interval(Duration::from_millis(350));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll.tick().await;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    heartbeat.tick().await;
    let mut observe = tokio::time::interval(Duration::from_secs(10));
    observe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    observe.tick().await;
    loop {
        if !state.plugin_runtime.active.load(Ordering::SeqCst) {
            break;
        }
        tokio::select! {
            _ = poll.tick() => {
                while state.plugin_runtime.active.load(Ordering::SeqCst) {
                    let next = sqlx::query_scalar::<_, String>(
                        "SELECT id FROM plugin_operations WHERE status = 'queued' ORDER BY created_at, id LIMIT 1",
                    )
                    .fetch_optional(state.db.pool())
                    .await
                    .ok()
                    .flatten();
                    let Some(operation_id) = next else {
                        break;
                    };
                    execute_operation(state.clone(), operation_id).await;
                }
            }
            _ = heartbeat.tick() => {
                match acquire_plugin_lease(&state).await {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        state.plugin_runtime.active.store(false, Ordering::SeqCst);
                        break;
                    }
                }
            }
            _ = observe.tick() => {
                observe_plugin_runtime(&state).await;
            }
            _ = state.plugin_runtime.wake.notified() => {}
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn required_text(value: &Value, key: &str) -> Result<String, ApiError> {
    let result = text(value, key);
    if result.is_empty() {
        Err(ApiError::BadRequest(format!("{key} is required")))
    } else {
        Ok(result)
    }
}

fn host_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

fn host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn builtin_catalog() -> Vec<Value> {
    vec![
        json!({
            "id": "full-chain-sentinel",
            "title": "全链哨兵 (Full-Chain-Sentinel)",
            "repository": "https://github.com/zgsfsec/Full-Chain-Sentinel-System",
            "revision": "",
            "summary": "知攻善防实验室出品的渗透测试 Agent 平台，支持复用 CSAI 模型设置。",
            "availability": "plan_available",
            "builtin": true
        }),
        json!({
            "id": "artex",
            "title": "ARTEX",
            "repository": "https://github.com/RuoJi6/ARTEX",
            "revision": "",
            "summary": "AI 自主渗透测试平台（Go 后端 + Next.js 前端 + PostgreSQL），支持复用 CSAI 模型通道。",
            "availability": "plan_available",
            "builtin": true
        }),
    ]
}

fn builtin_manifest(id: &str) -> Option<&'static str> {
    match id {
        "artex" => Some(ARTEX_MANIFEST),
        "full-chain-sentinel" => Some(SENTINEL_MANIFEST),
        _ => None,
    }
}

fn normalize_github_repository(input: &str) -> Result<String, ApiError> {
    let trimmed = input.trim().trim_end_matches('/').trim_end_matches(".git");
    let parsed = Url::parse(trimmed)
        .map_err(|_| ApiError::UnprocessableEntity("plugin_invalid_source".into()))?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("github.com") {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_source".into(),
        ));
    }
    let segments = parsed
        .path_segments()
        .ok_or_else(|| ApiError::UnprocessableEntity("plugin_invalid_source".into()))?
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    if segments.len() != 2 {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_source".into(),
        ));
    }
    Ok(format!(
        "https://github.com/{}/{}",
        segments[0], segments[1]
    ))
}

fn github_owner_repo(repository: &str) -> Result<(String, String), ApiError> {
    let normalized = normalize_github_repository(repository)?;
    let segments = normalized.rsplit('/').take(2).collect::<Vec<_>>();
    Ok((segments[1].to_owned(), segments[0].to_owned()))
}

fn parse_document(value: &Value) -> Result<Value, ApiError> {
    match value {
        Value::String(raw) => {
            if raw.len() > MAX_DOCUMENT_BYTES {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_invalid_manifest".into(),
                ));
            }
            let parsed: Value = serde_yaml::from_str(raw)
                .map_err(|_| ApiError::UnprocessableEntity("plugin_invalid_manifest".into()))?;
            if !parsed.is_object() {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_invalid_manifest".into(),
                ));
            }
            Ok(parsed)
        }
        Value::Object(_) => Ok(value.clone()),
        _ => Err(ApiError::UnprocessableEntity(
            "plugin_invalid_manifest".into(),
        )),
    }
}

fn validate_manifest(value: &Value) -> Result<(Value, String), ApiError> {
    if serde_json::to_vec(value).map_or(true, |raw| raw.len() > MAX_DOCUMENT_BYTES) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_manifest".into(),
        ));
    }
    let schema: Value = serde_json::from_str(MANIFEST_SCHEMA)
        .map_err(|_| ApiError::Internal("plugin manifest schema is invalid".into()))?;
    let validator = jsonschema::validator_for(&schema)
        .map_err(|_| ApiError::Internal("plugin manifest schema is invalid".into()))?;
    if !validator.is_valid(value) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_manifest".into(),
        ));
    }
    let canonical = serde_json::to_vec(value)
        .map_err(|_| ApiError::UnprocessableEntity("plugin_invalid_manifest".into()))?;
    let digest = sha256_hex(&canonical);
    Ok((value.clone(), digest))
}

fn validate_plan(value: &Value) -> Result<(Value, String), ApiError> {
    let schema: Value = serde_json::from_str(PLAN_SCHEMA)
        .map_err(|_| ApiError::Internal("plugin plan schema is invalid".into()))?;
    let validator = jsonschema::validator_for(&schema)
        .map_err(|_| ApiError::Internal("plugin plan schema is invalid".into()))?;
    if !validator.is_valid(value) {
        return Err(ApiError::Conflict("plugin_plan_stale".into()));
    }
    let canonical =
        serde_json::to_vec(value).map_err(|_| ApiError::Conflict("plugin_plan_stale".into()))?;
    Ok((value.clone(), sha256_hex(&canonical)))
}

fn manifest_metadata(manifest: &Value) -> (String, String, String, String, String) {
    let metadata = manifest
        .get("metadata")
        .cloned()
        .unwrap_or_else(|| json!({}));
    (
        text(&metadata, "id"),
        text(&metadata, "title"),
        text(&metadata, "version"),
        text(&metadata, "repository"),
        text(&metadata, "summary"),
    )
}

fn config_document_json(state: &AppState) -> Value {
    state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_json::to_value(&*document).ok())
        .unwrap_or_else(|| json!({}))
}

fn plugin_root(state: &AppState) -> PathBuf {
    let document = config_document_json(state);
    let configured = document
        .pointer("/plugins/directory")
        .and_then(Value::as_str)
        .unwrap_or("data/plugins");
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else if let Some(config_path) = state.config_path.as_ref() {
        config_path
            .parent()
            .unwrap_or_else(|| FsPath::new("."))
            .join(path)
    } else {
        path
    }
}

fn channel_options(state: &AppState) -> (String, Vec<Value>) {
    let document = config_document_json(state);
    let mut options = Vec::new();
    let default_channel = document
        .pointer("/ai/default_channel")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if let Some(channels) = document.pointer("/ai/channels").and_then(Value::as_object) {
        let mut ids = channels.keys().cloned().collect::<Vec<_>>();
        ids.sort();
        for id in ids {
            let channel = &channels[&id];
            let base_url = text(channel, "base_url");
            let model = text(channel, "model");
            if base_url.is_empty() || model.is_empty() {
                continue;
            }
            let provider = {
                let configured = text(channel, "provider");
                if configured.is_empty() {
                    "openai".into()
                } else {
                    configured
                }
            };
            options.push(json!({
                "id": id,
                "name": if text(channel, "name").is_empty() { id.clone() } else { text(channel, "name") },
                "provider": provider,
                "protocol": protocol_for_provider(&provider),
                "model": model,
                "is_default": id == default_channel,
            }));
        }
    }
    if options.is_empty() {
        let openai = document.get("openai").cloned().unwrap_or_else(|| json!({}));
        let base_url = text(&openai, "base_url");
        let model = text(&openai, "model");
        if !base_url.is_empty() && !model.is_empty() {
            let provider = {
                let configured = text(&openai, "provider");
                if configured.is_empty() {
                    "openai".into()
                } else {
                    configured
                }
            };
            options.push(json!({
                "id": "default",
                "name": "Default",
                "provider": provider,
                "protocol": protocol_for_provider(&provider),
                "model": model,
                "is_default": true,
            }));
            return ("default".into(), options);
        }
    }
    (default_channel, options)
}

fn protocol_for_provider(provider: &str) -> &'static str {
    if provider.to_ascii_lowercase().contains("anthropic") {
        "anthropic_messages"
    } else {
        "openai_chat"
    }
}

pub async fn require_permission(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if request.uri().path().starts_with("/api/plugins/gateway/")
        || request.uri().path().starts_with("/api/plugins/embed/")
        || request.uri().path().starts_with("/api/plugins/proxy/")
    {
        return Ok(next.run(request).await);
    }
    let permission = match request.method().as_str() {
        "GET" | "HEAD" => "plugins:read",
        _ => "plugins:manage",
    };
    let (mut parts, body) = request.into_parts();
    let authenticated = Authenticated::from_request_parts(&mut parts, &state).await?;
    if !authenticated.0.has_permission(permission) {
        return Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )));
    }
    Ok(next.run(Request::from_parts(parts, body)).await)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/plugins/catalog", get(list_catalog).post(save_catalog))
        .route(
            "/api/plugins/catalog/{id}",
            axum::routing::delete(delete_catalog),
        )
        .route("/api/plugins/catalog/restore", post(restore_catalog))
        .route("/api/plugins/schemas/{name}", get(get_schema))
        .route("/api/plugins/llm/channels", get(list_llm_channels))
        .route(
            "/api/plugins/installs",
            get(list_installs).post(install_plugin),
        )
        .route("/api/plugins/installs/{id}", get(get_install))
        .route(
            "/api/plugins/installs/{id}/operations",
            post(plugin_operation),
        )
        .route("/api/plugins/operations/{id}", get(get_operation))
        .route("/api/plugins/installs/{id}/logs", get(read_logs))
        .route(
            "/api/plugins/installs/{id}/embed-sessions",
            post(embed_session),
        )
        .route("/api/plugins/installs/{id}/llm", patch(patch_llm))
        .route("/api/plugins/imports/inspect", post(inspect_repository))
        .route("/api/plugins/install-plans", post(create_plan))
        .route("/api/plugins/install-plans/{id}", get(get_plan))
        .route("/api/plugins/runtime/probes", get(probes))
        .route("/api/plugins/gateway/{install_id}", any(gateway_proxy_root))
        .route(
            "/api/plugins/gateway/{install_id}/{*path}",
            any(gateway_proxy),
        )
        .route("/api/plugins/embed/{ticket}", post(exchange_embed_ticket))
        .route("/api/plugins/proxy/{install_id}", any(proxy_root))
        .route(
            "/api/plugins/proxy/{install_id}/{*path}",
            any(proxy_request),
        )
}

async fn list_catalog(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, title, repository, revision, summary, manifest_json, source, created_at, updated_at FROM plugin_catalog_entries ORDER BY updated_at DESC, id ASC",
    )
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut by_id = HashMap::new();
    let mut hidden_builtins = 0;
    for row in rows {
        let id = row.get::<String, _>("id");
        let source = row.get::<String, _>("source");
        if source == "builtin_hidden" && builtin_manifest(&id).is_some() {
            hidden_builtins += 1;
        }
        by_id.insert(id, row);
    }
    let mut items = Vec::new();
    let mut seen = HashMap::new();
    for entry in builtin_catalog() {
        let id = entry["id"].as_str().unwrap_or_default().to_owned();
        seen.insert(id.clone(), true);
        if let Some(row) = by_id.get(&id) {
            if row.get::<String, _>("source") == "builtin_hidden" {
                continue;
            }
            let manifest_json = row.get::<String, _>("manifest_json");
            items.push(json!({
                "id": id,
                "title": row.get::<String, _>("title"),
                "repository": row.get::<String, _>("repository"),
                "revision": row.get::<String, _>("revision"),
                "summary": row.get::<String, _>("summary"),
                "availability": if manifest_json.trim().is_empty() { "inspection_only" } else { "plan_available" },
                "builtin": false,
            }));
        } else {
            items.push(entry);
        }
    }
    for (id, row) in by_id {
        if seen.contains_key(&id) || row.get::<String, _>("source") != "custom" {
            continue;
        }
        let manifest_json = row.get::<String, _>("manifest_json");
        items.push(json!({
            "id": id,
            "title": row.get::<String, _>("title"),
            "repository": row.get::<String, _>("repository"),
            "revision": row.get::<String, _>("revision"),
            "summary": row.get::<String, _>("summary"),
            "availability": if manifest_json.trim().is_empty() { "inspection_only" } else { "plan_available" },
            "builtin": false,
        }));
    }
    Ok(Json(json!({
        "items": items,
        "hidden_builtins": hidden_builtins,
    })))
}

async fn save_catalog(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut id = text(&payload, "id");
    let mut title = text(&payload, "title");
    let mut repository = text(&payload, "repository");
    let revision = text(&payload, "revision");
    let mut summary = text(&payload, "summary");
    let manifest_raw = payload.get("manifest").cloned().unwrap_or(Value::Null);
    let manifest_json = if manifest_raw.is_null() || manifest_raw.as_str() == Some("") {
        String::new()
    } else {
        let parsed = parse_document(&manifest_raw)?;
        let (canonical, _) = validate_manifest(&parsed)?;
        let (manifest_id, manifest_title, _, manifest_repo, manifest_summary) =
            manifest_metadata(&canonical);
        if id.is_empty() {
            id = manifest_id;
        } else if id != manifest_id {
            return Err(ApiError::UnprocessableEntity(
                "plugin_invalid_manifest".into(),
            ));
        }
        if title.is_empty() {
            title = manifest_title;
        }
        if repository.is_empty() {
            repository = manifest_repo.clone();
        }
        if summary.is_empty() {
            summary = manifest_summary;
        }
        if normalize_github_repository(&repository)? != normalize_github_repository(&manifest_repo)?
        {
            return Err(ApiError::Conflict("plugin_manifest_source_mismatch".into()));
        }
        serde_json::to_string(&canonical).unwrap_or_default()
    };
    if !valid_plugin_id(&id) || title.is_empty() || title.len() > 100 || summary.len() > 500 {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_request".into(),
        ));
    }
    repository = normalize_github_repository(&repository)?;
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO plugin_catalog_entries (id, title, repository, revision, summary, manifest_json, source, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, 'custom', ?, ?) ON CONFLICT(id) DO UPDATE SET title=excluded.title, repository=excluded.repository, revision=excluded.revision, summary=excluded.summary, manifest_json=excluded.manifest_json, source='custom', updated_at=excluded.updated_at",
    )
    .bind(&id)
    .bind(&title)
    .bind(&repository)
    .bind(&revision)
    .bind(&summary)
    .bind(&manifest_json)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "item": {
            "id": id,
            "title": title,
            "repository": repository,
            "revision": revision,
            "summary": summary,
            "availability": if manifest_json.is_empty() { "inspection_only" } else { "plan_available" },
            "builtin": false,
        }
    })))
}

fn valid_plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some('a'..='z'))
        && (2..=48).contains(&id.len())
        && chars.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
}

async fn delete_catalog(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !valid_plugin_id(&id) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_request".into(),
        ));
    }
    if builtin_manifest(&id).is_some() {
        let now = sqlite_time_now();
        sqlx::query(
            "INSERT INTO plugin_catalog_entries (id, title, repository, revision, summary, manifest_json, source, created_at, updated_at) VALUES (?, ?, '', '', '', '', 'builtin_hidden', ?, ?) ON CONFLICT(id) DO UPDATE SET source='builtin_hidden', updated_at=excluded.updated_at",
        )
        .bind(&id)
        .bind(&id)
        .bind(&now)
        .bind(&now)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    } else {
        let result = sqlx::query("DELETE FROM plugin_catalog_entries WHERE id = ?")
            .bind(&id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        if result.rows_affected() == 0 {
            return Err(ApiError::NotFound("plugin_record_not_found".into()));
        }
    }
    Ok(Json(json!({"deleted": id})))
}

async fn restore_catalog(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let result = sqlx::query("DELETE FROM plugin_catalog_entries WHERE source = 'builtin_hidden'")
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({"restored": result.rows_affected()})))
}

async fn get_schema(Path(name): Path<String>) -> Result<Response, ApiError> {
    let raw = match name.as_str() {
        "manifest-v1" => MANIFEST_SCHEMA,
        "install-plan-v1" => PLAN_SCHEMA,
        _ => return Err(ApiError::NotFound("plugin_schema_not_found".into())),
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/schema+json")
        .body(Body::from(raw.to_owned()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
}

async fn list_llm_channels(State(state): State<AppState>) -> Json<Value> {
    let (default_channel, channels) = channel_options(&state);
    Json(json!({
        "default_channel": default_channel,
        "channels": channels,
    }))
}

fn install_summary(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "plugin_id": row.get::<String, _>("plugin_id"),
        "title": row.get::<String, _>("title"),
        "driver": row.get::<String, _>("driver"),
        "desired_state": row.get::<String, _>("desired_state"),
        "observed_state": row.get::<String, _>("observed_state"),
        "last_error_code": row.try_get::<Option<String>, _>("last_error_code").ok().flatten(),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

fn plugin_scope(session: &crate::auth::Session, permission: &str) -> String {
    session
        .permission_scopes
        .get(permission)
        .cloned()
        .unwrap_or_else(|| session.scope.clone())
}

async fn list_installs(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let scope = plugin_scope(&authenticated.0, "plugins:read");
    let actor = authenticated.0.user.id.clone();
    let rows = sqlx::query(
        "SELECT id, plugin_id, title, driver, desired_state, observed_state, last_error_code, updated_at FROM plugin_installs WHERE observed_state <> 'removed' AND (? = 'all' OR (? = 'own' AND owner_user_id = ?) OR (? IN ('own','assigned') AND EXISTS (SELECT 1 FROM rbac_resource_assignments a WHERE a.user_id = ? AND a.resource_type = 'plugin_install' AND a.resource_id = plugin_installs.id))) ORDER BY updated_at DESC, id",
    )
    .bind(&scope)
    .bind(&scope)
    .bind(&actor)
    .bind(&scope)
    .bind(&actor)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "items": rows.iter().map(install_summary).collect::<Vec<_>>()
    })))
}

async fn get_install(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize_install(&state, &authenticated, &id).await?;
    let row = install_runtime_row(&state, &id).await?;
    let mut detail = install_summary(&row);
    detail["generation"] = json!(row.get::<i64, _>("generation"));
    detail["owner_user_id"] = json!(
        row.try_get::<Option<String>, _>("owner_user_id")
            .ok()
            .flatten()
    );
    detail["repository"] = json!(row.get::<String, _>("source_identity"));
    detail["llm_bindings"] = json!(llm_bindings(&state, &id).await?);
    detail["proxy_mode"] = json!("path");
    let version_id = row
        .try_get::<Option<String>, _>("active_version_id")
        .ok()
        .flatten();
    if let Some(version_id) = version_id
        && let Ok(Some(version)) =
            sqlx::query("SELECT manifest_json FROM plugin_versions WHERE install_id = ? AND id = ?")
                .bind(&id)
                .bind(&version_id)
                .fetch_optional(state.db.pool())
                .await
        && let Ok(manifest) =
            serde_json::from_str::<Value>(&version.get::<String, _>("manifest_json"))
    {
        let metadata = manifest
            .get("metadata")
            .cloned()
            .unwrap_or_else(|| json!({}));
        detail["version"] = metadata.get("version").cloned().unwrap_or(Value::Null);
        detail["summary"] = metadata.get("summary").cloned().unwrap_or(Value::Null);
        detail["license"] = metadata.get("license").cloned().unwrap_or(Value::Null);
        detail["web"] = manifest.get("web").cloned().unwrap_or(Value::Null);
        detail["permissions"] = manifest.get("permissions").cloned().unwrap_or(Value::Null);
        detail["extensions"] = manifest.get("extensions").cloned().unwrap_or(Value::Null);
        detail["llm_declared"] = manifest.get("llm").cloned().unwrap_or(Value::Null);
    }
    Ok(Json(detail))
}

async fn install_runtime_row(
    state: &AppState,
    id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(
        "SELECT id, plugin_id, title, source_identity, owner_user_id, desired_state, observed_state, active_version_id, generation, driver, endpoint_ref, observed_port, last_error_code, created_at, updated_at FROM plugin_installs WHERE id = ? AND observed_state <> 'removed'",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("plugin_record_not_found".into()))
}

async fn authorize_install(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<(), ApiError> {
    authorize_session_install(state, &authenticated.0, id).await
}

async fn authorize_session_install(
    state: &AppState,
    session: &crate::auth::Session,
    id: &str,
) -> Result<(), ApiError> {
    let scope = plugin_scope(session, "plugins:read");
    if scope == "all" {
        return Ok(());
    }
    let allowed = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_installs i WHERE i.id = ? AND (i.owner_user_id = ? OR EXISTS (SELECT 1 FROM rbac_resource_assignments a WHERE a.user_id = ? AND a.resource_type = 'plugin_install' AND a.resource_id = i.id))",
    )
    .bind(id)
    .bind(&session.user.id)
    .bind(&session.user.id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if allowed == 0 {
        return Err(ApiError::Forbidden(
            "plugin install is not accessible".into(),
        ));
    }
    Ok(())
}

async fn llm_bindings(state: &AppState, install_id: &str) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT protocol, mode, channel_id, concurrency, rpm, token_budget FROM plugin_llm_bindings WHERE install_id = ? ORDER BY protocol",
    )
    .bind(install_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "protocol": row.get::<String, _>("protocol"),
                "mode": row.get::<String, _>("mode"),
                "channel_id": row.get::<String, _>("channel_id"),
                "concurrency": row.get::<i64, _>("concurrency"),
                "rpm": row.get::<i64, _>("rpm"),
                "token_budget": row.get::<i64, _>("token_budget"),
            })
        })
        .collect())
}

fn github_token(state: &AppState) -> Option<String> {
    let document = config_document_json(state);
    let variable = document
        .pointer("/plugins/egress/github_token_env")
        .and_then(Value::as_str)
        .unwrap_or("GITHUB_TOKEN");
    std::env::var(variable)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn valid_git_ref(revision: &str) -> bool {
    !revision.is_empty()
        && revision.len() <= 180
        && !revision.contains("..")
        && revision.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '/')
        })
}

async fn github_json(
    state: &AppState,
    url: &str,
    allow_not_found: bool,
) -> Result<Option<Value>, ApiError> {
    let mut request = reqwest::Client::new()
        .get(url)
        .header("User-Agent", "CyberStrikeAI-Rust-PluginHub")
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = github_token(state) {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|_| ApiError::BadGateway("plugin_source_unavailable".into()))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND && allow_not_found {
        return Ok(None);
    }
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
        || response.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(ApiError::TooManyRequests(
            "plugin_github_rate_limited".into(),
        ));
    }
    if !response.status().is_success() {
        return Err(ApiError::BadGateway("plugin_source_unavailable".into()));
    }
    response
        .json::<Value>()
        .await
        .map(Some)
        .map_err(|_| ApiError::BadGateway("plugin_source_unavailable".into()))
}

async fn resolve_github_commit(
    state: &AppState,
    repository: &str,
    revision: &str,
) -> Result<(String, String), ApiError> {
    let (owner, repo) = github_owner_repo(repository)?;
    let (resolved_ref, endpoint) = if revision.is_empty() {
        let repo_data = github_json(
            state,
            &format!("https://api.github.com/repos/{owner}/{repo}"),
            false,
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("plugin_source_not_found".into()))?;
        let default_branch = text(&repo_data, "default_branch");
        let default_branch = if default_branch.is_empty() {
            "main".into()
        } else {
            default_branch
        };
        (default_branch.clone(), format!("commits/{default_branch}"))
    } else {
        if !valid_git_ref(revision) {
            return Err(ApiError::UnprocessableEntity(
                "plugin_invalid_source".into(),
            ));
        }
        (revision.to_owned(), format!("commits/{revision}"))
    };
    let data = github_json(
        state,
        &format!("https://api.github.com/repos/{owner}/{repo}/{endpoint}"),
        true,
    )
    .await?
    .ok_or_else(|| ApiError::NotFound("plugin_source_not_found".into()))?;
    let commit = text(&data, "sha");
    if commit.len() != 40 && commit.len() != 64 {
        return Err(ApiError::BadGateway("plugin_source_unavailable".into()));
    }
    Ok((resolved_ref, commit))
}

async fn inspect_repository(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let repository = normalize_github_repository(&required_text(&payload, "repository")?)?;
    let revision = text(&payload, "revision");
    if !revision.is_empty() && !valid_git_ref(&revision) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_source".into(),
        ));
    }
    let (resolved_ref, commit) = resolve_github_commit(&state, &repository, &revision).await?;
    let (owner, repo) = github_owner_repo(&repository)?;
    let raw_manifest_url =
        format!("https://raw.githubusercontent.com/{owner}/{repo}/{commit}/csai-plugin.yaml");
    let mut manifest = github_json(&state, &raw_manifest_url, true)
        .await
        .ok()
        .flatten();
    if manifest.is_none() {
        let response = reqwest::Client::new()
            .get(&raw_manifest_url)
            .header("User-Agent", "CyberStrikeAI-Rust-PluginHub")
            .send()
            .await
            .map_err(|_| ApiError::BadGateway("plugin_source_unavailable".into()))?;
        if response.status().is_success() {
            let raw = response
                .text()
                .await
                .map_err(|_| ApiError::BadGateway("plugin_source_unavailable".into()))?;
            let parsed: Value = serde_yaml::from_str(&raw)
                .map_err(|_| ApiError::UnprocessableEntity("plugin_invalid_manifest".into()))?;
            let (canonical, _) = validate_manifest(&parsed)?;
            manifest = Some(canonical);
        } else if response.status() != reqwest::StatusCode::NOT_FOUND {
            return Err(ApiError::BadGateway("plugin_source_unavailable".into()));
        }
    }
    let tree = github_json(
        &state,
        &format!("https://api.github.com/repos/{owner}/{repo}/git/trees/{commit}?recursive=1"),
        true,
    )
    .await?
    .unwrap_or_else(|| json!({}));
    let mut evidence = Vec::new();
    let mut candidates = Vec::new();
    if let Some(entries) = tree.get("tree").and_then(Value::as_array) {
        for entry in entries {
            let path = text(entry, "path");
            let lower = path.to_ascii_lowercase();
            if lower == "csai-plugin.yaml"
                || lower == "dockerfile"
                || lower == "docker-compose.yml"
                || lower == "docker-compose.yaml"
                || lower == "go.mod"
                || lower == "cargo.toml"
                || lower == "package.json"
            {
                evidence.push(path.clone());
            }
            if (lower.contains("docker-compose") || lower.ends_with("dockerfile"))
                && !candidates.iter().any(|item| item == "container")
            {
                candidates.push("container".to_owned());
            }
            if matches!(
                lower.as_str(),
                "go.mod" | "cargo.toml" | "package.json" | "pyproject.toml"
            ) && !candidates.iter().any(|item| item == "git")
            {
                candidates.push("git".to_owned());
            }
        }
    }
    if let Some(manifest_value) = manifest.as_ref()
        && let Some(distributions) = manifest_value.get("distribution").and_then(Value::as_array)
    {
        for distribution in distributions {
            let driver = text(distribution, "type");
            if !driver.is_empty() && !candidates.iter().any(|item| item == &driver) {
                candidates.push(driver);
            }
        }
    }
    evidence.sort();
    evidence.dedup();
    let mut release = Value::Null;
    if let Some(Value::Object(data)) = github_json(
        &state,
        &format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
        true,
    )
    .await?
    {
        release = json!({
            "tag": data.get("tag_name").cloned().unwrap_or(Value::Null),
            "assets": data.get("assets").and_then(Value::as_array).map(|assets| assets.iter().filter_map(|asset| asset.get("name").and_then(Value::as_str)).collect::<Vec<_>>()).unwrap_or_default(),
        });
    }
    let inspection = json!({
        "repository": repository,
        "revision": revision,
        "resolved_ref": resolved_ref,
        "commit": commit,
        "manifest": manifest,
        "candidates": candidates,
        "evidence": evidence,
        "release": release,
    });
    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let expires = now + chrono::Duration::minutes(20);
    sqlx::query("DELETE FROM plugin_import_inspections WHERE expires_at <= ?")
        .bind(now.to_rfc3339())
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT INTO plugin_import_inspections (id, actor_user_id, inspection_json, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&authenticated.0.user.id)
    .bind(inspection.to_string())
    .bind(now.to_rfc3339())
    .bind(expires.to_rfc3339())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "id": id,
        "expires_at": expires.to_rfc3339(),
        "inspection": inspection,
    })))
}

async fn driver_probe(driver: &str, compose: bool) -> Value {
    match driver {
        "release" => json!({
            "available": true,
            "code": "ready",
            "guidance": "Release artifacts can be downloaded and verified on this host.",
        }),
        "git" => {
            probe_command(
                "git",
                &["--version"],
                "Git is required to clone and build source plugins.",
                "Install Git and ensure it is available in PATH.",
                "https://git-scm.com/downloads",
            )
            .await
        }
        "container" => {
            let docker = probe_command(
                "docker",
                &["version", "--format", "{{.Server.Version}}"],
                "Docker Engine is required for container plugins.",
                "Install Docker Engine and ensure the current user can access the Docker socket.",
                "https://docs.docker.com/engine/install/",
            )
            .await;
            if !docker["available"].as_bool().unwrap_or(false) {
                return docker;
            }
            if compose {
                let compose_probe = probe_command(
                    "docker",
                    &["compose", "version"],
                    "Docker Compose v2 is required for compose plugins.",
                    "Install the Docker Compose plugin.",
                    "https://docs.docker.com/compose/install/",
                )
                .await;
                if !compose_probe["available"].as_bool().unwrap_or(false) {
                    return compose_probe;
                }
            }
            json!({
                "available": true,
                "code": "ready",
                "guidance": "Docker runtime is available on this host.",
            })
        }
        _ => json!({
            "available": false,
            "code": "driver_unavailable",
            "guidance": "Selected plugin driver is not registered on this host.",
        }),
    }
}

async fn probe_command(
    program: &str,
    args: &[&str],
    missing_code: &str,
    guidance: &str,
    download_url: &str,
) -> Value {
    match tokio::time::timeout(
        Duration::from_secs(4),
        Command::new(program).args(args).output(),
    )
    .await
    {
        Ok(Ok(output)) if output.status.success() => json!({
            "available": true,
            "code": "ready",
            "guidance": "Runtime is available on this host.",
        }),
        _ => json!({
            "available": false,
            "code": missing_code,
            "guidance": guidance,
            "download_url": download_url,
        }),
    }
}

async fn probes(
    State(_state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let isolation = query
        .get("isolation")
        .map(String::as_str)
        .unwrap_or("standard");
    if isolation != "standard" && isolation != "strict" {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_isolation".into(),
        ));
    }
    let release = driver_probe("release", false).await;
    let git = driver_probe("git", false).await;
    let container = driver_probe("container", false).await;
    let compose = driver_probe("container", true).await;
    Ok(Json(json!({
        "execution_enabled": true,
        "os": host_os(),
        "arch": host_arch(),
        "drivers": {
            "release": release,
            "git": git,
            "container": container,
            "compose": compose,
        }
    })))
}

async fn download_digest(url: &str) -> Result<String, ApiError> {
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .map_err(|_| ApiError::BadGateway("plugin_source_unavailable".into()))?;
    if !response.status().is_success() {
        return Err(ApiError::UnprocessableEntity(
            "plugin_artifact_unavailable".into(),
        ));
    }
    let mut stream = response.bytes_stream();
    let mut hash = Sha256::new();
    let mut total = 0usize;
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(|_| ApiError::BadGateway("plugin_source_unavailable".into()))?
    {
        total += chunk.len();
        if total > 512 * 1024 * 1024 {
            return Err(ApiError::UnprocessableEntity(
                "plugin_artifact_unavailable".into(),
            ));
        }
        hash.update(&chunk);
    }
    Ok(hex::encode(hash.finalize()))
}

fn parse_image_reference(
    image: &str,
) -> Result<(String, String, String, Option<String>), ApiError> {
    let image = image.trim();
    if image.is_empty() || image.chars().any(char::is_whitespace) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_artifact_unavailable".into(),
        ));
    }
    let (without_digest, declared_digest) = if let Some((left, digest)) = image.rsplit_once('@') {
        if !digest.starts_with("sha256:") || digest.len() != 71 {
            return Err(ApiError::UnprocessableEntity(
                "plugin_artifact_unavailable".into(),
            ));
        }
        (left, Some(digest.to_owned()))
    } else {
        (image, None)
    };
    let last_slash = without_digest.rfind('/');
    let tag_start = without_digest
        .rfind(':')
        .filter(|index| last_slash.is_none_or(|slash| *index > slash));
    let (repository, tag) = if let Some(index) = tag_start {
        (
            without_digest[..index].to_owned(),
            without_digest[index + 1..].to_owned(),
        )
    } else {
        (without_digest.to_owned(), "latest".to_owned())
    };
    let first = repository.split('/').next().unwrap_or_default();
    let is_registry = first.contains('.') || first.contains(':') || first == "localhost";
    let (registry, remote_repository) = if is_registry {
        let (host, path) = repository
            .split_once('/')
            .ok_or_else(|| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        (host.to_owned(), path.to_owned())
    } else if repository.contains('/') {
        ("registry-1.docker.io".into(), repository.clone())
    } else {
        (
            "registry-1.docker.io".into(),
            format!("library/{repository}"),
        )
    };
    Ok((
        repository,
        registry,
        remote_repository,
        declared_digest.or(Some(tag)),
    ))
}

async fn resolve_image_digest(image: &str) -> Result<(String, String), ApiError> {
    let (repository, registry, remote_repository, reference) = parse_image_reference(image)?;
    if let Some(reference) = reference
        .as_ref()
        .filter(|value| value.starts_with("sha256:"))
    {
        return Ok((repository, reference.clone()));
    }
    let reference = reference.unwrap_or_else(|| "latest".into());
    let url = format!("https://{registry}/v2/{remote_repository}/manifests/{reference}");
    let client = reqwest::Client::new();
    let accept = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";
    let mut response = client
        .get(&url)
        .header("Accept", accept)
        .header("User-Agent", "CyberStrikeAI-Rust-PluginHub")
        .send()
        .await
        .map_err(|_| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        let challenge = response
            .headers()
            .get("www-authenticate")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let realm = challenge_value(&challenge, "realm")
            .ok_or_else(|| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        let mut token_url = Url::parse(&realm)
            .map_err(|_| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        {
            let mut query = token_url.query_pairs_mut();
            if let Some(service) = challenge_value(&challenge, "service") {
                query.append_pair("service", &service);
            }
            query.append_pair(
                "scope",
                &challenge_value(&challenge, "scope")
                    .unwrap_or_else(|| format!("repository:{remote_repository}:pull")),
            );
        }
        let token_response = client
            .get(token_url)
            .send()
            .await
            .map_err(|_| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        if !token_response.status().is_success() {
            return Err(ApiError::UnprocessableEntity(
                "plugin_artifact_unavailable".into(),
            ));
        }
        let token_data: Value = token_response
            .json()
            .await
            .map_err(|_| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        let token = token_data
            .get("token")
            .or_else(|| token_data.get("access_token"))
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        response = client
            .get(&url)
            .header("Accept", accept)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
    }
    if !response.status().is_success() {
        return Err(ApiError::UnprocessableEntity(
            "plugin_artifact_unavailable".into(),
        ));
    }
    let digest = response
        .headers()
        .get("docker-content-digest")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let digest = if let Some(digest) = digest.filter(|value| value.starts_with("sha256:")) {
        digest
    } else {
        let body = response
            .bytes()
            .await
            .map_err(|_| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
        format!("sha256:{}", sha256_hex(&body))
    };
    Ok((repository, digest))
}

fn challenge_value(challenge: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=\"");
    let start = challenge.find(&prefix)? + prefix.len();
    let rest = &challenge[start..];
    Some(rest.split('"').next()?.to_owned())
}

async fn lock_artifact(
    state: &AppState,
    manifest: &Value,
    driver: &str,
    isolation: &str,
    inspected: Option<&Value>,
) -> Result<(Value, Value, bool), ApiError> {
    let distributions = manifest
        .get("distribution")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let selected_driver = if driver.is_empty() || driver == "auto" {
        ["release", "git", "container"]
            .into_iter()
            .find(|candidate| {
                (isolation != "strict" || *candidate == "container")
                    && distributions
                        .iter()
                        .any(|distribution| text(distribution, "type") == *candidate)
            })
            .ok_or_else(|| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?
    } else {
        driver
    };
    if isolation == "strict" && selected_driver != "container" {
        return Err(ApiError::UnprocessableEntity(
            "plugin_artifact_unavailable".into(),
        ));
    }
    let distribution = distributions
        .iter()
        .find(|distribution| text(distribution, "type") == selected_driver)
        .ok_or_else(|| ApiError::UnprocessableEntity("plugin_artifact_unavailable".into()))?;
    let mut platform = json!({"os": host_os(), "arch": host_arch()});
    let mut compose = false;
    let artifact = match selected_driver {
        "release" => {
            let assets = distribution
                .get("assets")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let asset = assets
                .iter()
                .find(|asset| text(asset, "os") == host_os() && text(asset, "arch") == host_arch())
                .ok_or_else(|| {
                    ApiError::UnprocessableEntity("plugin_artifact_unavailable".into())
                })?;
            let asset_url = text(asset, "url");
            let mut digest = text(asset, "sha256");
            let verification = if digest.is_empty() {
                digest = download_digest(&asset_url).await?;
                "reviewed_observed_digest"
            } else {
                "declared_checksum"
            };
            if digest.len() != 64
                || !digest
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
            {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_artifact_unavailable".into(),
                ));
            }
            json!({
                "driver": "release",
                "assetURL": asset_url,
                "sha256": digest.to_ascii_lowercase(),
                "verification": verification,
            })
        }
        "git" => {
            let repository = normalize_github_repository(&text(distribution, "url"))?;
            let requested = text(distribution, "revision");
            let (resolved_ref, commit) = if let Some(inspected) = inspected {
                if normalize_github_repository(
                    inspected
                        .get("repository")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
                .ok()
                    == Some(repository.clone())
                {
                    (
                        inspected
                            .get("resolved_ref")
                            .and_then(Value::as_str)
                            .unwrap_or("HEAD")
                            .to_owned(),
                        text(inspected, "commit"),
                    )
                } else {
                    resolve_github_commit(state, &repository, &requested).await?
                }
            } else {
                resolve_github_commit(state, &repository, &requested).await?
            };
            if commit.len() != 40 && commit.len() != 64 {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_artifact_unavailable".into(),
                ));
            }
            json!({
                "driver": "git",
                "repository": repository,
                "requestedRef": if requested.is_empty() { resolved_ref } else { requested },
                "commit": commit,
            })
        }
        "container" => {
            platform["os"] = json!("linux");
            compose = text(distribution, "mode") == "compose";
            let mut services = Vec::new();
            for service in distribution
                .get("services")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let requested_image = text(&service, "image");
                let (repository, manifest_digest) = resolve_image_digest(&requested_image).await?;
                services.push(json!({
                    "name": text(&service, "name"),
                    "requestedImage": requested_image,
                    "repository": repository,
                    "manifestDigest": manifest_digest,
                }));
            }
            json!({"driver": "container", "services": services})
        }
        _ => {
            return Err(ApiError::UnprocessableEntity(
                "plugin_artifact_unavailable".into(),
            ));
        }
    };
    Ok((artifact, platform, compose))
}

async fn create_plan(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let inspection_id = text(&payload, "inspection_id");
    let catalog_id = text(&payload, "catalog_id");
    if inspection_id.is_empty() == catalog_id.is_empty() {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_request".into(),
        ));
    }
    let driver = text(&payload, "driver");
    if !driver.is_empty() && !matches!(driver.as_str(), "auto" | "release" | "git" | "container") {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_request".into(),
        ));
    }
    let mut isolation = text(&payload, "isolation");
    if isolation.is_empty() {
        isolation = "standard".into();
    }
    if isolation != "standard" && isolation != "strict" {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_isolation".into(),
        ));
    }
    let now = chrono::Utc::now();
    let mut inspected = None;
    let manifest_input = if !catalog_id.is_empty() {
        if payload
            .get("manifest")
            .is_some_and(|value| !value.is_null())
        {
            return Err(ApiError::UnprocessableEntity(
                "plugin_invalid_request".into(),
            ));
        }
        let configured = sqlx::query_scalar::<_, String>(
            "SELECT manifest_json FROM plugin_catalog_entries WHERE id = ? AND source <> 'builtin_hidden'",
        )
        .bind(&catalog_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        let raw = match configured {
            Some(value) if !value.trim().is_empty() => value,
            _ => builtin_manifest(&catalog_id)
                .ok_or_else(|| ApiError::UnprocessableEntity("plugin_manifest_required".into()))?
                .to_owned(),
        };
        parse_document(&Value::String(raw))?
    } else {
        let raw = sqlx::query_scalar::<_, String>(
            "SELECT inspection_json FROM plugin_import_inspections WHERE id = ? AND actor_user_id = ? AND expires_at > ?",
        )
        .bind(&inspection_id)
        .bind(&authenticated.0.user.id)
        .bind(now.to_rfc3339())
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("plugin_record_not_found".into()))?;
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|_| ApiError::Internal("stored plugin inspection is invalid".into()))?;
        inspected = Some(parsed.clone());
        match payload.get("manifest") {
            Some(value) if !value.is_null() => parse_document(value)?,
            _ => parsed
                .get("manifest")
                .filter(|value| !value.is_null())
                .cloned()
                .ok_or_else(|| ApiError::UnprocessableEntity("plugin_manifest_required".into()))?,
        }
    };
    let (manifest, manifest_digest) = validate_manifest(&manifest_input)?;
    let (_manifest_id, _title, _, repository, _summary) = manifest_metadata(&manifest);
    let normalized_repository = normalize_github_repository(&repository)?;
    if let Some(inspected) = inspected.as_ref()
        && let Ok(inspected_repo) = normalize_github_repository(
            inspected
                .get("repository")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
        && inspected_repo != normalized_repository
    {
        return Err(ApiError::Conflict("plugin_manifest_source_mismatch".into()));
    }
    let install_id = {
        let requested = text(&payload, "install_id");
        if requested.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            Uuid::parse_str(&requested)
                .map_err(|_| ApiError::UnprocessableEntity("plugin_invalid_request".into()))?
                .to_string()
        }
    };
    let (artifact, platform, compose) =
        lock_artifact(&state, &manifest, &driver, &isolation, inspected.as_ref()).await?;
    let artifact_digest = sha256_hex(
        &serde_json::to_vec(&artifact)
            .map_err(|_| ApiError::Internal("failed to serialize artifact".into()))?,
    );
    let policy = json!({
        "catalog_id": if catalog_id.is_empty() { Value::Null } else { json!(catalog_id) },
        "isolation": isolation,
        "permissions": manifest.get("permissions").cloned().unwrap_or_else(|| json!({})),
        "artifact_digest": artifact_digest,
    });
    let policy_json = serde_json::to_string(&policy)
        .map_err(|_| ApiError::Internal("failed to serialize policy".into()))?;
    let policy_digest = sha256_hex(policy_json.as_bytes());
    let plan_id = Uuid::new_v4().to_string();
    let expires = now + chrono::Duration::minutes(5);
    let plan = json!({
        "version": 1,
        "id": plan_id,
        "installId": install_id,
        "actorId": authenticated.0.user.id,
        "manifestSha256": manifest_digest,
        "policySha256": policy_digest,
        "expiresAt": expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "platform": platform,
        "isolation": isolation,
        "artifact": artifact,
    });
    let (plan, plan_digest) = validate_plan(&plan)?;
    let manifest_json = serde_json::to_string(&manifest)
        .map_err(|_| ApiError::Internal("failed to serialize manifest".into()))?;
    let plan_json = serde_json::to_string(&plan)
        .map_err(|_| ApiError::Internal("failed to serialize plan".into()))?;
    let effective_inspection = if inspection_id.is_empty() {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO plugin_import_inspections (id, actor_user_id, inspection_json, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&authenticated.0.user.id)
        .bind(json!({"repository": normalized_repository, "manifest": manifest}).to_string())
        .bind(now.to_rfc3339())
        .bind((now + chrono::Duration::minutes(10)).to_rfc3339())
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        id
    } else {
        inspection_id
    };
    sqlx::query("DELETE FROM plugin_install_plans WHERE expires_at <= ? AND approved_at IS NULL")
        .bind(now.to_rfc3339())
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT INTO plugin_install_plans (id, install_id, inspection_id, actor_user_id, manifest_json, manifest_digest, policy_json, plan_json, plan_digest, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&plan_id)
    .bind(&install_id)
    .bind(&effective_inspection)
    .bind(&authenticated.0.user.id)
    .bind(&manifest_json)
    .bind(&manifest_digest)
    .bind(&policy_json)
    .bind(&plan_json)
    .bind(&plan_digest)
    .bind(expires.to_rfc3339())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let probe = driver_probe(artifact["driver"].as_str().unwrap_or_default(), compose).await;
    Ok(Json(json!({
        "plan": plan,
        "plan_digest": plan_digest,
        "manifest": manifest,
        "policy": policy,
        "artifact_digest": artifact_digest,
        "host_approved": true,
        "approval_policy": "admin_confirm",
        "can_confirm": true,
        "host_os": host_os(),
        "host_arch": host_arch(),
        "driver_probe": probe,
    })))
}

async fn get_plan(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = sqlx::query(
        "SELECT plan_json, plan_digest, manifest_json, policy_json, expires_at, approved_at FROM plugin_install_plans WHERE id = ? AND actor_user_id = ?",
    )
    .bind(&id)
    .bind(&authenticated.0.user.id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("plugin_record_not_found".into()))?;
    let plan: Value = serde_json::from_str(&row.get::<String, _>("plan_json"))
        .map_err(|_| ApiError::Internal("stored plugin plan is invalid".into()))?;
    let manifest: Value = serde_json::from_str(&row.get::<String, _>("manifest_json"))
        .map_err(|_| ApiError::Internal("stored plugin manifest is invalid".into()))?;
    let policy: Value = serde_json::from_str(&row.get::<String, _>("policy_json"))
        .map_err(|_| ApiError::Internal("stored plugin policy is invalid".into()))?;
    let artifact_digest = sha256_hex(
        &serde_json::to_vec(&plan["artifact"])
            .map_err(|_| ApiError::Internal("stored plugin artifact is invalid".into()))?,
    );
    let compose = manifest
        .get("distribution")
        .and_then(Value::as_array)
        .is_some_and(|distributions| {
            distributions.iter().any(|distribution| {
                text(distribution, "type") == text(&plan["artifact"], "driver")
                    && text(distribution, "mode") == "compose"
            })
        });
    let probe = driver_probe(
        plan["artifact"]["driver"].as_str().unwrap_or_default(),
        compose,
    )
    .await;
    Ok(Json(json!({
        "plan": plan,
        "plan_digest": row.get::<String, _>("plan_digest"),
        "manifest": manifest,
        "policy": policy,
        "artifact_digest": artifact_digest,
        "approval_policy": "admin_confirm",
        "can_confirm": row.try_get::<Option<String>, _>("approved_at").ok().flatten().is_none(),
        "host_os": host_os(),
        "host_arch": host_arch(),
        "driver_probe": probe,
    })))
}

fn operation_row(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "install_id": row.get::<String, _>("install_id"),
        "actor_user_id": row.get::<String, _>("actor_user_id"),
        "kind": row.get::<String, _>("kind"),
        "idempotency_key": row.get::<String, _>("idempotency_key"),
        "plan_digest": row.get::<String, _>("plan_digest"),
        "version_id": row.get::<String, _>("version_id"),
        "request_digest": row.get::<String, _>("request_digest"),
        "purge_data": row.get::<i64, _>("purge_data") != 0,
        "error_code": row.get::<String, _>("error_code"),
        "status": row.get::<String, _>("status"),
        "checkpoint": row.get::<String, _>("checkpoint"),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

/// 唯一约束冲突（并发重复安装/重复操作）映射为 409 友好错误，
/// 其余数据库错误保持原样。
fn map_plugin_unique_conflict(error: sqlx::Error, code: &'static str) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.is_unique_violation())
    {
        ApiError::Conflict(code.into())
    } else {
        DatabaseError::from(error).into()
    }
}

fn valid_idempotency_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | ':' | '-')
        })
}

async fn queue_plugin_operation(
    state: &AppState,
    authenticated: &Authenticated,
    install_id: &str,
    payload: &Value,
    header_key: Option<&str>,
) -> Result<Value, ApiError> {
    let kind = text(payload, "kind");
    if !matches!(
        kind.as_str(),
        "install" | "start" | "stop" | "restart" | "upgrade" | "uninstall"
    ) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_operation".into(),
        ));
    }
    let mut idempotency_key = text(payload, "idempotency_key");
    if let Some(header_key) = header_key.filter(|value| !value.is_empty()) {
        if !idempotency_key.is_empty() && idempotency_key != header_key {
            return Err(ApiError::UnprocessableEntity(
                "plugin_invalid_idempotency_key".into(),
            ));
        }
        idempotency_key = header_key.to_owned();
    }
    if idempotency_key.is_empty() {
        idempotency_key = Uuid::new_v4().to_string();
    }
    if !valid_idempotency_key(&idempotency_key) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_request".into(),
        ));
    }
    let purge_data = payload
        .get("purge_data")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if purge_data && kind != "uninstall" {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_request".into(),
        ));
    }
    let request_digest = sha256_hex(payload.to_string().as_bytes());
    if let Some(existing) = sqlx::query(
        "SELECT id, install_id, actor_user_id, kind, idempotency_key, plan_digest, version_id, request_digest, purge_data, error_code, status, checkpoint, created_at, updated_at FROM plugin_operations WHERE install_id = ? AND idempotency_key = ?",
    )
    .bind(install_id)
    .bind(&idempotency_key)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    {
        if existing.get::<String, _>("actor_user_id") != authenticated.0.user.id
            || existing.get::<String, _>("request_digest") != request_digest
        {
            return Err(ApiError::Conflict("plugin_operation_conflict".into()));
        }
        return Ok(operation_row(&existing));
    }
    let runtime_owns_queue = ensure_plugin_lease(state).await?;
    let active = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_operations WHERE install_id = ? AND status IN ('queued','running')",
    )
    .bind(install_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if active > 0 {
        return Err(ApiError::Conflict("plugin_operation_conflict".into()));
    }
    let now = sqlite_time_now();
    let mut plan_digest = String::new();
    let mut version_id = String::new();
    if matches!(kind.as_str(), "install" | "upgrade") {
        let plan_id = required_text(payload, "plan_id")?;
        plan_digest = required_text(payload, "plan_digest")?;
        let plan_row = sqlx::query(
            "SELECT install_id, manifest_json, manifest_digest, policy_json, plan_json, plan_digest, expires_at, approved_at, consumed_at FROM plugin_install_plans WHERE id = ? AND actor_user_id = ?",
        )
        .bind(&plan_id)
        .bind(&authenticated.0.user.id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::Conflict("plugin_plan_stale".into()))?;
        if plan_row.get::<String, _>("plan_digest") != plan_digest
            || plan_row
                .try_get::<Option<String>, _>("consumed_at")
                .ok()
                .flatten()
                .is_some()
            || plan_row.get::<String, _>("expires_at") <= now
            || plan_row.get::<String, _>("install_id") != install_id
        {
            return Err(ApiError::Conflict("plugin_plan_stale".into()));
        }
        let plan: Value = serde_json::from_str(&plan_row.get::<String, _>("plan_json"))
            .map_err(|_| ApiError::Conflict("plugin_plan_stale".into()))?;
        let manifest: Value = serde_json::from_str(&plan_row.get::<String, _>("manifest_json"))
            .map_err(|_| ApiError::Conflict("plugin_plan_stale".into()))?;
        let (manifest_id, title, version, repository, _) = manifest_metadata(&manifest);
        let driver = plan["artifact"]["driver"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if kind == "install" {
            // 重复安装同一插件（同 install_id，或同 source+plugin_id
            // 已有未移除实例）返回明确 409，而不是撞唯一索引 500。
            // 升级走 upgrade 操作，不走 install。
            let existing = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM plugin_installs WHERE id = ? \
                 OR (source_identity = ? AND plugin_id = ? AND observed_state <> 'removed')",
            )
            .bind(install_id)
            .bind(&repository)
            .bind(&manifest_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if existing > 0 {
                return Err(ApiError::Conflict("plugin_already_installed".into()));
            }
            let policy: Value = serde_json::from_str(&plan_row.get::<String, _>("policy_json"))
                .unwrap_or_else(|_| json!({}));
            sqlx::query(
                "INSERT INTO plugin_installs (id, catalog_id, plugin_id, source_identity, title, owner_user_id, desired_state, observed_state, generation, driver, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, 'running', 'installing', 0, ?, ?, ?)",
            )
            .bind(install_id)
            .bind(policy.get("catalog_id").and_then(Value::as_str).unwrap_or_default())
            .bind(&manifest_id)
            .bind(&repository)
            .bind(&title)
            .bind(&authenticated.0.user.id)
            .bind(&driver)
            .bind(&now)
            .bind(&now)
            .execute(state.db.pool())
            .await
            .map_err(|error| map_plugin_unique_conflict(error, "plugin_already_installed"))?;
        } else {
            let existing = sqlx::query(
                "SELECT plugin_id, source_identity, observed_state, active_version_id FROM plugin_installs WHERE id = ?",
            )
            .bind(install_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .ok_or_else(|| ApiError::NotFound("plugin_record_not_found".into()))?;
            if existing.get::<String, _>("plugin_id") != manifest_id
                || existing.get::<String, _>("source_identity") != repository
                || existing.get::<String, _>("observed_state") == "removed"
                || existing
                    .try_get::<Option<String>, _>("active_version_id")
                    .ok()
                    .flatten()
                    .is_none_or(|value| value.trim().is_empty())
            {
                return Err(ApiError::Conflict("plugin_manifest_source_mismatch".into()));
            }
        }
        let manifest_json = plan_row.get::<String, _>("manifest_json");
        let artifact_digest = sha256_hex(
            &serde_json::to_vec(&plan["artifact"])
                .map_err(|_| ApiError::Conflict("plugin_plan_stale".into()))?,
        );
        let artifact_identity = artifact_digest.clone();
        version_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM plugin_versions WHERE install_id = ? AND manifest_digest = ? AND artifact_identity = ? AND artifact_digest = ? AND driver = ?",
        )
        .bind(install_id)
        .bind(plan_row.get::<String, _>("manifest_digest"))
        .bind(&artifact_identity)
        .bind(&artifact_digest)
        .bind(&driver)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .unwrap_or_default();
        if version_id.is_empty() {
            let storage_key = plugin_root(state)
                .join("installs")
                .join(install_id)
                .join("versions")
                .join(Uuid::new_v4().to_string())
                .to_string_lossy()
                .to_string();
            version_id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO plugin_versions (id, install_id, version, manifest_json, manifest_digest, artifact_identity, artifact_digest, driver, storage_key, approval_json, plan_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&version_id)
            .bind(install_id)
            .bind(&version)
            .bind(&manifest_json)
            .bind(plan_row.get::<String, _>("manifest_digest"))
            .bind(&artifact_identity)
            .bind(&artifact_digest)
            .bind(&driver)
            .bind(&storage_key)
            .bind(plan_row.get::<String, _>("policy_json"))
            .bind(plan_row.get::<String, _>("plan_json"))
            .bind(&now)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
        sqlx::query(
            "UPDATE plugin_install_plans SET approved_at = COALESCE(approved_at, ?), consumed_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(&now)
        .bind(&plan_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    } else {
        install_runtime_row(state, install_id).await?;
    }
    let operation_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO plugin_operations (id, install_id, actor_user_id, kind, idempotency_key, plan_digest, version_id, request_digest, purge_data, status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?)",
    )
    .bind(&operation_id)
    .bind(install_id)
    .bind(&authenticated.0.user.id)
    .bind(&kind)
    .bind(&idempotency_key)
    .bind(&plan_digest)
    .bind(&version_id)
    .bind(&request_digest)
    .bind(i64::from(purge_data))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(|error| map_plugin_unique_conflict(error, "plugin_operation_conflict"))?;
    append_plugin_log(state, install_id, &format!("Queued {kind} operation"))
        .await
        .ok();
    if runtime_owns_queue {
        state.plugin_runtime.wake.notify_waiters();
    } else {
        let operation_state = state.clone();
        let spawned_operation_id = operation_id.clone();
        tokio::spawn(async move {
            execute_operation(operation_state, spawned_operation_id).await;
        });
    }
    let row = operation_by_id(state, &operation_id).await?;
    Ok(operation_row(&row))
}

async fn operation_by_id(state: &AppState, id: &str) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(
        "SELECT id, install_id, actor_user_id, kind, idempotency_key, plan_digest, version_id, request_digest, purge_data, error_code, status, checkpoint, created_at, updated_at FROM plugin_operations WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("plugin_record_not_found".into()))
}

async fn install_plugin(
    State(state): State<AppState>,
    authenticated: Authenticated,
    headers: HeaderMap,
    Json(mut payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let kind = text(&payload, "kind");
    if !kind.is_empty() && kind != "install" {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_operation".into(),
        ));
    }
    payload["kind"] = Value::String("install".into());
    let plan_id = required_text(&payload, "plan_id")?;
    let plan = sqlx::query_scalar::<_, String>(
        "SELECT install_id FROM plugin_install_plans WHERE id = ? AND actor_user_id = ?",
    )
    .bind(&plan_id)
    .bind(&authenticated.0.user.id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::Conflict("plugin_plan_stale".into()))?;
    let header_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok());
    let operation =
        queue_plugin_operation(&state, &authenticated, &plan, &payload, header_key).await?;
    Ok((StatusCode::ACCEPTED, Json(operation)))
}

async fn plugin_operation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    authorize_install(&state, &authenticated, &id).await?;
    if text(&payload, "kind") == "install" {
        return Err(ApiError::UnprocessableEntity(
            "plugin_invalid_operation".into(),
        ));
    }
    let header_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok());
    let operation =
        queue_plugin_operation(&state, &authenticated, &id, &payload, header_key).await?;
    Ok((StatusCode::ACCEPTED, Json(operation)))
}

async fn get_operation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = operation_by_id(&state, &id).await?;
    authorize_install(&state, &authenticated, &row.get::<String, _>("install_id")).await?;
    Ok(Json(operation_row(&row)))
}

async fn append_plugin_log(
    state: &AppState,
    install_id: &str,
    message: &str,
) -> Result<(), ApiError> {
    let message = sanitize_plugin_log(message);
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO plugin_runtime_logs (install_id, message, created_at) VALUES (?, ?, ?)",
    )
    .bind(install_id)
    .bind(&message)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    sqlx::query(
        "DELETE FROM plugin_runtime_logs WHERE install_id = ? AND id <= COALESCE((SELECT id FROM plugin_runtime_logs WHERE install_id = ? ORDER BY id DESC LIMIT 1 OFFSET ?), -1)",
    )
    .bind(install_id)
    .bind(install_id)
    .bind(MAX_INSTALL_LOG_LINES as i64)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

async fn set_install_failure(state: &AppState, install_id: &str, code: &str) {
    let _ = sqlx::query(
        "UPDATE plugin_installs SET observed_state = 'failed', endpoint_ref = NULL, observed_port = NULL, last_error_code = ?, updated_at = ? WHERE id = ?",
    )
    .bind(code)
    .bind(sqlite_time_now())
    .bind(install_id)
    .execute(state.db.pool())
    .await;
}

async fn set_install_cleanup_pending(state: &AppState, install_id: &str, code: &str) {
    let _ = sqlx::query(
        "UPDATE plugin_installs SET observed_state = 'cleanup_pending', endpoint_ref = NULL, observed_port = NULL, last_error_code = ?, updated_at = ? WHERE id = ?",
    )
    .bind(code)
    .bind(sqlite_time_now())
    .bind(install_id)
    .execute(state.db.pool())
    .await;
}

async fn execute_operation(state: AppState, operation_id: String) {
    let Ok(row) = operation_by_id(&state, &operation_id).await else {
        return;
    };
    let install_id = row.get::<String, _>("install_id");
    let kind = row.get::<String, _>("kind");
    let now = sqlite_time_now();
    let _ = sqlx::query(
        "UPDATE plugin_operations SET status = 'running', updated_at = ? WHERE id = ? AND status = 'queued'",
    )
    .bind(&now)
    .bind(&operation_id)
    .execute(state.db.pool())
    .await;
    let result = match kind.as_str() {
        "install" | "upgrade" => run_install_operation(&state, &row).await,
        "start" => run_start_operation(&state, &install_id).await,
        "stop" => run_stop_operation(&state, &install_id, false).await,
        "restart" => match run_stop_operation(&state, &install_id, false).await {
            Ok(()) => match run_start_operation(&state, &install_id).await {
                Ok(()) => Ok(()),
                Err(code) => {
                    if stop_plugin_versions(&state, &install_id, false)
                        .await
                        .is_err()
                    {
                        Err("plugin_cleanup_pending".to_owned())
                    } else {
                        Err(code)
                    }
                }
            },
            Err(code) => Err(code),
        },
        "uninstall" => run_uninstall_operation(&state, &row).await,
        _ => Err("plugin_invalid_operation".to_owned()),
    };
    match &result {
        Ok(()) => {
            let _ = sqlx::query(
                "UPDATE plugin_operations SET status = 'succeeded', checkpoint = 'completed', error_code = '', updated_at = ? WHERE id = ?",
            )
            .bind(sqlite_time_now())
            .bind(&operation_id)
            .execute(state.db.pool())
            .await;
        }
        Err(code) => {
            let _ = sqlx::query(
                "UPDATE plugin_operations SET status = 'failed', checkpoint = 'failed', error_code = ?, updated_at = ? WHERE id = ?",
            )
            .bind(code)
            .bind(sqlite_time_now())
            .bind(&operation_id)
            .execute(state.db.pool())
            .await;
            if code == "plugin_cleanup_pending" {
                set_install_cleanup_pending(&state, &install_id, code).await;
            } else {
                let observed = sqlx::query_scalar::<_, String>(
                    "SELECT observed_state FROM plugin_installs WHERE id = ?",
                )
                .bind(&install_id)
                .fetch_optional(state.db.pool())
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
                if observed != "healthy" && observed != "stopped" {
                    set_install_failure(&state, &install_id, code).await;
                }
            }
            append_plugin_log(
                &state,
                &install_id,
                &format!("Operation {kind} failed with {code}"),
            )
            .await
            .ok();
        }
    }
}

async fn run_command_logged(
    state: &AppState,
    install_id: &str,
    program: &str,
    args: &[String],
    work_dir: Option<&FsPath>,
    timeout: Duration,
) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(work_dir) = work_dir {
        command.current_dir(work_dir);
    }
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| "plugin_install_timeout".to_owned())?
        .map_err(|_| "plugin_install_failed".to_owned())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stdout.lines().chain(stderr.lines()).take(200) {
        let line = line.trim();
        if !line.is_empty() {
            append_plugin_log(state, install_id, line).await.ok();
        }
    }
    if output.status.success() {
        Ok(())
    } else {
        Err("plugin_install_failed".into())
    }
}

fn copy_directory_contents(source: &FsPath, destination: &FsPath) -> std::io::Result<()> {
    // BE-010: 复制拒绝 symlink 且总量/条目数限额。
    fn inner(
        source: &FsPath,
        destination: &FsPath,
        total: &mut u64,
        entries: &mut usize,
    ) -> std::io::Result<()> {
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            *entries += 1;
            if *entries > 20_000 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "too many entries",
                ));
            }
            let target = destination.join(entry.file_name());
            let metadata = std::fs::symlink_metadata(entry.path())?;
            if metadata.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "symlink entry rejected",
                ));
            }
            if metadata.is_dir() {
                std::fs::create_dir_all(&target)?;
                inner(&entry.path(), &target, total, entries)?;
            } else if metadata.is_file() {
                *total = total.saturating_add(metadata.len());
                if *total > (1u64 << 30) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "archive too large",
                    ));
                }
                std::fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    inner(source, destination, &mut 0, &mut 0)
}

fn plugin_install_root(state: &AppState, install_id: &str) -> PathBuf {
    plugin_root(state).join("installs").join(install_id)
}

fn plugin_snapshot_path(install_root: &FsPath, version_id: &str) -> PathBuf {
    install_root.join(format!(".rollback-{version_id}"))
}

fn copy_snapshot_tree(
    source: &FsPath,
    destination: &FsPath,
    remaining: &mut u64,
    entries: &mut usize,
) -> Result<(), String> {
    std::fs::create_dir_all(destination).map_err(|_| "plugin_snapshot_failed".to_owned())?;
    for entry in std::fs::read_dir(source).map_err(|_| "plugin_snapshot_failed".to_owned())? {
        let entry = entry.map_err(|_| "plugin_snapshot_failed".to_owned())?;
        *entries += 1;
        if *entries > MAX_SNAPSHOT_FILES {
            return Err("plugin_snapshot_limit".into());
        }
        let metadata = std::fs::symlink_metadata(entry.path())
            .map_err(|_| "plugin_snapshot_failed".to_owned())?;
        if metadata.file_type().is_symlink()
            || (!metadata.is_dir() && !metadata.file_type().is_file())
        {
            return Err("plugin_snapshot_unsupported_entry".into());
        }
        let target = destination.join(entry.file_name());
        if metadata.is_dir() {
            copy_snapshot_tree(&entry.path(), &target, remaining, entries)?;
            continue;
        }
        let size = metadata.len();
        if size > *remaining {
            return Err("plugin_snapshot_limit".into());
        }
        std::fs::copy(entry.path(), target).map_err(|_| "plugin_snapshot_failed".to_owned())?;
        *remaining -= size;
    }
    Ok(())
}

fn snapshot_plugin_data(install_root: &FsPath, version_id: &str) -> Result<(), String> {
    if install_root.as_os_str().is_empty() || version_id.trim().is_empty() {
        return Err("plugin_snapshot_unsupported_entry".into());
    }
    let data = install_root.join("data");
    std::fs::create_dir_all(&data).map_err(|_| "plugin_snapshot_failed".to_owned())?;
    let temporary = install_root.join(format!(".snapshot-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temporary).map_err(|_| "plugin_snapshot_failed".to_owned())?;
    let mut remaining = MAX_SNAPSHOT_BYTES;
    let mut entries = 0usize;
    let copied = copy_snapshot_tree(&data, &temporary, &mut remaining, &mut entries);
    if let Err(code) = copied {
        let _ = std::fs::remove_dir_all(&temporary);
        return Err(code);
    }
    let snapshot = plugin_snapshot_path(install_root, version_id);
    if snapshot.exists() {
        std::fs::remove_dir_all(&snapshot).map_err(|_| "plugin_snapshot_failed".to_owned())?;
    }
    std::fs::rename(&temporary, &snapshot).map_err(|_| {
        let _ = std::fs::remove_dir_all(&temporary);
        "plugin_snapshot_failed".to_owned()
    })
}

fn restore_plugin_data(install_root: &FsPath, version_id: &str) -> Result<(), String> {
    if install_root.as_os_str().is_empty() || version_id.trim().is_empty() {
        return Err("plugin_snapshot_unsupported_entry".into());
    }
    let snapshot = plugin_snapshot_path(install_root, version_id);
    let data = install_root.join("data");
    let failed = install_root.join(format!(".failed-data-{version_id}"));
    if !snapshot.exists() {
        let _ = std::fs::remove_dir_all(&failed);
        return Ok(());
    }
    if failed.exists() {
        std::fs::remove_dir_all(&failed).map_err(|_| "plugin_snapshot_failed".to_owned())?;
    }
    if data.exists() {
        std::fs::rename(&data, &failed).map_err(|_| "plugin_snapshot_failed".to_owned())?;
    }
    if std::fs::rename(&snapshot, &data).is_err() {
        if failed.exists() {
            let _ = std::fs::rename(&failed, &data);
        }
        return Err("plugin_snapshot_failed".into());
    }
    let _ = std::fs::remove_dir_all(&failed);
    Ok(())
}

async fn stop_native_process(state: &AppState, install_id: &str) -> Result<(), String> {
    let Some(mut process) = state
        .plugin_runtime
        .processes
        .lock()
        .await
        .remove(install_id)
    else {
        return Ok(());
    };
    let _ = process.child.start_kill();
    match tokio::time::timeout(Duration::from_secs(5), process.child.wait()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) => Err("plugin_cleanup_pending".into()),
        Err(_) => Err("plugin_cleanup_pending".into()),
    }
}

fn extracted_path(root: &FsPath, strip_components: usize) -> PathBuf {
    if strip_components == 0 {
        return root.to_path_buf();
    }
    let entries = std::fs::read_dir(root)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    if entries.len() == 1 && entries[0].path().is_dir() {
        entries[0].path()
    } else {
        root.to_path_buf()
    }
}

fn extract_release_archive(
    archive_path: &FsPath,
    destination: &FsPath,
    format: &str,
    strip_components: usize,
) -> Result<(), String> {
    let temp_dir = destination.join(".extract");
    if temp_dir.exists() {
        std::fs::remove_dir_all(&temp_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    }
    std::fs::create_dir_all(&temp_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    match format {
        "tar_gz" => {
            // BE-010: 逐条目解压，拒绝 symlink/hardlink，条目数/总量限额。
            let file = std::fs::File::open(archive_path)
                .map_err(|_| "plugin_install_failed".to_owned())?;
            let decoder = flate2::read::GzDecoder::new(file);
            let mut archive = tar::Archive::new(decoder);
            let mut total: u64 = 0;
            let mut count: usize = 0;
            for entry in archive
                .entries()
                .map_err(|_| "plugin_install_failed".to_owned())?
            {
                let mut entry = entry.map_err(|_| "plugin_install_failed".to_owned())?;
                count += 1;
                if count > 20_000 {
                    return Err("plugin_install_failed".into());
                }
                let kind = entry.header().entry_type();
                if kind.is_symlink() || kind.is_hard_link() {
                    return Err("plugin_install_failed".into());
                }
                total = total.saturating_add(entry.header().size().unwrap_or(0));
                if total > (1u64 << 30) {
                    return Err("plugin_install_failed".into());
                }
                entry
                    .unpack_in(&temp_dir)
                    .map_err(|_| "plugin_install_failed".to_owned())?;
            }
        }
        "zip" => {
            let file = std::fs::File::open(archive_path)
                .map_err(|_| "plugin_install_failed".to_owned())?;
            let mut archive =
                zip::ZipArchive::new(file).map_err(|_| "plugin_install_failed".to_owned())?;
            if archive.len() > 20_000 {
                return Err("plugin_install_failed".into());
            }
            let mut zip_total: u64 = 0;
            for index in 0..archive.len() {
                let mut entry = archive
                    .by_index(index)
                    .map_err(|_| "plugin_install_failed".to_owned())?;
                // BE-010: 拒绝 zip 内 symlink 条目并限总量。
                #[cfg(unix)]
                if entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
                    return Err("plugin_install_failed".into());
                }
                zip_total = zip_total.saturating_add(entry.size());
                if zip_total > (1u64 << 30) {
                    return Err("plugin_install_failed".into());
                }
                let Some(relative) = entry.enclosed_name() else {
                    continue;
                };
                let output = temp_dir.join(relative);
                if entry.is_dir() {
                    std::fs::create_dir_all(&output)
                        .map_err(|_| "plugin_install_failed".to_owned())?;
                } else {
                    if let Some(parent) = output.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|_| "plugin_install_failed".to_owned())?;
                    }
                    let mut limited = std::io::Read::take(&mut entry, (512u64 << 20) + 1);
                    let copied = std::io::copy(
                        &mut limited,
                        &mut std::fs::File::create(output)
                            .map_err(|_| "plugin_install_failed".to_owned())?,
                    )
                    .map_err(|_| "plugin_install_failed".to_owned())?;
                    if copied > (512u64 << 20) {
                        return Err("plugin_install_failed".into());
                    }
                }
            }
        }
        _ => return Err("plugin_artifact_unavailable".into()),
    }
    let source = extracted_path(&temp_dir, strip_components);
    copy_directory_contents(&source, destination)
        .map_err(|_| "plugin_install_failed".to_owned())?;
    let _ = std::fs::remove_dir_all(temp_dir);
    Ok(())
}

async fn download_release_artifact(
    url: &str,
    expected_digest: &str,
    destination: &FsPath,
) -> Result<PathBuf, String> {
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .map_err(|_| "plugin_artifact_unavailable".to_owned())?;
    if !response.status().is_success() {
        return Err("plugin_artifact_unavailable".into());
    }
    let extension = if url.split('?').next().unwrap_or(url).ends_with(".zip") {
        "zip"
    } else {
        "tar.gz"
    };
    let archive_path = destination.join(format!("archive.{extension}"));
    let mut file = tokio::fs::File::create(&archive_path)
        .await
        .map_err(|_| "plugin_install_failed".to_owned())?;
    let mut stream = response.bytes_stream();
    let mut hash = Sha256::new();
    let mut total = 0usize;
    use tokio::io::AsyncWriteExt;
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(|_| "plugin_source_unavailable".to_owned())?
    {
        total += chunk.len();
        if total > 512 * 1024 * 1024 {
            return Err("plugin_artifact_unavailable".into());
        }
        hash.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|_| "plugin_install_failed".to_owned())?;
    }
    file.flush()
        .await
        .map_err(|_| "plugin_install_failed".to_owned())?;
    if hex::encode(hash.finalize()) != expected_digest {
        return Err("plugin_artifact_unavailable".into());
    }
    Ok(archive_path)
}

fn distribution_by_driver<'a>(manifest: &'a Value, driver: &str) -> Option<&'a Value> {
    manifest
        .get("distribution")
        .and_then(Value::as_array)?
        .iter()
        .find(|distribution| text(distribution, "type") == driver)
}

async fn prepare_native_artifact(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    plan: &Value,
    version_dir: &PathBuf,
) -> Result<(), String> {
    std::fs::create_dir_all(version_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    let driver = plan["artifact"]["driver"].as_str().unwrap_or_default();
    let _ = driver;
    let distribution = if plan["artifact"]["driver"].as_str() == Some("git") {
        distribution_by_driver(manifest, "git")
    } else {
        distribution_by_driver(manifest, "release")
    }
    .ok_or_else(|| "plugin_artifact_unavailable".to_owned())?;
    if plan["artifact"]["driver"].as_str() == Some("git") {
        let url = text(distribution, "url");
        let commit = text(&plan["artifact"], "commit");
        run_command_logged(
            state,
            install_id,
            "git",
            &["init".into(), version_dir.to_string_lossy().to_string()],
            None,
            Duration::from_secs(30),
        )
        .await?;
        run_command_logged(
            state,
            install_id,
            "git",
            &[
                "-C".into(),
                version_dir.to_string_lossy().to_string(),
                "remote".into(),
                "add".into(),
                "origin".into(),
                url,
            ],
            None,
            Duration::from_secs(30),
        )
        .await?;
        run_command_logged(
            state,
            install_id,
            "git",
            &[
                "-C".into(),
                version_dir.to_string_lossy().to_string(),
                "fetch".into(),
                "--depth".into(),
                "1".into(),
                "origin".into(),
                commit,
            ],
            None,
            Duration::from_secs(180),
        )
        .await?;
        run_command_logged(
            state,
            install_id,
            "git",
            &[
                "-C".into(),
                version_dir.to_string_lossy().to_string(),
                "checkout".into(),
                "--detach".into(),
                "FETCH_HEAD".into(),
            ],
            None,
            Duration::from_secs(60),
        )
        .await?;
        if let Some(builds) = distribution.get("build").and_then(Value::as_array) {
            for build in builds {
                let program = text(build, "program");
                let args = build
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let configured_work_dir = text(build, "workDir");
                let work_dir = if configured_work_dir.is_empty() {
                    version_dir.clone()
                } else {
                    version_dir.join(configured_work_dir)
                };
                run_command_logged(
                    state,
                    install_id,
                    &program,
                    &args,
                    Some(&work_dir),
                    Duration::from_secs(300),
                )
                .await?;
            }
        }
        return Ok(());
    }
    let expected_digest = text(&plan["artifact"], "sha256");
    let url = text(&plan["artifact"], "assetURL");
    let archive_path = download_release_artifact(&url, &expected_digest, version_dir).await?;
    let asset = distribution
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| assets.iter().find(|asset| text(asset, "url") == url))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let format = text(&asset, "format");
    let strip = asset
        .get("stripComponents")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let destination = version_dir.clone();
    tokio::task::spawn_blocking(move || {
        extract_release_archive(&archive_path, &destination, &format, strip)
    })
    .await
    .map_err(|_| "plugin_install_failed".to_owned())??;
    Ok(())
}

fn load_or_create_plugin_secrets(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
) -> Result<BTreeMap<String, String>, String> {
    let data_dir = plugin_root(state)
        .join("installs")
        .join(install_id)
        .join("data");
    std::fs::create_dir_all(&data_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    let path = data_dir.join("secrets.json");
    let mut secrets: BTreeMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if let Some(declared) = manifest.get("secrets").and_then(Value::as_object) {
        for (name, definition) in declared {
            if secrets.contains_key(name) {
                continue;
            }
            let bytes = definition
                .get("bytes")
                .and_then(Value::as_u64)
                .unwrap_or(32)
                .clamp(16, 128) as usize;
            let mut random = vec![0u8; bytes];
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut random);
            let value = match text(definition, "generator").as_str() {
                "random_hex" => hex::encode(random),
                _ => base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random),
            };
            secrets.insert(name.clone(), value);
        }
    }
    let raw = serde_json::to_string(&secrets).map_err(|_| "plugin_install_failed".to_owned())?;
    crate::atomic_fs::write_atomic(&path, raw.as_bytes(), true)
        .map_err(|_| "plugin_install_failed".to_owned())?;
    Ok(secrets)
}

fn runtime_env_value(
    token: &str,
    listen_host: &str,
    listen_port: u16,
    data_dir: &FsPath,
    web_base_path: &str,
) -> String {
    match token {
        "listen_host" => listen_host.to_owned(),
        "listen_port" => listen_port.to_string(),
        "data_dir" => data_dir.to_string_lossy().to_string(),
        "web_base_path" => web_base_path.to_owned(),
        _ => String::new(),
    }
}

fn resolve_secret_env(
    definition: &Value,
    secrets: &BTreeMap<String, String>,
    manifest: &Value,
) -> Option<String> {
    let kind = text(definition, "kind");
    let secret_ref = text(definition, "secretRef");
    let value = secrets.get(&secret_ref)?;
    if kind == "file" {
        return Some(value.clone());
    }
    if kind == "connection_uri" {
        let service_name = text(definition, "service");
        let port = manifest
            .get("distribution")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|distribution| distribution.get("services").and_then(Value::as_array))
            .flatten()
            .find(|service| text(service, "name") == service_name)
            .and_then(|service| service.get("containerPort").and_then(Value::as_u64))
            .unwrap_or(5432);
        let mut uri = format!(
            "{}://{}:{}@{}:{}",
            text(definition, "scheme"),
            text(definition, "username"),
            value,
            service_name,
            port
        );
        let database = text(definition, "database");
        if !database.is_empty() {
            uri.push('/');
            uri.push_str(&database);
        }
        if let Some(options) = definition.get("options").and_then(Value::as_object) {
            let mut pairs = options
                .iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_owned()))
                })
                .collect::<Vec<_>>();
            pairs.sort();
            if !pairs.is_empty() {
                uri.push('?');
                uri.push_str(
                    &pairs
                        .into_iter()
                        .map(|(key, value)| format!("{key}={value}"))
                        .collect::<Vec<_>>()
                        .join("&"),
                );
            }
        }
        return Some(uri);
    }
    Some(value.clone())
}

fn placeholder_secret_env(
    definition: &Value,
    value: &str,
    data_dir: &FsPath,
) -> Result<String, String> {
    if text(definition, "kind") == "file" {
        let directory = data_dir.join("secret-files");
        std::fs::create_dir_all(&directory).map_err(|_| "plugin_install_failed".to_owned())?;
        let path = directory.join(format!("{}.secret", text(definition, "secretRef")));
        crate::atomic_fs::write_atomic(&path, value.as_bytes(), true)
            .map_err(|_| "plugin_install_failed".to_owned())?;
        return Ok(path.to_string_lossy().to_string());
    }
    Ok(value.to_owned())
}

fn set_template_pointer(
    node: &mut Value,
    parts: &[String],
    value: Value,
    only_if_missing: bool,
) -> Result<(), String> {
    if parts.is_empty() {
        if !only_if_missing || node.is_null() {
            *node = value;
        }
        return Ok(());
    }
    let key = &parts[0];
    match node {
        Value::Object(map) => {
            if parts.len() == 1 {
                if !only_if_missing || map.get(key).is_none_or(Value::is_null) {
                    map.insert(key.clone(), value);
                }
                return Ok(());
            }
            let next_is_index = parts[1].parse::<usize>().is_ok();
            if map.get(key).is_none_or(Value::is_null) {
                map.insert(
                    key.clone(),
                    if next_is_index {
                        Value::Array(Vec::new())
                    } else {
                        Value::Object(Default::default())
                    },
                );
            }
            let child = map
                .get_mut(key)
                .ok_or_else(|| "plugin_install_failed".to_owned())?;
            set_template_pointer(child, &parts[1..], value, only_if_missing)
        }
        Value::Array(array) => {
            let index = key
                .parse::<usize>()
                .map_err(|_| "plugin_install_failed".to_owned())?;
            if parts.len() == 1 {
                if index < array.len() {
                    if !only_if_missing || array[index].is_null() {
                        array[index] = value;
                    }
                } else if index == array.len() {
                    array.push(value);
                } else {
                    return Err("plugin_install_failed".into());
                }
                return Ok(());
            }
            if index > array.len() {
                return Err("plugin_install_failed".into());
            }
            if index == array.len() {
                array.push(if parts[1].parse::<usize>().is_ok() {
                    Value::Array(Vec::new())
                } else {
                    Value::Object(Default::default())
                });
            }
            let child = &mut array[index];
            if child.is_null() {
                *child = if parts[1].parse::<usize>().is_ok() {
                    Value::Array(Vec::new())
                } else {
                    Value::Object(Default::default())
                };
            }
            set_template_pointer(child, &parts[1..], value, only_if_missing)
        }
        _ => Err("plugin_install_failed".into()),
    }
}

fn template_pointer_parts(pointer: &str) -> Vec<String> {
    pointer
        .trim_start_matches('/')
        .split('/')
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
        .collect()
}

fn template_env_value(value: &Value) -> Result<String, String> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        _ => Err("plugin_install_failed".into()),
    }
}

fn apply_config_template(
    template: &Value,
    values: &BTreeMap<String, Value>,
    version_dir: &FsPath,
    data_dir: &FsPath,
) -> Result<bool, String> {
    let format = text(template, "format");
    let target_dir = text(template, "targetDir");
    let relative = text(template, "path");
    let relative_path = FsPath::new(&relative);
    if relative.is_empty()
        || relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err("plugin_install_failed".into());
    }
    let base = if target_dir == "data" {
        data_dir.to_path_buf()
    } else {
        version_dir.join(".csai-model")
    };
    let target = base.join(relative_path);
    let merge = template
        .get("merge")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut original = target
        .exists()
        .then(|| std::fs::read(&target).ok())
        .flatten();
    if original.is_none() {
        let source = text(template, "sourcePath");
        if !source.is_empty() {
            original = std::fs::read(version_dir.join(source)).ok();
        }
    }
    let defaults = template
        .get("defaults")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let rendered = if format == "env" {
        let original = original
            .as_deref()
            .map(String::from_utf8_lossy)
            .unwrap_or_default();
        let mut lines = Vec::new();
        let mut existing = HashSet::new();
        for line in original.lines() {
            let trimmed = line.trim();
            if let Some((key, _)) = trimmed.split_once('=') {
                let key = key.trim();
                existing.insert(key.to_owned());
                if values.contains_key(key) {
                    continue;
                }
            }
            lines.push(line.to_owned());
        }
        let mut default_keys = defaults.keys().cloned().collect::<Vec<_>>();
        default_keys.sort();
        for key in default_keys {
            if existing.contains(&key) || values.contains_key(&key) {
                continue;
            }
            let value = template_env_value(&defaults[&key])?;
            if key.contains(['=', '\r', '\n']) || value.contains(['\r', '\n', '\0']) {
                return Err("plugin_install_failed".into());
            }
            lines.push(format!("{key}={value}"));
        }
        let mut value_keys = values.keys().cloned().collect::<Vec<_>>();
        value_keys.sort();
        for key in value_keys {
            let value = template_env_value(&values[&key])?;
            if key.contains(['=', '\r', '\n']) || value.contains(['\r', '\n', '\0']) {
                return Err("plugin_install_failed".into());
            }
            lines.push(format!("{key}={value}"));
        }
        let mut rendered = lines.join("\n");
        if !rendered.is_empty() {
            rendered.push('\n');
        }
        rendered
    } else {
        let mut document = match original.as_deref().filter(|raw| !raw.is_empty()) {
            Some(raw) => {
                let parsed = match format.as_str() {
                    "json" => serde_json::from_slice::<Value>(raw).ok(),
                    "yaml" => serde_yaml::from_slice::<Value>(raw).ok(),
                    _ => return Err("plugin_install_failed".into()),
                };
                match parsed {
                    Some(value) if value.is_object() => value,
                    _ if merge => json!({}),
                    _ => return Err("plugin_install_failed".into()),
                }
            }
            None => json!({}),
        };
        let mut default_keys = defaults.keys().cloned().collect::<Vec<_>>();
        default_keys.sort();
        for pointer in default_keys {
            let value = defaults[&pointer].clone();
            if !pointer.starts_with('/') {
                return Err("plugin_install_failed".into());
            }
            set_template_pointer(
                &mut document,
                &template_pointer_parts(&pointer),
                value,
                true,
            )?;
        }
        for (pointer, value) in values {
            if !pointer.starts_with('/') {
                return Err("plugin_install_failed".into());
            }
            set_template_pointer(
                &mut document,
                &template_pointer_parts(pointer),
                value.clone(),
                false,
            )?;
        }
        if format == "yaml" {
            serde_yaml::to_string(&document).map_err(|_| "plugin_install_failed".to_owned())?
        } else {
            serde_json::to_string_pretty(&document)
                .map_err(|_| "plugin_install_failed".to_owned())?
        }
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "plugin_install_failed".to_owned())?;
    }
    crate::atomic_fs::write_atomic(&target, rendered.as_bytes(), true)
        .map_err(|_| "plugin_install_failed".to_owned())?;
    Ok(target_dir != "data")
}

async fn prepare_gateway_env(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    generation: i64,
    origin: &str,
    version_dir: &FsPath,
    data_dir: &FsPath,
) -> Result<HashMap<String, String>, String> {
    let mut environment = HashMap::new();
    let Some(bindings) = manifest
        .get("llm")
        .and_then(|llm| llm.get("bindings"))
        .and_then(Value::as_array)
    else {
        return Ok(environment);
    };
    let _ = sqlx::query("DELETE FROM plugin_gateway_keys WHERE install_id = ?")
        .bind(install_id)
        .execute(state.db.pool())
        .await;
    let (default_channel, channels) = channel_options(state);
    let configured_rows = sqlx::query(
        "SELECT protocol, mode, channel_id FROM plugin_llm_bindings WHERE install_id = ?",
    )
    .bind(install_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    let configured = configured_rows
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("protocol"),
                (
                    row.get::<String, _>("mode"),
                    row.get::<String, _>("channel_id"),
                ),
            )
        })
        .collect::<HashMap<_, _>>();
    let selection = manifest
        .pointer("/llm/selection")
        .and_then(Value::as_str)
        .unwrap_or("multi");
    let default_protocol = channels
        .iter()
        .find(|channel| channel["id"].as_str() == Some(default_channel.as_str()))
        .and_then(|channel| channel["protocol"].as_str())
        .map(str::to_owned);
    let single_active_protocol = if selection == "single_active" {
        configured_rows
            .iter()
            .find(|row| row.get::<String, _>("mode") != "disabled")
            .map(|row| row.get::<String, _>("protocol"))
            .or(default_protocol)
    } else {
        None
    };
    let mut rendered_version_template = false;
    for binding in bindings {
        let protocol = text(binding, "protocol");
        if single_active_protocol
            .as_deref()
            .is_some_and(|selected| selected != protocol)
        {
            continue;
        }
        let (mode, configured_channel) = configured
            .get(&protocol)
            .cloned()
            .unwrap_or_else(|| ("follow_default".into(), String::new()));
        if mode == "disabled" {
            continue;
        }
        let channel_id = if mode == "channel" {
            configured_channel
        } else {
            default_channel.clone()
        };
        let Some(channel) = channels
            .iter()
            .find(|channel| channel["id"].as_str() == Some(channel_id.as_str()))
        else {
            continue;
        };
        let mut token_bytes = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut token_bytes);
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token_bytes);
        let digest = sha256_hex(token.as_bytes());
        let _ = sqlx::query(
            "INSERT OR REPLACE INTO plugin_gateway_keys (digest, install_id, generation, protocol, created_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&digest)
        .bind(install_id)
        .bind(generation)
        .bind(&protocol)
        .bind(sqlite_time_now())
        .execute(state.db.pool())
        .await;
        let provider_value = text(binding, "providerValue");
        let values = HashMap::from([
            (
                "gateway_v1_url",
                format!("{origin}/api/plugins/gateway/{install_id}/v1"),
            ),
            (
                "gateway_root_url",
                format!("{origin}/api/plugins/gateway/{install_id}"),
            ),
            ("gateway_token", token),
            (
                "model_alias",
                channel["model"].as_str().unwrap_or_default().to_owned(),
            ),
            (
                "protocol",
                if protocol == "anthropic_messages" {
                    "anthropic".into()
                } else {
                    "openai".into()
                },
            ),
            (
                "provider",
                if provider_value.is_empty() {
                    channel["provider"].as_str().unwrap_or("openai").to_owned()
                } else {
                    provider_value
                },
            ),
        ]);
        if let Some(mapping) = binding.get("env").and_then(Value::as_object) {
            for (env_name, value_name) in mapping {
                if let Some(value) = value_name
                    .as_str()
                    .and_then(|value_name| values.get(value_name))
                {
                    environment.insert(env_name.clone(), value.clone());
                }
            }
        }
        if let Some(template) = binding.get("configTemplate") {
            let mut rendered = BTreeMap::new();
            if let Some(mapping) = template.get("values").and_then(Value::as_object) {
                for (pointer, slot) in mapping {
                    if let Some(value) = slot.as_str().and_then(|slot| values.get(slot)) {
                        rendered.insert(pointer.clone(), Value::String(value.clone()));
                    }
                }
            }
            if apply_config_template(template, &rendered, version_dir, data_dir)? {
                rendered_version_template = true;
            }
        }
    }
    if rendered_version_template {
        environment.insert(
            "CSAI_PLUGIN_MODEL_CONFIG_DIR".into(),
            version_dir.join(".csai-model").display().to_string(),
        );
    }
    Ok(environment)
}

fn find_free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|_| "plugin_install_failed".to_owned())?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|_| "plugin_install_failed".to_owned())
}

fn native_entrypoint(
    manifest: &Value,
    plan: &Value,
    version_dir: &FsPath,
) -> Result<PathBuf, String> {
    let mut entrypoint = manifest
        .pointer("/launch/entrypoint")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if plan["artifact"]["driver"].as_str() == Some("release")
        && let Some(distribution) = distribution_by_driver(manifest, "release")
    {
        let url = text(&plan["artifact"], "assetURL");
        if let Some(asset) = distribution
            .get("assets")
            .and_then(Value::as_array)
            .and_then(|assets| assets.iter().find(|asset| text(asset, "url") == url))
        {
            let configured = text(asset, "entrypoint");
            if !configured.is_empty() {
                entrypoint = configured;
            }
        }
    }
    if entrypoint.is_empty() {
        return Err("plugin_artifact_unavailable".into());
    }
    let path = version_dir.join(entrypoint);
    if !path.exists() {
        return Err("plugin_artifact_unavailable".into());
    }
    Ok(path)
}

async fn health_check_url(url: &str, ready_header_check: bool, ready_token: Option<&str>) -> bool {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build();
    let Ok(client) = client else {
        return false;
    };
    let Ok(response) = client.get(url).send().await else {
        return false;
    };
    if response.status().as_u16() >= 500 {
        return false;
    }
    if ready_header_check {
        let expected = ready_token.unwrap_or_default();
        return response
            .headers()
            .get("x-csai-plugin-ready")
            .and_then(|value| value.to_str().ok())
            == Some(expected);
    }
    true
}

async fn wait_for_health(
    state: &AppState,
    install_id: &str,
    port: u16,
    manifest: &Value,
    ready_token: Option<&str>,
) -> Result<(), String> {
    let health_path = manifest
        .pointer("/web/healthPath")
        .and_then(Value::as_str)
        .unwrap_or("/");
    let ready_header = manifest
        .pointer("/web/readyHeaderCheck")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let url = format!("http://127.0.0.1:{port}{health_path}");
    for _ in 0..30 {
        if health_check_url(&url, ready_header, ready_token).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    append_plugin_log(state, install_id, &format!("Health check failed for {url}"))
        .await
        .ok();
    Err("plugin_install_failed".into())
}

fn spawn_log_reader<R>(
    state: AppState,
    install_id: String,
    reader: R,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            append_plugin_log(&state, &install_id, &line).await.ok();
        }
    })
}

async fn start_native_plugin(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    plan: &Value,
    version_dir: &FsPath,
    generation: i64,
) -> Result<u16, String> {
    let entrypoint = native_entrypoint(manifest, plan, version_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(&entrypoint) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(permissions.mode() | 0o700);
            let _ = std::fs::set_permissions(&entrypoint, permissions);
        }
    }
    let data_dir = plugin_root(state)
        .join("installs")
        .join(install_id)
        .join("data");
    std::fs::create_dir_all(&data_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    let secrets = load_or_create_plugin_secrets(state, install_id, manifest)?;
    let port = find_free_port()?;
    let listen_host = "127.0.0.1";
    let web_base_path = manifest
        .pointer("/web/entryPath")
        .and_then(Value::as_str)
        .unwrap_or("/");
    let mut environment = HashMap::new();
    environment.insert("CSAI_PLUGIN_INSTALL_ID".into(), install_id.to_owned());
    environment.insert(
        "CSAI_DATA_DIR".into(),
        data_dir.to_string_lossy().to_string(),
    );
    environment.insert("CSAI_LISTEN_HOST".into(), listen_host.into());
    environment.insert("CSAI_LISTEN_PORT".into(), port.to_string());
    if let Some(static_env) = manifest
        .pointer("/launch/staticEnv")
        .and_then(Value::as_object)
    {
        for (key, value) in static_env {
            if let Some(value) = value.as_str() {
                environment.insert(key.clone(), value.to_owned());
            }
        }
    }
    if let Some(runtime_env) = manifest.pointer("/launch/env").and_then(Value::as_object) {
        for (key, value) in runtime_env {
            if let Some(token) = value.as_str() {
                environment.insert(
                    key.clone(),
                    runtime_env_value(token, listen_host, port, &data_dir, web_base_path),
                );
            }
        }
    }
    if let Some(secret_env) = manifest
        .pointer("/launch/secretEnv")
        .and_then(Value::as_object)
    {
        for (key, definition) in secret_env {
            let raw = resolve_secret_env(definition, &secrets, manifest)
                .ok_or_else(|| "plugin_install_failed".to_owned())?;
            environment.insert(
                key.clone(),
                placeholder_secret_env(definition, &raw, &data_dir)?,
            );
        }
    }
    let origin = format!("http://127.0.0.1:{}", state.config.server.port);
    environment.extend(
        prepare_gateway_env(
            state,
            install_id,
            manifest,
            generation,
            &origin,
            version_dir,
            &data_dir,
        )
        .await?,
    );
    let ready_token =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes());
    environment.insert("CSAI_PLUGIN_READY_TOKEN".into(), ready_token.clone());
    let work_dir = manifest
        .pointer("/launch/workDir")
        .and_then(Value::as_str)
        .map(|value| version_dir.join(value))
        .unwrap_or_else(|| version_dir.to_path_buf());
    let args = manifest
        .pointer("/launch/args")
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut command = Command::new(&entrypoint);
    command
        .args(args)
        .current_dir(&work_dir)
        .envs(&environment)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    stop_native_process(state, install_id).await?;
    let mut child = command
        .spawn()
        .map_err(|_| "plugin_install_failed".to_owned())?;
    if let Some(stdout) = child.stdout.take() {
        spawn_log_reader(state.clone(), install_id.to_owned(), stdout);
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_log_reader(state.clone(), install_id.to_owned(), stderr);
    }
    state.plugin_runtime.processes.lock().await.insert(
        install_id.to_owned(),
        RunningProcess {
            child,
            ready_token: Some(ready_token.clone()),
        },
    );
    if let Err(code) = wait_for_health(state, install_id, port, manifest, Some(&ready_token)).await
    {
        let _ = stop_native_process(state, install_id).await;
        return Err(code);
    }
    Ok(port)
}

async fn load_version_bundle(
    state: &AppState,
    install_id: &str,
    version_id: &str,
) -> Result<(Value, Value, PathBuf, String), String> {
    if version_id.trim().is_empty() {
        return Err("plugin_artifact_unavailable".into());
    }
    let row = sqlx::query(
        "SELECT manifest_json, plan_json, storage_key, driver FROM plugin_versions WHERE install_id = ? AND id = ?",
    )
    .bind(install_id)
    .bind(version_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?
    .ok_or_else(|| "plugin_artifact_unavailable".to_owned())?;
    let manifest: Value = serde_json::from_str(&row.get::<String, _>("manifest_json"))
        .map_err(|_| "plugin_install_failed".to_owned())?;
    let plan_raw = row.get::<String, _>("plan_json");
    let plan: Value = if plan_raw.trim().is_empty() {
        json!({"artifact": {"driver": row.get::<String, _>("driver")}})
    } else {
        serde_json::from_str(&plan_raw).map_err(|_| "plugin_install_failed".to_owned())?
    };
    Ok((
        manifest,
        plan,
        PathBuf::from(row.get::<String, _>("storage_key")),
        row.get::<String, _>("driver"),
    ))
}

async fn mark_install_starting(state: &AppState, install_id: &str) -> Result<i64, String> {
    let current = sqlx::query_scalar::<_, i64>(
        "SELECT generation FROM plugin_installs WHERE id = ? AND observed_state <> 'removed'",
    )
    .bind(install_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?
    .ok_or_else(|| "plugin_record_not_found".to_owned())?;
    let generation = current + 1;
    sqlx::query(
        "UPDATE plugin_installs SET desired_state = 'running', observed_state = 'starting', generation = ?, last_error_code = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(generation)
    .bind(sqlite_time_now())
    .bind(install_id)
    .execute(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?;
    Ok(generation)
}

async fn mark_install_healthy(
    state: &AppState,
    install_id: &str,
    version_id: Option<&str>,
    port: u16,
) -> Result<(), String> {
    let endpoint = format!("http://127.0.0.1:{port}");
    let now = sqlite_time_now();
    if let Some(version_id) = version_id {
        sqlx::query(
            "UPDATE plugin_installs SET active_version_id = ?, desired_state = 'running', observed_state = 'healthy', endpoint_ref = ?, observed_port = ?, last_error_code = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(version_id)
        .bind(&endpoint)
        .bind(i64::from(port))
        .bind(&now)
        .bind(install_id)
        .execute(state.db.pool())
        .await
        .map_err(|_| "plugin_install_failed".to_owned())?;
    } else {
        sqlx::query(
            "UPDATE plugin_installs SET desired_state = 'running', observed_state = 'healthy', endpoint_ref = ?, observed_port = ?, last_error_code = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(&endpoint)
        .bind(i64::from(port))
        .bind(&now)
        .bind(install_id)
        .execute(state.db.pool())
        .await
        .map_err(|_| "plugin_install_failed".to_owned())?;
    }
    Ok(())
}

async fn run_install_operation(
    state: &AppState,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<(), String> {
    let kind = row.get::<String, _>("kind");
    let install_id = row.get::<String, _>("install_id");
    let version_id = row.get::<String, _>("version_id");
    let (manifest, plan, version_dir, driver) =
        load_version_bundle(state, &install_id, &version_id).await?;
    let install = sqlx::query(
        "SELECT desired_state, observed_state, active_version_id FROM plugin_installs WHERE id = ?",
    )
    .bind(&install_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?
    .ok_or_else(|| "plugin_record_not_found".to_owned())?;
    let old_desired = install.get::<String, _>("desired_state");
    let old_version_id = install
        .try_get::<Option<String>, _>("active_version_id")
        .ok()
        .flatten()
        .filter(|value| !value.trim().is_empty());
    std::fs::create_dir_all(&version_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    append_plugin_log(
        state,
        &install_id,
        &format!("Preparing plugin version with {driver} driver"),
    )
    .await
    .ok();
    prepare_version_artifact(state, &install_id, &manifest, &plan, &version_dir, &driver).await?;
    let install_root = plugin_install_root(state, &install_id);
    if kind == "upgrade" {
        snapshot_plugin_data(&install_root, &version_id)?;
        mark_install_stopping(state, &install_id).await?;
        if stop_plugin_versions(state, &install_id, false)
            .await
            .is_err()
        {
            return Err("plugin_cleanup_pending".into());
        }
    }
    let generation = mark_install_starting(state, &install_id).await?;
    let port = match start_loaded_version(
        state,
        &install_id,
        &manifest,
        &plan,
        &version_dir,
        &driver,
        generation,
    )
    .await
    {
        Ok(port) => port,
        Err(error) => {
            let cleanup_ok = stop_plugin_versions(state, &install_id, false)
                .await
                .is_ok();
            if kind == "upgrade" {
                let restore_ok = restore_plugin_data(&install_root, &version_id).is_ok();
                if cleanup_ok && restore_ok {
                    if old_desired == "running"
                        && let Some(old_version_id) = old_version_id.as_deref()
                    {
                        match reload_and_start_version(state, &install_id, old_version_id).await {
                            Ok(()) => {
                                append_plugin_log(
                                    state,
                                    &install_id,
                                    "Previous plugin version restored",
                                )
                                .await
                                .ok();
                                return Err("plugin_upgrade_failed".into());
                            }
                            Err(()) => {
                                let _ = stop_plugin_versions(state, &install_id, false).await;
                                return Err("plugin_cleanup_pending".into());
                            }
                        }
                    }
                    if let Some(old_version_id) = old_version_id.as_deref() {
                        let _ = sqlx::query(
                            "UPDATE plugin_installs SET active_version_id = ?, desired_state = ?, observed_state = 'stopped', endpoint_ref = NULL, observed_port = NULL, last_error_code = ?, updated_at = ? WHERE id = ?",
                        )
                        .bind(old_version_id)
                        .bind(if old_desired == "running" { "stopped" } else { old_desired.as_str() })
                        .bind(&error)
                        .bind(sqlite_time_now())
                        .bind(&install_id)
                        .execute(state.db.pool())
                        .await;
                    }
                    return Err("plugin_upgrade_failed".into());
                }
                return Err("plugin_cleanup_pending".into());
            }
            if cleanup_ok {
                return Err(error);
            }
            return Err("plugin_cleanup_pending".into());
        }
    };
    mark_install_healthy(state, &install_id, Some(&version_id), port).await?;
    append_plugin_log(
        state,
        &install_id,
        &format!("Plugin is healthy on 127.0.0.1:{port}"),
    )
    .await
    .ok();
    Ok(())
}

async fn run_start_operation(state: &AppState, install_id: &str) -> Result<(), String> {
    let install = install_runtime_row(state, install_id)
        .await
        .map_err(|_| "plugin_record_not_found".to_owned())?;
    let version_id = install
        .try_get::<Option<String>, _>("active_version_id")
        .ok()
        .flatten()
        .ok_or_else(|| "plugin_artifact_unavailable".to_owned())?;
    let (manifest, plan, version_dir, driver) =
        load_version_bundle(state, install_id, &version_id).await?;
    let observed = install.get::<String, _>("observed_state");
    let observed_port = install
        .try_get::<Option<i64>, _>("observed_port")
        .ok()
        .flatten()
        .unwrap_or_default();
    if observed == "healthy"
        && (1..=u16::MAX as i64).contains(&observed_port)
        && version_health_ok(state, install_id, &manifest, observed_port as u16).await
    {
        return Ok(());
    }
    if stop_plugin_versions(state, install_id, false)
        .await
        .is_err()
    {
        return Err("plugin_cleanup_pending".into());
    }
    let generation = mark_install_starting(state, install_id).await?;
    let port = match start_loaded_version(
        state,
        install_id,
        &manifest,
        &plan,
        &version_dir,
        &driver,
        generation,
    )
    .await
    {
        Ok(port) => port,
        Err(error) => {
            if stop_plugin_versions(state, install_id, false)
                .await
                .is_err()
            {
                return Err("plugin_cleanup_pending".into());
            }
            return Err(error);
        }
    };
    mark_install_healthy(state, install_id, None, port).await?;
    Ok(())
}

async fn run_stop_operation(
    state: &AppState,
    install_id: &str,
    _purge_data: bool,
) -> Result<(), String> {
    mark_install_stopping(state, install_id).await?;
    if stop_plugin_versions(state, install_id, false)
        .await
        .is_err()
    {
        return Err("plugin_cleanup_pending".into());
    }
    let _ = sqlx::query("DELETE FROM plugin_embed_sessions WHERE install_id = ?")
        .bind(install_id)
        .execute(state.db.pool())
        .await;
    let _ = sqlx::query("DELETE FROM plugin_embed_tickets WHERE install_id = ?")
        .bind(install_id)
        .execute(state.db.pool())
        .await;
    sqlx::query("DELETE FROM plugin_gateway_keys WHERE install_id = ?")
        .bind(install_id)
        .execute(state.db.pool())
        .await
        .map_err(|_| "plugin_install_failed".to_owned())?;
    sqlx::query(
        "UPDATE plugin_installs SET desired_state = 'stopped', observed_state = 'stopped', endpoint_ref = NULL, observed_port = NULL, last_error_code = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(install_id)
    .execute(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?;
    Ok(())
}

async fn run_uninstall_operation(
    state: &AppState,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<(), String> {
    let install_id = row.get::<String, _>("install_id");
    let purge = row.get::<i64, _>("purge_data") != 0;
    mark_install_stopping(state, &install_id).await?;
    if stop_plugin_versions(state, &install_id, true)
        .await
        .is_err()
    {
        return Err("plugin_cleanup_pending".into());
    }
    sqlx::query("DELETE FROM plugin_gateway_keys WHERE install_id = ?")
        .bind(&install_id)
        .execute(state.db.pool())
        .await
        .map_err(|_| "plugin_install_failed".to_owned())?;
    if purge {
        let root = plugin_install_root(state, &install_id);
        if root.exists() {
            std::fs::remove_dir_all(&root).map_err(|_| "plugin_cleanup_pending".to_owned())?;
        }
    }
    sqlx::query(
        "UPDATE plugin_installs SET desired_state = 'removed', observed_state = 'removed', active_version_id = NULL, endpoint_ref = NULL, observed_port = NULL, last_error_code = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(&install_id)
    .execute(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?;
    Ok(())
}

async fn prepare_version_artifact(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    plan: &Value,
    version_dir: &PathBuf,
    driver: &str,
) -> Result<(), String> {
    match driver {
        "release" | "git" => {
            prepare_native_artifact(state, install_id, manifest, plan, version_dir).await
        }
        "container" => ensure_docker_available().await,
        _ => Err("plugin_artifact_unavailable".into()),
    }
}

async fn start_loaded_version(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    plan: &Value,
    version_dir: &PathBuf,
    driver: &str,
    generation: i64,
) -> Result<u16, String> {
    match driver {
        "release" | "git" => {
            start_native_plugin(state, install_id, manifest, plan, version_dir, generation).await
        }
        "container" => {
            start_container_plugin(state, install_id, manifest, plan, version_dir, generation).await
        }
        _ => Err("plugin_artifact_unavailable".into()),
    }
}

async fn reload_and_start_version(
    state: &AppState,
    install_id: &str,
    version_id: &str,
) -> Result<(), ()> {
    let (manifest, plan, version_dir, driver) = load_version_bundle(state, install_id, version_id)
        .await
        .map_err(|_| ())?;
    let generation = mark_install_starting(state, install_id)
        .await
        .map_err(|_| ())?;
    let port = start_loaded_version(
        state,
        install_id,
        &manifest,
        &plan,
        &version_dir,
        &driver,
        generation,
    )
    .await
    .map_err(|_| ())?;
    mark_install_healthy(state, install_id, Some(version_id), port)
        .await
        .map_err(|_| ())
}

async fn stop_plugin_versions(
    state: &AppState,
    install_id: &str,
    remove_versions: bool,
) -> Result<(), String> {
    stop_native_process(state, install_id).await?;
    let versions = sqlx::query(
        "SELECT id, driver, storage_key FROM plugin_versions WHERE install_id = ? ORDER BY created_at DESC",
    )
    .bind(install_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(|_| "plugin_cleanup_pending".to_owned())?;
    for version in &versions {
        if version.get::<String, _>("driver") != "container" {
            continue;
        }
        let version_dir = PathBuf::from(version.get::<String, _>("storage_key"));
        let compose = version_dir.join("compose.yaml");
        if !compose.exists() {
            continue;
        }
        ensure_docker_available().await?;
        run_command_logged(
            state,
            install_id,
            "docker",
            &[
                "compose".into(),
                "-f".into(),
                compose.to_string_lossy().to_string(),
                "down".into(),
                "--remove-orphans".into(),
            ],
            Some(&version_dir),
            Duration::from_secs(180),
        )
        .await?;
    }
    if remove_versions {
        for version in &versions {
            let version_dir = PathBuf::from(version.get::<String, _>("storage_key"));
            if version_dir.as_os_str().is_empty() || !version_dir.exists() {
                continue;
            }
            std::fs::remove_dir_all(&version_dir)
                .map_err(|_| "plugin_cleanup_pending".to_owned())?;
        }
    }
    Ok(())
}

async fn version_health_ok(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    port: u16,
) -> bool {
    let health_path = manifest
        .pointer("/web/healthPath")
        .and_then(Value::as_str)
        .unwrap_or("/");
    let ready_header = manifest
        .pointer("/web/readyHeaderCheck")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ready_token = if ready_header {
        state
            .plugin_runtime
            .processes
            .lock()
            .await
            .get(install_id)
            .and_then(|process| process.ready_token.clone())
    } else {
        None
    };
    health_check_url(
        &format!("http://127.0.0.1:{port}{health_path}"),
        ready_header,
        ready_token.as_deref(),
    )
    .await
}

async fn mark_install_stopping(state: &AppState, install_id: &str) -> Result<(), String> {
    sqlx::query(
        "UPDATE plugin_installs SET observed_state = 'stopping', endpoint_ref = NULL, observed_port = NULL, last_error_code = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(install_id)
    .execute(state.db.pool())
    .await
    .map_err(|_| "plugin_install_failed".to_owned())?;
    Ok(())
}

async fn reconcile_plugin_runtime(state: &AppState, start: bool) {
    let interrupted = sqlx::query(
        "SELECT id, install_id, kind, version_id FROM plugin_operations WHERE status = 'running'",
    )
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for operation in &interrupted {
        let _ = sqlx::query(
            "UPDATE plugin_operations SET status = 'failed', checkpoint = 'failed', error_code = 'plugin_operation_interrupted', lease_owner = NULL, lease_until = NULL, updated_at = ? WHERE id = ? AND status = 'running'",
        )
        .bind(sqlite_time_now())
        .bind(operation.get::<String, _>("id"))
        .execute(state.db.pool())
        .await;
    }
    let installs = sqlx::query(
        "SELECT id, desired_state, observed_state, active_version_id FROM plugin_installs \
         WHERE observed_state NOT IN ('stopped', 'removed') OR desired_state = 'running'",
    )
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for install in installs {
        let install_id = install.get::<String, _>("id");
        let desired = install.get::<String, _>("desired_state");
        let observed = install.get::<String, _>("observed_state");
        let mut active_version = install
            .try_get::<Option<String>, _>("active_version_id")
            .ok()
            .flatten()
            .filter(|value| !value.trim().is_empty());
        let interrupted_upgrade = interrupted.iter().find(|operation| {
            operation.get::<String, _>("install_id") == install_id
                && operation.get::<String, _>("kind") == "upgrade"
        });
        let interrupted_install = interrupted.iter().find(|operation| {
            operation.get::<String, _>("install_id") == install_id
                && operation.get::<String, _>("kind") == "install"
        });
        if active_version.is_none()
            && let Some(operation) = interrupted_install
        {
            let version_id = operation.get::<String, _>("version_id");
            if !version_id.trim().is_empty() {
                active_version = Some(version_id);
            }
        }
        if stop_plugin_versions(state, &install_id, false)
            .await
            .is_err()
        {
            let _ = sqlx::query(
                "UPDATE plugin_installs SET observed_state = 'cleanup_pending', endpoint_ref = NULL, observed_port = NULL, last_error_code = 'plugin_cleanup_pending', updated_at = ? WHERE id = ?",
            )
            .bind(sqlite_time_now())
            .bind(&install_id)
            .execute(state.db.pool())
            .await;
            continue;
        }
        let mut restore_version = interrupted_upgrade
            .map(|operation| operation.get::<String, _>("version_id"))
            .filter(|value| !value.trim().is_empty());
        if restore_version.is_none() && observed == "cleanup_pending" {
            restore_version = sqlx::query_scalar::<_, String>(
                "SELECT version_id FROM plugin_operations WHERE install_id = ? AND status = 'failed' AND kind = 'upgrade' AND version_id <> '' ORDER BY updated_at DESC, id DESC LIMIT 1",
            )
            .bind(&install_id)
            .fetch_optional(state.db.pool())
            .await
            .ok()
            .flatten();
        }
        if let Some(version_id) = restore_version
            && restore_plugin_data(&plugin_install_root(state, &install_id), &version_id).is_err()
        {
            let _ = sqlx::query(
                "UPDATE plugin_installs SET observed_state = 'cleanup_pending', endpoint_ref = NULL, observed_port = NULL, last_error_code = 'plugin_cleanup_pending', updated_at = ? WHERE id = ?",
            )
            .bind(sqlite_time_now())
            .bind(&install_id)
            .execute(state.db.pool())
            .await;
            continue;
        }
        let _ = sqlx::query(
            "UPDATE plugin_installs SET observed_state = 'stopped', active_version_id = ?, endpoint_ref = NULL, observed_port = NULL, last_error_code = NULL, updated_at = ? WHERE id = ? AND observed_state <> 'removed'",
        )
        .bind(active_version.as_deref())
        .bind(sqlite_time_now())
        .bind(&install_id)
        .execute(state.db.pool())
        .await;
        if start
            && desired == "running"
            && let Some(version_id) = active_version.as_deref()
        {
            if load_version_bundle(state, &install_id, version_id)
                .await
                .is_err()
            {
                let _ = sqlx::query(
                    "UPDATE plugin_installs SET observed_state = 'stopped', last_error_code = 'plugin_recovery_unavailable', updated_at = ? WHERE id = ?",
                )
                .bind(sqlite_time_now())
                .bind(&install_id)
                .execute(state.db.pool())
                .await;
                continue;
            }
            if reload_and_start_version(state, &install_id, version_id)
                .await
                .is_err()
            {
                let cleanup_ok = stop_plugin_versions(state, &install_id, false)
                    .await
                    .is_ok();
                let _ = sqlx::query(
                    "UPDATE plugin_installs SET observed_state = ?, endpoint_ref = NULL, observed_port = NULL, last_error_code = ?, updated_at = ? WHERE id = ?",
                )
                .bind(if cleanup_ok {
                    "failed"
                } else {
                    "cleanup_pending"
                })
                .bind(if cleanup_ok {
                    "plugin_recovery_failed"
                } else {
                    "plugin_cleanup_pending"
                })
                .bind(sqlite_time_now())
                .bind(&install_id)
                .execute(state.db.pool())
                .await;
            }
        }
    }
}

async fn observe_plugin_runtime(state: &AppState) {
    let installs = sqlx::query(
        "SELECT id, active_version_id, observed_port FROM plugin_installs WHERE observed_state = 'healthy' AND active_version_id IS NOT NULL",
    )
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for install in installs {
        let install_id = install.get::<String, _>("id");
        let version_id = install.get::<String, _>("active_version_id");
        let port = install
            .try_get::<Option<i64>, _>("observed_port")
            .ok()
            .flatten()
            .unwrap_or_default();
        let healthy = if !(1..=u16::MAX as i64).contains(&port) {
            false
        } else if let Ok((manifest, _, _, _)) =
            load_version_bundle(state, &install_id, &version_id).await
        {
            version_health_ok(state, &install_id, &manifest, port as u16).await
        } else {
            false
        };
        if !healthy {
            let _ = sqlx::query(
                "UPDATE plugin_installs SET observed_state = 'degraded', endpoint_ref = NULL, observed_port = NULL, last_error_code = 'plugin_runtime_unhealthy', updated_at = ? WHERE id = ? AND observed_state = 'healthy'",
            )
            .bind(sqlite_time_now())
            .bind(&install_id)
            .execute(state.db.pool())
            .await;
        }
    }
}

async fn read_log_entries(
    state: &AppState,
    install_id: &str,
    after: i64,
    limit: usize,
) -> Result<Vec<Value>, String> {
    let rows = sqlx::query(
        "SELECT id, message, created_at FROM plugin_runtime_logs WHERE install_id = ? AND id > ? ORDER BY id ASC LIMIT ?",
    )
    .bind(install_id)
    .bind(after)
    .bind(limit as i64)
    .fetch_all(state.db.pool())
    .await
    .map_err(|_| "plugin_storage_error".to_owned())?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "message": row.get::<String, _>("message"),
                "created_at": row.get::<String, _>("created_at"),
            })
        })
        .collect())
}

async fn read_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(install_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    authorize_install(&state, &authenticated, &install_id).await?;
    install_runtime_row(&state, &install_id).await?;
    let cursor = query
        .get("after")
        .map(String::as_str)
        .or_else(|| {
            headers
                .get("last-event-id")
                .and_then(|value| value.to_str().ok())
        })
        .unwrap_or("0");
    let after = cursor
        .parse::<i64>()
        .ok()
        .filter(|value| *value >= 0)
        .ok_or_else(|| ApiError::UnprocessableEntity("plugin_invalid_log_cursor".into()))?;
    let limit = query
        .get("limit")
        .map(String::as_str)
        .unwrap_or("100")
        .parse::<usize>()
        .ok()
        .filter(|value| (1..=200).contains(value))
        .ok_or_else(|| ApiError::UnprocessableEntity("plugin_invalid_log_cursor".into()))?;
    let accepts_sse = headers
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    if !accepts_sse {
        let items = read_log_entries(&state, &install_id, after, limit)
            .await
            .map_err(|_| ApiError::Internal("plugin log read failed".into()))?;
        let next_cursor = items
            .last()
            .and_then(|item| item["id"].as_i64())
            .unwrap_or(after);
        return Ok(Json(json!({"items": items, "next_cursor": next_cursor})).into_response());
    }

    let (tx, rx) = mpsc::channel::<Result<String, Infallible>>(32);
    let task_state = state.clone();
    let task_install_id = install_id.clone();
    tokio::spawn(async move {
        if tx.send(Ok(": connected\n\n".to_owned())).await.is_err() {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut heartbeat = Instant::now();
        let mut cursor = after;
        loop {
            if Instant::now() >= deadline || tx.is_closed() {
                break;
            }
            match read_log_entries(&task_state, &task_install_id, cursor, limit).await {
                Ok(entries) => {
                    for entry in entries {
                        cursor = entry["id"].as_i64().unwrap_or(cursor);
                        let frame = format!("id: {cursor}\nevent: log\ndata: {entry}\n\n");
                        if tx.send(Ok(frame)).await.is_err() {
                            return;
                        }
                    }
                }
                Err(_) => break,
            }
            if heartbeat.elapsed() >= Duration::from_secs(15) {
                if tx.send(Ok(": keep-alive\n\n".to_owned())).await.is_err() {
                    return;
                }
                heartbeat = Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .header("cache-control", "no-store")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .map_err(|_| ApiError::Internal("failed to build log stream".into()))
}

async fn ensure_docker_available() -> Result<(), String> {
    let version = Command::new("docker").arg("version").output().await;
    match version {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("docker_cli_missing".into());
        }
        Err(_) => return Err("docker_daemon_unavailable".into()),
        Ok(output) if !output.status.success() => {
            return Err("docker_daemon_unavailable".into());
        }
        Ok(_) => {}
    }
    match Command::new("docker")
        .args(["compose", "version"])
        .output()
        .await
    {
        Ok(output) if output.status.success() => Ok(()),
        _ => Err("docker_compose_missing".into()),
    }
}

fn container_secret_env(
    definition: &Value,
    secrets: &BTreeMap<String, String>,
    manifest: &Value,
    data_dir: &FsPath,
) -> Result<String, String> {
    if text(definition, "kind") == "file" {
        let directory = data_dir.join("secret-files");
        std::fs::create_dir_all(&directory).map_err(|_| "plugin_install_failed".to_owned())?;
        let secret_ref = text(definition, "secretRef");
        let path = directory.join(format!("{secret_ref}.secret"));
        let value = secrets
            .get(&secret_ref)
            .ok_or_else(|| "plugin_install_failed".to_owned())?;
        crate::atomic_fs::write_atomic(&path, value.as_bytes(), true)
            .map_err(|_| "plugin_install_failed".to_owned())?;
        return Ok(format!("/data/secret-files/{secret_ref}.secret"));
    }
    resolve_secret_env(definition, secrets, manifest)
        .ok_or_else(|| "plugin_install_failed".to_owned())
}

async fn start_container_plugin(
    state: &AppState,
    install_id: &str,
    manifest: &Value,
    plan: &Value,
    version_dir: &PathBuf,
    generation: i64,
) -> Result<u16, String> {
    ensure_docker_available().await?;
    let distribution = distribution_by_driver(manifest, "container")
        .ok_or_else(|| "plugin_artifact_unavailable".to_owned())?;
    let manifest_services = distribution
        .get("services")
        .and_then(Value::as_array)
        .ok_or_else(|| "plugin_artifact_unavailable".to_owned())?;
    let lock_services = plan
        .pointer("/artifact/services")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let root = plugin_root(state);
    let data_dir = root.join("installs").join(install_id).join("data");
    std::fs::create_dir_all(&data_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    std::fs::create_dir_all(version_dir).map_err(|_| "plugin_install_failed".to_owned())?;
    let secrets = load_or_create_plugin_secrets(state, install_id, manifest)?;
    let web_service = manifest_services
        .iter()
        .find(|service| text(service, "role") == "web")
        .ok_or_else(|| "plugin_artifact_unavailable".to_owned())?;
    let web_port = find_free_port()?;
    let web_container_port = web_service
        .get("containerPort")
        .and_then(Value::as_u64)
        .unwrap_or(80) as u16;
    let origin = format!("http://host.docker.internal:{}", state.config.server.port);
    let gateway_env = prepare_gateway_env(
        state,
        install_id,
        manifest,
        generation,
        &origin,
        version_dir,
        &data_dir,
    )
    .await?;
    let entry_path = manifest
        .pointer("/web/entryPath")
        .and_then(Value::as_str)
        .unwrap_or("/");
    let mut compose_services = serde_json::Map::new();
    for service in manifest_services {
        let name = text(service, "name");
        let role = text(service, "role");
        let container_port = service
            .get("containerPort")
            .and_then(Value::as_u64)
            .unwrap_or(80);
        let locked = lock_services
            .iter()
            .find(|locked| text(locked, "name") == name);
        let image = locked
            .and_then(|locked| {
                let repository = text(locked, "repository");
                let digest = text(locked, "manifestDigest");
                (!repository.is_empty() && !digest.is_empty())
                    .then(|| format!("{repository}@{digest}"))
            })
            .unwrap_or_else(|| text(service, "image"));
        let mut environment = serde_json::Map::new();
        if let Some(static_env) = service.get("staticEnv").and_then(Value::as_object) {
            for (key, value) in static_env {
                if let Some(value) = value.as_str() {
                    environment.insert(key.clone(), json!(value));
                }
            }
        }
        if let Some(runtime_env) = service.get("env").and_then(Value::as_object) {
            for (key, token) in runtime_env {
                if let Some(token) = token.as_str() {
                    environment.insert(
                        key.clone(),
                        json!(runtime_env_value(
                            token,
                            "0.0.0.0",
                            container_port as u16,
                            FsPath::new("/data"),
                            entry_path,
                        )),
                    );
                }
            }
        }
        if let Some(secret_env) = service.get("secretEnv").and_then(Value::as_object) {
            for (key, definition) in secret_env {
                let value = container_secret_env(definition, &secrets, manifest, &data_dir)?;
                environment.insert(key.clone(), json!(value));
            }
        }
        if role == "web" {
            for (key, value) in &gateway_env {
                environment.insert(key.clone(), json!(value));
            }
        }
        let mut compose_service = serde_json::Map::new();
        compose_service.insert("image".into(), json!(image));
        if !environment.is_empty() {
            compose_service.insert("environment".into(), Value::Object(environment));
        }
        let mut volumes = vec![json!(format!("{}:/data", data_dir.display()))];
        if let Some(data_volumes) = service.get("dataVolumes").and_then(Value::as_array) {
            for volume in data_volumes {
                let volume_name = text(volume, "name");
                let mount_path = text(volume, "mountPath");
                let host_path = data_dir.join("volumes").join(&volume_name);
                std::fs::create_dir_all(&host_path)
                    .map_err(|_| "plugin_install_failed".to_owned())?;
                volumes.push(json!(format!("{}:{}", host_path.display(), mount_path)));
            }
        }
        if let Some(config_mounts) = service.get("configMounts").and_then(Value::as_array) {
            for mount in config_mounts {
                let source = version_dir.join(text(mount, "source"));
                volumes.push(json!(format!(
                    "{}:{}",
                    source.display(),
                    text(mount, "mountPath")
                )));
            }
        }
        compose_service.insert("volumes".into(), Value::Array(volumes));
        if role == "web" {
            compose_service.insert(
                "ports".into(),
                json!([format!("127.0.0.1:{web_port}:{web_container_port}")]),
            );
            compose_service.insert(
                "extra_hosts".into(),
                json!(["host.docker.internal:host-gateway"]),
            );
        }
        if let Some(depends_on) = service.get("depends_on").and_then(Value::as_object) {
            compose_service.insert("depends_on".into(), Value::Object(depends_on.clone()));
        }
        if let Some(resources) = service.get("resources") {
            if let Some(memory) = resources.get("memoryMiB").and_then(Value::as_u64) {
                compose_service.insert("mem_limit".into(), json!(format!("{memory}m")));
            }
            if let Some(pids) = resources.get("pids").and_then(Value::as_u64) {
                compose_service.insert("pids_limit".into(), json!(pids));
            }
        }
        if let Some(healthcheck) = service.get("healthcheck") {
            let kind = text(healthcheck, "kind");
            let test = match kind.as_str() {
                "exec" => {
                    let mut command = vec![json!("CMD")];
                    if let Some(argv) = healthcheck.get("argv").and_then(Value::as_array) {
                        command.extend(argv.iter().cloned());
                    }
                    command
                }
                "tcp" => json!([
                    "CMD-SHELL",
                    format!("nc -z 127.0.0.1 {container_port} || exit 1")
                ])
                .as_array()
                .cloned()
                .unwrap_or_default(),
                "http" => {
                    let path = text(healthcheck, "path");
                    let url = format!("http://127.0.0.1:{container_port}{path}");
                    json!([
                        "CMD-SHELL",
                        format!(
                            "wget -q -O /dev/null {url} 2>/dev/null || curl -fsS {url} >/dev/null"
                        )
                    ])
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                }
                _ => Vec::new(),
            };
            if !test.is_empty() {
                let mut check = serde_json::Map::new();
                check.insert("test".into(), Value::Array(test));
                check.insert(
                    "interval".into(),
                    json!(format!(
                        "{}s",
                        healthcheck
                            .get("intervalSeconds")
                            .and_then(Value::as_u64)
                            .unwrap_or(5)
                    )),
                );
                check.insert(
                    "timeout".into(),
                    json!(format!(
                        "{}s",
                        healthcheck
                            .get("timeoutSeconds")
                            .and_then(Value::as_u64)
                            .unwrap_or(3)
                    )),
                );
                check.insert(
                    "retries".into(),
                    json!(
                        healthcheck
                            .get("retries")
                            .and_then(Value::as_u64)
                            .unwrap_or(5)
                    ),
                );
                if let Some(start_period) = healthcheck
                    .get("startPeriodSeconds")
                    .and_then(Value::as_u64)
                {
                    check.insert("start_period".into(), json!(format!("{start_period}s")));
                }
                compose_service.insert("healthcheck".into(), Value::Object(check));
            }
        }
        compose_services.insert(name, Value::Object(compose_service));
    }
    let compose = json!({
        "name": format!("csai-plugin-{install_id}"),
        "services": Value::Object(compose_services),
    });
    let compose_path = version_dir.join("compose.yaml");
    let raw = serde_yaml::to_string(&compose).map_err(|_| "plugin_install_failed".to_owned())?;
    crate::atomic_fs::write_atomic(&compose_path, raw.as_bytes(), false)
        .map_err(|_| "plugin_install_failed".to_owned())?;
    run_command_logged(
        state,
        install_id,
        "docker",
        &[
            "compose".into(),
            "-f".into(),
            compose_path.to_string_lossy().to_string(),
            "up".into(),
            "-d".into(),
            "--remove-orphans".into(),
        ],
        Some(version_dir),
        Duration::from_secs(300),
    )
    .await?;
    if let Err(code) = wait_for_health(state, install_id, web_port, manifest, None).await {
        let _ = run_command_logged(
            state,
            install_id,
            "docker",
            &[
                "compose".into(),
                "-f".into(),
                compose_path.to_string_lossy().to_string(),
                "down".into(),
                "--remove-orphans".into(),
            ],
            Some(version_dir),
            Duration::from_secs(120),
        )
        .await;
        return Err(code);
    }
    Ok(web_port)
}

fn opaque_token() -> String {
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn embed_cookie_name(install_id: &str) -> String {
    format!("csai_plugin_embed_{install_id}")
}

fn request_origin(state: &AppState, headers: &HeaderMap) -> String {
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|value| *value == "http" || *value == "https")
        .unwrap_or("http");
    let host = headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}:{}", state.config.server.host, state.config.server.port));
    format!("{scheme}://{host}")
}

fn origin_header_matches(headers: &HeaderMap, expected: &str) -> bool {
    let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok()) else {
        return true;
    };
    origin
        .trim_end_matches('/')
        .eq_ignore_ascii_case(expected.trim_end_matches('/'))
}

async fn embed_session(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(install_id): Path<String>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    authorize_install(&state, &authenticated, &install_id).await?;
    let row = install_runtime_row(&state, &install_id).await?;
    let state_name = row.get::<String, _>("observed_state");
    let port = row
        .try_get::<Option<i64>, _>("observed_port")
        .ok()
        .flatten();
    if port.is_none() || (state_name != "healthy" && state_name != "starting") {
        return Err(ApiError::ServiceUnavailable(
            "plugin_web_unavailable".into(),
        ));
    }
    let expected_origin = request_origin(&state, &headers);
    if !origin_header_matches(&headers, &expected_origin) {
        return Err(ApiError::Forbidden(
            "plugin_embed_origin_or_permission_rejected".into(),
        ));
    }
    let ticket = opaque_token();
    let ticket_hash = sha256_hex(ticket.as_bytes());
    let now_unix = chrono::Utc::now().timestamp();
    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
    sqlx::query("DELETE FROM plugin_embed_sessions WHERE expires_at <= ?")
        .bind(now_unix)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query("DELETE FROM plugin_embed_tickets WHERE expires_at <= ?")
        .bind(now_unix)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    let active_sessions = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_sessions WHERE expires_at > ?",
    )
    .bind(now_unix)
    .fetch_one(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    let active_tickets = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM plugin_embed_tickets WHERE expires_at > ?",
    )
    .bind(now_unix)
    .fetch_one(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    if active_sessions + active_tickets >= 2048 {
        return Err(ApiError::ServiceUnavailable(
            "plugin_web_unavailable".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO plugin_embed_tickets (ticket_hash, install_id, generation, expires_at, user_id) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&ticket_hash)
    .bind(&install_id)
    .bind(row.get::<i64, _>("generation"))
    .bind(now_unix + 45)
    .bind(&authenticated.0.user.id)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(45))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ticket": ticket,
            "action": format!("/api/plugins/embed/{ticket}"),
            "origin": expected_origin,
            "expires_at": expires_at,
        })),
    ))
}

async fn exchange_embed_ticket(
    State(state): State<AppState>,
    Path(ticket): Path<String>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if let Some(submitted) = form.get("ticket")
        && submitted != &ticket
    {
        return Err(ApiError::Forbidden("plugin_ticket_rejected".into()));
    }
    let ticket_hash = sha256_hex(ticket.as_bytes());
    let now_unix = chrono::Utc::now().timestamp();
    let grant = sqlx::query(
        "DELETE FROM plugin_embed_tickets WHERE ticket_hash = ? AND expires_at > ? RETURNING install_id, generation, user_id",
    )
    .bind(&ticket_hash)
    .bind(now_unix)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::Forbidden("plugin_ticket_rejected".into()))?;
    let grant_install_id = grant.get::<String, _>("install_id");
    let grant_generation = grant.get::<i64, _>("generation");
    let grant_user_id = grant
        .try_get::<String, _>("user_id")
        .unwrap_or_default();
    let row = sqlx::query(
        "SELECT generation, observed_state FROM plugin_installs WHERE id = ? AND observed_state <> 'removed'",
    )
    .bind(&grant_install_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::Forbidden("plugin_ticket_rejected".into()))?;
    let observed = row.get::<String, _>("observed_state");
    if row.get::<i64, _>("generation") != grant_generation
        || (observed != "healthy" && observed != "starting")
    {
        return Err(ApiError::Forbidden("plugin_ticket_rejected".into()));
    }
    let session_token = opaque_token();
    let digest = sha256_hex(session_token.as_bytes());
    sqlx::query("DELETE FROM plugin_embed_sessions WHERE expires_at <= ?")
        .bind(now_unix)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT INTO plugin_embed_sessions (token_hash, install_id, generation, expires_at, user_id) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&digest)
    .bind(&grant_install_id)
    .bind(grant_generation)
    .bind(now_unix + 7200)
    .bind(&grant_user_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let cookie_name = embed_cookie_name(&grant_install_id);
    let path = format!("/api/plugins/proxy/{}", grant_install_id);
    let secure = request_origin(&state, &headers).starts_with("https://");
    let mut cookie =
        format!("{cookie_name}={session_token}; Path={path}; Max-Age=7200; HttpOnly; SameSite=Lax");
    if secure {
        cookie.push_str("; Secure");
    }
    let location = format!("{path}/");
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(LOCATION, location)
        .header(SET_COOKIE, cookie)
        .header("cache-control", "no-store")
        .header("referrer-policy", "no-referrer")
        .body(Body::empty())
        .map_err(|_| ApiError::Internal("failed to build plugin redirect".into()))
}

fn header_bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all("cookie") {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((key, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if key.trim() == name {
                return Some(value.trim().to_owned());
            }
        }
    }
    None
}

async fn proxy_authorized(
    state: &AppState,
    headers: &HeaderMap,
    install_id: &str,
    generation: i64,
) -> Result<(), ApiError> {
    if let Some(token) = cookie_value(headers, &embed_cookie_name(install_id)) {
        let digest = sha256_hex(token.as_bytes());
        let now_unix = chrono::Utc::now().timestamp();
        let session = sqlx::query(
            "SELECT install_id, generation, user_id FROM plugin_embed_sessions WHERE token_hash = ? AND expires_at > ?",
        )
        .bind(&digest)
        .bind(now_unix)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if let Some(session) = session
            && session.get::<String, _>("install_id") == install_id
            && session.get::<i64, _>("generation") == generation
        {
            // BE-042: 绑用户会话要求用户仍启用；存量空 user_id 兼容到期
            let user_id = session.try_get::<String, _>("user_id").unwrap_or_default();
            if user_id.is_empty() {
                return Ok(());
            }
            let enabled = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM rbac_users WHERE id = ? AND enabled = 1",
            )
            .bind(&user_id)
            .fetch_one(state.db.pool())
            .await
            .unwrap_or(0);
            if enabled > 0 {
                return Ok(());
            }
        }
    }
    if let Some(token) = header_bearer_token(headers)
        && let Some(session) = state.auth.validate(token).await
        && session.has_permission("plugins:read")
    {
        authorize_session_install(state, &session, install_id).await?;
        return Ok(());
    }
    Err(ApiError::Unauthorized("plugin session required".into()))
}

fn filter_forward_cookies(headers: &HeaderMap) -> Option<String> {
    let mut kept = Vec::new();
    for value in headers.get_all("cookie") {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let pair = pair.trim();
            let Some((name, _)) = pair.split_once('=') else {
                continue;
            };
            if name.starts_with("csai_plugin_embed_") || name.starts_with("__Host-csai_plugin_") {
                continue;
            }
            if !pair.is_empty() {
                kept.push(pair.to_owned());
            }
        }
    }
    (!kept.is_empty()).then(|| kept.join("; "))
}

fn rewrite_set_cookie(raw: &str, prefix: &str) -> Option<String> {
    let mut parts = raw
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    let name_value = parts.next()?.to_owned();
    let mut output = vec![name_value];
    let mut has_path = false;
    for part in parts {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("domain=") {
            continue;
        }
        if let Some(path) = part
            .strip_prefix("Path=")
            .or_else(|| part.strip_prefix("path="))
        {
            has_path = true;
            if path == "/" || path.is_empty() {
                output.push(format!("Path={prefix}"));
            } else {
                output.push(format!(
                    "Path={prefix}{}",
                    if path.starts_with('/') {
                        path.to_owned()
                    } else {
                        format!("/{path}")
                    }
                ));
            }
        } else {
            output.push(part.to_owned());
        }
    }
    if !has_path {
        output.push(format!("Path={prefix}"));
    }
    Some(output.join("; "))
}

fn rewrite_html_paths(raw: &str, prefix: &str) -> String {
    let mut output = raw.to_owned();
    for attribute in ["href", "src", "action"] {
        let pattern = format!("{attribute}=\"/");
        let replacement = format!("{attribute}=\"{prefix}/");
        output = output.replace(&pattern, &replacement);
    }
    output = output.replace("url(/", &format!("url({prefix}/"));
    output
}

async fn proxy_inner(
    state: AppState,
    install_id: String,
    upstream_path: String,
    request: Request,
) -> Result<Response, ApiError> {
    let method = request.method().clone();
    if method == Method::CONNECT || method == Method::TRACE {
        return Err(ApiError::Forbidden("plugin proxy method rejected".into()));
    }
    let headers = request.headers().clone();
    let query = request.uri().query().map(str::to_owned);
    let path = upstream_path.trim_start_matches('/').to_owned();
    if path
        .split('/')
        .any(|segment| segment == ".." || segment.starts_with("_csai_plugin"))
        || path.contains("%2e%2e")
        || path.contains("%2E%2E")
    {
        return Err(ApiError::NotFound("plugin proxy path rejected".into()));
    }
    let install = install_runtime_row(&state, &install_id).await?;
    let observed = install.get::<String, _>("observed_state");
    let port = install
        .try_get::<Option<i64>, _>("observed_port")
        .ok()
        .flatten()
        .ok_or_else(|| ApiError::ServiceUnavailable("plugin_web_unavailable".into()))?;
    if observed != "healthy" && observed != "starting" {
        return Err(ApiError::ServiceUnavailable(
            "plugin_web_unavailable".into(),
        ));
    }
    proxy_authorized(
        &state,
        &headers,
        &install_id,
        install.get::<i64, _>("generation"),
    )
    .await?;
    let body = to_bytes(request.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::BadRequest("plugin request body is invalid".into()))?;
    let mut target = Url::parse(&format!("http://127.0.0.1:{port}"))
        .map_err(|_| ApiError::Internal("plugin endpoint is invalid".into()))?;
    target.set_path(&format!("/{path}"));
    target.set_query(query.as_deref());
    let method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| ApiError::BadRequest("plugin proxy method invalid".into()))?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ApiError::Internal("plugin proxy client unavailable".into()))?;
    let mut builder = client.request(method, target);
    for name in [
        "accept",
        "accept-language",
        "content-type",
        "range",
        "if-none-match",
        "if-modified-since",
        "cache-control",
        "x-requested-with",
    ] {
        if let Some(value) = headers.get(name) {
            builder = builder.header(name, value);
        }
    }
    if let Some(cookie) = filter_forward_cookies(&headers) {
        builder = builder.header("cookie", cookie);
    }
    builder = builder
        .header(
            "x-forwarded-host",
            headers
                .get("host")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
        )
        .header(
            "x-forwarded-prefix",
            format!("/api/plugins/proxy/{install_id}"),
        );
    let response = builder
        .body(body)
        .send()
        .await
        .map_err(|_| ApiError::BadGateway("plugin_web_unavailable".into()))?;
    let status = response.status();
    let upstream_headers = response.headers().clone();
    let prefix = format!("/api/plugins/proxy/{install_id}");
    let mut response_headers = HeaderMap::new();
    for (name, value) in &upstream_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "content-length"
                | "content-encoding"
                | "x-frame-options"
                | "content-security-policy"
                | "set-cookie"
                | "location"
        ) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            response_headers.append(name, value);
        }
    }
    for cookie in upstream_headers.get_all("set-cookie") {
        if let Ok(raw) = cookie.to_str()
            && let Some(rewritten) = rewrite_set_cookie(raw, &prefix)
            && let Ok(value) = HeaderValue::from_str(&rewritten)
        {
            response_headers.append(SET_COOKIE, value);
        }
    }
    if let Some(location) = upstream_headers
        .get("location")
        .and_then(|value| value.to_str().ok())
    {
        let rewritten = if location.starts_with('/') && !location.starts_with("//") {
            if location.starts_with(&prefix) {
                location.to_owned()
            } else {
                format!("{prefix}{location}")
            }
        } else {
            location.to_owned()
        };
        if let Ok(value) = HeaderValue::from_str(&rewritten) {
            response_headers.insert(LOCATION, value);
        }
    }
    response_headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response_headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let content_type = upstream_headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if content_type.starts_with("text/html") {
        let body = response
            .bytes()
            .await
            .map_err(|_| ApiError::BadGateway("plugin_web_unavailable".into()))?;
        let rewritten = rewrite_html_paths(&String::from_utf8_lossy(&body), &prefix);
        let mut builder = Response::builder().status(status);
        if let Some(headers) = builder.headers_mut() {
            headers.extend(response_headers);
        }
        return builder
            .body(Body::from(rewritten))
            .map_err(|_| ApiError::Internal("failed to build plugin response".into()));
    }
    let mut builder = Response::builder().status(status);
    if let Some(headers) = builder.headers_mut() {
        headers.extend(response_headers);
    }
    builder
        .body(Body::from_stream(response.bytes_stream()))
        .map_err(|_| ApiError::Internal("failed to build plugin response".into()))
}

async fn proxy_root(
    State(state): State<AppState>,
    Path(install_id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_inner(state, install_id, String::new(), request).await
}

async fn proxy_request(
    State(state): State<AppState>,
    Path((install_id, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    proxy_inner(state, install_id, path, request).await
}

fn configured_channel(state: &AppState, channel_id: &str) -> Option<Value> {
    let document = config_document_json(state);
    if channel_id == "default" {
        let openai = document.get("openai")?;
        if !text(openai, "base_url").is_empty() && !text(openai, "model").is_empty() {
            return Some(openai.clone());
        }
    }
    document
        .get("ai")
        .and_then(|ai| ai.get("channels"))
        .and_then(|channels| channels.get(channel_id))
        .cloned()
}

fn preserve_gateway_request_headers(
    builder: reqwest::RequestBuilder,
    headers: &HeaderMap,
) -> reqwest::RequestBuilder {
    let mut builder = builder;
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "connection"
                | "transfer-encoding"
                | "upgrade"
                | "authorization"
                | "x-api-key"
                | "cookie"
                | "origin"
                | "referer"
                | "x-forwarded-host"
                | "x-forwarded-proto"
                | "x-forwarded-prefix"
                | "x-forwarded-for"
                | "x-real-ip"
                | "accept-encoding"
        ) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder
}

/// BE-007: gateway 限额执行（并发/RPM/token 预算，进程内计数）。
struct GatewayLimitState {
    window_start: std::time::Instant,
    window_count: u64,
    concurrent: u64,
    tokens_used: u64,
}
static GATEWAY_LIMITS: std::sync::Mutex<Option<std::collections::HashMap<String, GatewayLimitState>>> =
    std::sync::Mutex::new(None);

struct GatewayPermit {
    key: String,
}
impl Drop for GatewayPermit {
    fn drop(&mut self) {
        if let Ok(mut guard) = GATEWAY_LIMITS.lock()
            && let Some(map) = guard.as_mut()
            && let Some(state) = map.get_mut(&self.key)
        {
            state.concurrent = state.concurrent.saturating_sub(1);
        }
    }
}

fn gateway_acquire(
    key: &str,
    concurrency: i64,
    rpm: i64,
    token_budget: i64,
    estimated_tokens: u64,
) -> Result<GatewayPermit, ApiError> {
    let mut guard = GATEWAY_LIMITS
        .lock()
        .map_err(|_| ApiError::Internal("plugin gateway limiter unavailable".into()))?;
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    gateway_acquire_in(map, key, concurrency, rpm, token_budget, estimated_tokens)
}

fn gateway_acquire_in(
    map: &mut std::collections::HashMap<String, GatewayLimitState>,
    key: &str,
    concurrency: i64,
    rpm: i64,
    token_budget: i64,
    estimated_tokens: u64,
) -> Result<GatewayPermit, ApiError> {
    const PRUNE_THRESHOLD: usize = 256;
    if map.len() >= PRUNE_THRESHOLD {
        map.retain(|_, state| {
            state.concurrent > 0
                || state.window_start.elapsed() < std::time::Duration::from_secs(120)
        });
    }
    let state = map.entry(key.to_owned()).or_insert(GatewayLimitState {
        window_start: std::time::Instant::now(),
        window_count: 0,
        concurrent: 0,
        tokens_used: 0,
    });
    if state.window_start.elapsed() >= std::time::Duration::from_secs(60) {
        state.window_start = std::time::Instant::now();
        state.window_count = 0;
        state.tokens_used = 0;
    }
    if concurrency > 0 && state.concurrent >= concurrency as u64 {
        return Err(ApiError::TooManyRequests(
            "plugin_gateway_concurrency_limit".into(),
        ));
    }
    if rpm > 0 && state.window_count >= rpm as u64 {
        return Err(ApiError::TooManyRequests("plugin_gateway_rpm_limit".into()));
    }
    if token_budget > 0
        && state.tokens_used.saturating_add(estimated_tokens) > token_budget as u64
    {
        return Err(ApiError::TooManyRequests(
            "plugin_gateway_token_budget_exceeded".into(),
        ));
    }
    state.concurrent += 1;
    state.window_count += 1;
    state.tokens_used = state.tokens_used.saturating_add(estimated_tokens);
    Ok(GatewayPermit { key: key.to_owned() })
}

async fn gateway_proxy_inner(
    state: AppState,
    install_id: String,
    path: String,
    request: Request,
) -> Result<Response, ApiError> {
    let method = request.method().clone();
    if method == Method::CONNECT || method == Method::TRACE {
        return Err(ApiError::Forbidden("plugin_gateway_method_rejected".into()));
    }
    let headers = request.headers().clone();
    let query = request.uri().query().map(str::to_owned);
    let token = header_bearer_token(&headers)
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::Unauthorized("plugin_gateway_token_invalid".into()))?;
    let digest = sha256_hex(token.as_bytes());
    let key = sqlx::query(
        "SELECT k.install_id, k.generation, k.protocol, b.mode, b.channel_id, b.concurrency, b.rpm, b.token_budget \
         FROM plugin_gateway_keys k \
         JOIN plugin_installs i ON i.id = k.install_id AND i.generation = k.generation \
         JOIN plugin_llm_bindings b ON b.install_id = k.install_id AND b.protocol = k.protocol \
         WHERE k.digest = ? AND i.observed_state IN ('starting','healthy') AND b.mode <> 'disabled'",
    )
    .bind(&digest)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::Unauthorized("plugin_gateway_token_invalid".into()))?;
    if key.get::<String, _>("install_id") != install_id {
        return Err(ApiError::Forbidden("plugin_gateway_token_invalid".into()));
    }
    let protocol = key.get::<String, _>("protocol");
    let lower_path = path.to_ascii_lowercase();
    let inferred_protocol = if lower_path.contains("messages") {
        Some("anthropic_messages")
    } else if lower_path.contains("chat/completions") || lower_path.ends_with("models") {
        Some("openai_chat")
    } else {
        None
    };
    if inferred_protocol.is_some_and(|expected| expected != protocol) {
        return Err(ApiError::Forbidden("protocol_mismatch".into()));
    }
    // BE-007: 路径规范化 + 端点白名单，禁止 .. 越出 base 访问 provider 其他端点。
    let normalized_path = path
        .trim_start_matches('/')
        .strip_prefix("v1/")
        .unwrap_or(path.trim_start_matches('/'))
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if normalized_path.split('/').any(|segment| segment == ".." || segment == ".")
        || path.contains('%')
    {
        return Err(ApiError::Forbidden("plugin_gateway_path_rejected".into()));
    }
    let allowed_paths: &[&str] = if protocol == "anthropic_messages" {
        &["messages", "models"]
    } else {
        &["chat/completions", "models"]
    };
    if !allowed_paths.contains(&normalized_path.as_str()) {
        return Err(ApiError::Forbidden("plugin_gateway_path_rejected".into()));
    }
    let mode = key.get::<String, _>("mode");
    let configured_channel_id = key.get::<String, _>("channel_id");
    let (default_channel, channels) = channel_options(&state);
    let channel_id = if mode == "channel" {
        configured_channel_id
    } else if !default_channel.is_empty() {
        default_channel
    } else {
        channels
            .iter()
            .find(|channel| channel["is_default"].as_bool() == Some(true))
            .or_else(|| channels.first())
            .and_then(|channel| channel["id"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let channel = configured_channel(&state, &channel_id)
        .ok_or_else(|| ApiError::ServiceUnavailable("plugin_llm_gateway_unavailable".into()))?;
    let base_url = text(&channel, "base_url");
    if base_url.is_empty() {
        return Err(ApiError::ServiceUnavailable(
            "plugin_llm_gateway_unavailable".into(),
        ));
    }
    let api_key = text(&channel, "api_key");
    let model = text(&channel, "model");
    let base = base_url.trim_end_matches('/');
    let mut incoming = path.trim_start_matches('/').to_owned();
    if base.ends_with("/v1") && incoming.starts_with("v1/") {
        incoming = incoming[3..].to_owned();
    }
    let mut upstream = if incoming.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{incoming}")
    };
    if let Some(query) = query {
        upstream.push('?');
        upstream.push_str(&query);
    }
    let mut body = to_bytes(request.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::BadRequest("plugin gateway request body is invalid".into()))?;
    if !model.is_empty()
        && headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("json"))
        && let Ok(mut parsed) = serde_json::from_slice::<Value>(&body)
        && let Some(object) = parsed.as_object_mut()
        && object.contains_key("model")
    {
        object.insert("model".into(), Value::String(model.clone()));
        if let Ok(serialized) = serde_json::to_vec(&parsed) {
            body = Bytes::from(serialized);
        }
    }
    // BE-007: 执行并发/RPM/token 预算限额（估算 = 请求体字节/4 + max_tokens）。
    let estimated_tokens = (body.len() as u64 / 4).max(1)
        + serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .get("max_tokens")
                    .or_else(|| value.get("max_completion_tokens"))
                    .and_then(Value::as_u64)
            })
            .unwrap_or(0);
    let _gateway_permit = gateway_acquire(
        &digest,
        key.get::<i64, _>("concurrency"),
        key.get::<i64, _>("rpm"),
        key.get::<i64, _>("token_budget"),
        estimated_tokens,
    )?;
    let method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| ApiError::BadRequest("plugin gateway method invalid".into()))?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ApiError::Internal("plugin gateway client unavailable".into()))?;
    let mut builder = preserve_gateway_request_headers(client.request(method, upstream), &headers);
    if protocol == "anthropic_messages" {
        if !api_key.is_empty() {
            builder = builder.header("x-api-key", api_key);
        }
        if headers.get("anthropic-version").is_none() {
            builder = builder.header("anthropic-version", "2023-06-01");
        }
    } else if !api_key.is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {api_key}"));
    }
    if let Some(configured_headers) = channel.get("headers").and_then(Value::as_object) {
        for (name, value) in configured_headers {
            if let Some(value) = value.as_str() {
                builder = builder.header(name, value);
            }
        }
    }
    let response = builder
        .body(body)
        .send()
        .await
        .map_err(|_| ApiError::BadGateway("plugin_llm_gateway_unavailable".into()))?;
    let status = response.status();
    let upstream_headers = response.headers().clone();
    let mut response_headers = HeaderMap::new();
    for (name, value) in &upstream_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "content-length"
                | "content-encoding"
        ) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            response_headers.append(name, value);
        }
    }
    let mut builder = Response::builder().status(status);
    if let Some(headers) = builder.headers_mut() {
        headers.extend(response_headers);
    }
    builder
        .body(Body::from_stream(response.bytes_stream()))
        .map_err(|_| ApiError::Internal("failed to build plugin gateway response".into()))
}

async fn gateway_proxy_root(
    State(state): State<AppState>,
    Path(install_id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    gateway_proxy_inner(state, install_id, String::new(), request).await
}

async fn gateway_proxy(
    State(state): State<AppState>,
    Path((install_id, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    gateway_proxy_inner(state, install_id, path, request).await
}

fn limit_value(payload: &Value, key: &str, default: i64, max: i64) -> Result<i64, ApiError> {
    let value = payload
        .pointer(&format!("/limits/{key}"))
        .and_then(Value::as_i64)
        .unwrap_or(default);
    if !(1..=max).contains(&value) {
        return Err(ApiError::UnprocessableEntity(
            "plugin_llm_binding_invalid".into(),
        ));
    }
    Ok(value)
}

async fn patch_llm(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(install_id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    authorize_install(&state, &authenticated, &install_id).await?;
    let install = install_runtime_row(&state, &install_id).await?;
    let version_id = install
        .try_get::<Option<String>, _>("active_version_id")
        .ok()
        .flatten()
        .ok_or_else(|| ApiError::UnprocessableEntity("plugin_llm_binding_invalid".into()))?;
    let (manifest, _, _, _) = load_version_bundle(&state, &install_id, &version_id)
        .await
        .map_err(|_| ApiError::UnprocessableEntity("plugin_llm_binding_invalid".into()))?;
    let declared_bindings = manifest
        .pointer("/llm/bindings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if declared_bindings.is_empty() {
        return Err(ApiError::UnprocessableEntity(
            "plugin_llm_binding_invalid".into(),
        ));
    }
    let declared_protocols = declared_bindings
        .iter()
        .map(|binding| text(binding, "protocol"))
        .collect::<HashSet<_>>();
    let concurrency = limit_value(&payload, "concurrency", 4, 64)?;
    let rpm = limit_value(&payload, "rpm", 60, 600)?;
    let token_budget = limit_value(&payload, "token_budget", 2_000_000, 100_000_000)?;
    let items = payload
        .get("bindings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![payload.clone()]);
    if items.is_empty() {
        return Err(ApiError::UnprocessableEntity(
            "plugin_llm_binding_invalid".into(),
        ));
    }
    let (default_channel, channels) = channel_options(&state);
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut disabled = false;
    for item in &items {
        let mode = text(item, "mode");
        if !matches!(mode.as_str(), "follow_default" | "channel" | "disabled") {
            return Err(ApiError::UnprocessableEntity(
                "plugin_llm_binding_invalid".into(),
            ));
        }
        if mode == "disabled" {
            if items.len() != 1 {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_llm_binding_invalid".into(),
                ));
            }
            disabled = true;
            continue;
        }
        let explicit_protocol = text(item, "protocol");
        let channel_id = text(item, "channel_id");
        let (protocol, resolved_channel) = if mode == "channel" {
            if channel_id.is_empty() {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_llm_binding_invalid".into(),
                ));
            }
            let channel = channels
                .iter()
                .find(|channel| channel["id"].as_str() == Some(channel_id.as_str()))
                .ok_or_else(|| {
                    ApiError::UnprocessableEntity("plugin_llm_binding_invalid".into())
                })?;
            (
                channel["protocol"].as_str().unwrap_or_default().to_owned(),
                channel_id,
            )
        } else {
            if !channel_id.is_empty() {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_llm_binding_invalid".into(),
                ));
            }
            let channel = channels
                .iter()
                .find(|channel| channel["id"].as_str() == Some(default_channel.as_str()))
                .or_else(|| {
                    channels
                        .iter()
                        .find(|channel| channel["is_default"].as_bool() == Some(true))
                })
                .or_else(|| channels.first())
                .ok_or_else(|| {
                    ApiError::UnprocessableEntity("plugin_llm_binding_invalid".into())
                })?;
            (
                channel["protocol"].as_str().unwrap_or_default().to_owned(),
                String::new(),
            )
        };
        let protocol = if explicit_protocol.is_empty() {
            protocol
        } else {
            if explicit_protocol != protocol {
                return Err(ApiError::UnprocessableEntity(
                    "plugin_llm_binding_invalid".into(),
                ));
            }
            explicit_protocol
        };
        if !declared_protocols.contains(&protocol) || !seen.insert(protocol.clone()) {
            return Err(ApiError::UnprocessableEntity(
                "plugin_llm_binding_invalid".into(),
            ));
        }
        rows.push((
            protocol,
            mode,
            resolved_channel,
            concurrency,
            rpm,
            token_budget,
        ));
    }
    if disabled {
        rows.clear();
    }
    sqlx::query("DELETE FROM plugin_gateway_keys WHERE install_id = ?")
        .bind(&install_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query("DELETE FROM plugin_llm_bindings WHERE install_id = ?")
        .bind(&install_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    for (protocol, mode, channel_id, concurrency, rpm, token_budget) in &rows {
        sqlx::query(
            "INSERT INTO plugin_llm_bindings (install_id, protocol, mode, channel_id, concurrency, rpm, token_budget) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&install_id)
        .bind(protocol)
        .bind(mode)
        .bind(channel_id)
        .bind(concurrency)
        .bind(rpm)
        .bind(token_budget)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    }
    let observed = install.get::<String, _>("observed_state");
    Ok(Json(json!({
        "bindings": llm_bindings(&state, &install_id).await?,
        "restart_required": observed == "healthy" || observed == "starting",
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_templates_render_json_env_and_reject_traversal() {
        let temp = tempfile::tempdir().expect("tempdir");
        let version_dir = temp.path().join("version");
        let data_dir = temp.path().join("data");
        std::fs::create_dir_all(&version_dir).expect("version dir");
        std::fs::create_dir_all(&data_dir).expect("data dir");

        let json_template = json!({
            "path": "models.json",
            "targetDir": "data",
            "merge": true,
            "format": "json",
            "defaults": {
                "/providers/zg-endpoint/name": "CSAI",
                "/providers/zg-endpoint/models/0/input": ["text", "image"]
            },
            "values": {
                "/providers/zg-endpoint/baseUrl": "gateway_v1_url",
                "/providers/zg-endpoint/apiKey": "gateway_token",
                "/providers/zg-endpoint/models/0/id": "model_alias"
            }
        });
        let values = BTreeMap::from([
            (
                "/providers/zg-endpoint/baseUrl".to_owned(),
                json!("http://127.0.0.1:8080/api/plugins/gateway/demo/v1"),
            ),
            (
                "/providers/zg-endpoint/apiKey".to_owned(),
                json!("gateway-secret"),
            ),
            (
                "/providers/zg-endpoint/models/0/id".to_owned(),
                json!("deepseek-chat"),
            ),
        ]);
        assert_eq!(
            apply_config_template(&json_template, &values, &version_dir, &data_dir),
            Ok(false)
        );
        let rendered: Value = serde_json::from_slice(
            &std::fs::read(data_dir.join("models.json")).expect("models json"),
        )
        .expect("parse models json");
        assert_eq!(rendered["providers"]["zg-endpoint"]["name"], "CSAI");
        assert_eq!(
            rendered["providers"]["zg-endpoint"]["baseUrl"],
            "http://127.0.0.1:8080/api/plugins/gateway/demo/v1"
        );
        assert_eq!(
            rendered["providers"]["zg-endpoint"]["apiKey"],
            "gateway-secret"
        );
        assert_eq!(
            rendered["providers"]["zg-endpoint"]["models"][0]["input"],
            json!(["text", "image"])
        );
        assert_eq!(
            rendered["providers"]["zg-endpoint"]["models"][0]["id"],
            "deepseek-chat"
        );

        let env_template = json!({
            "path": ".env",
            "targetDir": "version",
            "format": "env",
            "defaults": {"PLUGIN_MODE": "gateway"}
        });
        let env_values = BTreeMap::from([("API_KEY".to_owned(), json!("abc123"))]);
        assert_eq!(
            apply_config_template(&env_template, &env_values, &version_dir, &data_dir),
            Ok(true)
        );
        let env =
            std::fs::read_to_string(version_dir.join(".csai-model/.env")).expect("rendered env");
        assert!(env.contains("PLUGIN_MODE=gateway"));
        assert!(env.contains("API_KEY=abc123"));

        let traversal = json!({
            "path": "../escape",
            "targetDir": "version",
            "format": "json"
        });
        assert!(
            apply_config_template(&traversal, &BTreeMap::new(), &version_dir, &data_dir).is_err()
        );
    }

    #[test]
    fn plugin_logs_redact_bearer_json_and_dsn_credentials() {
        let sanitized = sanitize_plugin_log(
            "Authorization: Bearer fixture-secret {\"password\":\"fixture-secret\"} postgres://user:fixture-secret@db/app\u{0007}",
        );
        assert!(!sanitized.contains("fixture-secret"));
        assert!(sanitized.contains("Authorization: Bearer [redacted]"));
        assert!(sanitized.contains("\"password\":\"[redacted]\""));
        assert!(sanitized.contains("postgres://[redacted]@"));
        assert!(!sanitized.contains('\u{0007}'));
    }

    #[test]
    fn plugin_data_snapshot_round_trip_restores_deleted_and_changed_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let install_root = temp.path().join("install");
        let data = install_root.join("data");
        std::fs::create_dir_all(data.join("nested")).expect("data dir");
        std::fs::write(data.join("state.txt"), "before").expect("state");
        std::fs::write(data.join("nested/removed.txt"), "keep").expect("nested");
        snapshot_plugin_data(&install_root, "v2").expect("snapshot");
        std::fs::write(data.join("state.txt"), "after").expect("change");
        std::fs::remove_file(data.join("nested/removed.txt")).expect("delete");
        restore_plugin_data(&install_root, "v2").expect("restore");
        assert_eq!(
            std::fs::read_to_string(data.join("state.txt")).expect("state"),
            "before"
        );
        assert_eq!(
            std::fs::read_to_string(data.join("nested/removed.txt")).expect("restored"),
            "keep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn plugin_data_snapshot_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let install_root = temp.path().join("install");
        let data = install_root.join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        std::fs::write(temp.path().join("outside"), "secret").expect("outside");
        symlink(temp.path().join("outside"), data.join("link")).expect("symlink");
        assert_eq!(
            snapshot_plugin_data(&install_root, "v1"),
            Err("plugin_snapshot_unsupported_entry".into())
        );
    }

    #[test]
    fn gateway_limit_resets_token_budget_with_the_rate_window() {
        let mut map = std::collections::HashMap::new();
        let permit = gateway_acquire_in(&mut map, "key", 4, 60, 100, 80).expect("first request");
        assert!(gateway_acquire_in(&mut map, "key", 4, 60, 100, 40).is_err());
        drop(permit);
        {
            let state = map.get_mut("key").expect("limiter state");
            state.window_start = std::time::Instant::now() - std::time::Duration::from_secs(61);
        }
        let permit = gateway_acquire_in(&mut map, "key", 4, 60, 100, 90)
            .expect("new window resets token budget");
        drop(permit);
    }

    #[test]
    fn gateway_limit_prunes_idle_stale_keys() {
        let mut map = std::collections::HashMap::new();
        for index in 0..260 {
            let key = format!("key-{index}");
            let permit = gateway_acquire_in(&mut map, &key, 4, 60, 0, 1).expect("acquire");
            drop(permit);
        }
        for state in map.values_mut() {
            state.window_start = std::time::Instant::now() - std::time::Duration::from_secs(121);
            state.concurrent = 0;
        }
        let permit = gateway_acquire_in(&mut map, "fresh", 4, 60, 0, 1).expect("acquire");
        drop(permit);
        assert!(map.len() < 260);
        assert!(map.contains_key("fresh"));
    }
}
