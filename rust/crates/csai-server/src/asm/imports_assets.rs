use super::*;

pub(super) async fn import_task_assets_internal(
    state: &AppState,
    task_id: &str,
    project_id: &str,
    owner_user_id: &str,
    allow_global: bool,
    payload: Value,
) -> Result<Value, ApiError> {
    let project_id = project_id.trim();
    if project_id.is_empty() && !allow_global {
        return Ok(json!({
            "imported": 0,
            "created": 0,
            "updated": 0,
            "skipped": 0,
            "skipped_duplicate": 0,
            "task_id": task_id,
            "message": "非全局账号必须指定项目后才能导入统一资产库",
        }));
    }
    let task = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(task_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM task not found".into()))?;
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    let task_target: String = task.get("target");
    let task_name: String = task.get("name");
    let task_options: Value = serde_json::from_str(
        &task
            .try_get::<String, _>("options_json")
            .unwrap_or_default(),
    )
    .unwrap_or_else(|_| json!({}));
    let task_collection_id: String = task.try_get("collection_id").unwrap_or_default();
    let task_project_id: String = task.try_get("project_id").unwrap_or_default();
    let task_conversation_id: String = task.try_get("conversation_id").unwrap_or_default();
    let requested_types = payload
        .get("asset_types")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let candidate_types: Vec<String> = if requested_types.is_empty() {
        ["site", "service", "ip", "domain"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    } else {
        requested_types
    };
    let mut queried_types = Vec::new();
    for asset_type in candidate_types {
        if queried_types.iter().any(|value| value == &asset_type)
            || !matches!(
                asset_type.as_str(),
                "site" | "service" | "ip" | "domain" | "npoc_service"
            )
            || !asm_upstream::supports_result_type(provider, &asset_type)
        {
            continue;
        }
        queried_types.push(asset_type);
    }
    if queried_types.is_empty() {
        return Err(ApiError::BadRequest(
            "未指定当前平台支持的可导入资产类型".into(),
        ));
    }
    let key_filter = payload
        .get("item_keys")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let key_set: HashSet<String> = key_filter.into_iter().flatten().collect();
    let mut scope_guard = build_import_scope_guard(state, &task, &task_options, project_id).await?;
    let source_tag = format!("asm:{provider}");
    let source_query = if task_name.trim().is_empty() {
        task_target.trim().to_owned()
    } else if task_target.trim().is_empty() || task_name.contains(task_target.trim()) {
        task_name.trim().to_owned()
    } else {
        format!("{} ({})", task_name.trim(), task_target.trim())
    };
    let mut candidates = Vec::new();
    for asset_type in &queried_types {
        let rows = sqlx::query(
            "SELECT item_key, provider_key, payload_json FROM asm_result_items WHERE task_id = ? AND asset_type = ? ORDER BY sort_order, item_key",
        )
        .bind(task_id)
        .bind(asset_type)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        for row in rows {
            if candidates.len() >= 20_000 {
                break;
            }
            let item_key: String = row.get("item_key");
            let provider_key: String = row.get("provider_key");
            let data: Value = serde_json::from_str(&row.get::<String, _>("payload_json"))
                .unwrap_or_else(|_| json!({}));
            if !key_set.is_empty()
                && !key_set.contains(&item_key)
                && !key_set.contains(&provider_key)
                && data
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|value| !key_set.contains(value))
                && data
                    .get("hash")
                    .and_then(Value::as_str)
                    .is_none_or(|value| !key_set.contains(value))
            {
                continue;
            }
            candidates.extend(map_asm_row_to_assets(
                provider,
                asset_type,
                &data,
                project_id,
                &source_tag,
                &source_query,
            ));
            if candidates.len() >= 20_000 {
                candidates.truncate(20_000);
                break;
            }
        }
    }
    let mut filtered_out_scope = 0_i64;
    if scope_guard.active() && !candidates.is_empty() {
        for candidate in &candidates {
            scope_guard.register_resolved_ip(&candidate.domain, &candidate.host, &candidate.ip);
        }
        candidates.retain(|candidate| {
            if scope_guard.allows(&candidate.domain, &candidate.host, &candidate.ip) {
                true
            } else {
                filtered_out_scope += 1;
                false
            }
        });
    }
    let total_candidates = candidates.len();
    if candidates.is_empty() {
        return Ok(json!({
            "task_id": task_id,
            "provider": provider,
            "project_id": project_id,
            "queried_types": queried_types,
            "total_candidates": 0,
            "filtered_out_scope": filtered_out_scope,
            "created": 0,
            "updated": 0,
            "skipped": 0,
            "imported": 0,
            "project_conflicts": 0,
            "applied_ids": [],
        }));
    }
    let automated = payload
        .get("_automated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let boundary = (!project_id.is_empty()).then_some(project_id);
    let imported = state
        .db
        .upsert_scoped_assets(owner_user_id, allow_global, boundary, automated, candidates)
        .await?;
    let scanned_at = task
        .try_get::<Option<String>, _>("last_synced_at")
        .ok()
        .flatten()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(now);
    for asset_id in &imported.applied_ids {
        let _ = sqlx::query(
            "UPDATE assets SET last_scan_at = ?, last_scan_conversation_id = ?, last_scan_task_id = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&scanned_at)
        .bind(&task_conversation_id)
        .bind(task_id)
        .bind(&scanned_at)
        .bind(asset_id)
        .execute(state.db.pool())
        .await;
    }
    let create_collection = payload
        .get("create_collection")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let collection_name = payload
        .get("collection_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let mut collection = Value::Null;
    let want_collection =
        !project_id.is_empty() && (create_collection || collection_name.is_some());
    if want_collection
        && !imported.applied_ids.is_empty()
        && collection_name.is_none()
        && !task_collection_id.trim().is_empty()
    {
        collection = load_collection_json(state, &task_collection_id, project_id).await?;
    }
    if want_collection && collection.is_null() && !imported.applied_ids.is_empty() {
        let fallback_title = if task_name.trim().is_empty() {
            task_id.to_owned()
        } else {
            task_name.trim().to_owned()
        };
        let collection_name = collection_name.unwrap_or_else(|| {
            format!(
                "ASM · {} · {}",
                provider_display_name(provider),
                fallback_title
            )
        });
        let collection_id = format!("asmcol_{}", uuid::Uuid::new_v4().simple());
        let timestamp = now();
        sqlx::query(
            "INSERT INTO asset_collections (id, project_id, name, source, source_query, created_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&collection_id)
        .bind(project_id)
        .bind(&collection_name)
        .bind(&source_tag)
        .bind(&source_query)
        .bind(owner_user_id)
        .bind(&timestamp)
        .bind(&timestamp)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        collection = load_collection_json(state, &collection_id, project_id).await?;
        for asset_id in &imported.applied_ids {
            let _ = sqlx::query(
                "INSERT OR IGNORE INTO asset_collection_members (collection_id, asset_id, created_at) VALUES (?, ?, ?)",
            )
            .bind(&collection_id)
            .bind(asset_id)
            .bind(&timestamp)
            .execute(state.db.pool())
            .await;
        }
    }
    let collection_id = collection
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if imported.applied_ids.len() > key_set.len() {
        let effective_project = if !project_id.is_empty() {
            project_id
        } else {
            task_project_id.trim()
        };
        let effective_collection = if collection_id.is_empty() {
            task_collection_id.trim()
        } else {
            &collection_id
        };
        sqlx::query(
            "UPDATE asm_tasks SET ingested_assets = ?, project_id = CASE WHEN project_id = '' THEN ? ELSE project_id END, collection_id = CASE WHEN ? = '' THEN collection_id ELSE ? END, updated_at = ? WHERE id = ?",
        )
        .bind(imported.applied_ids.len() as i64)
        .bind(effective_project)
        .bind(effective_collection)
        .bind(effective_collection)
        .bind(now())
        .bind(task_id)
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    }
    Ok(json!({
        "task_id": task_id,
        "provider": provider,
        "project_id": project_id,
        "queried_types": queried_types,
        "total_candidates": total_candidates,
        "filtered_out_scope": filtered_out_scope,
        "created": imported.created,
        "updated": imported.updated,
        "skipped": imported.skipped,
        "imported": imported.created,
        "project_conflicts": imported.project_conflicts,
        "applied_ids": imported.applied_ids,
        "collection": collection,
        "collection_id": if collection_id.is_empty() { Value::Null } else { json!(collection_id) },
    }))
}

pub(super) struct ImportScopeGuard {
    project_excludes: Vec<(String, ScopeMatcher)>,
    project_allows: Vec<(String, ScopeMatcher)>,
    task_allows: Vec<(String, ScopeMatcher)>,
    resolved_in_scope_ips: HashSet<String>,
}

impl ImportScopeGuard {
    pub(super) fn active(&self) -> bool {
        !self.project_excludes.is_empty()
            || !self.project_allows.is_empty()
            || !self.task_allows.is_empty()
    }

    pub(super) fn register_resolved_ip(&mut self, domain: &str, host: &str, ip: &str) {
        if !self.active() {
            return;
        }
        let (candidate_domain, candidate_ip) = scope_candidate_identity(domain, host, ip);
        let Some(candidate_ip) = candidate_ip else {
            return;
        };
        if scope_matches_any(
            &self.project_excludes,
            &candidate_domain,
            Some(candidate_ip),
        ) {
            return;
        }
        if !self.task_allows.is_empty()
            && !scope_matches_any(&self.task_allows, &candidate_domain, Some(candidate_ip))
        {
            return;
        }
        if !self.project_allows.is_empty()
            && !scope_matches_any(&self.project_allows, &candidate_domain, Some(candidate_ip))
        {
            return;
        }
        self.resolved_in_scope_ips.insert(candidate_ip.to_string());
    }

    pub(super) fn allows(&self, domain: &str, host: &str, ip: &str) -> bool {
        if !self.active() {
            return true;
        }
        let (candidate_domain, candidate_ip) = scope_candidate_identity(domain, host, ip);
        if candidate_domain.is_empty() && candidate_ip.is_none() {
            return self.project_allows.is_empty() && self.task_allows.is_empty();
        }
        if scope_matches_any(&self.project_excludes, &candidate_domain, candidate_ip) {
            return false;
        }
        let resolved_allowed = candidate_domain.is_empty()
            && candidate_ip
                .is_some_and(|address| self.resolved_in_scope_ips.contains(&address.to_string()));
        if !self.task_allows.is_empty()
            && !resolved_allowed
            && !scope_matches_any(&self.task_allows, &candidate_domain, candidate_ip)
        {
            return false;
        }
        if !self.project_allows.is_empty()
            && !resolved_allowed
            && !scope_matches_any(&self.project_allows, &candidate_domain, candidate_ip)
        {
            return false;
        }
        true
    }
}

pub(super) fn scope_candidate_identity(
    domain: &str,
    host: &str,
    ip: &str,
) -> (String, Option<std::net::IpAddr>) {
    let mut candidate_domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let mut candidate_ip = ip
        .trim()
        .trim_matches(|character| character == '[' || character == ']')
        .parse::<std::net::IpAddr>()
        .ok();
    if candidate_domain.is_empty() || candidate_ip.is_none() {
        match normalize_scope_candidate(host) {
            Some(ScopeMatcher::Domain(value)) => {
                if candidate_domain.is_empty() && value.contains('.') {
                    candidate_domain = value;
                }
            }
            Some(ScopeMatcher::Ip(value)) if candidate_ip.is_none() => {
                candidate_ip = Some(value);
            }
            Some(ScopeMatcher::Cidr(address, prefix)) if candidate_ip.is_none() => {
                candidate_ip = Some(address);
                let _ = prefix;
            }
            _ => {}
        }
    }
    (candidate_domain, candidate_ip)
}

pub(super) fn scope_matches_any(
    matchers: &[(String, ScopeMatcher)],
    domain: &str,
    ip: Option<std::net::IpAddr>,
) -> bool {
    match (domain.is_empty(), ip) {
        (true, None) => false,
        (false, None) => matchers.iter().any(|(_, matcher)| {
            scope_matcher_matches(matcher, &ScopeMatcher::Domain(domain.to_owned()))
        }),
        (true, Some(address)) => matchers
            .iter()
            .any(|(_, matcher)| scope_matcher_matches(matcher, &ScopeMatcher::Ip(address))),
        (false, Some(address)) => matchers.iter().any(|(_, matcher)| {
            scope_matcher_matches(matcher, &ScopeMatcher::Domain(domain.to_owned()))
                || scope_matcher_matches(matcher, &ScopeMatcher::Ip(address))
        }),
    }
}

pub(super) async fn build_import_scope_guard(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
    options: &Value,
    project_id: &str,
) -> Result<ImportScopeGuard, ApiError> {
    let mut guard = ImportScopeGuard {
        project_excludes: Vec::new(),
        project_allows: Vec::new(),
        task_allows: Vec::new(),
        resolved_in_scope_ips: HashSet::new(),
    };
    let project_id = project_id.trim();
    if !project_id.is_empty() {
        let project = sqlx::query(
            "SELECT name, status, COALESCE(scope_json, '') AS scope_json FROM projects WHERE id = ?",
        )
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::BadRequest("目标项目不存在".into()))?;
        let name: String = project.get("name");
        let status: String = project.get("status");
        if status.eq_ignore_ascii_case("archived") {
            return Err(ApiError::BadRequest(format!(
                "项目 {name} 已归档，无法导入"
            )));
        }
        let raw_scope: String = project.get("scope_json");
        if !raw_scope.trim().is_empty()
            && let Ok(scope) = serde_json::from_str::<Value>(raw_scope.trim())
        {
            guard.project_excludes = parse_scope_matchers(
                scope
                    .get("exclude")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            );
            if let Some(constraints) = scope.get("constraints").and_then(Value::as_array) {
                for constraint in constraints {
                    if constraint
                        .get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("deny"))
                        && let Some(text) = constraint.get("text").and_then(Value::as_str)
                    {
                        let values = split_scope_tokens(text)
                            .into_iter()
                            .map(Value::String)
                            .collect::<Vec<_>>();
                        guard.project_excludes.extend(parse_scope_matchers(&values));
                    }
                }
            }
            guard.project_allows = parse_scope_matchers(
                scope
                    .get("targets")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            );
        }
        if !guard.project_allows.is_empty() {
            let seeds =
                sqlx::query("SELECT domain, ip, host FROM assets WHERE project_id = ? LIMIT 5000")
                    .bind(project_id)
                    .fetch_all(state.db.pool())
                    .await
                    .map_err(DatabaseError::from)?;
            for seed in seeds {
                for value in [
                    seed.get::<String, _>("domain"),
                    seed.get::<String, _>("ip"),
                    seed.get::<String, _>("host"),
                ] {
                    if value.trim().is_empty() {
                        continue;
                    }
                    let entries = split_scope_tokens(&value)
                        .into_iter()
                        .map(Value::String)
                        .collect::<Vec<_>>();
                    guard.project_allows.extend(parse_scope_matchers(&entries));
                }
            }
        }
    }
    let target_source = options
        .get("target_source")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let task_target: String = task.try_get("target").unwrap_or_default();
    if (target_source.is_empty() || target_source == "general") && !task_target.trim().is_empty() {
        for (raw, matcher) in parse_scope_matchers(&[json!(task_target)]) {
            if matches!(matcher, ScopeMatcher::Ip(_) | ScopeMatcher::Cidr(_, _))
                || (matches!(matcher, ScopeMatcher::Domain(ref value) if value.contains('.')))
            {
                guard.task_allows.push((raw, matcher));
            }
        }
    }
    Ok(guard)
}

pub(super) async fn load_collection_json(
    state: &AppState,
    collection_id: &str,
    project_id: &str,
) -> Result<Value, ApiError> {
    let row = sqlx::query(
        "SELECT c.id, c.project_id, c.name, c.source, c.source_query, c.created_by, c.created_at, c.updated_at, (SELECT COUNT(*) FROM asset_collection_members m WHERE m.collection_id = c.id) AS asset_count FROM asset_collections c WHERE c.id = ? AND c.project_id = ?",
    )
    .bind(collection_id)
    .bind(project_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(row
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "name": row.get::<String, _>("name"),
                "source": row.get::<String, _>("source"),
                "source_query": row.get::<String, _>("source_query"),
                "created_by": row.get::<String, _>("created_by"),
                "asset_count": row.get::<i64, _>("asset_count"),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
            })
        })
        .unwrap_or(Value::Null))
}

pub(super) fn truncate_text(value: &str, max_chars: usize) -> String {
    value.trim().chars().take(max_chars).collect()
}

pub(super) fn first_positive_int(value: &Value, keys: &[&str]) -> i64 {
    for key in keys {
        let Some(found) = value.get(*key) else {
            continue;
        };
        let parsed = found.as_i64().or_else(|| {
            found
                .as_str()
                .and_then(|raw| raw.trim().parse::<i64>().ok())
        });
        if let Some(number) = parsed
            && (1..=65535).contains(&number)
        {
            return number;
        }
    }
    0
}

pub(super) fn first_valid_ip(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let Some(text) = first_json_string(value, &[*key]) else {
            continue;
        };
        let text = text.trim_matches(|character| character == '[' || character == ']');
        if let Ok(address) = text.parse::<std::net::IpAddr>() {
            return address.to_string();
        }
    }
    String::new()
}

pub(super) fn first_valid_domain(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let Some(mut raw) = first_json_string(value, &[*key]) else {
            continue;
        };
        if raw.contains("://")
            && let Ok(url) = reqwest::Url::parse(&raw)
            && let Some(host) = url.host_str()
        {
            raw = host.to_owned();
        }
        let raw = raw.trim().trim_end_matches('.').to_ascii_lowercase();
        if !raw.is_empty()
            && raw.parse::<std::net::IpAddr>().is_err()
            && raw.contains('.')
            && !raw.contains([' ', '/', ':', '\\'])
        {
            return raw;
        }
    }
    String::new()
}

pub(super) fn extract_string_list(value: &Value, keys: &[&str]) -> Vec<String> {
    let mut output = Vec::new();
    for key in keys {
        let Some(found) = value.get(*key) else {
            continue;
        };
        match found {
            Value::String(raw) => {
                for item in raw.split([',', ';', '\n']) {
                    let item = item.trim();
                    if !item.is_empty()
                        && !output
                            .iter()
                            .any(|existing: &String| existing.eq_ignore_ascii_case(item))
                    {
                        output.push(item.to_owned());
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    let text = item
                        .as_str()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .or_else(|| {
                            item.as_object().and_then(|object| {
                                ["name", "finger", "app", "title", "value"]
                                    .iter()
                                    .find_map(|key| {
                                        object
                                            .get(*key)
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|value| !value.is_empty())
                                            .map(str::to_owned)
                                    })
                            })
                        });
                    if let Some(text) = text
                        && !output
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(&text))
                    {
                        output.push(text);
                    }
                }
            }
            _ => {}
        }
    }
    output
}

pub(super) fn extract_geo_fields(row: &Value) -> (String, String, String) {
    let mut country = first_text(row, &["country", "country_name"]);
    let mut province = first_text(row, &["region", "province", "region_name"]);
    let mut city = first_text(row, &["city"]);
    if let Some(geo) = row.get("geo_city").and_then(Value::as_object) {
        if country.is_empty() {
            country = geo
                .get("country_name")
                .or_else(|| geo.get("country"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
        if province.is_empty() {
            province = geo
                .get("region_name")
                .or_else(|| geo.get("province"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
        if city.is_empty() {
            city = geo
                .get("city")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
        }
    }
    (
        truncate_text(&country, 80),
        truncate_text(&province, 80),
        truncate_text(&city, 80),
    )
}

pub(super) fn parse_endpoint_fields(raw: &str) -> (String, String, String, i64, String) {
    let raw = raw.trim();
    if raw.is_empty() {
        return Default::default();
    }
    if raw.contains("://")
        && let Ok(url) = reqwest::Url::parse(raw)
        && let Some(hostname) = url.host_str()
    {
        let protocol = url.scheme().to_ascii_lowercase();
        let host = hostname
            .trim_matches(|character| character == '[' || character == ']')
            .to_ascii_lowercase();
        let port = url
            .port()
            .map(i64::from)
            .or(match protocol.as_str() {
                "http" => Some(80),
                "https" => Some(443),
                _ => None,
            })
            .unwrap_or_default();
        if let Ok(address) = host.parse::<std::net::IpAddr>() {
            let address = address.to_string();
            return (address.clone(), address, String::new(), port, protocol);
        }
        return (host.clone(), String::new(), host, port, protocol);
    }
    let mut host = raw.to_owned();
    let mut port = 0_i64;
    if host.starts_with('[')
        && let Some(end) = host.find(']')
    {
        let remainder = host[end + 1..].strip_prefix(':').unwrap_or_default();
        if let Ok(parsed) = remainder.parse::<i64>()
            && (1..=65535).contains(&parsed)
        {
            port = parsed;
        }
        host = host[1..end].to_owned();
    } else if host.matches(':').count() == 1
        && let Some((before, after)) = host.rsplit_once(':')
        && let Ok(parsed) = after.parse::<i64>()
        && (1..=65535).contains(&parsed)
    {
        host = before.to_owned();
        port = parsed;
    }
    let host = host
        .trim_matches(|character| character == '[' || character == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        let address = address.to_string();
        return (address.clone(), address, String::new(), port, String::new());
    }
    if host.contains('.') && !host.contains([' ', '/', '\\']) && port == 0 {
        return (host.clone(), String::new(), host, 0, String::new());
    }
    if host.contains('.') && !host.contains([' ', '/', '\\']) {
        return (host.clone(), String::new(), host, port, String::new());
    }
    (
        String::new(),
        String::new(),
        String::new(),
        0,
        String::new(),
    )
}

pub(super) fn map_asm_row_to_assets(
    provider: &str,
    asset_type: &str,
    row: &Value,
    project_id: &str,
    source: &str,
    source_query: &str,
) -> Vec<Asset> {
    let mut tags = vec!["asm".to_owned(), format!("asm:{provider}")];
    for tag in extract_string_list(
        row,
        &["finger", "fingers", "technologies", "tech", "tags", "app"],
    ) {
        if tags.len() >= 12 {
            break;
        }
        if !tags
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&tag))
        {
            tags.push(tag);
        }
    }
    let new_asset = || Asset {
        project_id: project_id.to_owned(),
        source: source.to_owned(),
        source_query: source_query.to_owned(),
        status: "active".into(),
        tags: tags.clone(),
        ..Asset::default()
    };
    match asset_type {
        "site" => {
            let raw_url = first_text(row, &["site", "url", "host", "domain"]);
            let (mut host, mut ip, mut domain, mut port, mut protocol) =
                parse_endpoint_fields(&raw_url);
            let explicit_port = first_positive_int(row, &["port"]);
            if explicit_port > 0 {
                port = explicit_port;
            }
            if protocol.is_empty() {
                protocol = first_text(row, &["protocol", "scheme", "service"]).to_ascii_lowercase();
            }
            let explicit_ip = first_valid_ip(row, &["ip", "host_ip"]);
            if ip.is_empty() {
                ip = explicit_ip;
            }
            let explicit_domain = first_valid_domain(row, &["domain", "hostname"]);
            if domain.is_empty() {
                domain = explicit_domain;
            }
            if host.is_empty() {
                host = if !domain.is_empty() {
                    domain.clone()
                } else {
                    ip.clone()
                };
            }
            if host.is_empty() && ip.is_empty() && domain.is_empty() {
                return Vec::new();
            }
            let mut asset = new_asset();
            asset.host = host;
            asset.ip = ip;
            asset.domain = domain;
            asset.port = port;
            asset.protocol = protocol;
            asset.title =
                truncate_text(&first_text(row, &["title", "web_title", "page_title"]), 300);
            asset.server = truncate_text(
                &first_text(
                    row,
                    &[
                        "server",
                        "webServer",
                        "webserver",
                        "banner",
                        "headers_server",
                    ],
                ),
                200,
            );
            vec![asset]
        }
        "service" | "npoc_service" => {
            let raw_host = first_text(row, &["ip", "host", "domain", "target"]);
            let (mut host, mut ip, mut domain, mut port, mut protocol) =
                parse_endpoint_fields(&raw_host);
            let explicit_port = first_positive_int(row, &["port", "port_id"]);
            if explicit_port > 0 {
                port = explicit_port;
            }
            let explicit_ip = first_valid_ip(row, &["ip"]);
            if !explicit_ip.is_empty() {
                ip = explicit_ip;
            }
            let explicit_domain = first_valid_domain(row, &["domain", "host"]);
            if domain.is_empty() {
                domain = explicit_domain;
            }
            let service_protocol =
                first_text(row, &["service_name", "service", "protocol", "scheme"])
                    .to_ascii_lowercase();
            if !service_protocol.is_empty() {
                protocol = service_protocol;
            }
            if host.is_empty() {
                host = if !domain.is_empty() {
                    domain.clone()
                } else {
                    ip.clone()
                };
            }
            if host.is_empty() && ip.is_empty() && domain.is_empty() {
                return Vec::new();
            }
            let mut asset = new_asset();
            asset.host = host;
            asset.ip = ip;
            asset.domain = domain;
            asset.port = port;
            asset.protocol = protocol;
            let mut product = first_text(row, &["product", "server", "version", "banner"]);
            let version = first_text(row, &["version"]);
            if !product.is_empty() && !version.is_empty() && !product.contains(&version) {
                product = format!("{product} {version}");
            }
            asset.server = truncate_text(&product, 200);
            asset.title = truncate_text(&first_text(row, &["title"]), 300);
            vec![asset]
        }
        "ip" => {
            let ip = first_valid_ip(row, &["ip", "host"]);
            if ip.is_empty() {
                return Vec::new();
            }
            let domains = extract_string_list(row, &["domain", "domains"]);
            let primary_domain = domains
                .into_iter()
                .find(|value| value.contains('.') && value.parse::<std::net::IpAddr>().is_err())
                .map(|value| value.to_ascii_lowercase())
                .unwrap_or_default();
            let (country, province, city) = extract_geo_fields(row);
            let mut port_items = Vec::new();
            for key in ["port_info", "ports", "services"] {
                if let Some(items) = row.get(key).and_then(Value::as_array) {
                    port_items.extend(items.iter().filter_map(Value::as_object));
                }
            }
            let mut expanded = Vec::new();
            for port_item in port_items {
                let value = Value::Object(port_item.clone());
                let port = first_positive_int(&value, &["port_id", "port"]);
                if port <= 0 {
                    continue;
                }
                let mut asset = new_asset();
                asset.host = ip.clone();
                asset.ip = ip.clone();
                asset.domain = primary_domain.clone();
                asset.port = port;
                asset.protocol = first_text(&value, &["service_name", "service", "protocol"])
                    .to_ascii_lowercase();
                let mut product = first_text(&value, &["product", "server", "banner"]);
                let version = first_text(&value, &["version"]);
                if !product.is_empty() && !version.is_empty() && !product.contains(&version) {
                    product = format!("{product} {version}");
                }
                asset.server = truncate_text(&product, 200);
                asset.country = country.clone();
                asset.province = province.clone();
                asset.city = city.clone();
                expanded.push(asset);
            }
            if !expanded.is_empty() {
                return expanded;
            }
            let mut asset = new_asset();
            asset.host = ip.clone();
            asset.ip = ip;
            asset.domain = primary_domain;
            asset.port = first_positive_int(row, &["port"]);
            asset.protocol =
                first_text(row, &["service", "service_name", "protocol"]).to_ascii_lowercase();
            asset.server = truncate_text(&first_text(row, &["os_name", "server", "banner"]), 200);
            asset.country = country;
            asset.province = province;
            asset.city = city;
            vec![asset]
        }
        "domain" => {
            let domain = first_valid_domain(row, &["domain", "name", "host", "subdomain"]);
            if domain.is_empty() {
                return Vec::new();
            }
            let mut ip = first_valid_ip(row, &["ip"]);
            if ip.is_empty() {
                for candidate in extract_string_list(row, &["ips", "record", "records", "value"]) {
                    if let Ok(address) = candidate
                        .trim()
                        .trim_matches(|character| character == '[' || character == ']')
                        .parse::<std::net::IpAddr>()
                    {
                        ip = address.to_string();
                        break;
                    }
                }
            }
            let mut asset = new_asset();
            asset.host = domain.clone();
            asset.domain = domain;
            asset.ip = ip;
            vec![asset]
        }
        _ => Vec::new(),
    }
}

