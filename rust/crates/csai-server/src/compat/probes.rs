use super::*;

#[derive(Clone)]
pub(super) struct ProbeTarget {
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct LiveProbeConfig {
    #[serde(default)]
    ai: crate::config::AiConfig,
    #[serde(default)]
    openai: crate::config::OpenAiConfig,
}

pub(super) fn live_probe_config(state: &AppState) -> LiveProbeConfig {
    state
        .config_document
        .read()
        .ok()
        .and_then(|document| serde_yaml::from_value::<LiveProbeConfig>(document.clone()).ok())
        .unwrap_or_else(|| LiveProbeConfig {
            ai: state.config.ai.clone(),
            openai: state.config.openai.clone(),
        })
}

pub(super) fn nested_text<'a>(
    payload: &'a Value,
    containers: &[&str],
    key: &str,
) -> Option<&'a str> {
    containers.iter().find_map(|container| {
        payload
            .get(*container)
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

pub(super) fn probe_value(payload: &Value, containers: &[&str], key: &str) -> String {
    nested_text(payload, containers, key)
        .or_else(|| payload.get(key).and_then(Value::as_str))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

pub(super) fn probe_headers(
    payload: &Value,
    containers: &[&str],
) -> Option<BTreeMap<String, String>> {
    let value = containers
        .iter()
        .find_map(|container| {
            payload
                .get(*container)
                .and_then(|value| value.get("headers"))
        })
        .or_else(|| payload.get("headers"))?;
    let headers = value
        .as_object()?
        .iter()
        .filter_map(|(key, value)| {
            value
                .as_str()
                .map(|value| (key.trim().to_owned(), value.trim().to_owned()))
        })
        .filter(|(key, _)| !key.is_empty())
        .collect::<BTreeMap<_, _>>();
    (!headers.is_empty()).then_some(headers)
}

pub(super) fn is_masked_probe_secret(value: &str) -> bool {
    matches!(value.trim(), "***" | "********" | "[REDACTED]") || value.trim().starts_with("••••")
}

pub(super) fn normalize_probe_channel_id(raw: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for character in raw.trim().to_ascii_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "default".into()
    } else {
        slug.to_owned()
    }
}

#[derive(Default)]
pub(super) struct ProbeDefaults {
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
    headers: BTreeMap<String, String>,
}

pub(super) fn probe_defaults_from_channel(
    channel: &crate::config::AiChannelConfig,
) -> ProbeDefaults {
    ProbeDefaults {
        provider: channel.provider.clone(),
        base_url: channel.base_url.clone(),
        api_key: channel.api_key.clone(),
        model: channel.model.clone(),
        headers: channel.headers.clone(),
    }
}

pub(super) fn probe_defaults_from_legacy(legacy: &crate::config::OpenAiConfig) -> ProbeDefaults {
    ProbeDefaults {
        provider: legacy.provider.clone(),
        base_url: legacy.base_url.clone(),
        api_key: legacy.api_key.clone(),
        model: legacy.model.clone(),
        headers: legacy.headers.clone(),
    }
}

/// 同源判定：scheme + host + port（默认端口归一）。路径不同不算换主机。
fn probe_origin(base_url: &str) -> Option<(String, String, u16)> {
    let url = reqwest::Url::parse(base_url.trim()).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let port = url.port_or_known_default()?;
    Some((url.scheme().to_ascii_lowercase(), host, port))
}

/// 已存密钥只能发往配置的原始主机：base_url 换主机（scheme/host/port
/// 任一变化）时必须重新输入密钥，否则拒绝，避免把已存 API Key /
/// 自定义 headers 转发到任意主机。
fn ensure_probe_same_origin(base_url: &str, stored_base_url: &str) -> Result<(), ApiError> {
    match (probe_origin(base_url), probe_origin(stored_base_url)) {
        (Some(target), Some(stored)) if target == stored => Ok(()),
        _ => Err(ApiError::BadRequest(
            "base_url 主机已变更：已保存的 API Key/自定义 headers 只能发往配置的原始主机，\
             请重新输入 API Key（及自定义 headers）后再测试"
                .into(),
        )),
    }
}

pub(super) fn resolve_probe_endpoint(
    state: &AppState,
    payload: &Value,
    containers: &[&str],
) -> Result<ProbeTarget, ApiError> {
    let channel_id = probe_value(payload, containers, "channel_id");
    let credential_scope = probe_value(payload, containers, "credential_scope");
    let live = live_probe_config(state);
    let mut stored = ProbeDefaults::default();
    if credential_scope != "new_channel" {
        if !channel_id.is_empty() {
            if let Some(channel) = live.ai.channels.get(&channel_id) {
                stored = probe_defaults_from_channel(channel);
            } else if let Some(channel) = live.ai.channels.iter().find_map(|(id, channel)| {
                (normalize_probe_channel_id(id) == normalize_probe_channel_id(&channel_id))
                    .then_some(channel)
            }) {
                stored = probe_defaults_from_channel(channel);
            }
        } else if credential_scope == "openai" || live.ai.channels.is_empty() {
            stored = probe_defaults_from_legacy(&live.openai);
        } else if let Some(channel) = live.ai.channels.get(&live.ai.default_channel) {
            stored = probe_defaults_from_channel(channel);
        } else if let Some(channel) = live.ai.channels.values().next() {
            stored = probe_defaults_from_channel(channel);
        }
    }
    let mut provider = probe_value(payload, containers, "provider");
    if provider.is_empty() {
        provider = stored.provider.clone();
    }
    let default_base_url = if provider.contains("claude") || provider.contains("anthropic") {
        "https://api.anthropic.com/v1"
    } else {
        "https://api.openai.com/v1"
    };
    // 已存密钥的原始主机：配置的 base_url，未配置时为 provider 默认主机。
    let stored_base_url = if stored.base_url.trim().is_empty() {
        default_base_url.to_owned()
    } else {
        stored.base_url.clone()
    };
    let mut base_url = probe_value(payload, containers, "base_url");
    if base_url.is_empty() {
        base_url = stored_base_url.clone();
    }
    let submitted_api_key = probe_value(payload, containers, "api_key");
    let uses_stored_api_key = (submitted_api_key.is_empty()
        || is_masked_probe_secret(&submitted_api_key))
        && !stored.api_key.trim().is_empty();
    let api_key = if submitted_api_key.is_empty() || is_masked_probe_secret(&submitted_api_key) {
        stored.api_key.clone()
    } else {
        submitted_api_key
    };
    let mut model = probe_value(payload, containers, "model");
    if model.is_empty() {
        model = stored.model.clone();
    }
    let submitted_headers = probe_headers(payload, containers);
    // 显式提交空 headers 对象表示本次不带自定义头（换主机时可借此
    // 弃用已存 headers）；完全未提交才沿用已存。
    let headers_explicitly_empty = submitted_headers.is_none()
        && containers
            .iter()
            .any(|container| {
                payload
                    .get(*container)
                    .is_some_and(|value| value.get("headers").is_some())
            })
        || (submitted_headers.is_none() && payload.get("headers").is_some());
    // 已存 headers 同样是凭据：未提交（沿用已存）或掩码回填都算
    // 使用已存密钥，受同源约束。
    let uses_stored_headers = match &submitted_headers {
        None => {
            !headers_explicitly_empty
                && stored.headers.values().any(|value| !value.trim().is_empty())
        }
        Some(headers) => headers
            .values()
            .any(|value| is_masked_probe_secret(value)),
    };
    if uses_stored_api_key || uses_stored_headers {
        ensure_probe_same_origin(&base_url, &stored_base_url)?;
    }
    let headers = if headers_explicitly_empty {
        BTreeMap::new()
    } else {
        resolve_probe_headers(submitted_headers, &stored.headers)?
    };
    Ok(ProbeTarget {
        provider: provider.to_ascii_lowercase(),
        base_url: base_url.trim_end_matches('/').to_owned(),
        api_key,
        model,
        headers,
    })
}

/// Resolve the headers a probe will actually send: masked "***"
/// values submitted from the settings form resolve to the stored
/// channel value (never sent literally), and `${ENV}` placeholders
/// expand exactly as they do for chat traffic. Probes have no
/// conversation, so `%session_id%` expands to empty and a header left
/// empty is skipped.
pub(super) fn resolve_probe_headers(
    submitted: Option<BTreeMap<String, String>>,
    stored: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ApiError> {
    let submitted = submitted.unwrap_or_else(|| stored.clone());
    let mut resolved = BTreeMap::new();
    for (name, value) in submitted {
        let value = if is_masked_probe_secret(&value) {
            stored
                .iter()
                .find(|(stored_name, _)| stored_name.eq_ignore_ascii_case(&name))
                .map(|(_, stored_value)| stored_value.clone())
                .ok_or_else(|| {
                    ApiError::BadRequest(format!(
                        "headers.{name} 是掩码占位符，但没有已保存的值可沿用，请填写真实值"
                    ))
                })?
        } else {
            value
        };
        let expanded = agent_provider::expand_custom_header_value(&value, None)
            .map_err(ApiError::BadRequest)?;
        if expanded.trim().is_empty() {
            continue;
        }
        resolved.insert(name, expanded);
    }
    Ok(resolved)
}

pub(super) fn resolve_probe_target(
    state: &AppState,
    payload: &Value,
    containers: &[&str],
) -> Result<ProbeTarget, ApiError> {
    let target = resolve_probe_endpoint(state, payload, containers)?;
    if target.api_key.is_empty() {
        return Err(ApiError::BadRequest("API Key is required".into()));
    }
    if target.model.is_empty() {
        return Err(ApiError::BadRequest("model is required".into()));
    }
    Ok(target)
}

pub(super) async fn detect_context(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:write")?;
    let target = resolve_probe_endpoint(&state, &payload, &["openai"])?;
    if target.model.is_empty() {
        return Err(ApiError::BadRequest("model is required".into()));
    }
    if target.provider.contains("claude") || target.provider.contains("anthropic") {
        return Ok(Json(json!({
            "success": false,
            "supported": false,
            "error": "Claude (Anthropic Messages API) 不提供上下文窗口探测，请手动填写",
        })));
    }
    let info = crate::modelmeta::detect_context(
        &target.base_url,
        &target.model,
        &target.api_key,
        &target.headers,
    )
    .await;
    if info.probe_failed {
        let error = if info.probe_status > 0 {
            format!(
                "模型元数据接口返回 HTTP {}，无法自动检测上下文窗口，请检查服务状态或手动填写",
                info.probe_status
            )
        } else {
            "未能访问模型元数据接口，无法自动检测上下文窗口，请检查服务状态、Base URL 或手动填写"
                .into()
        };
        return Ok(Json(json!({
            "success": false,
            "model": target.model,
            "error": error,
            "status_code": info.probe_status,
        })));
    }
    let mut warnings = info.warnings.clone();
    if info.context_window == 0
        && !info.runtime_unknown
        && !warnings
            .iter()
            .any(|warning| warning == crate::modelmeta::WARNING_CONTEXT_UNKNOWN)
    {
        warnings.insert(0, crate::modelmeta::WARNING_CONTEXT_UNKNOWN.into());
    }
    if info.context_window > 0 {
        let max_total_tokens = payload
            .get("max_total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if max_total_tokens > info.context_window
            && !warnings
                .iter()
                .any(|warning| warning == crate::modelmeta::WARNING_BUDGET_EXCEEDS_WINDOW)
        {
            warnings.push(crate::modelmeta::WARNING_BUDGET_EXCEEDS_WINDOW.into());
        }
    }
    let mut response = json!({
        "success": true,
        "model": target.model,
        "context_profile": text(&payload, "context_profile"),
    });
    if !info.backend.is_empty() {
        response["context_backend"] = json!(info.backend);
    }
    if info.context_window > 0 {
        response["context_window"] = json!(info.context_window);
    }
    if !info.source.is_empty() {
        response["context_source"] = json!(info.source);
    }
    if info.loaded {
        response["context_loaded"] = json!(true);
    }
    if info.runtime_slots > 0 {
        response["context_slots"] = json!(info.runtime_slots);
    }
    if info.runtime_unknown {
        response["context_runtime_unknown"] = json!(true);
    }
    if !warnings.is_empty() {
        let mut deduped = Vec::new();
        for warning in warnings {
            if !warning.is_empty() && !deduped.contains(&warning) {
                deduped.push(warning);
            }
        }
        response["context_warnings"] = json!(deduped);
    }
    Ok(Json(response))
}

pub(super) fn truncate_upstream_body(body: &str) -> String {
    body.chars().take(500).collect()
}

pub(super) async fn probe_chat(
    state: &AppState,
    payload: &Value,
    containers: &[&str],
    embedding: bool,
) -> Result<Json<Value>, ApiError> {
    let target = resolve_probe_target(state, payload, containers)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let started = Instant::now();
    let is_anthropic = target.provider.contains("claude") || target.provider.contains("anthropic");
    let (_, mut request) = if embedding {
        (
            format!("{}/embeddings", target.base_url),
            client
                .post(format!("{}/embeddings", target.base_url))
                .bearer_auth(&target.api_key)
                .json(&json!({"model": target.model, "input": "connectivity ping"})),
        )
    } else if is_anthropic {
        (
            format!("{}/messages", target.base_url),
            client
                .post(format!("{}/messages", target.base_url))
                .header("x-api-key", &target.api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": target.model,
                    "max_tokens": 5,
                    "messages": [{"role": "user", "content": "Hi"}],
                })),
        )
    } else {
        (
            format!("{}/chat/completions", target.base_url),
            client
                .post(format!("{}/chat/completions", target.base_url))
                .bearer_auth(&target.api_key)
                .json(&json!({
                    "model": target.model,
                    "messages": [{"role": "user", "content": "Hi"}],
                    "max_tokens": 5,
                })),
        )
    };
    for (name, value) in &target.headers {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            request = request.header(name, value);
        }
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let mut result = json!({
                "success": status.is_success(),
                "model": target.model,
                "status_code": status.as_u16(),
                "latency_ms": started.elapsed().as_millis() as u64,
            });
            if !status.is_success() {
                result["error"] = Value::String(format!(
                    "upstream returned HTTP {}: {}",
                    status.as_u16(),
                    truncate_upstream_body(&body)
                ));
            } else if embedding {
                let dimensions = serde_json::from_str::<Value>(&body).ok().and_then(|value| {
                    value
                        .pointer("/data/0/embedding")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                });
                result["dimensions"] = json!(dimensions);
            }
            Ok(Json(result))
        }
        Err(error) => Ok(Json(json!({
            "success": false,
            "model": target.model,
            "latency_ms": started.elapsed().as_millis() as u64,
            "error": format!("connection failed: {error}"),
        }))),
    }
}

pub(super) fn model_context_from_entry(entry: &Value) -> u64 {
    for key in [
        "max_model_len",
        "context_length",
        "max_context_length",
        "context_window",
    ] {
        let value = entry.get(key);
        let number = value
            .and_then(Value::as_u64)
            .or_else(|| {
                value
                    .and_then(Value::as_i64)
                    .map(|value| value.max(0) as u64)
            })
            .or_else(|| {
                value
                    .and_then(Value::as_str)
                    .and_then(|value| value.trim().parse::<u64>().ok())
            })
            .unwrap_or(0);
        if number > 0 {
            return number;
        }
    }
    0
}

pub(super) async fn list_models(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:write")?;
    let target = resolve_probe_endpoint(&state, &payload, &["openai"])?;
    let provider = if target.provider.trim().is_empty() {
        "openai"
    } else {
        target.provider.as_str()
    };
    if matches!(provider, "claude" | "anthropic") {
        return Ok(Json(json!({
            "success": false,
            "supported": false,
            "error": "Claude (Anthropic Messages API) 不支持自动获取模型列表，请手动填写",
        })));
    }
    if target.api_key.trim().is_empty() {
        return Err(ApiError::BadRequest("API Key 不能为空".into()));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut request = client
        .get(format!("{}/models", target.base_url.trim_end_matches('/')))
        .header(reqwest::header::ACCEPT, "application/json")
        .bearer_auth(target.api_key.trim());
    for (name, value) in &target.headers {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            request = request.header(name, value);
        }
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return Ok(Json(json!({
                "success": false,
                "supported": true,
                "error": error.to_string(),
            })));
        }
    };
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Ok(Json(json!({
            "success": false,
            "supported": true,
            "error": format!(
                "API 返回错误 (HTTP {}): {}",
                status.as_u16(),
                truncate_upstream_body(&body)
            ),
        })));
    }
    let parsed = match serde_json::from_str::<Value>(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Ok(Json(json!({
                "success": false,
                "supported": true,
                "error": format!("模型列表响应解析失败: {error}"),
            })));
        }
    };
    let entries = parsed
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("models").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    let mut models = Vec::new();
    let mut defaults = serde_json::Map::new();
    for entry in &entries {
        let Some(id) = entry
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| entry.get("name").and_then(Value::as_str))
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if models.iter().any(|existing| existing == id) {
            continue;
        }
        models.push(id.to_owned());
        let window = model_context_from_entry(entry);
        if window > 0 {
            defaults.insert(id.to_owned(), json!({"context_window": window}));
        }
    }
    let count = models.len();
    Ok(Json(json!({
        "success": true,
        "supported": true,
        "models": models,
        "model_defaults": defaults,
        "count": count,
    })))
}

pub(super) async fn test_openai(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:write")?;
    probe_chat(&state, &payload, &["openai"], false).await
}

pub(super) async fn test_audit_model(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:write")?;
    probe_chat(&state, &payload, &["audit_model", "openai"], false).await
}

pub(super) async fn test_vision(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:write")?;
    probe_chat(&state, &payload, &["vision", "openai"], false).await
}

pub(super) async fn test_embedding(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated, "config:write")?;
    probe_chat(&state, &payload, &["embedding", "openai"], true).await
}
