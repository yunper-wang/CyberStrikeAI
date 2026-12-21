use super::*;

pub async fn task_results(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    let asset_type = query
        .get("asset_type")
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "site".to_owned());
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    if !asm_upstream::supports_result_type(provider, &asset_type) {
        return Err(ApiError::BadRequest(format!(
            "{} 不支持结果类型: {asset_type}",
            provider_display_name(provider)
        )));
    }
    let search = query
        .get("query")
        .cloned()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let page = query
        .get("page")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let page_size = query
        .get("page_size")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(50);
    let page_size = if page_size <= 0 {
        50
    } else {
        page_size.clamp(1, 100)
    };
    let mut sync_view = result_sync_view(&state, &task).await?;
    let mut completed = sync_type_completed(&sync_view, &asset_type);
    let mut cached_at = sync_type_synced_at(&sync_view, &asset_type);
    if !completed && task.get::<String, _>("status") == "completed" {
        let _ = sync_asset_type(&state, &task, &asset_type).await;
        sync_view = result_sync_view(&state, &task).await?;
        completed = sync_type_completed(&sync_view, &asset_type);
        cached_at = sync_type_synced_at(&sync_view, &asset_type);
    }
    let total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM asm_result_items WHERE task_id = ? AND asset_type = ? AND (? = '' OR search_text LIKE ?)",
    )
    .bind(&id)
    .bind(&asset_type)
    .bind(&search)
    .bind(format!("%{search}%"))
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let rows = sqlx::query(
        "SELECT asset_type, item_key, provider_key, payload_json, updated_at FROM asm_result_items WHERE task_id = ? AND asset_type = ? AND (? = '' OR search_text LIKE ?) ORDER BY sort_order, item_key LIMIT ? OFFSET ?",
    )
    .bind(&id)
    .bind(&asset_type)
    .bind(&search)
    .bind(format!("%{search}%"))
    .bind(page_size)
    .bind((page - 1) * page_size)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            let raw = serde_json::from_str::<Value>(&row.get::<String, _>("payload_json"))
                .unwrap_or_else(|_| json!({}));
            let mut item = raw.clone();
            if let Some(object) = item.as_object_mut() {
                object
                    .entry("asset_type".to_owned())
                    .or_insert_with(|| json!(row.get::<String, _>("asset_type")));
                object
                    .entry("item_key".to_owned())
                    .or_insert_with(|| json!(row.get::<String, _>("item_key")));
                object.insert("_item_key".into(), json!(row.get::<String, _>("item_key")));
                object.insert(
                    "provider_key".into(),
                    json!(row.get::<String, _>("provider_key")),
                );
                object.insert(
                    "updated_at".into(),
                    json!(row.get::<String, _>("updated_at")),
                );
                object.insert("payload".into(), raw);
            } else {
                item = json!({
                    "asset_type": row.get::<String, _>("asset_type"),
                    "item_key": row.get::<String, _>("item_key"),
                    "provider_key": row.get::<String, _>("provider_key"),
                    "payload": raw,
                    "updated_at": row.get::<String, _>("updated_at"),
                });
            }
            item
        })
        .collect::<Vec<_>>();
    let mut payload = json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
    });
    let mut source = "local";
    let mut stale = !completed;
    if total == 0
        && !completed
        && let Some(legacy) = sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM asm_task_results WHERE task_id = ? AND asset_type = ?",
        )
        .bind(&id)
        .bind(&asset_type)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
    {
        payload = serde_json::from_str::<Value>(&legacy).unwrap_or_else(|_| json!({}));
        source = "legacy_cache";
        stale = true;
    }
    let screenshots = load_task_screenshots(&state, &id).await?;
    let (screenshot_caching, screenshot_error) = screenshot_sync_state(&state, &id).await?;
    let mut result = json!({
        "task_id": id,
        "asset_type": asset_type,
        "payload": payload,
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "stale": stale,
        "cached_at": cached_at,
        "screenshots": screenshots,
        "screenshot_caching": screenshot_caching,
        "source": source,
        "sync": sync_view,
        "result_types": asm_upstream::result_types(provider),
    });
    if !screenshot_error.is_empty() {
        result["screenshot_error"] = json!(screenshot_error);
    }
    Ok(Json(result))
}

pub async fn task_result_detail(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    let asset_type = query
        .get("asset_type")
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "site".to_owned());
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    if !asm_upstream::supports_result_type(provider, &asset_type) {
        return Err(ApiError::BadRequest(format!(
            "{} 不支持结果详情类型: {asset_type}",
            provider_display_name(provider)
        )));
    }
    let item_key = query
        .get("key")
        .or_else(|| query.get("item_key"))
        .map(String::as_str)
        .unwrap_or_default()
        .trim();
    if item_key.is_empty() {
        return Err(ApiError::BadRequest("结果详情 key 不能为空".into()));
    }
    let lookup = sqlx::query(
        "SELECT asset_type, item_key, provider_key, payload_json, updated_at FROM asm_result_items WHERE task_id = ? AND asset_type = ? AND item_key = ?",
    )
    .bind(&id)
    .bind(&asset_type)
    .bind(item_key)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = match lookup {
        Some(row) => row,
        None => {
            let _ = sync_asset_type(&state, &task, &asset_type).await?;
            sqlx::query(
                "SELECT asset_type, item_key, provider_key, payload_json, updated_at FROM asm_result_items WHERE task_id = ? AND asset_type = ? AND item_key = ?",
            )
            .bind(&id)
            .bind(&asset_type)
            .bind(item_key)
            .fetch_optional(state.db.pool())
            .await
            .map_err(DatabaseError::from)?
            .ok_or_else(|| ApiError::NotFound("ASM 本地结果详情不存在".into()))?
        }
    };
    let value = serde_json::from_str::<Value>(&row.get::<String, _>("payload_json"))
        .unwrap_or_else(|_| json!({}));
    let detail = value.get("provider_detail").cloned().unwrap_or(value);
    Ok(Json(detail))
}

pub(super) fn sync_type_completed(sync: &Value, asset_type: &str) -> bool {
    sync.get("types")
        .and_then(Value::as_array)
        .is_some_and(|types| {
            types.iter().any(|item| {
                item.get("asset_type").and_then(Value::as_str) == Some(asset_type)
                    && item.get("status").and_then(Value::as_str) == Some("completed")
            })
        })
}

pub(super) fn sync_type_synced_at(sync: &Value, asset_type: &str) -> Option<String> {
    sync.get("types")
        .and_then(Value::as_array)
        .and_then(|types| {
            types.iter().find_map(|item| {
                if item.get("asset_type").and_then(Value::as_str) == Some(asset_type) {
                    item.get("synced_at")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                } else {
                    None
                }
            })
        })
}

pub async fn request_results_sync(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    let updated_at = now();
    for result_type in asm_upstream::result_types(provider) {
        if let Some(asset_type) = result_type.get("id").and_then(Value::as_str) {
            sqlx::query(
                "INSERT INTO asm_result_sync_states (task_id, asset_type, status, last_error, updated_at) VALUES (?, ?, 'pending', '', ?) ON CONFLICT(task_id, asset_type) DO UPDATE SET status = 'pending', last_error = '', updated_at = excluded.updated_at",
            )
            .bind(&id)
            .bind(asset_type)
            .bind(&updated_at)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
    }
    let view = result_sync_view(&state, &task).await?;
    let state_for_sync = state.clone();
    let task_id = id.clone();
    tokio::spawn(async move {
        if let Ok(Some(task_for_sync)) = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
            .bind(&task_id)
            .fetch_optional(state_for_sync.db.pool())
            .await
        {
            let _ = sync_task_result_types(&state_for_sync, &task_for_sync, &[]).await;
        }
    });
    Ok((StatusCode::ACCEPTED, Json(view)))
}

pub async fn sync_screenshots(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("mcp:write") {
        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    sync_task_screenshots_impl(&state, &task).await.map(Json)
}

pub(crate) async fn sync_task_screenshots_impl(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
) -> Result<Value, ApiError> {
    let id: String = task.get("id");
    let started_at = now();
    sqlx::query(
        "INSERT INTO asm_screenshot_sync_states (task_id, status, last_error, started_at, updated_at) VALUES (?, 'syncing', '', ?, ?) ON CONFLICT(task_id) DO UPDATE SET status = 'syncing', last_error = '', started_at = excluded.started_at, updated_at = excluded.updated_at",
    )
    .bind(&id)
    .bind(&started_at)
    .bind(&started_at)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let outcome = sync_task_screenshots_body(state, task, &id).await;
    match &outcome {
        Ok(value) => {
            let error_text = value["errors"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            sqlx::query(
                "UPDATE asm_screenshot_sync_states SET status = 'completed', discovered = ?, downloaded = ?, skipped = ?, last_error = ?, synced_at = ?, updated_at = ? WHERE task_id = ?",
            )
            .bind(value["discovered"].as_i64().unwrap_or(0))
            .bind(value["downloaded"].as_i64().unwrap_or(0))
            .bind(value["skipped"].as_i64().unwrap_or(0))
            .bind(truncate_chars(&error_text, 2000))
            .bind(now())
            .bind(now())
            .bind(&id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
        Err(error) => {
            sqlx::query(
                "UPDATE asm_screenshot_sync_states SET status = 'failed', last_error = ?, updated_at = ? WHERE task_id = ?",
            )
            .bind(truncate_chars(&error.to_string(), 2000))
            .bind(now())
            .bind(&id)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
    }
    outcome
}

pub(super) async fn sync_task_screenshots_body(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
    id: &str,
) -> Result<Value, ApiError> {
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    let mut result_types = vec!["site".to_owned()];
    if provider == asm_upstream::PROVIDER_XINGRIN {
        result_types.insert(0, "screenshot".to_owned());
    }
    for result_type in &result_types {
        let _ = sync_asset_type_inner(state, task, result_type).await;
    }
    let rows = sqlx::query(
        "SELECT payload_json FROM asm_result_items WHERE task_id = ? AND asset_type IN ('site', 'screenshot')",
    )
    .bind(id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let mut references = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        if let Ok(value) = serde_json::from_str::<Value>(&row.get::<String, _>("payload_json")) {
            collect_screenshot_references(&value, &mut references, &mut seen);
        }
    }
    let existing_rows =
        sqlx::query("SELECT source_url, file_path FROM asm_screenshots WHERE task_id = ?")
            .bind(id)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
    let existing = existing_rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("source_url"),
                row.get::<String, _>("file_path"),
            )
        })
        .collect::<HashMap<_, _>>();
    let screenshot_dir = asm_screenshot_root(state).join(id);
    tokio::fs::create_dir_all(&screenshot_dir)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let discovered = references.len();
    let mut downloaded = 0_usize;
    let mut skipped = 0_usize;
    let mut errors = Vec::new();
    for reference in references.into_iter().take(200) {
        if existing
            .get(&reference.url)
            .is_some_and(|path| std::path::Path::new(path).is_file())
        {
            skipped += 1;
            continue;
        }
        match asm_upstream::fetch_screenshot(
            state,
            &task.get::<String, _>("resource_id"),
            &reference.url,
        )
        .await
        {
            Ok((bytes, content_type)) => {
                let digest = hex::encode(Sha256::digest(&bytes));
                let extension = match content_type.as_str() {
                    "image/jpeg" => ".jpg",
                    "image/png" => ".png",
                    "image/gif" => ".gif",
                    "image/webp" => ".webp",
                    _ => ".img",
                };
                let file_path = screenshot_dir.join(format!("{}{extension}", &digest[..32]));
                if let Err(error) = tokio::fs::write(&file_path, &bytes).await {
                    errors.push(error.to_string());
                    continue;
                }
                let screenshot_id = format!("asmshot_{}", uuid::Uuid::new_v4().simple());
                let file_path = file_path.to_string_lossy().to_string();
                sqlx::query(
                    "INSERT INTO asm_screenshots (id, task_id, source_url, label, file_path, content_type, size_bytes, sha256, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(task_id, source_url) DO UPDATE SET label = excluded.label, file_path = excluded.file_path, content_type = excluded.content_type, size_bytes = excluded.size_bytes, sha256 = excluded.sha256",
                )
                .bind(&screenshot_id)
                .bind(id)
                .bind(&reference.url)
                .bind(&reference.label)
                .bind(&file_path)
                .bind(&content_type)
                .bind(bytes.len() as i64)
                .bind(&digest)
                .bind(now())
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
                downloaded += 1;
            }
            Err(error) => errors.push(format!("{}: {error}", reference.url)),
        }
    }
    let rows = sqlx::query(
        "SELECT id, source_url, label, content_type, size_bytes, sha256, created_at FROM asm_screenshots WHERE task_id = ? ORDER BY created_at",
    )
    .bind(id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = screenshot_json_rows(&rows);
    Ok(json!({
        "task_id": id,
        "discovered": discovered,
        "downloaded": downloaded,
        "skipped": skipped,
        "errors": errors,
        "screenshots": items,
        "count": items.len(),
    }))
}

pub async fn screenshot_content(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    if !authenticated.0.has_permission("mcp:read") {
        return Err(ApiError::Forbidden("missing permission: mcp:read".into()));
    }
    let row = sqlx::query(
        "SELECT s.file_path, s.content_type, t.owner_user_id FROM asm_screenshots s JOIN asm_tasks t ON t.id = s.task_id WHERE s.id = ?",
    )
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("ASM screenshot not found".into()))?;
    if authenticated.0.scope != "all"
        && row.get::<String, _>("owner_user_id") != authenticated.0.user.id
    {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let path: String = row.get("file_path");
    let base = tokio::fs::canonicalize(asm_screenshot_root(&state))
        .await
        .map_err(|_| ApiError::NotFound("ASM screenshot content not found".into()))?;
    let resolved = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| ApiError::NotFound("ASM screenshot content not found".into()))?;
    if !resolved.starts_with(&base) {
        return Err(ApiError::Forbidden("截图路径超出允许目录".into()));
    }
    let metadata = tokio::fs::metadata(&resolved)
        .await
        .map_err(|_| ApiError::NotFound("ASM screenshot content not found".into()))?;
    if !metadata.is_file() {
        return Err(ApiError::NotFound(
            "ASM screenshot content not found".into(),
        ));
    }
    let bytes = tokio::fs::read(&resolved)
        .await
        .map_err(|_| ApiError::NotFound("ASM screenshot content not found".into()))?;
    let content_type = HeaderValue::from_str(&row.get::<String, _>("content_type"))
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("inline"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=3600"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}

pub(super) fn asm_screenshot_root(state: &AppState) -> std::path::PathBuf {
    let base_dir = std::path::Path::new(&state.config.database.path)
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("data"));
    base_dir.join("asm_screenshots")
}

pub(super) struct ScreenshotReference {
    url: String,
    label: String,
}

pub(super) fn screenshot_key(key: &str) -> bool {
    let normalized = key.trim().to_ascii_lowercase().replace(['_', '-'], "");
    matches!(
        normalized.as_str(),
        "screenshot"
            | "screenshoturl"
            | "screenshotpath"
            | "image"
            | "imageurl"
            | "imagepath"
            | "webshot"
            | "webshoturl"
    )
}

pub(super) fn screenshot_label(value: &Value) -> String {
    first_json_string(value, &["url", "site", "domain", "ip", "title", "name"])
        .map(|label| label.chars().take(300).collect())
        .unwrap_or_default()
}

pub(super) fn collect_screenshot_references(
    value: &Value,
    output: &mut Vec<ScreenshotReference>,
    seen: &mut std::collections::HashSet<String>,
) {
    if output.len() >= 200 {
        return;
    }
    match value {
        Value::Object(object) => {
            let label = screenshot_label(value);
            for (key, child) in object {
                if screenshot_key(key)
                    && let Some(reference) = child.as_str().map(str::trim)
                    && (reference.starts_with('/')
                        || reference.starts_with("http://")
                        || reference.starts_with("https://"))
                    && seen.insert(reference.to_owned())
                {
                    output.push(ScreenshotReference {
                        url: reference.to_owned(),
                        label: label.clone(),
                    });
                }
                collect_screenshot_references(child, output, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_screenshot_references(item, output, seen);
            }
        }
        _ => {}
    }
}

pub(super) fn screenshot_json_rows(rows: &[sqlx::sqlite::SqliteRow]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let screenshot_id: String = row.get("id");
            json!({
                "id": screenshot_id,
                "url": format!("/api/asm/screenshots/{screenshot_id}/content"),
                "source_url": row.get::<String, _>("source_url"),
                "label": row.get::<String, _>("label"),
                "content_type": row.get::<String, _>("content_type"),
                "size_bytes": row.get::<i64, _>("size_bytes"),
                "sha256": row.get::<String, _>("sha256"),
                "created_at": row.get::<String, _>("created_at"),
            })
        })
        .collect()
}

pub async fn import_assets(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("asset:write") {
        return Err(ApiError::Forbidden(
            "missing permission: asset:write".into(),
        ));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let value: String = task.try_get("project_id").unwrap_or_default();
            (!value.trim().is_empty()).then_some(value)
        });
    if let Some(project_id) = project_id.as_deref()
        && !state
            .db
            .user_can_access_project(&authenticated.0.user.id, &authenticated.0.scope, project_id)
            .await?
    {
        return Err(ApiError::Forbidden("无权向所选项目导入资产".into()));
    }
    let allow_global = authenticated.0.scope == "all";
    let result = import_task_assets_internal(
        &state,
        &id,
        project_id.as_deref().unwrap_or_default(),
        &authenticated.0.user.id,
        allow_global,
        json!({
            "asset_types": payload.get("asset_types").cloned().unwrap_or(Value::Null),
            "item_keys": payload.get("item_keys").cloned().unwrap_or(Value::Null),
            "collection_name": payload.get("collection_name").cloned().unwrap_or(Value::Null),
            "create_collection": payload.get("create_collection").cloned().unwrap_or(Value::Null),
        }),
    )
    .await?;
    Ok(Json(result))
}

pub async fn import_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("vulnerability:write") {
        return Err(ApiError::Forbidden(
            "missing permission: vulnerability:write".into(),
        ));
    }
    let task = task_row(&state, &authenticated, &id).await?;
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| task.get("project_id"));
    if !project_id.trim().is_empty()
        && !state
            .db
            .user_can_access_project(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                &project_id,
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权向所选项目导入漏洞".into()));
    }
    let provider: String = task.get("provider");
    let conversation_id: String = task.get("conversation_id");
    let result = import_task_vulnerabilities_internal(
        &state,
        &id,
        &project_id,
        &authenticated.0.user.id,
        &conversation_id,
        &provider,
        payload,
    )
    .await?;
    Ok(Json(result))
}

