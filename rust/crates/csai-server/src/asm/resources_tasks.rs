use super::*;

pub(super) async fn upsert_upstream_tasks(
    state: &AppState,
    resource: &sqlx::sqlite::SqliteRow,
    authenticated: &Authenticated,
    project_id: &str,
    upstream: &Value,
) -> Result<(), ApiError> {
    let Some(provider) = asm_upstream::normalize_provider(&resource.get::<String, _>("provider"))
    else {
        return Ok(());
    };
    let now = now();
    for item in extract_upstream_task_items(upstream) {
        let Some(remote_task_id) = first_json_string(&item, &["id", "_id", "task_id", "taskId"])
        else {
            continue;
        };
        let status = item
            .get("normalized_status")
            .and_then(Value::as_str)
            .map(normalize_task_status)
            .unwrap_or_else(|| normalize_upstream_task_status(provider, &item));
        let progress = upstream_task_progress(provider, &item, &status);
        let stage = first_json_string(
            &item,
            &["currentStage", "current_stage", "stage", "service_name"],
        )
        .unwrap_or_default();
        let name = first_json_string(&item, &["name", "task_name", "taskName", "title"])
            .unwrap_or_else(|| remote_task_id.clone());
        let target = first_json_string(&item, &["targetName", "target", "domain", "ip", "url"])
            .unwrap_or_default();
        let summary = item
            .get("summary")
            .or_else(|| item.get("statistic"))
            .or_else(|| item.get("statistics"))
            .or_else(|| item.get("stats"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let last_error = first_json_string(&item, &["errorMessage", "error_message", "error"])
            .unwrap_or_default();
        let local_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM asm_tasks WHERE resource_id = ? AND remote_task_id = ?",
        )
        .bind(resource.get::<String, _>("id"))
        .bind(&remote_task_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .unwrap_or_else(|| format!("asmtask_{}", uuid::Uuid::new_v4().simple()));
        sqlx::query(
            r#"
            INSERT INTO asm_tasks
                (id, resource_id, resource_name, provider, project_id, owner_user_id,
                 creation_source, auto_ingest, remote_task_id, name, target, options_json, status,
                 progress, stage, summary_json, detail_json, last_error,
                 last_synced_at, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, 'legacy', 0, ?, ?, ?, '{}', ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(resource_id, remote_task_id) DO UPDATE SET
                name = CASE WHEN excluded.name = '' THEN asm_tasks.name ELSE excluded.name END,
                target = CASE WHEN excluded.target = '' THEN asm_tasks.target ELSE excluded.target END,
                status = excluded.status,
                progress = excluded.progress,
                stage = excluded.stage,
                summary_json = excluded.summary_json,
                detail_json = excluded.detail_json,
                last_error = excluded.last_error,
                last_synced_at = excluded.last_synced_at,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&local_id)
        .bind(resource.get::<String, _>("id"))
        .bind(resource.get::<String, _>("name"))
        .bind(provider)
        .bind(project_id)
        .bind(&authenticated.0.user.id)
        .bind(&remote_task_id)
        .bind(&name)
        .bind(&target)
        .bind(&status)
        .bind(progress)
        .bind(&stage)
        .bind(summary.to_string())
        .bind(item.to_string())
        .bind(&last_error)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    }
    Ok(())
}

pub(super) const RESOURCE_SELECT: &str = "SELECT id, name, provider, base_url, username, secret_ciphertext, auth_type, verify_tls, enabled, status, last_error, last_test_at, metadata_json, created_at, updated_at FROM asm_resources";
pub(super) const TASK_SELECT: &str = "SELECT id, batch_id, batch_index, batch_size, resource_id, resource_name, provider, project_id, conversation_id, collection_id, owner_user_id, creation_source, auto_ingest, ingested_assets, ingested_vulns, remote_task_id, name, target, options_json, status, progress, stage, summary_json, detail_json, last_error, last_synced_at, created_at, updated_at FROM asm_tasks";

pub async fn list_resources(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let rows = sqlx::query(&format!("{RESOURCE_SELECT} ORDER BY created_at DESC"))
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "resources": rows.iter().map(resource_json).collect::<Vec<_>>(),
        "providers": asm_upstream::providers(),
    })))
}

pub async fn create_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let name = required_text(&payload, "name")?;
    let raw_provider = required_text(&payload, "provider")?;
    let provider = asm_upstream::normalize_provider(&raw_provider)
        .ok_or_else(|| ApiError::BadRequest("unsupported ASM provider".into()))?
        .to_owned();
    if !asm_upstream::providers()
        .as_array()
        .is_some_and(|providers| providers.iter().any(|item| item["id"] == json!(provider)))
    {
        return Err(ApiError::BadRequest("unsupported ASM provider".into()));
    }
    let base_url = required_text(&payload, "base_url")?;
    validate_base_url(&base_url)?;
    let now = now();
    let id = uuid::Uuid::new_v4().to_string();
    let credential = payload
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let stored = asm_upstream::encrypt_credential(&state, &id, credential)?;
    let metadata = merge_resource_continuation_metadata(
        payload
            .get("metadata")
            .cloned()
            .unwrap_or_else(|| json!({})),
        &payload,
    );
    let result = sqlx::query(
        "INSERT INTO asm_resources (id, name, provider, base_url, username, secret_ciphertext, auth_type, verify_tls, enabled, metadata_json, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(name)
    .bind(provider)
    .bind(base_url)
    .bind(payload.get("username").and_then(Value::as_str).unwrap_or_default())
    .bind(stored)
    .bind(payload.get("auth_type").and_then(Value::as_str).unwrap_or("password"))
    .bind(i64::from(payload.get("verify_tls").and_then(Value::as_bool).unwrap_or(true)))
    .bind(i64::from(payload.get("enabled").and_then(Value::as_bool).unwrap_or(true)))
    .bind(metadata.to_string())
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await;
    if let Err(sqlx::Error::Database(error)) = &result
        && error.is_unique_violation()
    {
        return Err(ApiError::Conflict(
            "ASM resource name already exists".into(),
        ));
    }
    result.map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok((StatusCode::CREATED, Json(resource_json(&row))))
}

pub(super) fn validate_base_url(value: &str) -> Result<(), ApiError> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| ApiError::BadRequest("base_url must be a valid URL".into()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ApiError::BadRequest(
            "base_url must use http or https".into(),
        ));
    }
    Ok(())
}

pub async fn update_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let current = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_else(|| current.get("name"))
        .to_owned();
    let provider = payload
        .get("provider")
        .and_then(Value::as_str)
        .map(|value| {
            asm_upstream::normalize_provider(value)
                .ok_or_else(|| ApiError::BadRequest("unsupported ASM provider".into()))
        })
        .transpose()?
        .map(str::to_owned)
        .unwrap_or_else(|| current.get("provider"));
    let base_url = payload
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or_else(|| current.get("base_url"))
        .to_owned();
    validate_base_url(&base_url)?;
    let credential = payload
        .get("credential")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(|value| asm_upstream::encrypt_credential(&state, &id, value))
        .transpose()?
        .unwrap_or_else(|| current.get("secret_ciphertext"));
    let metadata = merge_resource_continuation_metadata(
        payload.get("metadata").cloned().unwrap_or_else(|| {
            serde_json::from_str(&current.get::<String, _>("metadata_json"))
                .unwrap_or_else(|_| json!({}))
        }),
        &payload,
    );
    sqlx::query(
        "UPDATE asm_resources SET name = ?, provider = ?, base_url = ?, username = ?, secret_ciphertext = ?, auth_type = ?, verify_tls = ?, enabled = ?, metadata_json = ?, updated_at = ? WHERE id = ?",
    )
    .bind(name)
    .bind(provider)
    .bind(base_url)
    .bind(payload.get("username").and_then(Value::as_str).unwrap_or_else(|| current.get("username")))
    .bind(credential)
    .bind(payload.get("auth_type").and_then(Value::as_str).unwrap_or_else(|| current.get("auth_type")))
    .bind(i64::from(payload.get("verify_tls").and_then(Value::as_bool).unwrap_or_else(|| current.get::<i64, _>("verify_tls") != 0)))
    .bind(i64::from(payload.get("enabled").and_then(Value::as_bool).unwrap_or_else(|| current.get::<i64, _>("enabled") != 0)))
    .bind(metadata.to_string())
    .bind(now())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(Json(resource_json(&row)))
}

pub async fn delete_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let result = sqlx::query("DELETE FROM asm_resources WHERE id = ?")
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound("ASM resource not found".into()));
    }
    Ok(Json(json!({ "message": "ASM 资源已删除" })))
}

pub async fn test_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    if row.get::<i64, _>("enabled") == 0 {
        return Err(ApiError::BadRequest("ASM resource is disabled".into()));
    }
    let result = asm_upstream::test_connection(&state, &id).await;
    let (healthy, error) = match &result {
        Ok(_) => (true, String::new()),
        Err(error) => (false, error.to_string()),
    };
    sqlx::query("UPDATE asm_resources SET status = ?, last_error = ?, last_test_at = ?, updated_at = ? WHERE id = ?")
        .bind(if healthy { "healthy" } else { "error" })
        .bind(&error)
        .bind(now())
        .bind(now())
        .bind(&id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let result = result?;
    Ok(Json(json!({
        "message": "连接成功",
        "result": result,
    })))
}

pub async fn task_profile(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    if row.get::<i64, _>("enabled") == 0 {
        return Err(ApiError::BadRequest("ASM resource is disabled".into()));
    }
    let provider =
        asm_upstream::normalize_provider(&row.get::<String, _>("provider")).unwrap_or("arl");
    let profile = asm_upstream::task_profile(&state, &id, "").await?;
    Ok(Json(enrich_task_profile(provider, &id, profile)))
}

pub(super) fn task_option_kinds(profile: &Value) -> Vec<String> {
    let mut kinds = Vec::new();
    if let Some(items) = profile
        .get("dynamic_option_kinds")
        .and_then(Value::as_array)
    {
        for item in items {
            let Some(kind) = item.as_str() else {
                continue;
            };
            let kind = kind.trim().to_ascii_lowercase();
            if kind.is_empty() || kind == "all" || kinds.contains(&kind) {
                continue;
            }
            kinds.push(kind);
        }
    }
    kinds
}

pub(super) fn enrich_task_profile(provider: &str, resource_id: &str, mut profile: Value) -> Value {
    if !profile.is_object() {
        profile = json!({});
    }
    let presets = asm_upstream::template_presets(provider);
    let mut kinds = task_option_kinds(&profile);
    if !presets.is_empty() && !kinds.iter().any(|kind| kind == "template_presets") {
        kinds.push("template_presets".into());
    }
    if let Some(object) = profile.as_object_mut() {
        if !presets.is_empty() {
            object.insert("dynamic_option_kinds".into(), json!(kinds.clone()));
            object.insert("template_presets".into(), json!(presets));
            object.insert(
                "template_preset_query".into(),
                json!("asm_list_task_options(kind=template_presets)"),
            );
            let template_kind = if provider == asm_upstream::PROVIDER_ARL {
                "policy"
            } else {
                "task_template"
            };
            object.insert(
                "template_creation".into(),
                json!({
                    "tool": "asm_create_template",
                    "provider_kind": template_kind,
                    "recommended_mode": "preset_id",
                    "idempotent_presets": true,
                }),
            );
        }
        object.insert("resource_id".into(), json!(resource_id));
        object.insert("task_option_query_modes".into(), json!(["single", "all"]));
        object.insert(
            "task_option_all_note".into(),
            json!("kind=all 会按当前分页批量读取所有列表型动态选项；*_detail 类型需要 id，必须单独查询"),
        );
    }
    profile
}

pub async fn task_options(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    task_options_impl(
        &state,
        &authenticated,
        &id,
        &query.kind,
        &query.query,
        &query.option_id,
        query.page,
        query.page_size,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn task_options_impl(
    state: &AppState,
    authenticated: &Authenticated,
    resource_id: &str,
    kind: &str,
    query: &str,
    option_id: &str,
    page: i64,
    page_size: i64,
) -> Result<Json<Value>, ApiError> {
    let _ = authenticated;
    let row = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(resource_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    if row.get::<i64, _>("enabled") == 0 {
        return Err(ApiError::BadRequest("ASM resource is disabled".into()));
    }
    let provider =
        asm_upstream::normalize_provider(&row.get::<String, _>("provider")).unwrap_or("arl");
    let kind = kind.trim().to_ascii_lowercase();
    let page = page.max(1);
    let page_size = if page_size <= 0 {
        20
    } else {
        page_size.clamp(1, 200)
    };
    if kind.is_empty() {
        let profile = asm_upstream::task_profile(state, resource_id, "").await?;
        let mut profile = enrich_task_profile(provider, resource_id, profile);
        if let Some(object) = profile.as_object_mut() {
            object.insert(
                "supported_kinds".into(),
                object
                    .get("dynamic_option_kinds")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            );
        }
        return Ok(Json(profile));
    }
    if kind == "template_presets" {
        let presets = asm_upstream::template_presets(provider);
        if presets.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "{} 暂未提供内置扫描模板",
                provider_display_name(provider)
            )));
        }
        return Ok(Json(json!({
            "provider": provider,
            "resource_id": resource_id,
            "kind": "template_presets",
            "options": { "items": presets, "total": presets.len() },
        })));
    }
    if kind == "all" {
        let profile = asm_upstream::task_profile(state, resource_id, "").await?;
        let profile = enrich_task_profile(provider, resource_id, profile);
        let mut kinds = task_option_kinds(&profile);
        if !asm_upstream::template_presets(provider).is_empty()
            && !kinds.iter().any(|kind| kind == "template_presets")
        {
            kinds.push("template_presets".into());
        }
        if kinds.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "{} 未声明可查询的动态选项类别",
                provider_display_name(provider)
            )));
        }
        let mut options = serde_json::Map::new();
        let mut errors = serde_json::Map::new();
        let mut queried_kinds = Vec::new();
        let mut skipped_kinds = Vec::new();
        for child_kind in &kinds {
            if child_kind.ends_with("_detail") {
                skipped_kinds.push(json!({
                    "kind": child_kind,
                    "reason": "该类型需要 id，请使用具体 kind 和 id 单独查询",
                }));
                continue;
            }
            queried_kinds.push(child_kind.clone());
            let result = if child_kind == "template_presets" {
                let presets = asm_upstream::template_presets(provider);
                Ok(json!({
                    "provider": provider,
                    "resource_id": resource_id,
                    "kind": "template_presets",
                    "options": { "items": presets, "total": presets.len() },
                }))
            } else {
                asm_upstream::list_task_options(
                    state,
                    resource_id,
                    child_kind,
                    query,
                    "",
                    page,
                    page_size,
                )
                .await
            };
            match result {
                Ok(value) => {
                    let payload = value.get("options").cloned().unwrap_or(value);
                    options.insert(child_kind.clone(), payload);
                }
                Err(error) => {
                    errors.insert(child_kind.clone(), json!(error.to_string()));
                }
            }
        }
        let partial = !errors.is_empty();
        let mut response = json!({
            "provider": provider,
            "resource_id": resource_id,
            "kind": "all",
            "query": query,
            "page": page,
            "page_size": page_size,
            "supported_kinds": kinds,
            "queried_kinds": queried_kinds,
            "skipped_kinds": skipped_kinds,
            "options": options,
            "partial": partial,
        });
        if partial {
            response["errors"] = Value::Object(errors);
        }
        return Ok(Json(response));
    }
    asm_upstream::list_task_options(state, resource_id, &kind, query, option_id, page, page_size)
        .await
        .map(Json)
}

pub async fn create_task(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let trigger = payload.get("agent_trigger");
    let trigger_enabled = trigger
        .and_then(|value| value.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    validate_agent_trigger(&state, &authenticated, trigger).await?;
    let mut effective_payload = payload.clone();
    if effective_payload
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .is_empty()
        && trigger_enabled
        && let Some(project_id) = trigger
            .and_then(|value| value.get("project_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    {
        effective_payload["project_id"] = json!(project_id);
    }
    let creation_source = if trigger_enabled {
        "task_center_auto_agent"
    } else {
        "task_center"
    };
    let mut result = create_task_core(
        &state,
        &authenticated,
        &id,
        &effective_payload,
        None,
        creation_source,
    )
    .await?;
    if trigger_enabled
        && let Err(error) = provision_task_center_agent(
            &state,
            &authenticated,
            &id,
            &effective_payload,
            trigger.unwrap_or(&Value::Null),
            &mut result,
        )
        .await
    {
        result["agent_continuation"] = json!({
            "status": "failed",
            "trigger_source": "task_center",
            "message": error.to_string(),
        });
    }
    Ok((StatusCode::CREATED, Json(result)))
}

pub(super) fn normalize_agent_mode(value: &str) -> Result<&'static str, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "single" | "eino_single" | "rust_native" => Ok("single"),
        "deep" => Ok("deep"),
        "plan_execute" => Ok("plan_execute"),
        "supervisor" => Ok("supervisor"),
        other => Err(ApiError::BadRequest(format!(
            "不支持的 Agent 模式: {other}"
        ))),
    }
}

pub(super) fn multi_agent_enabled(state: &AppState) -> bool {
    state
        .config_document
        .read()
        .ok()
        .and_then(|document| {
            document
                .get("multi_agent")
                .and_then(|section| section.get("enabled"))
                .and_then(serde_yaml::Value::as_bool)
        })
        .unwrap_or(false)
}

pub(super) async fn validate_agent_trigger(
    state: &AppState,
    authenticated: &Authenticated,
    trigger: Option<&Value>,
) -> Result<(), ApiError> {
    let Some(trigger) = trigger else {
        return Ok(());
    };
    if !trigger
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(());
    }
    for permission in ["agent:execute", "chat:read", "chat:write"] {
        if !authenticated.0.has_permission(permission) {
            return Err(ApiError::Forbidden(format!(
                "当前用户缺少 {permission} 权限"
            )));
        }
    }
    let project_id = trigger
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
        return Err(ApiError::Forbidden(
            "无权在所选项目中创建 Agent 对话".into(),
        ));
    }
    let mode = normalize_agent_mode(
        trigger
            .get("agent_mode")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )?;
    if mode != "single" && !multi_agent_enabled(state) {
        return Err(ApiError::BadRequest(format!(
            "当前系统未启用多代理，不能使用 {mode} 模式"
        )));
    }
    let role = trigger
        .get("role_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !role.is_empty() && role != "默认" && !state.runtime.role_available(role) {
        return Err(ApiError::BadRequest(format!("角色 {role} 不存在或未启用")));
    }
    let review_mode = trigger
        .get("review_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("off")
        .to_ascii_lowercase();
    if !matches!(review_mode.as_str(), "off" | "approval" | "review_edit") {
        return Err(ApiError::BadRequest(format!(
            "不支持的审查模式: {review_mode}"
        )));
    }
    let reviewer = trigger
        .get("reviewer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("human")
        .to_ascii_lowercase();
    if !matches!(reviewer.as_str(), "human" | "audit_agent") {
        return Err(ApiError::BadRequest(format!("不支持的审批方: {reviewer}")));
    }
    let timeout = trigger
        .get("timeout_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if !(0..=86400).contains(&timeout) {
        return Err(ApiError::BadRequest(
            "审批等待时限必须在 0 到 86400 秒之间".into(),
        ));
    }
    let prompt = trigger
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if prompt.chars().count() > 8000 {
        return Err(ApiError::BadRequest(
            "Agent 提示词不能超过 8000 个字符".into(),
        ));
    }
    Ok(())
}

pub(super) fn continuation_result_task_ids(result: &Value) -> Vec<String> {
    if let Some(items) = result.get("local_task_ids").and_then(Value::as_array) {
        let values = items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !values.is_empty() {
            return values;
        }
    }
    result
        .get("local_task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| vec![value.to_owned()])
        .unwrap_or_default()
}

pub(super) async fn attach_auto_continuation(
    state: &AppState,
    resource: &sqlx::sqlite::SqliteRow,
    result: &mut Value,
    conversation_id: Option<&str>,
    owner_user_id: Option<&str>,
) {
    let metadata = serde_json::from_str::<Value>(&resource.get::<String, _>("metadata_json"))
        .unwrap_or_else(|_| json!({}));
    let settings = resource_continuation_settings(&metadata);
    let behavior = settings.behavior.clone();
    let mut info = json!({
        "behavior": behavior,
        "delivery_mode": settings.delivery_mode,
        "status": "disabled",
    });
    if behavior == CONTINUATION_NONE {
        info["wait_strategy"] = json!("manual_follow_up");
        info["message"] =
            json!("该 ASM 资源已关闭自动续跑；任务仍在后台执行，稍后可由用户主动查看");
        result["agent_continuation"] = info;
        return;
    }
    let task_ids = continuation_result_task_ids(result);
    let conversation_id = conversation_id.unwrap_or_default().trim();
    let owner_user_id = owner_user_id.unwrap_or_default().trim();
    if task_ids.is_empty() || conversation_id.is_empty() || owner_user_id.is_empty() {
        info["status"] = json!("not_linked");
        info["wait_strategy"] = json!("manual_follow_up");
        info["message"] =
            json!("当前任务未关联 Agent 对话；结果仍会自动本地化，但不会自动续跑对话");
        result["agent_continuation"] = info;
        return;
    }
    match insert_continuation(
        state,
        &task_ids,
        conversation_id,
        owner_user_id,
        "agent_mcp",
        &behavior,
        &settings.delivery_mode,
        &settings.running_prompt,
        &settings.idle_prompt,
    )
    .await
    {
        Ok(item) => {
            info["id"] = json!(item.id);
            info["status"] = json!("waiting");
            if behavior == CONTINUATION_NOTIFY_ONLY {
                info["wait_strategy"] = json!("record_only");
                info["message"] = json!(
                    "系统会在后台跟踪并本地化结果，但当前资源设置为仅记录完成，不自动恢复对话"
                );
            } else {
                info["wait_strategy"] = json!("system_managed");
                info["message"] =
                    json!("系统会在后台等待扫描及结果本地化完成，并按资源设置自动恢复当前对话");
            }
        }
        Err(error) => {
            info["status"] = json!("failed");
            info["message"] = json!(error.to_string());
        }
    }
    result["agent_continuation"] = info;
}

pub(super) async fn attach_manual_continuation(
    state: &AppState,
    resource_id: &str,
    result: &mut Value,
    conversation_id: &str,
    owner_user_id: &str,
    prompt: &str,
) -> Result<(), ApiError> {
    let task_ids = continuation_result_task_ids(result);
    if task_ids.is_empty() {
        return Err(ApiError::Internal(
            "ASM 任务未生成可持久化的本地任务 ID".into(),
        ));
    }
    if conversation_id.trim().is_empty() || owner_user_id.trim().is_empty() {
        return Err(ApiError::BadRequest("Agent 对话和所属用户不能为空".into()));
    }
    sqlx::query_scalar::<_, String>("SELECT id FROM asm_resources WHERE id = ?")
        .bind(resource_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    let prompt = if prompt.trim().is_empty() {
        DEFAULT_TASK_CENTER_PROMPT.to_owned()
    } else {
        truncate_chars(prompt.trim(), 8000)
    };
    let item = insert_continuation(
        state,
        &task_ids,
        conversation_id,
        owner_user_id,
        "task_center",
        CONTINUATION_AUTO,
        DELIVERY_AFTER_TURN,
        &prompt,
        &prompt,
    )
    .await?;
    result["agent_continuation"] = json!({
        "id": item.id,
        "status": item.status,
        "behavior": item.behavior,
        "delivery_mode": item.delivery_mode,
        "trigger_source": item.trigger_source,
        "conversation_id": conversation_id,
        "wait_strategy": "system_managed",
        "message": "扫描结果与截图本地化完成后，系统将自动启动所选项目中的 Agent 对话",
    });
    Ok(())
}

pub(super) async fn provision_task_center_agent(
    state: &AppState,
    authenticated: &Authenticated,
    resource_id: &str,
    payload: &Value,
    trigger: &Value,
    result: &mut Value,
) -> Result<(), ApiError> {
    let mode = normalize_agent_mode(
        trigger
            .get("agent_mode")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )?;
    let role = trigger
        .get("role_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("默认");
    let title_source = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| payload.get("target").and_then(Value::as_str))
        .unwrap_or_default();
    let title = truncate_chars(&format!("ASM 自动分析 · {title_source}"), 100);
    let project_id = trigger
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            payload
                .get("project_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_default();
    let conversation = state
        .db
        .create_conversation(&authenticated.0.user.id, &title, project_id)
        .await
        .map_err(|error| ApiError::Internal(format!("创建自动分析对话失败: {error}")))?;
    let cleanup = |state: AppState, conversation_id: String| async move {
        let _ = sqlx::query("DELETE FROM hitl_conversation_configs WHERE conversation_id = ?")
            .bind(&conversation_id)
            .execute(state.db.pool())
            .await;
        let _ = state.db.delete_conversation(&conversation_id).await;
    };
    let configured = async {
        sqlx::query(
            "UPDATE conversations SET role_name = ?, agent_mode = ?, updated_at = ? WHERE id = ?",
        )
        .bind(role)
        .bind(mode)
        .bind(now())
        .bind(&conversation.id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        let review_mode = trigger
            .get("review_mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("off")
            .to_ascii_lowercase();
        let reviewer = trigger
            .get("reviewer")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("human")
            .to_ascii_lowercase();
        let config = crate::hitl::HitlConversationConfig {
            enabled: review_mode != "off",
            mode: review_mode.clone(),
            sensitive_tools: Vec::new(),
            timeout_seconds: trigger
                .get("timeout_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            reviewer,
        };
        state
            .db
            .upsert_hitl_conversation_config(&conversation.id, &config)
            .await?;
        let prompt = trigger
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        attach_manual_continuation(
            state,
            resource_id,
            result,
            &conversation.id,
            &authenticated.0.user.id,
            prompt,
        )
        .await?;
        Ok::<(), ApiError>(())
    }
    .await;
    if let Err(error) = configured {
        cleanup(state.clone(), conversation.id.clone()).await;
        return Err(error);
    }
    Ok(())
}

pub(super) async fn create_task_core(
    state: &AppState,
    authenticated: &Authenticated,
    resource_id: &str,
    payload: &Value,
    conversation_id: Option<&str>,
    creation_source: &str,
) -> Result<Value, ApiError> {
    let resource = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
        .bind(resource_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    if resource.get::<i64, _>("enabled") == 0 {
        return Err(ApiError::BadRequest("ASM resource is disabled".into()));
    }
    let target = required_text(payload, "target")?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !project_id.is_empty() {
        if authenticated.0.scope != "all"
            && !state
                .db
                .user_can_access_project(
                    &authenticated.0.user.id,
                    &authenticated.0.scope,
                    &project_id,
                )
                .await?
        {
            return Err(ApiError::Forbidden("无权访问所选项目".into()));
        }
        validate_project_target_scope(state, &project_id, &target).await?;
    }
    let options = payload.get("options").cloned().unwrap_or_else(|| json!({}));
    if !options.is_object() {
        return Err(ApiError::BadRequest("options must be an object".into()));
    }
    let task_name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| target.clone());
    let upstream =
        asm_upstream::create_task(state, resource_id, &task_name, &target, &options).await?;
    let provider = resource.get::<String, _>("provider");
    let normalized_provider = asm_upstream::normalize_provider(&provider).unwrap_or("arl");
    let default_status = upstream
        .pointer("/task/status")
        .and_then(Value::as_str)
        .map(normalize_task_status)
        .unwrap_or_else(|| "submitted".to_owned());
    let entries = created_task_entries(normalized_provider, &target, &upstream, &default_status);
    if entries.is_empty() {
        let mut result = json!({
            "remote": upstream,
            "history_recorded": false,
            "history_recorded_count": 0,
            "history_expected_count": 0,
            "history_warning": "ASM upstream accepted the task but did not return a task ID",
        });
        attach_auto_continuation(
            state,
            &resource,
            &mut result,
            conversation_id,
            Some(&authenticated.0.user.id),
        )
        .await;
        return Ok(result);
    }
    let batch_id = format!(
        "asmbatch_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..20]
    );
    let batch_size = entries.len() as i64;
    let auto_ingest = payload
        .get("auto_ingest")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let history_options = task_history_options(normalized_provider, &options, &upstream);
    let options_json = history_options.to_string();
    let mut local_task_ids = Vec::with_capacity(entries.len());
    let mut remote_task_ids = Vec::with_capacity(entries.len());
    let mut history_records = Vec::with_capacity(entries.len());
    let mut warnings = Vec::new();
    let now = now();
    for (index, entry) in entries.iter().enumerate() {
        let existing = sqlx::query_scalar::<_, String>(
            "SELECT id FROM asm_tasks WHERE resource_id = ? AND remote_task_id = ?",
        )
        .bind(resource_id)
        .bind(&entry.remote_task_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        let local_id = if let Some(existing_id) = existing {
            let result = sqlx::query(
                r#"
                UPDATE asm_tasks
                SET batch_id = ?, batch_index = ?, batch_size = ?,
                    creation_source = ?, options_json = ?, auto_ingest = ?,
                    project_id = CASE WHEN ? = '' THEN project_id ELSE ? END,
                    conversation_id = CASE WHEN ? = '' THEN conversation_id ELSE ? END,
                    owner_user_id = CASE WHEN ? = '' THEN owner_user_id ELSE ? END,
                    target = CASE WHEN target = '' THEN ? ELSE target END,
                    updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(&batch_id)
            .bind(index as i64)
            .bind(batch_size)
            .bind(creation_source)
            .bind(&options_json)
            .bind(i64::from(auto_ingest))
            .bind(&project_id)
            .bind(&project_id)
            .bind(conversation_id.unwrap_or_default())
            .bind(conversation_id.unwrap_or_default())
            .bind(&authenticated.0.user.id)
            .bind(&authenticated.0.user.id)
            .bind(&entry.target)
            .bind(&now)
            .bind(&existing_id)
            .execute(state.db.pool())
            .await;
            if let Err(error) = result {
                warnings.push(format!("{}: {error}", entry.remote_task_id));
                continue;
            }
            existing_id
        } else {
            let local_id = format!(
                "asmtask_{}",
                &uuid::Uuid::new_v4().simple().to_string()[..20]
            );
            let result = sqlx::query(
                r#"
                INSERT INTO asm_tasks
                    (id, batch_id, batch_index, batch_size, resource_id, resource_name,
                     provider, project_id, conversation_id, owner_user_id, creation_source,
                     auto_ingest, remote_task_id, name, target, options_json, status,
                     summary_json, detail_json, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&local_id)
            .bind(&batch_id)
            .bind(index as i64)
            .bind(batch_size)
            .bind(resource_id)
            .bind(resource.get::<String, _>("name"))
            .bind(normalized_provider)
            .bind(&project_id)
            .bind(conversation_id.unwrap_or_default())
            .bind(&authenticated.0.user.id)
            .bind(creation_source)
            .bind(i64::from(auto_ingest))
            .bind(&entry.remote_task_id)
            .bind(&task_name)
            .bind(&entry.target)
            .bind(&options_json)
            .bind(&entry.status)
            .bind("{}")
            .bind(entry.detail.to_string())
            .bind(&now)
            .bind(&now)
            .execute(state.db.pool())
            .await;
            if let Err(error) = result {
                warnings.push(format!("{}: {error}", entry.remote_task_id));
                continue;
            }
            local_id
        };
        let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
            .bind(&local_id)
            .fetch_one(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        local_task_ids.push(local_id);
        remote_task_ids.push(entry.remote_task_id.clone());
        history_records.push(json!({
            "local_task_id": row.get::<String, _>("id"),
            "remote_task_id": row.get::<String, _>("remote_task_id"),
            "target": row.get::<String, _>("target"),
            "status": row.get::<String, _>("status"),
        }));
    }
    let first_row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(local_task_ids.first())
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    let task = match first_row.as_ref() {
        Some(row) => task_with_result_sync(state, row).await,
        None => json!({}),
    };
    let mut result = json!({
        "task": task.clone(),
        "remote": upstream,
        "batch_id": batch_id,
        "history_recorded": !local_task_ids.is_empty(),
        "history_recorded_count": local_task_ids.len(),
        "history_expected_count": entries.len(),
    });
    if let Some(first_id) = local_task_ids.first() {
        result["local_task_id"] = json!(first_id);
        result["local_task_ids"] = json!(local_task_ids);
        result["remote_task_ids"] = json!(remote_task_ids);
        result["history_records"] = json!(history_records);
    }
    if !warnings.is_empty() {
        result["history_warning"] = json!(warnings.join("; "));
        result["history_partial"] =
            json!(!local_task_ids.is_empty() && local_task_ids.len() < entries.len());
    }
    attach_auto_continuation(
        state,
        &resource,
        &mut result,
        conversation_id,
        Some(&authenticated.0.user.id),
    )
    .await;
    Ok(result)
}

