use super::*;

pub(super) fn required_text(payload: &Value, key: &str) -> Result<String, ApiError> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::BadRequest(format!("{key} is required")))
}

#[derive(Debug, Clone)]
pub(super) enum ScopeMatcher {
    Domain(String),
    Ip(std::net::IpAddr),
    Cidr(std::net::IpAddr, u8),
}

pub(super) fn split_scope_tokens(raw: &str) -> Vec<String> {
    raw.split(|character: char| {
        character.is_whitespace() || matches!(character, ',' | ';' | '，' | '；')
    })
    .map(str::trim)
    .filter(|value| !value.is_empty())
    .map(str::to_owned)
    .collect()
}

pub(super) fn parse_cidr(value: &str) -> Option<(std::net::IpAddr, u8)> {
    let (host, prefix) = value.split_once('/')?;
    let address = host.trim().parse::<std::net::IpAddr>().ok()?;
    let prefix = prefix.trim().parse::<u8>().ok()?;
    let max = if address.is_ipv4() { 32 } else { 128 };
    if prefix > max {
        return None;
    }
    Some((address, prefix))
}

pub(super) fn cidr_contains(network: std::net::IpAddr, prefix: u8, candidate: std::net::IpAddr) -> bool {
    match (network, candidate) {
        (std::net::IpAddr::V4(network), std::net::IpAddr::V4(candidate)) => {
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - u32::from(prefix));
            (u32::from(network) & mask) == (u32::from(candidate) & mask)
        }
        (std::net::IpAddr::V6(network), std::net::IpAddr::V6(candidate)) => {
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - u32::from(prefix));
            (u128::from(network) & mask) == (u128::from(candidate) & mask)
        }
        _ => false,
    }
}

pub(super) fn normalize_scope_candidate(raw: &str) -> Option<ScopeMatcher> {
    let mut value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if let Some((_, rest)) = value.split_once("://") {
        value = rest;
    }
    if let Some((before, after)) = value.split_once('/') {
        if let Some((address, prefix)) = parse_cidr(&format!("{before}/{after}")) {
            return Some(ScopeMatcher::Cidr(address, prefix));
        }
        if !raw.contains("://") {
            value = value.split('/').next().unwrap_or(value);
        } else {
            value = before;
        }
    }
    if let Some((before, _)) = value.split_once('?') {
        value = before;
    }
    if let Some((before, _)) = value.split_once('#') {
        value = before;
    }
    if let Some((before, _)) = value.split_once('@') {
        value = before;
    }
    let value = value.trim_matches(|character| character == '[' || character == ']');
    let host = if value.starts_with('[') || value.matches(':').count() > 1 {
        value
    } else if let Some((before, port)) = value.rsplit_once(':')
        && !port.is_empty()
        && port.chars().all(|character| character.is_ascii_digit())
    {
        before
    } else {
        value
    };
    let host = host
        .trim_matches(|character| character == '[' || character == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return Some(ScopeMatcher::Ip(address));
    }
    Some(ScopeMatcher::Domain(host))
}

pub(super) fn scope_matcher_matches(pattern: &ScopeMatcher, candidate: &ScopeMatcher) -> bool {
    match (pattern, candidate) {
        (ScopeMatcher::Cidr(network, prefix), ScopeMatcher::Ip(candidate)) => {
            cidr_contains(*network, *prefix, *candidate)
        }
        (ScopeMatcher::Cidr(network, prefix), ScopeMatcher::Cidr(candidate, candidate_prefix)) => {
            if network.is_ipv4() != candidate.is_ipv4() {
                return false;
            }
            *candidate_prefix >= *prefix && cidr_contains(*network, *prefix, *candidate)
        }
        (ScopeMatcher::Ip(network), ScopeMatcher::Ip(candidate)) => network == candidate,
        (ScopeMatcher::Ip(network), ScopeMatcher::Cidr(candidate, prefix)) => {
            cidr_contains(*candidate, *prefix, *network)
        }
        (ScopeMatcher::Domain(pattern), ScopeMatcher::Domain(candidate)) => {
            let root = pattern.strip_prefix("*.").unwrap_or(pattern);
            candidate == root
                || candidate
                    .strip_prefix(root)
                    .is_some_and(|suffix| suffix.starts_with('.'))
        }
        _ => false,
    }
}

pub(super) fn parse_scope_matchers(entries: &[Value]) -> Vec<(String, ScopeMatcher)> {
    let mut result = Vec::new();
    for entry in entries {
        let Some(value) = entry.as_str() else {
            continue;
        };
        for token in split_scope_tokens(value) {
            if let Some(matcher) = normalize_scope_candidate(&token) {
                result.push((token, matcher));
            }
        }
    }
    result
}

pub(super) async fn validate_project_target_scope(
    state: &AppState,
    project_id: &str,
    raw_target: &str,
) -> Result<(), ApiError> {
    let project_id = project_id.trim();
    if project_id.is_empty() {
        return Ok(());
    }
    let row = sqlx::query("SELECT name, status, scope_json FROM projects WHERE id = ?")
        .bind(project_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::BadRequest(format!("项目 {project_id} 不存在")))?;
    let name: String = row.get("name");
    let status: String = row.get("status");
    if status.eq_ignore_ascii_case("archived") {
        return Err(ApiError::BadRequest(format!(
            "项目 {name} 已归档，无法下发新的 ASM 扫描任务"
        )));
    }
    let raw_scope: String = row.try_get("scope_json").unwrap_or_default();
    let raw_scope = raw_scope.trim();
    if raw_scope.is_empty() {
        return Ok(());
    }
    let Ok(scope) = serde_json::from_str::<Value>(raw_scope) else {
        return Ok(());
    };
    let candidates = split_scope_tokens(raw_target)
        .into_iter()
        .filter_map(|token| normalize_scope_candidate(&token).map(|matcher| (token, matcher)))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(());
    }
    let mut excludes = parse_scope_matchers(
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
                excludes.extend(parse_scope_matchers(&values));
            }
        }
    }
    let allows = parse_scope_matchers(
        scope
            .get("targets")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    );
    for (token, candidate) in &candidates {
        for (raw, matcher) in &excludes {
            if scope_matcher_matches(matcher, candidate) {
                return Err(ApiError::BadRequest(format!(
                    "目标 {token:?} 命中项目 {name:?} 的排除边界 ({raw})，禁止下发扫描"
                )));
            }
        }
        if !allows.is_empty()
            && !allows
                .iter()
                .any(|(_, matcher)| scope_matcher_matches(matcher, candidate))
        {
            return Err(ApiError::BadRequest(format!(
                "目标 {token:?} 不在项目 {name:?} 已声明的测试范围 (targets) 内"
            )));
        }
    }
    Ok(())
}

pub(super) fn resource_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    let provider =
        asm_upstream::normalize_provider(&row.get::<String, _>("provider")).unwrap_or("arl");
    let metadata = serde_json::from_str::<Value>(&row.get::<String, _>("metadata_json"))
        .unwrap_or_else(|_| json!({}));
    let agent_continuation = settings_json(&resource_continuation_settings(&metadata));
    let capabilities = asm_upstream::providers()
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["id"].as_str() == Some(provider))
                .and_then(|item| item.get("capabilities"))
                .cloned()
        })
        .unwrap_or_else(|| json!([]));
    json!({
        "id": row.get::<String, _>("id"),
        "name": row.get::<String, _>("name"),
        "provider": provider,
        "base_url": row.get::<String, _>("base_url"),
        "username": row.get::<String, _>("username"),
        "auth_type": row.get::<String, _>("auth_type"),
        "verify_tls": row.get::<i64, _>("verify_tls") != 0,
        "enabled": row.get::<i64, _>("enabled") != 0,
        "status": row.get::<String, _>("status"),
        "last_error": row.get::<String, _>("last_error"),
        "last_test_at": row.try_get::<Option<String>, _>("last_test_at").ok().flatten(),
        "metadata": metadata,
        "agent_continuation": agent_continuation,
        "secret_set": !row.get::<String, _>("secret_ciphertext").is_empty(),
        "has_credential": !row.get::<String, _>("secret_ciphertext").is_empty(),
        "capabilities": capabilities,
        "provider_ready": true,
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

pub(super) fn json_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for segment in path {
        current = match current {
            Value::Object(map) => map.get(*segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

pub(super) fn first_json_path<'a>(value: &'a Value, paths: &[&[&str]]) -> Option<&'a Value> {
    for path in paths {
        if let Some(found) = json_path(value, path)
            && !found.is_null()
        {
            return Some(found);
        }
    }
    None
}

pub(super) fn json_meaningful_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| json_meaningful_string(Some(item)))
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
            .join(","),
        _ => String::new(),
    }
}

pub(super) fn history_string_slice(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| json_meaningful_string(Some(item)))
            .filter(|item| !item.is_empty())
            .collect(),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_owned()]
            }
        }
        Some(Value::Number(number)) => vec![number.to_string()],
        _ => Vec::new(),
    }
}

pub(super) fn merge_missing_profile(profile: &mut serde_json::Map<String, Value>, values: Option<&Value>) {
    let Some(Value::Object(values)) = values else {
        return;
    };
    for (key, value) in values {
        let missing = profile
            .get(key)
            .is_none_or(|current| json_meaningful_string(Some(current)).is_empty());
        if missing {
            profile.insert(key.clone(), value.clone());
        }
    }
}

pub(super) fn profile_string(profile: &serde_json::Map<String, Value>, key: &str) -> String {
    json_meaningful_string(profile.get(key))
}

pub(super) fn task_execution_profile(provider: &str, options: &Value, detail: &Value) -> Value {
    let mut profile = serde_json::Map::new();
    merge_missing_profile(&mut profile, options.get("_execution_profile"));
    merge_missing_profile(
        &mut profile,
        first_json_path(
            detail,
            &[&["execution_profile"], &["response", "execution_profile"]],
        ),
    );
    let provider = asm_upstream::normalize_provider(provider).unwrap_or("arl");
    match provider {
        asm_upstream::PROVIDER_SCOPESENTRY => {
            let effective = first_json_path(
                detail,
                &[
                    &["effective_template"],
                    &["creation_response", "effective_template"],
                    &["response", "effective_template"],
                ],
            );
            let mut id = profile_string(&profile, "id");
            if id.is_empty() {
                id = json_meaningful_string(options.get("template_id"));
            }
            if id.is_empty() {
                id = json_meaningful_string(effective.and_then(|value| value.get("template_id")));
            }
            if id.is_empty() {
                id = json_meaningful_string(first_json_path(
                    detail,
                    &[
                        &["template_id"],
                        &["task", "data", "template"],
                        &["task", "template"],
                    ],
                ));
            }
            let mut name = profile_string(&profile, "name");
            if name.is_empty() {
                name = json_meaningful_string(options.get("template_name"));
            }
            if name.is_empty() {
                name = json_meaningful_string(first_json_path(
                    detail,
                    &[
                        &["template_name"],
                        &["templateName"],
                        &["task", "data", "template_name"],
                        &["task", "data", "templateName"],
                    ],
                ));
            }
            if let Some(effective) = effective {
                let effective_name = json_meaningful_string(effective.get("template_name"));
                if !effective_name.is_empty() {
                    name = effective_name;
                }
                for key in [
                    "port_scope",
                    "port_expression",
                    "full_ports",
                    "enabled_capabilities",
                    "selected_poc_count",
                ] {
                    if let Some(value) = effective.get(key) {
                        profile.insert(key.to_owned(), value.clone());
                    }
                }
            }
            if id.is_empty() && name.is_empty() {
                return Value::Null;
            }
            profile.insert("kind".into(), json!("template"));
            profile.insert("label".into(), json!("ScopeSentry 模板"));
            profile.insert("id".into(), json!(id));
            profile.insert("name".into(), json!(name));
        }
        asm_upstream::PROVIDER_ARL => {
            let mut id = profile_string(&profile, "id");
            if id.is_empty() {
                id = json_meaningful_string(options.get("policy_id"));
            }
            if id.is_empty() {
                id = json_meaningful_string(first_json_path(
                    detail,
                    &[
                        &["policy_id"],
                        &["policyId"],
                        &["response", "policy_id"],
                        &["tasks", "items", "0", "policy_id"],
                    ],
                ));
            }
            let mut name = profile_string(&profile, "name");
            if name.is_empty() {
                name = json_meaningful_string(options.get("policy_name"));
            }
            if name.is_empty() {
                name = json_meaningful_string(first_json_path(
                    detail,
                    &[
                        &["policy_name"],
                        &["response", "policy_name"],
                        &["options", "policy_name"],
                        &["tasks", "items", "0", "options", "policy_name"],
                    ],
                ));
            }
            if id.is_empty() && name.is_empty() {
                return Value::Null;
            }
            profile.insert("kind".into(), json!("policy"));
            profile.insert("label".into(), json!("ARL 策略"));
            profile.insert("id".into(), json!(id));
            profile.insert("name".into(), json!(name));
        }
        asm_upstream::PROVIDER_XINGRIN => {
            let mut ids = history_string_slice(profile.get("ids"));
            if ids.is_empty() {
                ids = history_string_slice(options.get("engine_ids"));
            }
            if ids.is_empty() {
                ids = history_string_slice(first_json_path(
                    detail,
                    &[
                        &["execution_profile", "ids"],
                        &["tasks", "results", "0", "engineIds"],
                        &["response", "scans", "0", "engineIds"],
                    ],
                ));
            }
            let mut names = history_string_slice(profile.get("names"));
            if names.is_empty() {
                names = history_string_slice(options.get("engine_names"));
            }
            if names.is_empty() {
                names = history_string_slice(first_json_path(
                    detail,
                    &[
                        &["execution_profile", "names"],
                        &["tasks", "results", "0", "engineNames"],
                        &["response", "scans", "0", "engineNames"],
                    ],
                ));
            }
            if ids.is_empty() && names.is_empty() {
                return Value::Null;
            }
            profile.insert("kind".into(), json!("engine"));
            profile.insert("label".into(), json!("XingRin 引擎"));
            profile.insert("ids".into(), json!(ids));
            profile.insert("names".into(), json!(names));
        }
        _ => return Value::Null,
    }
    Value::Object(profile)
}

pub(super) fn task_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    let provider =
        asm_upstream::normalize_provider(&row.get::<String, _>("provider")).unwrap_or("arl");
    let detail = serde_json::from_str::<Value>(&row.get::<String, _>("detail_json"))
        .unwrap_or_else(|_| json!({}));
    let options = serde_json::from_str::<Value>(&row.get::<String, _>("options_json"))
        .unwrap_or_else(|_| json!({}));
    let execution_profile = task_execution_profile(provider, &options, &detail);
    json!({
        "id": row.get::<String, _>("id"),
        "batch_id": row.get::<String, _>("batch_id"),
        "batch_index": row.get::<i64, _>("batch_index"),
        "batch_size": row.get::<i64, _>("batch_size"),
        "resource_id": row.get::<String, _>("resource_id"),
        "resource_name": row.get::<String, _>("resource_name"),
        "provider": provider,
        "project_id": row.get::<String, _>("project_id"),
        "conversation_id": row.get::<String, _>("conversation_id"),
        "collection_id": row.get::<String, _>("collection_id"),
        "owner_user_id": row.get::<String, _>("owner_user_id"),
        "creation_source": row.get::<String, _>("creation_source"),
        "auto_ingest": row.get::<i64, _>("auto_ingest") != 0,
        "ingested_assets": row.get::<i64, _>("ingested_assets"),
        "ingested_vulns": row.get::<i64, _>("ingested_vulns"),
        "remote_task_id": row.get::<String, _>("remote_task_id"),
        "name": row.get::<String, _>("name"),
        "target": row.get::<String, _>("target"),
        "options": options,
        "execution_profile": execution_profile,
        "result_types": asm_upstream::result_types(provider),
        "status": row.get::<String, _>("status"),
        "progress": row.get::<i64, _>("progress"),
        "stage": row.get::<String, _>("stage"),
        "summary": serde_json::from_str::<Value>(&row.get::<String, _>("summary_json")).unwrap_or_else(|_| json!({})),
        "detail": detail,
        "last_error": row.get::<String, _>("last_error"),
        "last_synced_at": row.try_get::<Option<String>, _>("last_synced_at").ok().flatten(),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
    })
}

pub(super) async fn task_with_result_sync(state: &AppState, row: &sqlx::sqlite::SqliteRow) -> Value {
    let mut value = task_json(row);
    if let Ok(view) = result_sync_view(state, row).await {
        value["result_sync"] = view;
    }
    let id: String = row.get("id");
    if let Ok((caching, error)) = screenshot_sync_state(state, &id).await {
        value["screenshot_caching"] = json!(caching);
        if !error.is_empty() {
            value["screenshot_error"] = json!(error);
        }
    }
    value
}

pub(super) async fn load_task_screenshots(state: &AppState, task_id: &str) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, source_url, label, content_type, size_bytes, sha256, created_at FROM asm_screenshots WHERE task_id = ? ORDER BY created_at",
    )
    .bind(task_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(screenshot_json_rows(&rows))
}

pub(super) async fn task_detail_view(
    state: &AppState,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<Value, ApiError> {
    let mut value = task_with_result_sync(state, row).await;
    value["screenshots"] = json!(load_task_screenshots(state, &row.get::<String, _>("id")).await?);
    Ok(value)
}

pub(super) fn first_json_string(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        let Some(found) = value.get(*key) else {
            continue;
        };
        let text = match found {
            Value::String(text) => text.trim().to_owned(),
            Value::Number(number) => number.to_string(),
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>()
                .join(","),
            _ => continue,
        };
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

pub(super) fn normalize_task_status(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" | "complete" | "finished" | "success" | "succeeded" | "3" => {
            "completed".to_owned()
        }
        "running" | "processing" | "started" | "port_scan" | "find_site" | "site_identify"
        | "site_capture" | "domain_brute" | "nuclei_scan" | "1" => "running".to_owned(),
        "failed" | "failure" | "error" => "failed".to_owned(),
        "stop" | "stopped" | "cancelled" | "canceled" | "2" => "stopped".to_owned(),
        "initiated" | "waiting" | "pending" | "queued" | "created" | "submitted" | "0" | "" => {
            "submitted".to_owned()
        }
        other => other.to_owned(),
    }
}

pub(super) fn normalize_upstream_task_status(provider: &str, item: &Value) -> String {
    let raw = first_json_string(item, &["status", "state", "taskStatus"]).unwrap_or_default();
    let normalized = normalize_task_status(&raw);
    if provider == asm_upstream::PROVIDER_ARL
        && !raw.trim().is_empty()
        && normalized == raw.trim().to_ascii_lowercase()
    {
        return "running".to_owned();
    }
    normalized
}

pub(super) fn upstream_task_progress(provider: &str, item: &Value, status: &str) -> i64 {
    let mut progress = ["progress", "percent", "percentage"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_i64))
        .unwrap_or_default();
    if provider == asm_upstream::PROVIDER_ARL && progress == 0 {
        let services = item
            .get("service")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or_default();
        if services > 0 {
            let options = item.get("options").unwrap_or(&Value::Null);
            let weights = [
                ("domain_brute", 1),
                ("port_scan", 1),
                ("service_detection", 1),
                ("service_brute", 1),
                ("os_detection", 1),
                ("site_identify", 3),
                ("site_capture", 1),
                ("site_spider", 1),
                ("file_leak", 1),
                ("ssl_cert", 1),
                ("nuclei_scan", 1),
                ("findvhost", 1),
                ("web_info_hunter", 1),
                ("search_engines", 1),
                ("dns_query_plugin", 1),
            ];
            let total = weights
                .iter()
                .filter(|(key, _)| options.get(*key).and_then(Value::as_bool) == Some(true))
                .map(|(_, weight)| *weight)
                .sum::<i64>()
                .max(services as i64 + 1);
            progress = ((services as f64) * 100.0 / total as f64).round() as i64;
            progress = progress.clamp(1, 95);
        }
    }
    if status == "completed" {
        progress = 100;
    }
    progress.clamp(0, 100)
}

pub(super) fn extract_upstream_task_item(_provider: &str, upstream: &Value, remote_task_id: &str) -> Value {
    let root = upstream.get("task").unwrap_or(upstream);
    let mut candidates = Vec::new();
    if root.is_object()
        && (root.get("id").is_some()
            || root.get("_id").is_some()
            || root.get("task_id").is_some()
            || root.get("taskId").is_some())
    {
        candidates.push(root.clone());
    }
    for container in [root, root.get("data").unwrap_or(&Value::Null), upstream] {
        for key in ["items", "list", "results", "tasks", "records", "rows"] {
            if let Some(items) = container.get(key).and_then(Value::as_array) {
                candidates.extend(items.iter().cloned());
            }
        }
        if let Some(items) = container.as_array() {
            candidates.extend(items.iter().cloned());
        }
    }
    candidates
        .iter()
        .find(|item| {
            first_json_string(item, &["id", "_id", "task_id", "taskId"])
                .is_some_and(|id| id.eq_ignore_ascii_case(remote_task_id))
        })
        .or_else(|| candidates.first())
        .cloned()
        .unwrap_or_else(|| root.clone())
}

pub(super) fn extract_upstream_task_items(upstream: &Value) -> Vec<Value> {
    let root = upstream.get("tasks").unwrap_or(upstream);
    if let Some(items) = root.as_array() {
        return items.clone();
    }
    if let Some(items) = root.get("data").and_then(Value::as_array) {
        return items.clone();
    }
    for container in [root, root.get("data").unwrap_or(&Value::Null)] {
        for key in [
            "items", "list", "results", "tasks", "records", "rows", "scans",
        ] {
            if let Some(items) = container.get(key).and_then(Value::as_array) {
                return items.clone();
            }
        }
    }
    let mut scheduled = Vec::new();
    if let Some(value) = upstream.get("scheduled_tasks") {
        scheduled.extend(collections_from_value(value));
    }
    scheduled
}

pub(super) fn collections_from_value(value: &Value) -> Vec<Value> {
    if let Some(items) = value.as_array() {
        return items.clone();
    }
    let root = value.get("data").unwrap_or(value);
    if let Some(items) = root.as_array() {
        return items.clone();
    }
    for key in [
        "items", "list", "results", "tasks", "records", "rows", "scans",
    ] {
        if let Some(items) = root.get(key).and_then(Value::as_array) {
            return items.clone();
        }
    }
    Vec::new()
}

pub(super) fn upstream_asset_items(upstream: &Value) -> Vec<Value> {
    let value = upstream.get("results").unwrap_or(upstream);
    collections_from_value(value)
}

pub(super) fn result_item_key(item: &Value, index: usize) -> String {
    first_json_string(
        item,
        &[
            "_id", "id", "item_key", "url", "site", "host", "hostname", "domain", "ip", "name",
            "target",
        ],
    )
    .unwrap_or_else(|| format!("item-{index}"))
}

pub(super) fn result_item_provider_key(item: &Value) -> String {
    first_json_string(item, &["_id", "id", "provider_key"]).unwrap_or_default()
}

pub(super) async fn sync_asset_type(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
    asset_type: &str,
) -> Result<usize, ApiError> {
    let result = sync_asset_type_inner(state, task, asset_type).await;
    if result.is_ok() && matches!(asset_type, "site" | "screenshot") {
        let _ = sync_task_screenshots_impl(state, task).await;
    }
    result
}

pub(super) async fn sync_asset_type_inner(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
    asset_type: &str,
) -> Result<usize, ApiError> {
    let task_id: String = task.get("id");
    let resource_id: String = task.get("resource_id");
    let remote_task_id: String = task.get("remote_task_id");
    if remote_task_id.trim().is_empty() || remote_task_id.starts_with("local-") {
        return Err(ApiError::BadRequest(
            "ASM task has no upstream task ID to synchronize".into(),
        ));
    }
    let started_at = now();
    sqlx::query(
        "INSERT INTO asm_result_sync_states (task_id, asset_type, status, last_error, started_at, updated_at) VALUES (?, ?, 'running', '', ?, ?) ON CONFLICT(task_id, asset_type) DO UPDATE SET status = 'running', last_error = '', started_at = excluded.started_at, updated_at = excluded.updated_at",
    )
    .bind(&task_id)
    .bind(asset_type)
    .bind(&started_at)
    .bind(&started_at)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    let sync_result = async {
        sqlx::query("DELETE FROM asm_result_items WHERE task_id = ? AND asset_type = ?")
            .bind(&task_id)
            .bind(asset_type)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        let page_size = 100_i64;
        let mut page = 1_i64;
        let mut total_inserted = 0_usize;
        loop {
            let upstream = asm_upstream::list_assets(
                state,
                &resource_id,
                &remote_task_id,
                asset_type,
                "",
                page,
                page_size,
            )
            .await?;
            let items = upstream_asset_items(&upstream);
            let item_count = items.len();
            for (offset, item) in items.iter().enumerate() {
                let index = total_inserted + offset;
                let item_key = result_item_key(item, index);
                let provider_key = result_item_provider_key(item);
                let payload_json = item.to_string();
                sqlx::query(
                    "INSERT INTO asm_result_items (task_id, asset_type, item_key, provider_key, payload_json, search_text, sort_order, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(task_id, asset_type, item_key) DO UPDATE SET provider_key = excluded.provider_key, payload_json = excluded.payload_json, search_text = excluded.search_text, sort_order = excluded.sort_order, updated_at = excluded.updated_at",
                )
                .bind(&task_id)
                .bind(asset_type)
                .bind(&item_key)
                .bind(&provider_key)
                .bind(&payload_json)
                .bind(payload_json.to_ascii_lowercase())
                .bind(index as i64)
                .bind(now())
                .execute(state.db.pool())
                .await
                .map_err(DatabaseError::from)?;
            }
            total_inserted += item_count;
            if item_count < page_size as usize || page >= 100 {
                break;
            }
            page += 1;
        }
        Ok::<usize, ApiError>(total_inserted)
    }
    .await;
    match &sync_result {
        Ok(count) => {
            sqlx::query(
                "UPDATE asm_result_sync_states SET status = 'completed', item_count = ?, last_error = '', synced_at = ?, updated_at = ? WHERE task_id = ? AND asset_type = ?",
            )
            .bind(*count as i64)
            .bind(now())
            .bind(now())
            .bind(&task_id)
            .bind(asset_type)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
        Err(error) => {
            sqlx::query(
                "UPDATE asm_result_sync_states SET status = 'failed', last_error = ?, updated_at = ? WHERE task_id = ? AND asset_type = ?",
            )
            .bind(error.to_string())
            .bind(now())
            .bind(&task_id)
            .bind(asset_type)
            .execute(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
        }
    }
    sync_result
}

pub(super) async fn sync_task_result_types(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
    requested: &[String],
) -> Result<HashMap<String, usize>, ApiError> {
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    let result_types = asm_upstream::result_types(provider);
    let types = if requested.is_empty() {
        result_types
            .iter()
            .filter_map(|item| item.get("id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        requested.to_vec()
    };
    let mut counts = HashMap::new();
    for asset_type in types {
        if !asm_upstream::supports_result_type(provider, &asset_type) {
            return Err(ApiError::BadRequest(format!(
                "{provider} does not support result type: {asset_type}"
            )));
        }
        let count = sync_asset_type(state, task, &asset_type).await?;
        counts.insert(asset_type, count);
    }
    sqlx::query("UPDATE asm_tasks SET last_synced_at = ?, updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(now())
        .bind(task.get::<String, _>("id"))
        .execute(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    Ok(counts)
}

pub(super) async fn refresh_task_from_upstream(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
) -> Result<(), ApiError> {
    let id: String = task.get("id");
    let resource_id: String = task.get("resource_id");
    let remote_task_id: String = task.get("remote_task_id");
    if remote_task_id.trim().is_empty() || remote_task_id.starts_with("local-") {
        return Ok(());
    }
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    let upstream = asm_upstream::get_task(state, &resource_id, &remote_task_id).await?;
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
    let name = first_json_string(&item, &["name", "task_name", "title"]).unwrap_or_default();
    let target =
        first_json_string(&item, &["target", "targetName", "domain", "ip"]).unwrap_or_default();
    let last_error =
        first_json_string(&item, &["errorMessage", "error_message", "error"]).unwrap_or_default();
    sqlx::query(
        "UPDATE asm_tasks SET name = CASE WHEN ? = '' THEN name ELSE ? END, target = CASE WHEN ? = '' THEN target ELSE ? END, status = ?, progress = ?, stage = ?, detail_json = ?, last_error = ?, last_synced_at = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&name)
    .bind(&name)
    .bind(&target)
    .bind(&target)
    .bind(&status)
    .bind(progress)
    .bind(&stage)
    .bind(upstream.to_string())
    .bind(&last_error)
    .bind(now())
    .bind(now())
    .bind(&id)
    .execute(state.db.pool())
    .await
    .map_err(DatabaseError::from)?;
    Ok(())
}

pub(super) async fn sync_task_results_impl(
    state: &AppState,
    task: &sqlx::sqlite::SqliteRow,
    only_incomplete: bool,
) -> Result<Value, ApiError> {
    let provider =
        asm_upstream::normalize_provider(&task.get::<String, _>("provider")).unwrap_or("arl");
    let existing = result_sync_view(state, task).await?;
    let completed_types = existing["types"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| item["status"].as_str() == Some("completed"))
                .filter_map(|item| item["asset_type"].as_str())
                .map(str::to_owned)
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    let mut errors = Vec::new();
    for result_type in asm_upstream::result_types(provider) {
        let Some(asset_type) = result_type.get("id").and_then(Value::as_str) else {
            continue;
        };
        if only_incomplete && completed_types.contains(asset_type) {
            continue;
        }
        if let Err(error) = sync_asset_type(state, task, asset_type).await {
            errors.push(format!("{asset_type}: {error}"));
        }
    }
    let view = result_sync_view(state, task).await?;
    if task.get::<i64, _>("auto_ingest") != 0
        && matches!(view["status"].as_str(), Some("completed" | "partial"))
    {
        auto_ingest_task_results(state, task).await;
    }
    if errors.is_empty() {
        Ok(view)
    } else {
        Err(ApiError::BadGateway(format!(
            "ASM 结果同步部分失败: {}",
            errors.join("; ")
        )))
    }
}

pub(super) async fn auto_ingest_task_results(state: &AppState, task: &sqlx::sqlite::SqliteRow) {
    let task_id: String = task.get("id");
    let owner_user_id: String = task.get("owner_user_id");
    let provider: String = task.get("provider");
    let project_id: String = task.get("project_id");
    let conversation_id: String = task.get("conversation_id");
    let mut project_id = project_id;
    if project_id.trim().is_empty()
        && !conversation_id.trim().is_empty()
        && let Ok(Some(conversation)) = state.db.get_conversation(&conversation_id, false).await
        && let Some(value) = conversation.project_id
    {
        project_id = value;
        let _ = sqlx::query("UPDATE asm_tasks SET project_id = ?, updated_at = ? WHERE id = ?")
            .bind(&project_id)
            .bind(now())
            .bind(&task_id)
            .execute(state.db.pool())
            .await;
    }
    let allow_global = if owner_user_id.trim().is_empty() {
        false
    } else {
        matches!(
            state
                .db
                .user_scope(&owner_user_id)
                .await
                .unwrap_or_else(|_| "assigned".into())
                .as_str(),
            "all"
        )
    };
    let _ = import_task_assets_internal(
        state,
        &task_id,
        &project_id,
        &owner_user_id,
        allow_global,
        json!({
            "create_collection": !project_id.trim().is_empty(),
            "_automated": true
        }),
    )
    .await;
    let _ = import_task_vulnerabilities_internal(
        state,
        &task_id,
        &project_id,
        &owner_user_id,
        &conversation_id,
        provider.as_str(),
        json!({ "min_severity": "low", "skip_sync_trigger": true }),
    )
    .await;
}

