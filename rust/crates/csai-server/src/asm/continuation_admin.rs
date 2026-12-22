use super::*;
use sqlx::{QueryBuilder, Sqlite};

const ASSIGNED_CONVERSATION_ACCESS: &str = "(owner_user_id = ? OR EXISTS (SELECT 1 FROM conversations c LEFT JOIN projects p ON p.id = c.project_id WHERE c.id = asm_agent_continuations.conversation_id AND (COALESCE(c.owner_user_id, '') = ? OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra WHERE ra.user_id = ? AND ra.resource_type = 'conversation' AND ra.resource_id = c.id) OR COALESCE(p.owner_user_id, '') = ? OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa WHERE pa.user_id = ? AND pa.resource_type = 'project' AND pa.resource_id = p.id))))";

pub async fn list_continuations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let page = query.page.max(1);
    let page_size = if query.page_size <= 0 {
        50
    } else {
        query.page_size.clamp(1, 100)
    };
    let valid_statuses = [
        "waiting",
        "ready",
        "retry",
        "queued",
        "running",
        "completed",
        "agent_consumed",
        "failed",
        "cancelled",
        "user_stopped",
    ];
    let statuses = query
        .status
        .split(',')
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| valid_statuses.contains(&value.as_str()))
        .collect::<Vec<_>>();
    let mut conditions = Vec::<String>::new();
    let mut binds = Vec::<String>::new();
    if !statuses.is_empty() {
        conditions.push(format!(
            "status IN ({})",
            vec!["?"; statuses.len()].join(",")
        ));
        binds.extend(statuses.iter().cloned());
    }
    let search = query.query.trim().to_ascii_lowercase();
    if !search.is_empty() {
        conditions.push(
            "(LOWER(id) LIKE ? OR LOWER(conversation_id) LIKE ? OR LOWER(task_ids_json) LIKE ? OR LOWER(last_error) LIKE ?)"
                .into(),
        );
        let like = format!("%{search}%");
        for _ in 0..4 {
            binds.push(like.clone());
        }
    }
    let scope = authenticated.0.scope.as_str();
    match scope {
        "all" => {}
        "assigned" => {
            conditions.push(ASSIGNED_CONVERSATION_ACCESS.into());
            binds.push(authenticated.0.user.id.clone());
            binds.push(authenticated.0.user.id.clone());
            binds.push(authenticated.0.user.id.clone());
            binds.push(authenticated.0.user.id.clone());
            binds.push(authenticated.0.user.id.clone());
        }
        _ => {
            conditions.push("owner_user_id = ?".into());
            binds.push(authenticated.0.user.id.clone());
        }
    }
    let where_clause = if conditions.is_empty() {
        "1=1".to_owned()
    } else {
        conditions.join(" AND ")
    };
    let count_sql = format!("SELECT COUNT(*) FROM asm_agent_continuations WHERE {where_clause}");
    let mut count_query = sqlx::query_scalar::<_, i64>(&count_sql);
    for value in &binds {
        count_query = count_query.bind(value);
    }
    let total = count_query
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let list_sql = format!(
        "{CONTINUATION_SELECT} WHERE {where_clause} ORDER BY created_at DESC LIMIT ? OFFSET ?"
    );
    let mut list_query = sqlx::query(&list_sql);
    for value in &binds {
        list_query = list_query.bind(value);
    }
    let rows = list_query
        .bind(page_size)
        .bind((page - 1) * page_size)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let parsed = rows
        .iter()
        .map(continuation_from_row)
        .collect::<Vec<_>>();
    let task_ids = parsed
        .iter()
        .flat_map(|item| continuation_task_ids(&item.task_ids_json))
        .collect::<HashSet<_>>();
    let conversation_ids = parsed
        .iter()
        .map(|item| item.conversation_id.clone())
        .filter(|id| !id.is_empty())
        .collect::<HashSet<_>>();
    let mut tasks_by_id = HashMap::new();
    if !task_ids.is_empty() {
        let mut task_query = QueryBuilder::<Sqlite>::new(TASK_SELECT);
        task_query.push(" WHERE id IN (");
        let mut separated = task_query.separated(", ");
        for task_id in &task_ids {
            separated.push_bind(task_id);
        }
        task_query.push(")");
        for task in task_query
            .build()
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
        {
            tasks_by_id.insert(task.get::<String, _>("id"), task);
        }
    }
    let mut conversation_titles = HashMap::new();
    if !conversation_ids.is_empty() {
        let mut conversation_query =
            QueryBuilder::<Sqlite>::new("SELECT id, title FROM conversations WHERE id IN (");
        let mut separated = conversation_query.separated(", ");
        for conversation_id in &conversation_ids {
            separated.push_bind(conversation_id);
        }
        conversation_query.push(")");
        for conversation in conversation_query
            .build()
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
        {
            conversation_titles.insert(
                conversation.get::<String, _>("id"),
                conversation.get::<String, _>("title"),
            );
        }
    }
    let mut items = Vec::with_capacity(rows.len());
    for item in parsed {
        let consumed = continuation_task_set(&item.consumed_task_ids_json);
        let mut tasks = Vec::new();
        for task_id in continuation_task_ids(&item.task_ids_json) {
            let Some(task) = tasks_by_id.get(&task_id) else {
                continue;
            };
            let view = task_json(task);
            tasks.push(json!({
                "id": task.get::<String, _>("id"),
                "remote_task_id": task.get::<String, _>("remote_task_id"),
                "resource_id": task.get::<String, _>("resource_id"),
                "resource_name": task.get::<String, _>("resource_name"),
                "provider": view["provider"],
                "name": task.get::<String, _>("name"),
                "target": task.get::<String, _>("target"),
                "status": task.get::<String, _>("status"),
                "progress": task.get::<i64, _>("progress"),
                "stage": task.get::<String, _>("stage"),
                "consumed_by_agent": consumed.contains(&task_id),
                "execution_profile": view.get("execution_profile").cloned().unwrap_or(Value::Null),
            }));
        }
        let conversation_title = conversation_titles
            .get(&item.conversation_id)
            .cloned()
            .unwrap_or_default();
        let phase = continuation_history_phase(&item, &tasks);
        let interaction_mode = continuation_interaction_mode(&item);
        items.push(json!({
            "id": item.id,
            "conversation_id": item.conversation_id,
            "conversation_title": conversation_title,
            "trigger_source": item.trigger_source,
            "behavior": item.behavior,
            "delivery_mode": item.delivery_mode,
            "interaction_mode": interaction_mode,
            "status": item.status,
            "phase": phase,
            "agent_was_running": item.agent_was_running,
            "attempts": item.attempts,
            "last_error": item.last_error,
            "ready_at": item.ready_at,
            "completed_at": item.completed_at,
            "created_at": item.created_at,
            "updated_at": item.updated_at,
            "consumed_task_ids": continuation_task_ids(&item.consumed_task_ids_json),
            "consumed_at": item.consumed_at,
            "consumed_tool": item.consumed_tool,
            "tasks": tasks,
        }));
    }
    let mut status_conditions = Vec::new();
    let mut status_binds = Vec::new();
    match scope {
        "all" => {}
        "assigned" => {
            status_conditions.push(ASSIGNED_CONVERSATION_ACCESS.to_string());
            status_binds.push(authenticated.0.user.id.clone());
            status_binds.push(authenticated.0.user.id.clone());
            status_binds.push(authenticated.0.user.id.clone());
            status_binds.push(authenticated.0.user.id.clone());
            status_binds.push(authenticated.0.user.id.clone());
        }
        _ => {
            status_conditions.push("owner_user_id = ?".to_string());
            status_binds.push(authenticated.0.user.id.clone());
        }
    }
    let status_where = if status_conditions.is_empty() {
        "1=1".to_owned()
    } else {
        status_conditions.join(" AND ")
    };
    let status_sql = format!(
        "SELECT status, COUNT(*) AS count FROM asm_agent_continuations WHERE {status_where} GROUP BY status"
    );
    let mut status_query = sqlx::query(&status_sql);
    for value in &status_binds {
        status_query = status_query.bind(value);
    }
    let status_rows = status_query
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let mut status_counts = serde_json::Map::new();
    for row in status_rows {
        status_counts.insert(
            row.get::<String, _>("status"),
            json!(row.get::<i64, _>("count")),
        );
    }
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "status_counts": status_counts,
    })))
}

