use super::*;

const EXECUTION_ACCESS_SQL: &str = r#"
    (? = 'all'
     OR COALESCE(owner_user_id, '') = ?
     OR (
         COALESCE(conversation_id, '') != ''
         AND EXISTS (
             SELECT 1 FROM conversations c
             LEFT JOIN projects p ON p.id = c.project_id
             WHERE c.id = tool_executions.conversation_id
               AND (
                   COALESCE(c.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments ca
                       WHERE ca.user_id = ? AND ca.resource_type = 'conversation'
                         AND ca.resource_id = c.id
                   )
                   OR COALESCE(p.owner_user_id, '') = ?
                   OR EXISTS (
                       SELECT 1 FROM rbac_resource_assignments pa
                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                         AND pa.resource_id = p.id
                   )
               )
         )
     ))
"#;

pub(super) async fn conversation_plan_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "chat:read")?;
    ensure_conversation_access(&state, &authenticated, &id).await?;
    let mut response = state
        .runtime
        .coordination()
        .plan_board(&id)
        .map_err(|error| ApiError::Internal(error.to_string()))?
        .map(|board| board.summary())
        .unwrap_or_else(|| {
            json!({
                "tasks": [],
                "total": 0,
                "completed": 0,
                "inProgress": 0,
                "pending": 0,
                "activeStep": 0,
                "allCompleted": false
            })
        });
    let running = state
        .runtime
        .list_runs()
        .iter()
        .any(|run| run.conversation_id == id && run.status == "running");
    response["running"] = json!(running);
    let active_executions = if running {
        let rows = sqlx::query(
            r#"
            SELECT id, tool_name, COALESCE(partial_output, '') AS partial_output
            FROM tool_executions
            WHERE conversation_id = ?
              AND status = 'running'
            ORDER BY start_time DESC
            LIMIT 12
            "#,
        )
        .bind(&id)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        rows.into_iter()
            .map(|row| {
                json!({
                    "id": row.get::<String, _>("id"),
                    "toolName": row.get::<String, _>("tool_name"),
                    "partialOutput": row.get::<String, _>("partial_output"),
                })
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    response["activeExecutions"] = json!(active_executions);
    Ok(Json(response))
}

pub(super) async fn cancel_monitor_execution(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:write")?;
    let conversation_id = sqlx::query_scalar::<_, Option<String>>(&format!(
        "SELECT conversation_id FROM tool_executions WHERE id = ? AND {EXECUTION_ACCESS_SQL}"
    ))
    .bind(&id)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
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

pub(super) async fn delete_monitor_executions(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:delete")?;
    let ids = string_ids(&payload, "ids")?;
    let mut deleted = 0_u64;
    for id in ids {
        let exists = sqlx::query_scalar::<_, i64>(&format!(
            "SELECT COUNT(*) FROM tool_executions WHERE id = ? AND {EXECUTION_ACCESS_SQL}"
        ))
        .bind(&id)
        .bind(&authenticated.0.scope)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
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

pub(super) async fn batch_monitor_execution_names(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "monitor:read")?;
    let ids = string_ids(&payload, "ids")?;
    let mut result = serde_json::Map::new();
    for id in ids {
        let row = sqlx::query(&format!(
            "SELECT tool_name, status FROM tool_executions WHERE id = ? AND {EXECUTION_ACCESS_SQL}"
        ))
        .bind(&id)
        .bind(&authenticated.0.scope)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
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

pub(super) async fn monitor_calls_timeline(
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
    let rows = sqlx::query(&format!(
        "SELECT strftime(?, start_time) AS bucket, COUNT(*) AS total, SUM(CASE WHEN status IN ('failed','timeout','cancelled') THEN 1 ELSE 0 END) AS failed, SUM(CASE WHEN status = 'blocked' THEN 1 ELSE 0 END) AS blocked FROM tool_executions WHERE start_time >= datetime('now', ?) AND {EXECUTION_ACCESS_SQL} GROUP BY bucket ORDER BY bucket ASC"
    ))
    .bind(bucket)
    .bind(modifier)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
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

