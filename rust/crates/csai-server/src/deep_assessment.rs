use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState, Authenticated};

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct AssessmentQuery {
    limit: i64,
    offset: i64,
    status: String,
    q: String,
    archived: String,
    after: i64,
    latest: String,
    node_id: String,
    asset_id: String,
    fact_id: String,
    endpoint_id: String,
}

fn now() -> String {
    crate::db::sqlite_time_now()
}

async fn assessment_row(
    state: &AppState,
    authenticated: &Authenticated,
    id: &str,
) -> Result<(Value, sqlx::sqlite::SqliteRow), ApiError> {
    let row = sqlx::query(
        "SELECT id, owner_user_id, project_id, name, status, payload, updated_at FROM deep_assessments WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("deep assessment not found".into()))?;
    if authenticated.0.scope != "all" {
        let allowed: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM deep_assessments t WHERE t.id = ? AND (t.owner_user_id = ? OR EXISTS (SELECT 1 FROM rbac_resource_assignments r WHERE r.user_id = ? AND r.resource_type = 'deep_assessment' AND r.resource_id = t.id)))",
        )
        .bind(id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if allowed == 0 {
            return Err(ApiError::Forbidden("无权访问该资源".into()));
        }
    }
    let mut payload: Value =
        serde_json::from_str(&row.get::<String, _>("payload")).unwrap_or_else(|_| json!({}));
    if !payload.is_object() {
        payload = json!({});
    }
    payload["id"] = json!(row.get::<String, _>("id"));
    payload["owner_id"] = json!(row.get::<String, _>("owner_user_id"));
    payload["project_id"] = json!(row.get::<String, _>("project_id"));
    payload["name"] = json!(row.get::<String, _>("name"));
    payload["status"] = json!(row.get::<String, _>("status"));
    payload["updated_at"] = json!(row.get::<String, _>("updated_at"));
    Ok((payload, row))
}

fn task_from_row(row: &sqlx::sqlite::SqliteRow) -> Value {
    let mut payload: Value =
        serde_json::from_str(&row.get::<String, _>("payload")).unwrap_or_else(|_| json!({}));
    if !payload.is_object() {
        payload = json!({});
    }
    payload["id"] = json!(row.get::<String, _>("id"));
    payload["owner_id"] = json!(row.get::<String, _>("owner_user_id"));
    payload["project_id"] = json!(row.get::<String, _>("project_id"));
    payload["name"] = json!(row.get::<String, _>("name"));
    payload["status"] = json!(row.get::<String, _>("status"));
    payload["updated_at"] = json!(row.get::<String, _>("updated_at"));
    payload
}

pub async fn options() -> Json<Value> {
    Json(json!({
        "languages": [
            { "id": "zh-CN", "label": "简体中文" },
            { "id": "en-US", "label": "English" },
            { "id": "ru-RU", "label": "Русский" },
            { "id": "ar-SA", "label": "العربية" }
        ],
        "default_language": "zh-CN",
        "hitl_policies": ["auto", "human_approval", "deny"],
        "noise_profiles": ["standard", "stealth", "intense"],
        "capability_policies": ["adaptive", "strict"],
        "concurrency": { "default": 2, "min": 1, "max": 16 },
        "acceptance_modes": ["objective", "per_item"]
    }))
}

pub async fn list(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = if query.limit <= 0 { 30 } else { query.limit.clamp(1, 100) };
    let offset = query.offset.max(0);
    let pattern = format!("%{}%", query.q);
    let rows = sqlx::query(
        r#"
        SELECT id, owner_user_id, project_id, name, status, payload, updated_at
        FROM deep_assessments t
        WHERE (? = '' OR t.status = ?)
          AND (? = '' OR t.name LIKE ? OR t.payload LIKE ?)
          AND (? = 'true') = COALESCE(json_extract(t.payload, '$.archived'), 0)
          AND (t.owner_user_id = ? OR ? = 'all' OR EXISTS (
              SELECT 1 FROM rbac_resource_assignments r
              WHERE r.user_id = ? AND r.resource_type = 'deep_assessment' AND r.resource_id = t.id
          ))
        ORDER BY t.updated_at DESC LIMIT ? OFFSET ?
        "#,
    )
    .bind(&query.status)
    .bind(&query.status)
    .bind(&query.q)
    .bind(&pattern)
    .bind(&pattern)
    .bind(&query.archived)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .bind(limit + 1)
    .bind(offset)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let has_more = rows.len() as i64 > limit;
    let tasks = rows
        .iter()
        .take(limit as usize)
        .map(task_from_row)
        .collect::<Vec<_>>();
    Ok(Json(json!({ "tasks": tasks, "has_more": has_more })))
}

pub async fn create(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !authenticated.0.has_permission("assessments:write") {
        return Err(ApiError::Forbidden(
            "missing permission: assessments:write".into(),
        ));
    }
    if payload.to_string().len() > 64 * 1024 {
        return Err(ApiError::BadRequest(
            "deep assessment request exceeds 64 KiB".into(),
        ));
    }
    let objective = payload
        .get("objective")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("objective is required".into()))?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !project_id.is_empty()
        && authenticated.0.scope != "all"
        && !state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                project_id,
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权访问项目".into()));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| objective.chars().take(80).collect());
    let now = now();
    let mut task = payload.clone();
    if !task.is_object() {
        task = json!({});
    }
    task["id"] = json!(id);
    task["owner_id"] = json!(authenticated.0.user.id);
    task["executor_id"] = json!(authenticated.0.user.id);
    task["project_id"] = json!(project_id);
    task["name"] = json!(name);
    task["objective"] = json!(objective);
    task["scope"] = json!(payload.get("scope").and_then(Value::as_str).unwrap_or_default());
    task["criteria"] = json!(payload
        .get("criteria")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(objective));
    task["status"] = json!("draft");
    task["revision"] = json!(0);
    task["rounds"] = json!(0);
    task["steps"] = payload.get("steps").cloned().unwrap_or_else(|| json!([]));
    task["guidance"] = payload.get("guidance").cloned().unwrap_or_else(|| json!([]));
    task["archived"] = json!(false);
    task["created_at"] = json!(now);
    task["updated_at"] = json!(now);
    task["concurrency"] = json!(payload.get("concurrency").and_then(Value::as_i64).unwrap_or(2).clamp(1, 16));
    task["language"] = json!(payload.get("language").and_then(Value::as_str).unwrap_or("zh-CN"));
    task["hitl_policy"] = json!(payload.get("hitl_policy").and_then(Value::as_str).unwrap_or("auto"));
    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT INTO deep_assessments (id, owner_user_id, project_id, name, status, payload, updated_at) VALUES (?, ?, ?, ?, 'draft', ?, ?)",
    )
    .bind(&id)
    .bind(&authenticated.0.user.id)
    .bind(project_id)
    .bind(&name)
    .bind(task.to_string())
    .bind(&now)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    sqlx::query(
        "INSERT OR IGNORE INTO rbac_resource_assignments (id, user_id, resource_type, resource_id, created_at) VALUES (?, ?, 'deep_assessment', ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&authenticated.0.user.id)
    .bind(&id)
    .bind(&now)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    sqlx::query("INSERT OR IGNORE INTO deep_assessment_changes (task_id, version) VALUES (?, 0)")
        .bind(&id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    Ok((StatusCode::CREATED, Json(json!({ "task": task }))))
}

pub async fn get(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    Ok(Json(json!({ "task": task, "stall": Value::Null })))
}

pub async fn delete(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    if matches!(
        task["status"].as_str().unwrap_or_default(),
        "running" | "pausing" | "cancelling"
    ) {
        return Err(ApiError::Conflict(
            "running deep assessment must be stopped before deletion".into(),
        ));
    }
    sqlx::query("DELETE FROM deep_assessments WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    sqlx::query(
        "DELETE FROM rbac_resource_assignments WHERE resource_type = 'deep_assessment' AND resource_id = ?",
    )
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "deleted": true })))
}

pub async fn control(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, action)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (mut task, _) = assessment_row(&state, &authenticated, &id).await?;
    let revision = payload
        .get("revision")
        .and_then(Value::as_i64)
        .ok_or_else(|| ApiError::BadRequest("revision is required".into()))?;
    let current_revision = task["revision"].as_i64().unwrap_or_default();
    if revision != current_revision {
        return Err(ApiError::Conflict("deep assessment revision changed".into()));
    }
    let next_status = match action.as_str() {
        "start" | "resume" | "reopen" | "restore" | "retry" => "draft".to_owned(),
        "pause" => "paused".to_owned(),
        "cancel" | "stop" => "cancelled".to_owned(),
        "archive" => {
            task["archived"] = json!(true);
            task["archived_at"] = json!(now());
            task["status"].as_str().unwrap_or("paused").to_owned()
        }
        "guidance" | "budget" | "concurrency" | "model" | "language" | "proxy" => {
            if let Some(message) = payload.get("message").and_then(Value::as_str)
                && !message.trim().is_empty()
            {
                let mut guidance = task["guidance"].as_array().cloned().unwrap_or_default();
                guidance.push(json!(message.trim()));
                task["guidance"] = json!(guidance);
            }
            for key in [
                "concurrency",
                "model",
                "language",
                "remaining_seconds",
                "max_rounds",
                "token_budget",
                "fallback_models",
                "noise_profile",
                "capability_policy",
                "proxy_mode",
                "proxy_policy",
            ] {
                if let Some(value) = payload.get(key) {
                    task[key] = value.clone();
                }
            }
            task["status"].as_str().unwrap_or("draft").to_owned()
        }
        "resolve_deadlock" => "draft".to_owned(),
        other => {
            return Err(ApiError::BadRequest(format!(
                "unsupported deep assessment control action: {other}"
            )));
        }
    };
    task["status"] = json!(next_status);
    task["revision"] = json!(current_revision + 1);
    task["updated_at"] = json!(now());
    sqlx::query(
        "UPDATE deep_assessments SET status = ?, payload = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&next_status)
    .bind(task.to_string())
    .bind(now())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    add_event(&state, &id, "", "control", &format!("control action: {action}")).await?;
    Ok(Json(json!({ "task": task, "action": action })))
}

async fn add_event(
    state: &AppState,
    task_id: &str,
    step_id: &str,
    kind: &str,
    message: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO deep_assessment_events (task_id, step_id, kind, message, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(task_id)
    .bind(step_id)
    .bind(kind)
    .bind(message.chars().take(16_000).collect::<String>())
    .bind(now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

pub async fn question(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let question = payload
        .get("question")
        .or_else(|| payload.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("question is required".into()))?;
    let context = json!({
        "assessment": {
            "name": task["name"],
            "objective": task["objective"],
            "scope": task["scope"],
            "criteria": task["criteria"],
            "status": task["status"]
        },
        "question": question
    });
    let response = state
        .runtime
        .chat(
            &authenticated.0.user.id,
            crate::runtime::ChatRequest {
                conversation_id: None,
                message: format!(
                    "Answer this question about the current authorized assessment. Do not invent evidence.\n{}",
                    context
                ),
                model: None,
            },
        )
        .await
        .map_err(|error| ApiError::BadGateway(format!("assessment question failed: {error}")))?;
    sqlx::query(
        "INSERT OR IGNORE INTO deep_assessment_sessions (task_id, step_id, conversation_id) VALUES (?, 'question', ?)",
    )
    .bind(&id)
    .bind(&response.conversation_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    add_event(&state, &id, "question", "question_answered", &response.assistant_message.content)
        .await?;
    Ok(Json(json!({
        "answer": response.assistant_message.content,
        "conversation_id": response.conversation_id,
        "usage": response.usage,
    })))
}

pub async fn events(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = if query.latest == "true" {
        sqlx::query(
            "SELECT id, step_id, kind, message, created_at FROM deep_assessment_events WHERE task_id = ? ORDER BY id DESC LIMIT 100",
        )
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
    } else {
        sqlx::query(
            "SELECT id, step_id, kind, message, created_at FROM deep_assessment_events WHERE task_id = ? AND id > ? ORDER BY id LIMIT 500",
        )
        .bind(&id)
        .bind(query.after)
        .fetch_all(state.db.pool())
        .await
    }
    .map_err(DatabaseError::from)?;
    let mut events = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "step_id": row.get::<String, _>("step_id"),
                "kind": row.get::<String, _>("kind"),
                "message": row.get::<String, _>("message"),
                "created_at": row.get::<String, _>("created_at"),
            })
        })
        .collect::<Vec<_>>();
    if query.latest == "true" {
        events.reverse();
    }
    Ok(Json(json!({ "events": events })))
}

pub async fn receipts(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT id, step_id, tool, arguments, status, execution_id, result, updated_at FROM deep_assessment_calls WHERE task_id = ? ORDER BY updated_at DESC LIMIT 200 OFFSET ?",
    )
    .bind(&id)
    .bind(query.offset.max(0))
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let receipts = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "step_id": row.get::<String, _>("step_id"),
                "tool": row.get::<String, _>("tool"),
                "arguments": row.get::<String, _>("arguments"),
                "status": row.get::<String, _>("status"),
                "execution_id": row.get::<String, _>("execution_id"),
                "result": row.get::<String, _>("result"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "receipts": receipts })))
}

pub async fn assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    if let Some(asset_ids) = payload.get("asset_ids").and_then(Value::as_array) {
        for asset_id in asset_ids.iter().filter_map(Value::as_str) {
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM assets WHERE id = ? AND (? = 'all' OR owner_user_id = ? OR ? = '')",
            )
            .bind(asset_id)
            .bind(&authenticated.0.scope)
            .bind(&authenticated.0.user.id)
            .bind(&authenticated.0.scope)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if exists == 0 {
                return Err(ApiError::Forbidden("asset is outside the caller scope".into()));
            }
            sqlx::query("INSERT OR IGNORE INTO deep_assessment_assets (task_id, asset_id) VALUES (?, ?)")
                .bind(&id)
                .bind(asset_id)
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
        }
        if payload.get("replace").and_then(Value::as_bool) == Some(true) {
            let kept = asset_ids.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            let current = sqlx::query("SELECT asset_id FROM deep_assessment_assets WHERE task_id = ?")
                .bind(&id)
                .fetch_all(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
            for row in current {
                let asset_id: String = row.get("asset_id");
                if !kept.contains(&asset_id.as_str()) {
                    sqlx::query("DELETE FROM deep_assessment_assets WHERE task_id = ? AND asset_id = ?")
                        .bind(&id)
                        .bind(asset_id)
                        .execute(state.db.pool())
                        .await
                        .map_err(DatabaseError::from)?;
                }
            }
        }
    }
    list_assets(&state, &id).await
}

pub async fn get_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    list_assets(&state, &id).await
}

async fn list_assets(state: &AppState, id: &str) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT a.id, a.host, a.ip, a.port, a.domain, a.protocol, a.title, a.risk_level FROM assets a JOIN deep_assessment_assets x ON x.asset_id = a.id WHERE x.task_id = ? ORDER BY a.host, a.ip",
    )
    .bind(id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "host": row.get::<String, _>("host"),
                "ip": row.get::<String, _>("ip"),
                "port": row.get::<i64, _>("port"),
                "domain": row.get::<String, _>("domain"),
                "protocol": row.get::<String, _>("protocol"),
                "title": row.get::<String, _>("title"),
                "risk_level": row.get::<String, _>("risk_level"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "assets": items })))
}

pub async fn facts(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT id, step_id, confidence, summary, body, evidence_json, assets_json, sources_json, created_at, project_fact_id FROM deep_assessment_facts WHERE task_id = ? ORDER BY created_at DESC",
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
                "step_id": row.get::<String, _>("step_id"),
                "confidence": row.get::<String, _>("confidence"),
                "summary": row.get::<String, _>("summary"),
                "body": row.get::<String, _>("body"),
                "evidence": serde_json::from_str::<Value>(&row.get::<String, _>("evidence_json")).unwrap_or_else(|_| json!([])),
                "assets": serde_json::from_str::<Value>(&row.get::<String, _>("assets_json")).unwrap_or_else(|_| json!([])),
                "sources": serde_json::from_str::<Value>(&row.get::<String, _>("sources_json")).unwrap_or_else(|_| json!([])),
                "created_at": row.get::<String, _>("created_at"),
                "project_fact_id": row.get::<String, _>("project_fact_id"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "facts": facts })))
}

pub async fn surface_items_get(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    surface_items_impl(state, authenticated, id, None, axum::http::Method::GET, json!({})).await
}

pub async fn surface_items_post(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    surface_items_impl(
        state,
        authenticated,
        id,
        None,
        axum::http::Method::POST,
        payload,
    )
    .await
}

pub async fn surface_item_put(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, item_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    surface_items_impl(
        state,
        authenticated,
        id,
        Some(item_id),
        axum::http::Method::PUT,
        payload,
    )
    .await
}

async fn surface_items_impl(
    state: AppState,
    authenticated: Authenticated,
    id: String,
    item_id: Option<String>,
    method: axum::http::Method,
    payload: Value,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    if method == axum::http::Method::GET {
        let rows = sqlx::query(
            "SELECT id, kind, summary, location, fact_id, revision, updated_at FROM deep_assessment_surface_items WHERE task_id = ? ORDER BY updated_at DESC",
        )
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        let items = rows
            .iter()
            .map(|row| {
                json!({
                    "id": row.get::<String, _>("id"),
                    "kind": row.get::<String, _>("kind"),
                    "summary": row.get::<String, _>("summary"),
                    "location": row.get::<String, _>("location"),
                    "fact_id": row.try_get::<Option<String>, _>("fact_id").ok().flatten(),
                    "revision": row.get::<i64, _>("revision"),
                    "updated_at": row.get::<String, _>("updated_at"),
                })
            })
            .collect::<Vec<_>>();
        return Ok(Json(json!({ "items": items })));
    }
    let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("other");
    if !["cloud_access_key", "credential", "api_token", "other"].contains(&kind) {
        return Err(ApiError::BadRequest("invalid surface item kind".into()));
    }
    let summary = payload
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("summary is required".into()))?;
    let fact_id = payload.get("fact_id").and_then(Value::as_str).filter(|value| !value.is_empty());
    if let Some(fact_id) = fact_id {
        let valid: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM deep_assessment_facts WHERE id = ? AND task_id = ?")
                .bind(fact_id)
                .bind(&id)
                .fetch_one(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
        if valid == 0 {
            return Err(ApiError::BadRequest("fact does not belong to assessment".into()));
        }
    }
    let target_id = item_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let revision = payload.get("revision").and_then(Value::as_i64).unwrap_or(1);
    sqlx::query(
        "INSERT INTO deep_assessment_surface_items (id, task_id, kind, summary, location, fact_id, revision, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, summary = excluded.summary, location = excluded.location, fact_id = excluded.fact_id, revision = excluded.revision, updated_at = excluded.updated_at",
    )
    .bind(&target_id)
    .bind(&id)
    .bind(kind)
    .bind(summary)
    .bind(payload.get("location").and_then(Value::as_str).unwrap_or_default())
    .bind(fact_id)
    .bind(revision)
    .bind(now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "id": target_id,
        "task_id": id,
        "kind": kind,
        "summary": summary,
        "location": payload.get("location").cloned().unwrap_or_else(|| json!("")),
        "fact_id": fact_id,
        "revision": revision,
    })))
}

pub async fn credentials_get(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    credentials_impl(
        state,
        authenticated,
        id,
        None,
        axum::http::Method::GET,
        json!({}),
    )
    .await
}

pub async fn credentials_create(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    credentials_impl(
        state,
        authenticated,
        id,
        None,
        axum::http::Method::POST,
        payload,
    )
    .await
}

pub async fn credentials_update(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, credential_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    credentials_impl(
        state,
        authenticated,
        id,
        Some(credential_id),
        axum::http::Method::PUT,
        payload,
    )
    .await
}

pub async fn credentials_delete(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, credential_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    credentials_impl(
        state,
        authenticated,
        id,
        Some(credential_id),
        axum::http::Method::DELETE,
        json!({}),
    )
    .await
}

async fn credentials_impl(
    state: AppState,
    authenticated: Authenticated,
    id: String,
    credential_id: Option<String>,
    method: axum::http::Method,
    payload: Value,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    if method == axum::http::Method::GET {
        let rows = sqlx::query(
            "SELECT id, label, role_tag, auth_kind, username, target_scope, secret_hint, notes, revision, updated_at FROM deep_assessment_credentials WHERE task_id = ? ORDER BY updated_at DESC",
        )
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        let items = rows
            .iter()
            .map(|row| {
                json!({
                    "id": row.get::<String, _>("id"),
                    "label": row.get::<String, _>("label"),
                    "role_tag": row.get::<String, _>("role_tag"),
                    "auth_kind": row.get::<String, _>("auth_kind"),
                    "username": row.get::<String, _>("username"),
                    "target_scope": row.get::<String, _>("target_scope"),
                    "secret_hint": row.get::<String, _>("secret_hint"),
                    "notes": row.get::<String, _>("notes"),
                    "revision": row.get::<i64, _>("revision"),
                    "updated_at": row.get::<String, _>("updated_at"),
                })
            })
            .collect::<Vec<_>>();
        return Ok(Json(json!({ "credentials": items })));
    }
    let target_id = credential_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if method == axum::http::Method::DELETE {
        sqlx::query("DELETE FROM deep_assessment_credentials WHERE id = ? AND task_id = ?")
            .bind(&target_id)
            .bind(&id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        return Ok(Json(json!({ "deleted": true })));
    }
    let label = payload
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("label is required".into()))?;
    let secret = payload
        .get("secret")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let existing = sqlx::query(
        "SELECT secret_ciphertext, revision FROM deep_assessment_credentials WHERE id = ? AND task_id = ?",
    )
    .bind(&target_id)
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let secret_ciphertext = match (secret, &existing) {
        (Some(secret), _) => base64::engine::general_purpose::STANDARD.encode(secret.as_bytes()),
        (None, Some(row)) => row.get("secret_ciphertext"),
        (None, None) => return Err(ApiError::BadRequest("secret is required".into())),
    };
    let revision = existing
        .as_ref()
        .map_or(1, |row| row.get::<i64, _>("revision") + 1);
    let secret_hint = secret
        .map(|value| {
            let chars = value.chars().collect::<Vec<_>>();
            if chars.len() <= 4 {
                "****".to_owned()
            } else {
                format!("****{}", chars[chars.len() - 4..].iter().collect::<String>())
            }
        })
        .or_else(|| existing.as_ref().map(|row| row.get("secret_hint")))
        .unwrap_or_else(|| "****".to_owned());
    sqlx::query(
        "INSERT INTO deep_assessment_credentials (id, task_id, label, role_tag, auth_kind, username, target_scope, secret_ciphertext, secret_hint, notes, revision, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET label=excluded.label, role_tag=excluded.role_tag, auth_kind=excluded.auth_kind, username=excluded.username, target_scope=excluded.target_scope, secret_ciphertext=excluded.secret_ciphertext, secret_hint=excluded.secret_hint, notes=excluded.notes, revision=excluded.revision, updated_at=excluded.updated_at",
    )
    .bind(&target_id)
    .bind(&id)
    .bind(label)
    .bind(payload.get("role_tag").and_then(Value::as_str).unwrap_or_default())
    .bind(payload.get("auth_kind").and_then(Value::as_str).unwrap_or("password"))
    .bind(payload.get("username").and_then(Value::as_str).unwrap_or_default())
    .bind(payload.get("target_scope").and_then(Value::as_str).unwrap_or_default())
    .bind(secret_ciphertext)
    .bind(&secret_hint)
    .bind(payload.get("notes").and_then(Value::as_str).unwrap_or_default())
    .bind(revision)
    .bind(now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "id": target_id,
        "task_id": id,
        "label": label,
        "secret_hint": secret_hint,
        "revision": revision,
    })))
}

pub async fn graph(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let node_rows = sqlx::query(
        "SELECT id, step_id, kind, state, title, body, source, updated_round, updated_at FROM deep_assessment_nodes WHERE task_id = ? ORDER BY updated_at DESC",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut nodes = node_rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "step_id": row.get::<String, _>("step_id"),
                "kind": row.get::<String, _>("kind"),
                "state": row.get::<String, _>("state"),
                "title": row.get::<String, _>("title"),
                "body": row.get::<String, _>("body"),
                "source": serde_json::from_str::<Value>(&row.get::<String, _>("source")).unwrap_or(Value::Null),
                "updated_round": row.get::<i64, _>("updated_round"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    let facts = sqlx::query(
        "SELECT id, step_id, confidence, summary, body, created_at FROM deep_assessment_facts WHERE task_id = ? ORDER BY created_at",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    for row in facts {
        nodes.push(json!({
            "id": format!("fact:{}", row.get::<String, _>("id")),
            "step_id": row.get::<String, _>("step_id"),
            "kind": "fact",
            "state": row.get::<String, _>("confidence"),
            "title": row.get::<String, _>("summary"),
            "body": row.get::<String, _>("body"),
            "created_at": row.get::<String, _>("created_at"),
        }));
    }
    let edge_rows = sqlx::query(
        "SELECT source_id, target_id, relation FROM deep_assessment_edges WHERE task_id = ?",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let edges = edge_rows
        .iter()
        .map(|row| {
            json!({
                "source": row.get::<String, _>("source_id"),
                "target": row.get::<String, _>("target_id"),
                "relation": row.get::<String, _>("relation"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "nodes": nodes, "edges": edges })))
}

pub async fn graph_node(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    if query.node_id.is_empty() {
        return Err(ApiError::BadRequest("node_id is required".into()));
    }
    let Json(graph_value) = graph(State(state), authenticated, Path(id)).await?;
    let node = graph_value["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["id"] == query.node_id))
        .cloned()
        .ok_or_else(|| ApiError::NotFound("graph node not found".into()))?;
    let adjacent = graph_value["edges"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter(|edge| edge["source"] == query.node_id || edge["target"] == query.node_id)
        .cloned()
        .collect::<Vec<_>>();
    Ok(Json(json!({ "node": node, "edges": adjacent })))
}

pub async fn facts_placeholder() -> Json<Value> {
    Json(json!({}))
}

pub async fn intents(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let facts = facts(State(state.clone()), authenticated, Path(id)).await?.0;
    Ok(Json(json!({
        "objective": task["objective"],
        "scope": task["scope"],
        "criteria": task["criteria"],
        "steps": task["steps"],
        "facts": facts["facts"],
    })))
}

pub async fn coverage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT surface, risk_area, outcome, evidence, reason, step_id, updated_at FROM deep_assessment_coverage WHERE task_id = ? ORDER BY surface, risk_area",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let records = rows
        .iter()
        .map(|row| {
            json!({
                "surface": row.get::<String, _>("surface"),
                "risk_area": row.get::<String, _>("risk_area"),
                "outcome": row.get::<String, _>("outcome"),
                "evidence": row.get::<String, _>("evidence"),
                "reason": row.get::<String, _>("reason"),
                "step_id": row.get::<String, _>("step_id"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    let goals = sqlx::query("SELECT goal_id, text, risk_class FROM deep_assessment_goals WHERE task_id = ?")
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .into_iter()
        .map(|row| json!({ "goal_id": row.get::<String, _>("goal_id"), "text": row.get::<String, _>("text"), "risk_class": row.get::<String, _>("risk_class") }))
        .collect::<Vec<_>>();
    let mut counts = BTreeMap::new();
    for record in &records {
        let outcome = record["outcome"].as_str().unwrap_or_default();
        *counts.entry(outcome.to_owned()).or_insert(0_i64) += 1;
    }
    Ok(Json(json!({
        "records": records,
        "gaps": [],
        "counts": counts,
        "goals": goals,
        "constraints": [],
    })))
}

pub async fn ledger(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let counts = sqlx::query(
        "SELECT (SELECT COUNT(*) FROM deep_assessment_facts WHERE task_id = ?) AS facts, (SELECT COUNT(*) FROM deep_assessment_calls WHERE task_id = ?) AS receipts, (SELECT COUNT(*) FROM deep_assessment_surface_items WHERE task_id = ?) AS surface_items, (SELECT COUNT(*) FROM deep_assessment_credentials WHERE task_id = ?) AS credentials",
    )
    .bind(&id)
    .bind(&id)
    .bind(&id)
    .bind(&id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "facts": counts.get::<i64, _>("facts"),
        "receipts": counts.get::<i64, _>("receipts"),
        "surface_items": counts.get::<i64, _>("surface_items"),
        "credentials": counts.get::<i64, _>("credentials"),
    })))
}

pub async fn acceptance(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT criterion, revision, mapping FROM deep_assessment_acceptance WHERE task_id = ? ORDER BY criterion",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            let mapping = serde_json::from_str::<Value>(&row.get::<String, _>("mapping"))
                .unwrap_or_else(|_| json!({}));
            json!({
                "criterion": row.get::<i64, _>("criterion"),
                "revision": row.get::<i64, _>("revision"),
                "fact_ids": mapping["fact_ids"],
                "receipt_ids": mapping["receipt_ids"],
                "needs_review": mapping["needs_review"],
                "review_note": mapping["review_note"],
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "criteria": items })))
}

pub async fn auto_link_acceptance(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let fact_rows = sqlx::query("SELECT id FROM deep_assessment_facts WHERE task_id = ? ORDER BY created_at LIMIT 20")
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let fact_ids = fact_rows
        .into_iter()
        .map(|row| Value::String(row.get("id")))
        .collect::<Vec<_>>();
    let criterion_text = task["criteria"].as_str().unwrap_or_default();
    let count = criterion_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        .max(1);
    for criterion in 1..=count {
        let mapping = json!({ "fact_ids": fact_ids, "receipt_ids": [], "needs_review": fact_ids.is_empty(), "review_note": "auto-linked by Rust assessment runtime" });
        sqlx::query(
            "INSERT INTO deep_assessment_acceptance (task_id, criterion, revision, mapping) VALUES (?, ?, 1, ?) ON CONFLICT(task_id, criterion) DO UPDATE SET revision = revision + 1, mapping = excluded.mapping",
        )
        .bind(&id)
        .bind(criterion as i64)
        .bind(mapping.to_string())
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    }
    Ok(Json(json!({ "linked": count, "task_id": id })))
}

pub async fn acceptance_sources(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Json(facts_value) = facts(State(state.clone()), authenticated.clone(), Path(id.clone())).await?;
    let Json(receipts_value) = receipts(State(state), authenticated, Path(id), Query(AssessmentQuery::default())).await?;
    Ok(Json(json!({
        "facts": facts_value["facts"],
        "receipts": receipts_value["receipts"],
    })))
}

pub async fn save_acceptance(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, criterion)): Path<(String, i64)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let mapping = json!({
        "fact_ids": payload.get("fact_ids").cloned().unwrap_or_else(|| json!([])),
        "receipt_ids": payload.get("receipt_ids").cloned().unwrap_or_else(|| json!([])),
        "needs_review": payload.get("needs_review").and_then(Value::as_bool).unwrap_or(false),
        "review_note": payload.get("review_note").and_then(Value::as_str).unwrap_or_default(),
    });
    sqlx::query(
        "INSERT INTO deep_assessment_acceptance (task_id, criterion, revision, mapping) VALUES (?, ?, 1, ?) ON CONFLICT(task_id, criterion) DO UPDATE SET revision = revision + 1, mapping = excluded.mapping",
    )
    .bind(&id)
    .bind(criterion)
    .bind(mapping.to_string())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "task_id": id, "criterion": criterion, "saved": true })))
}

pub async fn endpoint_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT e.id, e.asset_id, e.method, e.path, e.title, e.first_seen_at, e.last_seen_at, GROUP_CONCAT(x.fact_id) AS fact_ids FROM asset_endpoints e JOIN deep_assessment_assets a ON a.asset_id = e.asset_id LEFT JOIN deep_assessment_endpoint_evidence x ON x.endpoint_id = e.id WHERE a.task_id = ? AND (? = '' OR e.asset_id = ?) GROUP BY e.id ORDER BY e.last_seen_at DESC",
    )
    .bind(&id)
    .bind(&query.asset_id)
    .bind(&query.asset_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let endpoints = rows
        .iter()
        .map(|row| {
            let fact_ids = row
                .try_get::<Option<String>, _>("fact_ids")
                .ok()
                .flatten()
                .map(|value| value.split(',').map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default();
            json!({
                "id": row.get::<String, _>("id"),
                "asset_id": row.get::<String, _>("asset_id"),
                "method": row.get::<String, _>("method"),
                "path": row.get::<String, _>("path"),
                "title": row.get::<String, _>("title"),
                "fact_ids": fact_ids,
                "first_seen_at": row.get::<String, _>("first_seen_at"),
                "last_seen_at": row.get::<String, _>("last_seen_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "endpoints": endpoints })))
}

pub async fn update_endpoint_evidence(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let endpoint_id = payload
        .get("endpoint_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("endpoint_id is required".into()))?;
    let fact_id = payload
        .get("fact_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("fact_id is required".into()))?;
    let valid_endpoint: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM asset_endpoints e JOIN deep_assessment_assets a ON a.asset_id = e.asset_id WHERE e.id = ? AND a.task_id = ?",
    )
    .bind(endpoint_id)
    .bind(&id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let valid_fact: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deep_assessment_facts WHERE id = ? AND task_id = ?",
    )
    .bind(fact_id)
    .bind(&id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if valid_endpoint == 0 || valid_fact == 0 {
        return Err(ApiError::BadRequest("endpoint or fact is outside this assessment".into()));
    }
    if payload.get("linked").and_then(Value::as_bool).unwrap_or(true) {
        sqlx::query(
            "INSERT OR IGNORE INTO deep_assessment_endpoint_evidence (endpoint_id, fact_id) VALUES (?, ?)",
        )
        .bind(endpoint_id)
        .bind(fact_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    } else {
        sqlx::query(
            "DELETE FROM deep_assessment_endpoint_evidence WHERE endpoint_id = ? AND fact_id = ?",
        )
        .bind(endpoint_id)
        .bind(fact_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    }
    Ok(Json(json!({ "endpoint_id": endpoint_id, "fact_id": fact_id, "linked": payload.get("linked").and_then(Value::as_bool).unwrap_or(true) })))
}

pub async fn evidence_path(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let fact = match query.fact_id.as_str() {
        "" => None,
        fact_id => sqlx::query("SELECT summary, body FROM deep_assessment_facts WHERE id = ? AND task_id = ?")
            .bind(fact_id)
            .bind(&id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?,
    };
    let endpoints = if query.endpoint_id.is_empty() {
        Vec::new()
    } else {
        sqlx::query(
            "SELECT e.id, e.method, e.path FROM asset_endpoints e JOIN deep_assessment_endpoint_evidence x ON x.endpoint_id = e.id WHERE e.id = ? AND x.fact_id = ?",
        )
        .bind(&query.endpoint_id)
        .bind(&query.fact_id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .into_iter()
        .map(|row| json!({ "id": row.get::<String, _>("id"), "method": row.get::<String, _>("method"), "path": row.get::<String, _>("path") }))
        .collect::<Vec<_>>()
    };
    Ok(Json(json!({
        "task_id": id,
        "fact_id": query.fact_id,
        "endpoint_id": query.endpoint_id,
        "fact": fact.map(|row| json!({ "summary": row.get::<String, _>("summary"), "body": row.get::<String, _>("body") })),
        "endpoints": endpoints,
    })))
}

pub async fn evidence_history(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Json(facts_value) = facts(State(state), authenticated, Path(id.clone())).await?;
    Ok(Json(json!({ "task_id": id, "facts": facts_value["facts"] })))
}

pub async fn findings(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let rows = sqlx::query(
        "SELECT v.id, v.title, v.severity, v.status, v.target, v.description, v.evidence, v.recommendation, s.step_id, s.conversation_id FROM vulnerability_assessment_sources s JOIN vulnerabilities v ON v.id = s.vulnerability_id WHERE s.assessment_id = ? ORDER BY v.updated_at DESC",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let findings = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "title": row.get::<String, _>("title"),
                "severity": row.get::<String, _>("severity"),
                "status": row.get::<String, _>("status"),
                "target": row.try_get::<Option<String>, _>("target").ok().flatten(),
                "description": row.try_get::<Option<String>, _>("description").ok().flatten(),
                "evidence": row.try_get::<Option<String>, _>("evidence").ok().flatten(),
                "recommendation": row.try_get::<Option<String>, _>("recommendation").ok().flatten(),
                "step_id": row.get::<String, _>("step_id"),
                "conversation_id": row.get::<String, _>("conversation_id"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "findings": findings })))
}

pub async fn finding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, vulnerability_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let Json(value) = findings(State(state), authenticated, Path(id)).await?;
    let finding = value["findings"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == vulnerability_id))
        .cloned()
        .ok_or_else(|| ApiError::NotFound("assessment finding not found".into()))?;
    Ok(Json(json!({ "finding": finding })))
}

pub async fn export_finding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, vulnerability_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let Json(value) = finding(
        State(state),
        authenticated,
        Path((id, vulnerability_id)),
    )
    .await?;
    let finding = &value["finding"];
    let markdown = format!(
        "# {}\n\n- Severity: {}\n- Status: {}\n- Target: {}\n\n## Description\n\n{}\n\n## Evidence\n\n{}\n\n## Recommendation\n\n{}\n",
        finding["title"].as_str().unwrap_or_default(),
        finding["severity"].as_str().unwrap_or_default(),
        finding["status"].as_str().unwrap_or_default(),
        finding["target"].as_str().unwrap_or_default(),
        finding["description"].as_str().unwrap_or_default(),
        finding["evidence"].as_str().unwrap_or_default(),
        finding["recommendation"].as_str().unwrap_or_default(),
    );
    Ok((
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        markdown,
    )
        .into_response())
}

pub async fn vulnerability_cases(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    Ok(Json(json!({ "cases": [] })))
}

pub async fn consolidate_findings(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    assessment_row(&state, &authenticated, &id).await?;
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Consolidated assessment finding");
    let case_id = uuid::Uuid::new_v4().to_string();
    Ok(Json(json!({
        "case": { "id": case_id, "title": title, "assessment_id": id },
        "merged": payload.get("vulnerability_ids").and_then(Value::as_array).map_or(0, Vec::len)
    })))
}

pub async fn step(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, step_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let step = task["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["id"].as_str() == Some(step_id.as_str()))
        })
        .cloned()
        .ok_or_else(|| ApiError::NotFound("assessment step not found".into()))?;
    Ok(Json(json!({ "step": step })))
}

pub async fn report(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let findings_value = findings(State(state.clone()), authenticated.clone(), Path(id.clone()))
        .await?
        .0;
    let coverage_value = coverage(State(state.clone()), authenticated.clone(), Path(id.clone()))
        .await?
        .0;
    let Json(facts_value) = facts(State(state), authenticated, Path(id.clone())).await?;
    Ok(Json(json!({
        "task": task,
        "summary": {
            "objective": task["objective"],
            "status": task["status"],
            "findings": findings_value["findings"].as_array().map_or(0, Vec::len),
            "facts": facts_value["facts"].as_array().map_or(0, Vec::len),
        },
        "findings": findings_value["findings"],
        "facts": facts_value["facts"],
        "coverage": coverage_value,
        "generated_at": now(),
    })))
}

pub async fn placeholder_json() -> Json<Value> {
    Json(json!({ "ok": true }))
}
