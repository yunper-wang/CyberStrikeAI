use super::*;

pub(super) struct CreatedTaskEntry {
    pub(super) remote_task_id: String,
    pub(super) target: String,
    pub(super) status: String,
    pub(super) detail: Value,
}

pub(super) fn task_history_options(provider: &str, options: &Value, upstream: &Value) -> Value {
    let mut history = options.clone();
    if !history.is_object() {
        history = json!({});
    }
    let profile = task_execution_profile(provider, &history, upstream);
    if profile.is_object()
        && let Some(object) = history.as_object_mut()
    {
        object.insert("_execution_profile".into(), profile.clone());
        match asm_upstream::normalize_provider(provider) {
            Some(asm_upstream::PROVIDER_SCOPESENTRY) => {
                let name = json_meaningful_string(profile.get("name"));
                if !name.is_empty() {
                    object.insert("template_name".into(), json!(name));
                }
            }
            Some(asm_upstream::PROVIDER_ARL) => {
                let name = json_meaningful_string(profile.get("name"));
                if !name.is_empty() {
                    object.insert("policy_name".into(), json!(name));
                }
            }
            Some(asm_upstream::PROVIDER_XINGRIN) => {
                let names = history_string_slice(profile.get("names"));
                if !names.is_empty() {
                    object.insert("engine_names".into(), json!(names));
                }
            }
            _ => {}
        }
    }
    history
}

pub(super) fn request_target_list(target: &str) -> Vec<String> {
    target
        .split(|character: char| {
            character.is_whitespace() || matches!(character, ',' | ';' | '\n' | '\r' | '\t')
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn created_task_entries(
    provider: &str,
    target: &str,
    upstream: &Value,
    default_status: &str,
) -> Vec<CreatedTaskEntry> {
    let response = upstream.get("response").unwrap_or(upstream);
    let raw_tasks: Vec<Value> = match provider {
        asm_upstream::PROVIDER_XINGRIN => response
            .get("scans")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        asm_upstream::PROVIDER_ARL => {
            let mut items = response
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if items.is_empty() {
                items = upstream
                    .get("resolved_tasks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
            }
            items
        }
        _ => Vec::new(),
    };
    let requested_targets = request_target_list(target);
    let mut entries = Vec::with_capacity(raw_tasks.len());
    for (index, raw_task) in raw_tasks.iter().enumerate() {
        let Some(remote_task_id) = first_json_string(raw_task, &["id", "_id", "task_id", "TaskID"])
        else {
            continue;
        };
        let entry_target =
            first_json_string(raw_task, &["targetName", "target", "domain", "ip", "url"])
                .or_else(|| requested_targets.get(index).cloned())
                .unwrap_or_else(|| target.trim().to_owned());
        let entry_status = if raw_task.get("status").is_some()
            || raw_task.get("state").is_some()
            || raw_task.get("taskStatus").is_some()
        {
            normalize_upstream_task_status(provider, raw_task)
        } else {
            default_status.to_owned()
        };
        entries.push(CreatedTaskEntry {
            remote_task_id,
            target: entry_target,
            status: entry_status,
            detail: json!({
                "creation_response": upstream,
                "remote_task": raw_task,
            }),
        });
    }
    if !entries.is_empty() {
        return entries;
    }
    let Some(remote_task_id) = upstream
        .get("remote_task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return entries;
    };
    entries.push(CreatedTaskEntry {
        remote_task_id,
        target: target.trim().to_owned(),
        status: default_status.to_owned(),
        detail: upstream.clone(),
    });
    entries
}

pub async fn create_template(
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
    let provider = asm_upstream::normalize_provider(&resource.get::<String, _>("provider"))
        .unwrap_or("arl")
        .to_owned();
    let preset_id = payload
        .get("preset_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let options = payload.get("options").cloned().unwrap_or_else(|| json!({}));
    if !options.is_object() {
        return Err(ApiError::BadRequest("options must be an object".into()));
    }
    const PRESETS: &[&str] = &[
        "quick_discovery",
        "information_collection",
        "vulnerability_assessment",
        "full_scan",
    ];
    if !preset_id.is_empty() && !PRESETS.contains(&preset_id.as_str()) {
        return Err(ApiError::BadRequest("unsupported preset_id".into()));
    }
    let upstream_payload = json!({
        "name": payload.get("name").cloned().unwrap_or(Value::Null),
        "preset_id": preset_id,
        "options": options,
        "base_template_id": payload.get("base_template_id").cloned().unwrap_or_else(|| json!("")),
    });
    let mut upstream = asm_upstream::create_template(&state, &id, &upstream_payload).await?;
    let name = upstream
        .get("template_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::BadGateway("ASM upstream did not return a template name".into())
        })?;
    let template_id = upstream
        .get("template_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let base_template_id = payload
        .get("base_template_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let now = now();
    sqlx::query(
        "INSERT INTO asm_templates (id, resource_id, name, preset_id, base_template_id, options_json, owner_user_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(resource_id, name) DO UPDATE SET preset_id = excluded.preset_id, base_template_id = excluded.base_template_id, options_json = excluded.options_json, updated_at = excluded.updated_at",
    )
    .bind(&template_id)
    .bind(&id)
    .bind(&name)
    .bind(&preset_id)
    .bind(&base_template_id)
    .bind(options.to_string())
    .bind(&authenticated.0.user.id)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if let Some(object) = upstream.as_object_mut() {
        object.insert("id".into(), json!(template_id));
        object.insert("resource_id".into(), json!(id));
        object.insert("provider".into(), json!(provider));
        object.insert("name".into(), json!(name));
        object.insert("template_id".into(), json!(template_id));
        object.insert("options".into(), json!(options));
        object.insert("persisted".into(), json!(true));
    }
    Ok((StatusCode::CREATED, Json(upstream)))
}

pub async fn list_tasks(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let page = query.page.max(1);
    let page_size = if query.page_size <= 0 {
        20
    } else {
        query.page_size.clamp(1, 200)
    };
    if !query.project_id.trim().is_empty()
        && authenticated.0.scope != "all"
        && !state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                query.project_id.trim(),
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    if !query.resource_id.trim().is_empty() {
        let resource = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
            .bind(query.resource_id.trim())
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
        if resource.get::<i64, _>("enabled") == 0 {
            return Err(ApiError::BadRequest("ASM resource is disabled".into()));
        }
        let upstream = asm_upstream::list_tasks(
            &state,
            query.resource_id.trim(),
            page,
            page_size,
            &query.status,
            &query.query,
        )
        .await?;
        upsert_upstream_tasks(
            &state,
            &resource,
            &authenticated,
            &query.project_id,
            &upstream,
        )
        .await?;
    }
    let pattern = format!("%{}%", query.query);
    const FILTER: &str = r#"
        WHERE (? = '' OR status = ?)
          AND (? = '' OR resource_id = ?)
          AND (? = '' OR provider = ?)
          AND (? = '' OR project_id = ?)
          AND (? = '' OR name LIKE ? OR target LIKE ?)
          AND (
              ? = 'all'
              OR COALESCE(owner_user_id, '') = ?
              OR (
                  COALESCE(project_id, '') != ''
                  AND (
                      EXISTS (SELECT 1 FROM projects p
                              WHERE p.id = asm_tasks.project_id
                                AND COALESCE(p.owner_user_id, '') = ?)
                      OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                 WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                   AND pa.resource_id = asm_tasks.project_id)
                  )
              )
              OR (
                  COALESCE(conversation_id, '') != ''
                  AND EXISTS (
                      SELECT 1 FROM conversations c
                      LEFT JOIN projects cp ON cp.id = c.project_id
                      WHERE c.id = asm_tasks.conversation_id
                        AND (
                            COALESCE(c.owner_user_id, '') = ?
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments ca
                                       WHERE ca.user_id = ? AND ca.resource_type = 'conversation'
                                         AND ca.resource_id = c.id)
                            OR COALESCE(cp.owner_user_id, '') = ?
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments cpa
                                       WHERE cpa.user_id = ? AND cpa.resource_type = 'project'
                                         AND cpa.resource_id = cp.id)
                        )
                  )
              )
          )
    "#;
    let total = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM asm_tasks {FILTER}"))
        .bind(&query.status)
        .bind(&query.status)
        .bind(&query.resource_id)
        .bind(&query.resource_id)
        .bind(&query.provider)
        .bind(&query.provider)
        .bind(&query.project_id)
        .bind(&query.project_id)
        .bind(&query.query)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&authenticated.0.scope)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .bind(&authenticated.0.user.id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let rows = sqlx::query(&format!(
        "{TASK_SELECT} {FILTER} ORDER BY asm_tasks.created_at DESC LIMIT ? OFFSET ?"
    ))
    .bind(&query.status)
    .bind(&query.status)
    .bind(&query.resource_id)
    .bind(&query.resource_id)
    .bind(&query.provider)
    .bind(&query.provider)
    .bind(&query.project_id)
    .bind(&query.project_id)
    .bind(&query.query)
    .bind(&pattern)
    .bind(&pattern)
    .bind(&authenticated.0.scope)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(&authenticated.0.user.id)
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut tasks = Vec::with_capacity(rows.len());
    for row in &rows {
        tasks.push(task_with_result_sync(&state, row).await);
    }
    Ok(Json(json!({
        "tasks": tasks,
        "total": total,
        "page": page,
        "page_size": page_size,
    })))
}

pub async fn get_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let row = task_row(&state, &authenticated, &id).await?;
    Ok(Json(task_detail_view(&state, &row).await?))
}

pub(super) async fn task_row(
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
    let allowed = task_access_allowed(
        state,
        authenticated,
        &row.get::<String, _>("owner_user_id"),
        &row.try_get::<String, _>("conversation_id").unwrap_or_default(),
        &row.try_get::<String, _>("project_id").unwrap_or_default(),
    )
    .await?;
    if !allowed {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    Ok(row)
}

async fn task_access_allowed(
    state: &AppState,
    authenticated: &Authenticated,
    owner_user_id: &str,
    conversation_id: &str,
    project_id: &str,
) -> Result<bool, ApiError> {
    if authenticated.0.scope == "all" || owner_user_id == authenticated.0.user.id {
        return Ok(true);
    }
    if !conversation_id.trim().is_empty()
        && state
            .db
            .user_can_access(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                "conversation",
                conversation_id,
            )
            .await?
    {
        return Ok(true);
    }
    if !project_id.trim().is_empty()
        && state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                project_id,
            )
            .await?
    {
        return Ok(true);
    }
    Ok(false)
}

pub async fn sync_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    payload: Option<Json<Value>>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let payload = payload
        .map(|Json(value)| value)
        .unwrap_or_else(|| json!({}));
    let task = task_row(&state, &authenticated, &id).await?;
    let requested_asset_types = payload
        .get("asset_types")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let sync_results = payload
        .get("sync_results")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut result_counts = HashMap::new();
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
    } else {
        let remote_task_id: String = task.get("remote_task_id");
        if remote_task_id.is_empty() || remote_task_id.starts_with("local-") {
            return Err(ApiError::BadRequest(
                "ASM task has no upstream task ID to synchronize".into(),
            ));
        }
        let resource_id: String = task.get("resource_id");
        let provider =
            asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
        let upstream = asm_upstream::get_task(&state, &resource_id, &remote_task_id).await?;
        let item = extract_upstream_task_item(provider, &upstream, &remote_task_id);
        let status = normalize_upstream_task_status(provider, &item);
        let progress = upstream_task_progress(provider, &item, &status);
        let stage = first_json_string(&item, &["stage", "phase"])
            .or_else(|| {
                if status == "completed" {
                    Some("completed".to_owned())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let name = first_json_string(&item, &["name", "task_name", "title"]);
        let target = first_json_string(&item, &["target", "targetName", "domain", "ip"]);
        sqlx::query(
            "UPDATE asm_tasks SET name = CASE WHEN ? = '' THEN name ELSE ? END, target = CASE WHEN ? = '' THEN target ELSE ? END, status = ?, progress = ?, stage = ?, detail_json = ?, last_error = '', last_synced_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&name)
        .bind(&name)
        .bind(&target)
        .bind(&target)
        .bind(&status)
        .bind(progress)
        .bind(&stage)
        .bind(upstream.to_string())
        .bind(now())
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if sync_results {
            result_counts = sync_task_result_types(&state, &task, &requested_asset_types).await?;
            if let Some(updated) = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
                .bind(&id)
                .fetch_optional(state.db.pool())
                .await
                .map_err(DatabaseError::from)?
            {
                let view = result_sync_view(&state, &updated).await?;
                if updated.get::<i64, _>("auto_ingest") != 0
                    && matches!(view["status"].as_str(), Some("completed" | "partial"))
                {
                    auto_ingest_task_results(&state, &updated).await;
                }
            }
        }
    }
    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let mut value = task_detail_view(&state, &row).await?;
    value["result_counts"] = json!(result_counts);
    Ok(Json(value))
}

pub async fn stop_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    if matches!(
        task.get::<String, _>("status").as_str(),
        "completed" | "failed" | "stopped"
    ) {
        return Ok(Json(task_detail_view(&state, &task).await?));
    }
    let resource_id: String = task.get("resource_id");
    let remote_task_id: String = task.get("remote_task_id");
    if remote_task_id.is_empty() || remote_task_id.starts_with("local-") {
        return Err(ApiError::BadRequest(
            "ASM task has no upstream task ID".into(),
        ));
    }
    if let Err(error) = asm_upstream::stop_task(&state, &resource_id, &remote_task_id).await {
        sqlx::query("UPDATE asm_tasks SET last_error = ?, updated_at = ? WHERE id = ?")
            .bind(truncate_chars(&error.to_string(), 1000))
            .bind(now())
            .bind(&id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        return Err(error);
    }
    let synced_at = now();
    sqlx::query(
        "UPDATE asm_tasks SET status = 'stopped', stage = 'stopped', last_error = '', last_synced_at = ?, updated_at = ? WHERE id = ?",
    )
        .bind(&synced_at)
        .bind(&synced_at)
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(task_detail_view(&state, &row).await?))
}

