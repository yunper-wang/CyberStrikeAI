use std::collections::HashMap;
use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use base64::Engine;
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated};

fn new_id() -> String {
    format!("ws_{}", &Uuid::new_v4().simple().to_string()[..12])
}

fn field(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn connection_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    let password_set = !row.get::<String, _>("password").is_empty();
    json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.try_get::<Option<String>, _>("project_id").ok().flatten(),
        "url": row.get::<String, _>("url"),
        "password": if password_set { "***" } else { "" },
        "type": row.get::<String, _>("type"),
        "method": row.get::<String, _>("method"),
        "cmd_param": row.get::<String, _>("cmd_param"),
        "remark": row.get::<String, _>("remark"),
        "encoding": row.get::<String, _>("encoding"),
        "os": row.get::<String, _>("os"),
        "created_at": row.get::<String, _>("created_at"),
        "owner_user_id": row.try_get::<Option<String>, _>("owner_user_id").ok().flatten(),
    })
}

const CONNECTION_COLUMNS: &str = "id, project_id, url, password, type, method, cmd_param, remark, encoding, os, created_at, owner_user_id";

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/webshell/connections",
            get(list_connections).post(create_connection),
        )
        .route(
            "/api/webshell/connections/{id}",
            axum::routing::put(update_connection).delete(delete_connection),
        )
        .route(
            "/api/webshell/connections/{id}/state",
            get(get_state).put(save_state),
        )
        .route(
            "/api/webshell/connections/{id}/ai-history",
            get(get_ai_history),
        )
        .route(
            "/api/webshell/connections/{id}/ai-conversations",
            get(list_ai_conversations),
        )
        .route("/api/webshell/exec", post(exec_command))
        .route("/api/webshell/file", post(file_operation))
}

pub async fn require_permission(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let permission = match request.method().as_str() {
        "GET" | "HEAD" => "webshell:read",
        "DELETE" => "webshell:delete",
        _ => "webshell:write",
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

async fn can_access(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<bool, ApiError> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM webshell_connections w WHERE w.id = ? AND (? = 'all' OR w.owner_user_id = ? OR EXISTS (SELECT 1 FROM rbac_resource_assignments r WHERE r.user_id = ? AND r.resource_type = 'webshell' AND r.resource_id = w.id) OR EXISTS (SELECT 1 FROM rbac_resource_assignments r WHERE r.user_id = ? AND r.resource_type = 'project' AND r.resource_id = w.project_id))",
    )
    .bind(id)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(count > 0)
}

async fn connection_row(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    if !can_access(state, authenticated, id).await? {
        return Err(ApiError::Forbidden("connection access denied".into()));
    }
    sqlx::query(&format!(
        "SELECT {CONNECTION_COLUMNS} FROM webshell_connections WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("connection not found".into()))
}

async fn list_connections(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let project_id = query.get("project_id").map(String::as_str).unwrap_or("");
    let rows = sqlx::query(&format!(
        "SELECT {CONNECTION_COLUMNS} FROM webshell_connections w WHERE (? = '' OR project_id = ?) AND (? = 'all' OR w.owner_user_id = ? OR EXISTS (SELECT 1 FROM rbac_resource_assignments r WHERE r.user_id = ? AND r.resource_type = 'webshell' AND r.resource_id = w.id) OR EXISTS (SELECT 1 FROM rbac_resource_assignments r WHERE r.user_id = ? AND r.resource_type = 'project' AND r.resource_id = w.project_id)) ORDER BY w.created_at DESC",
    ))
    .bind(project_id)
    .bind(project_id)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(Value::Array(
        rows.iter().map(connection_json).collect(),
    )))
}

async fn create_connection(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let url = field(&payload, "url");
    validate_url(&url)?;
    let id = new_id();
    let method = match field(&payload, "method").to_ascii_lowercase().as_str() {
        "get" => "get",
        _ => "post",
    };
    let shell_type = {
        let value = field(&payload, "type").to_ascii_lowercase();
        if value.is_empty() { "php".into() } else { value }
    };
    sqlx::query(
        "INSERT INTO webshell_connections (id, project_id, url, password, type, method, cmd_param, remark, encoding, os, created_at, owner_user_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(optional(&field(&payload, "project_id")))
    .bind(url)
    .bind(field(&payload, "password"))
    .bind(shell_type)
    .bind(method)
    .bind(field(&payload, "cmd_param"))
    .bind(field(&payload, "remark"))
    .bind(normalize_encoding(&field(&payload, "encoding")))
    .bind(normalize_os(&field(&payload, "os")))
    .bind(sqlite_time_now())
    .bind(&authenticated.0.user.id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = connection_row(&state, &authenticated, &id).await?;
    Ok(Json(connection_json(&row)))
}

fn optional(value: &str) -> Option<&str> {
    if value.is_empty() { None } else { Some(value) }
}

fn normalize_encoding(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" => "utf-8",
        "gbk" => "gbk",
        "gb18030" => "gb18030",
        _ => "auto",
    }
    .into()
}

fn normalize_os(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "linux" => "linux",
        "windows" => "windows",
        "auto" | "" => "auto",
        _ => "auto",
    }
    .into()
}

fn validate_url(value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Err(ApiError::BadRequest("url is required".into()));
    }
    let url = reqwest::Url::parse(value).map_err(|_| ApiError::BadRequest("invalid url".into()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ApiError::BadRequest(
            "invalid url: only http(s) allowed".into(),
        ));
    }
    Ok(())
}

async fn update_connection(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let current = connection_row(&state, &authenticated, &id).await?;
    let url = field(&payload, "url");
    validate_url(&url)?;
    let password = match field(&payload, "password").as_str() {
        "***" => current.get::<String, _>("password"),
        value => value.to_owned(),
    };
    let method = match field(&payload, "method").to_ascii_lowercase().as_str() {
        "get" => "get",
        _ => "post",
    };
    let shell_type = {
        let value = field(&payload, "type").to_ascii_lowercase();
        if value.is_empty() { "php".into() } else { value }
    };
    sqlx::query(
        "UPDATE webshell_connections SET project_id = ?, url = ?, password = ?, type = ?, method = ?, cmd_param = ?, remark = ?, encoding = ?, os = ? WHERE id = ?",
    )
    .bind(optional(&field(&payload, "project_id")))
    .bind(url)
    .bind(password)
    .bind(shell_type)
    .bind(method)
    .bind(field(&payload, "cmd_param"))
    .bind(field(&payload, "remark"))
    .bind(normalize_encoding(&field(&payload, "encoding")))
    .bind(normalize_os(&field(&payload, "os")))
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = connection_row(&state, &authenticated, &id).await?;
    Ok(Json(connection_json(&row)))
}

async fn delete_connection(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    connection_row(&state, &authenticated, &id).await?;
    sqlx::query("DELETE FROM webshell_connections WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_state(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    connection_row(&state, &authenticated, &id).await?;
    let raw = sqlx::query_scalar::<_, String>(
        "SELECT state_json FROM webshell_connection_states WHERE connection_id = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .unwrap_or_else(|| "{}".into());
    let value = serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}));
    Ok(Json(json!({ "state": value })))
}

async fn save_state(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    connection_row(&state, &authenticated, &id).await?;
    let state_value = payload.get("state").cloned().unwrap_or_else(|| json!({}));
    let raw = state_value.to_string();
    if raw.len() > 2 * 1024 * 1024 {
        return Err(ApiError::BadRequest(
            "state payload too large (max 2MB)".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO webshell_connection_states (connection_id, state_json, updated_at) VALUES (?, ?, ?) ON CONFLICT(connection_id) DO UPDATE SET state_json = excluded.state_json, updated_at = excluded.updated_at",
    )
    .bind(&id)
    .bind(raw)
    .bind(sqlite_time_now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_ai_history(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    connection_row(&state, &authenticated, &id).await?;
    let conversation_id = sqlx::query_scalar::<_, String>(
        "SELECT id FROM conversations WHERE webshell_connection_id = ? ORDER BY updated_at DESC LIMIT 1",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let Some(conversation_id) = conversation_id else {
        return Ok(Json(json!({"conversationId": null, "messages": []})));
    };
    let with_details = query
        .get("include_process_details")
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes"));
    let rows = sqlx::query(
        "SELECT id, conversation_id, role, content, reasoning_content, mcp_execution_ids, created_at, updated_at FROM messages WHERE conversation_id = ? ORDER BY created_at ASC",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let messages = rows
        .iter()
        .map(|row| {
            let mut value = json!({
                "id": row.get::<String, _>("id"),
                "conversation_id": row.get::<String, _>("conversation_id"),
                "role": row.get::<String, _>("role"),
                "content": row.get::<String, _>("content"),
                "reasoning_content": row.try_get::<Option<String>, _>("reasoning_content").ok().flatten(),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            });
            if with_details {
                value["mcp_execution_ids"] = serde_json::from_str::<Value>(
                    &row.try_get::<Option<String>, _>("mcp_execution_ids")
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "[]".into()),
                )
                .unwrap_or_else(|_| json!([]));
            }
            value
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "conversationId": conversation_id,
        "messages": messages,
    })))
}

async fn list_ai_conversations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    connection_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT id, title, created_at, updated_at FROM conversations WHERE webshell_connection_id = ? ORDER BY updated_at DESC",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(Value::Array(
        rows.iter()
            .map(|row| {
                json!({
                    "id": row.get::<String, _>("id"),
                    "title": row.get::<String, _>("title"),
                    "created_at": row.get::<String, _>("created_at"),
                    "updated_at": row.get::<String, _>("updated_at"),
                    "connection_id": id,
                })
            })
            .collect(),
    )))
}

async fn exec_command(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut url = field(&payload, "url");
    let mut password = field(&payload, "password");
    let mut method = field(&payload, "method");
    let mut cmd_param = field(&payload, "cmd_param");
    let mut encoding = field(&payload, "encoding");
    let connection_id = field(&payload, "connection_id");
    if connection_id.is_empty() {
        if !authenticated.0.has_permission("webshell:write") {
            return Err(ApiError::Forbidden(
                "missing permission: webshell:write".into(),
            ));
        }
    } else {
        let row = connection_row(&state, &authenticated, &connection_id).await?;
        url = row.get::<String, _>("url");
        password = row.get::<String, _>("password");
        method = row.get::<String, _>("method");
        cmd_param = row.get::<String, _>("cmd_param");
        encoding = row.get::<String, _>("encoding");
    }
    let command = field(&payload, "command");
    if command.is_empty() {
        return Err(ApiError::BadRequest(
            "url and command are required".into(),
        ));
    }
    validate_url(&url)?;
    let cmd_param = if cmd_param.is_empty() {
        "cmd".into()
    } else {
        cmd_param
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (compatible; CyberStrikeAI-WebShell/1.0)")
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let response = if method.eq_ignore_ascii_case("get") {
        client
            .get(&url)
            .query(&[("pass", password.as_str()), (cmd_param.as_str(), command.as_str())])
            .send()
            .await
    } else {
        client
            .post(&url)
            .form(&[("pass", password.as_str()), (cmd_param.as_str(), command.as_str())])
            .send()
            .await
    };
    match response {
        Ok(response) => {
            let status = response.status();
            let bytes = response.bytes().await.unwrap_or_default();
            Ok(Json(json!({
                "ok": status.is_success(),
                "output": decode_output(&bytes, &encoding),
                "http_code": status.as_u16(),
            })))
        }
        Err(error) => Ok(Json(json!({
            "ok": false,
            "output": "",
            "error": error.to_string(),
        }))),
    }
}

fn decode_output(bytes: &[u8], encoding: &str) -> String {
    if encoding.eq_ignore_ascii_case("base64") {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(String::from_utf8_lossy(bytes).trim())
            .unwrap_or_else(|_| bytes.to_vec());
        return decode_text(&decoded, "auto");
    }
    decode_text(bytes, encoding)
}

fn decode_text(bytes: &[u8], encoding: &str) -> String {
    match encoding.to_ascii_lowercase().as_str() {
        "utf-8" | "utf8" => encoding_rs::UTF_8.decode(bytes).0.into_owned(),
        "gbk" => encoding_rs::GBK.decode(bytes).0.into_owned(),
        "gb18030" => encoding_rs::GB18030.decode(bytes).0.into_owned(),
        _ => match std::str::from_utf8(bytes) {
            Ok(value) => value.to_owned(),
            Err(_) => encoding_rs::GB18030.decode(bytes).0.into_owned(),
        },
    }
}

async fn file_operation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let action = field(&payload, "action").to_ascii_lowercase();
    let path = field(&payload, "path");
    let shell_type = {
        let value = field(&payload, "type").to_ascii_lowercase();
        if value.is_empty() { "php".into() } else { value }
    };
    let command = match action.as_str() {
        "list" => format!("ls -la -- {}", shell_quote(&path)),
        "read" => format!("cat -- {}", shell_quote(&path)),
        "delete" => format!("rm -rf -- {}", shell_quote(&path)),
        "mkdir" => format!("mkdir -p -- {}", shell_quote(&path)),
        "rename" => format!(
            "mv -- {} {}",
            shell_quote(&path),
            shell_quote(&field(&payload, "target_path"))
        ),
        "write" | "upload" | "upload_chunk" => {
            let content = if action == "upload" {
                decode_base64_text(&field(&payload, "content"))?
            } else {
                field(&payload, "content")
            };
            let redirect = if action == "upload_chunk"
                && payload.get("chunk_index").and_then(Value::as_i64).unwrap_or(0) > 0
            {
                ">>"
            } else {
                ">"
            };
            if field(&payload, "encoding").eq_ignore_ascii_case("base64") {
                format!(
                    "printf %s {} | base64 -d {} {}",
                    shell_quote(&content),
                    redirect,
                    shell_quote(&path)
                )
            } else {
                format!(
                    "printf %s {} {} {}",
                    shell_quote(&content),
                    redirect,
                    shell_quote(&path)
                )
            }
        }
        _ => return Err(ApiError::BadRequest("unsupported file action".into())),
    };
    let mut forwarded = payload;
    forwarded["command"] = Value::String(command);
    forwarded["type"] = Value::String(shell_type);
    let response = exec_command(State(state), authenticated, Json(forwarded)).await?;
    let mut value = response.0;
    value["detected_os"] = value
        .get("detected_os")
        .cloned()
        .unwrap_or_else(|| Value::String("linux".into()));
    Ok(Json(value))
}

fn decode_base64_text(value: &str) -> Result<String, ApiError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|_| ApiError::BadRequest("invalid base64 content".into()))?;
    String::from_utf8(bytes).map_err(|_| ApiError::BadRequest("content must be utf-8".into()))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::decode_output;
    use base64::Engine;

    #[test]
    fn decodes_gbk_and_gb18030_webshell_output() {
        let (gbk, _, _) = encoding_rs::GBK.encode("测试输出");
        assert_eq!(decode_output(&gbk, "gbk"), "测试输出");

        let (gb18030, _, _) = encoding_rs::GB18030.encode("中文结果");
        assert_eq!(decode_output(&gb18030, "auto"), "中文结果");
    }

    #[test]
    fn decodes_base64_wrapped_chinese_output() {
        let (gbk, _, _) = encoding_rs::GBK.encode("命令完成");
        let wrapped = base64::engine::general_purpose::STANDARD.encode(&gbk);
        assert_eq!(decode_output(wrapped.as_bytes(), "base64"), "命令完成");
    }
}
