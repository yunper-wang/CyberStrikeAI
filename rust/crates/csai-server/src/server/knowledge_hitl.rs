use super::*;

pub(super) fn knowledge_base_path(state: &AppState) -> Result<PathBuf, ApiError> {
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    Ok(crate::knowledge::knowledge_base_path(&document))
}

pub(super) fn knowledge_settings(
    state: &AppState,
) -> Result<crate::config::KnowledgeConfig, ApiError> {
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    Ok(crate::knowledge::knowledge_settings(&document))
}

fn require_knowledge_enabled(
    state: &AppState,
) -> Result<crate::config::KnowledgeConfig, ApiError> {
    let settings = knowledge_settings(state)?;
    if !settings.enabled {
        return Err(ApiError::ServiceUnavailable(
            "knowledge is disabled; enable knowledge in settings".into(),
        ));
    }
    Ok(settings)
}

pub(super) async fn knowledge_categories(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    require_knowledge_enabled(&state)?;
    let categories = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT category FROM knowledge_base_items ORDER BY category",
    )
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({ "categories": categories, "enabled": true })))
}

pub(super) async fn knowledge_items(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<KnowledgeItemsQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    require_knowledge_enabled(&state)?;
    let limit = normalize_limit(query.limit, 50, 500);
    let offset = normalize_offset(query.offset);
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let items = crate::knowledge::search_knowledge_keyword(
            &state.db,
            search,
            query.category.as_deref().unwrap_or("").trim(),
        )
        .await?;
        // total 口径与非搜索分支一致：命中条目数（不是分类数）；
        // limit/offset 同样生效，而不是整表返回。
        let total = items.len() as i64;
        let items = items
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect::<Vec<_>>();
        let flat_items = serde_json::to_value(&items)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        let mut grouped: std::collections::BTreeMap<String, Vec<_>> =
            std::collections::BTreeMap::new();
        for item in items {
            grouped
                .entry(if item.category.is_empty() {
                    "未分类".into()
                } else {
                    item.category.clone()
                })
                .or_default()
                .push(item);
        }
        let categories = grouped
            .into_iter()
            .map(|(category, items)| {
                json!({
                    "category": category,
                    "itemCount": items.len(),
                    "items": items,
                })
            })
            .collect::<Vec<_>>();
        return Ok(Json(json!({
            "categories": categories,
            "items": flat_items,
            "total": total,
            "limit": limit,
            "offset": offset,
            "search": search,
            "is_search": true,
            "enabled": true,
        })));
    }
    let category = query.category.as_deref().unwrap_or("").trim();
    let category_page = query.category_page.unwrap_or(true);
    if category_page {
        let (categories, total) = if category.is_empty() {
            crate::knowledge::list_knowledge_categories(&state.db, limit, offset).await?
        } else {
            let items =
                crate::knowledge::list_knowledge_items(&state.db, category, -1, 0, false).await?;
            (
                vec![json!({
                    "category": category,
                    "itemCount": items.len(),
                    "items": items,
                })],
                1,
            )
        };
        return Ok(Json(json!({
            "categories": categories,
            "total": total,
            "limit": limit,
            "offset": offset,
            "enabled": true,
        })));
    }
    let include_content = query.include_content.unwrap_or(false);
    let items =
        crate::knowledge::list_knowledge_items(&state.db, category, limit, offset, include_content)
            .await?;
    let total: i64 = if category.is_empty() {
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items")
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
    } else {
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items WHERE category = ?")
            .bind(category)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
    };
    Ok(Json(json!({
        "items": items,
        "total": total,
        "limit": limit,
        "offset": offset,
        "enabled": true,
    })))
}

pub(super) async fn get_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    require_knowledge_enabled(&state)?;
    let item = crate::knowledge::get_knowledge_item(&state.db, &id)
        .await?
        .ok_or_else(|| ApiError::NotFound("knowledge item not found".into()))?;
    Ok(Json(json!(item)))
}

pub(super) async fn create_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<KnowledgeItemRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let settings = require_knowledge_enabled(&state)?;
    let base_path = knowledge_base_path(&state)?;
    let item = crate::knowledge::create_knowledge_item(
        &state.db,
        &base_path,
        &payload.category,
        &payload.title,
        &payload.content,
    )
    .await?;
    crate::knowledge::index_knowledge_item_with_config(&state.db, &item.id, &settings).await?;
    Ok(Json(json!(item)))
}

pub(super) async fn update_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<KnowledgeItemRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let settings = require_knowledge_enabled(&state)?;
    let base_path = knowledge_base_path(&state)?;
    let item = crate::knowledge::update_knowledge_item(
        &state.db,
        &base_path,
        &id,
        &payload.category,
        &payload.title,
        &payload.content,
    )
    .await?;
    crate::knowledge::index_knowledge_item_with_config(&state.db, &item.id, &settings).await?;
    Ok(Json(json!(item)))
}

pub(super) async fn delete_knowledge_item(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:delete")?;
    require_knowledge_enabled(&state)?;
    let base_path = knowledge_base_path(&state)?;
    if !crate::knowledge::delete_knowledge_item(&state.db, &base_path, &id).await? {
        return Err(ApiError::NotFound("knowledge item not found".into()));
    }
    Ok(Json(json!({ "message": "删除成功" })))
}

pub(super) async fn knowledge_index_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let settings = knowledge_settings(&state)?;
    let mut status =
        crate::knowledge::knowledge_index_status_with_config(&state.db, &settings).await?;
    status["enabled"] = json!(settings.enabled);
    Ok(Json(status))
}

pub(super) async fn start_knowledge_index(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<KnowledgeIndexQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let settings = require_knowledge_enabled(&state)?;
    let mode = query.mode.unwrap_or_else(|| "missing".into());
    let indexed = match mode.as_str() {
        "missing" => {
            crate::knowledge::index_missing_knowledge_with_config(&state.db, &settings).await?
        }
        "full" => {
            crate::knowledge::rebuild_knowledge_index_with_config(&state.db, &settings).await?
        }
        _ => {
            return Err(ApiError::BadRequest("mode must be missing or full".into()));
        }
    };
    Ok(Json(json!({
        "message": "知识库索引构建完成",
        "mode": mode,
        "indexed_items": indexed,
    })))
}

pub(super) async fn scan_knowledge_base(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let settings = require_knowledge_enabled(&state)?;
    let base_path = knowledge_base_path(&state)?;
    let scanned = crate::knowledge::scan_knowledge_files(&state.db, &base_path).await?;
    let indexed =
        crate::knowledge::index_missing_knowledge_with_config(&state.db, &settings).await?;
    Ok(Json(json!({
        "message": format!("扫描完成，更新 {scanned} 个知识项并补齐 {indexed} 个索引"),
        "items_to_index": scanned,
        "indexed_items": indexed,
    })))
}

pub(super) async fn knowledge_retrieval_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<KnowledgeLogQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    require_knowledge_enabled(&state)?;
    let logs = crate::knowledge::list_retrieval_logs(
        &state.db,
        query.conversation_id.as_deref().unwrap_or(""),
        query.message_id.as_deref().unwrap_or(""),
        normalize_limit(query.limit, 50, 500),
    )
    .await?;
    Ok(Json(json!({ "logs": logs, "enabled": true })))
}

pub(super) async fn delete_knowledge_retrieval_log(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:delete")?;
    require_knowledge_enabled(&state)?;
    crate::knowledge::delete_retrieval_log(&state.db, &id).await?;
    Ok(Json(json!({ "message": "删除成功" })))
}

pub(super) async fn search_knowledge(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<KnowledgeSearchRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let settings = require_knowledge_enabled(&state)?;
    if payload.query.trim().is_empty() {
        return Err(ApiError::BadRequest("query is required".into()));
    }
    let limit = normalize_limit(payload.limit, 10, 100);
    let mut results = crate::knowledge::search_knowledge_semantic_with_config(
        &state.db,
        payload.query.trim(),
        payload.risk_type.as_deref().unwrap_or("").trim(),
        limit,
        &settings,
    )
    .await?;
    if results.is_empty() {
        results = crate::knowledge::search_knowledge_keyword(
            &state.db,
            payload.query.trim(),
            payload.risk_type.as_deref().unwrap_or("").trim(),
        )
        .await?
        .into_iter()
        .take(limit as usize)
        .map(|item| json!({ "item": item, "similarity": 0.0, "score": 0.0 }))
        .collect();
    }
    let item_ids = results
        .iter()
        .filter_map(|result| {
            result
                .get("itemId")
                .or_else(|| result.get("item").and_then(|item| item.get("id")))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    crate::knowledge::record_retrieval_log(
        &state.db,
        payload.conversation_id.as_deref().unwrap_or(""),
        payload.message_id.as_deref().unwrap_or(""),
        payload.query.trim(),
        payload.risk_type.as_deref().unwrap_or(""),
        &item_ids,
    )
    .await?;
    Ok(Json(json!({
        "results": results,
        "query": payload.query,
        "enabled": true,
    })))
}

pub(super) async fn knowledge_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    require_knowledge_enabled(&state)?;
    let mut stats = crate::knowledge::knowledge_stats(&state.db).await?;
    stats["enabled"] = json!(true);
    Ok(Json(stats))
}

pub(super) fn hitl_filter_from_query(query: &HitlQuery) -> HitlFilter {
    HitlFilter {
        conversation_id: query.conversation_id.clone().unwrap_or_default(),
        tool_name: query.tool_name.clone().unwrap_or_default(),
        decision: query.decision.clone().unwrap_or_default(),
        decided_by: query.decided_by.clone().unwrap_or_default(),
        status: query.status.clone().unwrap_or_default(),
        search: query.q.clone().unwrap_or_default(),
    }
}

pub(super) async fn list_hitl_pending(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HitlQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let page = normalize_page(query.page);
    let page_size = normalize_limit(query.page_size, 20, 200);
    let (items, total) = state
        .db
        .list_hitl_interrupts(
            false,
            &hitl_filter_from_query(&query),
            &authenticated.0.user.id,
            &authenticated.0.scope,
            page_size,
            page_offset(page, page_size),
        )
        .await?;
    Ok(Json(json!({
        "items": items,
        "page": page,
        "pageSize": page_size,
        "total": total,
    })))
}

pub(super) async fn list_hitl_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HitlQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let page = normalize_page(query.page);
    let page_size = normalize_limit(query.page_size, 20, 200);
    let (items, total) = state
        .db
        .list_hitl_interrupts(
            true,
            &hitl_filter_from_query(&query),
            &authenticated.0.user.id,
            &authenticated.0.scope,
            page_size,
            page_offset(page, page_size),
        )
        .await?;
    Ok(Json(json!({
        "items": items,
        "page": page,
        "pageSize": page_size,
        "total": total,
        "retentionDays": hitl_defaults(&state)["retentionDays"],
    })))
}

pub(super) async fn get_hitl_log(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let item = state
        .db
        .get_hitl_interrupt(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("hitl interrupt not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &item.conversation_id).await?;
    Ok(Json(json!(item)))
}

pub(super) async fn delete_hitl_logs(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<HitlQuery>,
    Json(payload): Json<DeleteHitlLogsRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let ids = if payload.all {
        state
            .db
            .hitl_log_ids(
                &hitl_filter_from_query(&query),
                &authenticated.0.user.id,
                &authenticated.0.scope,
            )
            .await?
    } else {
        if payload.ids.is_empty() {
            return Err(ApiError::BadRequest(
                "audit log id list must not be empty".into(),
            ));
        }
        let mut allowed = Vec::new();
        for id in payload.ids {
            let Some(item) = state.db.get_hitl_interrupt(id.trim()).await? else {
                continue;
            };
            if ensure_conversation_access(&state, &authenticated.0, &item.conversation_id)
                .await
                .is_ok()
            {
                allowed.push(item.id);
            }
        }
        allowed
    };
    let deleted = state.db.delete_hitl_interrupts(&ids).await?;
    Ok(Json(json!({ "message": "删除成功", "deleted": deleted })))
}

pub(super) async fn decide_hitl_interrupt(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlDecisionRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let interrupt_id = payload.interrupt_id.trim();
    if interrupt_id.is_empty() {
        return Err(ApiError::BadRequest("interruptId is required".into()));
    }
    let item = state
        .db
        .get_hitl_interrupt(interrupt_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("hitl interrupt not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &item.conversation_id).await?;
    let approved = matches!(
        payload.decision.trim().to_ascii_lowercase().as_str(),
        "approve" | "approved" | "allow"
    );
    // BE-035: 非全局范围用户不能批准自己会话的敏感工具（自审批）；拒绝不受限
    if approved && authenticated.0.scope != "all" {
        let owner = state.db.conversation_owner(&item.conversation_id).await?;
        if !owner.is_empty() && owner == authenticated.0.user.id {
            return Err(ApiError::Forbidden(
                "不能批准自己发起的敏感工具调用，请由其他审批人处理".into(),
            ));
        }
    }
    let mut effective_arguments = payload.edited_arguments.clone();
    if approved
        && let Some(snapshot) = item.payload.get("scriptSnapshot").and_then(|value| {
            serde_json::from_value::<crate::script_review::ScriptSnapshot>(value.clone()).ok()
        })
        && snapshot.applicable
        && snapshot.complete
        && !snapshot.path.is_empty()
    {
        if payload.edited_arguments.is_some() {
            return Err(ApiError::Conflict(
                "脚本审批参数已修改，请重新审查修改后的调用".into(),
            ));
        }
        let original_command = item
            .payload
            .pointer("/arguments/command")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::Conflict("审批载荷缺少原始脚本命令".into()))?;
        let rewritten =
            crate::script_review::pin(&snapshot, original_command).map_err(ApiError::Conflict)?;
        let mut arguments = item
            .payload
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(object) = arguments.as_object_mut() {
            object.insert("command".into(), json!(rewritten));
            effective_arguments = Some(Value::Object(object.clone()));
        }
    }
    if !state
        .db
        .resolve_hitl_interrupt(
            interrupt_id,
            &payload.decision,
            payload.comment.trim(),
            payload.edited_arguments.as_ref(),
            approved.then_some(effective_arguments.as_ref()).flatten(),
            &format!("human:{}", authenticated.0.user.id),
        )
        .await?
    {
        return Err(ApiError::Conflict(
            "interrupt not found or already resolved".into(),
        ));
    }
    let decision = if approved {
        effective_arguments
            .map(agent_core::ApprovalDecision::approved_with_arguments)
            .unwrap_or_else(agent_core::ApprovalDecision::approved)
    } else {
        let comment = payload.comment.trim();
        agent_core::ApprovalDecision::denied(if comment.is_empty() {
            "denied"
        } else {
            comment
        })
    };
    state
        .runtime
        .resolve_approval_with_decision(interrupt_id, decision);
    Ok(Json(json!({ "ok": true })))
}

pub(super) async fn dismiss_hitl_interrupt(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlDismissRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let interrupt_id = payload.interrupt_id.trim();
    let item = state
        .db
        .get_hitl_interrupt(interrupt_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("hitl interrupt not found".into()))?;
    ensure_conversation_access(&state, &authenticated.0, &item.conversation_id).await?;
    if !state.db.dismiss_hitl_interrupt(interrupt_id, &format!("human:{}", authenticated.0.user.id)).await? {
        return Err(ApiError::NotFound(
            "interrupt not found or already resolved".into(),
        ));
    }
    state
        .runtime
        .resolve_approval(interrupt_id, false, Some("dismissed by user"));
    Ok(Json(json!({ "ok": true })))
}

pub(super) fn hitl_defaults(state: &AppState) -> Value {
    let section = state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_json::to_value(&*document).ok())
        .and_then(|document| document.get("hitl").cloned())
        .unwrap_or_else(|| json!({}));
    let default_mode = normalize_default_mode(
        section
            .get("default_mode")
            .and_then(Value::as_str)
            .unwrap_or("off"),
    );
    let default_reviewer = normalize_reviewer(
        section
            .get("default_reviewer")
            .and_then(Value::as_str)
            .unwrap_or("human"),
    );
    let timeout = section
        .get("default_timeout_seconds")
        .and_then(Value::as_i64)
        .map(|value| value.max(0))
        .unwrap_or(300);
    let retention = section
        .get("retention_days")
        .and_then(Value::as_i64)
        .map(|value| value.max(0))
        .unwrap_or(90);
    let whitelist = section
        .get("tool_whitelist")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "defaultMode": default_mode,
        "defaultReviewer": default_reviewer,
        "defaultTimeoutSeconds": timeout,
        "hitlGlobalToolWhitelist": whitelist,
        "toolWhitelist": whitelist,
        "retentionDays": retention,
    })
}

pub(super) fn update_hitl_document<F>(state: &AppState, update: F) -> Result<(), ApiError>
where
    F: FnOnce(&mut serde_yaml::Mapping),
{
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    if !document.is_mapping() {
        *document = serde_yaml::Value::Mapping(Default::default());
    }
    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
    let key = serde_yaml::Value::String("hitl".into());
    if !root.contains_key(&key) {
        root.insert(key.clone(), serde_yaml::Value::Mapping(Default::default()));
    }
    let section = root
        .get_mut(&key)
        .ok_or_else(|| ApiError::Internal("configuration section is invalid".into()))?;
    if !section.is_mapping() {
        *section = serde_yaml::Value::Mapping(Default::default());
    }
    update(
        section
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("configuration section is invalid".into()))?,
    );
    persist_config_document(state, &document)
}

pub(super) fn set_yaml_string(section: &mut serde_yaml::Mapping, key: &str, value: &str) {
    section.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::String(value.into()),
    );
}

pub(super) fn set_yaml_number(section: &mut serde_yaml::Mapping, key: &str, value: i64) {
    section.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::Number(value.into()),
    );
}

pub(super) fn set_yaml_strings(section: &mut serde_yaml::Mapping, key: &str, values: &[String]) {
    section.insert(
        serde_yaml::Value::String(key.into()),
        serde_yaml::Value::Sequence(
            values
                .iter()
                .map(|value| serde_yaml::Value::String(value.clone()))
                .collect(),
        ),
    );
}

pub(super) fn hitl_conversation_response(
    state: &AppState,
    conversation_id: &str,
    config: HitlConversationConfig,
) -> Value {
    let defaults = hitl_defaults(state);
    json!({
        "conversationId": conversation_id,
        "hitl": config,
        "defaultMode": defaults["defaultMode"],
        "defaultReviewer": defaults["defaultReviewer"],
        "defaultTimeoutSeconds": defaults["defaultTimeoutSeconds"],
        "hitlGlobalToolWhitelist": defaults["hitlGlobalToolWhitelist"],
        "conversationHumanApproval": true,
    })
}

pub(super) async fn get_hitl_conversation_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let config = state
        .db
        .get_hitl_conversation_config(&conversation_id)
        .await?
        .unwrap_or_else(|| HitlConversationConfig {
            reviewer: "human".into(),
            ..Default::default()
        });
    Ok(Json(hitl_conversation_response(
        &state,
        &conversation_id,
        config,
    )))
}

pub(super) async fn upsert_hitl_conversation_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlConfigRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let conversation_id = payload.conversation_id.trim();
    if conversation_id.is_empty() {
        return Err(ApiError::BadRequest("conversationId is required".into()));
    }
    ensure_conversation_access(&state, &authenticated.0, conversation_id).await?;
    let mut mode = normalize_mode(payload.mode.as_deref().unwrap_or("approval"));
    if payload.enabled == Some(false) {
        mode = "off".into();
    }
    let config = HitlConversationConfig {
        enabled: payload.enabled.unwrap_or(true) && mode != "off",
        mode,
        sensitive_tools: payload.sensitive_tools.unwrap_or_default(),
        timeout_seconds: payload.timeout_seconds.unwrap_or(0).max(0),
        reviewer: normalize_reviewer(payload.reviewer.as_deref().unwrap_or("human")),
    };
    state
        .db
        .upsert_hitl_conversation_config(conversation_id, &config)
        .await?;
    if !config.sensitive_tools.is_empty() {
        let mut merged = hitl_defaults(&state)["toolWhitelist"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        merged.extend(config.sensitive_tools.iter().cloned());
        merged.sort();
        merged.dedup();
        update_hitl_document(&state, |section| {
            set_yaml_strings(section, "tool_whitelist", &merged);
        })?;
    }
    Ok(Json(json!({ "ok": true })))
}

pub(super) async fn require_hitl_human_approval(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(conversation_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    ensure_conversation_access(&state, &authenticated.0, &conversation_id).await?;
    let mut config = state
        .db
        .get_hitl_conversation_config(&conversation_id)
        .await?
        .unwrap_or_else(|| HitlConversationConfig {
            timeout_seconds: hitl_defaults(&state)["defaultTimeoutSeconds"]
                .as_i64()
                .unwrap_or(300),
            ..Default::default()
        });
    config.enabled = true;
    config.mode = "approval".into();
    config.reviewer = "human".into();
    if config.timeout_seconds < 0 {
        config.timeout_seconds = 0;
    }
    state
        .db
        .upsert_hitl_conversation_config(&conversation_id, &config)
        .await?;
    Ok(Json(json!({ "hitl": config })))
}

pub(super) async fn get_hitl_tool_whitelist(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "toolWhitelist": defaults["toolWhitelist"],
        "defaultReviewer": defaults["defaultReviewer"],
    })))
}

pub(super) async fn set_hitl_tool_whitelist(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<SetHitlWhitelistRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let mut tools = payload.tool_whitelist;
    tools.sort();
    tools.dedup();
    update_hitl_document(&state, |section| {
        set_yaml_strings(section, "tool_whitelist", &tools);
    })?;
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "ok": true,
        "toolWhitelist": defaults["toolWhitelist"],
        "hitlGlobalToolWhitelist": defaults["toolWhitelist"],
        "hitlGlobalWhitelistMerged": false,
    })))
}

pub(super) async fn merge_hitl_tool_whitelist(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<MergeHitlWhitelistRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let mut tools = hitl_defaults(&state)["toolWhitelist"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    tools.extend(payload.sensitive_tools);
    tools.sort();
    tools.dedup();
    let merged = !tools.is_empty();
    if merged {
        update_hitl_document(&state, |section| {
            set_yaml_strings(section, "tool_whitelist", &tools);
        })?;
    }
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "ok": true,
        "hitlGlobalToolWhitelist": defaults["toolWhitelist"],
        "hitlGlobalWhitelistMerged": merged,
    })))
}

pub(super) async fn get_hitl_default_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    let defaults = hitl_defaults(&state);
    Ok(Json(json!({
        "defaultMode": defaults["defaultMode"],
        "defaultReviewer": defaults["defaultReviewer"],
        "defaultTimeoutSeconds": defaults["defaultTimeoutSeconds"],
        "hitlGlobalToolWhitelist": defaults["hitlGlobalToolWhitelist"],
        "auditBackend": "openai",
        "auditModel": "",
        "conversationHumanApproval": true,
    })))
}

pub(super) async fn update_hitl_default_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<UpdateHitlDefaultConfigRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let mode = normalize_default_mode(payload.mode.as_deref().unwrap_or("off"));
    let reviewer = normalize_reviewer(payload.reviewer.as_deref().unwrap_or("human"));
    let timeout = payload.timeout_seconds.unwrap_or(300).max(0);
    update_hitl_document(&state, |section| {
        set_yaml_string(section, "default_mode", &mode);
        set_yaml_string(section, "default_reviewer", &reviewer);
        set_yaml_number(section, "default_timeout_seconds", timeout);
    })?;
    let mut response = get_hitl_default_config(State(state), authenticated)
        .await?
        .0;
    response["ok"] = json!(true);
    Ok(Json(response))
}

pub(super) async fn update_hitl_default_reviewer(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<UpdateHitlReviewerRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let reviewer = normalize_reviewer(payload.reviewer.as_deref().unwrap_or("human"));
    update_hitl_document(&state, |section| {
        set_yaml_string(section, "default_reviewer", &reviewer);
    })?;
    let mut response = get_hitl_default_config(State(state), authenticated)
        .await?
        .0;
    response["ok"] = json!(true);
    Ok(Json(response))
}

pub(super) const DEFAULT_HITL_AUDIT_PROMPT: &str = "审核即将执行的安全测试工具调用。仅在目标、范围和动作符合授权且风险可控时批准；拒绝破坏性或越界操作。";
pub(super) const DEFAULT_HITL_REVIEW_EDIT_PROMPT: &str =
    "审核即将执行的安全测试工具调用。必要时只做最小必要参数修改，消除越界或破坏性风险后批准。";

pub(super) fn hitl_strategy(state: &AppState) -> Value {
    let section = state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_json::to_value(&*document).ok())
        .and_then(|document| document.get("hitl").cloned())
        .unwrap_or_else(|| json!({}));
    let approval_custom = section
        .get("audit_agent_prompt")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    let edit_custom = section
        .get("audit_agent_prompt_review_edit")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    let approval = section
        .get("audit_agent_prompt")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_HITL_AUDIT_PROMPT);
    let edit = section
        .get("audit_agent_prompt_review_edit")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_HITL_REVIEW_EDIT_PROMPT);
    json!({
        "auditAgentPrompt": approval,
        "auditAgentPromptCustom": approval_custom,
        "auditAgentPromptReviewEdit": edit,
        "auditAgentPromptReviewEditCustom": edit_custom,
        "defaultAuditAgentPrompt": DEFAULT_HITL_AUDIT_PROMPT,
        "defaultAuditAgentPromptReviewEdit": DEFAULT_HITL_REVIEW_EDIT_PROMPT,
    })
}

pub(super) async fn get_hitl_audit_strategy(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:read")?;
    Ok(Json(hitl_strategy(&state)))
}

pub(super) async fn update_hitl_audit_strategy(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<HitlAuditStrategyRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "hitl:write")?;
    let approval = payload.audit_agent_prompt.trim().to_owned();
    let edit = payload.audit_agent_prompt_review_edit.trim().to_owned();
    update_hitl_document(&state, |section| {
        set_yaml_string(section, "audit_agent_prompt", &approval);
        set_yaml_string(section, "audit_agent_prompt_review_edit", &edit);
    })?;
    let mut response = hitl_strategy(&state);
    response["ok"] = json!(true);
    Ok(Json(response))
}

