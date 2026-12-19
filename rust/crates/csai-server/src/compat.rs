use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::Router;
use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use futures_util::{SinkExt, StreamExt};
use tokio::process::Command;
use uuid::Uuid;

use crate::db::{DatabaseError, sqlite_time_now};
use crate::server::{ApiError, AppState, Authenticated};
use crate::system_update::{
    build_release_binary, install_binary, install_metadata, previous_binary_path,
    read_previous_metadata, remove_previous_metadata, restore_previous_binary,
    update_binary_target, write_previous_metadata,
};
use crate::vulnerabilities::VulnerabilityFilter;

fn require(authenticated: &Authenticated, permission: &str) -> Result<(), ApiError> {
    if authenticated.0.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )))
    }
}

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

fn string_ids(payload: &Value, key: &str) -> Result<Vec<String>, ApiError> {
    let values = payload
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::BadRequest(format!("{key} is required")))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if values.is_empty() {
        Err(ApiError::BadRequest(format!("{key} is required")))
    } else {
        Ok(values)
    }
}

async fn ensure_conversation_access(
    state: &AppState,
    authenticated: &Authenticated,
    conversation_id: &str,
) -> Result<(), ApiError> {
    if state
        .db
        .get_conversation(conversation_id, false)
        .await?
        .is_none()
    {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    if !state
        .db
        .user_can_access(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "conversation",
            conversation_id,
        )
        .await?
    {
        return Err(ApiError::Forbidden("conversation access denied".into()));
    }
    Ok(())
}

async fn ensure_project_access(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: &str,
) -> Result<(), ApiError> {
    if state.db.get_project(project_id).await?.is_none() {
        return Err(ApiError::NotFound("project not found".into()));
    }
    if !state
        .db
        .user_can_access_project(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            project_id,
        )
        .await?
    {
        return Err(ApiError::Forbidden("project access denied".into()));
    }
    Ok(())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/agent-loop/cancel", post(cancel_agent_loop))
        .route("/api/agent-loop/tasks", get(list_agent_tasks))
        .route(
            "/api/agent-loop/tasks/completed",
            get(list_completed_agent_tasks),
        )
        .route("/api/agent-loop/task-events", get(subscribe_agent_task_events))
        .route("/api/assets/collections", get(list_asset_collections))
        .route("/api/assets/collections/{id}", get(get_asset_collection))
        .route("/api/assets/{id}/facts", get(list_asset_facts))
        .route("/api/assets/scan-links", post(record_asset_scans))
        .route("/api/assets/merge", post(merge_assets))
        .route("/api/config/detect-context", post(detect_context))
        .route("/api/config/list-models", post(list_models))
        .route("/api/config/test-openai", post(test_openai))
        .route("/api/config/test-typesafe", post(test_typesafe))
        .route("/api/config/test-audit-model", post(test_audit_model))
        .route("/api/config/test-vision", post(test_vision))
        .route("/api/config/test-embedding", post(test_embedding))
        .route(
            "/api/conversations/{id}/plan-tasks",
            get(conversation_plan_tasks),
        )
        .route(
            "/api/monitor/execution/{id}/cancel",
            post(cancel_monitor_execution),
        )
        .route(
            "/api/monitor/executions",
            delete(delete_monitor_executions),
        )
        .route(
            "/api/monitor/executions/names",
            post(batch_monitor_execution_names),
        )
        .route("/api/monitor/calls-timeline", get(monitor_calls_timeline))
        .route("/api/mcp", post(mcp_endpoint))
        .route(
            "/api/projects/{id}/credentials",
            get(list_project_credentials).post(create_project_credential),
        )
        .route(
            "/api/projects/{id}/credentials/{credential_id}",
            put(update_project_credential).delete(delete_project_credential),
        )
        .route(
            "/api/projects/{id}/credentials/{credential_id}/revoke",
            post(revoke_project_credential),
        )
        .route("/api/projects/{id}/fact-graph", get(project_fact_graph))
        .route("/api/projects/{id}/lessons", get(list_project_lessons))
        .route(
            "/api/projects/{id}/lessons/extract",
            post(extract_project_lessons),
        )
        .route(
            "/api/projects/{id}/promote-attack-chain/{conversation_id}",
            post(promote_attack_chain),
        )
        .route("/api/storage/meta", get(storage_meta))
        .route("/api/storage/status", get(storage_status))
        .route("/api/storage/cleanup", post(storage_cleanup))
        .route("/api/system/update", get(system_update_status))
        .route("/api/system/update/branches", get(system_update_branches))
        .route("/api/system/update/job", get(system_update_job))
        .route("/api/system/update/check", post(system_update_check))
        .route("/api/system/update/apply", post(system_update_apply))
        .route("/api/system/update/restart", post(system_update_restart))
        .route("/api/system/update/rollback", post(system_update_rollback))
        .route(
            "/api/system/update/rollback/job",
            post(system_update_rollback_job),
        )
        .route("/api/system/update/adopt", post(system_update_adopt))
        .route("/api/system/update/source", post(system_update_source))
        .route("/api/terminal/run", post(terminal_run))
        .route("/api/terminal/run/stream", post(terminal_run_stream))
        .route("/api/terminal/ws", get(terminal_ws))
        .route("/api/vulnerabilities/cases", post(merge_vulnerability_case))
        .route(
            "/api/vulnerabilities/cases/{case_id}/split",
            post(split_vulnerability_case),
        )
        .route("/api/vulnerabilities/export", get(export_vulnerabilities))
        .route(
            "/api/vulnerabilities/{id}/context",
            get(vulnerability_context),
        )
        .route(
            "/api/vulnerabilities/{id}/download",
            get(download_vulnerability),
        )
        .route(
            "/api/vulnerabilities/{id}/export",
            get(export_vulnerability),
        )
        .route(
            "/api/vulnerabilities/{id}/retest",
            post(create_vulnerability_retest),
        )
        .route(
            "/api/vulnerability-alerts/subscription",
            get(get_alert_subscription).put(update_alert_subscription),
        )
}

async fn list_agent_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "chat:read")?;
    let mut tasks = Vec::new();
    for run in state.runtime.list_runs() {
        if run.status == "running"
            && state
                .db
                .user_can_access(
                    &authenticated.0.user.id,
                    &authenticated.0.scope,
                    "conversation",
                    &run.conversation_id,
                )
                .await?
        {
            tasks.push(run);
        }
    }
    Ok(Json(json!({"tasks": tasks})))
}

async fn list_completed_agent_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "chat:read")?;
    let mut tasks = Vec::new();
    for run in state.runtime.list_runs() {
        if run.status != "running"
            && state
                .db
                .user_can_access(
                    &authenticated.0.user.id,
                    &authenticated.0.scope,
                    "conversation",
                    &run.conversation_id,
                )
                .await?
        {
            tasks.push(run);
        }
    }
    Ok(Json(json!({"tasks": tasks})))
}

async fn cancel_agent_loop(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "agent:execute")?;
    let conversation_id = payload
        .get("conversationId")
        .or_else(|| payload.get("conversation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("conversationId is required".into()))?;
    ensure_conversation_access(&state, &authenticated, conversation_id).await?;
    let cancelled = state.runtime.cancel_conversation_runs(conversation_id);
    if cancelled == 0 {
        return Err(ApiError::NotFound(
            "no active task for this conversation".into(),
        ));
    }
    Ok(Json(json!({
        "status": "cancelling",
        "conversationId": conversation_id,
        "cancelledRuns": cancelled,
        "message": "已提交取消请求，任务将在当前步骤完成后停止。",
    })))
}

async fn subscribe_agent_task_events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    require(&authenticated, "chat:read")?;
    let conversation_id = query
        .get("conversationId")
        .or_else(|| query.get("conversation_id"))
        .map(String::as_str)
        .unwrap_or_default();
    if conversation_id.is_empty() {
        return Err(ApiError::BadRequest("conversationId is required".into()));
    }
    ensure_conversation_access(&state, &authenticated, conversation_id).await?;
    let run = state
        .runtime
        .list_runs()
        .into_iter()
        .find(|run| run.conversation_id == conversation_id && run.status == "running")
        .ok_or_else(|| ApiError::NotFound("no active task for this conversation".into()))?;
    let entry = state
        .runtime
        .run(&run.run_id)
        .ok_or_else(|| ApiError::NotFound("run not found".into()))?;
    let mut body = String::new();
    for event in entry.history() {
        body.push_str("data: ");
        body.push_str(
            &serde_json::to_string(&json!({
                "type": "event",
                "runId": run.run_id,
                "event": event,
            }))
            .map_err(|error| ApiError::Internal(error.to_string()))?,
        );
        body.push_str("\n\n");
    }
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    Ok(response)
}

async fn list_asset_collections(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "asset:read")?;
    let project_id = query.get("project_id").map(String::as_str).unwrap_or("");
    if project_id.is_empty() {
        return Err(ApiError::BadRequest("project_id is required".into()));
    }
    ensure_project_access(&state, &authenticated, project_id).await?;
    let rows = sqlx::query(
        "SELECT c.id, c.project_id, c.name, c.source, c.source_query, c.created_by, c.created_at, c.updated_at, COUNT(cm.asset_id) AS member_count FROM asset_collections c LEFT JOIN asset_collection_members cm ON cm.collection_id = c.id WHERE c.project_id = ? GROUP BY c.id ORDER BY c.updated_at DESC",
    )
    .bind(project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let collections = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "name": row.get::<String, _>("name"),
                "source": row.get::<String, _>("source"),
                "source_query": row.get::<String, _>("source_query"),
                "created_by": row.get::<String, _>("created_by"),
                "member_count": row.get::<i64, _>("member_count"),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"collections": collections})))
}

async fn get_asset_collection(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "asset:read")?;
    let row = sqlx::query(
        "SELECT id, project_id, name, source, source_query, created_by, created_at, updated_at FROM asset_collections WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("asset collection not found".into()))?;
    let project_id = row.get::<String, _>("project_id");
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let members = sqlx::query(
        "SELECT a.id, a.host, a.ip, a.port, a.domain, a.protocol, a.status, a.risk_level, a.tags_json, a.updated_at FROM assets a JOIN asset_collection_members m ON m.asset_id = a.id WHERE m.collection_id = ? ORDER BY a.updated_at DESC",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let assets = members
        .iter()
        .map(|asset| {
            json!({
                "id": asset.get::<String, _>("id"),
                "host": asset.get::<String, _>("host"),
                "ip": asset.get::<String, _>("ip"),
                "port": asset.get::<i64, _>("port"),
                "domain": asset.get::<String, _>("domain"),
                "protocol": asset.get::<String, _>("protocol"),
                "status": asset.get::<String, _>("status"),
                "risk_level": asset.get::<String, _>("risk_level"),
                "tags": serde_json::from_str::<Value>(&asset.get::<String, _>("tags_json")).unwrap_or_else(|_| json!([])),
                "updated_at": asset.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "collection": {
            "id": row.get::<String, _>("id"),
            "project_id": project_id,
            "name": row.get::<String, _>("name"),
            "source": row.get::<String, _>("source"),
            "source_query": row.get::<String, _>("source_query"),
            "created_by": row.get::<String, _>("created_by"),
            "member_count": assets.len(),
            "created_at": row.get::<String, _>("created_at"),
            "updated_at": row.get::<String, _>("updated_at"),
        },
        "assets": assets,
        "meaning": "observed 统计该集合中已有观察证据的资产，扫描覆盖另行计算。",
    })))
}

async fn list_asset_facts(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "asset:read")?;
    if state
        .db
        .get_asset(&id, &authenticated.0.user.id, &authenticated.0.scope)
        .await?
        .is_none()
    {
        return Err(ApiError::NotFound("asset not found".into()));
    }
    let rows = sqlx::query(
        "SELECT f.id, f.project_id, f.fact_key, f.category, f.summary, f.confidence, f.pinned, f.updated_at FROM project_facts f JOIN project_fact_assets fa ON fa.fact_id = f.id WHERE fa.asset_id = ? ORDER BY f.pinned DESC, f.updated_at DESC",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let facts = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "fact_key": row.get::<String, _>("fact_key"),
                "category": row.get::<String, _>("category"),
                "summary": row.get::<String, _>("summary"),
                "confidence": row.get::<String, _>("confidence"),
                "pinned": row.get::<i64, _>("pinned") != 0,
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"facts": facts})))
}

async fn record_asset_scans(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "asset:write")?;
    let scans = payload
        .get("scans")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::BadRequest("scans is required".into()))?;
    if scans.is_empty() || scans.len() > 10_000 {
        return Err(ApiError::BadRequest(
            "scans must contain 1-10000 items".into(),
        ));
    }
    let now = sqlite_time_now();
    let mut updated = 0_u64;
    for scan in scans {
        let asset_id = required(scan, "asset_id")?;
        let conversation_id = text(scan, "conversation_id");
        let queue_id = text(scan, "queue_id");
        let task_id = text(scan, "task_id");
        if conversation_id.is_empty() && task_id.is_empty() {
            return Err(ApiError::BadRequest(
                "conversation_id or task_id is required".into(),
            ));
        }
        if state
            .db
            .get_asset(&asset_id, &authenticated.0.user.id, &authenticated.0.scope)
            .await?
            .is_none()
        {
            return Err(ApiError::Forbidden(
                "asset does not exist or is not accessible".into(),
            ));
        }
        if !conversation_id.is_empty() {
            ensure_conversation_access(&state, &authenticated, &conversation_id).await?;
        }
        updated += sqlx::query(
            "UPDATE assets SET last_scan_at = ?, last_scan_conversation_id = ?, last_scan_queue_id = ?, last_scan_task_id = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(conversation_id)
        .bind(queue_id)
        .bind(task_id)
        .bind(&now)
        .bind(&asset_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .rows_affected();
    }
    Ok(Json(json!({"updated": updated})))
}

fn shared_asset_identity(left: &crate::assets::Asset, right: &crate::assets::Asset) -> bool {
    let left_domain = left.domain.trim().to_ascii_lowercase();
    let right_domain = right.domain.trim().to_ascii_lowercase();
    let left_ip = left.ip.trim().to_ascii_lowercase();
    let right_ip = right.ip.trim().to_ascii_lowercase();
    let left_host = left.host.trim().to_ascii_lowercase();
    let right_host = right.host.trim().to_ascii_lowercase();
    (!left_domain.is_empty() && left_domain == right_domain)
        || (!left_ip.is_empty() && left_ip == right_ip)
        || (!left_host.is_empty() && left_host == right_host)
}

async fn merge_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "asset:write")?;
    let ids = string_ids(&payload, "asset_ids")?;
    if ids.len() < 2 || ids.len() > 100 {
        return Err(ApiError::BadRequest(
            "asset_ids must contain 2-100 items".into(),
        ));
    }
    let primary_id = {
        let value = text(&payload, "primary_id");
        if value.is_empty() { ids[0].clone() } else { value }
    };
    let mut assets = Vec::new();
    for id in &ids {
        let asset = state
            .db
            .get_asset(id, &authenticated.0.user.id, &authenticated.0.scope)
            .await?
            .ok_or_else(|| ApiError::NotFound(format!("asset not found: {id}")))?;
        assets.push(asset);
    }
    let primary_index = assets
        .iter()
        .position(|asset| asset.id == primary_id)
        .ok_or_else(|| ApiError::BadRequest("primary asset must be selected".into()))?;
    let primary = assets.remove(primary_index);
    if assets.iter().any(|asset| asset.project_id != primary.project_id) {
        return Err(ApiError::BadRequest(
            "only assets in the same project can be merged".into(),
        ));
    }
    if assets
        .iter()
        .any(|asset| !shared_asset_identity(&primary, asset))
    {
        return Err(ApiError::BadRequest(
            "selected assets do not share a domain, IP, or host".into(),
        ));
    }
    let mut merged = primary.clone();
    for asset in &assets {
        if merged.host.is_empty() {
            merged.host = asset.host.clone();
        }
        if merged.ip.is_empty() {
            merged.ip = asset.ip.clone();
        }
        if merged.domain.is_empty() {
            merged.domain = asset.domain.clone();
        }
        if merged.protocol.is_empty() {
            merged.protocol = asset.protocol.clone();
        }
        if merged.title.is_empty() {
            merged.title = asset.title.clone();
        }
        if merged.server.is_empty() {
            merged.server = asset.server.clone();
        }
        for tag in &asset.tags {
            if !merged.tags.contains(tag) {
                merged.tags.push(tag.clone());
            }
        }
    }
    merged.tags.truncate(30);
    let other_ids = assets.iter().map(|asset| asset.id.clone()).collect::<Vec<_>>();
    let mut transaction = state
        .db
        .pool()
        .begin()
        .await
        .map_err(DatabaseError::from)?;
    let tags = serde_json::to_string(&merged.tags).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "UPDATE assets SET host = ?, ip = ?, domain = ?, protocol = ?, title = ?, server = ?, tags_json = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&merged.host)
    .bind(&merged.ip)
    .bind(&merged.domain)
    .bind(&merged.protocol)
    .bind(&merged.title)
    .bind(&merged.server)
    .bind(tags)
    .bind(sqlite_time_now())
    .bind(&primary_id)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    for other_id in &other_ids {
        for statement in [
            "INSERT OR IGNORE INTO asset_collection_members (collection_id, asset_id, created_at) SELECT collection_id, ?, created_at FROM asset_collection_members WHERE asset_id = ?",
            "INSERT OR IGNORE INTO project_fact_assets (fact_id, asset_id) SELECT fact_id, ? FROM project_fact_assets WHERE asset_id = ?",
        ] {
            sqlx::query(statement)
                .bind(&primary_id)
                .bind(other_id)
                .execute(&mut *transaction)
                .await
                .map_err(DatabaseError::from)?;
        }
        for statement in [
            "DELETE FROM asset_collection_members WHERE asset_id = ?",
            "DELETE FROM project_fact_assets WHERE asset_id = ?",
            "DELETE FROM assets WHERE id = ?",
        ] {
            sqlx::query(statement)
                .bind(other_id)
                .execute(&mut *transaction)
                .await
                .map_err(DatabaseError::from)?;
        }
    }
    transaction.commit().await.map_err(DatabaseError::from)?;
    let merged = state
        .db
        .get_asset(&primary_id, &authenticated.0.user.id, &authenticated.0.scope)
        .await?
        .ok_or_else(|| ApiError::NotFound("merged asset not found".into()))?;
    Ok(Json(json!({
        "asset": merged,
        "merged_ids": other_ids,
    })))
}

#[derive(Clone)]
struct ProbeTarget {
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LiveProbeConfig {
    #[serde(default)]
    ai: crate::config::AiConfig,
    #[serde(default)]
    openai: crate::config::OpenAiConfig,
}

fn live_probe_config(state: &AppState) -> LiveProbeConfig {
    state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_yaml::from_value::<LiveProbeConfig>(document.clone()).ok())
        .unwrap_or_else(|| LiveProbeConfig {
            ai: state.config.ai.clone(),
            openai: state.config.openai.clone(),
        })
}

fn nested_text<'a>(payload: &'a Value, containers: &[&str], key: &str) -> Option<&'a str> {
    containers.iter().find_map(|container| {
        payload
            .get(*container)
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

fn probe_value(payload: &Value, containers: &[&str], key: &str) -> String {
    nested_text(payload, containers, key)
        .or_else(|| payload.get(key).and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn probe_headers(payload: &Value, containers: &[&str]) -> Option<BTreeMap<String, String>> {
    let value = containers
        .iter()
        .find_map(|container| payload.get(*container).and_then(|value| value.get("headers")))
        .or_else(|| payload.get("headers"))?;
    let headers = value
        .as_object()?
        .iter()
        .filter_map(|(key, value)| {
            value
                .as_str()
                .map(|value| (key.trim().to_owned(), value.trim().to_owned()))
        })
        .filter(|(key, _)| !key.is_empty())
        .collect::<BTreeMap<_, _>>();
    (!headers.is_empty()).then_some(headers)
}

fn is_masked_probe_secret(value: &str) -> bool {
    matches!(value.trim(), "***" | "********" | "[REDACTED]")
        || value.trim().starts_with("••••")
}

fn normalize_probe_channel_id(raw: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for character in raw.trim().to_ascii_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "default".into()
    } else {
        slug.to_owned()
    }
}

#[derive(Default)]
struct ProbeDefaults {
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
    headers: BTreeMap<String, String>,
}

fn probe_defaults_from_channel(channel: &crate::config::AiChannelConfig) -> ProbeDefaults {
    ProbeDefaults {
        provider: channel.provider.clone(),
        base_url: channel.base_url.clone(),
        api_key: channel.api_key.clone(),
        model: channel.model.clone(),
        headers: channel.headers.clone(),
    }
}

fn probe_defaults_from_legacy(legacy: &crate::config::OpenAiConfig) -> ProbeDefaults {
    ProbeDefaults {
        provider: legacy.provider.clone(),
        base_url: legacy.base_url.clone(),
        api_key: legacy.api_key.clone(),
        model: legacy.model.clone(),
        headers: legacy.headers.clone(),
    }
}

fn resolve_probe_endpoint(
    state: &AppState,
    payload: &Value,
    containers: &[&str],
) -> Result<ProbeTarget, ApiError> {
    let channel_id = probe_value(payload, containers, "channel_id");
    let credential_scope = probe_value(payload, containers, "credential_scope");
    let live = live_probe_config(state);
    let mut stored = ProbeDefaults::default();
    if credential_scope != "new_channel" {
        if !channel_id.is_empty() {
            if let Some(channel) = live.ai.channels.get(&channel_id) {
                stored = probe_defaults_from_channel(channel);
            } else if let Some(channel) = live.ai.channels.iter().find_map(|(id, channel)| {
                (normalize_probe_channel_id(id) == normalize_probe_channel_id(&channel_id))
                    .then_some(channel)
            }) {
                stored = probe_defaults_from_channel(channel);
            }
        } else if credential_scope == "openai" || live.ai.channels.is_empty() {
            stored = probe_defaults_from_legacy(&live.openai);
        } else if let Some(channel) = live.ai.channels.get(&live.ai.default_channel) {
            stored = probe_defaults_from_channel(channel);
        } else if let Some(channel) = live.ai.channels.values().next() {
            stored = probe_defaults_from_channel(channel);
        }
    }
    let mut provider = probe_value(payload, containers, "provider");
    if provider.is_empty() {
        provider = stored.provider;
    }
    let mut base_url = probe_value(payload, containers, "base_url");
    if base_url.is_empty() {
        base_url = stored.base_url;
    }
    if base_url.is_empty() {
        base_url = if provider.contains("claude") || provider.contains("anthropic") {
            "https://api.anthropic.com/v1".into()
        } else {
            "https://api.openai.com/v1".into()
        };
    }
    let mut api_key = probe_value(payload, containers, "api_key");
    if api_key.is_empty() || is_masked_probe_secret(&api_key) {
        api_key = stored.api_key;
    }
    let mut model = probe_value(payload, containers, "model");
    if model.is_empty() {
        model = stored.model;
    }
    let headers = probe_headers(payload, containers).unwrap_or(stored.headers);
    Ok(ProbeTarget {
        provider: provider.to_ascii_lowercase(),
        base_url: base_url.trim_end_matches('/').to_owned(),
        api_key,
        model,
        headers,
    })
}

fn resolve_probe_target(
    state: &AppState,
    payload: &Value,
    containers: &[&str],
) -> Result<ProbeTarget, ApiError> {
    let target = resolve_probe_endpoint(state, payload, containers)?;
    if target.api_key.is_empty() {
        return Err(ApiError::BadRequest("API Key is required".into()));
    }
    if target.model.is_empty() {
        return Err(ApiError::BadRequest("model is required".into()));
    }
    Ok(target)
}

async fn detect_context(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    let target = resolve_probe_endpoint(&state, &payload, &["openai"])?;
    if target.model.is_empty() {
        return Err(ApiError::BadRequest("model is required".into()));
    }
    if target.provider.contains("claude") || target.provider.contains("anthropic") {
        return Ok(Json(json!({
            "success": false,
            "supported": false,
            "error": "Claude (Anthropic Messages API) 不提供上下文窗口探测，请手动填写",
        })));
    }
    let info = crate::modelmeta::detect_context(
        &target.base_url,
        &target.model,
        &target.api_key,
        &target.headers,
    )
    .await;
    if info.probe_failed {
        let error = if info.probe_status > 0 {
            format!(
                "模型元数据接口返回 HTTP {}，无法自动检测上下文窗口，请检查服务状态或手动填写",
                info.probe_status
            )
        } else {
            "未能访问模型元数据接口，无法自动检测上下文窗口，请检查服务状态、Base URL 或手动填写"
                .into()
        };
        return Ok(Json(json!({
            "success": false,
            "model": target.model,
            "error": error,
            "status_code": info.probe_status,
        })));
    }
    let mut warnings = info.warnings.clone();
    if info.context_window == 0
        && !info.runtime_unknown
        && !warnings
            .iter()
            .any(|warning| warning == crate::modelmeta::WARNING_CONTEXT_UNKNOWN)
    {
        warnings.insert(0, crate::modelmeta::WARNING_CONTEXT_UNKNOWN.into());
    }
    if info.context_window > 0 {
        let max_total_tokens = payload
            .get("max_total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if max_total_tokens > info.context_window
            && !warnings
                .iter()
                .any(|warning| warning == crate::modelmeta::WARNING_BUDGET_EXCEEDS_WINDOW)
        {
            warnings.push(crate::modelmeta::WARNING_BUDGET_EXCEEDS_WINDOW.into());
        }
    }
    let mut response = json!({
        "success": true,
        "model": target.model,
        "context_profile": text(&payload, "context_profile"),
    });
    if !info.backend.is_empty() {
        response["context_backend"] = json!(info.backend);
    }
    if info.context_window > 0 {
        response["context_window"] = json!(info.context_window);
    }
    if !info.source.is_empty() {
        response["context_source"] = json!(info.source);
    }
    if info.loaded {
        response["context_loaded"] = json!(true);
    }
    if info.runtime_slots > 0 {
        response["context_slots"] = json!(info.runtime_slots);
    }
    if info.runtime_unknown {
        response["context_runtime_unknown"] = json!(true);
    }
    if !warnings.is_empty() {
        let mut deduped = Vec::new();
        for warning in warnings {
            if !warning.is_empty() && !deduped.contains(&warning) {
                deduped.push(warning);
            }
        }
        response["context_warnings"] = json!(deduped);
    }
    Ok(Json(response))
}

fn truncate_upstream_body(body: &str) -> String {
    body.chars().take(500).collect()
}

async fn probe_chat(
    state: &AppState,
    payload: &Value,
    containers: &[&str],
    embedding: bool,
) -> Result<Json<Value>, ApiError> {
    let target = resolve_probe_target(state, payload, containers)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let started = Instant::now();
    let is_anthropic =
        target.provider.contains("claude") || target.provider.contains("anthropic");
    let (_, mut request) = if embedding {
        (
            format!("{}/embeddings", target.base_url),
            client
                .post(format!("{}/embeddings", target.base_url))
                .bearer_auth(&target.api_key)
                .json(&json!({"model": target.model, "input": "connectivity ping"})),
        )
    } else if is_anthropic {
        (
            format!("{}/messages", target.base_url),
            client
                .post(format!("{}/messages", target.base_url))
                .header("x-api-key", &target.api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": target.model,
                    "max_tokens": 5,
                    "messages": [{"role": "user", "content": "Hi"}],
                })),
        )
    } else {
        (
            format!("{}/chat/completions", target.base_url),
            client
                .post(format!("{}/chat/completions", target.base_url))
                .bearer_auth(&target.api_key)
                .json(&json!({
                    "model": target.model,
                    "messages": [{"role": "user", "content": "Hi"}],
                    "max_tokens": 5,
                })),
        )
    };
    for (name, value) in &target.headers {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            request = request.header(name, value);
        }
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let mut result = json!({
                "success": status.is_success(),
                "model": target.model,
                "status_code": status.as_u16(),
                "latency_ms": started.elapsed().as_millis() as u64,
            });
            if !status.is_success() {
                result["error"] = Value::String(format!(
                    "upstream returned HTTP {}: {}",
                    status.as_u16(),
                    truncate_upstream_body(&body)
                ));
            } else if embedding {
                let dimensions = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|value| value.pointer("/data/0/embedding").and_then(Value::as_array).map(Vec::len));
                result["dimensions"] = json!(dimensions);
            }
            Ok(Json(result))
        }
        Err(error) => Ok(Json(json!({
            "success": false,
            "model": target.model,
            "latency_ms": started.elapsed().as_millis() as u64,
            "error": format!("connection failed: {error}"),
        }))),
    }
}

fn model_context_from_entry(entry: &Value) -> u64 {
    for key in [
        "max_model_len",
        "context_length",
        "max_context_length",
        "context_window",
    ] {
        let value = entry.get(key);
        let number = value
            .and_then(Value::as_u64)
            .or_else(|| value.and_then(Value::as_i64).map(|value| value.max(0) as u64))
            .or_else(|| {
                value
                    .and_then(Value::as_str)
                    .and_then(|value| value.trim().parse::<u64>().ok())
            })
            .unwrap_or(0);
        if number > 0 {
            return number;
        }
    }
    0
}

async fn list_models(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    let target = resolve_probe_endpoint(&state, &payload, &["openai"])?;
    let provider = if target.provider.trim().is_empty() {
        "openai"
    } else {
        target.provider.as_str()
    };
    if matches!(provider, "claude" | "anthropic") {
        return Ok(Json(json!({
            "success": false,
            "supported": false,
            "error": "Claude (Anthropic Messages API) 不支持自动获取模型列表，请手动填写",
        })));
    }
    if target.api_key.trim().is_empty() {
        return Err(ApiError::BadRequest("API Key 不能为空".into()));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut request = client
        .get(format!(
            "{}/models",
            target.base_url.trim_end_matches('/')
        ))
        .header(reqwest::header::ACCEPT, "application/json")
        .bearer_auth(target.api_key.trim());
    for (name, value) in &target.headers {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            request = request.header(name, value);
        }
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return Ok(Json(json!({
                "success": false,
                "supported": true,
                "error": error.to_string(),
            })));
        }
    };
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Ok(Json(json!({
            "success": false,
            "supported": true,
            "error": format!(
                "API 返回错误 (HTTP {}): {}",
                status.as_u16(),
                truncate_upstream_body(&body)
            ),
        })));
    }
    let parsed = match serde_json::from_str::<Value>(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Ok(Json(json!({
                "success": false,
                "supported": true,
                "error": format!("模型列表响应解析失败: {error}"),
            })));
        }
    };
    let entries = parsed
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("models").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    let mut models = Vec::new();
    let mut defaults = serde_json::Map::new();
    for entry in &entries {
        let Some(id) = entry
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| entry.get("name").and_then(Value::as_str))
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if models.iter().any(|existing| existing == id) {
            continue;
        }
        models.push(id.to_owned());
        let window = model_context_from_entry(entry);
        if window > 0 {
            defaults.insert(id.to_owned(), json!({"context_window": window}));
        }
    }
    let count = models.len();
    Ok(Json(json!({
        "success": true,
        "supported": true,
        "models": models,
        "model_defaults": defaults,
        "count": count,
    })))
}

async fn test_openai(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    probe_chat(&state, &payload, &["openai"], false).await
}

async fn test_typesafe(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    let mut payload = payload;
    if payload.get("provider").is_none() {
        payload["provider"] = Value::String("openai".into());
    }
    probe_chat(&state, &payload, &["typesafe"], false).await
}

async fn test_audit_model(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    probe_chat(&state, &payload, &["audit_model", "openai"], false).await
}

async fn test_vision(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    probe_chat(&state, &payload, &["vision", "openai"], false).await
}

async fn test_embedding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:read")?;
    probe_chat(&state, &payload, &["embedding", "openai"], true).await
}

async fn conversation_plan_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "chat:read")?;
    ensure_conversation_access(&state, &authenticated, &id).await?;
    let directory = PathBuf::from(&state.config.agent.workspace_root_dir).join(&id);
    let mut tasks = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&directory).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = tokio::fs::read_to_string(entry.path()).await
                && let Ok(mut value) = serde_json::from_str::<Value>(&raw)
                && value.get("status").is_some()
                && value.get("subject").is_some()
            {
                if value.get("id").is_none() {
                    value["id"] = Value::String(
                        entry
                            .path()
                            .file_stem()
                            .and_then(|value| value.to_str())
                            .unwrap_or_default()
                            .to_owned(),
                    );
                }
                tasks.push(value);
            }
        }
    }
    tasks.sort_by(|left, right| {
        left.get("id")
            .and_then(Value::as_str)
            .cmp(&right.get("id").and_then(Value::as_str))
    });
    let completed = tasks
        .iter()
        .filter(|task| task.get("status").and_then(Value::as_str) == Some("completed"))
        .count();
    let active_step = tasks
        .iter()
        .position(|task| task.get("status").and_then(Value::as_str) == Some("in_progress"))
        .map(|index| index + 1)
        .or_else(|| {
            tasks
                .iter()
                .position(|task| task.get("status").and_then(Value::as_str) != Some("completed"))
                .map(|index| index + 1)
        })
        .unwrap_or_default();
    let running = state.runtime.list_runs().iter().any(|run| {
        run.conversation_id == id && run.status == "running"
    });
    Ok(Json(json!({
        "tasks": tasks,
        "total": tasks.len(),
        "completed": completed,
        "activeStep": active_step,
        "running": running,
    })))
}

async fn cancel_monitor_execution(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:write")?;
    let conversation_id = sqlx::query_scalar::<_, Option<String>>(
        "SELECT conversation_id FROM tool_executions WHERE id = ? AND (? = 'all' OR owner_user_id = ?)",
    )
    .bind(&id)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("execution not found".into()))?;
    if let Some(conversation_id) = conversation_id.filter(|value| !value.is_empty()) {
        state.runtime.cancel_conversation_runs(&conversation_id);
    }
    let note = text(&payload, "note");
    let message = if note.is_empty() {
        "cancelled by operator".to_owned()
    } else {
        format!("cancelled by operator: {note}")
    };
    sqlx::query(
        "UPDATE tool_executions SET status = 'cancelled', error = ?, end_time = ?, duration_ms = COALESCE(duration_ms, CAST((julianday(?) - julianday(start_time)) * 86400000 AS INTEGER)) WHERE id = ? AND status = 'running'",
    )
    .bind(&message)
    .bind(sqlite_time_now())
    .bind(sqlite_time_now())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "message": "已发送终止信号",
        "executionId": id,
    })))
}

async fn delete_monitor_executions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:delete")?;
    let ids = string_ids(&payload, "ids")?;
    let mut deleted = 0_u64;
    for id in ids {
        let exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM tool_executions WHERE id = ? AND (? = 'all' OR owner_user_id = ?)",
        )
        .bind(&id)
        .bind(&authenticated.0.scope)
        .bind(&authenticated.0.user.id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if exists == 0 {
            return Err(ApiError::Forbidden("execution access denied".into()));
        }
        deleted += sqlx::query("DELETE FROM tool_executions WHERE id = ?")
            .bind(&id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .rows_affected();
    }
    Ok(Json(json!({"deleted": deleted})))
}

async fn batch_monitor_execution_names(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:read")?;
    let ids = string_ids(&payload, "ids")?;
    let mut result = serde_json::Map::new();
    for id in ids {
        let row = sqlx::query(
            "SELECT tool_name, status FROM tool_executions WHERE id = ? AND (? = 'all' OR owner_user_id = ?)",
        )
        .bind(&id)
        .bind(&authenticated.0.scope)
        .bind(&authenticated.0.user.id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if let Some(row) = row {
            result.insert(
                id,
                json!({
                    "toolName": row.get::<String, _>("tool_name"),
                    "status": row.get::<String, _>("status"),
                }),
            );
        }
    }
    Ok(Json(Value::Object(result)))
}

async fn monitor_calls_timeline(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:read")?;
    let range = query.get("range").map(String::as_str).unwrap_or("7d");
    let (modifier, bucket) = match range {
        "24h" => ("-24 hours", "%Y-%m-%dT%H:00:00Z"),
        "30d" => ("-30 days", "%Y-%m-%dT00:00:00Z"),
        "7d" => ("-7 days", "%Y-%m-%dT%H:00:00Z"),
        _ => return Err(ApiError::BadRequest("range must be 24h, 7d, or 30d".into())),
    };
    let rows = sqlx::query(
        "SELECT strftime(?, start_time) AS bucket, COUNT(*) AS total, SUM(CASE WHEN status IN ('failed','timeout','cancelled') THEN 1 ELSE 0 END) AS failed, SUM(CASE WHEN status = 'blocked' THEN 1 ELSE 0 END) AS blocked FROM tool_executions WHERE start_time >= datetime('now', ?) AND (? = 'all' OR owner_user_id = ?) GROUP BY bucket ORDER BY bucket ASC",
    )
    .bind(bucket)
    .bind(modifier)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut points = Vec::new();
    let mut summary_total = 0_i64;
    let mut peak = 0_i64;
    for row in rows {
        let total = row.get::<i64, _>("total");
        summary_total += total;
        peak = peak.max(total);
        points.push(json!({
            "t": row.get::<String, _>("bucket"),
            "total": total,
            "failed": row.get::<Option<i64>, _>("failed").unwrap_or(0),
            "blocked": row.get::<Option<i64>, _>("blocked").unwrap_or(0),
        }));
    }
    Ok(Json(json!({
        "range": range,
        "points": points,
        "summary": {
            "totalCalls": summary_total,
            "peak": peak,
        }
    })))
}

const CREDENTIAL_COLUMNS: &str = "id, project_id, label, role_tag, auth_kind, username, target_scope, allowed_purposes, secret_enc, secret_hint, notes, expires_at, revoked_at, revoked_reason, revision, created_at, updated_at";

fn credential_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.get::<String, _>("project_id"),
        "label": row.get::<String, _>("label"),
        "role_tag": row.get::<String, _>("role_tag"),
        "auth_kind": row.get::<String, _>("auth_kind"),
        "username": row.get::<String, _>("username"),
        "target_scope": row.get::<String, _>("target_scope"),
        "allowed_purposes": serde_json::from_str::<Value>(&row.get::<String, _>("allowed_purposes")).unwrap_or_else(|_| json!([])),
        "secret_set": !row.get::<String, _>("secret_enc").is_empty(),
        "secret_hint": row.get::<String, _>("secret_hint"),
        "notes": row.get::<String, _>("notes"),
        "expires_at": row.try_get::<Option<String>, _>("expires_at").ok().flatten(),
        "revoked_at": row.try_get::<Option<String>, _>("revoked_at").ok().flatten(),
        "revoked_reason": row.get::<String, _>("revoked_reason"),
        "revision": row.get::<i64, _>("revision"),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

fn credential_kind(value: &str) -> &'static str {
    match value.to_ascii_lowercase().as_str() {
        "password" => "password",
        "cookie" => "cookie",
        "bearer" => "bearer",
        "header" => "header",
        "api_key" => "api_key",
        _ => "other",
    }
}

fn secret_hint(secret: &str) -> String {
    let suffix = secret
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    format!("••••{suffix}")
}

async fn list_project_credentials(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:read")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let rows = sqlx::query(&format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM project_credentials WHERE project_id = ? ORDER BY updated_at DESC, id"
    ))
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "credentials": rows.iter().map(credential_json).collect::<Vec<_>>()
    })))
}

async fn create_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let label = required(&payload, "label")?;
    let secret = required(&payload, "secret")?;
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    let encrypted = crate::secrets::encrypt_for_state(&state, &secret)?;
    sqlx::query(
        "INSERT INTO project_credentials (id, project_id, label, role_tag, auth_kind, username, target_scope, allowed_purposes, secret_enc, secret_hint, notes, expires_at, revision, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(label)
    .bind(text(&payload, "role_tag"))
    .bind(credential_kind(&text(&payload, "auth_kind")))
    .bind(text(&payload, "username"))
    .bind(text(&payload, "target_scope"))
    .bind(payload.get("allowed_purposes").cloned().unwrap_or_else(|| json!([])).to_string())
    .bind(encrypted)
    .bind(secret_hint(&secret))
    .bind(text(&payload, "notes"))
    .bind(payload.get("expires_at").and_then(Value::as_str))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = credential_row(&state, &project_id, &id).await?;
    Ok((StatusCode::CREATED, Json(json!({"credential": credential_json(&row)}))))
}

async fn credential_row(
    state: &AppState,
    project_id: &str,
    credential_id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(&format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM project_credentials WHERE project_id = ? AND id = ?"
    ))
    .bind(project_id)
    .bind(credential_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("credential not found".into()))
}

async fn update_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, credential_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let current = credential_row(&state, &project_id, &credential_id).await?;
    let label = payload
        .get("label")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| current.get::<String, _>("label"));
    let supplied_secret = text(&payload, "secret");
    let (secret_enc, hint) = if supplied_secret.is_empty() {
        (
            current.get::<String, _>("secret_enc"),
            current.get::<String, _>("secret_hint"),
        )
    } else {
        (
            crate::secrets::encrypt_for_state(&state, &supplied_secret)?,
            secret_hint(&supplied_secret),
        )
    };
    let allowed_purposes = payload
        .get("allowed_purposes")
        .cloned()
        .map(|value| value.to_string())
        .unwrap_or_else(|| current.get::<String, _>("allowed_purposes"));
    let expires_at = payload
        .get("expires_at")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| current.try_get::<Option<String>, _>("expires_at").ok().flatten());
    sqlx::query(
        "UPDATE project_credentials SET label = ?, role_tag = ?, auth_kind = ?, username = ?, target_scope = ?, allowed_purposes = ?, secret_enc = ?, secret_hint = ?, notes = ?, expires_at = ?, revision = revision + 1, updated_at = ? WHERE project_id = ? AND id = ?",
    )
    .bind(label)
    .bind(payload.get("role_tag").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("role_tag")))
    .bind(credential_kind(&payload.get("auth_kind").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("auth_kind"))))
    .bind(payload.get("username").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("username")))
    .bind(payload.get("target_scope").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("target_scope")))
    .bind(allowed_purposes)
    .bind(secret_enc)
    .bind(hint)
    .bind(payload.get("notes").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("notes")))
    .bind(expires_at)
    .bind(sqlite_time_now())
    .bind(&project_id)
    .bind(&credential_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = credential_row(&state, &project_id, &credential_id).await?;
    Ok(Json(json!({"credential": credential_json(&row)})))
}

async fn revoke_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, credential_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    credential_row(&state, &project_id, &credential_id).await?;
    let reason = text(&payload, "reason");
    let now = sqlite_time_now();
    sqlx::query(
        "UPDATE project_credentials SET revoked_at = COALESCE(revoked_at, ?), revoked_reason = ?, revision = revision + 1, updated_at = ? WHERE project_id = ? AND id = ?",
    )
    .bind(&now)
    .bind(reason)
    .bind(&now)
    .bind(&project_id)
    .bind(&credential_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = credential_row(&state, &project_id, &credential_id).await?;
    Ok(Json(json!({"credential": credential_json(&row)})))
}

async fn delete_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, credential_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let deleted = sqlx::query(
        "DELETE FROM project_credentials WHERE project_id = ? AND id = ?",
    )
    .bind(&project_id)
    .bind(&credential_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .rows_affected();
    if deleted == 0 {
        return Err(ApiError::NotFound("credential not found".into()));
    }
    Ok(Json(json!({"deleted": true})))
}

async fn project_fact_graph(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:read")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let facts = sqlx::query(
        "SELECT id, project_id, fact_key, category, summary, body, confidence, pinned, related_vulnerability_id, created_at, updated_at FROM project_facts WHERE project_id = ? ORDER BY updated_at DESC",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let edges = sqlx::query(
        "SELECT id, project_id, source_fact_key, target_fact_key, edge_type, confidence, source_conversation_id, created_at, updated_at FROM project_fact_edges WHERE project_id = ? ORDER BY created_at ASC",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let nodes = facts
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "fact_key": row.get::<String, _>("fact_key"),
                "category": row.get::<String, _>("category"),
                "summary": row.get::<String, _>("summary"),
                "body": row.get::<String, _>("body"),
                "confidence": row.get::<String, _>("confidence"),
                "pinned": row.get::<i64, _>("pinned") != 0,
                "related_vulnerability_id": row.try_get::<Option<String>, _>("related_vulnerability_id").ok().flatten(),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    let edge_values = edges
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "source_fact_key": row.get::<String, _>("source_fact_key"),
                "target_fact_key": row.get::<String, _>("target_fact_key"),
                "edge_type": row.get::<String, _>("edge_type"),
                "confidence": row.get::<String, _>("confidence"),
                "source_conversation_id": row.try_get::<Option<String>, _>("source_conversation_id").ok().flatten(),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"nodes": nodes, "edges": edge_values})))
}

async fn list_project_lessons(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:read")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let project = state
        .db
        .get_project(&project_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("project not found".into()))?;
    let rows = sqlx::query(
        "SELECT id, project_id, kind, cue, action, vulnerability_type, summary, status, support, created_at, updated_at FROM project_lessons WHERE project_id = ? ORDER BY CASE kind WHEN 'positive' THEN 1 WHEN 'negative' THEN 2 ELSE 3 END, support DESC, updated_at DESC, id",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "kind": row.get::<String, _>("kind"),
                "cue": row.get::<String, _>("cue"),
                "action": row.get::<String, _>("action"),
                "vulnerability_type": row.get::<String, _>("vulnerability_type"),
                "summary": row.get::<String, _>("summary"),
                "status": row.get::<String, _>("status"),
                "support": row.get::<i64, _>("support"),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "lessons_mode": project.lessons_mode,
        "items": items,
    })))
}

async fn extract_project_lessons(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Response, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let project = state
        .db
        .get_project(&project_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("project not found".into()))?;
    if project.lessons_mode == "off" {
        return Err(ApiError::Conflict(
            "enable project lessons in shadow or inject mode first".into(),
        ));
    }
    let findings = sqlx::query(
        "SELECT id, status, vulnerability_type, severity FROM vulnerabilities WHERE project_id = ? AND manually_archived = 0",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let now = sqlite_time_now();
    let mut transaction = state
        .db
        .pool()
        .begin()
        .await
        .map_err(DatabaseError::from)?;
    for finding in findings {
        let finding_id = finding.get::<String, _>("id");
        let status = finding.get::<String, _>("status");
        let (kind, action) = match status.as_str() {
            "confirmed" => ("positive", "记录确认结论并跟踪修复。"),
            "fixed" => ("positive", "归档修复结论，保留证据索引。"),
            "false_positive" => (
                "negative",
                "保留误报处置依据，新证据出现时由人工重新评估。",
            ),
            "ignored" => ("negative", "保留忽略原因并记录复核责任人。"),
            "inconclusive" => ("caution", "标记证据不足，等待人工复核。"),
            _ => continue,
        };
        let vulnerability_type = finding.get::<String, _>("vulnerability_type");
        let severity = finding.get::<String, _>("severity");
        let summary = if vulnerability_type.trim().is_empty() {
            format!("{status} finding")
        } else {
            format!("{vulnerability_type} · {severity} · {status}")
        };
        let dedupe = format!("{kind}:{summary}:{action}");
        let lesson_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO project_lessons (id, project_id, kind, cue, action, vulnerability_type, summary, dedupe_key, status, support, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'active', 0, ?, ?) ON CONFLICT(project_id, dedupe_key) DO UPDATE SET updated_at = excluded.updated_at",
        )
        .bind(&lesson_id)
        .bind(&project_id)
        .bind(kind)
        .bind(&status)
        .bind(action)
        .bind(&vulnerability_type)
        .bind(&summary)
        .bind(&dedupe)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        let lesson_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM project_lessons WHERE project_id = ? AND dedupe_key = ?",
        )
        .bind(&project_id)
        .bind(&dedupe)
        .fetch_one(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        sqlx::query(
            "UPDATE project_lesson_evidence SET withdrawn_at = ? WHERE vulnerability_id = ? AND (lesson_id != ? OR source_kind != 'vulnerability' OR source_id != ?)",
        )
        .bind(&now)
        .bind(&finding_id)
        .bind(&lesson_id)
        .bind(&finding_id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        sqlx::query(
            "INSERT INTO project_lesson_evidence (lesson_id, source_kind, source_id, vulnerability_id, detail, withdrawn_at) VALUES (?, 'vulnerability', ?, ?, ?, NULL) ON CONFLICT(lesson_id, source_kind, source_id) DO UPDATE SET detail = excluded.detail, withdrawn_at = NULL",
        )
        .bind(&lesson_id)
        .bind(&finding_id)
        .bind(&finding_id)
        .bind(&status)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    }
    sqlx::query(
        "UPDATE project_lessons SET support = (SELECT COUNT(*) FROM project_lesson_evidence e WHERE e.lesson_id = project_lessons.id AND e.withdrawn_at IS NULL), status = CASE WHEN (SELECT COUNT(*) FROM project_lesson_evidence e WHERE e.lesson_id = project_lessons.id AND e.withdrawn_at IS NULL) = 0 THEN 'retired' ELSE 'active' END, updated_at = ? WHERE project_id = ?",
    )
    .bind(&now)
    .bind(&project_id)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn promote_attack_chain(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, conversation_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    ensure_conversation_access(&state, &authenticated, &conversation_id).await?;
    let existing = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM attack_chain_nodes WHERE conversation_id = ?",
    )
    .bind(&conversation_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if existing == 0 {
        let _ = crate::attack_chain::regenerate_attack_chain(
            State(state.clone()),
            authenticated.clone(),
            Path(conversation_id.clone()),
        )
        .await?;
    }
    let nodes = sqlx::query(
        "SELECT id, node_type, node_name, tool_execution_id, metadata, risk_score, created_at FROM attack_chain_nodes WHERE conversation_id = ? ORDER BY created_at ASC",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if nodes.is_empty() {
        return Err(ApiError::BadRequest(
            "conversation has no attack chain to promote".into(),
        ));
    }
    let edges = sqlx::query(
        "SELECT source_node_id, target_node_id, edge_type, weight FROM attack_chain_edges WHERE conversation_id = ? ORDER BY created_at ASC",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let snapshot = json!({
        "conversation_id": conversation_id,
        "nodes": nodes.iter().map(|row| json!({
            "id": row.get::<String, _>("id"),
            "type": row.get::<String, _>("node_type"),
            "name": row.get::<String, _>("node_name"),
            "risk_score": row.get::<i64, _>("risk_score"),
        })).collect::<Vec<_>>(),
        "edges": edges.iter().map(|row| json!({
            "source": row.get::<String, _>("source_node_id"),
            "target": row.get::<String, _>("target_node_id"),
            "type": row.get::<String, _>("edge_type"),
            "weight": row.get::<i64, _>("weight"),
        })).collect::<Vec<_>>(),
    });
    let fact_key = format!("attack_chain:{conversation_id}");
    let now = sqlite_time_now();
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO project_facts (id, project_id, fact_key, category, summary, body, confidence, source_conversation_id, pinned, created_at, updated_at) VALUES (?, ?, ?, 'attack_chain', ?, ?, 'confirmed', ?, 0, ?, ?) ON CONFLICT(project_id, fact_key) DO UPDATE SET summary = excluded.summary, body = excluded.body, confidence = excluded.confidence, source_conversation_id = excluded.source_conversation_id, updated_at = excluded.updated_at",
    )
    .bind(id)
    .bind(&project_id)
    .bind(&fact_key)
    .bind(format!("Attack chain with {} nodes", nodes.len()))
    .bind(snapshot.to_string())
    .bind(&conversation_id)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "fact_key": fact_key,
        "nodes": nodes.len(),
        "edges": edges.len(),
    })))
}

fn config_base(state: &AppState) -> PathBuf {
    state
        .config_path
        .as_deref()
        .and_then(FsPath::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| FsPath::new("."))
        .to_path_buf()
}

fn directory_stats(root: &FsPath) -> (u64, u64) {
    fn visit(path: &FsPath, files: &mut u64, bytes: &mut u64) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                visit(&path, files, bytes);
            } else if metadata.is_file() {
                *files += 1;
                *bytes += metadata.len();
            }
        }
    }
    let mut files = 0;
    let mut bytes = 0;
    visit(root, &mut files, &mut bytes);
    (files, bytes)
}

const STORAGE_CATEGORIES: &[(&str, &str, &str, u64)] = &[
    ("workspace", "Agent 工作区", "Agent 运行产生的临时工作文件。", 30),
    ("reduction", "上下文压缩", "上下文压缩派生记录。", 7),
    (
        "conversation_artifacts",
        "会话产物",
        "摘要记录与超长输入台账。",
        30,
    ),
    (
        "plantask",
        "计划任务看板",
        "Agent 计划任务派生文件。",
        30,
    ),
    (
        "c2_artifacts",
        "C2 产物",
        "C2 回传文件、上传件和生成的 payload。",
        30,
    ),
    (
        "chat_uploads",
        "对话上传文件",
        "用户上传的附件。",
        90,
    ),
    (
        "workflow_checkpoints",
        "工作流检查点",
        "工作流中断恢复文件。",
        7,
    ),
    ("diagnostic_logs", "诊断日志", "按天轮转的诊断日志。", 14),
];

fn storage_root(state: &AppState, category: &str) -> PathBuf {
    let base = config_base(state);
    match category {
        "workspace" => PathBuf::from(&state.config.agent.workspace_root_dir),
        "reduction" => base.join("tmp/reduction"),
        "conversation_artifacts" => base.join("data/conversation_artifacts"),
        "plantask" => {
            let configured = state
                .config_document
                .read()
                .ok()
                .and_then(|document| {
                    document
                        .get("skills_dir")
                        .and_then(serde_yaml::Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "skills".into());
            let skills = PathBuf::from(configured);
            let skills = if skills.is_absolute() {
                skills
            } else {
                base.join(skills)
            };
            skills.join(".pi/plantask")
        }
        "c2_artifacts" => PathBuf::from(&state.config.agent.workspace_root_dir).join("c2-payloads"),
        "chat_uploads" => base.join("chat_uploads"),
        "workflow_checkpoints" => base.join("data/workflow-checkpoints"),
        "diagnostic_logs" => base.join("log"),
        _ => PathBuf::new(),
    }
}

async fn storage_meta(
    State(_state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "storage:read")?;
    let categories = STORAGE_CATEGORIES
        .iter()
        .map(|(key, label, hint, retention)| {
            json!({
                "key": key,
                "label": label,
                "hint": hint,
                "enabled": true,
                "retention_days": retention,
                "default_retention": retention,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "auto_clean": false,
        "interval_minutes": 360,
        "orphan_grace_days": 7,
        "active_grace_hours": 1,
        "categories": categories,
    })))
}

async fn storage_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "storage:read")?;
    let started = Instant::now();
    let mut categories = Vec::new();
    let mut total_files = 0_u64;
    let mut total_bytes = 0_u64;
    for (key, label, _, retention) in STORAGE_CATEGORIES {
        let root = storage_root(&state, key);
        let (files, bytes) = directory_stats(&root);
        total_files += files;
        total_bytes += bytes;
        categories.push(json!({
            "key": key,
            "label": label,
            "path": root,
            "retention_days": retention,
            "file_count": files,
            "total_bytes": bytes,
            "removable_bytes": bytes,
        }));
    }
    Ok(Json(json!({
        "filesystem": {
            "path": state.config_path.as_deref().and_then(FsPath::parent).unwrap_or_else(|| FsPath::new(".")),
        },
        "categories": categories,
        "totals": {
            "file_count": total_files,
            "total_bytes": total_bytes,
            "removable_bytes": total_bytes,
        },
        "scanned_at": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "duration_ms": started.elapsed().as_millis() as u64,
    })))
}

fn collect_old_files(root: &FsPath, cutoff: std::time::SystemTime, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_old_files(&path, cutoff, out);
        } else if metadata.is_file()
            && metadata
                .modified()
                .is_ok_and(|modified| modified < cutoff)
        {
            out.push((path, metadata.len()));
        }
    }
}

async fn storage_cleanup(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "storage:write")?;
    let dry_run = payload.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
    let confirm = payload.get("confirm").and_then(Value::as_bool).unwrap_or(false);
    if !dry_run && !confirm {
        return Err(ApiError::BadRequest(
            "real cleanup requires dry_run=false and confirm=true".into(),
        ));
    }
    let requested = payload
        .get("categories")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let selected = if requested.is_empty() {
        STORAGE_CATEGORIES
            .iter()
            .map(|(key, _, _, _)| (*key).to_owned())
            .collect::<Vec<_>>()
    } else {
        for key in &requested {
            if !STORAGE_CATEGORIES
                .iter()
                .any(|(known, _, _, _)| known == key)
            {
                return Err(ApiError::BadRequest(format!(
                    "unknown storage category: {key}"
                )));
            }
        }
        requested
    };
    let now = std::time::SystemTime::now();
    let mut candidates = Vec::new();
    for key in &selected {
        let retention = STORAGE_CATEGORIES
            .iter()
            .find(|(known, _, _, _)| known == key)
            .map(|(_, _, _, days)| *days)
            .unwrap_or(30);
        let cutoff = now
            .checked_sub(Duration::from_secs(retention.saturating_mul(86_400)))
            .unwrap_or(now);
        collect_old_files(&storage_root(&state, key), cutoff, &mut candidates);
    }
    let mut seen = HashSet::new();
    candidates.retain(|(path, _)| seen.insert(path.clone()));
    let mut deleted_files = 0_u64;
    let mut deleted_bytes = 0_u64;
    if !dry_run {
        for (path, size) in &candidates {
            if tokio::fs::remove_file(path).await.is_ok() {
                deleted_files += 1;
                deleted_bytes += *size;
            }
        }
    }
    Ok(Json(json!({
        "dry_run": dry_run,
        "selected_categories": selected,
        "matched_files": candidates.len(),
        "matched_bytes": candidates.iter().map(|(_, size)| *size).sum::<u64>(),
        "deleted_files": deleted_files,
        "deleted_bytes": deleted_bytes,
    })))
}

async fn terminal_run(
    State(_state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "terminal:execute")?;
    let result = execute_terminal_payload(payload).await?;
    Ok(Json(result))
}

fn terminal_command(payload: &Value) -> Result<(String, String, Option<PathBuf>), ApiError> {
    let command = required(payload, "command")?;
    if command.len() > 4096 {
        return Err(ApiError::BadRequest("command is too long".into()));
    }
    let mut shell = text(payload, "shell");
    if shell.is_empty() {
        shell = if cfg!(windows) { "cmd".into() } else { "sh".into() };
    }
    if !matches!(
        shell.as_str(),
        "sh" | "bash" | "zsh" | "cmd" | "powershell" | "pwsh"
    ) {
        return Err(ApiError::BadRequest("unsupported shell".into()));
    }
    let cwd = text(payload, "cwd");
    let cwd = if cwd.is_empty() {
        None
    } else {
        let current = std::env::current_dir().map_err(|error| ApiError::Internal(error.to_string()))?;
        let candidate = if FsPath::new(&cwd).is_absolute() {
            PathBuf::from(&cwd)
        } else {
            current.join(&cwd)
        };
        let canonical = candidate
            .canonicalize()
            .map_err(|_| ApiError::BadRequest("invalid working directory".into()))?;
        let current = current
            .canonicalize()
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        if !canonical.starts_with(&current) {
            return Err(ApiError::BadRequest(
                "working directory must remain inside the process directory".into(),
            ));
        }
        Some(canonical)
    };
    Ok((command, shell, cwd))
}

fn terminal_program(shell: &str, command: &str) -> Command {
    let mut process = Command::new(shell);
    if cfg!(windows) {
        if shell == "cmd" {
            process.arg("/c").arg(command);
        } else {
            process.arg("-Command").arg(command);
        }
    } else {
        process.arg("-c").arg(command);
        process.env("COLUMNS", "256").env("LINES", "40").env("TERM", "xterm-256color");
    }
    process
}

async fn execute_terminal_payload(payload: Value) -> Result<Value, ApiError> {
    let (command, shell, cwd) = terminal_command(&payload)?;
    let mut process = terminal_program(&shell, &command);
    process.kill_on_drop(true);
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    process.stdout(Stdio::piped()).stderr(Stdio::piped());
    match tokio::time::timeout(Duration::from_secs(1800), process.output()).await {
        Ok(Ok(output)) => {
            let stdout = truncate_terminal_output(&output.stdout);
            let stderr = truncate_terminal_output(&output.stderr);
            let exit_code = output.status.code().unwrap_or(-1);
            Ok(json!({
                "stdout": stdout,
                "stderr": stderr,
                "exit_code": exit_code,
                "error": if output.status.success() { Value::Null } else { Value::String(format!("process exited with status {exit_code}")) },
            }))
        }
        Ok(Err(error)) => Err(ApiError::Internal(format!(
            "failed to start terminal command: {error}"
        ))),
        Err(_) => Ok(json!({
            "stdout": "",
            "stderr": "",
            "exit_code": -1,
            "error": "command execution timed out after 1800 seconds",
        })),
    }
}

fn truncate_terminal_output(bytes: &[u8]) -> String {
    const LIMIT: usize = 256 * 1024;
    let truncated = bytes.len() > LIMIT;
    let slice = &bytes[..bytes.len().min(LIMIT)];
    let mut value = String::from_utf8_lossy(slice).replace("\r\n", "\n").replace('\r', "\n");
    if truncated {
        value.push_str("\n...(输出已截断)\n");
    }
    value
}

async fn terminal_run_stream(
    State(_state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Response, ApiError> {
    require(&authenticated, "terminal:execute")?;
    let result = execute_terminal_payload(payload).await?;
    let mut body = String::new();
    for (kind, field) in [("out", "stdout"), ("err", "stderr")] {
        let data = result.get(field).and_then(Value::as_str).unwrap_or_default();
        if !data.is_empty() {
            body.push_str("data: ");
            body.push_str(&json!({"t": kind, "d": data, "c": 0}).to_string());
            body.push_str("\n\n");
        }
    }
    body.push_str("data: ");
    body.push_str(
        &json!({
            "t": "exit",
            "c": result.get("exit_code").and_then(Value::as_i64).unwrap_or(-1),
        })
        .to_string(),
    );
    body.push_str("\n\n");
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    Ok(response)
}

async fn terminal_ws(
    websocket: WebSocketUpgrade,
    authenticated: Authenticated,
) -> Result<Response, ApiError> {
    require(&authenticated, "terminal:execute")?;
    Ok(websocket.on_upgrade(handle_terminal_websocket))
}

async fn handle_terminal_websocket(socket: axum::extract::ws::WebSocket) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let shell = if cfg!(windows) { "powershell" } else { "bash" };
    let Ok(mut child) = Command::new(shell)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    else {
        return;
    };
    let Some(mut stdin) = child.stdin.take() else {
        return;
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut stdout_lines = stdout.map(|stream| BufReader::new(stream).lines());
    let mut stderr_lines = stderr.map(|stream| BufReader::new(stream).lines());
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            incoming = stream.next() => {
                let Some(Ok(message)) = incoming else { break };
                match message {
                    Message::Text(value) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&value)
                            && value.get("type").and_then(Value::as_str) == Some("resize")
                        {
                            continue;
                        }
                        if stdin.write_all(value.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Message::Binary(value) => {
                        if stdin.write_all(&value).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            line = async {
                match stdout_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => {
                match line {
                    Ok(Some(line)) => {
                        if sink.send(Message::Text(format!("{line}\n").into())).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            line = async {
                match stderr_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => {
                match line {
                    Ok(Some(line)) => {
                        if sink.send(Message::Text(format!("{line}\n").into())).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }
    let _ = child.kill().await;
}

async fn vulnerability_access(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<crate::vulnerabilities::Vulnerability, ApiError> {
    require(authenticated, "vulnerability:read")?;
    let vulnerability = state
        .db
        .get_vulnerability(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("vulnerability not found".into()))?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, id)
        .await?
    {
        return Err(ApiError::Forbidden("vulnerability access denied".into()));
    }
    Ok(vulnerability)
}

fn vulnerability_markdown(
    vulnerability: &crate::vulnerabilities::Vulnerability,
    heading: &str,
) -> String {
    let mut output = String::new();
    output.push_str(&format!("{heading} {}\n\n", vulnerability.title));
    output.push_str(&format!("- ID: `{}`\n", vulnerability.id));
    output.push_str(&format!("- Severity: {}\n", vulnerability.severity));
    output.push_str(&format!("- Status: {}\n", vulnerability.status));
    if !vulnerability.target.is_empty() {
        output.push_str(&format!("- Target: {}\n", vulnerability.target));
    }
    if !vulnerability.r#type.is_empty() {
        output.push_str(&format!("- Type: {}\n", vulnerability.r#type));
    }
    output.push('\n');
    for (title, value) in [
        ("Description", &vulnerability.description),
        ("Preconditions", &vulnerability.preconditions),
        ("Reproduction Steps", &vulnerability.reproduction_steps),
        ("Evidence", &vulnerability.evidence),
        ("Impact", &vulnerability.impact),
        ("Recommendation", &vulnerability.recommendation),
        ("Retest Notes", &vulnerability.retest_notes),
    ] {
        if !value.trim().is_empty() {
            output.push_str(&format!("{heading}# {title}\n\n{value}\n\n"));
        }
    }
    output
}

async fn export_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:read")?;
    let group_by = query.get("group_by").map(String::as_str).unwrap_or("conversation");
    let mode = query.get("mode").map(String::as_str).unwrap_or("summary");
    if !matches!(group_by, "conversation" | "task") {
        return Err(ApiError::BadRequest(
            "group_by must be conversation or task".into(),
        ));
    }
    if !matches!(mode, "summary" | "split") {
        return Err(ApiError::BadRequest("mode must be summary or split".into()));
    }
    let filter = VulnerabilityFilter {
        q: query.get("q").cloned().unwrap_or_default(),
        project_id: query.get("project_id").cloned().unwrap_or_default(),
        conversation_id: query.get("conversation_id").cloned().unwrap_or_default(),
        severity: query.get("severity").cloned().unwrap_or_default(),
        status: query.get("status").cloned().unwrap_or_default(),
        case_id: query.get("case_id").cloned().unwrap_or_default(),
        conversation_tag: query.get("conversation_tag").cloned().unwrap_or_default(),
        task_tag: query.get("task_tag").cloned().unwrap_or_default(),
        archived: query.get("archived").map(|value| value == "true" || value == "1"),
        sort: query.get("sort").cloned().unwrap_or_default(),
    };
    let (items, total) = state
        .db
        .list_vulnerabilities(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            5000,
            0,
            &filter,
        )
        .await?;
    if total == 0 {
        return Ok(Json(json!({
            "mode": mode,
            "group_by": group_by,
            "total": 0,
            "files": [],
        })));
    }
    let mut grouped: BTreeMap<String, Vec<&crate::vulnerabilities::Vulnerability>> =
        BTreeMap::new();
    for vulnerability in &items {
        let key = if group_by == "conversation" {
            if vulnerability.conversation_tag.is_empty() {
                vulnerability.conversation_id.clone()
            } else {
                vulnerability.conversation_tag.clone()
            }
        } else if vulnerability.task_tag.is_empty() {
            "unassigned-task".into()
        } else {
            vulnerability.task_tag.clone()
        };
        grouped
            .entry(if key.is_empty() {
                "unassigned".into()
            } else {
                key
            })
            .or_default()
            .push(vulnerability);
    }
    let generated = Utc::now().format("%Y%m%d-%H%M%S");
    let mut files = Vec::new();
    if mode == "summary" {
        let mut content = format!(
            "# 漏洞批量导出报告\n\n- 导出时间: {}\n- 分组维度: {}\n- 漏洞总数: {}\n- 分组数: {}\n\n",
            Utc::now().format("%Y-%m-%d %H:%M:%S"),
            group_by,
            items.len(),
            grouped.len()
        );
        for (group, list) in &grouped {
            content.push_str(&format!("## {group} ({})\n\n", list.len()));
            for vulnerability in list {
                content.push_str(&vulnerability_markdown(vulnerability, "###"));
            }
        }
        files.push(json!({
            "filename": format!("vulnerability-report-{group_by}-{generated}.md"),
            "content": content,
        }));
    } else {
        for (group, list) in &grouped {
            let mut content = format!(
                "# 漏洞报告 - {group}\n\n- 导出时间: {}\n- 漏洞数量: {}\n\n",
                Utc::now().format("%Y-%m-%d %H:%M:%S"),
                list.len()
            );
            for vulnerability in list {
                content.push_str(&vulnerability_markdown(vulnerability, "##"));
            }
            files.push(json!({
                "filename": format!("vulnerability-{}-{generated}.md", safe_filename(group)),
                "content": content,
            }));
        }
    }
    Ok(Json(json!({
        "mode": mode,
        "group_by": group_by,
        "total": total,
        "files": files,
    })))
}

fn safe_filename(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .chars()
        .take(80)
        .collect()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn build_docx(markdown: &str) -> Result<Vec<u8>, ApiError> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let paragraphs = markdown
        .lines()
        .map(|line| {
            format!(
                "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                xml_escape(line)
            )
        })
        .collect::<String>();
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{paragraphs}<w:sectPr/></w:body></w:document>"
    );
    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>";
    let relationships = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut archive = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in [
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", relationships.as_bytes()),
        ("word/document.xml", document.as_bytes()),
    ] {
        archive
            .start_file(name, options)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        archive
            .write_all(data)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
    }
    archive
        .finish()
        .map(|cursor| cursor.into_inner())
        .map_err(|error| ApiError::Internal(error.to_string()))
}

async fn export_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let vulnerability = vulnerability_access(&state, &authenticated, &id).await?;
    let body = vulnerability_markdown(&vulnerability, "#");
    attachment(
        body.into_bytes(),
        "text/markdown; charset=utf-8",
        &format!("finding-{id}.md"),
    )
}

async fn download_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let vulnerability = vulnerability_access(&state, &authenticated, &id).await?;
    let format = query.get("format").map(String::as_str).unwrap_or("docx");
    let markdown = vulnerability_markdown(&vulnerability, "#");
    let filename = format!(
        "{}_{}.{}",
        safe_filename(&vulnerability.title).chars().take(50).collect::<String>(),
        id,
        format
    );
    match format {
        "md" => attachment(
            markdown.into_bytes(),
            "text/markdown; charset=utf-8",
            &filename,
        ),
        "docx" => attachment(
            build_docx(&markdown)?,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            &filename,
        ),
        _ => Err(ApiError::BadRequest("format must be md or docx".into())),
    }
}

fn attachment(bytes: Vec<u8>, content_type: &'static str, filename: &str) -> Result<Response, ApiError> {
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type),
    );
    let disposition = format!("attachment; filename=\"{}\"", filename.replace('"', "_"));
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition)
            .map_err(|error| ApiError::Internal(error.to_string()))?,
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

async fn vulnerability_context(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let vulnerability = vulnerability_access(&state, &authenticated, &id).await?;
    let members = if vulnerability.case_id.is_empty() {
        Vec::new()
    } else {
        let (items, _) = state
            .db
            .list_vulnerabilities(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                500,
                0,
                &VulnerabilityFilter {
                    case_id: vulnerability.case_id.clone(),
                    ..Default::default()
                },
            )
            .await?;
        items
    };
    let case_events = if vulnerability.case_id.is_empty() {
        Vec::new()
    } else {
        sqlx::query(
            "SELECT id, action, actor, reason, finding_ids, created_at FROM vulnerability_case_events WHERE case_id = ? ORDER BY created_at DESC",
        )
        .bind(&vulnerability.case_id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "action": row.get::<String, _>("action"),
                "actor": row.get::<String, _>("actor"),
                "reason": row.get::<String, _>("reason"),
                "finding_ids": serde_json::from_str::<Value>(&row.get::<String, _>("finding_ids")).unwrap_or_else(|_| json!([])),
                "created_at": row.get::<String, _>("created_at"),
            })
        })
        .collect::<Vec<_>>()
    };
    Ok(Json(json!({
        "vulnerability": vulnerability,
        "history": case_events,
        "members": members,
        "assets": [],
    })))
}

async fn merge_vulnerability_case(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:write")?;
    let ids = string_ids(&payload, "ids")?;
    if ids.len() < 2 {
        return Err(ApiError::BadRequest(
            "at least two vulnerabilities are required".into(),
        ));
    }
    let title = required(&payload, "title")?;
    let reason = required(&payload, "reason")?;
    if title.chars().count() > 500 || reason.chars().count() > 4000 {
        return Err(ApiError::BadRequest("title or reason is too long".into()));
    }
    for id in &ids {
        vulnerability_access(&state, &authenticated, id).await?;
    }
    let case_id = format!("vc_{}", Uuid::new_v4().simple());
    let now = sqlite_time_now();
    let mut transaction = state
        .db
        .pool()
        .begin()
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT INTO vulnerability_cases (id, project_id, title, reason, updated_at, created_at) VALUES (?, '', ?, ?, ?, ?)",
    )
    .bind(&case_id)
    .bind(&title)
    .bind(&reason)
    .bind(&now)
    .bind(&now)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    for id in &ids {
        sqlx::query("UPDATE vulnerabilities SET case_id = ?, updated_at = ? WHERE id = ?")
            .bind(&case_id)
            .bind(&now)
            .bind(id)
            .execute(&mut *transaction)
            .await
            .map_err(DatabaseError::from)?;
    }
    sqlx::query(
        "INSERT INTO vulnerability_case_events (case_id, action, actor, reason, finding_ids, created_at) VALUES (?, 'merge', ?, ?, ?, ?)",
    )
    .bind(&case_id)
    .bind(&authenticated.0.user.id)
    .bind(&reason)
    .bind(json!(ids).to_string())
    .bind(&now)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    Ok(Json(json!({"id": case_id})))
}

async fn split_vulnerability_case(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(case_id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:write")?;
    let reason = required(&payload, "reason")?;
    let exists = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM vulnerability_cases WHERE id = ?",
    )
    .bind(&case_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if exists == 0 {
        return Err(ApiError::NotFound("vulnerability case not found".into()));
    }
    let members = sqlx::query_scalar::<_, String>(
        "SELECT id FROM vulnerabilities WHERE case_id = ?",
    )
    .bind(&case_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    for id in &members {
        vulnerability_access(&state, &authenticated, id).await?;
    }
    let now = sqlite_time_now();
    let mut transaction = state
        .db
        .pool()
        .begin()
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query("UPDATE vulnerabilities SET case_id = NULL, updated_at = ? WHERE case_id = ?")
        .bind(&now)
        .bind(&case_id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT INTO vulnerability_case_events (case_id, action, actor, reason, finding_ids, created_at) VALUES (?, 'split', ?, ?, ?, ?)",
    )
    .bind(&case_id)
    .bind(&authenticated.0.user.id)
    .bind(&reason)
    .bind(json!(members).to_string())
    .bind(&now)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    Ok(Json(json!({"ok": true})))
}

async fn create_vulnerability_retest(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:write")?;
    require(&authenticated, "chat:write")?;
    require(&authenticated, "agent:execute")?;
    let vulnerability = vulnerability_access(&state, &authenticated, &id).await?;
    let prompt = required(&payload, "prompt")?;
    if prompt.chars().count() > 20_000 {
        return Err(ApiError::BadRequest("prompt is too long".into()));
    }
    let source_exists = if vulnerability.conversation_id.is_empty() {
        false
    } else {
        state
            .db
            .get_conversation(&vulnerability.conversation_id, false)
            .await?
            .is_some()
    };
    if !source_exists {
        return Err(ApiError::Conflict(
            "source conversation no longer exists".into(),
        ));
    }
    let conversation = state
        .db
        .create_conversation(
            &authenticated.0.user.id,
            &format!("复测: {}", vulnerability.title),
            &vulnerability.project_id,
        )
        .await?;
    state
        .db
        .add_message(&conversation.id, "user", &prompt)
        .await?;
    sqlx::query(
        "INSERT INTO vulnerability_retests (conversation_id, source_conversation_id, vulnerability_id, source_project_id, pending_prompt, snapshot_json) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&conversation.id)
    .bind(&vulnerability.conversation_id)
    .bind(&id)
    .bind(&vulnerability.project_id)
    .bind(&prompt)
    .bind(json!({"vulnerability": vulnerability}).to_string())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "conversation": conversation,
        "prompt": prompt,
        "vulnerability_id": id,
        "source_conversation_id": vulnerability.conversation_id,
    })))
}

async fn get_alert_subscription(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:read")?;
    let row = sqlx::query(
        "SELECT enabled, min_severity, created_at, updated_at FROM vulnerability_alert_subscriptions WHERE user_id = ?",
    )
    .bind(&authenticated.0.user.id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(if let Some(row) = row {
        json!({
            "enabled": row.get::<i64, _>("enabled") != 0,
            "min_severity": row.get::<String, _>("min_severity"),
            "created_at": row.get::<String, _>("created_at"),
            "updated_at": row.get::<String, _>("updated_at"),
        })
    } else {
        json!({
            "enabled": false,
            "min_severity": "high",
        })
    }))
}

async fn update_alert_subscription(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "vulnerability:read")?;
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let severity = payload
        .get("min_severity")
        .and_then(Value::as_str)
        .unwrap_or("high")
        .to_ascii_lowercase();
    if !matches!(severity.as_str(), "critical" | "high" | "medium" | "low" | "info") {
        return Err(ApiError::BadRequest(
            "min_severity must be critical, high, medium, low, or info".into(),
        ));
    }
    let now = sqlite_time_now();
    sqlx::query(
        "INSERT INTO vulnerability_alert_subscriptions (user_id, enabled, min_severity, created_at, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT(user_id) DO UPDATE SET enabled = excluded.enabled, min_severity = excluded.min_severity, updated_at = excluded.updated_at",
    )
    .bind(&authenticated.0.user.id)
    .bind(enabled as i64)
    .bind(&severity)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "enabled": enabled,
        "min_severity": severity,
        "updated_at": now,
    })))
}

fn jsonrpc_result(id: Value, result: Value) -> Response {
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .into_response()
}

fn jsonrpc_error(id: Value, code: i64, message: &str, data: Option<Value>) -> Response {
    let mut error = json!({"code": code, "message": message});
    if let Some(data) = data {
        error["data"] = data;
    }
    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
    .into_response()
}

async fn mcp_endpoint(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Response {
    if let Err(error) = require(&authenticated, "mcp:execute") {
        return error.into_response();
    }
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    if payload.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || payload.get("method").and_then(Value::as_str).is_none()
    {
        return jsonrpc_error(id, -32600, "Invalid Request", None);
    }
    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = payload.get("params").cloned().unwrap_or_else(|| json!({}));
    if id.is_null() && method.starts_with("notifications/") {
        return StatusCode::ACCEPTED.into_response();
    }
    match method {
        "initialize" => {
            let protocol = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            jsonrpc_result(
                id,
                json!({
                    "protocolVersion": protocol,
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "prompts": {"listChanged": false},
                        "resources": {"listChanged": false, "subscribe": false},
                    },
                    "serverInfo": {
                        "name": "cyberstrike-ai",
                        "version": state.config.version,
                    },
                    "instructions": "CyberStrikeAI Rust runtime MCP endpoint",
                }),
            )
        }
        "ping" => jsonrpc_result(id, json!({})),
        "tools/list" => {
            let tools = state
                .runtime
                .all_tool_specs()
                .await
                .into_iter()
                .map(|tool| {
                    json!({
                        "name": tool.name,
                        "description": tool.description,
                        "inputSchema": tool.parameters,
                    })
                })
                .collect::<Vec<_>>();
            jsonrpc_result(id, json!({"tools": tools}))
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return jsonrpc_error(id, -32602, "Invalid params", Some(json!("name is required")));
            };
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params",
                    Some(json!("arguments must be an object")),
                );
            }
            match state.runtime.execute_tool(name, arguments).await {
                Ok(result) => {
                    let mut value = json!({
                        "content": [{"type": "text", "text": result.content}],
                        "isError": result.is_error,
                    });
                    if let Some(structured) = result.structured {
                        value["structuredContent"] = structured;
                    }
                    jsonrpc_result(id, value)
                }
                Err(error) => jsonrpc_result(
                    id,
                    json!({
                        "content": [{"type": "text", "text": error}],
                        "isError": true,
                    }),
                ),
            }
        }
        "prompts/list" => jsonrpc_result(id, json!({"prompts": []})),
        "resources/list" => jsonrpc_result(id, json!({"resources": []})),
        "prompts/get" | "resources/read" => jsonrpc_error(
            id,
            -32602,
            "Invalid params",
            Some(json!("requested prompt or resource does not exist")),
        ),
        _ => jsonrpc_error(id, -32601, "Method not found", Some(json!(method))),
    }
}

fn update_jobs() -> &'static Mutex<VecDeque<Value>> {
    static JOBS: OnceLock<Mutex<VecDeque<Value>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn record_update_job(kind: &str, status: &str, message: &str, detail: Value) -> Value {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let job = json!({
        "id": Uuid::new_v4().to_string(),
        "kind": kind,
        "status": status,
        "message": message,
        "detail": detail,
        "startedAt": now,
        "finishedAt": now,
    });
    if let Ok(mut jobs) = update_jobs().lock() {
        jobs.push_front(job.clone());
        while jobs.len() > 20 {
            jobs.pop_back();
        }
    }
    job
}

fn update_config_value(state: &AppState) -> Value {
    state
        .config_document
        .read()
        .ok()
        .and_then(|document| document.get("update").cloned())
        .and_then(|value| serde_json::to_value(value).ok())
        .unwrap_or_else(|| json!({}))
}

async fn git_output(directory: &FsPath, arguments: &[&str]) -> Result<(bool, String, String), ApiError> {
    let output = Command::new("git")
        .current_dir(directory)
        .args(arguments)
        .output()
        .await
        .map_err(|error| ApiError::Internal(format!("failed to execute git: {error}")))?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

async fn git_root() -> Result<PathBuf, ApiError> {
    let cwd = std::env::current_dir().map_err(|error| ApiError::Internal(error.to_string()))?;
    let (success, stdout, _) = git_output(&cwd, &["rev-parse", "--show-toplevel"]).await?;
    if success && !stdout.is_empty() {
        Ok(PathBuf::from(stdout))
    } else {
        Err(ApiError::BadRequest(
            "the running service is not inside a Git worktree".into(),
        ))
    }
}

async fn git_snapshot(root: &FsPath) -> Result<Value, ApiError> {
    let (_, branch, _) = git_output(root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    let (_, commit, _) = git_output(root, &["rev-parse", "--short", "HEAD"]).await?;
    let (_, full_commit, _) = git_output(root, &["rev-parse", "HEAD"]).await?;
    let (_, remote, _) = git_output(root, &["remote", "get-url", "origin"]).await?;
    let (_, status, _) = git_output(root, &["status", "--porcelain"]).await?;
    let mut changed = Vec::new();
    for line in status.lines() {
        let path = line.get(3..).unwrap_or(line).trim();
        if !path.is_empty() {
            changed.push(path.to_owned());
        }
    }
    Ok(json!({
        "branch": branch,
        "commit": commit,
        "full_commit": full_commit,
        "repo": remote,
        "dirty": !changed.is_empty(),
        "changed_files": changed,
    }))
}

async fn system_update_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:read")?;
    let root = git_root().await?;
    let snapshot = git_snapshot(&root).await?;
    let config = update_config_value(&state);
    let job = update_jobs()
        .lock()
        .ok()
        .and_then(|jobs| jobs.front().cloned());
    let needs_restart = job.as_ref().is_some_and(|job| {
        job.get("kind").and_then(Value::as_str) == Some("apply")
            && job.get("status").and_then(Value::as_str) == Some("completed")
    });
    Ok(Json(json!({
        "status": snapshot,
        "job": job,
        "containerMode": false,
        "canRestart": true,
        "autoRestart": false,
        "needsRestart": needs_restart,
        "source": {
            "repo": config.get("repo").cloned().unwrap_or(Value::Null),
            "branch": config.get("branch").cloned().unwrap_or(Value::Null),
            "channel": config.get("channel").and_then(Value::as_str).unwrap_or("stable"),
            "proxy": config.get("proxy").cloned().unwrap_or(Value::Null),
        },
    })))
}

fn valid_update_repo(repo: &str) -> bool {
    if repo.is_empty() || repo.starts_with('-') {
        return false;
    }
    if matches!(
        reqwest::Url::parse(repo).map(|url| url.scheme().to_owned()),
        Ok(scheme) if matches!(scheme.as_str(), "http" | "https" | "ssh" | "git" | "file")
    ) {
        return true;
    }
    (repo.starts_with("git@") && repo.contains(':'))
        || FsPath::new(repo).is_absolute()
}

async fn system_update_branches(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:read")?;
    let root = git_root().await?;
    let config = update_config_value(&state);
    let repo = query
        .get("repo")
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .or_else(|| config.get("repo").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let repo = if repo.is_empty() {
        let (success, value, error) = git_output(&root, &["remote", "get-url", "origin"]).await?;
        if !success {
            return Err(ApiError::BadGateway(format!(
                "failed to resolve origin remote: {error}"
            )));
        }
        value
    } else {
        repo
    };
    if !valid_update_repo(&repo) {
        return Err(ApiError::BadRequest("invalid update repository URL".into()));
    }
    let (success, stdout, stderr) =
        git_output(&root, &["ls-remote", "--heads", &repo]).await?;
    if !success {
        return Err(ApiError::BadGateway(format!(
            "failed to list branches: {stderr}"
        )));
    }
    let mut branches = stdout
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter_map(|reference| reference.strip_prefix("refs/heads/"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    branches.sort();
    let default_branch = if branches.iter().any(|branch| branch == "main") {
        "main".to_owned()
    } else if branches.iter().any(|branch| branch == "master") {
        "master".to_owned()
    } else {
        branches.first().cloned().unwrap_or_default()
    };
    Ok(Json(json!({
        "repo": repo,
        "defaultBranch": default_branch,
        "branches": branches,
    })))
}

async fn system_update_job(
    _state: State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:read")?;
    let job = update_jobs()
        .lock()
        .ok()
        .and_then(|jobs| jobs.front().cloned());
    Ok(Json(json!({"job": job})))
}

async fn system_update_check(
    State(_state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:read")?;
    let root = git_root().await?;
    let mut snapshot = git_snapshot(&root).await?;
    let (fetch_ok, _, fetch_error) = git_output(&root, &["fetch", "--prune", "origin"]).await?;
    if !fetch_ok {
        snapshot["check_error"] = Value::String(fetch_error);
        snapshot["remote_commit"] = Value::Null;
        snapshot["ahead"] = json!(0);
        snapshot["behind"] = json!(0);
        return Ok(Json(json!({"status": snapshot})));
    }
    let (_, remote_commit, _) = git_output(&root, &["rev-parse", "--short", "FETCH_HEAD"]).await?;
    let (_, count, count_error) =
        git_output(&root, &["rev-list", "--left-right", "--count", "HEAD...FETCH_HEAD"]).await?;
    let mut parts = count.split_whitespace();
    let ahead = parts.next().and_then(|value| value.parse::<i64>().ok()).unwrap_or(0);
    let behind = parts.next().and_then(|value| value.parse::<i64>().ok()).unwrap_or(0);
    snapshot["remote_commit"] = Value::String(remote_commit);
    snapshot["ahead"] = json!(ahead);
    snapshot["behind"] = json!(behind);
    snapshot["check_error"] = if count_error.is_empty() {
        Value::Null
    } else {
        Value::String(count_error)
    };
    let status = if behind > 0 { "update_available" } else { "up_to_date" };
    let _ = record_update_job("check", status, "checked update source", snapshot.clone());
    Ok(Json(json!({"status": snapshot})))
}

async fn system_update_apply(
    State(_state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:apply")?;
    let root = git_root().await?;
    let snapshot = git_snapshot(&root).await?;
    if snapshot.get("dirty").and_then(Value::as_bool).unwrap_or(false) {
        return Err(ApiError::Conflict(
            "cannot apply an update with uncommitted changes".into(),
        ));
    }
    let previous_commit = snapshot
        .get("full_commit")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (fetch_ok, _, fetch_error) =
        git_output(&root, &["fetch", "--prune", "origin"]).await?;
    if !fetch_ok {
        let job = record_update_job("apply", "failed", "fetch failed", json!({"error": fetch_error}));
        return Err(ApiError::BadGateway(format!(
            "failed to fetch update: {}",
            job.get("detail").and_then(|value| value.get("error")).and_then(Value::as_str).unwrap_or("unknown error")
        )));
    }
    let (merge_ok, stdout, stderr) =
        git_output(&root, &["merge", "--ff-only", "FETCH_HEAD"]).await?;
    if !merge_ok {
        let job = record_update_job(
            "apply",
            "failed",
            "fast-forward merge failed",
            json!({"error": stderr}),
        );
        return Err(ApiError::Conflict(format!(
            "update could not be fast-forwarded: {stderr} ({})",
            job.get("id").and_then(Value::as_str).unwrap_or_default()
        )));
    }
    let (_, applied_commit, _) = git_output(&root, &["rev-parse", "HEAD"]).await?;
    let (candidate, build_summary) = match build_release_binary(&root).await {
        Ok(built) => built,
        Err(error) => {
            let _ = git_output(&root, &["reset", "--hard", &previous_commit]).await;
            let _ = record_update_job(
                "apply",
                "failed",
                "Rust release build failed",
                json!({"error": error, "previousCommit": previous_commit}),
            );
            return Err(ApiError::Internal(format!(
                "Rust release build failed; source was restored: {error}"
            )));
        }
    };
    let target = update_binary_target().map_err(ApiError::Internal)?;
    let receipt = match install_binary(&candidate, &target) {
        Ok(receipt) => receipt,
        Err(error) => {
            let _ = git_output(&root, &["reset", "--hard", &previous_commit]).await;
            let _ = record_update_job(
                "apply",
                "failed",
                "binary replacement failed",
                json!({"error": error, "previousCommit": previous_commit}),
            );
            return Err(ApiError::Internal(format!(
                "failed to install the new binary; source was restored: {error}"
            )));
        }
    };
    let metadata = install_metadata(&previous_commit, &applied_commit, &candidate);
    if let Err(error) = write_previous_metadata(&target, &metadata) {
        let _ = restore_previous_binary(&target);
        let _ = git_output(&root, &["reset", "--hard", &previous_commit]).await;
        let _ = record_update_job(
            "apply",
            "failed",
            "update metadata write failed",
            json!({"error": error, "previousCommit": previous_commit}),
        );
        return Err(ApiError::Internal(format!(
            "failed to record rollback metadata; update was reverted: {error}"
        )));
    }
    let job = record_update_job(
        "apply",
        "completed",
        "Rust source updated and release binary installed",
        json!({
            "mergeOutput": stdout,
            "buildOutput": build_summary,
            "previousCommit": previous_commit,
            "appliedCommit": applied_commit,
            "binary": target.to_string_lossy(),
            "previousBinary": receipt.previous.as_ref().map(|path| path.to_string_lossy()),
            "candidate": receipt.candidate.to_string_lossy(),
        }),
    );
    Ok(Json(json!({
        "status": "applied",
        "job": job,
        "restartRequired": true,
        "binary": target.to_string_lossy(),
    })))
}

async fn system_update_restart(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&authenticated, "update:apply")?;
    state.lifecycle.request_restart();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "accepted": true,
            "restartRequired": true,
            "restartSupported": true,
            "message": "Rust 服务正在优雅停止并重新执行当前进程。",
        })),
    ))
}

async fn system_update_rollback(
    State(_state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:apply")?;
    let root = git_root().await?;
    let snapshot = git_snapshot(&root).await?;
    if snapshot.get("dirty").and_then(Value::as_bool).unwrap_or(false) {
        return Err(ApiError::Conflict(
            "cannot roll back with uncommitted changes".into(),
        ));
    }
    let target = update_binary_target().map_err(ApiError::Internal)?;
    let metadata = read_previous_metadata(&target);
    if previous_binary_path(&target).is_file() {
        restore_previous_binary(&target).map_err(ApiError::Internal)?;
        let previous_commit = metadata
            .as_ref()
            .and_then(|value| value.get("previousCommit"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if !previous_commit.is_empty() {
            let (reset_ok, _, reset_error) =
                git_output(&root, &["reset", "--hard", &previous_commit]).await?;
            if !reset_ok {
                let _ = record_update_job(
                    "rollback",
                    "failed",
                    "binary restored but source reset failed",
                    json!({"error": reset_error, "previousCommit": previous_commit}),
                );
                return Err(ApiError::Conflict(format!(
                    "binary restored, but source rollback failed: {reset_error}"
                )));
            }
        }
        remove_previous_metadata(&target);
        let job = record_update_job(
            "rollback",
            "completed",
            "previous Rust binary and source commit restored",
            json!({
                "binary": target.to_string_lossy(),
                "previousCommit": previous_commit,
            }),
        );
        return Ok(Json(json!({
            "status": "rolled_back",
            "job": job,
            "restartRequired": true,
        })));
    }

    let applied_commit = snapshot
        .get("full_commit")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (ok, stdout, stderr) = git_output(&root, &["revert", "--no-edit", "HEAD"]).await?;
    if !ok {
        let _ = record_update_job("rollback", "failed", "rollback failed", json!({"error": stderr}));
        return Err(ApiError::Conflict(format!("rollback failed: {stderr}")));
    }
    let (candidate, build_summary) = match build_release_binary(&root).await {
        Ok(built) => built,
        Err(error) => {
            let _ = git_output(&root, &["reset", "--hard", &applied_commit]).await;
            let _ = record_update_job(
                "rollback",
                "failed",
                "rollback binary build failed",
                json!({"error": error}),
            );
            return Err(ApiError::Internal(format!(
                "rollback source reverted but binary build failed; source was restored: {error}"
            )));
        }
    };
    install_binary(&candidate, &target).map_err(ApiError::Internal)?;
    remove_previous_metadata(&target);
    let job = record_update_job(
        "rollback",
        "completed",
        "latest commit reverted and replacement Rust binary installed",
        json!({
            "output": stdout,
            "buildOutput": build_summary,
            "binary": target.to_string_lossy(),
        }),
    );
    Ok(Json(json!({
        "status": "rolled_back",
        "job": job,
        "restartRequired": true,
    })))
}

async fn system_update_rollback_job(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let response = system_update_rollback(State(state), authenticated).await?;
    Ok(response)
}

async fn system_update_adopt(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:apply")?;
    let root = git_root().await?;
    let snapshot = git_snapshot(&root).await?;
    let revision = snapshot
        .get("full_commit")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let root_mapping = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration root must be a mapping".into()))?;
    let update = root_mapping
        .entry(serde_yaml::Value::String("update".into()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    let update_mapping = update
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("update configuration must be a mapping".into()))?;
    update_mapping.insert(
        serde_yaml::Value::String("adopted_revision".into()),
        serde_yaml::Value::String(revision.clone()),
    );
    crate::server::persist_config_document(&state, &document)?;
    Ok(Json(json!({
        "status": "adopted",
        "revision": revision,
    })))
}

async fn system_update_source(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "update:apply")?;
    let repo = text(&payload, "repo");
    if !repo.is_empty() && !valid_update_repo(&repo) {
        return Err(ApiError::BadRequest("invalid update repository URL".into()));
    }
    let branch = text(&payload, "branch");
    let channel = payload
        .get("channel")
        .and_then(Value::as_str)
        .unwrap_or("stable")
        .to_ascii_lowercase();
    if !matches!(channel.as_str(), "stable" | "edge") {
        return Err(ApiError::BadRequest(
            "channel must be stable or edge".into(),
        ));
    }
    let proxy = text(&payload, "proxy");
    if !proxy.is_empty() {
        let valid = reqwest::Url::parse(&proxy).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
        });
        if !valid {
            return Err(ApiError::BadRequest("invalid update proxy URL".into()));
        }
    }
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration root must be a mapping".into()))?;
    let update = root
        .entry(serde_yaml::Value::String("update".into()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    let mapping = update
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("update configuration must be a mapping".into()))?;
    for (key, value) in [
        ("repo", serde_yaml::Value::String(repo.clone())),
        ("branch", serde_yaml::Value::String(branch.clone())),
        ("channel", serde_yaml::Value::String(channel.clone())),
        ("proxy", serde_yaml::Value::String(proxy.clone())),
    ] {
        mapping.insert(serde_yaml::Value::String(key.into()), value);
    }
    crate::server::persist_config_document(&state, &document)?;
    Ok(Json(json!({
        "status": "saved",
        "source": {
            "repo": repo,
            "branch": branch,
            "channel": channel,
            "proxy": proxy,
        }
    })))
}
