use super::*;

pub(super) async fn api_docs_redirect() -> Response {
    (
        StatusCode::FOUND,
        [(axum::http::header::LOCATION, "/#/api-docs")],
    )
        .into_response()
}

pub(super) async fn api_route_not_found() -> ApiError {
    ApiError::NotFound("API route not found".into())
}

pub(super) async fn spa_index(State(state): State<AppState>, method: Method) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let index = PathBuf::from(&state.config.server.static_dir)
        .join("app")
        .join("index.html");
    match tokio::fs::read(index).await {
        Ok(body) => Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "text/html; charset=utf-8")
            .header(CACHE_CONTROL, "no-cache")
            .body(Body::from(body))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "frontend static assets are not installed"})),
        )
            .into_response(),
    }
}

pub(super) async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "backend": "rust" }))
}

pub(super) async fn readiness(State(state): State<AppState>) -> Response {
    let database_ready = sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(state.db.pool())
        .await
        .is_ok();
    if database_ready {
        (
            StatusCode::OK,
            Json(json!({
                "status": "ready",
                "backend": "rust",
                "database": "ok"
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "not_ready",
                "backend": "rust",
                "database": "unavailable"
            })),
        )
            .into_response()
    }
}

pub(super) async fn login(
    State(state): State<AppState>,
    // 对端 IP 只取连接本身（ConnectInfo），不读 X-Forwarded-For 等
    // 转发头：无可信代理配置时转发头可任意伪造，攻击者可借此轮换
    // 限速键或把锁定嫁祸到 admin 的 IP。代价是反向代理后所有用户
    // 共享代理 IP 这一组（与旧的仅用户名口径等价，不更差）。
    // 两种 ConnectInfo 对应不同 serve 路径（TLS 多路复用 / 普通监听），
    // 测试等无连接信息场景落入空 IP 桶。
    connection: Option<axum::Extension<ConnectInfo<crate::tls::ConnectionSecurity>>>,
    peer: Option<axum::Extension<ConnectInfo<std::net::SocketAddr>>>,
    Json(payload): Json<LoginRequest>,
) -> Result<Json<Value>, ApiError> {
    let client_ip = connection
        .map(|axum::Extension(ConnectInfo(connection))| connection.peer.ip())
        .or_else(|| peer.map(|axum::Extension(ConnectInfo(peer))| peer.ip()))
        .map(|ip| ip.to_string())
        .unwrap_or_default();
    let session = state
        .auth
        .login(&payload.username, &payload.password, &client_ip)
        .await
        .map_err(login_error)?;
    Ok(Json(session_json(&state, &session, true)))
}

pub(super) async fn logout(State(state): State<AppState>, authenticated: Authenticated) -> Json<Value> {
    state.auth.logout(&authenticated.0.token).await;
    Json(json!({ "message": "已退出登录" }))
}

pub(super) async fn validate(State(state): State<AppState>, authenticated: Authenticated) -> Json<Value> {
    Json(session_json(&state, &authenticated.0, true))
}

pub(super) async fn change_password(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<ChangePasswordRequest>,
) -> Result<Json<Value>, ApiError> {
    state
        .auth
        .change_password(
            &authenticated.0,
            &payload.old_password,
            &payload.new_password,
        )
        .await
        .map_err(|error| match error {
            AuthError::WeakPassword | AuthError::SamePassword | AuthError::WrongPassword => {
                ApiError::BadRequest(error.to_string())
            }
            _ => ApiError::Internal("failed to update password".into()),
        })?;
    Ok(Json(
        json!({ "message": "密码已更新，请使用新密码重新登录" }),
    ))
}

pub(super) async fn rbac_me(authenticated: Authenticated) -> Json<Value> {
    let session = authenticated.0;
    Json(json!({
        "user": session.user,
        "roles": session.roles,
        "permissions": session.permissions,
        "permission_scopes": session.permission_scopes,
        "scope": session.scope,
    }))
}

pub(super) async fn rbac_metadata(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    let roles = state.db.list_rbac_roles().await?;
    let role_permissions = roles
        .iter()
        .map(|role| (role.id.clone(), role.permissions.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    Ok(Json(json!({
        "permissions": permission_catalog(),
        "roles": roles,
        "role_permissions": role_permissions,
        "scopes": ["all", "assigned", "own"],
    })))
}

pub(super) async fn rbac_list_roles(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    Ok(Json(json!({
        "roles": state.db.list_rbac_roles().await?,
    })))
}

pub(super) async fn rbac_create_role(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<RbacRoleRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let role = state
        .db
        .create_rbac_role(
            &payload.name,
            &payload.description,
            &payload.scope,
            &payload.permissions,
        )
        .await?;
    Ok(Json(json!({ "role": role })))
}

pub(super) async fn rbac_update_role(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<RbacRoleRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    if state.db.get_rbac_role(&id).await?.is_none() {
        return Err(ApiError::NotFound("role not found".into()));
    }
    let role = state
        .db
        .update_rbac_role(
            &id,
            &payload.name,
            &payload.description,
            &payload.scope,
            &payload.permissions,
        )
        .await?;
    revoke_role_sessions(&state, &id).await?;
    Ok(Json(json!({ "role": role })))
}

pub(super) async fn rbac_delete_role(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let role = state
        .db
        .get_rbac_role(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("role not found".into()))?;
    if role.is_system {
        return Err(ApiError::BadRequest("system role cannot be deleted".into()));
    }
    let assigned_users = users_for_role(&state, &id).await?;
    state.db.delete_rbac_role(&id).await?;
    for user_id in assigned_users {
        state.auth.revoke_user_sessions(&user_id).await;
    }
    Ok(Json(json!({ "success": true })))
}

pub(super) async fn rbac_list_users(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    Ok(Json(json!({
        "users": state.db.list_rbac_users().await?,
    })))
}

pub(super) async fn rbac_create_user(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<CreateRbacUserRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let password_hash = hash_password(&payload.password).map_err(password_error)?;
    let enabled = payload.enabled.unwrap_or(true);
    let display_name = if payload.display_name.trim().is_empty() {
        payload.username.trim().to_ascii_lowercase()
    } else {
        payload.display_name
    };
    let user = state
        .db
        .create_rbac_user(
            &payload.username,
            &display_name,
            &password_hash,
            enabled,
            &payload.roles,
        )
        .await?;
    Ok(Json(json!({ "user": user })))
}

pub(super) async fn rbac_update_user(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateRbacUserRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let existing = state
        .db
        .get_rbac_user(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;
    if existing.is_builtin
        && payload
            .roles
            .as_ref()
            .is_some_and(|roles| !roles.iter().any(|role| role == "builtin-admin"))
    {
        return Err(ApiError::BadRequest(
            "built-in administrator must retain the builtin-admin role".into(),
        ));
    }
    let password_hash = match payload.password.as_deref().map(str::trim) {
        Some(password) if !password.is_empty() => {
            Some(hash_password(password).map_err(password_error)?)
        }
        _ => None,
    };
    let display_name = payload
        .display_name
        .unwrap_or_else(|| existing.display_name.clone());
    let user = state
        .db
        .update_rbac_user(
            &id,
            &display_name,
            payload.enabled,
            payload.roles.as_deref(),
        )
        .await?;
    if let Some(password_hash) = password_hash {
        state.db.update_password_hash(&id, &password_hash).await?;
    }
    state.auth.revoke_user_sessions(&id).await;
    Ok(Json(json!({ "user": user })))
}

pub(super) async fn rbac_delete_user(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    if state.db.get_rbac_user(&id).await?.is_none() {
        return Err(ApiError::NotFound("user not found".into()));
    }
    state.db.delete_rbac_user(&id).await?;
    state.auth.revoke_user_sessions(&id).await;
    Ok(Json(json!({ "success": true })))
}

pub(super) async fn rbac_list_assignments(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RbacAssignmentQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    Ok(Json(json!({
        "assignments": state
            .db
            .list_rbac_assignments(query.user_id.as_deref().unwrap_or(""))
            .await?,
    })))
}

pub(super) async fn rbac_assign_resource(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<AssignResourceRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    let mut resource_ids = payload.resource_ids;
    if let Some(resource_id) = payload.resource_id
        && !resource_id.trim().is_empty()
    {
        resource_ids.push(resource_id);
    }
    let requested = resource_ids.len();
    let (created, detected_types) = state
        .db
        .assign_rbac_resources(
            payload.user_id.trim(),
            payload.resource_type.trim(),
            &resource_ids,
            payload.auto_detect,
        )
        .await?;
    Ok(Json(json!({
        "success": true,
        "requested": requested,
        "created": created,
        "skipped": requested.saturating_sub(created as usize),
        "detected_types": if payload.auto_detect {
            json!(detected_types)
        } else {
            Value::Null
        },
    })))
}

pub(super) async fn rbac_delete_assignment(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:write")?;
    state.db.delete_rbac_assignment(&id).await?;
    Ok(Json(json!({ "success": true })))
}

pub(super) async fn rbac_list_resources(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<RbacResourcesQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "rbac:read")?;
    let limit = query.limit.unwrap_or(50).clamp(1, 50);
    let offset = query.offset.unwrap_or(0).max(0);
    let (mut resources, total) = state
        .db
        .list_rbac_resources(
            query.resource_type.as_deref().unwrap_or(""),
            query.q.as_deref().unwrap_or(""),
            limit,
            offset,
        )
        .await?;
    let has_more = resources.len() > limit as usize;
    resources.truncate(limit as usize);
    Ok(Json(json!({
        "resources": resources,
        "has_more": has_more,
        "limit": limit,
        "offset": offset,
        "total": total,
    })))
}

pub(super) fn password_error(error: AuthError) -> ApiError {
    match error {
        AuthError::WeakPassword => ApiError::BadRequest(error.to_string()),
        _ => ApiError::Internal("failed to hash password".into()),
    }
}

pub(super) async fn users_for_role(state: &AppState, role_id: &str) -> Result<Vec<String>, ApiError> {
    Ok(state
        .db
        .list_rbac_users()
        .await?
        .iter()
        .filter_map(|user| {
            if user.roles.iter().any(|role| role == role_id) {
                Some(user.id.clone())
            } else {
                None
            }
        })
        .collect())
}

pub(super) async fn revoke_role_sessions(state: &AppState, role_id: &str) -> Result<(), ApiError> {
    for user_id in users_for_role(state, role_id).await? {
        state.auth.revoke_user_sessions(&user_id).await;
    }
    Ok(())
}

