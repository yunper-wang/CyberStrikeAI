use super::*;

pub(super) const CREDENTIAL_COLUMNS: &str = "id, project_id, label, role_tag, auth_kind, username, target_scope, allowed_purposes, secret_enc, secret_hint, notes, expires_at, revoked_at, revoked_reason, revision, created_at, updated_at";

pub(super) fn credential_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.get::<String, _>("project_id"),
        "label": row.get::<String, _>("label"),
        "role_tag": row.get::<String, _>("role_tag"),
        "auth_kind": row.get::<String, _>("auth_kind"),
        "username": row.get::<String, _>("username"),
        "target_scope": row.get::<String, _>("target_scope"),
        "allowed_purposes": serde_json::from_str::<Value>(&row.get::<String, _>("allowed_purposes")).unwrap_or_else(|_| json!([])),
        "secret_set": !row.get::<String, _>("secret_enc").is_empty(),
        "secret_hint": row.get::<String, _>("secret_hint"),
        "notes": row.get::<String, _>("notes"),
        "expires_at": row.try_get::<Option<String>, _>("expires_at").ok().flatten(),
        "revoked_at": row.try_get::<Option<String>, _>("revoked_at").ok().flatten(),
        "revoked_reason": row.get::<String, _>("revoked_reason"),
        "revision": row.get::<i64, _>("revision"),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

pub(super) fn credential_kind(value: &str) -> &'static str {
    match value.to_ascii_lowercase().as_str() {
        "password" => "password",
        "cookie" => "cookie",
        "bearer" => "bearer",
        "header" => "header",
        "api_key" => "api_key",
        _ => "other",
    }
}

pub(super) fn secret_hint(secret: &str) -> String {
    let suffix = secret
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    format!("••••{suffix}")
}

pub(super) async fn list_project_credentials(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:read")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let rows = sqlx::query(&format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM project_credentials WHERE project_id = ? ORDER BY updated_at DESC, id"
    ))
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "credentials": rows.iter().map(credential_json).collect::<Vec<_>>()
    })))
}

pub(super) async fn create_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let label = required(&payload, "label")?;
    let secret = required(&payload, "secret")?;
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    let encrypted = crate::secrets::encrypt_for_state(&state, &secret)?;
    sqlx::query(
        "INSERT INTO project_credentials (id, project_id, label, role_tag, auth_kind, username, target_scope, allowed_purposes, secret_enc, secret_hint, notes, expires_at, revision, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(&id)
    .bind(&project_id)
    .bind(label)
    .bind(text(&payload, "role_tag"))
    .bind(credential_kind(&text(&payload, "auth_kind")))
    .bind(text(&payload, "username"))
    .bind(text(&payload, "target_scope"))
    .bind(payload.get("allowed_purposes").cloned().unwrap_or_else(|| json!([])).to_string())
    .bind(encrypted)
    .bind(secret_hint(&secret))
    .bind(text(&payload, "notes"))
    .bind(payload.get("expires_at").and_then(Value::as_str))
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = credential_row(&state, &project_id, &id).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"credential": credential_json(&row)})),
    ))
}

pub(super) async fn credential_row(
    state: &AppState,
    project_id: &str,
    credential_id: &str,
) -> Result<sqlx::sqlite::SqliteRow, ApiError> {
    sqlx::query(&format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM project_credentials WHERE project_id = ? AND id = ?"
    ))
    .bind(project_id)
    .bind(credential_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("credential not found".into()))
}

pub(super) async fn update_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, credential_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let current = credential_row(&state, &project_id, &credential_id).await?;
    let label = payload
        .get("label")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| current.get::<String, _>("label"));
    let supplied_secret = text(&payload, "secret");
    let (secret_enc, hint) = if supplied_secret.is_empty() {
        (
            current.get::<String, _>("secret_enc"),
            current.get::<String, _>("secret_hint"),
        )
    } else {
        (
            crate::secrets::encrypt_for_state(&state, &supplied_secret)?,
            secret_hint(&supplied_secret),
        )
    };
    let allowed_purposes = payload
        .get("allowed_purposes")
        .cloned()
        .map(|value| value.to_string())
        .unwrap_or_else(|| current.get::<String, _>("allowed_purposes"));
    let expires_at = payload
        .get("expires_at")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            current
                .try_get::<Option<String>, _>("expires_at")
                .ok()
                .flatten()
        });
    sqlx::query(
        "UPDATE project_credentials SET label = ?, role_tag = ?, auth_kind = ?, username = ?, target_scope = ?, allowed_purposes = ?, secret_enc = ?, secret_hint = ?, notes = ?, expires_at = ?, revision = revision + 1, updated_at = ? WHERE project_id = ? AND id = ?",
    )
    .bind(label)
    .bind(payload.get("role_tag").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("role_tag")))
    .bind(credential_kind(&payload.get("auth_kind").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("auth_kind"))))
    .bind(payload.get("username").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("username")))
    .bind(payload.get("target_scope").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("target_scope")))
    .bind(allowed_purposes)
    .bind(secret_enc)
    .bind(hint)
    .bind(payload.get("notes").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| current.get::<String, _>("notes")))
    .bind(expires_at)
    .bind(sqlite_time_now())
    .bind(&project_id)
    .bind(&credential_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = credential_row(&state, &project_id, &credential_id).await?;
    Ok(Json(json!({"credential": credential_json(&row)})))
}

pub(super) async fn revoke_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, credential_id)): Path<(String, String)>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    credential_row(&state, &project_id, &credential_id).await?;
    let reason = text(&payload, "reason");
    let now = sqlite_time_now();
    sqlx::query(
        "UPDATE project_credentials SET revoked_at = COALESCE(revoked_at, ?), revoked_reason = ?, revision = revision + 1, updated_at = ? WHERE project_id = ? AND id = ?",
    )
    .bind(&now)
    .bind(reason)
    .bind(&now)
    .bind(&project_id)
    .bind(&credential_id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let row = credential_row(&state, &project_id, &credential_id).await?;
    Ok(Json(json!({"credential": credential_json(&row)})))
}

pub(super) async fn delete_project_credential(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, credential_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let deleted = sqlx::query("DELETE FROM project_credentials WHERE project_id = ? AND id = ?")
        .bind(&project_id)
        .bind(&credential_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .rows_affected();
    if deleted == 0 {
        return Err(ApiError::NotFound("credential not found".into()));
    }
    Ok(Json(json!({"deleted": true})))
}

pub(super) async fn project_fact_graph(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:read")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let reader = query.get("reader").is_some_and(|value| is_truthy(value));
    let exclude_deprecated = query
        .get("exclude_deprecated")
        .map(|value| !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);
    let view = if reader {
        "lineage"
    } else {
        match query.get("view").map(|value| value.trim().to_ascii_lowercase()) {
            Some(value) if !value.is_empty() => match value.as_str() {
                "path" => "path",
                "lineage" => "lineage",
                _ => "full",
            },
            _ => "path",
        }
    };
    let all_facts = state
        .db
        .list_project_facts_filtered(
            &project_id,
            &crate::projects::ProjectFactListFilter {
                limit: 10_000,
                ..Default::default()
            },
        )
        .await?;
    let hidden_keys = if exclude_deprecated && view == "lineage" {
        all_facts
            .iter()
            .filter(|fact| fact.confidence.eq_ignore_ascii_case("deprecated"))
            .map(|fact| fact.fact_key.clone())
            .collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };
    let facts = all_facts
        .into_iter()
        .filter(|fact| !exclude_deprecated || !fact.confidence.eq_ignore_ascii_case("deprecated"))
        .collect::<Vec<_>>();
    let fact_by_key = facts
        .iter()
        .map(|fact| (fact.fact_key.clone(), fact))
        .collect::<HashMap<_, _>>();
    let mut edges = state.db.list_project_fact_edges(&project_id).await?;
    if exclude_deprecated {
        edges.retain(|edge| !edge.confidence.eq_ignore_ascii_case("deprecated"));
        if view == "lineage" {
            edges.retain(|edge| {
                !hidden_keys.contains(&edge.source_fact_key)
                    && !hidden_keys.contains(&edge.target_fact_key)
            });
        }
    }
    let path_mode = view == "path";
    let mut node_keys = HashSet::new();
    if path_mode {
        for fact in &facts {
            if is_path_graph_fact(&fact.category, &fact.fact_key) {
                node_keys.insert(fact.fact_key.clone());
            }
        }
        for edge in &edges {
            if !node_keys.contains(&edge.source_fact_key) {
                continue;
            }
            if fact_by_key
                .get(&edge.target_fact_key)
                .is_some_and(|fact| is_dependency_graph_fact(&fact.category, &fact.fact_key))
            {
                node_keys.insert(edge.target_fact_key.clone());
            }
        }
    } else {
        node_keys.extend(fact_by_key.keys().cloned());
    }
    for edge in &edges {
        if path_mode {
            if !node_keys.contains(&edge.source_fact_key) {
                continue;
            }
            if node_keys.contains(&edge.target_fact_key) {
                continue;
            }
            let include_target = match fact_by_key.get(&edge.target_fact_key) {
                None => true,
                Some(fact) => {
                    is_path_graph_fact(&fact.category, &fact.fact_key)
                        || is_dependency_graph_fact(&fact.category, &fact.fact_key)
                }
            };
            if include_target {
                node_keys.insert(edge.target_fact_key.clone());
            }
        } else {
            node_keys.insert(edge.source_fact_key.clone());
            node_keys.insert(edge.target_fact_key.clone());
        }
    }
    let mut nodes = Vec::new();
    for key in &node_keys {
        if let Some(fact) = fact_by_key.get(key) {
            nodes.push(json!({
                "id": fact.fact_key,
                "fact_key": fact.fact_key,
                "category": fact.category,
                "label": truncate_graph_label(&fact.summary, 48),
                "summary": fact.summary.trim(),
                "confidence": fact.confidence,
                "type": graph_node_type(&fact.category, &fact.fact_key),
                "pinned": fact.pinned,
            }));
        } else {
            nodes.push(json!({
                "id": key,
                "fact_key": key,
                "category": "missing",
                "label": key,
                "summary": "",
                "confidence": "tentative",
                "type": "missing",
                "pinned": false,
            }));
        }
    }
    let mut graph_edges = edges
        .iter()
        .filter(|edge| {
            node_keys.contains(&edge.source_fact_key)
                && node_keys.contains(&edge.target_fact_key)
        })
        .map(|edge| {
            json!({
                "id": edge.id,
                "source": edge.source_fact_key,
                "target": edge.target_fact_key,
                "type": edge.edge_type,
                "confidence": edge.confidence,
            })
        })
        .collect::<Vec<_>>();
    for fact in &facts {
        if !node_keys.contains(&fact.fact_key)
            || fact.related_vulnerability_id.trim().is_empty()
        {
            continue;
        }
        let vulnerability_id = fact.related_vulnerability_id.trim();
        let node_id = format!("vuln:{vulnerability_id}");
        if node_keys.insert(node_id.clone()) {
            let label = if vulnerability_id.chars().count() >= 8 {
                format!("漏洞 {}…", vulnerability_id.chars().take(8).collect::<String>())
            } else {
                format!("漏洞 {vulnerability_id}")
            };
            nodes.push(json!({
                "id": node_id,
                "fact_key": node_id,
                "category": "vuln",
                "label": label,
                "summary": "",
                "confidence": fact.confidence,
                "type": "vulnerability",
                "pinned": false,
            }));
        }
        graph_edges.push(json!({
            "id": format!("vuln-link:{}:{vulnerability_id}", fact.fact_key),
            "source": fact.fact_key,
            "target": node_id,
            "type": "links_vuln",
            "confidence": fact.confidence,
        }));
    }
    let can_read_vulnerability = authenticated.0.has_permission("vulnerability:read");
    let mut visible_ids = HashSet::new();
    let mut resolved_nodes = Vec::with_capacity(nodes.len());
    for mut node in nodes {
        let id = node["id"].as_str().unwrap_or_default().to_owned();
        if let Some(vulnerability_id) = id.strip_prefix("vuln:") {
            if !can_read_vulnerability
                || !state
                    .db
                    .user_can_access_vulnerability(
                        &authenticated.0.user.id,
                        &authenticated.0.scope,
                        vulnerability_id,
                    )
                    .await?
            {
                continue;
            }
            let Some(vulnerability) = state.db.get_vulnerability(vulnerability_id).await? else {
                continue;
            };
            node["label"] = json!(vulnerability.title);
            node["summary"] = json!(vulnerability.title);
            node["vulnerability_status"] = json!(vulnerability.status);
            node["confidence"] = json!("");
        }
        visible_ids.insert(id);
        resolved_nodes.push(node);
    }
    graph_edges.retain(|edge| {
        let source = edge["source"].as_str().unwrap_or_default();
        let target = edge["target"].as_str().unwrap_or_default();
        visible_ids.contains(source) && visible_ids.contains(target)
    });
    Ok(Json(json!({
        "nodes": resolved_nodes,
        "edges": graph_edges,
    })))
}

fn is_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn is_path_graph_fact(category: &str, fact_key: &str) -> bool {
    let category = category.trim().to_ascii_lowercase();
    if matches!(
        category.as_str(),
        "target" | "finding" | "chain" | "exploit" | "poc" | "vuln"
    ) {
        return true;
    }
    if !category.is_empty() {
        return false;
    }
    let key = fact_key.trim().to_ascii_lowercase();
    ["target/", "finding/", "chain/", "exploit/", "poc/", "evidence/"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

fn is_dependency_graph_fact(category: &str, fact_key: &str) -> bool {
    let category = category.trim().to_ascii_lowercase();
    if matches!(category.as_str(), "auth" | "infra" | "business") {
        return true;
    }
    if !category.is_empty() {
        return false;
    }
    let key = fact_key.trim().to_ascii_lowercase();
    ["auth/", "infra/", "business/"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

fn graph_node_type(category: &str, fact_key: &str) -> String {
    let key = fact_key.trim().to_ascii_lowercase();
    if key.starts_with("vuln:") {
        return "vulnerability".into();
    }
    let category = category.trim().to_ascii_lowercase();
    let mapped = match category.as_str() {
        "target" => "target",
        "exploit" => "exploit",
        "poc" => "poc",
        "chain" => "chain",
        "finding" => "finding",
        "vuln" => "vulnerability",
        "auth" => "auth",
        "infra" | "business" => "infra",
        "note" => "note",
        "missing" => "missing",
        "" => {
            if key.starts_with("target/") {
                "target"
            } else if key.starts_with("exploit/") || key.starts_with("evidence/") {
                "exploit"
            } else if key.starts_with("poc/") {
                "poc"
            } else if key.starts_with("chain/") {
                "chain"
            } else if key.starts_with("finding/") {
                "finding"
            } else if key.starts_with("auth/") {
                "auth"
            } else if key.starts_with("infra/") || key.starts_with("business/") {
                "infra"
            } else {
                "note"
            }
        }
        _ => return category,
    };
    mapped.into()
}

fn truncate_graph_label(summary: &str, max_chars: usize) -> String {
    let summary = summary.trim();
    if summary.is_empty() {
        return "—".into();
    }
    if summary.chars().count() <= max_chars {
        return summary.into();
    }
    let mut label = summary.chars().take(max_chars).collect::<String>();
    label.push('…');
    label
}

pub(super) async fn list_project_lessons(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:read")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let project = state
        .db
        .get_project(&project_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("project not found".into()))?;
    let rows = sqlx::query(
        "SELECT id, project_id, kind, cue, action, vulnerability_type, summary, status, support, created_at, updated_at FROM project_lessons WHERE project_id = ? ORDER BY CASE kind WHEN 'positive' THEN 1 WHEN 'negative' THEN 2 ELSE 3 END, support DESC, updated_at DESC, id",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let items = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "kind": row.get::<String, _>("kind"),
                "cue": row.get::<String, _>("cue"),
                "action": row.get::<String, _>("action"),
                "vulnerability_type": row.get::<String, _>("vulnerability_type"),
                "summary": row.get::<String, _>("summary"),
                "status": row.get::<String, _>("status"),
                "support": row.get::<i64, _>("support"),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "lessons_mode": project.lessons_mode,
        "items": items,
    })))
}

pub(super) async fn extract_project_lessons(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(project_id): Path<String>,
) -> Result<Response, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    let project = state
        .db
        .get_project(&project_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("project not found".into()))?;
    if project.lessons_mode == "off" {
        return Err(ApiError::Conflict(
            "enable project lessons in shadow or inject mode first".into(),
        ));
    }
    let findings = sqlx::query(
        "SELECT id, status, vulnerability_type, severity FROM vulnerabilities WHERE project_id = ? AND manually_archived = 0",
    )
    .bind(&project_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let now = sqlite_time_now();
    let mut transaction = state.db.pool().begin().await.map_err(DatabaseError::from)?;
    for finding in findings {
        let finding_id = finding.get::<String, _>("id");
        let status = finding.get::<String, _>("status");
        let (kind, action) = match status.as_str() {
            "confirmed" => ("positive", "记录确认结论并跟踪修复。"),
            "fixed" => ("positive", "归档修复结论，保留证据索引。"),
            "false_positive" => ("negative", "保留误报处置依据，新证据出现时由人工重新评估。"),
            "ignored" => ("negative", "保留忽略原因并记录复核责任人。"),
            "inconclusive" => ("caution", "标记证据不足，等待人工复核。"),
            _ => continue,
        };
        let vulnerability_type = finding.get::<String, _>("vulnerability_type");
        let severity = finding.get::<String, _>("severity");
        let summary = if vulnerability_type.trim().is_empty() {
            format!("{status} finding")
        } else {
            format!("{vulnerability_type} · {severity} · {status}")
        };
        let dedupe = format!("{kind}:{summary}:{action}");
        let lesson_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO project_lessons (id, project_id, kind, cue, action, vulnerability_type, summary, dedupe_key, status, support, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'active', 0, ?, ?) ON CONFLICT(project_id, dedupe_key) DO UPDATE SET updated_at = excluded.updated_at",
        )
        .bind(&lesson_id)
        .bind(&project_id)
        .bind(kind)
        .bind(&status)
        .bind(action)
        .bind(&vulnerability_type)
        .bind(&summary)
        .bind(&dedupe)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        let lesson_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM project_lessons WHERE project_id = ? AND dedupe_key = ?",
        )
        .bind(&project_id)
        .bind(&dedupe)
        .fetch_one(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        sqlx::query(
            "UPDATE project_lesson_evidence SET withdrawn_at = ? WHERE vulnerability_id = ? AND (lesson_id != ? OR source_kind != 'vulnerability' OR source_id != ?)",
        )
        .bind(&now)
        .bind(&finding_id)
        .bind(&lesson_id)
        .bind(&finding_id)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
        sqlx::query(
            "INSERT INTO project_lesson_evidence (lesson_id, source_kind, source_id, vulnerability_id, detail, withdrawn_at) VALUES (?, 'vulnerability', ?, ?, ?, NULL) ON CONFLICT(lesson_id, source_kind, source_id) DO UPDATE SET detail = excluded.detail, withdrawn_at = NULL",
        )
        .bind(&lesson_id)
        .bind(&finding_id)
        .bind(&finding_id)
        .bind(&status)
        .execute(&mut *transaction)
        .await
        .map_err(DatabaseError::from)?;
    }
    sqlx::query(
        "UPDATE project_lessons SET support = (SELECT COUNT(*) FROM project_lesson_evidence e WHERE e.lesson_id = project_lessons.id AND e.withdrawn_at IS NULL), status = CASE WHEN (SELECT COUNT(*) FROM project_lesson_evidence e WHERE e.lesson_id = project_lessons.id AND e.withdrawn_at IS NULL) = 0 THEN 'retired' ELSE 'active' END, updated_at = ? WHERE project_id = ?",
    )
    .bind(&now)
    .bind(&project_id)
    .execute(&mut *transaction)
    .await
    .map_err(DatabaseError::from)?;
    transaction.commit().await.map_err(DatabaseError::from)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) async fn promote_attack_chain(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path((project_id, conversation_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "project:write")?;
    ensure_project_access(&state, &authenticated, &project_id).await?;
    ensure_conversation_access(&state, &authenticated, &conversation_id).await?;
    let existing = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM attack_chain_nodes WHERE conversation_id = ?",
    )
    .bind(&conversation_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if existing == 0 {
        let _ = crate::attack_chain::regenerate_attack_chain(
            State(state.clone()),
            authenticated.clone(),
            Path(conversation_id.clone()),
        )
        .await?;
    }
    let nodes = sqlx::query(
        "SELECT id, node_type, node_name, tool_execution_id, metadata, risk_score, created_at FROM attack_chain_nodes WHERE conversation_id = ? ORDER BY created_at ASC",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    if nodes.is_empty() {
        return Err(ApiError::BadRequest(
            "conversation has no attack chain to promote".into(),
        ));
    }
    let edges = sqlx::query(
        "SELECT source_node_id, target_node_id, edge_type, weight FROM attack_chain_edges WHERE conversation_id = ? ORDER BY created_at ASC",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let snapshot = json!({
        "conversation_id": conversation_id,
        "nodes": nodes.iter().map(|row| json!({
            "id": row.get::<String, _>("id"),
            "type": row.get::<String, _>("node_type"),
            "name": row.get::<String, _>("node_name"),
            "risk_score": row.get::<i64, _>("risk_score"),
        })).collect::<Vec<_>>(),
        "edges": edges.iter().map(|row| json!({
            "source": row.get::<String, _>("source_node_id"),
            "target": row.get::<String, _>("target_node_id"),
            "type": row.get::<String, _>("edge_type"),
            "weight": row.get::<i64, _>("weight"),
        })).collect::<Vec<_>>(),
    });
    let fact_key = format!("attack_chain:{conversation_id}");
    let now = sqlite_time_now();
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO project_facts (id, project_id, fact_key, category, summary, body, confidence, source_conversation_id, pinned, created_at, updated_at) VALUES (?, ?, ?, 'attack_chain', ?, ?, 'confirmed', ?, 0, ?, ?) ON CONFLICT(project_id, fact_key) DO UPDATE SET summary = excluded.summary, body = excluded.body, confidence = excluded.confidence, source_conversation_id = excluded.source_conversation_id, updated_at = excluded.updated_at",
    )
    .bind(id)
    .bind(&project_id)
    .bind(&fact_key)
    .bind(format!("Attack chain with {} nodes", nodes.len()))
    .bind(snapshot.to_string())
    .bind(&conversation_id)
    .bind(&now)
    .bind(&now)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(Json(json!({
        "fact_key": fact_key,
        "nodes": nodes.len(),
        "edges": edges.len(),
    })))
}

