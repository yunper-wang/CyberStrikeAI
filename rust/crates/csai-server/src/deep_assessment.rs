use std::collections::{BTreeMap, HashMap, HashSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::db::{DatabaseError, escape_like};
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
    criterion: i64,
    step_id: String,
    #[serde(alias = "linksOffset")]
    links_offset: i64,
    #[serde(alias = "bodyOffset")]
    body_offset: i64,
    step_limit: i64,
    step_offset: i64,
    step_order: String,
    step_status: String,
    step_asset: String,
    view: String,
    scope: String,
}

fn now() -> String {
    crate::db::sqlite_time_now()
}

fn task_criteria(task: &Value) -> Vec<String> {
    let objective = task["objective"].as_str().unwrap_or_default().trim();
    let criteria = task["criteria"].as_str().unwrap_or_default().trim();
    if criteria.is_empty() || criteria == objective {
        return vec![objective.to_owned()];
    }
    criteria
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}


/* ---------- 目标与范围纪律（增强第二批） ---------- */

pub(crate) fn discipline_from_task(task: &Value) -> crate::scope_guard::ScopeDiscipline {
    use crate::scope_guard::*;
    let auth = task.get("authorization").cloned().unwrap_or_else(|| json!({}));
    let targets = auth
        .get("authorized_targets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut items = task
        .get("acceptance_items")
        .and_then(|value| parse_acceptance_items(value).ok())
        .unwrap_or_default();
    if items.is_empty() {
        // 存量测评：由既有 criteria 文本派生未达成条目，不假装已达成。
        items = task_criteria(task)
            .into_iter()
            .enumerate()
            .map(|(index, text)| AcceptanceItem {
                id: format!("a{}", index + 1),
                text,
                ..Default::default()
            })
            .collect();
    }
    ScopeDiscipline {
        authorized_targets: targets,
        authorizer: auth
            .get("authorizer")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        authorization_confirmed: auth
            .get("confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        authorization_confirmed_by: auth
            .get("confirmed_by")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        authorization_confirmed_at: auth
            .get("confirmed_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        scope_hash: auth
            .get("scope_hash")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        acceptance_items: items,
        time_budget_minutes: task
            .get("time_budget_minutes")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        cost_budget_cents: task
            .get("cost_budget_cents")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        cost_currency: task
            .get("cost_currency")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("CNY")
            .to_owned(),
    }
}

fn store_discipline(task: &mut Value, discipline: &crate::scope_guard::ScopeDiscipline) {
    task["authorization"] = json!({
        "authorized_targets": discipline.authorized_targets,
        "authorizer": discipline.authorizer,
        "confirmed": discipline.authorization_confirmed,
        "confirmed_by": discipline.authorization_confirmed_by,
        "confirmed_at": discipline.authorization_confirmed_at,
        "scope_hash": discipline.scope_hash,
        "current_scope_hash": discipline.current_scope_hash(),
        "valid": discipline.authorization_valid(),
    });
    task["acceptance_items"] = json!(discipline.acceptance_items);
    task["time_budget_minutes"] = json!(discipline.time_budget_minutes);
    task["cost_budget_cents"] = json!(discipline.cost_budget_cents);
    task["cost_currency"] = json!(discipline.cost_currency);
    task["cost_tracking"] = json!("not_connected");
    task["cost_spent_cents"] = Value::Null;
    if !discipline.acceptance_items.is_empty() {
        task["criteria"] = json!(
            discipline
                .acceptance_items
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        if discipline.acceptance_items.len() > 1 {
            task["acceptance_mode"] = json!("per_item");
        }
    }
}

/// 读路径注入纪律视图：存量无授权信息时标注未确认（legacy），不假装已授权。
fn inject_discipline_view(task: &mut Value) {
    let legacy = task.get("authorization").is_none();
    let discipline = discipline_from_task(task);
    store_discipline(task, &discipline);
    if legacy {
        task["authorization"]["legacy_unconfirmed"] = json!(true);
    }
}

fn discipline_actor(authenticated: &Authenticated) -> String {
    if authenticated.0.user.display_name.trim().is_empty() {
        authenticated.0.user.username.clone()
    } else {
        authenticated.0.user.display_name.clone()
    }
}

/// 从请求 payload 组装并写入纪律字段；返回纪律。字段全缺省时保留既有/未确认。
fn apply_discipline_payload(
    task: &mut Value,
    payload: &Value,
    actor: &str,
) -> Result<crate::scope_guard::ScopeDiscipline, ApiError> {
    let existing = discipline_from_task(task);
    let has_field = [
        "authorized_targets",
        "authorizer",
        "authorization_confirmed",
        "acceptance_items",
        "time_budget_minutes",
        "cost_budget_cents",
    ]
    .iter()
    .any(|key| payload.get(key).is_some());
    if !has_field {
        let legacy = task.get("authorization").is_none();
        store_discipline(task, &existing);
        if legacy {
            task["authorization"]["legacy_unconfirmed"] = json!(true);
        }
        return Ok(existing);
    }
    let targets = payload
        .get("authorized_targets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| existing.authorized_targets.clone());
    let discipline = crate::scope_guard::build_discipline(
        &targets,
        payload
            .get("authorizer")
            .and_then(Value::as_str)
            .unwrap_or(&existing.authorizer),
        payload
            .get("authorization_confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        payload
            .get("acceptance_items")
            .unwrap_or(&json!(existing.acceptance_items)),
        payload
            .get("time_budget_minutes")
            .and_then(Value::as_i64)
            .unwrap_or(existing.time_budget_minutes),
        payload
            .get("cost_budget_cents")
            .and_then(Value::as_i64)
            .unwrap_or(existing.cost_budget_cents),
        payload
            .get("cost_currency")
            .and_then(Value::as_str)
            .unwrap_or(&existing.cost_currency),
        Some(&existing),
        actor,
        &now(),
    )
    .map_err(ApiError::BadRequest)?;
    store_discipline(task, &discipline);
    Ok(discipline)
}

/// 测评文本（目标/范围/补充方向/意图）中的越界目标。
fn task_out_of_scope(task: &Value, extra_texts: &[&str]) -> Vec<String> {
    let discipline = discipline_from_task(task);
    if discipline.authorized_targets.is_empty() {
        return Vec::new();
    }
    let mut texts: Vec<String> = vec![
        task["objective"].as_str().unwrap_or_default().to_owned(),
        task["scope"].as_str().unwrap_or_default().to_owned(),
    ];
    if let Some(guidance) = task["guidance"].as_array() {
        texts.extend(
            guidance
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    if let Some(steps) = task["steps"].as_array() {
        for step in steps {
            texts.push(step["title"].as_str().unwrap_or_default().to_owned());
            texts.push(
                step["instruction"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
    }
    texts.extend(extra_texts.iter().map(|text| text.to_string()));
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    crate::scope_guard::out_of_scope_targets(&refs, &discipline.authorized_targets)
}

/// 启动/继续闸门：授权确认有效 + 无越界目标 + 时间/Token 预算未超限。fail-closed。
pub(crate) fn ensure_assessment_can_run(task: &Value) -> Result<(), ApiError> {
    let discipline = discipline_from_task(task);
    if !discipline.authorization_valid() {
        return Err(ApiError::Conflict(
            "授权范围未确认：请先在概览「目标与范围」中填写授权目标清单与授权人并勾选确认，范围变更后需重新确认".into(),
        ));
    }
    let outside = task_out_of_scope(task, &[]);
    if !outside.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "测评目标/意图包含授权范围外目标：{}，已拦截启动",
            outside.join("、")
        )));
    }
    if let Some(reason) = assessment_budget_exceeded(task) {
        return Err(ApiError::Conflict(reason));
    }
    Ok(())
}

pub(crate) fn assessment_budget_remaining_seconds(task: &Value) -> Option<i64> {
    let discipline = discipline_from_task(task);
    if discipline.time_budget_minutes <= 0 {
        return None;
    }
    let active_seconds = task["active_seconds"].as_i64().unwrap_or(0).max(0);
    let run_elapsed = task["run_started_at"]
        .as_str()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|started| (chrono::Utc::now() - started.with_timezone(&chrono::Utc)).num_seconds())
        .unwrap_or(0)
        .max(0);
    Some(discipline.time_budget_minutes * 60 - active_seconds - run_elapsed)
}

pub(crate) fn assessment_budget_exceeded(task: &Value) -> Option<String> {
    let discipline = discipline_from_task(task);
    if discipline.time_budget_minutes < 0 {
        return Some("时间预算配置异常（负数），已拦截运行".into()); // BE-031
    }
    if discipline.time_budget_minutes > 0 {
        if task["active_seconds"].as_i64().is_some_and(|v| v < 0)
            || (task.get("run_started_at").is_some_and(|v| !v.is_null())
                && task["run_started_at"]
                    .as_str()
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                    .is_none())
        {
            return Some("时间预算无法核验（运行时间数据损坏），已拦截运行".into());
        }
        let active_seconds = task["active_seconds"].as_i64().unwrap_or(0);
        let run_elapsed = task["run_started_at"]
            .as_str()
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|started| {
                (chrono::Utc::now() - started.with_timezone(&chrono::Utc)).num_seconds()
            })
            .unwrap_or(0)
            .max(0);
        let elapsed_minutes = (active_seconds + run_elapsed) / 60;
        if elapsed_minutes >= discipline.time_budget_minutes {
            return Some(format!(
                "时间预算已超限：上限 {} 分钟，已运行约 {} 分钟；请提高预算或结束测评",
                discipline.time_budget_minutes, elapsed_minutes
            ));
        }
    }
    let token_budget = task["token_budget"].as_i64().unwrap_or(0);
    let tokens_used = task["tokens_used"].as_i64().unwrap_or(0);
    if token_budget < 0 || tokens_used < 0 {
        return Some("Token 预算数据异常（负数），已拦截运行".into()); // BE-031
    }
    if token_budget > 0 && tokens_used >= token_budget {
        return Some(format!(
            "Token 预算已超限：上限 {token_budget}，已用 {tokens_used}；花费无真实计费源，金额仅记录上限"
        ));
    }
    None
}

fn decrypt_assessment_secret(state: &AppState, ciphertext: &str) -> Result<String, ApiError> {
    if ciphertext.starts_with("v1:") && ciphertext.split(':').count() == 3 {
        return crate::secrets::decrypt_for_state(state, ciphertext);
    }
    base64::engine::general_purpose::STANDARD
        .decode(ciphertext)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| ApiError::Internal("unsupported assessment credential ciphertext".into()))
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
    inject_discipline_view(&mut payload);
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
    inject_discipline_view(&mut payload);
    payload
}

pub async fn options(_authenticated: Authenticated) -> Json<Value> {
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
    let limit = if query.limit <= 0 {
        30
    } else {
        query.limit.clamp(1, 100)
    };
    let offset = query.offset.max(0);
    let pattern = format!("%{}%", escape_like(&query.q)); // BE-046
    let rows = sqlx::query(
        r#"
        SELECT id, owner_user_id, project_id, name, status, payload, updated_at
        FROM deep_assessments t
        WHERE (? = '' OR t.status = ?)
          AND (? = '' OR t.name LIKE ? ESCAPE '\' OR t.payload LIKE ? ESCAPE '\')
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
            .user_can_access_project(&authenticated.0.user.id, &authenticated.0.scope, project_id)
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
    task["scope"] = json!(
        payload
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or_default()
    );
    task["criteria"] = json!(
        payload
            .get("criteria")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(objective)
    );
    task["status"] = json!("draft");
    task["revision"] = json!(0);
    task["rounds"] = json!(0);
    task["steps"] = payload.get("steps").cloned().unwrap_or_else(|| json!([]));
    task["guidance"] = payload
        .get("guidance")
        .cloned()
        .unwrap_or_else(|| json!([]));
    task["archived"] = json!(false);
    task["created_at"] = json!(now);
    task["updated_at"] = json!(now);
    task["concurrency"] = json!(
        payload
            .get("concurrency")
            .and_then(Value::as_i64)
            .unwrap_or(2)
            .clamp(1, 16)
    );
    task["language"] = json!(
        payload
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("zh-CN")
    );
    task["hitl_policy"] = json!(
        payload
            .get("hitl_policy")
            .and_then(Value::as_str)
            .unwrap_or("auto")
    );
    // 目标与范围纪律：字段出现即完整校验；全缺省为未确认草稿（不可启动）。
    let discipline = apply_discipline_payload(
        &mut task,
        &payload,
        &discipline_actor(&authenticated),
    )?;
    if let Some(object) = task.as_object_mut() {
        object.remove("authorized_targets");
        object.remove("authorizer");
        object.remove("authorization_confirmed");
    }
    if !discipline.authorized_targets.is_empty() {
        let outside = task_out_of_scope(&task, &[]);
        if !outside.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "测评目标/范围包含授权范围外目标：{}，已拦截创建",
                outside.join("、")
            )));
        }
    }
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
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    let (mut task, _) = assessment_row(&state, &authenticated, &id).await?;
    task["review_count"] = json!(task_review_count(&task));
    let stall = task_stall_diagnostic(&task);
    if query.step_limit <= 0 {
        return Ok(Json(json!({ "task": task, "stall": stall })));
    }
    let limit = query.step_limit.clamp(1, 200) as usize;
    let mut counts = BTreeMap::new();
    let mut review_total = 0_i64;
    if let Some(steps) = task["steps"].as_array() {
        for step in steps {
            let status = step["status"].as_str().unwrap_or("pending").to_owned();
            *counts.entry(status).or_insert(0_i64) += 1;
            if matches!(
                step["status"].as_str().unwrap_or(""),
                "uncertain" | "cleanup_unconfirmed"
            ) {
                review_total += 1;
            }
        }
    }
    counts.insert("needs_review".to_owned(), review_total);
    let queue_mode = query.step_order == "queue";
    let mut selected = if queue_mode {
        task_queue(&task)
    } else {
        let mut reversed = task_queue(&task);
        reversed.reverse();
        reversed
    };
    if queue_mode {
        if !query.step_status.is_empty() {
            let status_filter = query.step_status.trim();
            selected.retain(|step| {
                let status = step["status"].as_str().unwrap_or("");
                status == status_filter
                    || (status_filter == "needs_review"
                        && matches!(status, "uncertain" | "cleanup_unconfirmed"))
            });
        }
        if !query.step_asset.is_empty() {
            let asset_filter = query.step_asset.trim().to_owned();
            selected.retain(|step| {
                step["asset_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|asset| asset == asset_filter.as_str())
            });
        }
    }
    let total = selected.len();
    let mut offset = query.step_offset.max(0) as usize;
    if total > 0 && offset >= total {
        offset = (total - 1) / limit * limit;
    } else {
        offset = offset.min(total);
    }
    let end = (offset + limit).min(total);
    let page = selected
        .into_iter()
        .skip(offset)
        .take(end - offset)
        .collect::<Vec<_>>();
    let mut view = task.clone();
    view["steps"] = json!(page);
    Ok(Json(json!({
        "task": view,
        "stall": stall,
        "step_total": total as i64,
        "step_offset": offset as i64,
        "step_next_offset": end as i64,
        "step_has_more": end < total,
        "intent_counts": counts,
        "review_count": review_total,
    })))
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

fn canonic_control_action(action: &str) -> String {
    let normalized = action.trim().to_ascii_lowercase().replace('-', "_");
    match normalized.as_str() {
        "stop" => "cancel".to_owned(),
        "resume" => "resume".to_owned(),
        "reopen" => "reopen".to_owned(),
        "restore" | "restore_archived" => "restore".to_owned(),
        "continue_stopped" | "continue-stopped" => "continue_stopped".to_owned(),
        "resolve_deadlock" | "resolve-deadlock" => "resolve_deadlock".to_owned(),
        "runtime_config" | "runtime-config" => "runtime_config".to_owned(),
        "add_intent" | "intent_add" | "intent-add" => "add_intent".to_owned(),
        "intent_pause" => "intent_pause".to_owned(),
        "intent_resume" => "intent_resume".to_owned(),
        "intent_priority" => "intent_priority".to_owned(),
        "intent_guidance" => "intent_guidance".to_owned(),
        "intent_unblock" => "intent_unblock".to_owned(),
        "intent_retire" => "intent_retire".to_owned(),
        "reconcile" => "reconcile".to_owned(),
        "retry" => "retry".to_owned(),
        "archive" => "archive".to_owned(),
        "start" | "pause" | "cancel" | "guidance" | "answer" => normalized,
        "budget" => "budget".to_owned(),
        other => other.to_owned(),
    }
}

fn is_active_assessment_status(status: &str) -> bool {
    matches!(status, "running" | "pausing" | "cancelling")
}

fn is_automatic_assessment_status(status: &str) -> bool {
    is_active_assessment_status(status)
        || matches!(
            status,
            "recovering" | "waiting_retry" | "waiting_progress"
        )
}

fn is_closed_assessment_status(status: &str) -> bool {
    matches!(status, "completed" | "cancelled")
}

fn is_stopped_assessment_status(status: &str) -> bool {
    matches!(status, "cancelled" | "stopped_no_yield")
}

fn is_directly_deadlocked_step_status(status: &str) -> bool {
    matches!(status, "blocked" | "failed" | "retired" | "interrupted")
}

fn step_by_id(task: &Value, step_id: &str) -> Option<Value> {
    task["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|step| step["id"].as_str() == Some(step_id))
        })
        .cloned()
}

fn step_dependencies(step: &Value) -> Vec<String> {
    step["depends_on"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn step_dependency_deadlocked(task: &Value, id: &str, memo: &mut HashMap<String, i64>) -> bool {
    if let Some(value) = memo.get(id) {
        return *value == 1 || *value == 3;
    }
    let Some(step) = step_by_id(task, id) else {
        memo.insert(id.to_owned(), 3);
        return true;
    };
    let status = step["status"].as_str().unwrap_or("pending");
    if status == "completed" {
        memo.insert(id.to_owned(), 2);
        return false;
    }
    if is_directly_deadlocked_step_status(status) {
        memo.insert(id.to_owned(), 3);
        return true;
    }
    let user_paused = step["user_paused"].as_bool().unwrap_or(false);
    if status != "pending" || user_paused {
        memo.insert(id.to_owned(), 2);
        return false;
    }
    memo.insert(id.to_owned(), 1);
    for dependency in step_dependencies(&step) {
        if step_dependency_deadlocked(task, &dependency, memo) {
            memo.insert(id.to_owned(), 3);
            return true;
        }
    }
    memo.insert(id.to_owned(), 2);
    false
}

fn step_unmet_dependencies(task: &Value, step: &Value) -> (Vec<Value>, bool) {
    if step["status"].as_str().unwrap_or("pending") != "pending" {
        return (Vec::new(), false);
    }
    let mut memo = HashMap::new();
    let mut unmet = Vec::new();
    let mut deadlocked = false;
    for dependency in step_dependencies(step) {
        let parent = step_by_id(task, &dependency);
        if parent
            .as_ref()
            .is_some_and(|value| value["status"].as_str() == Some("completed"))
        {
            continue;
        }
        let status = parent
            .as_ref()
            .and_then(|value| value["status"].as_str())
            .unwrap_or("missing")
            .to_owned();
        let direct_dead = step_dependency_deadlocked(task, &dependency, &mut memo);
        if direct_dead {
            deadlocked = true;
        }
        unmet.push(json!({
            "id": dependency,
            "status": status,
            "deadlocked": direct_dead
        }));
    }
    (unmet, deadlocked)
}

fn step_ready_condition(task: &Value, step: &Value) -> bool {
    if step["status"].as_str().unwrap_or("pending") != "pending" {
        return false;
    }
    if step["user_paused"].as_bool().unwrap_or(false) {
        return false;
    }
    for dependency in step_dependencies(step) {
        if !step_by_id(task, &dependency)
            .is_some_and(|value| value["status"].as_str() == Some("completed"))
        {
            return false;
        }
    }
    true
}

fn task_depended_by_pending(task: &Value, step_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    for step in task["steps"].as_array().into_iter().flatten() {
        if step["status"].as_str() != Some("pending") {
            continue;
        }
        if step_dependencies(step)
            .iter()
            .any(|dependency| dependency == step_id)
            && let Some(id) = step["id"].as_str()
        {
            out.push(id.to_owned());
        }
    }
    out
}

fn task_queue(task: &Value) -> Vec<Value> {
    let mut steps = task["steps"].as_array().cloned().unwrap_or_default();
    steps.sort_by(|left, right| {
        let left_prio = left["priority"].as_i64().unwrap_or(100);
        let right_prio = right["priority"].as_i64().unwrap_or(100);
        left_prio.cmp(&right_prio)
    });
    steps
}

fn step_status_label(status: &str) -> String {
    match status {
        "blocked" => "受阻".to_owned(),
        "failed" => "失败".to_owned(),
        "retired" => "已撤下".to_owned(),
        "interrupted" => "已中断".to_owned(),
        "paused" | "pausing" => "手动暂停".to_owned(),
        "pending" => "待执行".to_owned(),
        "running" => "执行中".to_owned(),
        "uncertain" | "cleanup_unconfirmed" => "待核对".to_owned(),
        "missing" => "不存在".to_owned(),
        other => other.to_owned(),
    }
}

fn task_stall_diagnostic(task: &Value) -> Value {
    let mut ready_count = 0_i64;
    let mut running_count = 0_i64;
    let mut completed_count = 0_i64;
    let mut deadlocked_pending = Vec::new();
    let mut waiting_pending = Vec::new();
    let mut blocked_ids = Vec::new();
    let mut failed_ids = Vec::new();
    let mut interrupted_ids = Vec::new();
    let mut paused_ids = Vec::new();
    let mut review_ids = Vec::new();
    for step in task_queue(task) {
        let status = step["status"].as_str().unwrap_or("pending");
        let step_id = step["id"].as_str().unwrap_or("").to_owned();
        match status {
            "completed" => completed_count += 1,
            "running" | "pausing" => running_count += 1,
            "blocked" => blocked_ids.push(json!(step_id)),
            "failed" => failed_ids.push(json!(step_id)),
            "interrupted" => interrupted_ids.push(json!(step_id)),
            "paused" => paused_ids.push(json!(step_id)),
            "uncertain" | "cleanup_unconfirmed" => review_ids.push(json!(step_id)),
            "pending" => {
                if step["user_paused"].as_bool().unwrap_or(false) {
                    paused_ids.push(json!(step_id));
                    continue;
                }
                if step_ready_condition(task, &step) {
                    ready_count += 1;
                    continue;
                }
                let (unmet, deadlocked) = step_unmet_dependencies(task, &step);
                if unmet.is_empty() {
                    continue;
                }
                let block = json!({
                    "id": step_id,
                    "title": step["title"].as_str().unwrap_or_default().chars().take(120).collect::<String>(),
                    "unmet_depends_on": unmet,
                    "deadlocked": deadlocked
                });
                if deadlocked {
                    deadlocked_pending.push(block);
                } else {
                    waiting_pending.push(block);
                }
            }
            _ => {}
        }
    }
    let unretired_dead = blocked_ids.len() + failed_ids.len() + interrupted_ids.len();
    let can_auto_resolve = !deadlocked_pending.is_empty()
        || (running_count == 0
            && unretired_dead > 0
            && (completed_count > 0 || ready_count > 0)
            && review_ids.is_empty());
    let mut summary = String::new();
    if running_count == 0
        && task["steps"]
            .as_array()
            .is_some_and(|steps| !steps.is_empty())
    {
        if ready_count > 0 {
            if unretired_dead > 0 {
                summary = format!(
                    "已有 {ready_count} 条待执行意图前置已就绪；队列另有 {unretired_dead} 条受阻/失败意图未撤下，可一键清理受阻分支并立即继续执行。"
                );
            }
        } else {
            let mut parts = Vec::new();
            if !deadlocked_pending.is_empty() {
                let previews = deadlocked_pending
                    .iter()
                    .take(3)
                    .map(|block| {
                        let deps = block["unmet_depends_on"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|dep| {
                                format!(
                                    "{}:{}",
                                    dep["id"].as_str().unwrap_or(""),
                                    step_status_label(dep["status"].as_str().unwrap_or(""))
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("{}（等待 {deps}）", block["id"].as_str().unwrap_or(""))
                    })
                    .collect::<Vec<_>>()
                    .join("、");
                let more = if deadlocked_pending.len() > 3 {
                    format!(" 等 {} 条", deadlocked_pending.len())
                } else {
                    String::new()
                };
                parts.push(format!("待执行意图 {previews}{more} 因前置未完成无法启动"));
            }
            if !blocked_ids.is_empty() {
                parts.push(format!("{} 条受阻意图未撤下", blocked_ids.len()));
            }
            if !failed_ids.is_empty() {
                parts.push(format!("{} 条失败意图未处理", failed_ids.len()));
            }
            if !paused_ids.is_empty() {
                parts.push(format!("存在手动暂停意图（{}）", paused_ids.len()));
            }
            if !parts.is_empty() {
                let hint = if can_auto_resolve {
                    "可一键解除阻塞并继续，或在意图队列中逐项处理。"
                } else {
                    "可在意图队列中调整状态，或补充新方向后继续。"
                };
                summary = format!("当前无就绪意图可执行：{}。{hint}", parts.join("；"));
            }
        }
    }
    json!({
        "ready_count": ready_count,
        "running_count": running_count,
        "completed_count": completed_count,
        "deadlocked_pending": deadlocked_pending,
        "waiting_pending": waiting_pending,
        "blocked_ids": blocked_ids,
        "failed_ids": failed_ids,
        "interrupted_ids": interrupted_ids,
        "paused_ids": paused_ids,
        "review_ids": review_ids,
        "can_auto_resolve": can_auto_resolve,
        "summary": summary
    })
}

fn task_review_count(task: &Value) -> i64 {
    task["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| {
            matches!(
                step["status"].as_str().unwrap_or(""),
                "uncertain" | "cleanup_unconfirmed"
            )
        })
        .count() as i64
}

fn task_step_mut<'a>(task: &'a mut Value, step_id: &str) -> Option<&'a mut Value> {
    task["steps"].as_array_mut().and_then(|steps| {
        steps
            .iter_mut()
            .find(|step| step["id"].as_str() == Some(step_id))
    })
}

fn task_has_uncertain_steps(task: &Value, except: &str) -> bool {
    task["steps"].as_array().into_iter().flatten().any(|step| {
        step["id"].as_str() != Some(except)
            && matches!(
                step["status"].as_str().unwrap_or(""),
                "uncertain" | "cleanup_unconfirmed"
            )
    })
}

fn task_pending_question(task: &Value) -> String {
    task["question"]
        .as_str()
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

fn task_message_arg(payload: &Value) -> String {
    payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

async fn persist_assessment_control(
    state: &AppState,
    id: &str,
    expected_revision: i64,
    task: &Value,
) -> Result<(), ApiError> {
    if crate::deep_assessment_runtime::persist_task_cas(
        state,
        id,
        expected_revision,
        task,
    )
    .await?
    {
        Ok(())
    } else {
        Err(ApiError::Conflict(
            "deep assessment revision changed".into(),
        ))
    }
}


fn accumulate_active_seconds(task: &mut Value) {
    if let Some(started) = task["run_started_at"]
        .as_str()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
    {
        let elapsed = (chrono::Utc::now() - started.with_timezone(&chrono::Utc))
            .num_seconds()
            .max(0);
        task["active_seconds"] = json!(task["active_seconds"].as_i64().unwrap_or(0) + elapsed);
        task["run_started_at"] = Value::Null;
    }
}

fn control_mark_running(task: &mut Value, user_id: &str, reopen: bool) {
    task["status"] = json!("running");
    task["executor_id"] = json!(user_id);
    task["restart_pending"] = json!(false);
    task["next_wake"] = Value::Null;
    task["run_started_at"] = json!(now());
    if reopen {
        task["no_yield_baseline_seconds"] = json!(task["active_seconds"].as_i64().unwrap_or(0));
    }
}

fn control_repair_reconciled_steps(task: &mut Value) -> bool {
    let mut repaired = false;
    if let Some(steps) = task["steps"].as_array_mut() {
        for step in steps.iter_mut() {
            if step["status"].as_str() == Some("reconciled") {
                let user_paused = step["user_paused"].as_bool().unwrap_or(false);
                step["status"] = json!(if user_paused { "paused" } else { "pending" });
                repaired = true;
            }
        }
    }
    repaired
}

fn control_step_detach_dependencies(task: &mut Value, retired_id: &str) {
    if let Some(steps) = task["steps"].as_array_mut() {
        for step in steps.iter_mut() {
            if step["status"].as_str() != Some("pending") {
                continue;
            }
            if step["id"].as_str() == Some(retired_id) {
                continue;
            }
            let mut filtered = Vec::new();
            let mut changed = false;
            for dependency in step_dependencies(step) {
                if dependency == retired_id {
                    changed = true;
                } else {
                    filtered.push(json!(dependency));
                }
            }
            if changed {
                step["depends_on"] = json!(filtered);
            }
        }
    }
}

fn step_direction_key(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn valid_step_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.contains(['/', '\\'])
        && !id
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

fn unique_step_id(task: &Value, prefix: &str) -> String {
    let step_count = task["steps"]
        .as_array()
        .map(Vec::len)
        .unwrap_or_default()
        + 1;
    let mut identifier = format!("{prefix}-{step_count}");
    while step_by_id(task, &identifier).is_some() {
        identifier = format!("{prefix}-{step_count}-{}", uuid::Uuid::new_v4().simple());
    }
    identifier
}

fn prepare_assessment_step(
    task: &Value,
    mut step: Value,
    id_prefix: &str,
    reject_duplicate_direction: bool,
) -> Result<Value, ApiError> {
    if !step.is_object() {
        return Err(ApiError::BadRequest("step must be a JSON object".into()));
    }
    let mut identifier = step["id"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if identifier.is_empty() {
        identifier = unique_step_id(task, id_prefix);
    }
    if !valid_step_id(&identifier) {
        return Err(ApiError::BadRequest(
            "step id must be 1..64 characters without whitespace, slashes, or control characters"
                .into(),
        ));
    }
    if step_by_id(task, &identifier).is_some() {
        return Err(ApiError::Conflict(format!(
            "duplicate step ID: {identifier}"
        )));
    }
    let title = step["title"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if title.is_empty() || title.chars().count() > 600 {
        return Err(ApiError::BadRequest(
            "step title is required and must not exceed 600 characters".into(),
        ));
    }
    let instruction = step["instruction"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if instruction.is_empty() || instruction.chars().count() > 16_000 {
        return Err(ApiError::BadRequest(
            "step instruction is required and must not exceed 16000 characters".into(),
        ));
    }
    if reject_duplicate_direction {
        let direction_key = step_direction_key(&instruction);
        let duplicated = task["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|existing| {
                !(existing["attempts"].as_i64().unwrap_or_default() == 0
                    && existing["status"].as_str() == Some("retired"))
            })
            .filter_map(|existing| existing["instruction"].as_str())
            .any(|existing| step_direction_key(existing) == direction_key);
        if duplicated {
            return Err(ApiError::Conflict(
                "repeated direction; use a different approach or request an explicit retry".into(),
            ));
        }
    }
    let priority = step["priority"].as_i64().unwrap_or(100);
    if !(0..=1000).contains(&priority) {
        return Err(ApiError::BadRequest(
            "priority must be between 0 and 1000".into(),
        ));
    }
    let mut dependencies = Vec::new();
    for dependency in step["depends_on"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let dependency = dependency.trim();
        if dependency.is_empty() || dependencies.iter().any(|value| value == dependency) {
            continue;
        }
        if dependency == identifier {
            return Err(ApiError::BadRequest(
                "cyclic step dependencies are not allowed".into(),
            ));
        }
        let Some(parent) = step_by_id(task, dependency) else {
            return Err(ApiError::BadRequest(format!(
                "missing step dependency: {dependency}"
            )));
        };
        if parent["status"].as_str() == Some("retired") {
            return Err(ApiError::Conflict(format!(
                "step {identifier} cannot depend on retired step {dependency}"
            )));
        }
        dependencies.push(dependency.to_owned());
    }
    if dependencies.len() > 16 {
        return Err(ApiError::BadRequest(
            "a step may declare at most 16 dependencies".into(),
        ));
    }
    step["id"] = json!(identifier);
    step["title"] = json!(title);
    step["instruction"] = json!(instruction);
    step["depends_on"] = json!(dependencies);
    step["priority"] = json!(priority);
    step["status"] = json!("pending");
    step["summary"] = json!("");
    step["conversation_id"] = json!("");
    step["conversations"] = json!([]);
    step["attempts"] = json!(0);
    step["evidence"] = json!([]);
    step["last_progress"] = json!("");
    step["stalled_segments"] = json!(0);
    step["user_paused"] = json!(false);
    step["guidance"] = json!([]);
    Ok(step)
}

pub async fn control(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((id, raw_action)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut action = canonic_control_action(&raw_action);
    let (mut task, _) = assessment_row(&state, &authenticated, &id).await?;
    if matches!(
        action.as_str(),
        "start" | "continue_stopped" | "reopen" | "resolve_deadlock"
    ) && !authenticated.0.has_permission("agent:execute")
    {
        return Err(ApiError::Forbidden(
            "missing permission: agent:execute".into(),
        ));
    }
    let revision = payload
        .get("revision")
        .and_then(Value::as_i64)
        .ok_or_else(|| ApiError::BadRequest("revision is required".into()))?;
    let current_revision = task["revision"].as_i64().unwrap_or_default();
    if revision != current_revision {
        return Err(ApiError::Conflict(
            "deep assessment revision changed".into(),
        ));
    }
    let current_status = task["status"].as_str().unwrap_or("draft").to_owned();
    let archived = task["archived"].as_bool().unwrap_or(false);
    if archived && action != "restore" {
        return Err(ApiError::Conflict(
            "archived assessment must be restored before control".into(),
        ));
    }
    if action == "budget" {
        return Err(ApiError::Conflict(
            "深度测评已改为持续执行，不再设置任务预算".into(),
        ));
    }
    let step_id = payload
        .get("step_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let message = task_message_arg(&payload);
    let mut reconciled = payload
        .get("reconciled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cleanup_confirmed = payload
        .get("cleanup_confirmed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if action == "retry"
        && (reconciled || cleanup_confirmed)
        && let Some(step) = step_by_id(&task, &step_id)
    {
        match step["status"].as_str().unwrap_or_default() {
            "uncertain" if reconciled => action = "reconcile".to_owned(),
            "cleanup_unconfirmed" => {
                action = "reconcile".to_owned();
                reconciled = reconciled || cleanup_confirmed;
            }
            _ => {}
        }
    }
    let automatic_pending = is_automatic_assessment_status(&current_status);
    let executor_id = task["executor_id"].as_str().unwrap_or_default();
    if matches!(
        action.as_str(),
        "guidance" | "intent_resume" | "intent_unblock" | "intent_retire" | "intent_guidance"
    ) && automatic_pending
        && !executor_id.is_empty()
        && executor_id != authenticated.0.user.id
    {
        return Err(ApiError::Forbidden(
            "请先暂停测评，再以当前账号继续后操作意图".into(),
        ));
    }
    let mut start_worker = false;
    let mut signal_worker: Option<String> = None;
    let mut start_error = String::new();
    let mut response_extra = json!({});
    let mut selected_step: Option<Value> = None;
    let mut event_kind = action.clone();

    match action.as_str() {
        "start" => {
            ensure_assessment_can_run(&task)?;
            crate::engagement_lab::ensure_project_cost_budget(
                state.db.pool(),
                task["project_id"].as_str().unwrap_or_default(),
            )
            .await?;
            if is_active_assessment_status(&current_status)
                || is_closed_assessment_status(&current_status)
                || is_stopped_assessment_status(&current_status)
            {
                return Err(ApiError::Conflict(
                    "assessment status does not allow start".into(),
                ));
            }
            if !task_pending_question(&task).is_empty() {
                return Err(ApiError::Conflict(
                    "answer the pending question before continuing".into(),
                ));
            }
            if task["steps"].as_array().into_iter().flatten().any(|step| {
                matches!(
                    step["status"].as_str().unwrap_or(""),
                    "uncertain" | "cleanup_unconfirmed"
                )
            }) {
                return Err(ApiError::Conflict(
                    "review uncertain executions before starting".into(),
                ));
            }
            if control_repair_reconciled_steps(&mut task) {
                task["summary"] = json!("已核对已结束的工具回执，正从原会话继续。");
            }
            control_mark_running(&mut task, &authenticated.0.user.id, false);
            start_worker = true;
            event_kind = "started".to_owned();
        }
        "continue_stopped" => {
            ensure_assessment_can_run(&task)?;
            crate::engagement_lab::ensure_project_cost_budget(
                state.db.pool(),
                task["project_id"].as_str().unwrap_or_default(),
            )
            .await?;
            if !is_stopped_assessment_status(&current_status) {
                return Err(ApiError::Conflict(
                    "only stopped assessments can be continued".into(),
                ));
            }
            control_repair_reconciled_steps(&mut task);
            if !task_pending_question(&task).is_empty() {
                task["status"] = json!("waiting_input");
                task["executor_id"] = json!(authenticated.0.user.id);
                start_error = format!("测评已恢复，待答复：{}", task_pending_question(&task));
            } else if task["steps"].as_array().into_iter().flatten().any(|step| {
                matches!(
                    step["status"].as_str().unwrap_or(""),
                    "uncertain" | "cleanup_unconfirmed"
                )
            }) {
                return Err(ApiError::Conflict(
                    "review uncertain executions before starting".into(),
                ));
            } else {
                control_mark_running(&mut task, &authenticated.0.user.id, true);
                start_worker = true;
            }
            event_kind = "reopened".to_owned();
        }
        "reopen" => {
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("assessment is active".into()));
            }
            if !matches!(
                current_status.as_str(),
                "completed"
                    | "cancelled"
                    | "stopped_no_yield"
                    | "paused"
                    | "blocked"
                    | "waiting_progress"
            ) {
                return Err(ApiError::Conflict(
                    "assessment status does not allow reopen".into(),
                ));
            }
            let append_objective = payload
                .get("append_objective")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let append_criteria = payload
                .get("append_criteria")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let new_step = payload
                .get("new_step")
                .filter(|value| value.is_object())
                .cloned();
            let has_addition = !append_objective.is_empty()
                || !append_criteria.is_empty()
                || !message.is_empty()
                || new_step.is_some();
            if current_status == "completed" && !has_addition {
                return Err(ApiError::Conflict(
                    "reopening a completed assessment requires new objective, criteria, guidance or intent".into(),
                ));
            }
            let objective = task["objective"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            let criteria = task["criteria"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            let inherited_single =
                task["acceptance_mode"].as_str() != Some("per_item") && criteria == objective;
            if !append_objective.is_empty() {
                let updated_objective = format!("{objective}\n{append_objective}");
                task["objective"] = json!(updated_objective);
                if inherited_single && append_criteria.is_empty() {
                    task["criteria"] = json!(updated_objective);
                }
            }
            if !append_criteria.is_empty() {
                let current_criteria = task["criteria"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                task["criteria"] = json!(format!("{current_criteria}\n{append_criteria}"));
                task["acceptance_mode"] = json!("per_item");
            }
            if !message.is_empty() {
                if message.chars().count() > 8000 {
                    return Err(ApiError::BadRequest("message is too large".into()));
                }
                let mut guidance = task["guidance"].as_array().cloned().unwrap_or_default();
                guidance.push(json!(message));
                task["guidance"] = json!(guidance);
            }
            if let Some(mut new_step_value) = new_step {
                let mut steps = task["steps"].as_array().cloned().unwrap_or_default();
                new_step_value = prepare_assessment_step(&task, new_step_value, "reopen", true)?;
                steps.push(new_step_value);
                task["steps"] = json!(steps);
            }
            let outside = task_out_of_scope(&task, &[]);
            if !outside.is_empty() {
                return Err(ApiError::BadRequest(format!(
                    "追加目标包含授权范围外目标：{}，已拦截；请先更新授权范围并重新确认",
                    outside.join("、")
                )));
            }
            task["run_started_at"] = Value::Null;
            task["no_yield_baseline_seconds"] = json!(task["active_seconds"].as_i64().unwrap_or(0));
            task["status"] = json!("paused");
            task["summary"] = json!("已重开并合并补充目标，准备继续探索。");
            task["restart_pending"] = json!(false);
            task["next_wake"] = Value::Null;
            task["executor_id"] = json!(authenticated.0.user.id);
            let auto_start = payload
                .get("auto_start")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if auto_start {
                if !task_pending_question(&task).is_empty() {
                    start_error = format!(
                        "answer the pending question before continuing: {}",
                        task_pending_question(&task)
                    );
                } else if task["steps"].as_array().into_iter().flatten().any(|step| {
                    matches!(
                        step["status"].as_str().unwrap_or(""),
                        "uncertain" | "cleanup_unconfirmed"
                    )
                }) {
                    start_error = "review uncertain executions before continuing".to_owned();
                } else if let Err(error) = ensure_assessment_can_run(&task) {
                    start_error = error.to_string();
                } else {
                    control_mark_running(&mut task, &authenticated.0.user.id, true);
                    start_worker = true;
                }
            }
            event_kind = "reopened".to_owned();
        }
        "restore" => {
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("assessment is active".into()));
            }
            if !archived {
                return Err(ApiError::Conflict("assessment is not archivided".into()));
            }
            task["archived"] = json!(false);
            task["archived_at"] = Value::Null;
            event_kind = "restored".to_owned();
        }
        "archive" => {
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("assessment is active".into()));
            }
            if archived {
                return Err(ApiError::Conflict(
                    "assessment is already archivided".into(),
                ));
            }
            task["archived"] = json!(true);
            task["archived_at"] = json!(now());
            event_kind = "archived".to_owned();
        }
        "pause" => {
            if matches!(
                current_status.as_str(),
                "completed" | "cancelled" | "cancelling"
            ) {
                return Err(ApiError::Conflict(
                    "assessment status does not allow pause".into(),
                ));
            }
            if current_status == "running"
                || current_status == "pausing"
                || current_status == "recovering"
            {
                task["status"] = json!("pausing");
            } else {
                task["status"] = json!("paused");
            }
            accumulate_active_seconds(&mut task);
            task["restart_pending"] = json!(false);
            task["next_wake"] = Value::Null;
            signal_worker = Some("pause".to_owned());
            event_kind = "stop_requested".to_owned();
        }
        "cancel" => {
            if matches!(current_status.as_str(), "completed" | "cancelled") {
                return Err(ApiError::Conflict(
                    "assessment status does not allow cancel".into(),
                ));
            }
            if is_active_assessment_status(&current_status) {
                task["status"] = json!("cancelling");
            } else {
                task["status"] = json!("cancelled");
            }
            accumulate_active_seconds(&mut task);
            task["restart_pending"] = json!(false);
            task["next_wake"] = Value::Null;
            signal_worker = Some("cancel".to_owned());
            event_kind = "stop_requested".to_owned();
        }
        "guidance" | "answer" => {
            if matches!(current_status.as_str(), "completed" | "cancelled") {
                return Err(ApiError::Conflict("assessment is closed".into()));
            }
            if message.is_empty() {
                return Err(ApiError::BadRequest("message is required".into()));
            }
            if message.chars().count() > 8000 {
                return Err(ApiError::BadRequest("message is too large".into()));
            }
            if action == "answer" && task_pending_question(&task).is_empty() {
                return Err(ApiError::Conflict(
                    "assessment has no pending question".into(),
                ));
            }
            let outside = task_out_of_scope(&task, &[message.as_str()]);
            if !outside.is_empty() {
                return Err(ApiError::BadRequest(format!(
                    "补充方向包含授权范围外目标：{}，已拦截",
                    outside.join("、")
                )));
            }
            let mut guidance = task["guidance"].as_array().cloned().unwrap_or_default();
            guidance.push(json!(message));
            task["guidance"] = json!(guidance);
            task["summary"] = json!("收到补充方向，将在下一轮规划中使用。");
            if action == "answer" {
                task["question"] = json!("");
                task["status"] = json!("paused");
                if task["steps"].as_array().into_iter().flatten().any(|step| {
                    matches!(
                        step["status"].as_str().unwrap_or(""),
                        "uncertain" | "cleanup_unconfirmed"
                    )
                }) {
                    start_error = "review uncertain executions before continuing".to_owned();
                } else if !is_active_assessment_status(&current_status) {
                    match ensure_assessment_can_run(&task) {
                        Ok(()) => {
                            control_mark_running(&mut task, &authenticated.0.user.id, false);
                            start_worker = true;
                        }
                        Err(error) => {
                            task["status"] = json!("paused");
                            start_error = error.to_string();
                        }
                    }
                } else {
                    task["status"] = json!(current_status);
                }
            }
            event_kind = if action == "answer" {
                "answered".to_owned()
            } else {
                "guidance".to_owned()
            };
        }
        "runtime_config" => {
            if let Some(concurrency) = payload.get("concurrency").and_then(Value::as_i64) {
                task["concurrency"] = json!(concurrency.clamp(1, 16));
            }
            if let Some(model) = payload.get("model").and_then(Value::as_str).map(str::trim)
                && !model.is_empty()
            {
                task["model"] = json!(model);
            }
            if let Some(language) = payload
                .get("language")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                task["language"] = json!(language);
            }
            for key in [
                "noise_profile",
                "capability_policy",
                "no_yield_minutes",
                "no_yield_min_severity",
                "proxy_mode",
                "proxy_policy",
                "proxy_url",
                "max_rounds",
                "token_budget",
            ] {
                if let Some(value) = payload.get(key) {
                    task[key] = value.clone();
                }
            }
            if let Some(models) = payload.get("fallback_models") {
                let mut cleaned = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let current_model = task["model"].as_str().unwrap_or("").to_owned();
                for candidate in models
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    let candidate = candidate.trim();
                    if candidate.is_empty()
                        || candidate == current_model.as_str()
                        || seen.contains(candidate)
                    {
                        continue;
                    }
                    seen.insert(candidate.to_owned());
                    cleaned.push(json!(candidate));
                }
                task["fallback_models"] = json!(cleaned);
            }
            event_kind = "runtime_config".to_owned();
        }
        "add_intent" => {
            let title = payload
                .get("intent_title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("intent_title is required".into()))?;
            let instruction = payload
                .get("intent_instruction")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("intent_instruction is required".into()))?;
            if message.chars().count() > 8000 {
                return Err(ApiError::BadRequest("message is too large".into()));
            }
            let outside = task_out_of_scope(&task, &[title, instruction]);
            if !outside.is_empty() {
                return Err(ApiError::BadRequest(format!(
                    "新意图包含授权范围外目标：{}，已拦截",
                    outside.join("、")
                )));
            }
            let mut steps = task["steps"].as_array().cloned().unwrap_or_default();
            let priority = payload
                .get("priority")
                .and_then(Value::as_i64)
                .unwrap_or(50)
                .clamp(1, 1000);
            let step = prepare_assessment_step(
                &task,
                json!({
                "id": "",
                "title": title,
                "instruction": instruction,
                "priority": priority,
                "depends_on": [],
                "added_at": now(),
                }),
                "chat",
                false,
            )?;
            steps.push(step);
            task["steps"] = json!(steps);
            if !message.is_empty() {
                let mut guidance = task["guidance"].as_array().cloned().unwrap_or_default();
                guidance.push(json!(message));
                task["guidance"] = json!(guidance);
            }
            event_kind = "intent_added".to_owned();
        }
        "intent_pause" | "intent_resume" | "intent_priority" | "intent_guidance"
        | "intent_unblock" | "intent_retire" => {
            if step_id.is_empty() {
                return Err(ApiError::BadRequest("step_id is required".into()));
            }
            let Some(step) = step_by_id(&task, &step_id) else {
                return Err(ApiError::NotFound("unknown intent".into()));
            };
            let step_status = step["status"].as_str().unwrap_or("pending").to_owned();
            if matches!(step_status.as_str(), "completed" | "retired") {
                return Err(ApiError::Conflict("intent has already finished".into()));
            }
            match action.as_str() {
                "intent_pause" => {
                    if matches!(step_status.as_str(), "uncertain" | "cleanup_unconfirmed") {
                        return Err(ApiError::Conflict("请先核对原执行结果".into()));
                    }
                    let next = if matches!(step_status.as_str(), "running" | "pausing") {
                        "pausing"
                    } else {
                        "paused"
                    };
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        target["user_paused"] = json!(true);
                        target["status"] = json!(next);
                    }
                    event_kind = "intent_pause".to_owned();
                }
                "intent_resume" => {
                    if step_status != "paused" {
                        return Err(ApiError::Conflict("请等待此意图暂停完成后再继续".into()));
                    }
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        target["user_paused"] = json!(false);
                        target["status"] = json!("pending");
                    }
                    event_kind = "intent_resume".to_owned();
                }
                "intent_priority" => {
                    let priority = payload
                        .get("priority")
                        .and_then(Value::as_i64)
                        .ok_or_else(|| ApiError::BadRequest("priority is required".into()))?;
                    if !(1..=1000).contains(&priority) {
                        return Err(ApiError::BadRequest(
                            "priority must be between 1 and 1000".into(),
                        ));
                    }
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        target["priority"] = json!(priority);
                    }
                    event_kind = "intent_priority".to_owned();
                }
                "intent_guidance" => {
                    if message.is_empty() {
                        return Err(ApiError::BadRequest("message is required".into()));
                    }
                    if message.chars().count() > 8000 {
                        return Err(ApiError::BadRequest("message is too large".into()));
                    }
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        let mut guidance =
                            target["guidance"].as_array().cloned().unwrap_or_default();
                        guidance.push(json!(message));
                        target["guidance"] = json!(guidance);
                    }
                    event_kind = "intent_guidance".to_owned();
                }
                "intent_unblock" => {
                    if step_status != "pending" || step["user_paused"].as_bool().unwrap_or(false) {
                        return Err(ApiError::Conflict(
                            "仅未暂停的待执行意图可解除受阻前置".into(),
                        ));
                    }
                    let mut kept = Vec::new();
                    let mut removed = Vec::new();
                    for dependency in step_dependencies(&step) {
                        let dead = if let Some(parent) = step_by_id(&task, &dependency) {
                            is_directly_deadlocked_step_status(
                                parent["status"].as_str().unwrap_or(""),
                            )
                        } else {
                            true
                        };
                        if dead {
                            removed.push(json!(dependency));
                        } else {
                            kept.push(json!(dependency));
                        }
                    }
                    if removed.is_empty() {
                        let (_, deadlocked) = step_unmet_dependencies(&task, &step);
                        if deadlocked {
                            return Err(ApiError::Conflict(
                                "此意图受上游待执行意图连带阻塞，请先解除上游意图的前置阻塞或使用「一键解除阻塞」".into(),
                            ));
                        }
                        return Err(ApiError::Conflict(
                            "此意图没有受阻、失败或已撤下的直接前置依赖".into(),
                        ));
                    }
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        target["depends_on"] = json!(kept);
                    }
                    let removed_ids = removed
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    task["summary"] = json!(format!(
                        "已解除意图 {step_id} 的受阻前置依赖（{removed_ids}）。"
                    ));
                    event_kind = "intent_unblock".to_owned();
                }
                "intent_retire" => {
                    let user_paused = step["user_paused"].as_bool().unwrap_or(false);
                    if user_paused
                        || !matches!(
                            step_status.as_str(),
                            "blocked" | "failed" | "interrupted" | "pending"
                        )
                    {
                        return Err(ApiError::Conflict("当前意图状态不支持直接撤下".into()));
                    }
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        target["status"] = json!("retired");
                    }
                    control_step_detach_dependencies(&mut task, &step_id);
                    event_kind = "intent_retire".to_owned();
                    response_extra["retired"] = json!(step_id);
                }
                _ => {}
            }
            selected_step = step_by_id(&task, &step_id);
        }
        "retry" | "reconcile" => {
            if step_id.is_empty() {
                return Err(ApiError::BadRequest("step_id is required".into()));
            }
            if action == "reconcile" && is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("assessment is active".into()));
            }
            if action == "retry" && is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("assessment is active".into()));
            }
            let Some(step) = step_by_id(&task, &step_id) else {
                return Err(ApiError::NotFound("unknown step".into()));
            };
            let step_status = step["status"].as_str().unwrap_or("pending").to_owned();
            let closed = is_closed_assessment_status(&current_status);
            if action == "reconcile" {
                if !reconciled {
                    return Err(ApiError::Conflict(
                        "请明确确认已核对调用结果及执行资源状态".into(),
                    ));
                }
                if step_status == "reconciled" {
                    selected_step = Some(step);
                    event_kind = "reconciled".to_owned();
                } else {
                    if !matches!(step_status.as_str(), "uncertain" | "cleanup_unconfirmed") {
                        return Err(ApiError::Conflict("step is not awaiting review".into()));
                    }
                    sqlx::query(
                        "UPDATE deep_assessment_calls SET status = 'reconciled' WHERE task_id = ? AND step_id = ? AND status IN ('running','uncertain')",
                    )
                    .bind(&id)
                    .bind(&step_id)
                    .execute(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
                    let user_paused = step["user_paused"].as_bool().unwrap_or(false);
                    let next_step = if closed {
                        "reconciled"
                    } else if user_paused {
                        "paused"
                    } else {
                        "pending"
                    };
                    if let Some(target) = task_step_mut(&mut task, &step_id) {
                        target["status"] = json!(next_step);
                    }
                    if !closed {
                        if !task_pending_question(&task).is_empty() {
                            task["status"] = json!("waiting_input");
                        } else if task_has_uncertain_steps(&task, &step_id) {
                            task["status"] = json!("needs_review");
                            task["summary"] = json!("仍有步骤的执行结果待核对，请继续查看回执。");
                        } else {
                            task["status"] = json!("paused");
                            task["summary"] =
                                json!("待核对步骤已处理，原会话和证据保留；任务尚未开始。");
                        }
                    }
                    task["restart_pending"] = json!(false);
                    task["next_wake"] = Value::Null;
                    event_kind = "reconciled".to_owned();
                    selected_step = step_by_id(&task, &step_id);
                }
            } else {
                if closed {
                    return Err(ApiError::Conflict(
                        "completed or cancelled assessments cannot retry steps".into(),
                    ));
                }
                if !matches!(
                    step_status.as_str(),
                    "failed" | "blocked" | "interrupted" | "uncertain" | "cleanup_unconfirmed"
                ) {
                    return Err(ApiError::Conflict(
                        "step status does not allow retry".into(),
                    ));
                }
                if matches!(step_status.as_str(), "uncertain" | "cleanup_unconfirmed")
                    && !reconciled
                {
                    return Err(ApiError::Conflict(
                        "review the uncertain execution before retrying".into(),
                    ));
                }
                sqlx::query(
                    "UPDATE deep_assessment_calls SET status = 'reconciled' WHERE task_id = ? AND step_id = ? AND status IN ('running','uncertain')",
                )
                .bind(&id)
                .bind(&step_id)
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                let user_paused = step["user_paused"].as_bool().unwrap_or(false);
                if let Some(target) = task_step_mut(&mut task, &step_id) {
                    target["status"] = json!(if user_paused { "paused" } else { "pending" });
                    target["summary"] = json!("");
                    target["error"] = json!("");
                }
                if !task_pending_question(&task).is_empty() {
                    task["status"] = json!("waiting_input");
                } else if task_has_uncertain_steps(&task, &step_id) {
                    task["status"] = json!("needs_review");
                    task["summary"] = json!("仍有步骤的执行结果待核对，请继续查看回执。");
                } else {
                    task["status"] = json!("paused");
                    task["summary"] = json!("步骤已重新排队，保留原会话；等待手动开始。");
                }
                task["restart_pending"] = json!(false);
                task["next_wake"] = Value::Null;
                event_kind = "retry".to_owned();
                selected_step = step_by_id(&task, &step_id);
            }
        }
        "resolve_deadlock" => {
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("assessment is active".into()));
            }
            if matches!(current_status.as_str(), "completed" | "cancelled") {
                return Err(ApiError::Conflict(
                    "assessment status does not allow deadlock resolution".into(),
                ));
            }
            let mut rebind = Vec::new();
            let mut retired = Vec::new();
            let mut steps = task["steps"].as_array().cloned().unwrap_or_default();
            for step in steps.iter_mut() {
                let step_status = step["status"].as_str().unwrap_or("");
                if !step["user_paused"].as_bool().unwrap_or(false)
                    && matches!(step_status, "blocked" | "failed" | "interrupted")
                {
                    step["status"] = json!("retired");
                    if let Some(step_ident) = step["id"].as_str() {
                        retired.push(json!(step_ident.to_owned()));
                    }
                }
            }
            let retired_status = json!(steps.clone());
            let mut status_task = task.clone();
            status_task["steps"] = retired_status;
            for step in steps.iter_mut() {
                if step["status"].as_str() != Some("pending")
                    || step["user_paused"].as_bool().unwrap_or(false)
                {
                    continue;
                }
                let dependencies = step_dependencies(step);
                if dependencies.is_empty() {
                    continue;
                }
                let mut kept = Vec::new();
                let mut changed = false;
                for dependency in dependencies {
                    let dead = if let Some(parent) = step_by_id(&status_task, &dependency) {
                        is_directly_deadlocked_step_status(parent["status"].as_str().unwrap_or(""))
                    } else {
                        true
                    };
                    if dead {
                        changed = true;
                    } else {
                        kept.push(json!(dependency));
                    }
                }
                if changed {
                    step["depends_on"] = json!(kept);
                    if let Some(step_ident) = step["id"].as_str() {
                        rebind.push(json!(step_ident.to_owned()));
                    }
                }
            }
            task["steps"] = json!(steps);
            if rebind.is_empty() && retired.is_empty() {
                return Err(ApiError::Conflict(
                    "当前没有可自动解除的前置死锁或受阻意图".into(),
                ));
            }
            let mut parts = Vec::new();
            if !rebind.is_empty() {
                parts.push(format!("已解除 {} 条待执行意图的受阻前置", rebind.len()));
            }
            if !retired.is_empty() {
                parts.push(format!(
                    "已撤下 {} 条受阻/失败意图（既有证据与回执保留）",
                    retired.len()
                ));
            }
            task["summary"] = json!(format!("{}。", parts.join("；")));
            task["executor_id"] = json!(authenticated.0.user.id);
            response_extra["rebound"] = json!(rebind);
            response_extra["retired"] = json!(retired);
            let auto_start = payload
                .get("auto_start")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let can_resume = task_pending_question(&task).is_empty()
                && current_status != "needs_review"
                && !task_has_uncertain_steps(&task, "");
            if auto_start && can_resume && ensure_assessment_can_run(&task).is_ok() {
                if is_stopped_assessment_status(&current_status) {
                    control_mark_running(&mut task, &authenticated.0.user.id, true);
                    start_worker = true;
                } else if !is_active_assessment_status(&current_status)
                    && !is_closed_assessment_status(&current_status)
                {
                    control_mark_running(&mut task, &authenticated.0.user.id, false);
                    start_worker = true;
                }
            }
            event_kind = "intent_unblocked".to_owned();
        }
        "scope_discipline" => {
            if !authenticated.0.has_permission("assessments:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:write".into(),
                ));
            }
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict(
                    "测评运行中不能变更授权范围，请先暂停".into(),
                ));
            }
            let discipline = apply_discipline_payload(
                &mut task,
                &payload,
                &discipline_actor(&authenticated),
            )?;
            if discipline.authorized_targets.is_empty() {
                return Err(ApiError::BadRequest(
                    "授权范围不能为空：请填写授权目标清单".into(),
                ));
            }
            let outside = task_out_of_scope(&task, &[]);
            if !outside.is_empty() {
                return Err(ApiError::BadRequest(format!(
                    "既有目标/意图包含新授权范围外目标：{}，请先调整目标或扩大授权范围",
                    outside.join("、")
                )));
            }
            if current_status == "completed" && !discipline.missing_acceptance().is_empty() {
                task["status"] = json!("paused");
                task["summary"] = json!("验收条目被取消达成，已退回未完成。");
            }
            event_kind = "scope_discipline".to_owned();
        }
        "acceptance_items" => {
            if !authenticated.0.has_permission("assessments:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:write".into(),
                ));
            }
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict(
                    "测评运行中不能修改验收条目，请先暂停".into(),
                ));
            }
            let raw = payload
                .get("acceptance_items")
                .ok_or_else(|| ApiError::BadRequest("acceptance_items is required".into()))?;
            let incoming = crate::scope_guard::parse_acceptance_items(raw)
                .map_err(ApiError::BadRequest)?;
            if incoming.is_empty() {
                return Err(ApiError::BadRequest(
                    "目标验收标准不能为空：请至少保留一条可核验条目".into(),
                ));
            }
            let mut discipline = discipline_from_task(&task);
            discipline.acceptance_items = crate::scope_guard::merge_acceptance_items(
                &discipline.acceptance_items,
                incoming,
                &discipline_actor(&authenticated),
                &now(),
            )
            .map_err(ApiError::BadRequest)?;
            store_discipline(&mut task, &discipline);
            if current_status == "completed" && !discipline.missing_acceptance().is_empty() {
                task["status"] = json!("paused");
                task["summary"] = json!("验收条目被取消达成，已退回未完成。");
            }
            event_kind = "acceptance_items".to_owned();
        }
        "complete" => {
            if !authenticated.0.has_permission("assessments:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:write".into(),
                ));
            }
            if is_active_assessment_status(&current_status) {
                return Err(ApiError::Conflict("测评运行中不能标记完成".into()));
            }
            if current_status == "cancelled" {
                return Err(ApiError::Conflict("已取消的测评不能标记完成".into()));
            }
            // BE-016/R3: 手动完成与 worker 同闸门（授权、证据映射、风险覆盖），
            // 验收拦截用 422 而非 409，避免前端误判版本冲突。
            if !discipline_from_task(&task).authorization_valid() {
                return Err(ApiError::UnprocessableEntity(
                    "授权未确认或范围已变更，不能标记完成，请重新确认授权".into(),
                ));
            }
            let open_steps = task["steps"]
                .as_array()
                .map(|steps| {
                    steps
                        .iter()
                        .filter(|step| {
                            matches!(
                                step["status"].as_str().unwrap_or_default(),
                                "pending" | "running" | "failed" | "blocked" | "uncertain"
                            )
                        })
                        .count()
                })
                .unwrap_or(0);
            if open_steps > 0 {
                return Err(ApiError::UnprocessableEntity(format!(
                    "仍有 {open_steps} 个步骤未完成/失败/阻塞，不能标记完成"
                )));
            }
            if let Some(reason) =
                crate::deep_assessment_runtime::acceptance_blocking_reason(&state, &id, &task)
                    .await?
            {
                return Err(ApiError::UnprocessableEntity(reason));
            }
            task["status"] = json!("completed");
            task["summary"] = json!("验收条目已全部达成，测评标记完成。");
            task["restart_pending"] = json!(false);
            task["next_wake"] = Value::Null;
            event_kind = "completed".to_owned();
        }
        other => {
            return Err(ApiError::BadRequest(format!(
                "unsupported deep assessment control action: {other}"
            )));
        }
    }

    task["revision"] = json!(current_revision + 1);
    task["updated_at"] = json!(now());
    persist_assessment_control(&state, &id, current_revision, &task).await?;
    add_event(
        &state,
        &id,
        &step_id,
        &event_kind,
        &format!("control action: {action}"),
    )
    .await?;
    if start_worker {
        crate::deep_assessment_runtime::spawn_worker(state.clone(), id.clone());
    } else if let Some(signal) = signal_worker {
        crate::deep_assessment_runtime::signal_worker(&state, &id, &signal);
    }
    let mut response = json!({
        "task": task,
        "stall": task_stall_diagnostic(&task),
        "action": action,
    });
    if let Some(step) = selected_step {
        response["step"] = step;
    }
    if !start_error.is_empty() {
        response["start_error"] = json!(start_error);
    }
    if let Some(value) = response_extra.get("rebound") {
        response["rebound"] = value.clone();
    }
    if let Some(value) = response_extra.get("retired") {
        response["retired"] = value.clone();
    }
    Ok(Json(response))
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
                ..Default::default()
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
    add_event(
        &state,
        &id,
        "question",
        "question_answered",
        &response.assistant_message.content,
    )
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
    let offset = query.offset.max(0);
    let limit = if query.limit > 0 && query.limit <= 200 {
        query.limit
    } else {
        50
    };
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deep_assessment_calls WHERE task_id = ? AND (? = '' OR step_id = ?)",
    )
    .bind(&id)
    .bind(&query.step_id)
    .bind(&query.step_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let rows = sqlx::query(
        "SELECT id, step_id, tool, arguments, status, execution_id, result, updated_at FROM deep_assessment_calls WHERE task_id = ? AND (? = '' OR step_id = ?) ORDER BY updated_at DESC, id LIMIT ? OFFSET ?",
    )
    .bind(&id)
    .bind(&query.step_id)
    .bind(&query.step_id)
    .bind(limit + 1)
    .bind(offset)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let has_more = rows.len() as i64 > limit;
    let receipts = rows
        .into_iter()
        .take(limit as usize)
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
    let next_offset = offset + receipts.len() as i64;
    Ok(Json(json!({
        "receipts": receipts,
        "total": total,
        "next_offset": next_offset,
        "has_more": has_more,
    })))
}

pub async fn assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let discipline = discipline_from_task(&task);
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
                return Err(ApiError::Forbidden(
                    "asset is outside the caller scope".into(),
                ));
            }
            if !discipline.authorized_targets.is_empty() {
                let row = sqlx::query(
                    "SELECT host, ip, port, domain, protocol FROM assets WHERE id = ?",
                )
                .bind(asset_id)
                .fetch_optional(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                if let Some(row) = row {
                    let host: String = row.get("host");
                    let ip: String = row.get("ip");
                    let domain: String = row.get("domain");
                    let port: i64 = row.get("port");
                    let protocol: String = row.get("protocol");
                    let base = [host.as_str(), domain.as_str(), ip.as_str()]
                        .into_iter()
                        .find(|value| !value.trim().is_empty())
                        .unwrap_or_default()
                        .trim()
                        .to_owned();
                    if !base.is_empty() {
                        let candidate = if base.contains("://") {
                            base.clone()
                        } else if (protocol == "http" || protocol == "https") && port > 0 {
                            format!("{protocol}://{base}:{port}")
                        } else if port > 0 {
                            format!("{base}:{port}")
                        } else {
                            base.clone()
                        };
                        if !crate::scope_guard::target_in_scope(
                            &candidate,
                            &discipline.authorized_targets,
                        ) {
                            return Err(ApiError::BadRequest(format!(
                                "资产目标不在授权范围内：{candidate}，已拦截加入"
                            )));
                        }
                    }
                }
            }
            sqlx::query(
                "INSERT OR IGNORE INTO deep_assessment_assets (task_id, asset_id) VALUES (?, ?)",
            )
            .bind(&id)
            .bind(asset_id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
        if payload.get("replace").and_then(Value::as_bool) == Some(true) {
            let kept = asset_ids
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            let current =
                sqlx::query("SELECT asset_id FROM deep_assessment_assets WHERE task_id = ?")
                    .bind(&id)
                    .fetch_all(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
            for row in current {
                let asset_id: String = row.get("asset_id");
                if !kept.contains(&asset_id.as_str()) {
                    sqlx::query(
                        "DELETE FROM deep_assessment_assets WHERE task_id = ? AND asset_id = ?",
                    )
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
    surface_items_impl(
        state,
        authenticated,
        id,
        None,
        axum::http::Method::GET,
        json!({}),
    )
    .await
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
    let kind = payload
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("other");
    if !["cloud_access_key", "credential", "api_token", "other"].contains(&kind) {
        return Err(ApiError::BadRequest("invalid surface item kind".into()));
    }
    let summary = payload
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("summary is required".into()))?;
    let fact_id = payload
        .get("fact_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    if let Some(fact_id) = fact_id {
        let valid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM deep_assessment_facts WHERE id = ? AND task_id = ?",
        )
        .bind(fact_id)
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if valid == 0 {
            return Err(ApiError::BadRequest(
                "fact does not belong to assessment".into(),
            ));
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
        (Some(secret), _) => crate::secrets::encrypt_for_state(&state, secret)?,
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
                format!(
                    "****{}",
                    chars[chars.len() - 4..].iter().collect::<String>()
                )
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

fn clip_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn step_graph_id(step_id: &str) -> String {
    format!("step:{step_id}")
}

fn assessment_string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.as_str().map(str::to_owned).or_else(|| {
                item.get("id")
                    .or_else(|| item.get("receipt_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn graph_upsert_node(
    state: &AppState,
    task_id: &str,
    id: &str,
    step_id: &str,
    kind: &str,
    node_state: &str,
    title: &str,
    body: &str,
    source: &Value,
    round: i64,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO deep_assessment_nodes (task_id, id, step_id, kind, state, title, body, source, updated_round, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(task_id, id) DO UPDATE SET step_id = excluded.step_id, kind = excluded.kind, state = excluded.state, title = excluded.title, body = excluded.body, source = excluded.source, updated_round = excluded.updated_round, updated_at = excluded.updated_at",
    )
    .bind(task_id)
    .bind(id)
    .bind(step_id)
    .bind(kind)
    .bind(node_state)
    .bind(title)
    .bind(body)
    .bind(source.to_string())
    .bind(round)
    .bind(now())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

async fn graph_upsert_edge(
    state: &AppState,
    task_id: &str,
    source: &str,
    target: &str,
    relation: &str,
) -> Result<(), ApiError> {
    if source == target {
        return Ok(());
    }
    sqlx::query(
        "INSERT OR IGNORE INTO deep_assessment_edges (task_id, source_id, target_id, relation) VALUES (?, ?, ?, ?)",
    )
    .bind(task_id)
    .bind(source)
    .bind(target)
    .bind(relation)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

async fn prepare_graph(state: &AppState, id: &str, task: &Value) -> Result<(), ApiError> {
    let round = task["rounds"].as_i64().unwrap_or(0);
    let goal_body = format!(
        "{}\n{}\n{}",
        task["objective"].as_str().unwrap_or_default(),
        task["scope"].as_str().unwrap_or_default(),
        task["criteria"].as_str().unwrap_or_default()
    );
    graph_upsert_node(
        state,
        id,
        "goal",
        "",
        "goal",
        task["status"].as_str().unwrap_or("draft"),
        task["name"].as_str().unwrap_or("Assessment"),
        &goal_body,
        &json!({}),
        round,
    )
    .await?;
    if let Some(guidance) = task["guidance"].as_array() {
        for (index, item) in guidance.iter().enumerate() {
            let text = item
                .as_str()
                .or_else(|| item.get("text").and_then(Value::as_str))
                .unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            let node_id = format!("guidance:{index}");
            graph_upsert_node(
                state,
                id,
                &node_id,
                "",
                "guidance",
                "user",
                &clip_chars(text, 100),
                text,
                &json!({ "provenance": "authenticated_user", "index": index }),
                round,
            )
            .await?;
            graph_upsert_edge(state, id, "goal", &node_id, "guides").await?;
        }
    }
    for step in task["steps"].as_array().cloned().unwrap_or_default() {
        let step_id = step["id"].as_str().unwrap_or_default().to_owned();
        if step_id.is_empty() {
            continue;
        }
        let node_id = step_graph_id(&step_id);
        let title = step["title"].as_str().unwrap_or(&step_id).to_owned();
        let summary = step["summary"].as_str().unwrap_or_default();
        let instruction = step["instruction"].as_str().unwrap_or_default();
        let body = format!("{summary}\n\n{instruction}");
        let source = json!({
            "conversation_id": step["conversation_id"],
            "evidence": step["evidence"],
            "depends_on": step["depends_on"],
            "asset_ids": step["asset_ids"],
            "priority": step["priority"],
            "user_paused": step["user_paused"],
        });
        graph_upsert_node(
            state,
            id,
            &node_id,
            &step_id,
            "step",
            step["status"].as_str().unwrap_or("pending"),
            &title,
            &body,
            &source,
            round,
        )
        .await?;
        if step["status"].as_str().unwrap_or_default() == "pending" {
            sqlx::query(
                "DELETE FROM deep_assessment_edges WHERE task_id = ? AND target_id = ? AND relation IN ('depends_on', 'plans')",
            )
            .bind(id)
            .bind(&node_id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
        let dependencies = step_dependencies(&step);
        if dependencies.is_empty() {
            graph_upsert_edge(state, id, "goal", &node_id, "plans").await?;
        }
        for dependency in dependencies {
            graph_upsert_edge(
                state,
                id,
                &step_graph_id(&dependency),
                &node_id,
                "depends_on",
            )
            .await?;
        }
    }
    let call_rows = sqlx::query(
        "SELECT id, step_id, tool, status, result, execution_id, updated_at FROM deep_assessment_calls WHERE task_id = ? ORDER BY updated_at, id",
    )
    .bind(id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut call_refs: HashMap<String, String> = HashMap::new();
    for row in &call_rows {
        let call_id: String = row.get("id");
        let execution_id: String = row.get("execution_id");
        let step_id: String = row.get("step_id");
        let call_status: String = row.get("status");
        let call_tool: String = row.get("tool");
        let call_result: String = row.get("result");
        let node_id = format!("receipt:{call_id}");
        let source = json!({ "call_id": call_id, "execution_id": execution_id });
        graph_upsert_node(
            state,
            id,
            &node_id,
            &step_id,
            "receipt",
            &call_status,
            &call_tool,
            &call_result,
            &source,
            round,
        )
        .await?;
        if !step_id.is_empty() {
            graph_upsert_edge(state, id, &step_graph_id(&step_id), &node_id, "executes").await?;
        }
        call_refs.insert(call_id.clone(), call_id.clone());
        if !execution_id.is_empty() {
            call_refs.insert(execution_id, call_id);
        }
    }
    let fact_rows = sqlx::query(
        "SELECT id, step_id, confidence, summary, body, evidence_json FROM deep_assessment_facts WHERE task_id = ? ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    for row in fact_rows {
        let fact_id: String = row.get("id");
        let step_id: String = row.get("step_id");
        let node_id = format!("fact:{fact_id}");
        let confidence: String = row.get("confidence");
        let evidence: Value = serde_json::from_str(&row.get::<String, _>("evidence_json"))
            .unwrap_or_else(|_| json!([]));
        graph_upsert_node(
            state,
            id,
            &node_id,
            &step_id,
            "fact",
            &confidence,
            &row.get::<String, _>("summary"),
            &row.get::<String, _>("body"),
            &json!({ "fact_id": fact_id }),
            round,
        )
        .await?;
        if !step_id.is_empty() {
            graph_upsert_edge(state, id, &step_graph_id(&step_id), &node_id, "produces").await?;
        }
        for reference in assessment_string_list(&evidence) {
            if let Some(call_id) = call_refs.get(&reference) {
                graph_upsert_edge(
                    state,
                    id,
                    &node_id,
                    &format!("receipt:{call_id}"),
                    "backed_by",
                )
                .await?;
            }
        }
    }
    Ok(())
}

async fn graph_read_nodes(state: &AppState, task_id: &str) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, step_id, kind, state, title, substr(body, 1, 600) AS body, source, updated_round, updated_at FROM deep_assessment_nodes WHERE task_id = ? ORDER BY updated_at DESC, id",
    )
    .bind(task_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "step_id": row.get::<String, _>("step_id"),
                "kind": row.get::<String, _>("kind"),
                "state": row.get::<String, _>("state"),
                "title": row.get::<String, _>("title"),
                "body": row.get::<String, _>("body"),
                "source": serde_json::from_str::<Value>(&row.get::<String, _>("source")).unwrap_or_else(|_| json!({})),
                "updated_round": row.get::<i64, _>("updated_round"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect())
}

async fn graph_read_edges(state: &AppState, task_id: &str) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT source_id, target_id, relation FROM deep_assessment_edges WHERE task_id = ? ORDER BY source_id, target_id, relation",
    )
    .bind(task_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "source": row.get::<String, _>("source_id"),
                "target": row.get::<String, _>("target_id"),
                "relation": row.get::<String, _>("relation"),
            })
        })
        .collect())
}

fn graph_node_priority(node: &Value) -> i64 {
    match node["kind"].as_str().unwrap_or_default() {
        "finding" => 0,
        "guidance" => 1,
        "step" => match node["state"].as_str().unwrap_or_default() {
            "completed" | "retired" => 6,
            _ => 2,
        },
        "fact" => 3,
        "memory" => 4,
        "digest" => 5,
        "observation" => 7,
        _ => 8,
    }
}

pub async fn graph(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    prepare_graph(&state, &id, &task).await?;
    let mut nodes = graph_read_nodes(&state, &id).await?;
    let mut edges = graph_read_edges(&state, &id).await?;
    if !authenticated.0.has_permission("vulnerability:read") {
        nodes.retain(|node| node["kind"] != "finding");
    }
    let visible: HashSet<String> = nodes
        .iter()
        .filter_map(|node| node["id"].as_str().map(str::to_owned))
        .collect();
    edges.retain(|edge| {
        visible.contains(edge["source"].as_str().unwrap_or_default())
            && visible.contains(edge["target"].as_str().unwrap_or_default())
    });
    if query.view == "lineage" {
        for node in &mut nodes {
            node["body"] = json!("");
            node["source"] = json!({});
        }
        let total = nodes.len();
        return Ok(Json(json!({
            "view": "lineage",
            "nodes": nodes,
            "edges": edges,
            "total": total,
            "primary_count": total,
            "folded": 0,
            "boundary_total": 0,
            "boundary_more": 0,
            "details_hidden": 0,
            "next_offset": total,
            "has_more": false,
        })));
    }
    if !query.view.is_empty() && query.view != "full" && query.view != "summary" {
        return Err(ApiError::BadRequest("invalid graph view".into()));
    }
    if query.offset < 0 {
        return Err(ApiError::BadRequest("invalid offset".into()));
    }
    let limit = if query.limit < 1 || query.limit > 200 {
        80
    } else {
        query.limit
    };
    let by_id: HashMap<String, Value> = nodes
        .iter()
        .filter_map(|node| {
            node["id"]
                .as_str()
                .map(|id| (id.to_owned(), node.clone()))
        })
        .collect();
    let scope = if query.scope == "goal" {
        ""
    } else {
        query.scope.as_str()
    };
    let expanded_step = if scope.is_empty() {
        String::new()
    } else {
        let Some(scope_node) = by_id.get(scope) else {
            return Err(ApiError::NotFound("graph node not found".into()));
        };
        scope_node["step_id"].as_str().unwrap_or_default().to_owned()
    };
    let mut representative: HashMap<String, String> = HashMap::new();
    let mut details_hidden = 0_i64;
    for node in &nodes {
        let node_id = node["id"].as_str().unwrap_or_default().to_owned();
        let kind = node["kind"].as_str().unwrap_or_default();
        let mut target = node_id.clone();
        if query.view == "summary" && (kind == "receipt" || kind == "observation") {
            let step_id = node["step_id"].as_str().unwrap_or_default();
            let parent = step_graph_id(step_id);
            target = if by_id.contains_key(&parent) {
                parent
            } else {
                "goal".to_owned()
            };
            details_hidden += 1;
        }
        representative.insert(node_id, target);
    }
    let mut primary: Vec<Value> = Vec::new();
    for node in &nodes {
        let node_id = node["id"].as_str().unwrap_or_default();
        if node_id == "goal" {
            continue;
        }
        if representative
            .get(node_id)
            .map(String::as_str)
            .unwrap_or(node_id)
            != node_id
        {
            continue;
        }
        let in_scope = scope.is_empty()
            || node_id == scope
            || (!expanded_step.is_empty()
                && node["step_id"].as_str().unwrap_or_default() == expanded_step);
        if in_scope {
            primary.push(node.clone());
        }
    }
    primary.sort_by(|left, right| {
        graph_node_priority(left)
            .cmp(&graph_node_priority(right))
            .then_with(|| {
                left["id"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["id"].as_str().unwrap_or_default())
            })
    });
    let mut projected: Vec<Value> = Vec::new();
    let mut seen_edges: HashSet<String> = HashSet::new();
    for edge in &edges {
        let source = edge["source"].as_str().unwrap_or_default();
        let target = edge["target"].as_str().unwrap_or_default();
        let mapped_source = representative
            .get(source)
            .cloned()
            .unwrap_or_else(|| source.to_owned());
        let mapped_target = representative
            .get(target)
            .cloned()
            .unwrap_or_else(|| target.to_owned());
        if mapped_source.is_empty() || mapped_target.is_empty() || mapped_source == mapped_target
        {
            continue;
        }
        let relation = edge["relation"].as_str().unwrap_or_default();
        if relation == "contains" && !scope.is_empty() && source != scope {
            continue;
        }
        let key = format!("{mapped_source}\u{0}{relation}\u{0}{mapped_target}");
        if seen_edges.insert(key) {
            projected.push(json!({
                "source": mapped_source,
                "target": mapped_target,
                "relation": relation,
            }));
        }
    }
    let total = primary.len() as i64;
    let start = (query.offset as usize).min(primary.len());
    let end = (start + limit as usize).min(primary.len());
    let page: Vec<Value> = primary[start..end].to_vec();
    let mut included: HashSet<String> = HashSet::new();
    let mut out_nodes: Vec<Value> = Vec::new();
    let push_node = |node: &Value, boundary: bool, out_nodes: &mut Vec<Value>, included: &mut HashSet<String>| {
        let mut value = node.clone();
        value["body"] = json!(clip_chars(
            value["body"].as_str().unwrap_or_default(),
            400
        ));
        value["source"] = json!({});
        if boundary {
            value["boundary"] = json!(true);
        }
        if let Some(id) = value["id"].as_str()
            && included.insert(id.to_owned())
        {
            out_nodes.push(value);
        }
    };
    if let Some(goal) = by_id.get("goal") {
        push_node(goal, false, &mut out_nodes, &mut included);
    }
    for node in &page {
        push_node(node, false, &mut out_nodes, &mut included);
    }
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for edge in &projected {
        let source = edge["source"].as_str().unwrap_or_default().to_owned();
        let target = edge["target"].as_str().unwrap_or_default().to_owned();
        parents.entry(target.clone()).or_default().push(source.clone());
        children.entry(source).or_default().push(target);
    }
    let mut reference_ids: Vec<String> = Vec::new();
    let mut references: HashSet<String> = HashSet::new();
    let add_reference = |id: &str, reference_ids: &mut Vec<String>, references: &mut HashSet<String>| {
        if !included.contains(id) && references.insert(id.to_owned()) {
            reference_ids.push(id.to_owned());
        }
    };
    for node in &page {
        if let Some(node_id) = node["id"].as_str() {
            for parent in parents.get(node_id).into_iter().flatten() {
                add_reference(parent, &mut reference_ids, &mut references);
            }
        }
    }
    let mut cursor = 0;
    while cursor < reference_ids.len() {
        let current = reference_ids[cursor].clone();
        cursor += 1;
        for parent in parents.get(&current).into_iter().flatten() {
            add_reference(parent, &mut reference_ids, &mut references);
        }
    }
    for node in &page {
        if let Some(node_id) = node["id"].as_str() {
            for child in children.get(node_id).into_iter().flatten() {
                add_reference(child, &mut reference_ids, &mut references);
            }
        }
    }
    let boundary_total = reference_ids.len() as i64;
    let boundary_limit = 80_usize;
    let boundary_more = (boundary_total as usize).saturating_sub(boundary_limit) as i64;
    for node_id in reference_ids.iter().take(boundary_limit) {
        if let Some(node) = by_id.get(node_id) {
            push_node(node, true, &mut out_nodes, &mut included);
        }
    }
    let out_edges: Vec<Value> = projected
        .into_iter()
        .filter(|edge| {
            included.contains(edge["source"].as_str().unwrap_or_default())
                && included.contains(edge["target"].as_str().unwrap_or_default())
        })
        .collect();
    Ok(Json(json!({
        "view": if query.view.is_empty() { "full" } else { query.view.as_str() },
        "nodes": out_nodes,
        "edges": out_edges,
        "total": total,
        "primary_count": page.len() as i64,
        "folded": 0,
        "boundary_total": boundary_total,
        "boundary_more": boundary_more,
        "details_hidden": details_hidden,
        "next_offset": end as i64,
        "has_more": end < primary.len(),
    })))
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
    if query.node_id.starts_with("finding:") && !authenticated.0.has_permission("vulnerability:read")
    {
        return Err(ApiError::Forbidden(
            "missing permission: vulnerability:read".into(),
        ));
    }
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    prepare_graph(&state, &id, &task).await?;
    let offset = query.offset.max(query.body_offset).max(0);
    let row = sqlx::query(
        "SELECT id, step_id, kind, state, title, substr(body, ?, 8192) AS body, source, updated_round, updated_at, length(body) AS body_length FROM deep_assessment_nodes WHERE task_id = ? AND id = ?",
    )
    .bind(offset + 1)
    .bind(&id)
    .bind(&query.node_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("graph node not found".into()))?;
    let body: String = row.get("body");
    let body_length: i64 = row.get("body_length");
    let next_offset = offset + body.chars().count() as i64;
    let node = json!({
        "id": row.get::<String, _>("id"),
        "step_id": row.get::<String, _>("step_id"),
        "kind": row.get::<String, _>("kind"),
        "state": row.get::<String, _>("state"),
        "title": row.get::<String, _>("title"),
        "body": body,
        "source": serde_json::from_str::<Value>(&row.get::<String, _>("source")).unwrap_or_else(|_| json!({})),
        "updated_round": row.get::<i64, _>("updated_round"),
        "updated_at": row.get::<String, _>("updated_at"),
    });
    let mut nodes = graph_read_nodes(&state, &id).await?;
    if !authenticated.0.has_permission("vulnerability:read") {
        nodes.retain(|item| item["kind"] != "finding");
    }
    let by_id: HashMap<String, Value> = nodes
        .into_iter()
        .filter_map(|item| {
            let node_id = item["id"].as_str().map(str::to_owned)?;
            Some((node_id, item))
        })
        .collect();
    let edges = graph_read_edges(&state, &id).await?;
    let mut relations: Vec<Value> = Vec::new();
    for edge in edges {
        let source = edge["source"].as_str().unwrap_or_default();
        let target = edge["target"].as_str().unwrap_or_default();
        let (direction, neighbor) = if target == query.node_id {
            ("upstream", source)
        } else if source == query.node_id {
            ("downstream", target)
        } else {
            continue;
        };
        let Some(neighbor_node) = by_id.get(neighbor) else {
            continue;
        };
        let mut neighbor_value = neighbor_node.clone();
        neighbor_value["body"] = json!(clip_chars(
            neighbor_value["body"].as_str().unwrap_or_default(),
            160
        ));
        neighbor_value["source"] = json!({});
        relations.push(json!({
            "direction": direction,
            "relation": edge["relation"],
            "node": neighbor_value,
        }));
    }
    let relations_total = relations.len() as i64;
    let links_offset = query.links_offset.max(0) as usize;
    let links_start = links_offset.min(relations.len());
    let links_end = (links_start + 30).min(relations.len());
    let relations_page: Vec<Value> = relations[links_start..links_end].to_vec();
    Ok(Json(json!({
        "node": node,
        "next_offset": next_offset,
        "has_more": next_offset < body_length,
        "relations": relations_page,
        "relations_total": relations_total,
        "relations_next_offset": links_end,
        "relations_has_more": links_end < relations.len(),
    })))
}

pub async fn intents(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let mut counts = BTreeMap::new();
    let mut all = Vec::new();
    for step in task_queue(&task) {
        let status = step["status"].as_str().unwrap_or("pending").to_owned();
        *counts.entry(status.clone()).or_insert(0_i64) += 1;
        if !query.status.is_empty() && status != query.status {
            continue;
        }
        let (unmet, deadlocked) = step_unmet_dependencies(&task, &step);
        let ready = step_ready_condition(&task, &step);
        let mut entry = step;
        entry["ready"] = json!(ready);
        entry["unmet_depends_on"] = json!(unmet);
        entry["dependency_deadlocked"] = json!(deadlocked);
        entry["depended_by"] = json!(task_depended_by_pending(
            &task,
            entry["id"].as_str().unwrap_or("")
        ));
        all.push(entry);
    }
    let total = all.len();
    let offset = (query.offset.max(0) as usize).min(total);
    let end = (offset + 20).min(total);
    let page = all
        .into_iter()
        .skip(offset)
        .take(end - offset)
        .collect::<Vec<_>>();
    let stall = task_stall_diagnostic(&task);
    let facts = facts(State(state), authenticated, Path(id)).await?.0;
    Ok(Json(json!({
        "objective": task["objective"],
        "scope": task["scope"],
        "criteria": task["criteria"],
        "intents": page,
        "counts": counts,
        "ready_count": stall["ready_count"],
        "stall": stall,
        "total": total as i64,
        "next_offset": end as i64,
        "has_more": end < total,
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
    let constraints = sqlx::query(
        "SELECT constraint_id, kind, text, origin FROM deep_assessment_constraints WHERE task_id = ? ORDER BY constraint_id",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .into_iter()
    .map(|row| {
        json!({
            "constraint_id": row.get::<String, _>("constraint_id"),
            "kind": row.get::<String, _>("kind"),
            "text": row.get::<String, _>("text"),
            "origin": row.get::<String, _>("origin"),
        })
    })
    .collect::<Vec<_>>();
    let mut counts = BTreeMap::new();
    let mut gaps = Vec::new();
    let mut covered_risk_areas = std::collections::HashSet::new();
    for record in &records {
        let outcome = record["outcome"].as_str().unwrap_or_default();
        *counts.entry(outcome.to_owned()).or_insert(0_i64) += 1;
        let risk_area = record["risk_area"].as_str().unwrap_or_default();
        covered_risk_areas.insert(risk_area.to_ascii_lowercase());
        let surface = record["surface"].as_str().unwrap_or_default();
        let evidence = record["evidence"].as_str().unwrap_or_default();
        let reason = record["reason"].as_str().unwrap_or_default();
        if outcome == "needs_follow_up" {
            gaps.push(json!({
                "kind": "needs_follow_up",
                "surface": surface,
                "risk_area": risk_area,
            }));
            continue;
        }
        if outcome == "no_issue_found" {
            let valid: i64 = sqlx::query_scalar(
                "SELECT CASE WHEN EXISTS(SELECT 1 FROM deep_assessment_calls c WHERE c.task_id = ? AND c.id = ? AND c.status = 'completed') OR EXISTS(SELECT 1 FROM deep_assessment_facts f WHERE f.task_id = ? AND f.id = ? AND f.confidence = 'observed') THEN 1 ELSE 0 END",
            )
            .bind(&id)
            .bind(evidence)
            .bind(&id)
            .bind(evidence)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if valid == 0 {
                gaps.push(json!({
                    "kind": "missing_evidence",
                    "surface": surface,
                    "risk_area": risk_area,
                }));
            }
        } else if matches!(outcome, "ruled_out" | "not_applicable") && reason.trim().is_empty() {
            gaps.push(json!({
                "kind": "missing_reason",
                "surface": surface,
                "risk_area": risk_area,
            }));
        }
    }
    for goal in &goals {
        let risk = goal["risk_class"].as_str().unwrap_or_default().trim();
        if !risk.is_empty() && !covered_risk_areas.contains(&risk.to_ascii_lowercase()) {
            gaps.push(json!({
                "kind": "missing_risk_class",
                "risk_area": risk,
                "goal_id": goal["goal_id"],
            }));
        }
    }
    Ok(Json(json!({
        "records": records,
        "gaps": gaps,
        "counts": counts,
        "goals": goals,
        "constraints": constraints,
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
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let criteria = task_criteria(&task);
    let discipline_items = discipline_from_task(&task).acceptance_items;
    let rows = sqlx::query(
        "SELECT criterion, revision, mapping FROM deep_assessment_acceptance WHERE task_id = ? ORDER BY criterion",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let saved = rows
        .into_iter()
        .map(|row| {
            let mapping: Value = serde_json::from_str(&row.get::<String, _>("mapping"))
                .unwrap_or_else(|_| json!({}));
            (
                row.get::<i64, _>("criterion"),
                (row.get::<i64, _>("revision"), mapping),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut items = Vec::new();
    for (index, text) in criteria.iter().enumerate() {
        let number = (index + 1) as i64;
        let (revision, mut mapping) = saved.get(&number).cloned().unwrap_or_else(|| {
            (
                0,
                json!({
                    "fact_ids": [],
                    "receipt_ids": [],
                    "needs_review": false,
                    "review_note": "",
                    "source": "missing",
                }),
            )
        });
        let fact_ids = mapping["fact_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut receipt_ids = mapping["receipt_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut needs_review = mapping["needs_review"].as_bool().unwrap_or(false);
        // BE-043: mapping 绑定的条文与当前条文不一致（重排/改写）时证据失效待复核
        if let Some(saved_text) = mapping["criterion_text"].as_str()
            && !saved_text.is_empty()
            && saved_text != text.as_str()
        {
            needs_review = true;
        }
        let mut valid_fact_ids = Vec::new();
        for fact_id in fact_ids {
            let valid: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_facts WHERE task_id = ? AND id = ? AND confidence = 'observed'",
            )
            .bind(&id)
            .bind(&fact_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if valid > 0 {
                valid_fact_ids.push(fact_id);
            } else {
                needs_review = true;
            }
        }
        let mut valid_receipt_ids = Vec::new();
        for receipt_id in receipt_ids.drain(..) {
            let valid: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_calls WHERE task_id = ? AND id = ? AND status = 'completed'",
            )
            .bind(&id)
            .bind(&receipt_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if valid > 0 {
                valid_receipt_ids.push(receipt_id);
            } else {
                needs_review = true;
            }
        }
        let status = if needs_review {
            "needs_review"
        } else if valid_fact_ids.is_empty() && valid_receipt_ids.is_empty() {
            "missing"
        } else {
            "has_evidence"
        };
        mapping["fact_ids"] = json!(valid_fact_ids);
        mapping["receipt_ids"] = json!(valid_receipt_ids);
        mapping["needs_review"] = json!(needs_review);
        let discipline_item = discipline_items.get(index);
        items.push(json!({
            "criterion": number,
            "number": number,
            "text": text,
            "status": status,
            "revision": revision,
            "fact_ids": mapping["fact_ids"],
            "receipt_ids": mapping["receipt_ids"],
            "needs_review": mapping["needs_review"],
            "review_note": mapping["review_note"],
            "source": mapping["source"],
            "achieved": discipline_item.map(|item| item.achieved).unwrap_or(false),
            "evidence_note": discipline_item.map(|item| item.evidence_note.clone()).unwrap_or_default(),
            "achieved_by": discipline_item.map(|item| item.achieved_by.clone()).unwrap_or_default(),
            "achieved_at": discipline_item.map(|item| item.achieved_at.clone()).unwrap_or_default(),
        }));
    }
    Ok(Json(json!({ "criteria": items, "total": items.len() })))
}

pub async fn auto_link_acceptance(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let fact_rows = sqlx::query("SELECT id, summary FROM deep_assessment_facts WHERE task_id = ? AND confidence = 'observed' ORDER BY created_at DESC LIMIT 32")
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let call_rows = sqlx::query("SELECT id, result FROM deep_assessment_calls WHERE task_id = ? AND status = 'completed' ORDER BY updated_at DESC LIMIT 32")
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let facts = fact_rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("id"),
                row.get::<String, _>("summary").to_ascii_lowercase(),
            )
        })
        .collect::<Vec<_>>();
    let calls = call_rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("id"),
                row.get::<String, _>("result").to_ascii_lowercase(),
            )
        })
        .collect::<Vec<_>>();
    let criteria = task_criteria(&task);
    let count = criteria.len().max(1);
    for criterion in 1..=count {
        let criterion_text = criteria
            .get(criterion - 1)
            .map(String::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let keywords = criterion_text
            .split(|character: char| !character.is_alphanumeric() && character != '-')
            .filter(|word| word.len() >= 4)
            .collect::<Vec<_>>();
        let matches = |text: &str| keywords.iter().any(|keyword| text.contains(keyword));
        let mut fact_ids = facts
            .iter()
            .filter(|(_, text)| keywords.is_empty() || matches(text))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let mut receipt_ids = calls
            .iter()
            .filter(|(_, text)| keywords.is_empty() || matches(text))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        if fact_ids.is_empty() && receipt_ids.is_empty() {
            fact_ids = facts.iter().map(|(id, _)| id.clone()).collect();
            receipt_ids = calls.iter().map(|(id, _)| id.clone()).collect();
        }
        fact_ids.truncate(32);
        receipt_ids.truncate(32);
        let mapping = json!({
            "fact_ids": fact_ids,
            "receipt_ids": receipt_ids,
            "needs_review": fact_ids.is_empty() && receipt_ids.is_empty(),
            "review_note": "auto-linked by Rust assessment runtime",
            "source": "agent",
            "criterion_text": criteria.get(criterion - 1).cloned().unwrap_or_default(),
        });
        sqlx::query(
            "INSERT INTO deep_assessment_acceptance (task_id, criterion, revision, mapping) VALUES (?, ?, 1, ?) ON CONFLICT(task_id, criterion) DO UPDATE SET revision = revision + 1, mapping = excluded.mapping WHERE COALESCE(json_extract(deep_assessment_acceptance.mapping, '$.source'), 'manual') <> 'manual'",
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
    let Json(facts_value) = facts(
        State(state.clone()),
        authenticated.clone(),
        Path(id.clone()),
    )
    .await?;
    let Json(receipts_value) = receipts(
        State(state),
        authenticated,
        Path(id),
        Query(AssessmentQuery::default()),
    )
    .await?;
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
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let criteria = task_criteria(&task);
    let count = criteria.len();
    if criterion < 1 || criterion > count as i64 {
        return Err(ApiError::NotFound("acceptance criterion not found".into()));
    }
    let mut fact_ids = payload
        .get("fact_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    fact_ids.sort();
    fact_ids.dedup();
    fact_ids.truncate(32);
    for fact_id in &fact_ids {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM deep_assessment_facts WHERE task_id = ? AND id = ? AND confidence = 'observed'",
        )
        .bind(&id)
        .bind(fact_id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if exists == 0 {
            return Err(ApiError::BadRequest(format!(
                "fact {fact_id} is not an observed fact for this assessment"
            )));
        }
    }
    let mut receipt_ids = payload
        .get("receipt_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    receipt_ids.sort();
    receipt_ids.dedup();
    receipt_ids.truncate(32);
    for receipt_id in &receipt_ids {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM deep_assessment_calls WHERE task_id = ? AND id = ? AND status = 'completed'",
        )
        .bind(&id)
        .bind(receipt_id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if exists == 0 {
            return Err(ApiError::BadRequest(format!(
                "receipt {receipt_id} is not a completed call for this assessment"
            )));
        }
    }
    let current_revision = sqlx::query_scalar::<_, i64>(
        "SELECT revision FROM deep_assessment_acceptance WHERE task_id = ? AND criterion = ?",
    )
    .bind(&id)
    .bind(criterion)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .unwrap_or_default();
    if let Some(expected) = payload.get("revision").and_then(Value::as_i64)
        && expected != current_revision
    {
        return Err(ApiError::Conflict(
            "acceptance criterion revision changed".into(),
        ));
    }
    let mapping = json!({
        "fact_ids": fact_ids,
        "receipt_ids": receipt_ids,
        "needs_review": payload.get("needs_review").and_then(Value::as_bool).unwrap_or(false),
        "review_note": payload.get("review_note").and_then(Value::as_str).unwrap_or_default(),
        "source": "manual",
        "criterion_text": criteria.get((criterion - 1) as usize).cloned().unwrap_or_default(),
    });
    sqlx::query(
        "INSERT INTO deep_assessment_acceptance (task_id, criterion, revision, mapping) VALUES (?, ?, 1, ?) ON CONFLICT(task_id, criterion) DO UPDATE SET revision = deep_assessment_acceptance.revision + 1, mapping = excluded.mapping",
    )
    .bind(&id)
    .bind(criterion)
    .bind(mapping.to_string())
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(
        json!({ "task_id": id, "criterion": criterion, "saved": true }),
    ))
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
        return Err(ApiError::BadRequest(
            "endpoint or fact is outside this assessment".into(),
        ));
    }
    if payload
        .get("linked")
        .and_then(Value::as_bool)
        .unwrap_or(true)
    {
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
    Ok(Json(
        json!({ "endpoint_id": endpoint_id, "fact_id": fact_id, "linked": payload.get("linked").and_then(Value::as_bool).unwrap_or(true) }),
    ))
}

const ORIGINAL_EVIDENCE_TOOL: &str = "tool NOT GLOB 'assessment_*' AND tool NOT IN ('record_vulnerability', 'list_vulnerabilities', 'get_vulnerability')";

#[derive(Clone)]
struct EvidenceFactSource {
    id: String,
    step_id: String,
    state: String,
    title: String,
    receipt_ids: Vec<String>,
    asset_ids: Vec<String>,
    created_at: String,
}

#[derive(Clone)]
struct EvidenceCriterionSource {
    number: i64,
    text: String,
    status: String,
    facts: Vec<EvidenceFactSource>,
    receipt_ids: Vec<String>,
}

fn evidence_fact_from_row(row: &sqlx::sqlite::SqliteRow) -> EvidenceFactSource {
    let evidence: Value = serde_json::from_str(&row.get::<String, _>("evidence_json"))
        .unwrap_or_else(|_| json!([]));
    let assets: Value =
        serde_json::from_str(&row.get::<String, _>("assets_json")).unwrap_or_else(|_| json!([]));
    EvidenceFactSource {
        id: row.get("id"),
        step_id: row.get("step_id"),
        state: row.get("confidence"),
        title: row.get("summary"),
        receipt_ids: assessment_string_list(&evidence),
        asset_ids: assessment_string_list(&assets),
        created_at: row.get("created_at"),
    }
}

async fn evidence_fact_by_id(
    state: &AppState,
    task_id: &str,
    fact_id: &str,
) -> Result<Option<EvidenceFactSource>, ApiError> {
    let row = sqlx::query(
        "SELECT id, step_id, confidence, summary, body, evidence_json, assets_json, created_at FROM deep_assessment_facts WHERE task_id = ? AND id = ?",
    )
    .bind(task_id)
    .bind(fact_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(row.as_ref().map(evidence_fact_from_row))
}

async fn evidence_acceptance_matrix(
    state: &AppState,
    task: &Value,
    task_id: &str,
) -> Result<Vec<EvidenceCriterionSource>, ApiError> {
    let criteria = task_criteria(task);
    let rows = sqlx::query(
        "SELECT criterion, mapping FROM deep_assessment_acceptance WHERE task_id = ? ORDER BY criterion",
    )
    .bind(task_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let saved: HashMap<i64, Value> = rows
        .into_iter()
        .filter_map(|row| {
            let criterion: i64 = row.get("criterion");
            let mapping: String = row.get("mapping");
            serde_json::from_str::<Value>(&mapping)
                .ok()
                .map(|value| (criterion, value))
        })
        .collect();
    let mut matrix = Vec::new();
    for (index, text) in criteria.iter().enumerate() {
        let number = (index + 1) as i64;
        let mapping = saved.get(&number).cloned().unwrap_or_else(|| {
            json!({
                "fact_ids": [],
                "receipt_ids": [],
                "needs_review": false,
            })
        });
        let mut needs_review = mapping["needs_review"].as_bool().unwrap_or(false);
        if let Some(saved_text) = mapping["criterion_text"].as_str()
            && !saved_text.is_empty()
            && saved_text != text.as_str()
        {
            needs_review = true;
        }
        let mut facts = Vec::new();
        for fact_id in assessment_string_list(&mapping["fact_ids"]) {
            let valid: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_facts WHERE task_id = ? AND id = ? AND confidence = 'observed'",
            )
            .bind(task_id)
            .bind(&fact_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if valid == 0 {
                needs_review = true;
                continue;
            }
            if let Some(fact) = evidence_fact_by_id(state, task_id, &fact_id).await? {
                facts.push(fact);
            }
        }
        let mut receipt_ids = Vec::new();
        for receipt_id in assessment_string_list(&mapping["receipt_ids"]) {
            let valid: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_calls WHERE task_id = ? AND id = ? AND status = 'completed'",
            )
            .bind(task_id)
            .bind(&receipt_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if valid == 0 {
                needs_review = true;
                continue;
            }
            receipt_ids.push(receipt_id);
        }
        let status = if needs_review {
            "needs_review"
        } else if facts.is_empty() && receipt_ids.is_empty() {
            "missing"
        } else {
            "has_evidence"
        };
        matrix.push(EvidenceCriterionSource {
            number,
            text: text.clone(),
            status: status.to_owned(),
            facts,
            receipt_ids,
        });
    }
    Ok(matrix)
}

fn evidence_criterion_node(criterion: &EvidenceCriterionSource) -> Value {
    json!({
        "id": format!("criterion:{}", criterion.number),
        "step_id": "",
        "kind": "criterion",
        "state": criterion.status,
        "title": clip_chars(&criterion.text, 180),
        "body": criterion.text,
        "source": { "criterion": criterion.number },
    })
}

fn evidence_fact_node(fact: &EvidenceFactSource) -> Value {
    json!({
        "id": format!("fact:{}", fact.id),
        "step_id": fact.step_id,
        "kind": "fact",
        "state": fact.state,
        "title": fact.title,
        "body": "",
        "source": { "fact_id": fact.id, "created_at": fact.created_at },
    })
}

fn evidence_asset_node(asset_id: &str, title: &str) -> Value {
    json!({
        "id": format!("asset:{asset_id}"),
        "step_id": "",
        "kind": "service",
        "state": "",
        "title": title,
        "body": "",
        "source": { "asset_id": asset_id },
    })
}

fn evidence_receipt_node(receipt_id: &str, step_id: &str, title: &str, state: &str) -> Value {
    json!({
        "id": format!("receipt:{receipt_id}"),
        "step_id": step_id,
        "kind": "receipt",
        "state": state,
        "title": title,
        "body": "",
        "source": { "receipt_id": receipt_id },
    })
}

async fn evidence_asset_titles(
    state: &AppState,
    asset_ids: &[String],
) -> Result<HashMap<String, String>, ApiError> {
    let mut titles = HashMap::new();
    let mut seen = HashSet::new();
    for asset_id in asset_ids {
        if !seen.insert(asset_id.clone()) {
            continue;
        }
        let title: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(NULLIF(title, ''), NULLIF(host, ''), NULLIF(domain, ''), NULLIF(ip, ''), id) FROM assets WHERE id = ?",
        )
        .bind(asset_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if let Some(title) = title {
            titles.insert(asset_id.clone(), title);
        }
    }
    Ok(titles)
}

struct EvidenceReceiptRow {
    id: String,
    step_id: String,
    tool: String,
    status: String,
}

async fn evidence_receipts(
    state: &AppState,
    task_id: &str,
    receipt_ids: &[String],
) -> Result<HashMap<String, EvidenceReceiptRow>, ApiError> {
    let mut receipts = HashMap::new();
    let mut seen = HashSet::new();
    for receipt_id in receipt_ids {
        if !seen.insert(receipt_id.clone()) {
            continue;
        }
        let row = sqlx::query(&format!(
            "SELECT id, step_id, tool, status FROM deep_assessment_calls WHERE task_id = ? AND id = ? AND status = 'completed' AND {ORIGINAL_EVIDENCE_TOOL}"
        ))
        .bind(task_id)
        .bind(receipt_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if let Some(row) = row {
            let id: String = row.get("id");
            receipts.insert(
                id.clone(),
                EvidenceReceiptRow {
                    step_id: row.get("step_id"),
                    tool: row.get("tool"),
                    status: row.get("status"),
                    id,
                },
            );
        }
    }
    Ok(receipts)
}

fn push_graph_node(
    nodes: &mut Vec<Value>,
    node_ids: &mut HashSet<String>,
    node: Value,
) {
    let id = node["id"].as_str().unwrap_or_default().to_owned();
    if node_ids.insert(id) {
        nodes.push(node);
    }
}

fn push_graph_edge(
    edges: &mut Vec<Value>,
    edge_ids: &mut HashSet<String>,
    source: &str,
    target: &str,
    relation: &str,
) {
    if source == target || source.is_empty() || target.is_empty() {
        return;
    }
    let key = format!("{source}\u{0}{relation}\u{0}{target}");
    if edge_ids.insert(key) {
        edges.push(json!({
            "source": source,
            "target": target,
            "relation": relation,
        }));
    }
}

pub async fn evidence_path(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<AssessmentQuery>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let matrix = evidence_acceptance_matrix(&state, &task, &id).await?;
    let page_size = 12_i64;
    let offset = query.offset.max(0);
    let root: Value;
    let facts: Vec<EvidenceFactSource>;
    let mut root_criterion: Option<EvidenceCriterionSource> = None;
    let mut endpoint: Option<Value> = None;
    let mut related_intent_count = 0_i64;
    let mut has_more = false;
    let next_offset: i64;
    if query.criterion > 0 {
        let index = (query.criterion - 1) as usize;
        let criterion = matrix
            .get(index)
            .cloned()
            .ok_or_else(|| ApiError::NotFound("acceptance criterion not found".into()))?;
        root = evidence_criterion_node(&criterion);
        let start = (offset as usize).min(criterion.facts.len());
        let end = (start + page_size as usize).min(criterion.facts.len());
        facts = criterion.facts[start..end].to_vec();
        has_more = end < criterion.facts.len();
        next_offset = offset + facts.len() as i64;
        root_criterion = Some(criterion);
    } else if !query.fact_id.is_empty() {
        let fact_id = query.fact_id.strip_prefix("fact:").unwrap_or(&query.fact_id);
        let fact = evidence_fact_by_id(&state, &id, fact_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("assessment fact not found".into()))?;
        root = evidence_fact_node(&fact);
        next_offset = offset + 1;
        facts = vec![fact];
    } else if !query.asset_id.is_empty() {
        let titles = evidence_asset_titles(&state, std::slice::from_ref(&query.asset_id)).await?;
        let title = titles
            .get(&query.asset_id)
            .cloned()
            .ok_or_else(|| ApiError::NotFound("asset not found".into()))?;
        if query.endpoint_id.is_empty() {
            root = evidence_asset_node(&query.asset_id, &title);
            for step in task["steps"].as_array().into_iter().flatten() {
                let step_id = step["id"].as_str().unwrap_or_default();
                if step_id.is_empty() {
                    continue;
                }
                let step_assets = step["asset_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                if step_assets.iter().any(|asset| *asset == query.asset_id) {
                    related_intent_count += 1;
                }
            }
        } else {
            let row = sqlx::query(
                "SELECT id, asset_id, method, path FROM asset_endpoints WHERE id = ? AND asset_id = ?",
            )
            .bind(&query.endpoint_id)
            .bind(&query.asset_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .ok_or_else(|| ApiError::NotFound("asset endpoint not found".into()))?;
            let endpoint_value = json!({
                "id": row.get::<String, _>("id"),
                "asset_id": row.get::<String, _>("asset_id"),
                "method": row.get::<String, _>("method"),
                "path": row.get::<String, _>("path"),
            });
            root = json!({
                "id": format!("endpoint:{}", query.endpoint_id),
                "step_id": "",
                "kind": "endpoint",
                "state": "",
                "title": format!(
                    "{} {}",
                    endpoint_value["method"].as_str().unwrap_or_default(),
                    endpoint_value["path"].as_str().unwrap_or_default()
                ),
                "body": "",
                "source": { "endpoint_id": query.endpoint_id, "asset_id": query.asset_id },
            });
            endpoint = Some(endpoint_value);
        }
        let rows = if query.endpoint_id.is_empty() {
            sqlx::query(
                "SELECT id, step_id, confidence, summary, body, evidence_json, assets_json, created_at FROM deep_assessment_facts WHERE task_id = ? AND EXISTS(SELECT 1 FROM json_each(assets_json) j WHERE j.value = ?) ORDER BY created_at DESC, id LIMIT ? OFFSET ?",
            )
            .bind(&id)
            .bind(&query.asset_id)
            .bind(page_size + 1)
            .bind(offset)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
        } else {
            sqlx::query(
                "SELECT f.id, f.step_id, f.confidence, f.summary, f.body, f.evidence_json, f.assets_json, f.created_at FROM deep_assessment_facts f WHERE f.task_id = ? AND EXISTS(SELECT 1 FROM json_each(f.assets_json) j WHERE j.value = ?) AND EXISTS(SELECT 1 FROM deep_assessment_endpoint_evidence x WHERE x.fact_id = f.id AND x.endpoint_id = ?) ORDER BY f.created_at DESC, f.id LIMIT ? OFFSET ?",
            )
            .bind(&id)
            .bind(&query.asset_id)
            .bind(&query.endpoint_id)
            .bind(page_size + 1)
            .bind(offset)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
        };
        has_more = rows.len() as i64 > page_size;
        facts = rows
            .iter()
            .take(page_size as usize)
            .map(evidence_fact_from_row)
            .collect();
        next_offset = offset + facts.len() as i64;
    } else {
        return Err(ApiError::BadRequest(
            "select an asset, fact or criterion".into(),
        ));
    }
    let root_id = root["id"].as_str().unwrap_or_default().to_owned();
    let title = root["title"].as_str().unwrap_or_default().to_owned();
    let mut nodes: Vec<Value> = Vec::new();
    let mut edges: Vec<Value> = Vec::new();
    let mut node_ids: HashSet<String> = HashSet::new();
    let mut edge_ids: HashSet<String> = HashSet::new();
    push_graph_node(&mut nodes, &mut node_ids, root.clone());
    if let Some(endpoint) = &endpoint {
        let asset_id = endpoint["asset_id"].as_str().unwrap_or_default();
        if let Some(title) = evidence_asset_titles(&state, &[asset_id.to_owned()])
            .await?
            .get(asset_id)
        {
            let asset_node = evidence_asset_node(asset_id, title);
            let asset_node_id = asset_node["id"].as_str().unwrap_or_default().to_owned();
            push_graph_node(&mut nodes, &mut node_ids, asset_node);
            push_graph_edge(
                &mut edges,
                &mut edge_ids,
                &asset_node_id,
                &root_id,
                "contains",
            );
        }
    }
    let mut asset_ids: Vec<String> = Vec::new();
    let mut receipt_ids: Vec<String> = Vec::new();
    for fact in &facts {
        asset_ids.extend(fact.asset_ids.iter().cloned());
        receipt_ids.extend(fact.receipt_ids.iter().cloned());
    }
    if let Some(criterion) = &root_criterion {
        receipt_ids.extend(criterion.receipt_ids.iter().cloned());
        for fact in &criterion.facts {
            asset_ids.extend(fact.asset_ids.iter().cloned());
        }
    }
    let assets = evidence_asset_titles(&state, &asset_ids).await?;
    let receipts = evidence_receipts(&state, &id, &receipt_ids).await?;
    let step_node = |step_id: &str| -> Option<Value> {
        let step = task["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|step| step["id"].as_str() == Some(step_id))?;
        Some(json!({
            "id": step_graph_id(step_id),
            "step_id": step_id,
            "kind": "step",
            "state": step["status"].as_str().unwrap_or("pending"),
            "title": step["title"].as_str().unwrap_or(step_id),
            "body": "",
            "source": {},
        }))
    };
    let add_step = |step_id: &str, nodes: &mut Vec<Value>, node_ids: &mut HashSet<String>| -> String {
        if let Some(node) = step_node(step_id) {
            let id = node["id"].as_str().unwrap_or_default().to_owned();
            push_graph_node(nodes, node_ids, node);
            id
        } else {
            String::new()
        }
    };
    if !query.asset_id.is_empty() && query.endpoint_id.is_empty() && offset == 0 {
        let mut linked = 0_i64;
        for step in task["steps"].as_array().into_iter().flatten() {
            let step_id = step["id"].as_str().unwrap_or_default();
            let step_assets = step["asset_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            if step_assets.iter().any(|asset| *asset == query.asset_id) {
                linked += 1;
                if linked <= page_size {
                    let step_node_id = add_step(step_id, &mut nodes, &mut node_ids);
                    push_graph_edge(
                        &mut edges,
                        &mut edge_ids,
                        &root_id,
                        &step_node_id,
                        "targeted_by",
                    );
                }
            }
        }
    }
    let mut shown_facts: HashSet<String> = HashSet::new();
    for fact in &facts {
        shown_facts.insert(fact.id.clone());
        let fact_node = evidence_fact_node(fact);
        let fact_node_id = fact_node["id"].as_str().unwrap_or_default().to_owned();
        push_graph_node(&mut nodes, &mut node_ids, fact_node);
        let step_id = add_step(&fact.step_id, &mut nodes, &mut node_ids);
        push_graph_edge(
            &mut edges,
            &mut edge_ids,
            &step_id,
            &fact_node_id,
            "produces",
        );
        for asset_id in &fact.asset_ids {
            if !query.asset_id.is_empty() && *asset_id != query.asset_id {
                continue;
            }
            let Some(title) = assets.get(asset_id) else {
                continue;
            };
            let asset_node = evidence_asset_node(asset_id, title);
            let asset_node_id = asset_node["id"].as_str().unwrap_or_default().to_owned();
            push_graph_node(&mut nodes, &mut node_ids, asset_node);
            push_graph_edge(
                &mut edges,
                &mut edge_ids,
                &asset_node_id,
                &fact_node_id,
                if fact.state == "observed" {
                    "observed_on"
                } else {
                    "inferred_on"
                },
            );
        }
        if endpoint.is_some() {
            push_graph_edge(
                &mut edges,
                &mut edge_ids,
                &root_id,
                &fact_node_id,
                "endpoint_annotation",
            );
        }
        for reference in &fact.receipt_ids {
            if let Some(receipt) = receipts.get(reference)
                && receipt.step_id == fact.step_id
            {
                let receipt_node = evidence_receipt_node(
                    &receipt.id,
                    &receipt.step_id,
                    &receipt.tool,
                    &receipt.status,
                );
                let receipt_node_id = receipt_node["id"].as_str().unwrap_or_default().to_owned();
                push_graph_node(&mut nodes, &mut node_ids, receipt_node);
                push_graph_edge(
                    &mut edges,
                    &mut edge_ids,
                    &fact_node_id,
                    &receipt_node_id,
                    "backed_by",
                );
            }
        }
    }
    let mut unattributed_receipts = 0_i64;
    for criterion in &matrix {
        if let Some(root_criterion) = &root_criterion
            && criterion.number != root_criterion.number
        {
            continue;
        }
        let criterion_node = evidence_criterion_node(criterion);
        let criterion_node_id = criterion_node["id"].as_str().unwrap_or_default().to_owned();
        for fact in &criterion.facts {
            if shown_facts.contains(&fact.id) {
                push_graph_node(&mut nodes, &mut node_ids, criterion_node.clone());
                push_graph_edge(
                    &mut edges,
                    &mut edge_ids,
                    &criterion_node_id,
                    &format!("fact:{}", fact.id),
                    "review_link",
                );
            }
        }
        for reference in &criterion.receipt_ids {
            let Some(receipt) = receipts.get(reference) else {
                continue;
            };
            let receipt_node_id = format!("receipt:{}", receipt.id);
            if root_criterion.is_some() {
                let mut anchored = false;
                for fact in &criterion.facts {
                    if fact.receipt_ids.iter().any(|item| item == reference) {
                        for asset_id in &fact.asset_ids {
                            if assets.contains_key(asset_id) {
                                anchored = true;
                            }
                        }
                    }
                }
                if !anchored {
                    unattributed_receipts += 1;
                }
                let receipt_node = evidence_receipt_node(
                    &receipt.id,
                    &receipt.step_id,
                    &receipt.tool,
                    &receipt.status,
                );
                push_graph_node(&mut nodes, &mut node_ids, receipt_node);
            }
            if node_ids.contains(&receipt_node_id) {
                push_graph_node(&mut nodes, &mut node_ids, criterion_node.clone());
                push_graph_edge(
                    &mut edges,
                    &mut edge_ids,
                    &criterion_node_id,
                    &receipt_node_id,
                    "review_link",
                );
            }
        }
    }
    let total = nodes.len() as i64;
    Ok(Json(json!({
        "task_id": id,
        "view": "evidence_path",
        "root": root_id,
        "title": title,
        "criterion": query.criterion,
        "fact_id": query.fact_id,
        "asset_id": query.asset_id,
        "endpoint_id": query.endpoint_id,
        "nodes": nodes,
        "edges": edges,
        "total": total,
        "primary_count": total,
        "folded": 0,
        "unattributed_receipts": unattributed_receipts,
        "related_intent_count": related_intent_count,
        "next_offset": next_offset,
        "has_more": has_more,
    })))
}

pub async fn evidence_history(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let Json(facts_value) = facts(State(state), authenticated, Path(id.clone())).await?;
    Ok(Json(
        json!({ "task_id": id, "facts": facts_value["facts"] }),
    ))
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
    let Json(value) = finding(State(state), authenticated, Path((id, vulnerability_id))).await?;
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
    if !authenticated.0.has_permission("vulnerability:read") {
        return Err(ApiError::Forbidden(
            "missing permission: vulnerability:read".into(),
        ));
    }
    let case_rows = sqlx::query(
        "SELECT id, project_id, assessment_id, title, reason, severity, severity_reason, report_markdown, report_version, created_at, updated_at FROM vulnerability_cases WHERE assessment_id = ? ORDER BY updated_at DESC, created_at DESC",
    )
    .bind(&id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut cases = Vec::new();
    for row in case_rows {
        let case_id: String = row.get("id");
        let members = sqlx::query_scalar::<_, String>(
            "SELECT id FROM vulnerabilities WHERE case_id = ? ORDER BY id",
        )
        .bind(&case_id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        cases.push(json!({
            "id": case_id,
            "project_id": row.get::<String, _>("project_id"),
            "assessment_id": row.get::<String, _>("assessment_id"),
            "title": row.get::<String, _>("title"),
            "reason": row.get::<String, _>("reason"),
            "severity": row.get::<String, _>("severity"),
            "severity_reason": row.get::<String, _>("severity_reason"),
            "report_markdown": row.get::<String, _>("report_markdown"),
            "report_version": row.get::<i64, _>("report_version"),
            "member_ids": members,
            "created_at": row.get::<String, _>("created_at"),
            "updated_at": row.try_get::<Option<String>, _>("updated_at").ok().flatten(),
        }));
    }
    let findings = assessment_eligible_findings(&state, &id).await?;
    let raw_total = findings.len();
    let mut distinct = std::collections::HashSet::new();
    for finding in &findings {
        let fingerprint = finding["fingerprint"].as_str().unwrap_or_default().trim();
        if fingerprint.is_empty() {
            distinct.insert(format!("id:{}", finding["id"].as_str().unwrap_or_default()));
        } else {
            distinct.insert(format!("fp:{fingerprint}"));
        }
    }
    Ok(Json(json!({
        "cases": cases,
        "distinct_total": distinct.len(),
        "raw_total": raw_total,
    })))
}

async fn assessment_eligible_findings(
    state: &AppState,
    assessment_id: &str,
) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT v.id, v.title, v.severity, v.status, v.vulnerability_type, v.target, v.description, v.evidence, v.fingerprint, v.case_id, v.project_id FROM vulnerabilities v JOIN vulnerability_assessment_sources s ON s.vulnerability_id = v.id WHERE s.assessment_id = ? AND v.status NOT IN ('false_positive', 'ignored') AND v.manually_archived = 0 ORDER BY v.updated_at DESC, v.id",
    )
    .bind(assessment_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "title": row.get::<String, _>("title"),
                "severity": row.get::<String, _>("severity"),
                "status": row.get::<String, _>("status"),
                "type": row.try_get::<Option<String>, _>("vulnerability_type").ok().flatten().unwrap_or_default(),
                "target": row.try_get::<Option<String>, _>("target").ok().flatten().unwrap_or_default(),
                "description": row.try_get::<Option<String>, _>("description").ok().flatten().unwrap_or_default(),
                "evidence": row.try_get::<Option<String>, _>("evidence").ok().flatten().unwrap_or_default(),
                "fingerprint": row.get::<String, _>("fingerprint"),
                "case_id": row.try_get::<Option<String>, _>("case_id").ok().flatten().unwrap_or_default(),
                "project_id": row.try_get::<Option<String>, _>("project_id").ok().flatten().unwrap_or_default(),
            })
        })
        .collect())
}

async fn findings_pair_blocked(
    state: &AppState,
    left: &str,
    right: &str,
) -> Result<bool, ApiError> {
    let (left, right) = if left <= right {
        (left, right)
    } else {
        (right, left)
    };
    let blocked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vulnerability_case_blocks WHERE left_id = ? AND right_id = ?",
    )
    .bind(left)
    .bind(right)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(blocked > 0)
}

async fn consolidate_group(
    state: &AppState,
    assessment_id: &str,
    findings: &[Value],
    title: &str,
    reason: &str,
    actor: &str,
) -> Result<Option<String>, ApiError> {
    if findings.len() < 2 {
        return Ok(None);
    }
    for (left_index, left) in findings.iter().enumerate() {
        for right in findings.iter().skip(left_index + 1) {
            if findings_pair_blocked(
                state,
                left["id"].as_str().unwrap_or_default(),
                right["id"].as_str().unwrap_or_default(),
            )
            .await?
            {
                return Ok(None);
            }
        }
    }
    let project_id = findings[0]["project_id"].as_str().unwrap_or_default();
    if findings
        .iter()
        .any(|finding| finding["project_id"].as_str().unwrap_or_default() != project_id)
    {
        return Ok(None);
    }
    let existing_case_ids = findings
        .iter()
        .map(|finding| finding["case_id"].as_str().unwrap_or_default().trim())
        .filter(|case_id| !case_id.is_empty())
        .collect::<std::collections::HashSet<_>>();
    if existing_case_ids.len() > 1 {
        return Ok(None);
    }
    let case_id = existing_case_ids
        .into_iter()
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let now = now();
    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
    if sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM vulnerability_cases WHERE id = ?")
        .bind(&case_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?
        == 0
    {
        sqlx::query(
            "INSERT INTO vulnerability_cases (id, project_id, assessment_id, title, reason, updated_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&case_id)
        .bind(project_id)
        .bind(assessment_id)
        .bind(title)
        .bind(reason)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    } else {
        sqlx::query(
            "UPDATE vulnerability_cases SET title = ?, reason = ?, assessment_id = CASE WHEN assessment_id = '' THEN ? ELSE assessment_id END, updated_at = ? WHERE id = ?",
        )
        .bind(title)
        .bind(reason)
        .bind(assessment_id)
        .bind(&now)
        .bind(&case_id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    }
    let finding_ids = findings
        .iter()
        .filter_map(|finding| finding["id"].as_str())
        .collect::<Vec<_>>();
    for finding_id in &finding_ids {
        sqlx::query("UPDATE vulnerabilities SET case_id = ?, updated_at = ? WHERE id = ?")
            .bind(&case_id)
            .bind(&now)
            .bind(finding_id)
            .execute(&mut *transaction)
            .await
            .map_err(DatabaseError::from)?;
    }
    sqlx::query(
        "INSERT INTO vulnerability_case_events (case_id, action, actor, reason, finding_ids, created_at) VALUES (?, 'merge', ?, ?, ?, ?)",
    )
    .bind(&case_id)
    .bind(actor)
    .bind(reason)
    .bind(json!(finding_ids).to_string())
    .bind(&now)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    Ok(Some(case_id))
}

pub async fn consolidate_findings(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    for permission in [
        "assessments:write",
        "vulnerability:read",
        "vulnerability:write",
        "agent:execute",
    ] {
        if !authenticated.0.has_permission(permission) {
            return Err(ApiError::Forbidden(format!(
                "missing permission: {permission}"
            )));
        }
    }
    if task["archived"].as_bool().unwrap_or(false) {
        return Err(ApiError::Conflict(
            "archived assessment must be restored before consolidating findings".into(),
        ));
    }
    let eligible = assessment_eligible_findings(&state, &id).await?;
    let raw_total = eligible.len();
    let mut merged_cases = Vec::new();
    let requested_ids = payload
        .get("finding_ids")
        .or_else(|| payload.get("vulnerability_ids"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let default_title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let default_reason = payload
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if !requested_ids.is_empty() {
        let selected = eligible
            .iter()
            .filter(|finding| {
                finding["id"]
                    .as_str()
                    .is_some_and(|finding_id| requested_ids.iter().any(|id| id == finding_id))
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Some(case_id) = consolidate_group(
            &state,
            &id,
            &selected,
            default_title.unwrap_or("Consolidated assessment finding"),
            default_reason.unwrap_or("Operator requested finding consolidation"),
            &authenticated.0.user.id,
        )
        .await?
        {
            merged_cases.push(case_id);
        }
    } else {
        let mut groups: std::collections::BTreeMap<String, Vec<Value>> =
            std::collections::BTreeMap::new();
        for finding in &eligible {
            let fingerprint = finding["fingerprint"].as_str().unwrap_or_default().trim();
            let key = if !fingerprint.is_empty() {
                format!("fingerprint:{fingerprint}")
            } else {
                format!(
                    "target:{}|type:{}",
                    finding["target"]
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase(),
                    finding["type"]
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                )
            };
            if key == "target:|type:" {
                continue;
            }
            groups.entry(key).or_default().push(finding.clone());
        }
        for (key, group) in groups {
            if group.len() < 2 {
                continue;
            }
            let title = default_title.map(str::to_owned).unwrap_or_else(|| {
                group[0]["title"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .unwrap_or("Consolidated assessment finding")
                    .to_owned()
            });
            let reason = default_reason
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Detected duplicate findings sharing {key}"));
            if let Some(case_id) = consolidate_group(
                &state,
                &id,
                &group,
                &title,
                &reason,
                &authenticated.0.user.id,
            )
            .await?
            {
                merged_cases.push(case_id);
            }
        }
    }
    let cases = vulnerability_cases(State(state), authenticated, Path(id.clone()))
        .await?
        .0;
    let mode = if merged_cases.is_empty() {
        "noop"
    } else if requested_ids.is_empty() {
        "heuristic_fingerprint"
    } else {
        "manual_selection"
    };
    Ok(Json(json!({
        "mode": mode,
        "merged_cases": merged_cases.len(),
        "merged_case_ids": merged_cases,
        "distinct_total": cases["distinct_total"],
        "raw_total": raw_total,
        "cases": cases["cases"],
        "summary": if merged_cases.is_empty() {
            "No eligible duplicate findings were consolidated.".to_owned()
        } else {
            format!("Consolidated {} duplicate groups.", merged_cases.len())
        },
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
    let (unmet, deadlocked) = step_unmet_dependencies(&task, &step);
    let mut view = step;
    view["ready"] = json!(step_ready_condition(&task, &view));
    view["unmet_depends_on"] = json!(unmet);
    view["dependency_deadlocked"] = json!(deadlocked);
    view["depended_by"] = json!(task_depended_by_pending(&task, &step_id));
    Ok(Json(json!({
        "step": view,
        "revision": task["revision"],
        "task_status": task["status"],
    })))
}

pub async fn report(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (task, _) = assessment_row(&state, &authenticated, &id).await?;
    let findings_value = findings(
        State(state.clone()),
        authenticated.clone(),
        Path(id.clone()),
    )
    .await?
    .0;
    let coverage_value = coverage(
        State(state.clone()),
        authenticated.clone(),
        Path(id.clone()),
    )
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

fn assessment_text(arguments: &Value, key: &str) -> String {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn assessment_strings(arguments: &Value, key: &str) -> Vec<String> {
    arguments
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn assessment_required(arguments: &Value, key: &str) -> Result<String, ApiError> {
    let value = assessment_text(arguments, key);
    if value.is_empty() {
        Err(ApiError::BadRequest(format!("{key} is required")))
    } else {
        Ok(value)
    }
}

fn require_assessment_permission(
    authenticated: &Authenticated,
    permission: &str,
) -> Result<(), ApiError> {
    if authenticated.0.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )))
    }
}

async fn assessment_id(arguments: &Value) -> Result<String, ApiError> {
    assessment_required(arguments, "assessment_id")
}

async fn completed_receipt_exists(
    state: &AppState,
    task_id: &str,
    id: &str,
) -> Result<bool, ApiError> {
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deep_assessment_calls WHERE task_id = ? AND id = ? AND status = 'completed'",
    )
    .bind(task_id)
    .bind(id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(exists > 0)
}

async fn assessment_step_for_conversation(
    state: &AppState,
    task_id: &str,
    conversation_id: &str,
) -> Result<Option<String>, ApiError> {
    if let Some(payload) =
        sqlx::query_scalar::<_, String>("SELECT payload FROM deep_assessments WHERE id = ?")
            .bind(task_id)
            .fetch_optional(state.db.pool())
            .await?
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    {
        let matching = payload["steps"].as_array().and_then(|steps| {
            steps.iter().find_map(|step| {
                (step["conversation_id"].as_str() == Some(conversation_id))
                    .then(|| step["id"].as_str().map(str::to_owned))
                    .flatten()
            })
        });
        if matching.is_some() {
            return Ok(matching);
        }
    }
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT step_id FROM deep_assessment_sessions WHERE task_id = ? AND conversation_id = ? LIMIT 1",
    )
    .bind(task_id)
    .bind(conversation_id)
    .fetch_optional(state.db.pool())
    .await?)
}

async fn canonical_assessment_receipts(
    state: &AppState,
    task_id: &str,
    step_id: &str,
    refs: &[String],
) -> Result<Vec<String>, ApiError> {
    if refs.is_empty() || refs.len() > 32 {
        return Err(ApiError::BadRequest(
            "assessment findings require 1-32 completed original execution receipts".into(),
        ));
    }
    let mut canonical = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for reference in refs {
        let reference = reference.trim();
        let id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM deep_assessment_calls WHERE task_id = ? AND step_id = ? AND (id = ? OR execution_id = ?) AND status = 'completed' AND tool NOT LIKE 'assessment_%' AND tool NOT IN ('record_vulnerability', 'list_vulnerabilities', 'get_vulnerability', 'web_search', 'web_fetch', 'read_http_evidence', 'bind_http_evidence') LIMIT 1",
        )
        .bind(task_id)
        .bind(step_id)
        .bind(reference)
        .bind(reference)
        .fetch_optional(state.db.pool())
        .await?
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "evidence {reference} is not a completed original receipt from this assessment intent"
            ))
        })?;
        if seen.insert(id.clone()) {
            canonical.push(id);
        }
    }
    Ok(canonical)
}

fn is_route_discovery_risk_area(risk_area: &str) -> bool {
    let risk_area = risk_area.trim().to_ascii_lowercase();
    matches!(
        risk_area.as_str(),
        "route_discovery"
            | "api_routes"
            | "routes"
            | "endpoints"
            | "surface_discovery"
            | "route_enumeration"
            | "endpoint_enumeration"
            | "endpoint_discovery"
    ) || risk_area.contains("route_discovery")
        || risk_area.contains("endpoint_discovery")
        || risk_area.contains("surface_discovery")
}

async fn validate_discovery_gate_for_surface(
    state: &AppState,
    task_id: &str,
    surface: &str,
) -> Result<(), ApiError> {
    let rows = sqlx::query(
        "SELECT surface, host, wordlist, entries_tested, nested_paths_json, parameters_tested_json, method_matrix_json, static_docs_js_json, evidence_receipt_id FROM deep_assessment_discovery_artifacts WHERE task_id = ? ORDER BY updated_at DESC",
    )
    .bind(task_id)
    .fetch_all(state.db.pool())
    .await?;
    if rows.is_empty() {
        return Err(ApiError::BadRequest(
            "Discovery Gate blocked: no assessment_record_discovery artifact exists; route enumeration cannot be reported as exhausted".into(),
        ));
    }
    let normalized_surface = surface.trim().to_ascii_lowercase();
    let surface_host = extract_surface_host(surface);
    let mut complete = false;
    let mut best_missing: Vec<String> = Vec::new();
    for row in rows {
        let artifact_surface = row.get::<String, _>("surface");
        let artifact_host = row.get::<String, _>("host");
        let matches_surface = if let Some(host) = surface_host.as_deref() {
            artifact_host.eq_ignore_ascii_case(host)
                || artifact_surface.to_ascii_lowercase().contains(host)
        } else {
            normalized_surface.is_empty()
                || artifact_surface.trim().eq_ignore_ascii_case(surface.trim())
        };
        if !matches_surface {
            continue;
        }
        let wordlist = row.get::<String, _>("wordlist");
        let entries = row.get::<i64, _>("entries_tested");
        let nested: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("nested_paths_json")).unwrap_or_default();
        let parameters: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("parameters_tested_json"))
                .unwrap_or_default();
        let methods: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("method_matrix_json")).unwrap_or_default();
        let static_docs: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("static_docs_js_json")).unwrap_or_default();
        let receipt = row.get::<String, _>("evidence_receipt_id");
        let mut missing: Vec<String> = Vec::new();
        if wordlist.trim().is_empty() {
            missing.push("wordlist".into());
        }
        if entries < 50 {
            missing.push("entries_tested>=50".into());
        }
        if !completed_receipt_exists(state, task_id, &receipt).await? {
            missing.push("evidence_receipt_id".into());
        }
        if nested.is_empty() {
            missing.push("nested_paths".into());
        }
        if parameters.is_empty() {
            missing.push("parameters_tested".into());
        }
        if methods.len() < 2 {
            missing.push("method_matrix>=2".into());
        }
        if static_docs.is_empty() {
            missing.push("static_docs_js".into());
        }
        if missing.is_empty() {
            complete = true;
            break;
        }
        if best_missing.is_empty() || missing.len() < best_missing.len() {
            best_missing = missing;
        }
    }
    if complete {
        return Ok(());
    }
    if best_missing.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "Discovery Gate blocked: no five-part discovery artifact satisfies surface {surface}"
        )));
    }
    Err(ApiError::BadRequest(format!(
        "Discovery Gate blocked: route enumeration is incomplete; missing {}",
        best_missing.join(", ")
    )))
}

fn extract_surface_host(surface: &str) -> Option<String> {
    let token = surface
        .split_whitespace()
        .find(|part| {
            part.contains("://") || part.contains('.') || part.eq_ignore_ascii_case("localhost")
        })?
        .trim_matches(|character: char| "()[]{}<>,;\"'".contains(character));
    if let Ok(url) = url::Url::parse(token) {
        return url.host_str().map(|host| host.to_ascii_lowercase());
    }
    let host = token.split('/').next().unwrap_or(token);
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

async fn observed_fact_exists(state: &AppState, task_id: &str, id: &str) -> Result<bool, ApiError> {
    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deep_assessment_facts WHERE task_id = ? AND id = ? AND confidence = 'observed'",
    )
    .bind(task_id)
    .bind(id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(exists > 0)
}

async fn execute_assessment_intent_tool(
    state: &AppState,
    authenticated: &Authenticated,
    name: &str,
    arguments: &Value,
    conversation_id: &str,
) -> Result<Value, ApiError> {
    let task_id = assessment_id(arguments).await?;
    let (task, _) = assessment_row(state, authenticated, &task_id).await?;
    match name {
        "assessment_intents" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let status = assessment_text(arguments, "status").to_ascii_lowercase();
            let offset = arguments
                .get("offset")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as usize;
            let mut counts = BTreeMap::new();
            let mut steps = task["steps"].as_array().cloned().unwrap_or_default();
            for step in &steps {
                let state_name = step["status"].as_str().unwrap_or("pending").to_owned();
                *counts.entry(state_name).or_insert(0_i64) += 1;
            }
            if !status.is_empty() && status != "all" {
                steps.retain(|step| {
                    let step_status = step["status"].as_str().unwrap_or("pending");
                    if status == "active" {
                        !matches!(step_status, "completed" | "cancelled" | "retired")
                    } else {
                        step_status == status
                    }
                });
            }
            let total = steps.len();
            let page = steps.into_iter().skip(offset).take(50).collect::<Vec<_>>();
            Ok(json!({
                "assessment_id": task_id,
                "intents": page,
                "counts": counts,
                "total": total,
                "offset": offset,
                "has_more": offset + 50 < total,
            }))
        }
        "assessment_assets" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let query = assessment_text(arguments, "q").to_ascii_lowercase();
            let ids = assessment_strings(arguments, "ids");
            let rows = sqlx::query(
                "SELECT a.id, a.project_id, a.host, a.ip, a.port, a.domain, a.protocol, a.title, a.server, a.source, a.status, a.risk_score, a.risk_level, a.tags_json, a.first_seen_at, a.last_seen_at FROM deep_assessment_assets da JOIN assets a ON a.id = da.asset_id WHERE da.task_id = ? ORDER BY a.updated_at DESC LIMIT 500",
            )
            .bind(&task_id)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let mut assets = rows
                .into_iter()
                .map(|row| {
                    json!({
                        "id": row.get::<String, _>("id"),
                        "project_id": row.try_get::<Option<String>, _>("project_id").ok().flatten(),
                        "host": row.get::<String, _>("host"),
                        "ip": row.get::<String, _>("ip"),
                        "port": row.get::<i64, _>("port"),
                        "domain": row.get::<String, _>("domain"),
                        "protocol": row.get::<String, _>("protocol"),
                        "title": row.get::<String, _>("title"),
                        "server": row.get::<String, _>("server"),
                        "source": row.get::<String, _>("source"),
                        "status": row.get::<String, _>("status"),
                        "risk_score": row.get::<i64, _>("risk_score"),
                        "risk_level": row.get::<String, _>("risk_level"),
                        "tags": serde_json::from_str::<Value>(&row.get::<String, _>("tags_json")).unwrap_or_else(|_| json!([])),
                        "first_seen_at": row.get::<String, _>("first_seen_at"),
                        "last_seen_at": row.get::<String, _>("last_seen_at"),
                    })
                })
                .collect::<Vec<_>>();
            assets.retain(|asset| {
                (ids.is_empty()
                    || asset["id"]
                        .as_str()
                        .is_some_and(|id| ids.iter().any(|item| item == id)))
                    && (query.is_empty() || asset.to_string().to_ascii_lowercase().contains(&query))
            });
            let asset_id = assessment_text(arguments, "asset_id");
            let mut endpoints = Vec::new();
            if !asset_id.is_empty() {
                endpoints = sqlx::query(
                    "SELECT id, asset_id, method, path, title, first_seen_at, last_seen_at FROM asset_endpoints WHERE asset_id = ? ORDER BY last_seen_at DESC",
                )
                .bind(&asset_id)
                .fetch_all(state.db.pool())
                .await
                .map_err(DatabaseError::from)?
                .into_iter()
                .map(|row| {
                    json!({
                        "id": row.get::<String, _>("id"),
                        "asset_id": row.get::<String, _>("asset_id"),
                        "method": row.get::<String, _>("method"),
                        "path": row.get::<String, _>("path"),
                        "title": row.get::<String, _>("title"),
                        "first_seen_at": row.get::<String, _>("first_seen_at"),
                        "last_seen_at": row.get::<String, _>("last_seen_at"),
                    })
                })
                .collect();
            }
            Ok(json!({
                "assessment_id": task_id,
                "assets": assets,
                "endpoints": endpoints,
            }))
        }
        "assessment_facts" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let confidence = assessment_text(arguments, "confidence");
            let offset = arguments
                .get("offset")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0);
            let rows = sqlx::query(
                "SELECT id, step_id, confidence, summary, body, evidence_json, assets_json, sources_json, created_at FROM deep_assessment_facts WHERE task_id = ? AND (? = '' OR confidence = ?) ORDER BY created_at DESC, id DESC LIMIT 50 OFFSET ?",
            )
            .bind(&task_id)
            .bind(&confidence)
            .bind(&confidence)
            .bind(offset)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let items = rows
                .into_iter()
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
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({ "assessment_id": task_id, "facts": items, "offset": offset }))
        }
        "assessment_findings" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let finding_id = assessment_text(arguments, "finding_id");
            let offset = arguments
                .get("offset")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as usize;
            let Json(value) = findings(
                State(state.clone()),
                authenticated.clone(),
                Path(task_id.clone()),
            )
            .await?;
            let mut items = value["findings"].as_array().cloned().unwrap_or_default();
            if !finding_id.is_empty() {
                items.retain(|item| item["id"].as_str() == Some(finding_id.as_str()));
            }
            let total = items.len();
            let page = items.into_iter().skip(offset).take(50).collect::<Vec<_>>();
            Ok(json!({
                "assessment_id": task_id,
                "findings": page,
                "total": total,
                "offset": offset,
                "has_more": offset + 50 < total,
            }))
        }
        "assessment_coverage_ledger" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let outcome = assessment_text(arguments, "outcome");
            let offset = arguments
                .get("offset")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as usize;
            let Json(mut value) = coverage(
                State(state.clone()),
                authenticated.clone(),
                Path(task_id.clone()),
            )
            .await?;
            let mut records = value["records"].as_array().cloned().unwrap_or_default();
            if !outcome.is_empty() {
                records.retain(|record| record["outcome"].as_str() == Some(outcome.as_str()));
            }
            let total = records.len();
            let page = records
                .into_iter()
                .skip(offset)
                .take(50)
                .collect::<Vec<_>>();
            value["records"] = json!(page);
            value["record_total"] = json!(total);
            value["offset"] = json!(offset);
            value["has_more"] = json!(offset + 50 < total);
            value["assessment_id"] = json!(task_id);
            Ok(value)
        }
        "assessment_hypotheses" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let status = assessment_text(arguments, "status");
            let rows = sqlx::query(
                "SELECT id, hypothesis, direction, status, close_reason, new_evidence, reopen_reason, updated_round, updated_at FROM deep_assessment_hypotheses WHERE task_id = ? AND (? = '' OR status = ?) ORDER BY updated_at DESC",
            )
            .bind(&task_id)
            .bind(&status)
            .bind(&status)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let items = rows
                .into_iter()
                .map(|row| {
                    json!({
                        "id": row.get::<String, _>("id"),
                        "hypothesis": row.get::<String, _>("hypothesis"),
                        "direction": row.get::<String, _>("direction"),
                        "status": row.get::<String, _>("status"),
                        "close_reason": row.get::<String, _>("close_reason"),
                        "new_evidence": row.get::<String, _>("new_evidence"),
                        "reopen_reason": row.get::<String, _>("reopen_reason"),
                        "updated_round": row.get::<i64, _>("updated_round"),
                        "updated_at": row.get::<String, _>("updated_at"),
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({ "assessment_id": task_id, "hypotheses": items }))
        }
        "assessment_capabilities" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let status = assessment_text(arguments, "status");
            let rows = sqlx::query(
                "SELECT id, step_id, status, holder, verb, object, precondition, evidence_note, confidence, verified, proving_json, assets_json, close_reason, updated_at FROM deep_assessment_capabilities WHERE task_id = ? AND (? = '' OR status = ?) ORDER BY updated_at DESC",
            )
            .bind(&task_id)
            .bind(&status)
            .bind(&status)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let items = rows
                .into_iter()
                .map(|row| {
                    json!({
                        "id": row.get::<String, _>("id"),
                        "step_id": row.get::<String, _>("step_id"),
                        "status": row.get::<String, _>("status"),
                        "holder": row.get::<String, _>("holder"),
                        "verb": row.get::<String, _>("verb"),
                        "object": row.get::<String, _>("object"),
                        "precondition": row.get::<String, _>("precondition"),
                        "evidence_note": row.get::<String, _>("evidence_note"),
                        "confidence": row.get::<String, _>("confidence"),
                        "verified": row.get::<i64, _>("verified") != 0,
                        "proving_ids": serde_json::from_str::<Value>(&row.get::<String, _>("proving_json")).unwrap_or_else(|_| json!([])),
                        "asset_ids": serde_json::from_str::<Value>(&row.get::<String, _>("assets_json")).unwrap_or_else(|_| json!([])),
                        "close_reason": row.get::<String, _>("close_reason"),
                        "updated_at": row.get::<String, _>("updated_at"),
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({ "assessment_id": task_id, "capabilities": items }))
        }
        "assessment_credentials" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            let credential_id = assessment_text(arguments, "credential_id");
            if !credential_id.is_empty() {
                require_assessment_permission(authenticated, "assessments:write")?;
                let row = sqlx::query(
                    "SELECT id, label, role_tag, auth_kind, username, target_scope, secret_ciphertext, secret_hint, notes, revision, updated_at FROM deep_assessment_credentials WHERE task_id = ? AND id = ?",
                )
                .bind(&task_id)
                .bind(&credential_id)
                .fetch_optional(state.db.pool())
                .await
                .map_err(DatabaseError::from)?
                .ok_or_else(|| ApiError::NotFound("assessment credential not found".into()))?;
                let secret =
                    decrypt_assessment_secret(state, &row.get::<String, _>("secret_ciphertext"))?;
                return Ok(json!({
                    "assessment_id": task_id,
                    "credential": {
                        "id": row.get::<String, _>("id"),
                        "label": row.get::<String, _>("label"),
                        "role_tag": row.get::<String, _>("role_tag"),
                        "auth_kind": row.get::<String, _>("auth_kind"),
                        "username": row.get::<String, _>("username"),
                        "target_scope": row.get::<String, _>("target_scope"),
                        "secret": secret,
                        "secret_hint": row.get::<String, _>("secret_hint"),
                        "notes": row.get::<String, _>("notes"),
                        "revision": row.get::<i64, _>("revision"),
                        "updated_at": row.get::<String, _>("updated_at"),
                    }
                }));
            }
            let rows = sqlx::query(
                "SELECT id, label, role_tag, auth_kind, username, target_scope, secret_hint, notes, revision, updated_at FROM deep_assessment_credentials WHERE task_id = ? ORDER BY updated_at DESC",
            )
            .bind(&task_id)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let credentials = rows
                .into_iter()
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
            Ok(json!({ "assessment_id": task_id, "credentials": credentials }))
        }
        "assessment_acceptance" => {
            let criterion = arguments
                .get("criterion")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if criterion <= 0 {
                require_assessment_permission(authenticated, "assessments:read")?;
                let Json(mut value) = acceptance(
                    State(state.clone()),
                    authenticated.clone(),
                    Path(task_id.clone()),
                )
                .await?;
                value["assessment_id"] = json!(task_id);
                return Ok(value);
            }
            require_assessment_permission(authenticated, "assessments:write")?;
            let Json(value) = save_acceptance(
                State(state.clone()),
                authenticated.clone(),
                Path((task_id.clone(), criterion)),
                Json(arguments.clone()),
            )
            .await?;
            Ok(value)
        }
        "assessment_plan_notes" => {
            if let Some(body) = arguments.get("body").and_then(Value::as_str) {
                require_assessment_permission(authenticated, "assessments:write")?;
                let body = body.trim();
                if body.chars().count() > 8000 {
                    return Err(ApiError::BadRequest(
                        "plan notes must not exceed 8000 characters".into(),
                    ));
                }
                let current = sqlx::query_scalar::<_, i64>(
                    "SELECT revision FROM deep_assessment_plan_notes WHERE task_id = ?",
                )
                .bind(&task_id)
                .fetch_optional(state.db.pool())
                .await
                .map_err(DatabaseError::from)?
                .unwrap_or_default();
                let expected = arguments
                    .get("revision")
                    .and_then(Value::as_i64)
                    .unwrap_or(current);
                if arguments.get("revision").is_some() && expected != current {
                    return Err(ApiError::Conflict("plan notes revision changed".into()));
                }
                sqlx::query(
                    "INSERT INTO deep_assessment_plan_notes (task_id, revision, body, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT(task_id) DO UPDATE SET revision = excluded.revision, body = excluded.body, updated_at = excluded.updated_at",
                )
                .bind(&task_id)
                .bind(current + 1)
                .bind(body)
                .bind(now())
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                return Ok(json!({
                    "assessment_id": task_id,
                    "revision": current + 1,
                    "body": body,
                    "saved": true,
                }));
            }
            require_assessment_permission(authenticated, "assessments:read")?;
            let row = sqlx::query(
                "SELECT revision, body, updated_at FROM deep_assessment_plan_notes WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "revision": row.as_ref().map_or(0, |row| row.get::<i64, _>("revision")),
                "body": row.as_ref().map_or(String::new(), |row| row.get::<String, _>("body")),
                "updated_at": row.and_then(|row| row.try_get::<Option<String>, _>("updated_at").ok().flatten()),
            }))
        }
        "assessment_upsert_hypothesis" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            let id = assessment_text(arguments, "id");
            let target_id = if id.is_empty() {
                format!("hyp-{}", uuid::Uuid::new_v4().simple())
            } else {
                id
            };
            let existing = sqlx::query(
                "SELECT hypothesis, direction, status, close_reason, new_evidence, reopen_reason, updated_round FROM deep_assessment_hypotheses WHERE task_id = ? AND id = ?",
            )
            .bind(&task_id)
            .bind(&target_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let hypothesis = {
                let value = assessment_text(arguments, "hypothesis");
                if value.is_empty() {
                    existing
                        .as_ref()
                        .map_or(String::new(), |row| row.get::<String, _>("hypothesis"))
                } else {
                    value
                }
            };
            if hypothesis.trim().is_empty() {
                return Err(ApiError::BadRequest("hypothesis is required".into()));
            }
            let direction = {
                let value = assessment_text(arguments, "direction");
                if value.is_empty() {
                    existing
                        .as_ref()
                        .map_or(String::new(), |row| row.get::<String, _>("direction"))
                } else {
                    value
                }
            };
            let status = {
                let value = assessment_text(arguments, "status").to_ascii_lowercase();
                if value.is_empty() {
                    existing
                        .as_ref()
                        .map_or("open".to_owned(), |row| row.get::<String, _>("status"))
                } else {
                    value
                }
            };
            if !matches!(status.as_str(), "open" | "closed") {
                return Err(ApiError::BadRequest(
                    "hypothesis status must be open or closed".into(),
                ));
            }
            let close_reason = assessment_text(arguments, "close_reason");
            let new_evidence = assessment_text(arguments, "new_evidence");
            let reopen_reason = assessment_text(arguments, "reopen_reason");
            if status == "closed" && close_reason.is_empty() {
                return Err(ApiError::BadRequest(
                    "close_reason is required when closing a hypothesis".into(),
                ));
            }
            let was_closed = existing
                .as_ref()
                .is_some_and(|row| row.get::<String, _>("status") == "closed");
            if was_closed
                && status == "open"
                && (new_evidence.is_empty() || reopen_reason.is_empty())
            {
                return Err(ApiError::BadRequest(
                    "reopening a closed hypothesis requires new_evidence and reopen_reason".into(),
                ));
            }
            let updated_round = task["rounds"].as_i64().unwrap_or_default();
            sqlx::query(
                "INSERT INTO deep_assessment_hypotheses (id, task_id, hypothesis, direction, status, close_reason, new_evidence, reopen_reason, updated_round, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET hypothesis = excluded.hypothesis, direction = excluded.direction, status = excluded.status, close_reason = excluded.close_reason, new_evidence = excluded.new_evidence, reopen_reason = excluded.reopen_reason, updated_round = excluded.updated_round, updated_at = excluded.updated_at",
            )
            .bind(&target_id)
            .bind(&task_id)
            .bind(&hypothesis)
            .bind(&direction)
            .bind(&status)
            .bind(&close_reason)
            .bind(&new_evidence)
            .bind(&reopen_reason)
            .bind(updated_round)
            .bind(now())
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "id": target_id,
                "hypothesis": hypothesis,
                "direction": direction,
                "status": status,
                "close_reason": close_reason,
                "new_evidence": new_evidence,
                "reopen_reason": reopen_reason,
            }))
        }
        "assessment_record_capability" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            let id = assessment_text(arguments, "id");
            let target_id = if id.is_empty() {
                format!("cap-{}", uuid::Uuid::new_v4().simple())
            } else {
                id
            };
            let status = assessment_text(arguments, "status").to_ascii_lowercase();
            let status = if status.is_empty() {
                "held".to_owned()
            } else {
                status
            };
            if !matches!(status.as_str(), "held" | "required" | "closed") {
                return Err(ApiError::BadRequest(
                    "capability status must be held, required or closed".into(),
                ));
            }
            let holder = assessment_required(arguments, "holder")?;
            let verb = assessment_required(arguments, "verb")?;
            let object = assessment_required(arguments, "object")?;
            let evidence_note = assessment_required(arguments, "evidence_note")?;
            let confidence = assessment_text(arguments, "confidence").to_ascii_lowercase();
            let confidence = if confidence.is_empty() {
                "inferred".to_owned()
            } else {
                confidence
            };
            if !matches!(confidence.as_str(), "observed" | "inferred") {
                return Err(ApiError::BadRequest(
                    "confidence must be observed or inferred".into(),
                ));
            }
            let proving_ids = assessment_strings(arguments, "proving_ids");
            let mut valid_proofs = Vec::new();
            for id in &proving_ids {
                if completed_receipt_exists(state, &task_id, id).await?
                    || observed_fact_exists(state, &task_id, id).await?
                {
                    valid_proofs.push(id.clone());
                }
            }
            let verified = confidence == "observed"
                && !proving_ids.is_empty()
                && valid_proofs.len() == proving_ids.len();
            let asset_ids = assessment_strings(arguments, "asset_ids");
            sqlx::query(
                "INSERT INTO deep_assessment_capabilities (id, task_id, step_id, status, holder, verb, object, precondition, evidence_note, confidence, verified, proving_json, assets_json, close_reason, updated_at) VALUES (?, ?, '', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET status = excluded.status, holder = excluded.holder, verb = excluded.verb, object = excluded.object, precondition = excluded.precondition, evidence_note = excluded.evidence_note, confidence = excluded.confidence, verified = excluded.verified, proving_json = excluded.proving_json, assets_json = excluded.assets_json, close_reason = excluded.close_reason, updated_at = excluded.updated_at",
            )
            .bind(&target_id)
            .bind(&task_id)
            .bind(&status)
            .bind(&holder)
            .bind(&verb)
            .bind(&object)
            .bind(assessment_text(arguments, "precondition"))
            .bind(&evidence_note)
            .bind(&confidence)
            .bind(i64::from(verified))
            .bind(json!(valid_proofs).to_string())
            .bind(json!(asset_ids).to_string())
            .bind(assessment_text(arguments, "close_reason"))
            .bind(now())
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "id": target_id,
                "status": status,
                "verified": verified,
                "valid_proving_ids": valid_proofs,
                "invalid_proving_ids": proving_ids.into_iter().filter(|id| !valid_proofs.contains(id)).collect::<Vec<_>>(),
            }))
        }
        "assessment_anchor_assets" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            let asset_ids = assessment_strings(arguments, "asset_ids");
            let mut linked = 0_usize;
            let mut missing = Vec::new();
            for asset_id in asset_ids {
                let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM assets WHERE id = ?")
                    .bind(&asset_id)
                    .fetch_one(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
                if exists == 0 {
                    missing.push(asset_id);
                    continue;
                }
                let result = sqlx::query(
                    "INSERT OR IGNORE INTO deep_assessment_assets (task_id, asset_id) VALUES (?, ?)",
                )
                .bind(&task_id)
                .bind(&asset_id)
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                linked += result.rows_affected() as usize;
            }
            sqlx::query(
                "UPDATE deep_assessment_changes SET version = version + 1 WHERE task_id = ?",
            )
            .bind(&task_id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "linked": linked,
                "missing": missing,
            }))
        }
        "assessment_fact" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            let confidence = assessment_required(arguments, "confidence")?.to_ascii_lowercase();
            if !matches!(confidence.as_str(), "observed" | "inferred") {
                return Err(ApiError::BadRequest(
                    "confidence must be observed or inferred".into(),
                ));
            }
            let summary = assessment_required(arguments, "summary")?;
            let body = assessment_required(arguments, "body")?;
            let evidence = assessment_strings(arguments, "evidence");
            let step_id = assessment_step_for_conversation(state, &task_id, conversation_id)
                .await?
                .unwrap_or_default();
            if confidence == "observed" {
                if evidence.is_empty() {
                    return Err(ApiError::BadRequest(
                        "observed facts require at least one completed receipt ID".into(),
                    ));
                }
                if step_id.is_empty() {
                    return Err(ApiError::BadRequest(
                        "cannot determine the current assessment intent for this conversation"
                            .into(),
                    ));
                }
                canonical_assessment_receipts(state, &task_id, &step_id, &evidence).await?;
            } else {
                let sources = assessment_strings(arguments, "source_ids");
                if evidence.is_empty() && sources.is_empty() {
                    return Err(ApiError::BadRequest(
                        "inferred facts require evidence or source_ids".into(),
                    ));
                }
            }
            let fact_id = format!("fact-{}", uuid::Uuid::new_v4().simple());
            let assets = assessment_strings(arguments, "asset_ids");
            let sources = assessment_strings(arguments, "source_ids");
            let created_at = now();
            sqlx::query(
                "INSERT INTO deep_assessment_facts (id, task_id, step_id, confidence, summary, body, evidence_json, assets_json, sources_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&fact_id)
            .bind(&task_id)
            .bind(&step_id)
            .bind(&confidence)
            .bind(&summary)
            .bind(&body)
            .bind(json!(evidence).to_string())
            .bind(json!(assets).to_string())
            .bind(json!(sources).to_string())
            .bind(&created_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let criteria = arguments
                .get("criteria")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_i64)
                        .filter(|value| *value > 0)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let criterion_count = task_criteria(&task).len() as i64;
            for criterion in &criteria {
                if *criterion > criterion_count {
                    continue;
                }
                let mapping = sqlx::query_scalar::<_, String>(
                    "SELECT mapping FROM deep_assessment_acceptance WHERE task_id = ? AND criterion = ?",
                )
                .bind(&task_id)
                .bind(*criterion)
                .fetch_optional(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                let mut value = mapping
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .unwrap_or_else(|| json!({"fact_ids": [], "receipt_ids": [], "needs_review": false, "review_note": "", "source": "agent"}));
                if value["source"].as_str() == Some("manual") {
                    continue;
                }
                let mut fact_ids = value["fact_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if !fact_ids.iter().any(|id| id == &fact_id) {
                    fact_ids.push(fact_id.clone());
                }
                fact_ids.truncate(32);
                value["fact_ids"] = json!(fact_ids);
                value["source"] = json!("agent");
                if confidence != "observed" {
                    value["needs_review"] = json!(true);
                }
                sqlx::query(
                    "INSERT INTO deep_assessment_acceptance (task_id, criterion, revision, mapping) VALUES (?, ?, 1, ?) ON CONFLICT(task_id, criterion) DO UPDATE SET revision = deep_assessment_acceptance.revision + 1, mapping = excluded.mapping",
                )
                .bind(&task_id)
                .bind(*criterion)
                .bind(value.to_string())
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
            }
            sqlx::query(
                "UPDATE deep_assessment_changes SET version = version + 1 WHERE task_id = ?",
            )
            .bind(&task_id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "fact_id": fact_id,
                "confidence": confidence,
                "created_at": created_at,
                "bound_criteria": criteria,
            }))
        }
        "assessment_endpoint" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            require_assessment_permission(authenticated, "asset:write")?;
            let asset_id = assessment_required(arguments, "asset_id")?;
            let linked: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_assets WHERE task_id = ? AND asset_id = ?",
            )
            .bind(&task_id)
            .bind(&asset_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if linked == 0 {
                return Err(ApiError::BadRequest(
                    "asset is not anchored to this assessment".into(),
                ));
            }
            let method = assessment_required(arguments, "method")?.to_ascii_uppercase();
            let path = assessment_required(arguments, "path")?;
            if !path.starts_with('/') || path.contains('?') || path.contains('#') {
                return Err(ApiError::BadRequest(
                    "endpoint path must be a relative path without query or fragment".into(),
                ));
            }
            let title = assessment_text(arguments, "title");
            let created_at = now();
            let endpoint_id = format!("ep-{}", uuid::Uuid::new_v4().simple());
            sqlx::query(
                "INSERT INTO asset_endpoints (id, asset_id, method, path, title, first_seen_at, last_seen_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(asset_id, method, path) DO UPDATE SET title = CASE WHEN excluded.title = '' THEN asset_endpoints.title ELSE excluded.title END, last_seen_at = excluded.last_seen_at",
            )
            .bind(&endpoint_id)
            .bind(&asset_id)
            .bind(&method)
            .bind(&path)
            .bind(&title)
            .bind(&created_at)
            .bind(&created_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let endpoint_id = sqlx::query_scalar::<_, String>(
                "SELECT id FROM asset_endpoints WHERE asset_id = ? AND method = ? AND path = ?",
            )
            .bind(&asset_id)
            .bind(&method)
            .bind(&path)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let evidence = assessment_strings(arguments, "evidence");
            let mut linked_evidence = Vec::new();
            for fact_id in evidence {
                if observed_fact_exists(state, &task_id, &fact_id).await? {
                    sqlx::query(
                        "INSERT OR IGNORE INTO deep_assessment_endpoint_evidence (endpoint_id, fact_id) VALUES (?, ?)",
                    )
                    .bind(&endpoint_id)
                    .bind(&fact_id)
                    .execute(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
                    linked_evidence.push(fact_id);
                }
            }
            Ok(json!({
                "assessment_id": task_id,
                "endpoint_id": endpoint_id,
                "asset_id": asset_id,
                "method": method,
                "path": path,
                "linked_fact_ids": linked_evidence,
            }))
        }
        "record_coverage" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            let surface = assessment_required(arguments, "surface")?;
            let risk_area = assessment_required(arguments, "risk_area")?;
            let outcome = assessment_required(arguments, "outcome")?.to_ascii_lowercase();
            if !matches!(
                outcome.as_str(),
                "reported" | "no_issue_found" | "ruled_out" | "not_applicable" | "needs_follow_up"
            ) {
                return Err(ApiError::BadRequest("invalid coverage outcome".into()));
            }
            let evidence = assessment_text(arguments, "evidence");
            let reason = assessment_text(arguments, "reason");
            if outcome == "no_issue_found"
                && !(completed_receipt_exists(state, &task_id, &evidence).await?
                    || observed_fact_exists(state, &task_id, &evidence).await?)
            {
                return Err(ApiError::BadRequest(
                    "no_issue_found requires a completed original receipt ID or observed fact ID"
                        .into(),
                ));
            }
            if matches!(outcome.as_str(), "ruled_out" | "not_applicable") && reason.is_empty() {
                return Err(ApiError::BadRequest(
                    "ruled_out and not_applicable require reason".into(),
                ));
            }
            if is_route_discovery_risk_area(&risk_area)
                && matches!(outcome.as_str(), "no_issue_found" | "ruled_out")
            {
                validate_discovery_gate_for_surface(state, &task_id, &surface).await?;
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_coverage WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM deep_assessment_coverage WHERE task_id = ? AND surface = ? AND risk_area = ?",
            )
            .bind(&task_id)
            .bind(&surface)
            .bind(&risk_area)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if exists == 0 && count >= 2000 {
                return Err(ApiError::BadRequest(
                    "coverage limit of 2000 keys reached".into(),
                ));
            }
            let updated_at = now();
            let step_id = assessment_text(arguments, "step_id");
            sqlx::query(
                "INSERT INTO deep_assessment_coverage (task_id, surface, risk_area, outcome, evidence, reason, step_id, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(task_id, surface, risk_area) DO UPDATE SET outcome = excluded.outcome, evidence = excluded.evidence, reason = excluded.reason, step_id = excluded.step_id, updated_at = excluded.updated_at",
            )
            .bind(&task_id)
            .bind(&surface)
            .bind(&risk_area)
            .bind(&outcome)
            .bind(&evidence)
            .bind(&reason)
            .bind(&step_id)
            .bind(&updated_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            sqlx::query(
                "INSERT INTO deep_assessment_coverage_history (task_id, surface, risk_area, outcome, evidence, reason, step_id, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&task_id)
            .bind(&surface)
            .bind(&risk_area)
            .bind(&outcome)
            .bind(&evidence)
            .bind(&reason)
            .bind(&step_id)
            .bind(&updated_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "surface": surface,
                "risk_area": risk_area,
                "outcome": outcome,
                "saved": true,
            }))
        }
        "assessment_record_discovery" => {
            require_assessment_permission(authenticated, "assessments:write")?;
            let surface = assessment_required(arguments, "surface")?;
            let wordlist = assessment_text(arguments, "wordlist");
            let entries_tested = arguments
                .get("entries_tested")
                .and_then(Value::as_i64)
                .unwrap_or_default()
                .max(0);
            let nested_paths = assessment_strings(arguments, "nested_paths");
            let parameters = assessment_strings(arguments, "parameters_tested");
            let methods = assessment_strings(arguments, "method_matrix");
            let static_docs = assessment_strings(arguments, "static_docs_js");
            let evidence = assessment_text(arguments, "evidence_receipt_id");
            let complete = !wordlist.trim().is_empty()
                && entries_tested >= 50
                && completed_receipt_exists(state, &task_id, &evidence).await?
                && !nested_paths.is_empty()
                && !parameters.is_empty()
                && methods.len() >= 2
                && !static_docs.is_empty();
            sqlx::query(
                "INSERT INTO deep_assessment_discovery_artifacts (task_id, surface, host, wordlist, entries_tested, nested_paths_json, parameters_tested_json, method_matrix_json, static_docs_js_json, evidence_receipt_id, step_id, updated_at) VALUES (?, ?, '', ?, ?, ?, ?, ?, ?, ?, '', ?) ON CONFLICT(task_id, surface) DO UPDATE SET wordlist = excluded.wordlist, entries_tested = excluded.entries_tested, nested_paths_json = excluded.nested_paths_json, parameters_tested_json = excluded.parameters_tested_json, method_matrix_json = excluded.method_matrix_json, static_docs_js_json = excluded.static_docs_js_json, evidence_receipt_id = excluded.evidence_receipt_id, updated_at = excluded.updated_at",
            )
            .bind(&task_id)
            .bind(&surface)
            .bind(&wordlist)
            .bind(entries_tested)
            .bind(json!(nested_paths).to_string())
            .bind(json!(parameters).to_string())
            .bind(json!(methods).to_string())
            .bind(json!(static_docs).to_string())
            .bind(&evidence)
            .bind(now())
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let missing = [
                (wordlist.trim().is_empty()).then_some("wordlist"),
                (entries_tested < 50).then_some("entries_tested>=50"),
                (!completed_receipt_exists(state, &task_id, &evidence).await?)
                    .then_some("evidence_receipt_id"),
                (nested_paths.is_empty()).then_some("nested_paths"),
                (parameters.is_empty()).then_some("parameters_tested"),
                (methods.len() < 2).then_some("method_matrix>=2"),
                (static_docs.is_empty()).then_some("static_docs_js"),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            Ok(json!({
                "assessment_id": task_id,
                "surface": surface,
                "complete": complete,
                "missing": missing,
            }))
        }
        "assessment_review_finding" => {
            require_assessment_permission(authenticated, "assessments:read")?;
            require_assessment_permission(authenticated, "assessments:write")?;
            require_assessment_permission(authenticated, "vulnerability:read")?;
            require_assessment_permission(authenticated, "vulnerability:write")?;
            let finding_id = assessment_required(arguments, "finding_id")?;
            let verdict = assessment_required(arguments, "verdict")?.to_ascii_lowercase();
            if !matches!(verdict.as_str(), "confirmed" | "refuted" | "inconclusive") {
                return Err(ApiError::BadRequest(
                    "verdict must be confirmed, refuted or inconclusive".into(),
                ));
            }
            let reason = assessment_required(arguments, "reason")?;
            let evidence = assessment_strings(arguments, "evidence");
            if evidence.is_empty() {
                return Err(ApiError::BadRequest("evidence is required".into()));
            }
            let linked = sqlx::query_as::<_, (String, String)>(
                "SELECT step_id, conversation_id FROM vulnerability_assessment_sources WHERE assessment_id = ? AND vulnerability_id = ?",
            )
            .bind(&task_id)
            .bind(&finding_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            let Some((origin_step, source_conversation_id)) = linked else {
                return Err(ApiError::BadRequest(
                    "finding does not belong to this assessment".into(),
                ));
            };
            let current_step = assessment_step_for_conversation(state, &task_id, conversation_id)
                .await?
                .ok_or_else(|| {
                    ApiError::BadRequest(
                        "cannot determine the current review intent from this conversation".into(),
                    )
                })?;
            if current_step == origin_step {
                return Err(ApiError::BadRequest(
                    "independent review must be executed by another intent; the reporting conversation cannot self-confirm".into(),
                ));
            }
            let step_running = task["steps"].as_array().is_some_and(|steps| {
                steps.iter().any(|step| {
                    step["id"].as_str() == Some(current_step.as_str())
                        && step["status"].as_str() == Some("running")
                })
            });
            if !step_running {
                return Err(ApiError::BadRequest("review intent is not running".into()));
            }
            let canonical_evidence =
                canonical_assessment_receipts(state, &task_id, &current_step, &evidence).await?;
            if verdict == "refuted" {
                for field in [
                    "reachability",
                    "preconditions",
                    "reproducibility",
                    "scope",
                    "impact",
                ] {
                    if assessment_text(arguments, field).is_empty() {
                        return Err(ApiError::BadRequest(format!(
                            "refuted verdict requires {field}"
                        )));
                    }
                }
                if arguments.get("control_reachable").and_then(Value::as_bool) != Some(true)
                    || arguments.get("mechanism_invalid").and_then(Value::as_bool) != Some(true)
                {
                    return Err(ApiError::BadRequest(
                        "refuted verdict requires control_reachable=true and mechanism_invalid=true".into(),
                    ));
                }
            }
            let review_id = format!("review-{}", uuid::Uuid::new_v4().simple());
            let created_at = now();
            sqlx::query(
                "INSERT INTO deep_assessment_finding_reviews (id, vulnerability_id, task_id, step_id, verdict, reason, evidence_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&review_id)
            .bind(&finding_id)
            .bind(&task_id)
            .bind(&current_step)
            .bind(&verdict)
            .bind(&reason)
            .bind(json!(&canonical_evidence).to_string())
            .bind(&created_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            if matches!(verdict.as_str(), "confirmed" | "refuted") {
                let status = if verdict == "refuted" {
                    "false_positive"
                } else {
                    "confirmed"
                };
                sqlx::query(
                    "UPDATE vulnerabilities SET status = ?, updated_at = ? WHERE id = ? AND status NOT IN ('fixed', 'ignored')",
                )
                .bind(status)
                .bind(&created_at)
                .bind(&finding_id)
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
            }
            sqlx::query(
                "INSERT OR IGNORE INTO deep_assessment_nodes (task_id, id, step_id, kind, state, title, body, source, updated_round, updated_at) SELECT ?, ?, ?, 'finding', ?, title, ?, ?, 0, ? FROM vulnerabilities WHERE id = ?",
            )
            .bind(&task_id)
            .bind(format!("finding:{finding_id}"))
            .bind(&origin_step)
            .bind(&verdict)
            .bind(&reason)
            .bind(json!({"vulnerability_id": finding_id, "evidence": &canonical_evidence}).to_string())
            .bind(&created_at)
            .bind(&finding_id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            sqlx::query(
                "INSERT OR IGNORE INTO deep_assessment_edges (task_id, source_id, target_id, relation) VALUES (?, ?, ?, 'reviews')",
            )
            .bind(&task_id)
            .bind(format!("step:{current_step}"))
            .bind(format!("finding:{finding_id}"))
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            sqlx::query(
                "INSERT INTO vulnerability_quality (vulnerability_id, reachability, preconditions, reproducibility, scope_check, impact_check, control_reachable, mechanism_invalid, blocked_by, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(vulnerability_id) DO UPDATE SET reachability = excluded.reachability, preconditions = excluded.preconditions, reproducibility = excluded.reproducibility, scope_check = excluded.scope_check, impact_check = excluded.impact_check, control_reachable = excluded.control_reachable, mechanism_invalid = excluded.mechanism_invalid, blocked_by = excluded.blocked_by, updated_at = excluded.updated_at",
            )
            .bind(&finding_id)
            .bind(assessment_text(arguments, "reachability"))
            .bind(assessment_text(arguments, "preconditions"))
            .bind(assessment_text(arguments, "reproducibility"))
            .bind(assessment_text(arguments, "scope"))
            .bind(assessment_text(arguments, "impact"))
            .bind(i64::from(arguments.get("control_reachable").and_then(Value::as_bool).unwrap_or(false)))
            .bind(i64::from(arguments.get("mechanism_invalid").and_then(Value::as_bool).unwrap_or(false)))
            .bind(assessment_text(arguments, "blocked_by"))
            .bind(&created_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "assessment_id": task_id,
                "review_id": review_id,
                "finding_id": finding_id,
                "verdict": verdict,
                "created_at": created_at,
                "step_id": current_step,
                "source_conversation_id": source_conversation_id,
            }))
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported assessment tool: {name}"
        ))),
    }
}

fn assessment_intent_tool_name(name: &str) -> bool {
    matches!(
        name,
        "assessment_intents"
            | "assessment_assets"
            | "assessment_facts"
            | "assessment_findings"
            | "assessment_coverage_ledger"
            | "assessment_hypotheses"
            | "assessment_capabilities"
            | "assessment_credentials"
            | "assessment_acceptance"
            | "assessment_plan_notes"
            | "assessment_upsert_hypothesis"
            | "assessment_record_capability"
            | "assessment_anchor_assets"
            | "assessment_fact"
            | "assessment_endpoint"
            | "record_coverage"
            | "assessment_record_discovery"
            | "assessment_review_finding"
    )
}

pub(crate) async fn execute_tool(
    state: &AppState,
    session: crate::auth::Session,
    name: &str,
    arguments: &Value,
    conversation_id: &str,
) -> Result<Value, ApiError> {
    let authenticated = Authenticated(session);
    let state_for_call = state.clone();
    if assessment_intent_tool_name(name) {
        return execute_assessment_intent_tool(
            state,
            &authenticated,
            name,
            arguments,
            conversation_id,
        )
        .await;
    }
    match name {
        "deep_assessment_list" => {
            if !authenticated.0.has_permission("assessments:read") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:read".into(),
                ));
            }
            let query = AssessmentQuery {
                status: arguments
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                q: arguments
                    .get("keyword")
                    .or_else(|| arguments.get("q"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                archived: if arguments
                    .get("archived")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    "true".into()
                } else {
                    "false".into()
                },
                limit: arguments.get("limit").and_then(Value::as_i64).unwrap_or(20),
                offset: arguments.get("offset").and_then(Value::as_i64).unwrap_or(0),
                ..Default::default()
            };
            list(State(state_for_call), authenticated, Query(query))
                .await
                .map(|response| response.0)
        }
        "deep_assessment_review" => {
            if !authenticated.0.has_permission("assessments:read") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:read".into(),
                ));
            }
            let assessment_id = arguments
                .get("assessment_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("assessment_id is required".into()))?
                .to_owned();
            let task = get(
                State(state_for_call.clone()),
                authenticated.clone(),
                Path(assessment_id.clone()),
                Query(AssessmentQuery::default()),
            )
            .await?
            .0;
            let intents = intents(
                State(state_for_call.clone()),
                authenticated.clone(),
                Path(assessment_id.clone()),
                Query(AssessmentQuery::default()),
            )
            .await?
            .0;
            let coverage = coverage(
                State(state_for_call.clone()),
                authenticated.clone(),
                Path(assessment_id.clone()),
            )
            .await?
            .0;
            let acceptance = acceptance(
                State(state_for_call.clone()),
                authenticated.clone(),
                Path(assessment_id.clone()),
            )
            .await?
            .0;
            let findings = findings(
                State(state_for_call.clone()),
                authenticated.clone(),
                Path(assessment_id.clone()),
            )
            .await?
            .0;
            let ledger = ledger(
                State(state_for_call),
                authenticated,
                Path(assessment_id.clone()),
            )
            .await?
            .0;
            let step_offset = arguments
                .get("step_offset")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let mut review_task = task["task"].clone();
            if let Some(steps) = review_task["steps"].as_array().cloned() {
                let page = steps.into_iter().skip(step_offset).collect::<Vec<_>>();
                review_task["steps_page"] = json!(page);
                review_task["step_offset"] = json!(step_offset);
            }
            Ok(json!({
                "task": review_task,
                "intents": intents,
                "coverage": coverage,
                "acceptance": acceptance,
                "findings": findings,
                "ledger": ledger,
                "stall": task["stall"],
            }))
        }
        "deep_assessment_create" => {
            if !authenticated.0.has_permission("assessments:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:write".into(),
                ));
            }
            let auto_start = arguments
                .get("auto_start")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if auto_start && !authenticated.0.has_permission("agent:execute") {
                return Err(ApiError::Forbidden(
                    "missing permission: agent:execute".into(),
                ));
            }
            let mut payload = arguments.clone();
            if let Some(object) = payload.as_object_mut() {
                object.remove("auto_start");
            }
            let (_, Json(created)) = create(
                State(state_for_call.clone()),
                authenticated.clone(),
                Json(payload),
            )
            .await?;
            let task_id = created["task"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if auto_start && !task_id.is_empty() {
                let revision = created["task"]["revision"].as_i64().unwrap_or(0);
                let Json(steered) = control(
                    State(state_for_call),
                    authenticated,
                    Path((task_id.clone(), "start".into())),
                    Json(json!({ "revision": revision })),
                )
                .await?;
                return Ok(json!({
                    "task_id": task_id,
                    "task": steered["task"],
                    "started": true,
                }));
            }
            Ok(json!({
                "task_id": task_id,
                "task": created["task"],
                "started": false,
            }))
        }
        "deep_assessment_steer" => {
            if !authenticated.0.has_permission("assessments:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: assessments:write".into(),
                ));
            }
            let assessment_id = arguments
                .get("assessment_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("assessment_id is required".into()))?
                .to_owned();
            let action = arguments
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("action is required".into()))?
                .to_ascii_lowercase();
            if matches!(
                action.as_str(),
                "start" | "continue_stopped" | "reopen" | "resolve_deadlock" | "add_intent"
            ) && !authenticated.0.has_permission("agent:execute")
            {
                return Err(ApiError::Forbidden(
                    "missing permission: agent:execute".into(),
                ));
            }
            let revision = if let Some(value) = arguments.get("revision").and_then(Value::as_i64) {
                value
            } else {
                let (task, _) = assessment_row(state, &authenticated, &assessment_id).await?;
                task["revision"].as_i64().unwrap_or_default()
            };
            let mut payload = arguments.clone();
            payload["revision"] = json!(revision);
            control(
                State(state_for_call),
                authenticated,
                Path((assessment_id, action)),
                Json(payload),
            )
            .await
            .map(|response| response.0)
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported deep assessment tool: {name}"
        ))),
    }
}
