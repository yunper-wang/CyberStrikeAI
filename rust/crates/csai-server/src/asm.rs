use std::collections::HashMap;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

const PROVIDERS: &[&str] = &["fofa", "zoomeye", "quake", "shodan", "hunter", "custom"];

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct ListQuery {
    page: i64,
    page_size: i64,
    status: String,
    provider: String,
    project_id: String,
    query: String,
}

fn now() -> String {
    crate::db::sqlite_time_now()
}

fn required_text(payload: &Value, key: &str) -> Result<String, ApiError> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::BadRequest(format!("{key} is required")))
}

fn resource_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "name": row.get::<String, _>("name"),
        "provider": row.get::<String, _>("provider"),
        "base_url": row.get::<String, _>("base_url"),
        "username": row.get::<String, _>("username"),
        "auth_type": row.get::<String, _>("auth_type"),
        "verify_tls": row.get::<i64, _>("verify_tls") != 0,
        "enabled": row.get::<i64, _>("enabled") != 0,
        "status": row.get::<String, _>("status"),
        "last_error": row.get::<String, _>("last_error"),
        "last_test_at": row.try_get::<Option<String>, _>("last_test_at").ok().flatten(),
        "metadata": serde_json::from_str::<Value>(&row.get::<String, _>("metadata_json")).unwrap_or_else(|_| json!({})),
        "secret_set": !row.get::<String, _>("secret_ciphertext").is_empty(),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

fn task_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "batch_id": row.get::<String, _>("batch_id"),
        "batch_index": row.get::<i64, _>("batch_index"),
        "batch_size": row.get::<i64, _>("batch_size"),
        "resource_id": row.get::<String, _>("resource_id"),
        "resource_name": row.get::<String, _>("resource_name"),
        "provider": row.get::<String, _>("provider"),
        "project_id": row.get::<String, _>("project_id"),
        "conversation_id": row.get::<String, _>("conversation_id"),
        "owner_user_id": row.get::<String, _>("owner_user_id"),
        "auto_ingest": row.get::<i64, _>("auto_ingest") != 0,
        "remote_task_id": row.get::<String, _>("remote_task_id"),
        "name": row.get::<String, _>("name"),
        "target": row.get::<String, _>("target"),
        "options": serde_json::from_str::<Value>(&row.get::<String, _>("options_json")).unwrap_or_else(|_| json!({})),
        "status": row.get::<String, _>("status"),
        "progress": row.get::<i64, _>("progress"),
        "stage": row.get::<String, _>("stage"),
        "summary": serde_json::from_str::<Value>(&row.get::<String, _>("summary_json")).unwrap_or_else(|_| json!({})),
        "detail": serde_json::from_str::<Value>(&row.get::<String, _>("detail_json")).unwrap_or_else(|_| json!({})),
        "last_error": row.get::<String, _>("last_error"),
        "last_synced_at": row.try_get::<Option<String>, _>("last_synced_at").ok().flatten(),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

const RESOURCE_SELECT: &str = "SELECT id, name, provider, base_url, username, secret_ciphertext, auth_type, verify_tls, enabled, status, last_error, last_test_at, metadata_json, created_at, updated_at FROM asm_resources";
const TASK_SELECT: &str = "SELECT id, batch_id, batch_index, batch_size, resource_id, resource_name, provider, project_id, conversation_id, owner_user_id, auto_ingest, remote_task_id, name, target, options_json, status, progress, stage, summary_json, detail_json, last_error, last_synced_at, created_at, updated_at FROM asm_tasks";

pub async fn list_resources(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(&format!("{RESOURCE_SELECT} ORDER BY created_at DESC"))
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "resources": rows.iter().map(resource_json).collect::<Vec<_>>(),
        "providers": PROVIDERS,
    })))
}

pub async fn create_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let name = required_text(&payload, "name")?;
    let provider = required_text(&payload, "provider")?.to_ascii_lowercase();
    if !PROVIDERS.contains(&provider.as_str()) {
        return Err(ApiError::BadRequest("unsupported ASM provider".into()));
    }
    let base_url = required_text(&payload, "base_url")?;
    validate_base_url(&base_url)?;
    let now = now();
    let id = uuid::Uuid::new_v4().to_string();
    let credential = payload
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let stored = base64::engine::general_purpose::STANDARD.encode(credential.as_bytes());
    let metadata = payload.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let result = sqlx::query(
        "INSERT INTO asm_resources (id, name, provider, base_url, username, secret_ciphertext, auth_type, verify_tls, enabled, metadata_json, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(name)
    .bind(provider)
    .bind(base_url)
    .bind(payload.get("username").and_then(Value::as_str).unwrap_or_default())
    .bind(stored)
    .bind(payload.get("auth_type").and_then(Value::as_str).unwrap_or("password"))
    .bind(i64::from(payload.get("verify_tls").and_then(Value::as_bool).unwrap_or(true)))
    .bind(i64::from(payload.get("enabled").and_then(Value::as_bool).unwrap_or(true)))
    .bind(metadata.to_string())
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await;
    if let Err(sqlx::Error::Database(error)) = &result
        && error.is_unique_violation()
    {
        return Err(ApiError::Conflict("ASM resource name already exists".into()));
    }
    result.map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok((StatusCode::CREATED, Json(resource_json(&row))))
}

fn validate_base_url(value: &str) -> Result<(), ApiError> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| ApiError::BadRequest("base_url must be a valid URL".into()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ApiError::BadRequest(
            "base_url must use http or https".into(),
        ));
    }
    Ok(())
}

pub async fn update_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let current = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_else(|| current.get("name"))
        .to_owned();
    let provider = payload
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_else(|| current.get("provider"))
        .to_ascii_lowercase();
    if !PROVIDERS.contains(&provider.as_str()) {
        return Err(ApiError::BadRequest("unsupported ASM provider".into()));
    }
    let base_url = payload
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or_else(|| current.get("base_url"))
        .to_owned();
    validate_base_url(&base_url)?;
    let credential = payload
        .get("credential")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(|value| base64::engine::general_purpose::STANDARD.encode(value.as_bytes()))
        .unwrap_or_else(|| current.get("secret_ciphertext"));
    let metadata = payload
        .get("metadata")
        .cloned()
        .unwrap_or_else(|| {
            serde_json::from_str(&current.get::<String, _>("metadata_json")).unwrap_or_else(|_| json!({}))
        });
    sqlx::query(
        "UPDATE asm_resources SET name = ?, provider = ?, base_url = ?, username = ?, secret_ciphertext = ?, auth_type = ?, verify_tls = ?, enabled = ?, metadata_json = ?, updated_at = ? WHERE id = ?",
    )
    .bind(name)
    .bind(provider)
    .bind(base_url)
    .bind(payload.get("username").and_then(Value::as_str).unwrap_or_else(|| current.get("username")))
    .bind(credential)
    .bind(payload.get("auth_type").and_then(Value::as_str).unwrap_or_else(|| current.get("auth_type")))
    .bind(i64::from(payload.get("verify_tls").and_then(Value::as_bool).unwrap_or_else(|| current.get::<i64, _>("verify_tls") != 0)))
    .bind(i64::from(payload.get("enabled").and_then(Value::as_bool).unwrap_or_else(|| current.get::<i64, _>("enabled") != 0)))
    .bind(metadata.to_string())
    .bind(now())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(resource_json(&row)))
}

pub async fn delete_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let result = sqlx::query("DELETE FROM asm_resources WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("ASM resource not found".into()));
    }
    Ok(Json(json!({ "message": "ASM 资源已删除" })))
}

pub async fn test_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    let base_url: String = row.get("base_url");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(row.get::<i64, _>("verify_tls") == 0)
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let response = client.get(&base_url).send().await;
    let (healthy, error, status_code) = match response {
        Ok(response) => (
            response.status().is_success() || response.status().is_redirection(),
            String::new(),
            Some(response.status().as_u16()),
        ),
        Err(error) => (
            false,
            format!("connection test failed: {error}"),
            None,
        ),
    };
    sqlx::query("UPDATE asm_resources SET status = ?, last_error = ?, last_test_at = ?, updated_at = ? WHERE id = ?")
        .bind(if healthy { "healthy" } else { "error" })
        .bind(&error)
        .bind(now())
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    if !healthy {
        return Err(ApiError::BadGateway(error));
    }
    Ok(Json(json!({
        "message": "连接成功",
        "result": { "status_code": status_code, "url": base_url }
    })))
}

pub async fn task_profile(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    Ok(Json(json!({
        "resource_id": id,
        "provider": row.get::<String, _>("provider"),
        "supports_templates": true,
        "supports_screenshots": true,
        "defaults": { "concurrency": 5, "timeout_seconds": 3600 }
    })))
}

pub async fn task_options(
    _authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let filter = query.query.to_ascii_lowercase();
    let options = vec![
        json!({ "id": "target", "kind": "input", "label": "Target", "required": true }),
        json!({ "id": "ports", "kind": "option", "label": "Ports", "default": "top-1000" }),
        json!({ "id": "concurrency", "kind": "option", "label": "Concurrency", "default": 5 }),
        json!({ "id": "screenshot", "kind": "option", "label": "Screenshot", "default": true }),
    ];
    let options = options
        .into_iter()
        .filter(|item| {
            filter.is_empty()
                || item
                    .to_string()
                    .to_ascii_lowercase()
                    .contains(&filter)
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "resource_id": id,
        "options": options,
        "total": options.len(),
        "page": 1
    })))
}

pub async fn create_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let resource = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    if resource.get::<i64, _>("enabled") == 0 {
        return Err(ApiError::BadRequest("ASM resource is disabled".into()));
    }
    let target = required_text(&payload, "target")?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !project_id.is_empty()
        && authenticated.0.scope != "all"
        && !state
            .db
            .user_can_access_project(&authenticated.0.user.id, &authenticated.0.scope, &project_id)
            .await?
    {
        return Err(ApiError::Forbidden("无权访问所选项目".into()));
    }
    let task_id = uuid::Uuid::new_v4().to_string();
    let remote_task_id = payload
        .get("remote_task_id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("local-{task_id}"));
    let options = payload.get("options").cloned().unwrap_or_else(|| json!({}));
    let task_name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| target.clone());
    let now = now();
    sqlx::query(
        r#"
        INSERT INTO asm_tasks
            (id, resource_id, resource_name, provider, project_id, owner_user_id,
             auto_ingest, remote_task_id, name, target, options_json, status,
             created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'submitted', ?, ?)
        "#,
    )
    .bind(&task_id)
    .bind(&id)
    .bind(resource.get::<String, _>("name"))
    .bind(resource.get::<String, _>("provider"))
    .bind(&project_id)
    .bind(&authenticated.0.user.id)
    .bind(i64::from(payload.get("auto_ingest").and_then(Value::as_bool).unwrap_or(true)))
    .bind(remote_task_id)
    .bind(task_name)
    .bind(target)
    .bind(options.to_string())
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(&task_id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok((StatusCode::CREATED, Json(json!({ "task": task_json(&row) }))))
}

pub async fn create_template(
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let name = required_text(&payload, "name")?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "resource_id": id,
            "name": name,
            "preset_id": payload.get("preset_id").and_then(Value::as_str).unwrap_or_default(),
            "options": payload.get("options").cloned().unwrap_or_else(|| json!({})),
        })),
    ))
}

pub async fn list_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let page = query.page.max(1);
    let page_size = if query.page_size <= 0 { 50 } else { query.page_size.clamp(1, 200) };
    let pattern = format!("%{}%", query.query);
    let rows = sqlx::query(&format!(
        "{TASK_SELECT} WHERE (? = '' OR status = ?) AND (? = '' OR provider = ?) AND (? = '' OR project_id = ?) AND (? = '' OR name LIKE ? OR target LIKE ?) AND (owner_user_id = ? OR ? = 'all') ORDER BY created_at DESC LIMIT ? OFFSET ?"
    ))
    .bind(&query.status)
    .bind(&query.status)
    .bind(&query.provider)
    .bind(&query.provider)
    .bind(&query.project_id)
    .bind(&query.project_id)
    .bind(&query.query)
    .bind(&pattern)
    .bind(&pattern)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.scope)
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "tasks": rows.iter().map(task_json).collect::<Vec<_>>(),
        "page": page,
        "page_size": page_size,
    })))
}

pub async fn get_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let row = task_row(&state, &authenticated, &id).await?;
    let counts = sqlx::query(
        "SELECT asset_type, COUNT(*) AS item_count FROM asm_result_items WHERE task_id = ? GROUP BY asset_type",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let result_counts = counts
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("asset_type"),
                row.get::<i64, _>("item_count"),
            )
        })
        .collect::<HashMap<_, _>>();
    Ok(Json(json!({
        "task": task_json(&row),
        "result_counts": result_counts,
    })))
}

async fn task_row(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM task not found".into()))?;
    if authenticated.0.scope != "all"
        && row.get::<String, _>("owner_user_id") != authenticated.0.user.id
    {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    Ok(row)
}

pub async fn sync_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    if let Some(items) = payload.get("items").and_then(Value::as_array) {
        for item in items {
            let asset_type = item
                .get("asset_type")
                .and_then(Value::as_str)
                .unwrap_or("asset");
            let item_key = item
                .get("item_key")
                .and_then(Value::as_str)
                .or_else(|| item.get("id").and_then(Value::as_str))
                .unwrap_or("item");
            let body = item.get("payload").unwrap_or(item);
            sqlx::query(
                "INSERT INTO asm_result_items (task_id, asset_type, item_key, provider_key, payload_json, search_text, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(task_id, asset_type, item_key) DO UPDATE SET provider_key = excluded.provider_key, payload_json = excluded.payload_json, search_text = excluded.search_text, updated_at = excluded.updated_at",
            )
            .bind(&id)
            .bind(asset_type)
            .bind(item_key)
            .bind(item.get("provider_key").and_then(Value::as_str).unwrap_or_default())
            .bind(body.to_string())
            .bind(body.to_string().to_ascii_lowercase())
            .bind(now())
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
    }
    let status = payload
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    sqlx::query("UPDATE asm_tasks SET status = ?, progress = ?, last_error = '', last_synced_at = ?, updated_at = ? WHERE id = ?")
        .bind(status)
        .bind(if status == "completed" { 100 } else { payload.get("progress").and_then(Value::as_i64).unwrap_or(0) })
        .bind(now())
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "task": task_json(&row) })))
}

pub async fn stop_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    sqlx::query("UPDATE asm_tasks SET status = 'stopped', updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "status": "stopped", "task_id": id })))
}

pub async fn list_continuations(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, task_ids_json, conversation_id, owner_user_id, trigger_source, behavior, delivery_mode, status, attempts, last_error, ready_at, completed_at, created_at, updated_at FROM asm_agent_continuations WHERE owner_user_id = ? OR ? = 'all' ORDER BY updated_at DESC LIMIT 100",
    )
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.scope)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "task_ids": serde_json::from_str::<Value>(&row.get::<String, _>("task_ids_json")).unwrap_or_else(|_| json!([])),
                "conversation_id": row.get::<String, _>("conversation_id"),
                "owner_user_id": row.get::<String, _>("owner_user_id"),
                "trigger_source": row.get::<String, _>("trigger_source"),
                "behavior": row.get::<String, _>("behavior"),
                "delivery_mode": row.get::<String, _>("delivery_mode"),
                "status": row.get::<String, _>("status"),
                "attempts": row.get::<i64, _>("attempts"),
                "last_error": row.get::<String, _>("last_error"),
                "ready_at": row.try_get::<Option<String>, _>("ready_at").ok().flatten(),
                "completed_at": row.try_get::<Option<String>, _>("completed_at").ok().flatten(),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "continuations": items })))
}

pub async fn task_results(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    let asset_type = query.get("asset_type").cloned().unwrap_or_default();
    let search = query.get("query").cloned().unwrap_or_default().to_ascii_lowercase();
    let rows = sqlx::query(
        "SELECT asset_type, item_key, provider_key, payload_json, updated_at FROM asm_result_items WHERE task_id = ? AND (? = '' OR asset_type = ?) AND (? = '' OR search_text LIKE ?) ORDER BY sort_order, item_key LIMIT 500",
    )
    .bind(&id)
    .bind(&asset_type)
    .bind(&asset_type)
    .bind(&search)
    .bind(format!("%{search}%"))
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "asset_type": row.get::<String, _>("asset_type"),
                "item_key": row.get::<String, _>("item_key"),
                "provider_key": row.get::<String, _>("provider_key"),
                "payload": serde_json::from_str::<Value>(&row.get::<String, _>("payload_json")).unwrap_or(Value::Null),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "task_id": id, "items": items })))
}

pub async fn task_result_detail(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    let asset_type = query.get("asset_type").map(String::as_str).unwrap_or("asset");
    let item_key = query.get("item_key").map(String::as_str).unwrap_or_default();
    let row = sqlx::query(
        "SELECT asset_type, item_key, provider_key, payload_json, updated_at FROM asm_result_items WHERE task_id = ? AND asset_type = ? AND item_key = ?",
    )
    .bind(&id)
    .bind(asset_type)
    .bind(item_key)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("ASM result item not found".into()))?;
    Ok(Json(json!({
        "task_id": id,
        "asset_type": row.get::<String, _>("asset_type"),
        "item_key": row.get::<String, _>("item_key"),
        "provider_key": row.get::<String, _>("provider_key"),
        "payload": serde_json::from_str::<Value>(&row.get::<String, _>("payload_json")).unwrap_or(Value::Null),
        "updated_at": row.get::<String, _>("updated_at"),
    })))
}

pub async fn sync_screenshots(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT id, source_url, label, content_type, size_bytes, sha256, created_at FROM asm_screenshots WHERE task_id = ? ORDER BY created_at",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            let screenshot_id: String = row.get("id");
            json!({
                "id": screenshot_id,
                "url": format!("/api/asm/screenshots/{screenshot_id}/content"),
                "source_url": row.get::<String, _>("source_url"),
                "label": row.get::<String, _>("label"),
                "content_type": row.get::<String, _>("content_type"),
                "size_bytes": row.get::<i64, _>("size_bytes"),
                "sha256": row.get::<String, _>("sha256"),
                "created_at": row.get::<String, _>("created_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "task_id": id, "screenshots": items, "count": items.len() })))
}

pub async fn screenshot_content(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let row = sqlx::query(
        "SELECT file_path, content_type FROM asm_screenshots WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("ASM screenshot not found".into()))?;
    let path: String = row.get("file_path");
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound("ASM screenshot content not found".into()))?;
    let content_type = HeaderValue::from_str(&row.get::<String, _>("content_type"))
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    Ok(([(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

pub async fn import_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let rows = sqlx::query("SELECT asset_type, item_key, payload_json FROM asm_result_items WHERE task_id = ? ORDER BY sort_order, item_key")
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let type_filter = payload
        .get("asset_types")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let key_filter = payload
        .get("item_keys")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let mut imported = 0_u64;
    let imported_at = now();
    for row in rows {
        let asset_type: String = row.get("asset_type");
        let item_key: String = row.get("item_key");
        if type_filter.as_ref().is_some_and(|values| !values.iter().any(|value| *value == asset_type))
            || key_filter.as_ref().is_some_and(|values| !values.iter().any(|value| *value == item_key))
        {
            continue;
        }
        let data: Value = serde_json::from_str(&row.get::<String, _>("payload_json")).unwrap_or_else(|_| json!({}));
        let host = data.get("host").or_else(|| data.get("hostname")).or_else(|| data.get("domain")).or_else(|| data.get("ip")).and_then(Value::as_str).unwrap_or(&item_key);
        let ip = data.get("ip").or_else(|| data.get("ip_str")).and_then(Value::as_str).unwrap_or_default();
        let domain = data.get("domain").or_else(|| data.get("hostname")).and_then(Value::as_str).unwrap_or_default();
        let port = data.get("port").and_then(Value::as_i64).unwrap_or_default();
        let protocol = data.get("protocol").or_else(|| data.get("transport")).and_then(Value::as_str).unwrap_or_default();
        let dedup = format!("asm:{id}:{asset_type}:{item_key}");
        let result = sqlx::query(
            "INSERT OR IGNORE INTO assets (id, dedup_key, project_id, host, ip, port, domain, protocol, title, source, source_query, first_seen_at, last_seen_at, created_at, updated_at, last_scan_task_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'asm', ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&dedup)
        .bind(&project_id)
        .bind(host)
        .bind(ip)
        .bind(port)
        .bind(domain)
        .bind(protocol)
        .bind(data.get("title").and_then(Value::as_str).unwrap_or_default())
        .bind(&item_key)
        .bind(&imported_at)
        .bind(&imported_at)
        .bind(&imported_at)
        .bind(&imported_at)
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        imported += result.rows_affected();
    }
    sqlx::query("UPDATE asm_tasks SET ingested_assets = ingested_assets + ?, updated_at = ? WHERE id = ?")
        .bind(imported as i64)
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "imported": imported, "task_id": id })))
}

pub async fn import_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    task_row(&state, &authenticated, &id).await?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let rows = sqlx::query("SELECT item_key, payload_json FROM asm_result_items WHERE task_id = ? AND asset_type IN ('vulnerability','vuln','finding') ORDER BY sort_order, item_key")
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let imported_at = now();
    let mut imported = 0_u64;
    for row in rows {
        let item_key: String = row.get("item_key");
        let data: Value = serde_json::from_str(&row.get::<String, _>("payload_json")).unwrap_or_else(|_| json!({}));
        let title = data
            .get("title")
            .or_else(|| data.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&item_key)
            .to_owned();
        let severity = data
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("medium")
            .to_owned();
        let fingerprint = format!("asm:{id}:{item_key}");
        let result = sqlx::query(
            "INSERT OR IGNORE INTO vulnerabilities (id, title, description, severity, status, target, evidence, impact, recommendation, created_at, updated_at, project_id, owner_user_id, fingerprint) VALUES (?, ?, ?, ?, 'open', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(title)
        .bind(data.get("description").and_then(Value::as_str).unwrap_or_default())
        .bind(severity)
        .bind(data.get("target").and_then(Value::as_str).unwrap_or_default())
        .bind(data.get("evidence").map(Value::to_string).unwrap_or_default())
        .bind(data.get("impact").and_then(Value::as_str).unwrap_or_default())
        .bind(data.get("recommendation").and_then(Value::as_str).unwrap_or_default())
        .bind(&imported_at)
        .bind(&imported_at)
        .bind(&project_id)
        .bind(&authenticated.0.user.id)
        .bind(fingerprint)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        imported += result.rows_affected();
    }
    sqlx::query("UPDATE asm_tasks SET ingested_vulns = ingested_vulns + ?, updated_at = ? WHERE id = ?")
        .bind(imported as i64)
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "imported": imported, "task_id": id })))
}
