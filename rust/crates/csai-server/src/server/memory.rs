use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct MemoryQuery {
    #[serde(default, alias = "projectId")]
    project_id: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

fn memory_config(state: &AppState) -> Result<crate::config::LongTermMemoryConfig, ApiError> {
    let config = state.shared.config.memory.clone();
    if !config.enabled {
        return Err(ApiError::ServiceUnavailable(
            "long-term memory is disabled; set memory.enabled=true".into(),
        ));
    }
    Ok(config)
}

async fn memory_context(
    state: &AppState,
    authenticated: &Authenticated,
    project_id: Option<&str>,
) -> Result<crate::long_term_memory::MemoryContext, ApiError> {
    let config = memory_config(state)?;
    let project_id = project_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if let Some(project_id) = project_id.as_deref() {
        crate::access::ensure_project_access(
            state,
            &authenticated.0,
            project_id,
            None,
            crate::access::MissingResource::RejectIfPresent,
        )
        .await?;
    }
    Ok(crate::long_term_memory::MemoryContext {
        user_id: authenticated.0.user.id.clone(),
        team_id: config.team_id,
        project_id,
    })
}

pub(super) async fn memory_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let config = memory_config(&state)?;
    let context = memory_context(&state, &authenticated, None).await?;
    let count = crate::long_term_memory::count_atoms(&state.db, &context).await?;
    Ok(Json(json!({
        "enabled": true,
        "teamId": config.team_id,
        "recallTopK": config.recall_top_k,
        "recallMaxChars": config.recall_max_chars,
        "count": count
    })))
}

pub(super) async fn list_memory_atoms(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<MemoryQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:read")?;
    let config = memory_config(&state)?;
    let context = memory_context(&state, &authenticated, query.project_id.as_deref()).await?;
    let atoms = if let Some(search) = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        crate::long_term_memory::recall_atoms(&state.db, &config, &context, search).await?
    } else {
        crate::long_term_memory::list_atoms(&state.db, &context, query.limit.unwrap_or(50)).await?
    };
    Ok(Json(json!({ "items": atoms, "count": atoms.len() })))
}

pub(super) async fn delete_memory_atom(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(atom_id): Path<String>,
    Query(query): Query<MemoryQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "knowledge:write")?;
    let context = memory_context(&state, &authenticated, query.project_id.as_deref()).await?;
    let deleted =
        crate::long_term_memory::delete_atom_scoped(&state.db, &atom_id, &context).await?;
    if !deleted {
        return Err(ApiError::NotFound("memory atom not found".into()));
    }
    Ok(Json(json!({ "deleted": deleted })))
}
