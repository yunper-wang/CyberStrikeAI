use super::*;

pub(super) async fn list_agent_tasks(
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

pub(super) async fn list_completed_agent_tasks(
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

pub(super) async fn cancel_agent_loop(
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
    let _ = crate::asm::stop_continuations_for_conversation(
        &state,
        conversation_id,
        "用户主动停止来源 Agent 对话，不再自动恢复",
    )
    .await;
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

pub(super) async fn subscribe_agent_task_events(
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
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

pub(super) async fn list_asset_collections(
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

pub(super) async fn get_asset_collection(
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

pub(super) async fn list_asset_facts(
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

pub(super) async fn record_asset_scans(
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

pub(super) fn shared_asset_identity(left: &crate::assets::Asset, right: &crate::assets::Asset) -> bool {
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

pub(super) async fn merge_assets(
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
        if value.is_empty() {
            ids[0].clone()
        } else {
            value
        }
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
    if assets
        .iter()
        .any(|asset| asset.project_id != primary.project_id)
    {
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
    let other_ids = assets
        .iter()
        .map(|asset| asset.id.clone())
        .collect::<Vec<_>>();
    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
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
        .get_asset(
            &primary_id,
            &authenticated.0.user.id,
            &authenticated.0.scope,
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("merged asset not found".into()))?;
    Ok(Json(json!({
        "asset": merged,
        "merged_ids": other_ids,
    })))
}

