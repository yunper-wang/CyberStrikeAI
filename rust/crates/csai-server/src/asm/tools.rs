use super::*;

pub(super) fn asm_tool_string(arguments: &Value, key: &str) -> String {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn asm_tool_int(arguments: &Value, key: &str) -> i64 {
    arguments.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub(super) fn asm_tool_strings(arguments: &Value, key: &str) -> Option<Vec<String>> {
    arguments.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

pub(super) fn require_asm_tool_permission(
    session: &crate::auth::Session,
    permission: &str,
) -> Result<(), ApiError> {
    if !session.has_permission(permission) {
        return Err(ApiError::Forbidden(format!(
            "missing permission: {permission}"
        )));
    }
    if permission == "mcp:external:execute"
        && session
            .permission_scopes
            .get(permission)
            .map(String::as_str)
            != Some("all")
        && session.scope != "all"
    {
        return Err(ApiError::Forbidden(
            "ASM invocation requires global scope".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn execute_tool(
    state: &AppState,
    session: crate::auth::Session,
    name: &str,
    arguments: &Value,
    bound_project: Option<&str>,
    conversation_id: &str,
    creation_source: Option<&str>,
) -> Result<Value, ApiError> {
    require_asm_tool_permission(&session, "mcp:external:execute")?;
    let authenticated = Authenticated(session);
    let state_for_call = state.clone();
    let bound = bound_project.unwrap_or_default().trim();
    match name {
        "asm_list_resources" => list_resources(State(state_for_call), authenticated)
            .await
            .map(|response| response.0),
        "asm_test_connection" => {
            let resource_id = asm_tool_string(arguments, "resource_id");
            if resource_id.is_empty() {
                return Err(ApiError::BadRequest("resource_id is required".into()));
            }
            test_resource(State(state_for_call), authenticated, Path(resource_id))
                .await
                .map(|response| response.0)
        }
        "asm_get_task_profile" => {
            let resource_id = asm_tool_string(arguments, "resource_id");
            if resource_id.is_empty() {
                return Err(ApiError::BadRequest("resource_id is required".into()));
            }
            task_profile(State(state_for_call), authenticated, Path(resource_id))
                .await
                .map(|response| response.0)
        }
        "asm_list_task_options" => {
            let resource_id = asm_tool_string(arguments, "resource_id");
            if resource_id.is_empty() {
                return Err(ApiError::BadRequest("resource_id is required".into()));
            }
            let kind = asm_tool_string(arguments, "kind");
            let query = asm_tool_string(arguments, "query");
            let option_id = asm_tool_string(arguments, "option_id");
            task_options_impl(
                state,
                &authenticated,
                &resource_id,
                &kind,
                &query,
                &option_id,
                asm_tool_int(arguments, "page"),
                asm_tool_int(arguments, "page_size"),
            )
            .await
            .map(|response| response.0)
        }
        "asm_create_template" => {
            if !authenticated.0.has_permission("mcp:write") {
                return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
            }
            let resource_id = asm_tool_string(arguments, "resource_id");
            if resource_id.is_empty() {
                return Err(ApiError::BadRequest("resource_id is required".into()));
            }
            let mut payload = arguments.clone();
            if let Some(object) = payload.as_object_mut() {
                object.remove("resource_id");
            }
            create_template(
                State(state_for_call),
                authenticated,
                Path(resource_id),
                Json(payload),
            )
            .await
            .map(|(_, response)| response.0)
        }
        "asm_create_task" => {
            if !authenticated.0.has_permission("mcp:write") {
                return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
            }
            let resource_id = asm_tool_string(arguments, "resource_id");
            if resource_id.is_empty() {
                return Err(ApiError::BadRequest("resource_id is required".into()));
            }
            let requested_project = asm_tool_string(arguments, "project_id");
            if !bound.is_empty() && !requested_project.is_empty() && requested_project != bound {
                return Err(ApiError::BadRequest(
                    "target project does not match the conversation project".into(),
                ));
            }
            let mut payload = arguments.clone();
            if let Some(object) = payload.as_object_mut() {
                object.remove("resource_id");
            }
            if !bound.is_empty() {
                payload["project_id"] = json!(bound);
            }
            let source = creation_source
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("agent_mcp");
            create_task_core(
                state,
                &authenticated,
                &resource_id,
                &payload,
                Some(conversation_id),
                source,
            )
            .await
        }
        "asm_list_tasks" => {
            let query = ListQuery {
                page: asm_tool_int(arguments, "page"),
                page_size: asm_tool_int(arguments, "page_size"),
                status: asm_tool_string(arguments, "status"),
                provider: asm_tool_string(arguments, "provider"),
                resource_id: asm_tool_string(arguments, "resource_id"),
                project_id: if !bound.is_empty() {
                    bound.to_owned()
                } else {
                    asm_tool_string(arguments, "project_id")
                },
                option_id: String::new(),
                kind: String::new(),
                query: {
                    let name = asm_tool_string(arguments, "name");
                    let target = asm_tool_string(arguments, "target");
                    let free = asm_tool_string(arguments, "query");
                    if !name.is_empty() {
                        name
                    } else if !target.is_empty() {
                        target
                    } else {
                        free
                    }
                },
            };
            list_tasks(State(state_for_call), authenticated, Query(query))
                .await
                .map(|response| response.0)
        }
        "asm_get_task" => {
            let task_id = asm_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            get_task(State(state_for_call), authenticated, Path(task_id))
                .await
                .map(|response| response.0)
        }
        "asm_list_assets" => {
            let task_id = asm_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            let mut query = HashMap::new();
            let asset_type = asm_tool_string(arguments, "asset_type");
            if !asset_type.is_empty() {
                query.insert("asset_type".to_owned(), asset_type);
            }
            let filter = asm_tool_string(arguments, "query");
            if !filter.is_empty() {
                query.insert("query".to_owned(), filter);
            }
            let Json(value) = task_results(
                State(state_for_call),
                authenticated,
                Path(task_id),
                Query(query),
            )
            .await?;
            let page = asm_tool_int(arguments, "page").max(1);
            let page_size = {
                let size = asm_tool_int(arguments, "page_size");
                if size <= 0 { 50 } else { size.clamp(1, 100) }
            };
            let items = value["items"].as_array().cloned().unwrap_or_default();
            let total = items.len();
            let start = ((page - 1) * page_size) as usize;
            let page_items = items
                .into_iter()
                .skip(start)
                .take(page_size as usize)
                .collect::<Vec<_>>();
            let mut response = json!({
                "task_id": value["task_id"],
                "items": page_items,
                "total": total,
                "page": page,
                "page_size": page_size,
            });
            if !conversation_id.trim().is_empty() {
                let resolved_task_id = value["task_id"].as_str().unwrap_or_default().to_owned();
                if let Ok(Some(row)) = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
                    .bind(&resolved_task_id)
                    .fetch_optional(state.db.pool())
                    .await
                    && row.get::<String, _>("status") == "completed"
                {
                    let sync_status = result_sync_view(state, &row)
                        .await
                        .ok()
                        .and_then(|view| view["status"].as_str().map(str::to_owned))
                        .unwrap_or_default();
                    if !matches!(sync_status.as_str(), "pending" | "waiting" | "syncing")
                        && let Ok(consumption) = consume_continuation_task(
                            state,
                            conversation_id,
                            &resolved_task_id,
                            "asm_list_assets",
                        )
                        .await
                        && consumption.consumed
                    {
                        response["agent_continuation"] = json!({
                            "consumed": consumption.consumed,
                            "task_id": consumption.task_id,
                            "matched_continuation_ids": consumption.matched_continuation_ids,
                            "suppressed_continuation_ids": consumption.suppressed_continuation_ids,
                            "message": consumption.message,
                        });
                    }
                }
            }
            Ok(response)
        }
        "asm_stop_task" => {
            let task_id = asm_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            stop_task(State(state_for_call), authenticated, Path(task_id))
                .await
                .map(|response| response.0)
        }
        "asm_manage_task" => {
            let task_id = asm_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            let action = asm_tool_string(arguments, "action").to_ascii_lowercase();
            let task = task_row(state, &authenticated, &task_id).await?;
            let resource_id: String = task.get("resource_id");
            let remote_task_id: String = task.get("remote_task_id");
            match action.as_str() {
                "restart" | "resume" => {
                    if !authenticated.0.has_permission("mcp:write") {
                        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
                    }
                    let upstream = asm_upstream::manage_task(
                        state,
                        &resource_id,
                        &remote_task_id,
                        &action,
                        arguments,
                    )
                    .await?;
                    let synced_at = now();
                    sqlx::query(
                        "UPDATE asm_tasks SET status = 'running', progress = 0, stage = ?, last_error = '', last_synced_at = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(&action)
                    .bind(&synced_at)
                    .bind(&synced_at)
                    .bind(&task_id)
                    .execute(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
                    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
                        .bind(&task_id)
                        .fetch_one(state.db.pool())
                        .await
                        .map_err(DatabaseError::from)?;
                    let mut result = json!({
                        "action": action,
                        "task_id": task_id,
                        "local_history_updated": true,
                        "local_task_id": task_id,
                        "local_task_ids": [task_id],
                        "remote_task_ids": [remote_task_id],
                        "history_records": [{
                            "local_task_id": task_id,
                            "remote_task_id": remote_task_id,
                            "target": task.get::<String, _>("target"),
                            "status": "running",
                        }],
                        "task": task_json(&row),
                        "upstream": upstream,
                    });
                    if let Some(resource) = sqlx::query(&format!("{RESOURCE_SELECT} WHERE id = ?"))
                        .bind(&resource_id)
                        .fetch_optional(state.db.pool())
                        .await
                        .map_err(DatabaseError::from)?
                    {
                        attach_auto_continuation(
                            state,
                            &resource,
                            &mut result,
                            Some(conversation_id),
                            Some(&authenticated.0.user.id),
                        )
                        .await;
                    }
                    Ok(result)
                }
                "delete" => {
                    if !authenticated.0.has_permission("mcp:delete") {
                        return Err(ApiError::Forbidden("missing permission: mcp:delete".into()));
                    }
                    let upstream = asm_upstream::manage_task(
                        state,
                        &resource_id,
                        &remote_task_id,
                        "delete",
                        arguments,
                    )
                    .await?;
                    let synced_at = now();
                    sqlx::query(
                        "UPDATE asm_tasks SET status = 'stopped', stage = 'deleted', last_error = '', last_synced_at = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(&synced_at)
                    .bind(&synced_at)
                        .bind(&task_id)
                        .execute(state.db.pool())
                        .await
                        .map_err(DatabaseError::from)?;
                    let row = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
                        .bind(&task_id)
                        .fetch_one(state.db.pool())
                        .await
                        .map_err(DatabaseError::from)?;
                    Ok(json!({
                        "action": "delete",
                        "task_id": task_id,
                        "deleted": true,
                        "local_history_updated": true,
                        "task": task_json(&row),
                        "upstream": upstream,
                    }))
                }
                "sync_results" => {
                    if !authenticated.0.has_permission("mcp:write") {
                        return Err(ApiError::Forbidden("missing permission: mcp:write".into()));
                    }
                    let Json(synced) = sync_task(
                        State(state_for_call),
                        authenticated,
                        Path(task_id.clone()),
                        Some(Json(json!({}))),
                    )
                    .await?;
                    let mut response = synced;
                    if !response.is_object() {
                        response = json!({ "result": response });
                    }
                    response["action"] = json!("sync_results");
                    response["task_id"] = json!(task_id);
                    Ok(response)
                }
                other => Err(ApiError::BadRequest(format!(
                    "unsupported asm_manage_task action: {other}"
                ))),
            }
        }
        "asm_import_assets" => {
            if !authenticated.0.has_permission("asset:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: asset:write".into(),
                ));
            }
            let task_id = asm_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            let requested_project = asm_tool_string(arguments, "project_id");
            if !bound.is_empty() && !requested_project.is_empty() && requested_project != bound {
                return Err(ApiError::BadRequest(
                    "asset destination is outside the current project".into(),
                ));
            }
            let mut payload = arguments.clone();
            if !bound.is_empty() {
                payload["project_id"] = json!(bound);
            }
            import_assets(
                State(state_for_call),
                authenticated,
                Path(task_id),
                Json(payload),
            )
            .await
            .map(|response| response.0)
        }
        "asm_import_vulnerabilities" => {
            if !authenticated.0.has_permission("vulnerability:write") {
                return Err(ApiError::Forbidden(
                    "missing permission: vulnerability:write".into(),
                ));
            }
            let task_id = asm_tool_string(arguments, "task_id");
            if task_id.is_empty() {
                return Err(ApiError::BadRequest("task_id is required".into()));
            }
            let requested_project = asm_tool_string(arguments, "project_id");
            if !bound.is_empty() && !requested_project.is_empty() && requested_project != bound {
                return Err(ApiError::BadRequest(
                    "vulnerability destination is outside the current project".into(),
                ));
            }
            let mut payload = arguments.clone();
            if !bound.is_empty() {
                payload["project_id"] = json!(bound);
            }
            if let Some(result_types) = asm_tool_strings(arguments, "result_types") {
                payload["result_types"] = json!(result_types);
            }
            import_vulnerabilities(
                State(state_for_call),
                authenticated,
                Path(task_id),
                Json(payload),
            )
            .await
            .map(|response| response.0)
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported ASM tool: {name}"
        ))),
    }
}

