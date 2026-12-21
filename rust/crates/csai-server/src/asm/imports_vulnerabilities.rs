use super::*;

pub(super) fn normalized_severity(value: &str, result_type: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "critical" | "crit" | "严重" | "紧急" | "4" | "5" => {
            return "critical".into();
        }
        "high" | "高" | "高危" | "red" | "3" => return "high".into(),
        "medium" | "med" | "moderate" | "中" | "中危" | "orange" | "yellow" | "2" => {
            return "medium".into();
        }
        "low" | "低" | "低危" | "blue" | "1" => return "low".into(),
        "info" | "informational" | "信息" | "提示" | "green" | "0" => {
            return "info".into();
        }
        _ => {}
    }
    if value.contains("crit") || value.contains("严重") {
        return "critical".into();
    }
    if value.contains("high") || value.contains("高") {
        return "high".into();
    }
    if value.contains("med") || value.contains("中") {
        return "medium".into();
    }
    if value.contains("low") || value.contains("低") {
        return "low".into();
    }
    if value.contains("info") || value.contains("信息") {
        return "info".into();
    }
    match result_type {
        "fileleak" | "sensitive" => "medium".into(),
        "takeover" => "high".into(),
        _ => "medium".into(),
    }
}

pub(super) fn severity_rank(value: &str) -> i64 {
    match value.trim().to_ascii_lowercase().as_str() {
        "critical" => 5,
        "high" => 4,
        "medium" => 3,
        "low" => 2,
        "info" => 1,
        _ => 0,
    }
}

pub(super) fn first_text(data: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = data.get(*key) {
            if let Some(text) = value.as_str() {
                let text = text.trim();
                if !text.is_empty() {
                    return text.to_owned();
                }
            } else if let Some(number) = value.as_i64() {
                return number.to_string();
            }
        }
    }
    String::new()
}

pub(super) fn normalize_import_vulnerability_types(
    provider: &str,
    requested: &[String],
    include_exposures: bool,
) -> Vec<String> {
    let source: Vec<String> = if requested.is_empty() {
        let mut values = vec![
            "vulnerability".to_owned(),
            "nuclei_result".to_owned(),
            "takeover".to_owned(),
        ];
        if include_exposures {
            values.push("fileleak".to_owned());
            values.push("sensitive".to_owned());
        }
        values
    } else {
        requested.to_vec()
    };
    let mut seen = HashSet::new();
    let mut output = Vec::new();
    for value in source {
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty()
            || seen.contains(&value)
            || !asm_upstream::supports_result_type(provider, &value)
        {
            continue;
        }
        if matches!(
            value.as_str(),
            "vulnerability" | "nuclei_result" | "takeover" | "fileleak" | "sensitive"
        ) {
            seen.insert(value.clone());
            output.push(value);
        }
    }
    output
}

pub(super) async fn load_existing_vulnerability_fingerprints(
    state: &AppState,
    project_id: &str,
) -> Result<HashSet<String>, ApiError> {
    let mut seen = HashSet::new();
    let mut query = String::from(
        "SELECT COALESCE(fingerprint, '') AS fingerprint, LOWER(TRIM(COALESCE(target, ''))) AS target, LOWER(TRIM(COALESCE(title, ''))) AS title FROM vulnerabilities WHERE manually_archived = 0",
    );
    if !project_id.trim().is_empty() {
        query.push_str(" AND project_id = ?");
    }
    let mut statement = sqlx::query(&query);
    if !project_id.trim().is_empty() {
        statement = statement.bind(project_id.trim());
    }
    let rows = statement
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
    for row in rows {
        let fingerprint: String = row.get("fingerprint");
        let target: String = row.get("target");
        let title: String = row.get("title");
        if !fingerprint.is_empty() {
            seen.insert(fingerprint);
        }
        if !target.is_empty() || !title.is_empty() {
            seen.insert(format!("{target}|{title}"));
        }
    }
    Ok(seen)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn map_asm_row_to_vulnerability(
    task_id: &str,
    task_name: &str,
    task_target: &str,
    provider: &str,
    result_type: &str,
    row: &Value,
    project_id: &str,
    conversation_id: &str,
    task_tag: &str,
) -> Option<Vulnerability> {
    let detail_map: Option<&Value> = if row.get("detail").is_some_and(|value| value.is_object()) {
        row.get("detail")
    } else if let Some(provider_detail) =
        row.get("provider_detail").filter(|value| value.is_object())
    {
        Some(
            provider_detail
                .get("data")
                .filter(|value| value.is_object())
                .unwrap_or(provider_detail),
        )
    } else {
        None
    };
    let detail_text = |keys: &[&str]| -> String {
        detail_map
            .map(|value| first_text(value, keys))
            .unwrap_or_default()
    };
    let mut target = first_text(
        row,
        &[
            "vuln_url",
            "url",
            "target",
            "matched_at",
            "matched",
            "site",
            "domain",
            "host",
            "ip",
        ],
    );
    if target.is_empty() {
        target = detail_text(&["url", "target", "addr", "host"]);
    }
    let mut title = first_text(
        row,
        &[
            "vul_name",
            "vuln_name",
            "template_name",
            "name",
            "title",
            "vulnerability",
            "template_id",
            "plg_name",
        ],
    );
    if title.is_empty() {
        title = detail_text(&["vul_name", "name", "title"]);
    }
    match result_type {
        "takeover" if title.is_empty() => {
            let cname = first_text(row, &["cname", "value", "service"]);
            title = if cname.is_empty() {
                "子域名接管风险".into()
            } else {
                format!("子域名接管风险 ({cname})")
            };
        }
        "fileleak" if title.is_empty() => {
            title = format!(
                "敏感文件/目录泄露: {}",
                truncate_chars(&first_text(row, &["title", "url", "path"]), 80)
            );
        }
        "sensitive" if title.is_empty() => {
            let rule_name = first_text(row, &["name", "sid", "rule", "type", "color"]);
            title = if rule_name.is_empty() {
                "页面/接口敏感信息暴露".into()
            } else {
                format!("页面/接口敏感信息暴露 ({rule_name})")
            };
        }
        _ => {}
    }
    if target.is_empty() && title.is_empty() {
        return None;
    }
    if title.is_empty() {
        title = format!(
            "[{}] {} 风险发现",
            provider_display_name(provider),
            result_type
        );
    }
    if target.is_empty() {
        target = task_target.to_owned();
    }
    let mut raw_severity = first_text(row, &["severity", "level", "risk", "vuln_level", "color"]);
    if raw_severity.is_empty() {
        raw_severity = detail_text(&["severity", "level"]);
    }
    let severity = normalized_severity(&raw_severity, result_type);
    let mut vuln_type = first_text(
        row,
        &[
            "plg_type",
            "vuln_type",
            "type",
            "category",
            "template_id",
            "cve",
            "cwe",
        ],
    );
    if vuln_type.is_empty() {
        vuln_type = match result_type {
            "takeover" => "Subdomain Takeover".into(),
            "fileleak" => "Sensitive File Exposure".into(),
            "sensitive" => "Information Disclosure".into(),
            "nuclei_result" => "Nuclei POC Match".into(),
            _ => "ASM Scanner Finding".into(),
        };
    }
    let task_label = if task_name.trim().is_empty() {
        task_id
    } else {
        task_name.trim()
    };
    let mut description_parts: Vec<String> = Vec::new();
    for value in [
        first_text(row, &["description", "desc", "summary", "info"]),
        detail_text(&["description", "desc"]),
    ] {
        if !value.is_empty() && !description_parts.contains(&value) {
            description_parts.push(value);
        }
    }
    if description_parts.is_empty() {
        description_parts.push(format!(
            "由外部 ASM 平台 {}（任务：{}）检出的 {} 风险记录。",
            provider_display_name(provider),
            task_label,
            vuln_type
        ));
    }
    let request_value = {
        let direct = first_text(row, &["request", "req"]);
        if direct.is_empty() {
            detail_text(&["request", "req", "raw_request"])
        } else {
            direct
        }
    };
    let response_value = {
        let direct = first_text(row, &["response", "resp"]);
        let value = if direct.is_empty() {
            detail_text(&["response", "resp", "raw_response"])
        } else {
            direct
        };
        truncate_chars(&value, 4000)
    };
    let mut evidence_parts = Vec::new();
    for (label, value) in [
        (
            "Template/Plugin",
            first_text(
                row,
                &[
                    "template_id",
                    "plg_name",
                    "plugin",
                    "matcher_name",
                    "matcher",
                ],
            ),
        ),
        (
            "Matched",
            first_text(
                row,
                &["matched_at", "vuln_url", "extract", "extracted_results"],
            ),
        ),
        (
            "Verify/Payload",
            first_text(row, &["verify_data", "payload", "match", "content"]),
        ),
        ("Request", request_value),
        ("Response", response_value),
    ] {
        if !value.trim().is_empty() {
            evidence_parts.push(format!("{label}:\n{}", value.trim()));
        }
    }
    if evidence_parts.is_empty() {
        let raw = serde_json::to_string_pretty(row).unwrap_or_default();
        evidence_parts.push(truncate_chars(&raw, 4000));
    }
    let curl_command = first_text(row, &["curl_command", "curl"]);
    let mut reproduction = format!(
        "1. 访问或针对目标 `{}` 复核 ASM 任务 `{}` ({}) 检出的触发点。\n2. 结合证据中的请求包/匹配特征进行安全无害化验证。",
        target,
        task_label,
        provider_display_name(provider)
    );
    if !curl_command.is_empty() {
        reproduction.push_str(&format!(
            "\n3. 参考复现命令：\n```\n{}\n```",
            truncate_chars(&curl_command, 1500)
        ));
    }
    let mut recommendation =
        first_text(row, &["remediation", "solution", "suggestion", "reference"]);
    if recommendation.is_empty() {
        recommendation = detail_text(&["remediation", "solution", "suggestion"]);
    }
    if recommendation.is_empty() {
        recommendation =
            "结合具体组件版本、访问控制与输入校验修复该安全隐患，修复后在漏洞管理中发起一键复测确认关闭。"
                .into();
    }
    let impact = format!("目标 `{target}` 存在 {title}（等级：{severity}）潜在安全风险。");
    Some(Vulnerability {
        conversation_id: conversation_id.to_owned(),
        project_id: project_id.to_owned(),
        conversation_tag: format!("ASM:{}", provider_display_name(provider)),
        task_tag: task_tag.to_owned(),
        title: truncate_chars(&title, 240),
        description: truncate_chars(&description_parts.join("\n\n"), 4000),
        severity,
        status: "open".into(),
        r#type: truncate_chars(&vuln_type, 120),
        target: truncate_chars(&target, 500),
        preconditions: "外部网络可达（来自 ASM 扫描结果导入，建议结合人工或 Agent 复测确认）"
            .into(),
        reproduction_steps: reproduction,
        evidence: evidence_parts.join("\n\n"),
        impact,
        recommendation: truncate_chars(&recommendation, 2000),
        retest_notes: "修复后可通过漏洞详情抽屉点击「一键复测」验证同一触发路径是否已阻断或修复。"
            .into(),
        ..Vulnerability::default()
    })
}

pub(super) async fn import_task_vulnerabilities_internal(
    state: &AppState,
    task_id: &str,
    project_id: &str,
    owner_user_id: &str,
    conversation_id: &str,
    provider: &str,
    payload: Value,
) -> Result<Value, ApiError> {
    let project_id = project_id.trim();
    let task = sqlx::query(&format!("{TASK_SELECT} WHERE id = ?"))
        .bind(task_id)
        .fetch_optional(state.db.pool())
        .await
        .map_err(DatabaseError::from)?
        .ok_or_else(|| ApiError::NotFound("ASM task not found".into()))?;
    let provider = asm_upstream::normalize_provider(&task.get::<String, _>("provider"))
        .or_else(|| asm_upstream::normalize_provider(provider))
        .unwrap_or("arl");
    let task_target: String = task.get("target");
    let task_name: String = task.get("name");
    let task_options: Value = serde_json::from_str(
        &task
            .try_get::<String, _>("options_json")
            .unwrap_or_default(),
    )
    .unwrap_or_else(|_| json!({}));
    let mut scope_guard = build_import_scope_guard(state, &task, &task_options, project_id).await?;
    if scope_guard.active() {
        for seed_type in ["site", "domain"] {
            if !asm_upstream::supports_result_type(provider, seed_type) {
                continue;
            }
            let rows = sqlx::query(
                "SELECT payload_json FROM asm_result_items WHERE task_id = ? AND asset_type = ? ORDER BY sort_order, item_key",
            )
            .bind(task_id)
            .bind(seed_type)
            .fetch_all(state.db.pool())
            .await
            .map_err(DatabaseError::from)?;
            for row in rows {
                let data: Value = serde_json::from_str(&row.get::<String, _>("payload_json"))
                    .unwrap_or_else(|_| json!({}));
                for candidate in
                    map_asm_row_to_assets(provider, seed_type, &data, project_id, "", "")
                {
                    scope_guard.register_resolved_ip(
                        &candidate.domain,
                        &candidate.host,
                        &candidate.ip,
                    );
                }
            }
        }
    }
    let mut conv_id = conversation_id.trim().to_owned();
    if !conv_id.is_empty() {
        let is_assessment: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM deep_assessment_sessions WHERE conversation_id = ?) AND NOT EXISTS(SELECT 1 FROM batch_tasks WHERE conversation_id = ?)",
        )
        .bind(&conv_id)
        .bind(&conv_id)
        .fetch_one(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        if is_assessment != 0 {
            conv_id.clear();
        }
    }
    let include_exposures = payload
        .get("include_exposures")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let requested = payload
        .get("result_types")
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
    let types = normalize_import_vulnerability_types(provider, &requested, include_exposures);
    if types.is_empty() {
        return Err(ApiError::BadRequest(
            "未指定当前平台支持的可导入风险/漏洞类型".into(),
        ));
    }
    let min_rank = severity_rank(
        payload
            .get("min_severity")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let key_set: HashSet<String> = payload
        .get("item_keys")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut existing = load_existing_vulnerability_fingerprints(state, project_id).await?;
    let skip_sync = payload
        .get("skip_sync_trigger")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let task_tag = format!(
        "ASM:{}:{}",
        provider_display_name(provider),
        if task_name.trim().is_empty() {
            task_id
        } else {
            task_name.trim()
        }
    );
    let mut total_candidates = 0_i64;
    let mut created = 0_i64;
    let mut skipped_duplicate = 0_i64;
    let mut skipped_severity = 0_i64;
    let mut created_ids = Vec::new();
    for result_type in &types {
        if !skip_sync {
            let _ = sync_task_result_types(state, &task, std::slice::from_ref(result_type)).await;
        }
        let rows = sqlx::query(
            "SELECT item_key, provider_key, payload_json FROM asm_result_items WHERE task_id = ? AND asset_type = ? ORDER BY sort_order, item_key",
        )
        .bind(task_id)
        .bind(result_type)
        .fetch_all(state.db.pool())
        .await
        .map_err(DatabaseError::from)?;
        for row in rows {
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
            let Some(mut vuln) = map_asm_row_to_vulnerability(
                task_id,
                &task_name,
                &task_target,
                provider,
                result_type,
                &data,
                project_id,
                &conv_id,
                &task_tag,
            ) else {
                continue;
            };
            if scope_guard.active() && !scope_guard.allows("", &vuln.target, "") {
                continue;
            }
            total_candidates += 1;
            if min_rank > 0 && severity_rank(&vuln.severity) < min_rank {
                skipped_severity += 1;
                continue;
            }
            let fingerprint = crate::business_tools::csai_vulnerability_fingerprint(
                &vuln.r#type,
                &vuln.target,
                &format!("{}\n{}\n{}", vuln.title, vuln.description, vuln.evidence),
                &[],
            );
            let dedup_key = format!(
                "{}|{}",
                vuln.target.trim().to_ascii_lowercase(),
                vuln.title.trim().to_ascii_lowercase()
            );
            if (!fingerprint.is_empty() && existing.contains(&fingerprint))
                || existing.contains(&dedup_key)
            {
                skipped_duplicate += 1;
                continue;
            }
            vuln.fingerprint = fingerprint.clone();
            let created_row = state.db.create_vulnerability(owner_user_id, vuln).await?;
            if !fingerprint.is_empty() {
                existing.insert(fingerprint);
            }
            existing.insert(dedup_key);
            created += 1;
            created_ids.push(created_row.id);
        }
    }
    if created > 0 {
        sqlx::query(
            "UPDATE asm_tasks SET ingested_vulns = ingested_vulns + ?, project_id = CASE WHEN COALESCE(project_id, '') = '' AND ? != '' THEN ? ELSE project_id END, updated_at = ? WHERE id = ?",
        )
        .bind(created)
        .bind(project_id)
        .bind(project_id)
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
        "queried_types": types,
        "total_candidates": total_candidates,
        "created": created,
        "imported": created,
        "skipped_duplicate": skipped_duplicate,
        "skipped_severity": skipped_severity,
        "created_ids": created_ids,
    }))
}

