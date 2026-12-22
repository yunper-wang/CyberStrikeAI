use super::*;

pub(super) fn vulnerability_filter_from_query(query: &VulnerabilityQuery) -> VulnerabilityFilter {
    let archived = match query.archived.as_deref().map(str::trim) {
        Some("all") => None,
        Some("true") => Some(true),
        _ => Some(false),
    };
    VulnerabilityFilter {
        id: query.id.clone().unwrap_or_default().trim().to_owned(),
        q: query
            .q
            .clone()
            .or_else(|| query.search.clone())
            .unwrap_or_default()
            .trim()
            .to_owned(),
        host_q: query.host_q.clone().unwrap_or_default().trim().to_owned(),
        task_q: query.task_q.clone().unwrap_or_default().trim().to_owned(),
        project_id: query
            .project_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        conversation_id: query
            .conversation_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        severity: query
            .severity
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        status: query
            .status
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        verification_status: query
            .verification_status
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        evidence_level: query
            .evidence_level
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase(),
        case_id: query.case_id.clone().unwrap_or_default().trim().to_owned(),
        conversation_tag: query
            .conversation_tag
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        task_tag: query.task_tag.clone().unwrap_or_default().trim().to_owned(),
        task_id: query.task_id.clone().unwrap_or_default().trim().to_owned(),
        assessment_id: query
            .assessment_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        assessment_step_id: query
            .assessment_step_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
        archived,
        sort: query
            .sort
            .clone()
            .unwrap_or_else(|| "latest".into())
            .trim()
            .to_ascii_lowercase(),
        summary_only: false,
        browser_selection: String::new(),
    }
}

pub(super) async fn list_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let mut filter = vulnerability_filter_from_query(&query);
    filter.summary_only = query.summary.as_deref() == Some("true");
    if !filter.sort.is_empty()
        && !matches!(filter.sort.as_str(), "severity" | "latest" | "oldest")
    {
        return Err(ApiError::BadRequest(
            "sort must be severity, latest or oldest".into(),
        ));
    }
    if !filter.project_id.is_empty() {
        ensure_project_access(&state, &authenticated.0, &filter.project_id).await?;
    }
    if !filter.conversation_id.is_empty() {
        ensure_conversation_access(&state, &authenticated.0, &filter.conversation_id).await?;
    }
    let limit = query
        .limit
        .filter(|value| *value > 0 && *value <= 100)
        .unwrap_or(20);
    let mut offset = query.offset.unwrap_or(0).max(0);
    let mut page = 1i64;
    if let Some(requested_page) = query.page
        && requested_page > 0
    {
        page = requested_page;
        offset = (page - 1) * limit;
    } else if query.page.is_none() {
        page = offset / limit + 1;
    }

    let mut group_by = query
        .group_by
        .clone()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let navigation = if query.pagination.as_deref().map(str::trim) == Some("records")
        && matches!(group_by.as_str(), "host" | "task")
    {
        let navigation = state
            .db
            .vulnerability_navigation(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                &filter,
                &group_by,
            )
            .await?;
        let selection = query
            .selection
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if navigation.iter().any(|node| {
            node["key"].as_str() == Some(selection.as_str())
                || node["children"]
                    .as_array()
                    .is_some_and(|children| {
                        children
                            .iter()
                            .any(|child| child["key"].as_str() == Some(selection.as_str()))
                    })
        }) {
            filter.browser_selection = selection;
        }
        group_by = "none".into();
        Some(navigation)
    } else {
        None
    };

    let total = state
        .db
        .count_vulnerability_groups(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            &filter,
            &group_by,
        )
        .await?;
    let total_pages = ((total + limit - 1) / limit).max(1);
    if matches!(group_by.as_str(), "host" | "task" | "none" | "case") && page > total_pages {
        page = total_pages;
        offset = (page - 1) * limit;
    }
    let vulnerabilities = state
        .db
        .list_vulnerabilities_grouped(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            limit,
            offset,
            &filter,
            &group_by,
            &filter.sort,
        )
        .await?;
    let mut response = json!({
        "vulnerabilities": vulnerabilities,
        "total": total,
        "page": page,
        "page_size": limit,
        "total_pages": total_pages,
        "selection": filter.browser_selection,
    });
    if let Some(navigation) = navigation {
        response["navigation"] = json!(navigation);
    }
    Ok(Json(response))
}

pub(super) async fn create_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Vulnerability>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !payload.project_id.trim().is_empty() {
        if state
            .db
            .get_project(payload.project_id.trim())
            .await?
            .is_none()
        {
            return Err(ApiError::BadRequest("项目不存在".into()));
        }
        ensure_project_access(&state, &authenticated.0, payload.project_id.trim()).await?;
    }
    if !payload.conversation_id.trim().is_empty() {
        if state
            .db
            .get_conversation(payload.conversation_id.trim(), false)
            .await?
            .is_none()
        {
            return Err(ApiError::BadRequest("会话不存在".into()));
        }
        ensure_conversation_access(&state, &authenticated.0, payload.conversation_id.trim())
            .await?;
    }
    let vulnerability = state
        .db
        .create_vulnerability(&authenticated.0.user.id, payload)
        .await?;
    Ok(Json(json!(vulnerability)))
}

pub(super) async fn get_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, &id)
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    let vulnerability = state
        .db
        .get_vulnerability(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    Ok(Json(json!(vulnerability)))
}

pub(super) async fn update_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<UpdateVulnerabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, &id)
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    if let Some(project_id) = payload.project_id.as_deref()
        && !project_id.trim().is_empty()
    {
        ensure_project_access(&state, &authenticated.0, project_id.trim()).await?;
    }
    let vulnerability = state
        .db
        .update_vulnerability(
            &id,
            VulnerabilityUpdate {
                project_id: payload.project_id,
                conversation_tag: payload.conversation_tag,
                task_tag: payload.task_tag,
                title: payload.title,
                description: payload.description,
                severity: payload.severity,
                status: payload.status,
                r#type: payload.r#type,
                target: payload.target,
                preconditions: payload.preconditions,
                reproduction_steps: payload.reproduction_steps,
                evidence: payload.evidence,
                impact: payload.impact,
                recommendation: payload.recommendation,
                retest_notes: payload.retest_notes,
                evidence_level: payload.evidence_level,
                poc_script: payload.poc_script,
                request_evidence: payload.request_evidence,
                response_evidence: payload.response_evidence,
            },
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    Ok(Json(json!(vulnerability)))
}

pub(super) async fn delete_vulnerability(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:delete")?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, &id)
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    state.db.delete_vulnerability(&id).await?;
    Ok(Json(json!({ "success": true })))
}

pub(super) async fn set_vulnerability_archived(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<ArchiveVulnerabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, &id)
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    state
        .db
        .set_vulnerability_archived(&id, payload.archived)
        .await?;
    Ok(Json(json!({ "success": true })))
}

pub(super) async fn set_vulnerability_verification(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(id): Path<String>,
    Json(payload): Json<VerificationVulnerabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:write")?;
    if !state
        .db
        .user_can_access_vulnerability(&authenticated.0.user.id, &authenticated.0.scope, &id)
        .await?
    {
        return Err(ApiError::NotFound("漏洞不存在".into()));
    }
    let verified_by = if authenticated.0.user.display_name.trim().is_empty() {
        authenticated.0.user.username.clone()
    } else {
        authenticated.0.user.display_name.clone()
    };
    let vulnerability = state
        .db
        .set_vulnerability_verification(
            &id,
            &payload.verification_status,
            payload.evidence_level.as_deref(),
            payload.verification_note.as_deref(),
            &verified_by,
        )
        .await?
        .ok_or_else(|| ApiError::NotFound("漏洞不存在".into()))?;
    Ok(Json(json!(vulnerability)))
}

pub(super) async fn vulnerability_stats(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let filter = vulnerability_filter_from_query(&query);
    Ok(Json(
        state
            .db
            .vulnerability_stats(&authenticated.0.user.id, &authenticated.0.scope, &filter)
            .await?,
    ))
}

pub(super) async fn vulnerability_filter_options(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:read")?;
    let archived = match query.archived.as_deref() {
        Some("all") => None,
        Some("true") => Some(true),
        _ => Some(false),
    };
    Ok(Json(
        state
            .db
            .vulnerability_filter_options(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                archived,
            )
            .await?,
    ))
}

pub(super) async fn batch_delete_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<VulnerabilityQuery>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:delete")?;
    let filter = vulnerability_filter_from_query(&query);
    let (items, _) = state
        .db
        .list_vulnerabilities(
            &authenticated.0.user.id,
            &authenticated.0.scope,
            10_000,
            0,
            &filter,
        )
        .await?;
    let mut deleted = 0_i64;
    for item in items {
        if state.db.delete_vulnerability(&item.id).await? {
            deleted += 1;
        }
    }
    Ok(Json(json!({
        "message": if deleted == 0 {
            "当前筛选条件下没有可删除的漏洞"
        } else {
            "批量删除成功"
        },
        "deleted": deleted,
    })))
}

