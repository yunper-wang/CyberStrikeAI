use super::*;

pub(super) async fn list_conversations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListConversationsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let limit = query.limit.unwrap_or(50).clamp(1, 1000);
    let offset = query.offset.unwrap_or(0).max(0);
    let search = query.search.unwrap_or_default();
    let project = query.project_id.unwrap_or_default();
    let project_unassigned = query.project_unassigned.unwrap_or(false);
    let sort_by = query.sort_by.unwrap_or_default();
    let grouped = query.group_by_project.as_deref() == Some("1");
    let (mut conversations, total) = state
        .db
        .list_conversations(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            limit,
            offset,
            search.trim(),
            project.trim(),
            project_unassigned,
            sort_by.trim(),
        )
        .await?;
    if conversations.is_empty() {
        conversations = Vec::new();
    }
    let mut response = json!({
        "conversations": conversations,
        "total": total,
        "limit": limit,
        "offset": offset,
    });
    if grouped {
        response["projectGroups"] = json!(
            state
                .db
                .list_conversation_project_groups(
                    &authenticated.0.user.id,
                    &authenticated.0.scope,
                    search.trim(),
                )
                .await?
        );
    }
    Ok(Json(response))
}

pub(super) async fn create_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<CreateConversationRequest>,
) -> Result<Json<Conversation>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    let project_id = payload.project_id.unwrap_or_default();
    ensure_project_access(&state, &authenticated.0, project_id.trim()).await?;
    let conversation = state
        .db
        .create_conversation(
            &authenticated.0.user.id,
            payload.title.as_deref().unwrap_or(""),
            project_id.trim(),
        )
        .await?;
    Ok(Json(conversation))
}

pub(super) async fn get_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Conversation>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let conversation = state
        .db
        .get_conversation(&id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    Ok(Json(conversation))
}

pub(super) async fn update_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateConversationRequest>,
) -> Result<Json<Conversation>, ApiError> {
    require(&authenticated.0, "chat:write")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let title = payload.title.trim();
    if title.is_empty() {
        return Err(ApiError::BadRequest("title must not be empty".into()));
    }
    if !state.db.update_title(&id, title).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    state
        .db
        .get_conversation(&id, true)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))
}

pub(super) async fn delete_conversation(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:delete")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let _ = crate::asm::stop_continuations_for_conversation(
        &state,
        &id,
        "来源对话已删除，不再自动恢复",
    )
    .await;
    if !state.db.delete_conversation(&id).await? {
        return Err(ApiError::NotFound("conversation not found".into()));
    }
    Ok(Json(json!({ "message": "删除成功" })))
}

pub(super) async fn delete_conversation_turn(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<DeleteTurnRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:delete")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    if payload.message_id.trim().is_empty() {
        return Err(ApiError::BadRequest("messageId required".into()));
    }
    let deleted = state
        .db
        .delete_conversation_turn(&id, payload.message_id.trim())
        .await?;
    Ok(Json(json!({
        "deletedMessageIds": deleted,
        "message": "ok",
    })))
}

pub(super) async fn global_token_usage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<TokenUsageQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "dashboard:read")?;
    let (days, limit) = token_usage_window(&query);
    Ok(Json(
        state
            .db
            .token_usage_stats(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                query.conversation_id.as_deref().unwrap_or("").trim(),
                query.project_id.as_deref().unwrap_or("").trim(),
                days,
                limit,
            )
            .await?,
    ))
}

pub(super) async fn conversation_token_usage(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<TokenUsageQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let (days, limit) = token_usage_window(&query);
    Ok(Json(
        state
            .db
            .token_usage_stats(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                &id,
                query.project_id.as_deref().unwrap_or("").trim(),
                days,
                limit,
            )
            .await?,
    ))
}

pub(super) fn token_usage_window(query: &TokenUsageQuery) -> (i64, i64) {
    (
        query.days.unwrap_or(7).clamp(1, 365),
        query.limit.unwrap_or(10).clamp(1, 500),
    )
}

pub(super) async fn message_process_details(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(message_id): Path<String>,
    Query(query): Query<ProcessDetailsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let conversation_id =
        sqlx::query_scalar::<_, String>("SELECT conversation_id FROM messages WHERE id = ?")
            .bind(&message_id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .ok_or_else(|| ApiError::NotFound("message not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);
    let (details, total) = state
        .db
        .message_process_details(&message_id, limit, offset)
        .await?;
    Ok(Json(json!({
        "processDetails": details,
        "total": total,
        "offset": offset,
        "limit": limit,
        "hasMore": offset + limit < total,
    })))
}

pub(super) async fn process_detail(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let detail = state
        .db
        .get_process_detail(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("过程详情不存在".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &detail.conversation_id).await?;
    Ok(Json(json!({ "processDetail": detail })))
}

pub(super) async fn monitor(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<MonitorQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let (executions, total) = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            query.status.as_deref().unwrap_or("").trim(),
            query.tool.as_deref().unwrap_or("").trim(),
            page_size,
            (page - 1) * page_size,
        )
        .await?;
    let (summary, top_tools) = state
        .db
        .tool_stats(&authenticated.0.user.id, &authenticated.0.scope)
        .await?;
    Ok(Json(json!({
        "executions": executions,
        "summary": summary,
        "topTools": top_tools,
        "timestamp": Utc::now().to_rfc3339(),
        "total": total,
        "page": page,
        "pageSize": page_size,
        "totalPages": ((total + page_size - 1) / page_size).max(1),
        "retentionDays": 30,
    })))
}

pub(super) async fn monitor_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let top = query
        .get("top")
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=100).contains(value))
        .unwrap_or(30);
    let (summary, top_tools) = state
        .db
        .tool_stats(&authenticated.0.user.id, &authenticated.0.scope)
        .await?;
    let top_tools = top_tools.into_iter().take(top).collect::<Vec<_>>();
    Ok(Json(json!({ "summary": summary, "topTools": top_tools })))
}

pub(super) async fn monitor_execution(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:read")?;
    let (executions, _) = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "",
            "",
            100_000,
            0,
        )
        .await?;
    let execution = executions
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| ApiError::NotFound("execution not found".into()))?;
    Ok(Json(json!({ "execution": execution })))
}

pub(super) async fn delete_monitor_execution(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "monitor:delete")?;
    let allowed = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            "",
            "",
            100_000,
            0,
        )
        .await?
        .0
        .iter()
        .any(|item| item.id == id);
    if !allowed {
        return Err(ApiError::NotFound("execution not found".into()));
    }
    sqlx::query("DELETE FROM tool_executions WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "success": true })))
}

pub(super) fn audit_filter_from_query(query: &AuditQuery, session: &Session) -> AuditFilter {
    AuditFilter {
        actor: if session.scope == "all" {
            query.actor.clone().unwrap_or_default().trim().to_owned()
        } else {
            session.user.username.clone()
        },
        level: query.level.clone().unwrap_or_default(),
        category: query.category.clone().unwrap_or_default(),
        action: query.action.clone().unwrap_or_default(),
        result: query.result.clone().unwrap_or_default(),
        q: query.q.clone().unwrap_or_default(),
        since: query.since.clone().unwrap_or_default(),
        until: query.until.clone().unwrap_or_default(),
        resource_type: query.resource_type.clone().unwrap_or_default(),
        resource_id: query.resource_id.clone().unwrap_or_default(),
    }
}

pub(super) async fn audit_meta(authenticated: Authenticated) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    Ok(Json(json!({
        "enabled": true,
        "retention_days": 0,
        "default_page_size": 20,
        "max_page_size": 100,
        "max_export": 5000,
    })))
}

pub(super) async fn audit_summary(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let filter = audit_filter_from_query(&query, &authenticated.0);
    Ok(Json(state.db.audit_summary(&filter).await?))
}

pub(super) async fn list_audit_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let filter = audit_filter_from_query(&query, &authenticated.0);
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
    let (logs, total) = state
        .db
        .list_audit_logs(&filter, page_size, (page - 1) * page_size)
        .await?;
    Ok(Json(json!({
        "logs": logs,
        "total": total,
        "page": page,
        "page_size": page_size,
    })))
}

pub(super) async fn export_audit_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let filter = audit_filter_from_query(&query, &authenticated.0);
    let (logs, _) = state.db.list_audit_logs(&filter, 5000, 0).await?;
    Ok(Json(json!({
        "exported_at": Utc::now().to_rfc3339(),
        "logs": logs,
    })))
}

pub(super) async fn get_audit_log(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "audit:read")?;
    let log = state
        .db
        .get_audit_log(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("审计记录不存在".into()))?;
    if authenticated.0.scope != "all" && log.actor != authenticated.0.user.username {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    Ok(Json(json!({ "log": log })))
}

