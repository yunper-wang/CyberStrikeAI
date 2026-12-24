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

/// 批量删除请求体（可选）：`{"ids": [...], "confirm": true}`。
/// 未知字段直接报错，避免拼写错误被静默忽略后误删。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchDeleteVulnerabilitiesBody {
    #[serde(default)]
    ids: Option<Vec<String>>,
    #[serde(default)]
    confirm: Option<bool>,
}

const BATCH_DELETE_QUERY_KEYS: &[&str] = &[
    "id",
    "q",
    "search",
    "host_q",
    "task_q",
    "project_id",
    "conversation_id",
    "severity",
    "status",
    "verification_status",
    "evidence_level",
    "case_id",
    "conversation_tag",
    "task_tag",
    "task_id",
    "assessment_id",
    "assessment_step_id",
    "archived",
    "sort",
    "group_by",
    "pagination",
    "selection",
    "summary",
    "limit",
    "offset",
    "page",
    "ids",
    "confirm",
];

fn percent_decode_query(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        decoded.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        decoded.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// 解析批量删除的 query：未知参数报错（旧实现静默忽略 `ids` 后按空筛选
/// 删全部，是误删根因）；`ids` 可重复出现、逗号分隔。
fn parse_batch_delete_query(
    raw: Option<&str>,
) -> Result<(VulnerabilityQuery, Vec<String>, bool), ApiError> {
    let mut query = VulnerabilityQuery::default();
    let mut ids = Vec::new();
    let mut confirm = false;
    for pair in raw.unwrap_or_default().split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (percent_decode_query(key), percent_decode_query(value)),
            None => (percent_decode_query(pair), String::new()),
        };
        if !BATCH_DELETE_QUERY_KEYS.contains(&key.as_str()) {
            return Err(ApiError::BadRequest(format!(
                "unknown query parameter: {key}"
            )));
        }
        match key.as_str() {
            "ids" => {
                for id in value.split(',') {
                    let id = id.trim();
                    if id.is_empty() {
                        return Err(ApiError::BadRequest(
                            "ids must not contain empty entries".into(),
                        ));
                    }
                    ids.push(id.to_owned());
                }
            }
            "confirm" => {
                confirm = match value.trim().to_ascii_lowercase().as_str() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(ApiError::BadRequest(
                            "confirm must be true or false".into(),
                        ));
                    }
                };
            }
            "limit" | "offset" | "page" => {
                let parsed = value.trim().parse::<i64>().map_err(|_| {
                    ApiError::BadRequest(format!("{key} must be an integer"))
                })?;
                match key.as_str() {
                    "limit" => query.limit = Some(parsed),
                    "offset" => query.offset = Some(parsed),
                    _ => query.page = Some(parsed),
                }
            }
            _ => {
                let slot = match key.as_str() {
                    "id" => &mut query.id,
                    "q" => &mut query.q,
                    "search" => &mut query.search,
                    "host_q" => &mut query.host_q,
                    "task_q" => &mut query.task_q,
                    "project_id" => &mut query.project_id,
                    "conversation_id" => &mut query.conversation_id,
                    "severity" => &mut query.severity,
                    "status" => &mut query.status,
                    "verification_status" => &mut query.verification_status,
                    "evidence_level" => &mut query.evidence_level,
                    "case_id" => &mut query.case_id,
                    "conversation_tag" => &mut query.conversation_tag,
                    "task_tag" => &mut query.task_tag,
                    "task_id" => &mut query.task_id,
                    "assessment_id" => &mut query.assessment_id,
                    "assessment_step_id" => &mut query.assessment_step_id,
                    "archived" => &mut query.archived,
                    "sort" => &mut query.sort,
                    "group_by" => &mut query.group_by,
                    "pagination" => &mut query.pagination,
                    "selection" => &mut query.selection,
                    _ => &mut query.summary,
                };
                *slot = Some(value);
            }
        }
    }
    Ok((query, ids, confirm))
}

/// 是否带了实质筛选条件（分页/排序类参数不算筛选）。
fn batch_delete_has_filter(query: &VulnerabilityQuery) -> bool {
    [
        &query.id,
        &query.q,
        &query.search,
        &query.host_q,
        &query.task_q,
        &query.project_id,
        &query.conversation_id,
        &query.severity,
        &query.status,
        &query.verification_status,
        &query.evidence_level,
        &query.case_id,
        &query.conversation_tag,
        &query.task_tag,
        &query.task_id,
        &query.assessment_id,
        &query.assessment_step_id,
        &query.archived,
    ]
    .into_iter()
    .flatten()
    .any(|value| !value.trim().is_empty())
}

/// 批量删除漏洞，两种互斥模式：
/// - 精确删除：`ids`（query 逗号分隔/重复，或 body `{"ids":[...]}`），
///   只删所列且当前用户可访问的条目；
/// - 筛选删除：无 ids 时必须 `confirm=true`（query 或 body）才执行，
///   无筛选又无 confirm 直接 400，杜绝空筛选误删全部。
///
/// 未知 query/body 字段一律 400，不再静默忽略。
pub(super) async fn batch_delete_vulnerabilities(
    State(state): State<AppState>,
    authenticated: Authenticated,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "vulnerability:delete")?;
    let (query, mut ids, mut confirm) = parse_batch_delete_query(raw_query.as_deref())?;
    if !body.is_empty() {
        let parsed: BatchDeleteVulnerabilitiesBody =
            serde_json::from_slice(&body).map_err(|error| {
                ApiError::BadRequest(format!("invalid batch delete body: {error}"))
            })?;
        if let Some(body_ids) = parsed.ids {
            for id in body_ids {
                let id = id.trim().to_owned();
                if id.is_empty() {
                    return Err(ApiError::BadRequest(
                        "ids must not contain empty entries".into(),
                    ));
                }
                ids.push(id);
            }
        }
        if let Some(body_confirm) = parsed.confirm {
            confirm = body_confirm;
        }
    }
    if ids.len() > 10_000 {
        return Err(ApiError::BadRequest(
            "ids must contain at most 10000 entries".into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));

    if !ids.is_empty() {
        if batch_delete_has_filter(&query) {
            return Err(ApiError::BadRequest(
                "ids and filter parameters are mutually exclusive".into(),
            ));
        }
        let requested = ids.len() as i64;
        let mut deleted = 0_i64;
        for id in &ids {
            if state
                .db
                .user_can_access_vulnerability(
                    &authenticated.0.user.id,
                    &authenticated.0.scope,
                    id,
                )
                .await?
                && state.db.delete_vulnerability(id).await?
            {
                deleted += 1;
            }
        }
        return Ok(Json(json!({
            "message": if deleted == 0 {
                "没有可删除的漏洞"
            } else {
                "批量删除成功"
            },
            "deleted": deleted,
            "requested": requested,
        })));
    }

    if !confirm {
        return Err(ApiError::BadRequest(if batch_delete_has_filter(&query) {
            "filter-based batch delete requires confirm=true".into()
        } else {
            "batch delete requires ids, or a filter with confirm=true; \
             refusing to delete all vulnerabilities without confirmation"
                .into()
        }));
    }
    let filter = vulnerability_filter_from_query(&query);
    if !filter.project_id.is_empty() {
        ensure_project_access(&state, &authenticated.0, &filter.project_id).await?;
    }
    if !filter.conversation_id.is_empty() {
        ensure_conversation_access(&state, &authenticated.0, &filter.conversation_id).await?;
    }
    let mut deleted = 0_i64;
    loop {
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
        if items.is_empty() {
            break;
        }
        let mut round_deleted = 0_i64;
        for item in items {
            if state.db.delete_vulnerability(&item.id).await? {
                round_deleted += 1;
            }
        }
        deleted += round_deleted;
        if round_deleted == 0 {
            break;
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

