use super::*;

pub(super) const SENSITIVE_CONFIG_KEYS: &[&str] = &[
    "api_key",
    "secret",
    "password",
    "token",
    "access_token",
    "refresh_token",
    "service_token",
    "webhook_secret",
    "authorization",
    "cookie",
    "credential",
    "credentials",
    "private_key",
    "client_secret",
    "encryption_key",
    "apikey",
    "passwd",
];

pub(super) const CONFIG_UPDATE_ALLOWLIST: &[&str] = &[
    "proxy",
    "agent_runtime",
    "ai",
    "openai",
    "vision",
    "fofa",
    "zoomeye",
    "quake",
    "shodan",
    "mcp",
    "agent",
    "hitl",
    "knowledge",
    "robots",
    "multi_agent",
    "c2",
    "storage",
];

pub(super) fn load_config_document(
    config: &AppConfig,
    path: Option<&std::path::Path>,
) -> serde_yaml::Value {
    if let Some(path) = path {
        match std::fs::read_to_string(path) {
            Ok(content) if !content.trim().is_empty() => {
                match serde_yaml::from_str::<serde_yaml::Value>(&content) {
                    Ok(document) => return document,
                    Err(error) => {
                        // BE-039: 损坏配置不静默兜底覆盖，先备份原文件再告警
                        let backup = format!("{}.invalid-backup", path.display());
                        let _ = std::fs::copy(path, &backup);
                        eprintln!(
                            "WARNING: config file {} failed to parse ({error}); original backed up to {backup}, falling back to defaults",
                            path.display()
                        );
                    }
                }
            }
            Ok(_) => {}
            Err(error) if path.exists() => {
                eprintln!(
                    "WARNING: config file {} unreadable ({error}); falling back to defaults",
                    path.display()
                );
            }
            Err(_) => {}
        }
    }
    serde_yaml::to_value(config).unwrap_or_else(|_| serde_yaml::Value::Mapping(Default::default()))
}

pub(super) fn is_sensitive_config_key(key: &str) -> bool {
    // Header-style names use hyphens (X-Api-Key); normalize so they
    // match the same suffix rules as snake_case config keys.
    let normalized = key.to_ascii_lowercase().replace('-', "_");
    SENSITIVE_CONFIG_KEYS
        .iter()
        .any(|sensitive| normalized == *sensitive || normalized.ends_with(&format!("_{sensitive}")))
}

pub(super) fn is_headers_config_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("headers")
}

pub(super) fn is_masked_secret(value: &str) -> bool {
    value == "***"
        || value == "********"
        || value == "••••"
        || value.starts_with("••••")
        || value == "[REDACTED]"
}

pub(super) fn mask_config_value(value: &mut serde_json::Value) {
    mask_config_value_at(value, &mut Vec::new());
}

fn mask_config_value_at(value: &mut serde_json::Value, path: &mut Vec<String>) {
    // 外部 MCP 的 args/url/env 与列表/详情同级脱敏，避免 config:read
    // 绕过 MCP 接口拿到明文凭据（external_mcp 段不可经此接口回写，
    // 无掩码落盘风险；MCP 接口保存走 refill 回填）。
    let in_external_mcp_server = path.len() == 3
        && path[0] == "external_mcp"
        && path[1] == "servers";
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if in_external_mcp_server {
                    match key.as_str() {
                        "args" => {
                            if let Some(items) = child.as_array() {
                                let args = items
                                    .iter()
                                    .filter_map(|item| item.as_str().map(str::to_owned))
                                    .collect::<Vec<_>>();
                                if args.len() == items.len() {
                                    *child = json!(crate::external_mcp::mask_args(&args));
                                }
                            }
                            continue;
                        }
                        "url" => {
                            if let Some(url) = child.as_str() {
                                *child = json!(crate::external_mcp::mask_url_secrets(url));
                            }
                            continue;
                        }
                        "env" => {
                            if let Some(environment) = child.as_object_mut() {
                                for env_value in environment.values_mut() {
                                    if !env_value.is_null() {
                                        *env_value = json!("***");
                                    }
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                if is_headers_config_key(key) {
                    // Custom channel headers routinely carry credentials
                    // under arbitrary names (X-Api-Key, X-Org-Token, ...),
                    // so every header value is masked as a whole, at the
                    // same level as api_key. Header names stay visible so
                    // the settings UI can show what is configured; saving
                    // the "***" placeholder back preserves the stored
                    // value (see merge_config_value / channel update).
                    if let serde_json::Value::Object(headers) = child {
                        for header_value in headers.values_mut() {
                            if !header_value.is_null() {
                                *header_value = json!("***");
                            }
                        }
                    } else if child.is_string() {
                        *child = json!("***");
                    }
                } else if is_sensitive_config_key(key) {
                    if child.is_string() {
                        *child = json!("***");
                    }
                } else {
                    path.push(key.clone());
                    mask_config_value_at(child, path);
                    path.pop();
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                mask_config_value_at(item, path);
            }
        }
        _ => {}
    }
}

pub(super) fn yaml_to_masked_json(value: &serde_yaml::Value) -> serde_json::Value {
    let mut value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
    mask_config_value(&mut value);
    value
}

/// Remove masked placeholders (`***`) for sensitive keys and header
/// values from a subtree that has no stored counterpart to preserve.
/// Without this, saving a brand-new section copied from the masked
/// GET /api/config view would persist the placeholder as the secret.
fn strip_masked_secrets(
    value: serde_yaml::Value,
    key: Option<&str>,
    under_headers: bool,
) -> Option<serde_yaml::Value> {
    if (under_headers || key.is_some_and(is_sensitive_config_key))
        && value.as_str().is_some_and(is_masked_secret)
    {
        return None;
    }
    match value {
        serde_yaml::Value::Mapping(map) => {
            let child_under_headers = key.is_some_and(is_headers_config_key);
            let mut kept = serde_yaml::Mapping::new();
            for (child_key, child_value) in map {
                if let Some(child_value) =
                    strip_masked_secrets(child_value, child_key.as_str(), child_under_headers)
                {
                    kept.insert(child_key, child_value);
                }
            }
            Some(serde_yaml::Value::Mapping(kept))
        }
        serde_yaml::Value::Sequence(items) => Some(serde_yaml::Value::Sequence(
            items
                .into_iter()
                .filter_map(|item| strip_masked_secrets(item, None, false))
                .collect(),
        )),
        other => Some(other),
    }
}

pub(super) fn merge_config_value(
    target: &mut serde_yaml::Value,
    incoming: serde_yaml::Value,
    key: Option<&str>,
) {
    if key.is_some_and(is_sensitive_config_key) && incoming.as_str().is_some_and(is_masked_secret) {
        return;
    }
    // Saving the masked headers view back must not overwrite the real
    // header values: a "***" entry keeps the stored value for that
    // header name (matched case-insensitively, as HTTP names are).
    if key.is_some_and(is_headers_config_key)
        && let (serde_yaml::Value::Mapping(target), serde_yaml::Value::Mapping(incoming)) =
            (&mut *target, &incoming)
    {
        for (child_key, child_value) in incoming {
            if child_value.as_str().is_some_and(is_masked_secret) {
                // Placeholder: keep the stored value when there is one;
                // with none behind it, drop the entry instead of
                // persisting "***" as the header value.
                continue;
            }
            // Replace any differently-cased stored entry so the map
            // never holds two spellings of the same header.
            if let Some(name) = child_key.as_str() {
                let stale: Vec<serde_yaml::Value> = target
                    .keys()
                    .filter(|existing| {
                        existing
                            .as_str()
                            .is_some_and(|existing| existing.eq_ignore_ascii_case(name))
                    })
                    .cloned()
                    .collect();
                for stale_key in stale {
                    target.remove(&stale_key);
                }
            }
            target.insert(child_key.clone(), child_value.clone());
        }
        return;
    }
    match (target, incoming) {
        (serde_yaml::Value::Mapping(target), serde_yaml::Value::Mapping(incoming)) => {
            for (child_key, child_value) in incoming {
                let child_name = child_key.as_str();
                if let Some(existing) = target.get_mut(&child_key) {
                    merge_config_value(existing, child_value, child_name);
                } else if let Some(child_value) =
                    strip_masked_secrets(child_value, child_name, false)
                {
                    target.insert(child_key, child_value);
                }
            }
        }
        (target, incoming) => {
            if let Some(incoming) = strip_masked_secrets(incoming, key, false) {
                *target = incoming;
            }
        }
    }
}

pub(super) fn slug_ai_channel_id(raw: &str) -> String {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    let mut slug = String::with_capacity(normalized.len());
    let mut last_dash = false;
    for character in normalized.chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    slug.trim_matches('-').to_owned()
}

pub(super) fn normalize_ai_channel_id(raw: &str) -> String {
    let slug = slug_ai_channel_id(raw);
    if slug.is_empty() {
        "default".into()
    } else {
        slug
    }
}

pub(super) fn is_valid_ai_channel_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(super) fn ensure_ai_default_channel(
    ai: &mut serde_yaml::Mapping,
    openai: Option<&serde_yaml::Value>,
) {
    let default_id = normalize_ai_channel_id(
        ai.get("default_channel")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default(),
    );
    ai.insert(
        serde_yaml::Value::String("default_channel".into()),
        serde_yaml::Value::String(default_id.clone()),
    );
    if !ai
        .get("channels")
        .is_some_and(serde_yaml::Value::is_mapping)
    {
        ai.insert(
            serde_yaml::Value::String("channels".into()),
            serde_yaml::Value::Mapping(Default::default()),
        );
    }
    let channels = ai
        .get_mut("channels")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .expect("channels mapping inserted above");
    if channels.contains_key(default_id.as_str()) {
        return;
    }
    let mut channel = serde_yaml::Mapping::new();
    channel.insert(
        serde_yaml::Value::String("name".into()),
        serde_yaml::Value::String("Default".into()),
    );
    if let Some(openai) = openai.and_then(serde_yaml::Value::as_mapping) {
        for key in [
            "provider",
            "api_key",
            "base_url",
            "model",
            "context_window",
            "max_completion_tokens",
            "headers",
        ] {
            if let Some(value) = openai.get(key) {
                channel.insert(serde_yaml::Value::String(key.into()), value.clone());
            }
        }
    }
    channels.insert(
        serde_yaml::Value::String(default_id),
        serde_yaml::Value::Mapping(channel),
    );
}

pub(super) fn yaml_channel_name(channel: &serde_yaml::Value) -> Option<&str> {
    channel
        .as_mapping()
        .and_then(|mapping| mapping.get("name"))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub(super) fn ai_channel_in_use(
    channel_id: &str,
    channels: &serde_yaml::Mapping,
    references: &[String],
) -> bool {
    let normalized_id = normalize_ai_channel_id(channel_id);
    let channel_name = channels
        .get(channel_id)
        .and_then(yaml_channel_name)
        .map(str::to_ascii_lowercase);
    references.iter().any(|reference| {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.eq_ignore_ascii_case(channel_id)
            || normalize_ai_channel_id(trimmed) == normalized_id
        {
            return true;
        }
        channel_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(trimmed))
    })
}

fn is_valid_header_name(name: &str) -> bool {
    // RFC 9110 token characters.
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Validate and store the channel's custom headers. The submitted map
/// replaces the stored one (so a header can be removed by omitting it),
/// except that a masked "***" value resolves to the stored value for
/// that header name — GET /api/config masks every header value, and
/// saving that view back must round-trip without losing secrets.
fn apply_ai_channel_headers(
    channel: &mut serde_yaml::Mapping,
    raw: &Value,
    creating: bool,
) -> Result<(), ApiError> {
    if raw.is_null() {
        channel.insert(
            serde_yaml::Value::String("headers".into()),
            serde_yaml::Value::Mapping(Default::default()),
        );
        return Ok(());
    }
    let Some(object) = raw.as_object() else {
        return Err(ApiError::BadRequest(
            "headers 必须是 JSON 对象（请求头名到字符串值）".into(),
        ));
    };
    if object.len() > 64 {
        return Err(ApiError::BadRequest("headers 最多 64 个请求头".into()));
    }
    let stored: Vec<(String, String)> = channel
        .get("headers")
        .and_then(serde_yaml::Value::as_mapping)
        .map(|headers| {
            headers
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str()?.to_owned(), value.as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut headers = serde_yaml::Mapping::new();
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in object {
        let name = name.trim();
        if !is_valid_header_name(name) {
            return Err(ApiError::BadRequest(format!(
                "headers 包含无效的请求头名: {name}"
            )));
        }
        if seen
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(name))
        {
            return Err(ApiError::BadRequest(format!(
                "headers 包含重复的请求头名: {name}"
            )));
        }
        seen.push(name.to_owned());
        let Some(value) = value.as_str() else {
            return Err(ApiError::BadRequest(format!("headers.{name} 必须是字符串")));
        };
        let value = value.trim();
        if value.len() > 8192
            || value
                .chars()
                .any(|character| character.is_control() && character != '\t')
        {
            return Err(ApiError::BadRequest(format!(
                "headers.{name} 包含控制字符或过长"
            )));
        }
        if value.is_empty() {
            // Documented: empty header values are ignored.
            continue;
        }
        let resolved = if is_masked_secret(value) {
            if creating {
                return Err(ApiError::BadRequest(
                    "新建通道不能使用掩码请求头值，请填写真实值".into(),
                ));
            }
            let Some((_, stored_value)) = stored
                .iter()
                .find(|(stored_name, _)| stored_name.eq_ignore_ascii_case(name))
            else {
                return Err(ApiError::BadRequest(format!(
                    "headers.{name} 是掩码占位符，但没有已保存的值可沿用，请填写真实值"
                )));
            };
            stored_value.clone()
        } else {
            value.to_owned()
        };
        headers.insert(
            serde_yaml::Value::String(name.to_owned()),
            serde_yaml::Value::String(resolved),
        );
    }
    channel.insert(
        serde_yaml::Value::String("headers".into()),
        serde_yaml::Value::Mapping(headers),
    );
    Ok(())
}

/// Validate and merge the channel's reasoning settings. Partial
/// updates merge into the stored mapping; unknown keys are rejected
/// instead of silently dropped. Enum values mirror
/// `apply_reasoning_settings` in the runtime so a saved channel can
/// never fail later at chat time for a value accepted here.
fn apply_ai_channel_reasoning(
    channel: &mut serde_yaml::Mapping,
    raw: &Value,
) -> Result<(), ApiError> {
    if raw.is_null() {
        channel.remove("reasoning");
        return Ok(());
    }
    let Some(object) = raw.as_object() else {
        return Err(ApiError::BadRequest("reasoning 必须是 JSON 对象".into()));
    };
    let mut reasoning = channel
        .get("reasoning")
        .and_then(serde_yaml::Value::as_mapping)
        .cloned()
        .unwrap_or_default();
    for (key, value) in object {
        match key.as_str() {
            "mode" | "effort" | "profile" => {
                let Some(value) = value.as_str() else {
                    return Err(ApiError::BadRequest(format!(
                        "reasoning.{key} 必须是字符串"
                    )));
                };
                let normalized = value.trim().to_ascii_lowercase();
                let allowed: &[&str] = match key.as_str() {
                    "mode" => &["", "auto", "on", "off"],
                    "effort" => &[
                        "", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
                    ],
                    _ => &[
                        "",
                        "auto",
                        "openai",
                        "deepseek_compat",
                        "openai_compat",
                        "qwen_compat",
                        "qwen_chat_template",
                        "chat_template",
                        "zai_compat",
                        "openrouter",
                        "together",
                        "string_thinking",
                        "output_config_effort",
                    ],
                };
                if !allowed.contains(&normalized.as_str()) {
                    return Err(ApiError::BadRequest(format!(
                        "reasoning.{key} 不支持的值: {normalized}"
                    )));
                }
                reasoning.insert(
                    serde_yaml::Value::String(key.clone()),
                    serde_yaml::Value::String(normalized),
                );
            }
            "allow_client_reasoning" => {
                let Some(value) = value.as_bool() else {
                    return Err(ApiError::BadRequest(
                        "reasoning.allow_client_reasoning 必须是布尔值".into(),
                    ));
                };
                reasoning.insert(
                    serde_yaml::Value::String(key.clone()),
                    serde_yaml::Value::Bool(value),
                );
            }
            "extra_request_fields" => {
                if !value.is_object() {
                    return Err(ApiError::BadRequest(
                        "reasoning.extra_request_fields 必须是 JSON 对象".into(),
                    ));
                }
                let converted = serde_yaml::to_value(value).map_err(|error| {
                    ApiError::BadRequest(format!("reasoning.extra_request_fields 无效: {error}"))
                })?;
                // Merge so masked sensitive values from the GET view
                // preserve the stored ones instead of overwriting them;
                // an explicit empty object clears the fields.
                let existing = if value.as_object().is_some_and(|object| object.is_empty()) {
                    converted
                } else {
                    let mut existing = reasoning
                        .get("extra_request_fields")
                        .cloned()
                        .unwrap_or_else(|| serde_yaml::Value::Mapping(Default::default()));
                    merge_config_value(&mut existing, converted, Some("extra_request_fields"));
                    existing
                };
                reasoning.insert(serde_yaml::Value::String(key.clone()), existing);
            }
            other => {
                return Err(ApiError::BadRequest(format!(
                    "reasoning 不支持的字段: {other}"
                )));
            }
        }
    }
    channel.insert(
        serde_yaml::Value::String("reasoning".into()),
        serde_yaml::Value::Mapping(reasoning),
    );
    Ok(())
}

pub(super) fn apply_ai_channel_fields(
    channel: &mut serde_yaml::Mapping,
    fields: &serde_json::Map<String, Value>,
    creating: bool,
) -> Result<(), ApiError> {
    let previous = ["model", "base_url", "provider"].map(|key| {
        channel
            .get(key)
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    });
    for key in [
        "name",
        "provider",
        "base_url",
        "api_key",
        "model",
        "context_profile",
    ] {
        let Some(raw) = fields.get(key) else {
            continue;
        };
        let Some(value) = raw.as_str() else {
            return Err(ApiError::BadRequest(format!("{key} 必须是字符串")));
        };
        let value = value.trim();
        if key == "api_key" && is_masked_secret(value) {
            if creating {
                return Err(ApiError::BadRequest("新建通道不能使用掩码密钥".into()));
            }
            continue;
        }
        if key == "context_profile"
            && !value.is_empty()
            && !["auto", "local_auto", "local", "economy", "custom"]
                .iter()
                .any(|profile| value.eq_ignore_ascii_case(profile))
        {
            return Err(ApiError::BadRequest(
                "context_profile 只支持 auto、economy、custom、local 或 local_auto".into(),
            ));
        }
        channel.insert(
            serde_yaml::Value::String(key.into()),
            serde_yaml::Value::String(value.to_owned()),
        );
    }

    if let Some(raw) = fields.get("image_input") {
        let Some(value) = raw.as_str() else {
            return Err(ApiError::BadRequest("image_input 必须是字符串".into()));
        };
        let normalized = match value.trim() {
            "" | "auto" => "",
            "enabled" | "disabled" => value.trim(),
            _ => {
                return Err(ApiError::BadRequest(
                    "图片输入模式仅支持 auto、enabled 或 disabled".into(),
                ));
            }
        };
        channel.insert(
            serde_yaml::Value::String("image_input".into()),
            serde_yaml::Value::String(normalized.into()),
        );
    } else {
        let changed = ["model", "base_url", "provider"]
            .iter()
            .zip(previous)
            .any(|(key, old)| {
                fields
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|new| new != old)
            });
        if changed {
            channel.remove("image_input");
        }
    }

    for key in [
        "context_window",
        "max_total_tokens",
        "max_completion_tokens",
    ] {
        let Some(raw) = fields.get(key) else {
            continue;
        };
        let Some(value) = raw
            .as_i64()
            .or_else(|| raw.as_u64().and_then(|value| i64::try_from(value).ok()))
        else {
            return Err(ApiError::BadRequest(format!("{key} 必须是非负整数")));
        };
        if value < 0 {
            return Err(ApiError::BadRequest(format!("{key} 不能为负数")));
        }
        channel.insert(
            serde_yaml::Value::String(key.into()),
            serde_yaml::Value::Number(serde_yaml::Number::from(value)),
        );
    }

    if let Some(raw) = fields.get("headers") {
        apply_ai_channel_headers(channel, raw, creating)?;
    }
    if let Some(raw) = fields.get("reasoning") {
        apply_ai_channel_reasoning(channel, raw)?;
    }
    Ok(())
}

pub(super) fn apply_ai_channel_update(
    document: &mut serde_yaml::Value,
    payload: &Value,
) -> Result<(), ApiError> {
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("ai_channel 必须是 JSON 对象".into()))?;
    // Reject unknown fields explicitly: silently dropping a submitted
    // field (as headers/reasoning once were) looks like a successful
    // save while losing the user's configuration.
    const AI_CHANNEL_FIELDS: &[&str] = &[
        "channel_id",
        "create",
        "delete",
        "make_default",
        "name",
        "provider",
        "base_url",
        "api_key",
        "model",
        "context_profile",
        "image_input",
        "context_window",
        "max_total_tokens",
        "max_completion_tokens",
        "headers",
        "reasoning",
    ];
    let unknown: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !AI_CHANNEL_FIELDS.contains(key))
        .collect();
    if !unknown.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "ai_channel 不支持的字段: {}",
            unknown.join(", ")
        )));
    }
    let create = object
        .get("create")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delete = object
        .get("delete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let make_default = object
        .get("make_default")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let channel_id = object
        .get("channel_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let openai = document.get("openai").cloned();
    let failover_references = [
        document
            .get("multi_agent")
            .and_then(|value| value.get("runtime"))
            .and_then(|value| value.get("model_failover_channels")),
        document
            .get("multi_agent")
            .and_then(|value| value.get("model_failover_channels")),
    ]
    .into_iter()
    .flatten()
    .filter_map(serde_yaml::Value::as_sequence)
    .flatten()
    .filter_map(serde_yaml::Value::as_str)
    .map(str::to_owned)
    .collect::<Vec<_>>();
    let vision_channel_id = document
        .get("vision")
        .and_then(|value| value.get("channel_id"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();

    let root = document
        .as_mapping_mut()
        .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
    let ai_value = root
        .entry(serde_yaml::Value::String("ai".into()))
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    if !ai_value.is_mapping() {
        *ai_value = serde_yaml::Value::Mapping(Default::default());
    }
    let ai = ai_value.as_mapping_mut().expect("ai mapping checked above");
    if !ai
        .get("channels")
        .is_some_and(serde_yaml::Value::is_mapping)
    {
        ai.insert(
            serde_yaml::Value::String("channels".into()),
            serde_yaml::Value::Mapping(Default::default()),
        );
    }

    if delete {
        let has_edits = object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "channel_id" | "delete" | "create" | "make_default"
            )
        });
        if create || make_default || has_edits {
            return Err(ApiError::BadRequest(
                "删除通道不能与新建、编辑或设为默认同时提交".into(),
            ));
        }
        let channels = ai
            .get("channels")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("channels mapping ensured above");
        if channel_id.is_empty() || !channels.contains_key(channel_id.as_str()) {
            return Err(ApiError::BadRequest(
                "通道已不存在，请刷新配置后重试".into(),
            ));
        }
        if channels.len() <= 1 {
            return Err(ApiError::BadRequest("至少需要保留一个模型通道".into()));
        }
        let default_id = ai
            .get("default_channel")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default();
        if normalize_ai_channel_id(&channel_id) == normalize_ai_channel_id(default_id) {
            return Err(ApiError::BadRequest(
                "请先将其他通道设为默认，再删除此通道".into(),
            ));
        }
        if ai_channel_in_use(&channel_id, channels, &failover_references) {
            return Err(ApiError::BadRequest(
                "此通道已用于模型故障切换，请先将它从 model_failover_channels 中移除".into(),
            ));
        }
        if !vision_channel_id.is_empty()
            && normalize_ai_channel_id(&vision_channel_id) == normalize_ai_channel_id(&channel_id)
        {
            return Err(ApiError::BadRequest(
                "此通道已用于视觉分析，请先在视觉分析中切换其他通道".into(),
            ));
        }
        let channels = ai
            .get_mut("channels")
            .and_then(serde_yaml::Value::as_mapping_mut)
            .expect("channels mapping ensured above");
        channels.remove(channel_id.as_str());
        return Ok(());
    }

    if create {
        if !is_valid_ai_channel_id(&channel_id) {
            return Err(ApiError::BadRequest(
                "通道 ID 仅支持小写字母、数字和分隔用的单个连字符".into(),
            ));
        }
        if !object
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| !model.trim().is_empty())
        {
            return Err(ApiError::BadRequest("请填写模型名称".into()));
        }
        ensure_ai_default_channel(ai, openai.as_ref());
        let channels = ai
            .get("channels")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("channels mapping ensured above");
        if channels.keys().any(|key| {
            key.as_str()
                .is_some_and(|existing| normalize_ai_channel_id(existing) == channel_id)
        }) {
            return Err(ApiError::BadRequest(format!("通道 ID {channel_id} 已存在")));
        }
        let mut channel = serde_yaml::Mapping::new();
        apply_ai_channel_fields(&mut channel, object, true)?;
        let channels = ai
            .get_mut("channels")
            .and_then(serde_yaml::Value::as_mapping_mut)
            .expect("channels mapping ensured above");
        channels.insert(
            serde_yaml::Value::String(channel_id.clone()),
            serde_yaml::Value::Mapping(channel),
        );
        if make_default {
            ai.insert(
                serde_yaml::Value::String("default_channel".into()),
                serde_yaml::Value::String(channel_id),
            );
        }
        return Ok(());
    }

    let target_id = if channel_id.is_empty() {
        let channels = ai
            .get("channels")
            .and_then(serde_yaml::Value::as_mapping)
            .expect("channels mapping ensured above");
        if !channels.is_empty() {
            return Err(ApiError::BadRequest(
                "通道已不存在，请刷新配置后重试".into(),
            ));
        }
        ensure_ai_default_channel(ai, openai.as_ref());
        ai.get("default_channel")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or("default")
            .to_owned()
    } else {
        channel_id
    };
    let channels = ai
        .get("channels")
        .and_then(serde_yaml::Value::as_mapping)
        .expect("channels mapping ensured above");
    if !channels.contains_key(target_id.as_str()) {
        return Err(ApiError::BadRequest(
            "通道已不存在，请刷新配置后重试".into(),
        ));
    }
    let channel = ai
        .get_mut("channels")
        .and_then(serde_yaml::Value::as_mapping_mut)
        .and_then(|channels| channels.get_mut(target_id.as_str()))
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or_else(|| ApiError::BadRequest("通道配置格式无效，请刷新配置后重试".into()))?;
    apply_ai_channel_fields(channel, object, false)?;
    if make_default {
        ai.insert(
            serde_yaml::Value::String("default_channel".into()),
            serde_yaml::Value::String(target_id),
        );
    }
    Ok(())
}

/// Trial-parse the document exactly as startup does
/// (`AppConfig::load`). A document that fails here would be written
/// successfully today and then crash the next restart with a parse
/// error, so every save path rejects it before anything is persisted.
/// Sections AppConfig does not model (multi_agent, proxy, ...) stay
/// free-form, matching startup behaviour.
pub(crate) fn validate_config_document(document: &serde_yaml::Value) -> Result<(), ApiError> {
    if !document.is_mapping() {
        return Err(ApiError::BadRequest(
            "配置文件根节点不是映射，未保存".into(),
        ));
    }
    serde_yaml::from_value::<AppConfig>(document.clone()).map_err(|error| {
        ApiError::BadRequest(format!(
            "配置类型校验失败，未保存（重启将无法解析）: {error}"
        ))
    })?;
    Ok(())
}

pub(crate) fn persist_config_document(
    state: &AppState,
    document: &serde_yaml::Value,
) -> Result<(), ApiError> {
    validate_config_document(document)?;
    let serialized = serde_yaml::to_string(document).map_err(|error| {
        ApiError::Internal(format!("failed to serialize configuration: {error}"))
    })?;
    let Some(path) = state.config_path.as_deref() else {
        return Ok(());
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            ApiError::Internal(format!("failed to create config directory: {error}"))
        })?;
    }
    if path.exists() {
        std::fs::copy(path, format!("{}.backup", path.display())).map_err(|error| {
            ApiError::Internal(format!("failed to back up configuration: {error}"))
        })?;
    }
    crate::atomic_fs::write_atomic(path, serialized.as_bytes(), true)
        .map_err(|error| ApiError::Internal(format!("failed to write configuration: {error}")))
}

pub(super) async fn get_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let include_tools = !matches!(
        query
            .get("include_tools")
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("0" | "false" | "no")
    );
    let mut payload = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        yaml_to_masked_json(&document)
    };
    if include_tools {
        let mut tools = state
            .runtime
            .tool_specs()
            .iter()
            .map(|tool| {
                let enabled = state.runtime.internal_tool_enabled(&tool.name);
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "enabled": enabled,
                    "is_external": false,
                })
            })
            .collect::<Vec<_>>();
        for (server, tool) in state.runtime.external_tool_entries().await {
            let enabled = state.runtime.external_tool_enabled(&server, &tool.name);
            tools.push(json!({
                "name": tool.name,
                "description": tool.description,
                "enabled": enabled,
                "is_external": true,
                "external_mcp": server,
            }));
        }
        payload["tools"] = json!(tools);
    }
    Ok(Json(payload))
}

pub(super) fn hitl_audit_backend(value: &str) -> Result<&'static str, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "openai" => Ok("openai"),
        "typesafe" | "jev" | "type-safe" | "typesafe-ai" => Ok("typesafe"),
        other => Err(ApiError::BadRequest(format!(
            "unsupported audit backend: {other}"
        ))),
    }
}

pub(super) fn hitl_audit_provider(value: &str) -> Result<&'static str, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" => Ok(""),
        "openai" | "openai_compatible" => Ok("openai_compatible"),
        "claude" | "anthropic" => Ok("claude"),
        other => Err(ApiError::BadRequest(format!(
            "unsupported audit model provider: {other}"
        ))),
    }
}

pub(super) fn ensure_yaml_mapping(value: &mut serde_yaml::Value) -> &mut serde_yaml::Mapping {
    if !value.is_mapping() {
        *value = serde_yaml::Value::Mapping(Default::default());
    }
    value
        .as_mapping_mut()
        .expect("value was normalized to a mapping")
}

pub(super) fn yaml_mapping_child<'a>(
    parent: &'a mut serde_yaml::Mapping,
    key: &str,
) -> &'a mut serde_yaml::Value {
    let key_value = serde_yaml::Value::String(key.to_owned());
    let value = parent
        .entry(key_value)
        .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()));
    if !value.is_mapping() {
        *value = serde_yaml::Value::Mapping(Default::default());
    }
    value
}

pub(super) fn apply_hitl_audit_model_update(
    document: &mut serde_yaml::Value,
    value: &serde_yaml::Value,
) -> Result<(), ApiError> {
    let incoming = value
        .as_mapping()
        .ok_or_else(|| ApiError::BadRequest("hitl_audit_model must be an object".into()))?;
    let root = ensure_yaml_mapping(document);
    let hitl = ensure_yaml_mapping(yaml_mapping_child(root, "hitl"));

    let mut effective_backend = hitl
        .get("audit_backend")
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("openai")
        .to_ascii_lowercase();
    if let Some(value) = incoming.get("audit_backend") {
        let raw = value.as_str().ok_or_else(|| {
            ApiError::BadRequest("hitl_audit_model.audit_backend must be a string".into())
        })?;
        effective_backend = hitl_audit_backend(raw)?.to_owned();
        hitl.insert(
            serde_yaml::Value::String("audit_backend".into()),
            serde_yaml::Value::String(effective_backend.clone()),
        );
    } else {
        effective_backend = hitl_audit_backend(&effective_backend)?.to_owned();
    }

    let audit_model = ensure_yaml_mapping(yaml_mapping_child(hitl, "audit_model"));
    if let Some(value) = incoming.get("provider") {
        let raw = value.as_str().ok_or_else(|| {
            ApiError::BadRequest("hitl_audit_model.provider must be a string".into())
        })?;
        audit_model.insert(
            serde_yaml::Value::String("provider".into()),
            serde_yaml::Value::String(hitl_audit_provider(raw)?.into()),
        );
    }
    if let Some(value) = incoming.get("base_url") {
        let raw = value.as_str().ok_or_else(|| {
            ApiError::BadRequest("hitl_audit_model.base_url must be a string".into())
        })?;
        let raw = raw.trim();
        if !raw.is_empty() {
            let parsed = reqwest::Url::parse(raw).map_err(|_| {
                ApiError::BadRequest("audit model base URL must be a complete http(s) URL".into())
            })?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                return Err(ApiError::BadRequest(
                    "audit model base URL must be a complete http(s) URL".into(),
                ));
            }
        }
        audit_model.insert(
            serde_yaml::Value::String("base_url".into()),
            serde_yaml::Value::String(raw.to_owned()),
        );
    }
    if let Some(value) = incoming.get("api_key") {
        let raw = value.as_str().ok_or_else(|| {
            ApiError::BadRequest("hitl_audit_model.api_key must be a string".into())
        })?;
        let raw = raw.trim();
        if !is_masked_secret(raw) {
            audit_model.insert(
                serde_yaml::Value::String("api_key".into()),
                serde_yaml::Value::String(raw.to_owned()),
            );
        }
    }
    if let Some(value) = incoming.get("model") {
        let raw = value
            .as_str()
            .ok_or_else(|| ApiError::BadRequest("hitl_audit_model.model must be a string".into()))?
            .trim();
        audit_model.insert(
            serde_yaml::Value::String("model".into()),
            serde_yaml::Value::String(raw.to_owned()),
        );
    }

    if effective_backend == "typesafe" {
        let key = audit_model
            .get("api_key")
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or_default()
            .trim();
        if key.is_empty() {
            return Err(ApiError::BadRequest(
                "TypeSafe API Key cannot be empty".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn update_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:write")?;
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("configuration must be a JSON object".into()))?;
    let incoming = serde_yaml::to_value(&payload)
        .map_err(|error| ApiError::BadRequest(format!("invalid configuration: {error}")))?;
    let serde_yaml::Value::Mapping(incoming_map) = incoming else {
        return Err(ApiError::BadRequest(
            "configuration must be a JSON object".into(),
        ));
    };
    if object.contains_key("ai_channel")
        && (object.contains_key("ai") || object.contains_key("openai"))
    {
        return Err(ApiError::BadRequest(
            "ai_channel 不能与 ai 或 openai 同时更新".into(),
        ));
    }
    if object.contains_key("hitl_audit_model") && object.contains_key("hitl") {
        return Err(ApiError::BadRequest(
            "hitl_audit_model cannot be updated together with hitl".into(),
        ));
    }
    // BE-039: 非白名单段显式报错，不静默忽略假成功
    let unknown: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|name| {
            !matches!(*name, "ai_channel" | "hitl_audit_model" | "tools")
                && !CONFIG_UPDATE_ALLOWLIST.contains(name)
        })
        .collect();
    if !unknown.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "不支持通过此接口更新的配置段: {}",
            unknown.join(", ")
        )));
    }
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let mut updated = document.clone();
    if !updated.is_mapping() {
        updated = serde_yaml::Value::Mapping(Default::default());
    }
    for (key, value) in incoming_map {
        let Some(name) = key.as_str() else {
            continue;
        };
        if name == "ai_channel" {
            let payload = serde_json::to_value(value).map_err(|error| {
                ApiError::BadRequest(format!("invalid ai_channel update: {error}"))
            })?;
            apply_ai_channel_update(&mut updated, &payload)?;
            continue;
        }
        if name == "hitl_audit_model" {
            apply_hitl_audit_model_update(&mut updated, &value)?;
            continue;
        }
        if name == "tools" {
            let updates = serde_json::to_value(&value)
                .map_err(|error| ApiError::BadRequest(format!("invalid tools update: {error}")))?
                .as_array()
                .cloned()
                .ok_or_else(|| ApiError::BadRequest("tools must be an array".into()))?;
            crate::tool_settings::apply_tool_updates(&mut updated, &updates)
                .map_err(ApiError::BadRequest)?;
            continue;
        }
        if !CONFIG_UPDATE_ALLOWLIST.contains(&name) {
            continue;
        }
        let target = updated
            .as_mapping_mut()
            .ok_or_else(|| ApiError::Internal("configuration document is invalid".into()))?;
        if let Some(existing) = target.get_mut(&key) {
            merge_config_value(existing, value, Some(name));
        } else if let Some(value) = strip_masked_secrets(value, Some(name), false) {
            target.insert(key, value);
        }
    }
    persist_config_document(&state, &updated)?;
    *document = updated;
    let response = yaml_to_masked_json(&document);
    drop(document);
    Ok(Json(json!({
        "success": true,
        "restart_required": true,
        "config": response,
        "updated_sections": object.keys().filter(|key| matches!(key.as_str(), "ai_channel" | "hitl_audit_model" | "tools") || CONFIG_UPDATE_ALLOWLIST.contains(&key.as_str())).collect::<Vec<_>>(),
    })))
}

pub(super) async fn apply_config(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:write")?;
    // BE-039: 真正从磁盘重读并校验后替换内存文档，不再无操作报成功
    let Some(path) = state.config_path.as_deref() else {
        return Err(ApiError::Conflict(
            "未配置配置文件路径，无法应用（仅内存配置）".into(),
        ));
    };
    let content = std::fs::read_to_string(path)
        .map_err(|error| ApiError::Internal(format!("failed to read configuration: {error}")))?;
    let parsed: serde_yaml::Value = serde_yaml::from_str(&content)
        .map_err(|error| ApiError::BadRequest(format!("配置文件解析失败，未应用: {error}")))?;
    if !parsed.is_mapping() {
        return Err(ApiError::BadRequest(
            "配置文件根节点不是映射，未应用".into(),
        ));
    }
    // Same trial parse as startup: a hand-edited file with a type
    // error must not replace the live document (and crash restart).
    validate_config_document(&parsed).map_err(|error| match error {
        ApiError::BadRequest(message) => ApiError::BadRequest(message.replace("未保存", "未应用")),
        other => other,
    })?;
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    *document = parsed;
    Ok(Json(json!({
        "success": true,
        "applied": true,
        "restart_required": true,
        "config": yaml_to_masked_json(&document),
    })))
}

pub(super) async fn config_tools(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("config:read") && !authenticated.0.has_permission("mcp:read")
    {
        return Err(ApiError::Forbidden(
            "missing permission: mcp:read or config:read".into(),
        ));
    }
    let page = normalize_page(
        query
            .get("page")
            .and_then(|value| value.trim().parse::<i64>().ok()),
    ) as usize;
    let page_size = normalize_limit(
        query
            .get("page_size")
            .and_then(|value| value.trim().parse::<i64>().ok()),
        20,
        100,
    ) as usize;
    let search = query
        .get("search")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let enabled_filter = match query
        .get("tool_filter")
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("on" | "1" | "true" | "enabled") => Some(true),
        Some("off" | "0" | "false" | "disabled") => Some(false),
        _ => match query.get("enabled").map(String::as_str) {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        },
    };
    let include_external = !matches!(
        query
            .get("include_external")
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("0" | "false" | "no")
    );
    let external_filter = query
        .get("external_mcp")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let role_name = query
        .get("role")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value != "默认");
    let role_allowlist = role_name
        .as_deref()
        .map(|role| state.runtime.role_tool_allowlist(role))
        .transpose()?
        .flatten();

    #[derive(Clone)]
    struct ToolEntry {
        name: String,
        description: String,
        enabled: bool,
        is_external: bool,
        external_mcp: Option<String>,
        role_enabled: Option<bool>,
    }

    let mut entries = Vec::new();
    for tool in state.runtime.tool_specs() {
        let enabled = state.runtime.internal_tool_enabled(&tool.name);
        entries.push(ToolEntry {
            name: tool.name.clone(),
            description: tool.description.clone(),
            enabled,
            is_external: false,
            external_mcp: None,
            role_enabled: role_name.as_ref().map(|_| {
                role_allowlist
                    .as_ref()
                    .map(|allowed| allowed.contains(&tool.name) && enabled)
                    .unwrap_or(enabled)
            }),
        });
    }
    if include_external {
        for (server, tool) in state.runtime.external_tool_entries().await {
            let enabled = state.runtime.external_tool_enabled(&server, &tool.name);
            entries.push(ToolEntry {
                name: tool.name.clone(),
                description: tool.description,
                enabled,
                is_external: true,
                external_mcp: Some(server.clone()),
                role_enabled: role_name.as_ref().map(|_| {
                    let key = format!("{server}::{}", tool.name);
                    role_allowlist
                        .as_ref()
                        .map(|allowed| allowed.contains(&key) && enabled)
                        .unwrap_or(enabled)
                }),
            });
        }
    }

    entries.retain(|entry| {
        if let Some(external) = external_filter.as_deref()
            && (!entry.is_external || entry.external_mcp.as_deref() != Some(external))
        {
            return false;
        }
        if let Some(enabled) = enabled_filter
            && entry.enabled != enabled
        {
            return false;
        }
        search.is_empty()
            || entry.name.to_ascii_lowercase().contains(&search)
            || entry.description.to_ascii_lowercase().contains(&search)
    });
    entries.sort_by(|left, right| {
        let left_key = match &left.external_mcp {
            Some(server) => format!("{server}::{}", left.name),
            None => left.name.clone(),
        };
        let right_key = match &right.external_mcp {
            Some(server) => format!("{server}::{}", right.name),
            None => right.name.clone(),
        };
        left_key
            .to_ascii_lowercase()
            .cmp(&right_key.to_ascii_lowercase())
    });
    let total = entries.len();
    let total_enabled = entries
        .iter()
        .filter(|entry| entry.role_enabled.unwrap_or(entry.enabled))
        .count();
    let total_pages = total.div_ceil(page_size).max(1);
    let offset = page.saturating_sub(1).saturating_mul(page_size);
    let tools = entries
        .into_iter()
        .skip(offset)
        .take(page_size)
        .map(|entry| {
            let mut value = json!({
                "name": entry.name,
                "description": entry.description,
                "enabled": entry.enabled,
                "is_external": entry.is_external,
            });
            if let Some(server) = entry.external_mcp {
                value["external_mcp"] = json!(server);
            }
            if let Some(role_enabled) = entry.role_enabled {
                value["role_enabled"] = json!(role_enabled);
            }
            value
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "tools": tools,
        "total": total,
        "total_enabled": total_enabled,
        "page": page,
        "page_size": page_size,
        "total_pages": total_pages,
    })))
}

pub(super) async fn config_tool_schema(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Path(name): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    if !authenticated.0.has_permission("config:read") && !authenticated.0.has_permission("mcp:read")
    {
        return Err(ApiError::Forbidden(
            "missing permission: mcp:read or config:read".into(),
        ));
    }
    if let Some(server) = query
        .get("external_mcp")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        let entry = state
            .runtime
            .external_tool_entries()
            .await
            .into_iter()
            .find(|(current_server, tool)| current_server == server && tool.name == name)
            .ok_or_else(|| ApiError::NotFound("tool not found".into()))?;
        return Ok(Json(json!({
            "name": entry.1.name,
            "description": entry.1.description,
            "input_schema": entry.1.input_schema,
            "is_external": true,
            "external_mcp": server,
        })));
    }
    let tool = state
        .runtime
        .tool_specs()
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| ApiError::NotFound("tool not found".into()))?;
    Ok(Json(json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    })))
}

#[cfg(test)]
mod be039_tests {
    use super::*;

    #[test]
    fn masks_authorization_cookie_and_private_keys() {
        let mut value = json!({
            "headers": {"Authorization": "Bearer x", "Cookie": "a=b"},
            "client_secret": "s",
            "private_key": "k",
            "model": "m",
            "token_limit": 100
        });
        mask_config_value(&mut value);
        assert_eq!(value["headers"]["Authorization"], "***");
        assert_eq!(value["headers"]["Cookie"], "***");
        assert_eq!(value["client_secret"], "***");
        assert_eq!(value["private_key"], "***");
        assert_eq!(value["model"], "m");
        assert_eq!(value["token_limit"], 100);
    }

    #[test]
    fn masks_every_custom_header_value_whatever_its_name() {
        let mut value = json!({
            "ai": {"channels": {"primary": {
                "api_key": "key",
                "headers": {
                    "X-Api-Key": "header-secret",
                    "X-Plain-Name": "plain-value",
                    "x-session": "%session_id%"
                }
            }}},
            "openai": {"headers": {"X-Custom": "legacy-secret"}}
        });
        mask_config_value(&mut value);
        let headers = &value["ai"]["channels"]["primary"]["headers"];
        assert_eq!(headers["X-Api-Key"], "***");
        assert_eq!(headers["X-Plain-Name"], "***");
        assert_eq!(headers["x-session"], "***");
        assert_eq!(value["openai"]["headers"]["X-Custom"], "***");
        assert!(!value.to_string().contains("header-secret"));
        assert!(!value.to_string().contains("plain-value"));
    }

    #[test]
    fn masked_headers_round_trip_through_merge_without_losing_values() {
        let mut document: serde_yaml::Value = serde_yaml::from_str(
            "ai:\n  channels:\n    primary:\n      model: m\n      headers:\n        X-Api-Key: header-secret\n        X-Plain: plain\n",
        )
        .expect("yaml");
        // Saving the masked GET view back (plus one real change).
        let incoming: serde_yaml::Value = serde_yaml::from_str(
            "channels:\n  primary:\n    model: m2\n    headers:\n      X-Api-Key: '***'\n      x-plain: '***'\n      X-New: new-value\n",
        )
        .expect("yaml");
        let ai = document.get_mut("ai").expect("ai section");
        merge_config_value(ai, incoming, Some("ai"));
        let headers = &document["ai"]["channels"]["primary"]["headers"];
        assert_eq!(headers["X-Api-Key"].as_str(), Some("header-secret"));
        assert_eq!(headers["X-Plain"].as_str(), Some("plain"));
        assert_eq!(headers["X-New"].as_str(), Some("new-value"));
        assert_eq!(
            document["ai"]["channels"]["primary"]["model"].as_str(),
            Some("m2")
        );

        // A masked placeholder with nothing stored behind it is dropped,
        // never persisted as the literal secret.
        let mut fresh = serde_yaml::Value::Mapping(Default::default());
        let incoming: serde_yaml::Value =
            serde_yaml::from_str("headers:\n  X-Api-Key: '***'\napi_key: '***'\n").expect("yaml");
        merge_config_value(&mut fresh, incoming, Some("openai"));
        assert!(fresh["headers"]["X-Api-Key"].is_null());
        assert!(fresh["api_key"].is_null());
    }

    #[test]
    fn channel_update_persists_headers_and_reasoning() {
        let mut document: serde_yaml::Value = serde_yaml::from_str(
            "ai:\n  default_channel: primary\n  channels:\n    primary:\n      provider: echo\n      model: echo\n",
        )
        .expect("yaml");
        apply_ai_channel_update(
            &mut document,
            &json!({
                "create": true,
                "channel_id": "backup",
                "provider": "openai_compatible",
                "base_url": "https://backup.example.test/v1",
                "api_key": "fixture-key",
                "model": "backup-model",
                "headers": {"X-Api-Key": "header-secret", "x-session": "%session_id%"},
                "reasoning": {"mode": "off", "effort": "high", "profile": "openai_compat",
                              "allow_client_reasoning": false}
            }),
        )
        .expect("create with headers/reasoning");
        let channel = &document["ai"]["channels"]["backup"];
        assert_eq!(
            channel["headers"]["X-Api-Key"].as_str(),
            Some("header-secret")
        );
        assert_eq!(
            channel["headers"]["x-session"].as_str(),
            Some("%session_id%")
        );
        assert_eq!(channel["reasoning"]["mode"].as_str(), Some("off"));
        assert_eq!(channel["reasoning"]["effort"].as_str(), Some("high"));
        assert_eq!(
            channel["reasoning"]["allow_client_reasoning"].as_bool(),
            Some(false)
        );

        // Editing with the masked view preserves the stored header and
        // merges reasoning partially.
        apply_ai_channel_update(
            &mut document,
            &json!({
                "channel_id": "backup",
                "headers": {"X-Api-Key": "***", "X-Extra": "extra"},
                "reasoning": {"mode": "on"}
            }),
        )
        .expect("masked edit");
        let channel = &document["ai"]["channels"]["backup"];
        assert_eq!(
            channel["headers"]["X-Api-Key"].as_str(),
            Some("header-secret")
        );
        assert_eq!(channel["headers"]["X-Extra"].as_str(), Some("extra"));
        assert!(
            channel["headers"]["x-session"].is_null(),
            "omitted header removed"
        );
        assert_eq!(channel["reasoning"]["mode"].as_str(), Some("on"));
        assert_eq!(channel["reasoning"]["effort"].as_str(), Some("high"));

        // Invalid values are rejected, not silently dropped.
        for payload in [
            json!({"channel_id": "backup", "headers": {"Bad Name": "v"}}),
            json!({"channel_id": "backup", "headers": {"X-A": 1}}),
            json!({"channel_id": "backup", "headers": {"X-A": "a\r\nInjected: 1"}}),
            json!({"channel_id": "backup", "headers": {"X-Unknown": "***"}}),
            json!({"channel_id": "backup", "reasoning": {"mode": "sometimes"}}),
            json!({"channel_id": "backup", "reasoning": {"effort": "turbo"}}),
            json!({"channel_id": "backup", "reasoning": {"bogus": true}}),
            json!({"channel_id": "backup", "surprise_field": true}),
            json!({"create": true, "channel_id": "masked", "model": "m",
                   "headers": {"X-Api-Key": "***"}}),
        ] {
            assert!(
                apply_ai_channel_update(&mut document.clone(), &payload).is_err(),
                "payload must be rejected: {payload}"
            );
        }
    }

    #[test]
    fn validate_config_document_rejects_type_errors_that_would_crash_restart() {
        let bad: serde_yaml::Value =
            serde_yaml::from_str("agent:\n  max_iterations: not-a-number\n").expect("yaml");
        assert!(validate_config_document(&bad).is_err());
        let bad_channel: serde_yaml::Value =
            serde_yaml::from_str("ai:\n  channels:\n    primary:\n      headers: [not, a, map]\n")
                .expect("yaml");
        assert!(validate_config_document(&bad_channel).is_err());
        let good: serde_yaml::Value = serde_yaml::from_str(
            "agent:\n  max_iterations: 12\nmulti_agent:\n  anything: [1, 2]\n",
        )
        .expect("yaml");
        assert!(validate_config_document(&good).is_ok());
    }

    #[test]
    fn example_config_passes_the_save_time_trial_parse() {
        let document: serde_yaml::Value =
            serde_yaml::from_str(include_str!("../../../../../config.example.yaml"))
                .expect("example yaml");
        validate_config_document(&document).expect("example config must validate");
    }
}
