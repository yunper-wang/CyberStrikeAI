use super::*;

use std::collections::{BTreeMap, BTreeSet};

use crate::operations::ProcessDetail;

#[allow(clippy::too_many_arguments)]
fn push_synthesized_detail(
    conversation_id: &str,
    message_id: &str,
    sequence: &mut i64,
    event_type: &str,
    message: impl Into<String>,
    data: Value,
    created_at: &str,
    out: &mut Vec<ProcessDetail>,
) {
    *sequence = sequence.saturating_add(1);
    out.push(ProcessDetail {
        id: format!("event-{message_id}-{sequence}"),
        message_id: message_id.to_owned(),
        conversation_id: conversation_id.to_owned(),
        event_type: event_type.to_owned(),
        message: message.into(),
        data,
        created_at: created_at.to_owned(),
    });
}

#[allow(clippy::too_many_arguments)]
fn flush_synthesized_turn(
    conversation_id: &str,
    message_id: &str,
    turn: u32,
    thinking: &mut BTreeMap<u32, String>,
    planning: &mut BTreeMap<u32, String>,
    sequence: &mut i64,
    created_at: &str,
    out: &mut Vec<ProcessDetail>,
) -> Option<usize> {
    if let Some(text) = thinking.remove(&turn)
        && !text.trim().is_empty()
    {
        push_synthesized_detail(
            conversation_id,
            message_id,
            sequence,
            "thinking",
            text.trim(),
            json!({
                "streamId": format!("turn-{turn}"),
                "agentName": "main",
                "agentScope": "main"
            }),
            created_at,
            out,
        );
    }
    if let Some(text) = planning.remove(&turn)
        && !text.trim().is_empty()
    {
        push_synthesized_detail(
            conversation_id,
            message_id,
            sequence,
            "planning",
            text.trim(),
            json!({
                "source": "response_stream",
                "agentName": "main",
                "agentScope": "main"
            }),
            created_at,
            out,
        );
        return Some(out.len() - 1);
    }
    None
}

fn synthesize_process_details(
    conversation_id: &str,
    message_id: &str,
    events: &[(i64, Value, String)],
) -> Vec<ProcessDetail> {
    let mut out = Vec::new();
    let mut sequence = 0_i64;
    let mut tool_calls: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let mut thinking: BTreeMap<u32, String> = BTreeMap::new();
    let mut planning: BTreeMap<u32, String> = BTreeMap::new();
    let mut last_planning = None;

    for (_, event, created_at) in events {
        match event.get("type").and_then(Value::as_str).unwrap_or_default() {
            "turn_started" => {
                let turn = event.get("turn").and_then(Value::as_u64).unwrap_or(0) as u32;
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "iteration",
                    format!("第 {turn} 轮迭代"),
                    json!({
                        "iteration": turn,
                        "agentName": "main",
                        "agentScope": "main"
                    }),
                    created_at,
                    &mut out,
                );
            }
            "text_delta" => {
                let turn = event.get("turn").and_then(Value::as_u64).unwrap_or(0) as u32;
                let text = event.get("text").and_then(Value::as_str).unwrap_or_default();
                planning.entry(turn).or_default().push_str(text);
            }
            "thinking_delta" => {
                let turn = event.get("turn").and_then(Value::as_u64).unwrap_or(0) as u32;
                let text = event.get("text").and_then(Value::as_str).unwrap_or_default();
                thinking.entry(turn).or_default().push_str(text);
            }
            "tool_call_requested" => {
                let Some(call) = event.get("call") else {
                    continue;
                };
                let call_id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_tool");
                let arguments = call.get("arguments").cloned().unwrap_or(Value::Null);
                tool_calls.insert(call_id.to_owned(), (name.to_owned(), arguments.clone()));
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "tool_call",
                    "",
                    json!({
                        "toolName": name,
                        "toolCallId": call_id,
                        "agentName": "main",
                        "agentScope": "main",
                        "arguments": arguments,
                        "argumentsObj": arguments
                    }),
                    created_at,
                    &mut out,
                );
            }
            "tool_approval_requested" => {
                let call = event.get("call");
                let name = call
                    .and_then(|call| call.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_tool");
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "hitl_interrupt",
                    format!("等待人工审批：{name}"),
                    json!({
                        "toolName": name,
                        "toolCallId": call.and_then(|call| call.get("id")).and_then(Value::as_str).unwrap_or_default(),
                        "executionId": event.get("execution_id").cloned().unwrap_or(Value::Null),
                        "agentName": "main",
                        "agentScope": "main"
                    }),
                    created_at,
                    &mut out,
                );
            }
            "tool_approval_resolved" => {
                let approved = event
                    .get("approved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    if approved {
                        "hitl_resumed"
                    } else {
                        "hitl_rejected"
                    },
                    event
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    json!({
                        "executionId": event.get("execution_id").cloned().unwrap_or(Value::Null),
                        "approved": approved,
                        "agentName": "main",
                        "agentScope": "main"
                    }),
                    created_at,
                    &mut out,
                );
            }
            "tool_execution_finished" | "tool_execution_reused" => {
                let Some(result) = event.get("result") else {
                    continue;
                };
                let call_id = event
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (name, _) = tool_calls
                    .get(call_id)
                    .cloned()
                    .unwrap_or_else(|| ("unknown_tool".into(), Value::Null));
                let content = result
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let is_error = result
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "tool_result",
                    content,
                    json!({
                        "toolName": name,
                        "toolCallId": call_id,
                        "agentName": "main",
                        "agentScope": "main",
                        "success": !is_error,
                        "isError": is_error,
                        "result": content
                    }),
                    created_at,
                    &mut out,
                );
            }
            "model_retry" => {
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "agent_model_retry",
                    event
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    event.clone(),
                    created_at,
                    &mut out,
                );
            }
            "model_failover" => {
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "agent_model_failover",
                    event
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    event.clone(),
                    created_at,
                    &mut out,
                );
            }
            "step_budget_warning" => {
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "step_budget_warning",
                    format!(
                        "剩余 {} 轮步进预算",
                        event
                            .get("remaining_turns")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                    ),
                    event.clone(),
                    created_at,
                    &mut out,
                );
            }
            "context_compacted" => {
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "context_compacted",
                    "上下文已压缩",
                    event.clone(),
                    created_at,
                    &mut out,
                );
            }
            "turn_finished" => {
                let turn = event.get("turn").and_then(Value::as_u64).unwrap_or(0) as u32;
                if let Some(index) = flush_synthesized_turn(
                    conversation_id,
                    message_id,
                    turn,
                    &mut thinking,
                    &mut planning,
                    &mut sequence,
                    created_at,
                    &mut out,
                ) {
                    last_planning = Some(index);
                }
            }
            "run_finished" => {
                let turns = thinking
                    .keys()
                    .chain(planning.keys())
                    .copied()
                    .collect::<BTreeSet<_>>();
                for turn in turns {
                    if let Some(index) = flush_synthesized_turn(
                        conversation_id,
                        message_id,
                        turn,
                        &mut thinking,
                        &mut planning,
                        &mut sequence,
                        created_at,
                        &mut out,
                    ) {
                        last_planning = Some(index);
                    }
                }
                if let (Some(index), Some(response)) = (
                    last_planning,
                    event.get("response").and_then(Value::as_str),
                ) && out
                    .get(index)
                    .is_some_and(|detail| detail.message.trim() == response.trim())
                {
                    out.remove(index);
                }
            }
            "run_failed" => {
                push_synthesized_detail(
                    conversation_id,
                    message_id,
                    &mut sequence,
                    "error",
                    event
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    json!({}),
                    created_at,
                    &mut out,
                );
            }
            _ => {}
        }
    }

    let turns = thinking
        .keys()
        .chain(planning.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for turn in turns {
        flush_synthesized_turn(
            conversation_id,
            message_id,
            turn,
            &mut thinking,
            &mut planning,
            &mut sequence,
            events
                .last()
                .map(|(_, _, created_at)| created_at.as_str())
                .unwrap_or_default(),
            &mut out,
        );
    }
    out
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ConversationDetailQuery {
    include_process_details: Option<String>,
}

pub(super) async fn list_conversations(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListConversationsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let limit = normalize_limit(query.limit, 50, 1000);
    let offset = normalize_offset(query.offset);
    let search = query.search.unwrap_or_default();
    let project = query.project_id.unwrap_or_default();
    if !project.trim().is_empty() {
        ensure_project_access(&state, &authenticated.0, project.trim()).await?;
    }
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
    Query(query): Query<ConversationDetailQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "chat:read")?;
    let conversation = state
        .db
        .get_conversation(&id, true)
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &id).await?;
    let summary = query.include_process_details.as_deref() == Some("summary");
    let mut details = state.db.conversation_process_details(&id).await?;
    let mut value = serde_json::to_value(&conversation)
        .map_err(|error| ApiError::Internal(format!("serialize conversation: {error}")))?;
    if let Some(messages) = value.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            let Some(message_id) = message
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            if !details.contains_key(&message_id) {
                let events = state.db.assistant_run_events(&message_id).await?;
                if !events.is_empty() {
                    details.insert(
                        message_id.clone(),
                        synthesize_process_details(&id, &message_id, &events),
                    );
                }
            }
            if let Some(rows) = details.get(&message_id) {
                let items = rows
                    .iter()
                    .map(|detail| {
                        let defer = summary && !detail.id.starts_with("event-");
                        detail.client_value(defer)
                    })
                    .collect::<Vec<_>>();
                if let Some(object) = message.as_object_mut() {
                    object.insert("processDetails".into(), Value::Array(items));
                }
            }
        }
    }
    Ok(Json(value))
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
    if let Some(project_id) = query.project_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        ensure_project_access(&state, &authenticated.0, project_id).await?;
    }
    if let Some(conversation_id) = query.conversation_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    }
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
    if let Some(project_id) = query.project_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        ensure_project_access(&state, &authenticated.0, project_id).await?;
    }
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
        normalize_limit(query.days, 7, 365),
        normalize_limit(query.limit, 10, 500),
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
    let limit = normalize_limit(query.limit, 50, 500);
    let offset = normalize_offset(query.offset);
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
    let page = normalize_page(query.page);
    let page_size = normalize_limit(query.page_size, 20, 100);
    let (executions, total) = state
        .db
        .list_tool_executions(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            query.status.as_deref().unwrap_or("").trim(),
            query.tool.as_deref().unwrap_or("").trim(),
            page_size,
            page_offset(page, page_size),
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
    let page = normalize_page(query.page);
    let page_size = normalize_limit(query.page_size, 20, 100);
    let (logs, total) = state
        .db
        .list_audit_logs(&filter, page_size, page_offset(page, page_size))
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

