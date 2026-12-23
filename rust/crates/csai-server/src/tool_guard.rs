use std::collections::HashSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

use crate::server::{ApiError, AppState, Authenticated};

const MAX_RULES: usize = 100;
const MAX_ID_LENGTH: usize = 128;
const MAX_NAME_LENGTH: usize = 200;
const MAX_PATTERN_LENGTH: usize = 4096;
const MAX_MESSAGE_LENGTH: usize = 4096;
const GOVERNMENT_DOMAIN_PATTERN: &str = r#"(?i)(?:^|[^\p{L}\p{M}\p{N}_.-])(?P<match>(?:(?:[\p{L}\p{M}\p{N}_*-]+\.)+gov(?:\.[\p{L}\p{M}\p{N}_*-]+)*|gov(?:\.[\p{L}\p{M}\p{N}_*-]+)+|\.gov(?:\.[\p{L}\p{M}\p{N}_*-]+)*)\.?)(?:$|[^\p{L}\p{M}\p{N}_.-])"#;
const EDUCATION_DOMAIN_PATTERN: &str = r#"(?i)(?:^|[^\p{L}\p{M}\p{N}_.-])(?P<match>(?:(?:[\p{L}\p{M}\p{N}_*-]+\.)+edu(?:\.[\p{L}\p{M}\p{N}_*-]+)*|edu(?:\.[\p{L}\p{M}\p{N}_*-]+)+|\.edu(?:\.[\p{L}\p{M}\p{N}_*-]+)*)\.?)(?:$|[^\p{L}\p{M}\p{N}_.-])"#;
const DESTRUCTIVE_HTTP_PATH_PATTERN: &str = r#"(?i)https?://[^\s"'<>?#]+(?P<match>/(?:delete|del|remove|unlink|erase|destroy)(?:[-_][a-z]+|[A-Z][a-z]+)?)(?:[/?#&"'\s]|$)"#; // BE-026 覆盖 /deleteUser /delete-user
const DEFAULT_MESSAGE: &str =
    "识别到 {match}，工具调用已被安全规则「{rule}」拦截，请检查目标与授权范围后再试。";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ToolGuardConfig {
    pub enabled: bool,
    pub rules: Vec<ToolGuardRule>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ToolGuardRule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub pattern: String,
    pub message: String,
}

impl ToolGuardConfig {
    pub fn default_policy() -> Self {
        Self {
            enabled: true,
            rules: vec![
                ToolGuardRule {
                    id: "government-domains".into(),
                    name: "政府网站保护".into(),
                    enabled: true,
                    pattern: GOVERNMENT_DOMAIN_PATTERN.into(),
                    message: "识别到 {match}，禁止攻击政府网站。请检查目标与授权范围，并更换为已获授权的非政府目标。".into(),
                },
                ToolGuardRule {
                    id: "education-domains".into(),
                    name: "教育与高校网站保护".into(),
                    enabled: true,
                    pattern: EDUCATION_DOMAIN_PATTERN.into(),
                    message: "识别到 {match}，默认拦截教育网及高校站点测试。如已获书面授权，可在「工具守卫」设置中调整规则。".into(),
                },
                ToolGuardRule {
                    id: "destructive-http-paths".into(),
                    name: "删除类接口路径保护".into(),
                    enabled: true,
                    pattern: DESTRUCTIVE_HTTP_PATH_PATTERN.into(),
                    message: "识别到疑似删除类接口路径 {match}，已拦截该请求以防误删目标业务数据（可在「工具守卫」设置中按需放行）。".into(),
                },
            ],
        }
    }
}

#[derive(Debug, Clone)]
struct GuardSnapshot {
    config: ToolGuardConfig,
    revision: String,
    /// BE-049: 编译后规则随快照缓存，check 不再每次重编译全部正则。
    compiled: Result<Arc<Vec<(ToolGuardRule, Regex)>>, String>,
}

impl GuardSnapshot {
    fn new(config: ToolGuardConfig) -> Self {
        let compiled = compile_rules(&config).map(Arc::new);
        Self {
            config,
            revision: uuid::Uuid::new_v4().to_string(),
            compiled,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolGuardState {
    snapshot: Arc<RwLock<GuardSnapshot>>,
    /// BE-026: update 串行锁，ETag 检查/落盘/内存更新原子化。
    update_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ToolGuardState {
    pub fn new(config: ToolGuardConfig) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(GuardSnapshot::new(config))),
            update_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    async fn snapshot(&self) -> GuardSnapshot {
        self.snapshot.read().await.clone()
    }

    async fn lock_update(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.update_lock.lock().await
    }

    async fn update(&self, config: ToolGuardConfig) {
        let mut snapshot = self.snapshot.write().await;
        *snapshot = GuardSnapshot::new(config);
    }

    pub async fn check(&self, tool_name: &str, arguments: &Value) -> Value {
        let snapshot = self.snapshot().await;
        match &snapshot.compiled {
            Ok(compiled) => check_policy(&snapshot.config, compiled, tool_name, arguments),
            Err(error) => json!({
                "blocked": true,
                "match": {
                    "ruleId": "invalid-configuration",
                    "ruleName": "工具守卫配置错误",
                    "matchedText": "",
                    "message": error,
                }
            }),
        }
    }
}

fn etag(snapshot: &GuardSnapshot) -> String {
    let bytes = serde_json::to_vec(&snapshot.config).unwrap_or_default();
    let digest = hex::encode(Sha256::digest(bytes));
    format!("\"{}-{digest}\"", snapshot.revision)
}

fn compile_rules(config: &ToolGuardConfig) -> Result<Vec<(ToolGuardRule, Regex)>, String> {
    if config.rules.len() > MAX_RULES {
        return Err(format!("tool guard: at most {MAX_RULES} rules are allowed"));
    }
    let mut ids = HashSet::new();
    let mut compiled = Vec::new();
    for (index, rule) in config.rules.iter().enumerate() {
        let prefix = format!("tool guard rule {}", index + 1);
        if rule.id.trim().is_empty() || rule.id.len() > MAX_ID_LENGTH {
            return Err(format!(
                "{prefix}: id must be nonempty and at most {MAX_ID_LENGTH} bytes"
            ));
        }
        if rule.id != rule.id.trim() {
            return Err(format!("{prefix}: id must not have surrounding whitespace"));
        }
        if !ids.insert(rule.id.clone()) {
            return Err(format!("{prefix}: duplicate id {:?}", rule.id));
        }
        if rule.name.trim().is_empty() || rule.name.len() > MAX_NAME_LENGTH {
            return Err(format!(
                "{prefix}: name must be nonempty and at most {MAX_NAME_LENGTH} bytes"
            ));
        }
        if rule.pattern.trim().is_empty() || rule.pattern.len() > MAX_PATTERN_LENGTH {
            return Err(format!(
                "{prefix}: pattern must be nonempty and at most {MAX_PATTERN_LENGTH} bytes"
            ));
        }
        if rule.message.len() > MAX_MESSAGE_LENGTH {
            return Err(format!(
                "{prefix}: message must be at most {MAX_MESSAGE_LENGTH} bytes"
            ));
        }
        let regex = Regex::new(&rule.pattern).map_err(|error| {
            format!(
                "{prefix} ({}): invalid regular expression: {error}",
                rule.id
            )
        })?;
        if rule.enabled {
            compiled.push((rule.clone(), regex));
        }
    }
    Ok(compiled)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (
                (bytes[index + 1] as char).to_digit(16),
                (bytes[index + 2] as char).to_digit(16),
            )
        {
            output.push(((high << 4) | low) as u8);
            index += 3;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn push_candidate(candidates: &mut Vec<String>, seen: &mut HashSet<String>, value: &str) {
    let mut current = value.to_owned();
    for _ in 0..=3 {
        if seen.insert(current.clone()) {
            candidates.push(current.clone());
        }
        let decoded = percent_decode(&current);
        if decoded == current {
            break;
        }
        current = decoded;
    }
    // BE-026: 分段拼接形态（"del"+"ete"、'a'+'b'）去引号/加号后复查
    let joined: String = value
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '+' | '`'))
        .collect();
    if joined != value && seen.insert(joined.clone()) {
        candidates.push(joined);
    }
    // BE-026: base64 载荷解码后复查（仅可打印 UTF-8）
    for token in value.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_'))) {
        if token.len() < 16 || token.len() % 4 != 0 {
            continue;
        }
        use base64::Engine;
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(token)
            && let Ok(text) = String::from_utf8(bytes)
            && text.chars().all(|c| !c.is_control() || c.is_whitespace())
            && seen.insert(text.clone())
        {
            candidates.push(text);
        }
    }
}

fn candidate_texts(tool_name: &str, arguments: &Value) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    push_candidate(&mut candidates, &mut seen, tool_name);
    let mut stack = vec![(arguments, 0_usize)];
    while let Some((value, depth)) = stack.pop() {
        if depth >= 10_001 {
            continue;
        }
        match value {
            Value::String(text) => push_candidate(&mut candidates, &mut seen, text),
            Value::Object(map) => {
                for (key, child) in map {
                    push_candidate(&mut candidates, &mut seen, key);
                    stack.push((child, depth + 1));
                }
            }
            Value::Array(items) => {
                for child in items {
                    stack.push((child, depth + 1));
                }
            }
            _ => {}
        }
    }
    if let Ok(serialized) = serde_json::to_string(arguments) {
        push_candidate(&mut candidates, &mut seen, &serialized);
    }
    candidates
}

fn render_message(template: &str, matched: &str, tool_name: &str, rule_name: &str) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        output.push_str(&rest[..start]);
        let after = &rest[start..];
        let (replacement, consumed) = if after.starts_with("{match}") {
            (matched, "{match}".len())
        } else if after.starts_with("{tool}") {
            (tool_name, "{tool}".len())
        } else if after.starts_with("{rule}") {
            (rule_name, "{rule}".len())
        } else {
            output.push('{');
            rest = &after[1..];
            continue;
        };
        output.push_str(replacement);
        rest = &after[consumed..];
    }
    output.push_str(rest);
    output
}

fn check_policy(
    config: &ToolGuardConfig,
    compiled: &[(ToolGuardRule, Regex)],
    tool_name: &str,
    arguments: &Value,
) -> Value {
    if !config.enabled {
        return json!({ "blocked": false });
    }
    let candidates = candidate_texts(tool_name, arguments);
    // BE-026: DELETE 方法打资源路径（/users/1）同样属删除类，
    // 仅当破坏性路径规则启用时拦截，避免误伤自定义策略。
    let destructive_enabled = compiled
        .iter()
        .any(|(rule, _)| rule.id == "destructive-http-paths");
    if destructive_enabled {
        fn has_delete_method(value: &Value) -> bool {
            match value {
                Value::Object(map) => map.iter().any(|(key, child)| {
                    (key.eq_ignore_ascii_case("method")
                        && child
                            .as_str()
                            .is_some_and(|m| m.eq_ignore_ascii_case("delete")))
                        || has_delete_method(child)
                }),
                Value::Array(items) => items.iter().any(has_delete_method),
                Value::String(text) => {
                    let upper = text.to_ascii_uppercase();
                    upper.contains("DELETE HTTP") || upper.starts_with("DELETE /")
                        || upper.contains("-X DELETE") || upper.contains("--REQUEST DELETE")
                }
                _ => false,
            }
        }
        let has_delete_method = has_delete_method(arguments);
        let has_http_url = candidates
            .iter()
            .any(|text| text.contains("http://") || text.contains("https://"));
        if has_delete_method && has_http_url {
            return json!({
                "blocked": true,
                "match": {
                    "ruleId": "destructive-http-paths",
                    "ruleName": "删除类接口路径保护",
                    "matchedText": "DELETE",
                    "message": "识别到 DELETE 方法请求，工具调用已被安全规则「删除类接口路径保护」拦截，请检查目标与授权范围后再试。",
                }
            });
        }
    }
    for (rule, regex) in compiled {
        for candidate in &candidates {
            let Some(captures) = regex.captures(candidate) else {
                continue;
            };
            let whole = captures.get(0).expect("regex match has group zero");
            let matched = captures
                .name("match")
                .map_or(whole.as_str(), |capture| capture.as_str());
            let template = if rule.message.trim().is_empty() {
                DEFAULT_MESSAGE
            } else {
                &rule.message
            };
            return json!({
                "blocked": true,
                "match": {
                    "ruleId": rule.id,
                    "ruleName": rule.name,
                    "matchedText": matched,
                    "message": render_message(template, matched, tool_name, &rule.name),
                }
            });
        }
    }
    json!({ "blocked": false })
}

fn guarded_response(config: &ToolGuardConfig, tag: &str) -> Result<Response, ApiError> {
    let header_value = HeaderValue::from_str(tag)
        .map_err(|error| ApiError::Internal(format!("invalid tool guard ETag: {error}")))?;
    Ok((
        [
            (header::ETAG, header_value),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        Json(config.clone()),
    )
        .into_response())
}

fn persist_guard(state: &AppState, config: &ToolGuardConfig) -> Result<(), ApiError> {
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    if !document.is_mapping() {
        *document = serde_yaml::Value::Mapping(Default::default());
    }
    let value = serde_yaml::to_value(config)
        .map_err(|error| ApiError::Internal(format!("failed to serialize tool guard: {error}")))?;
    document
        .as_mapping_mut()
        .expect("configuration was normalized to a mapping")
        .insert(serde_yaml::Value::String("tool_guard".into()), value);
    crate::server::config::persist_config_document(state, &document)
}

pub async fn get_tool_guard(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Response, ApiError> {
    let snapshot = state.tool_guard.snapshot().await;
    guarded_response(&snapshot.config, &etag(&snapshot))
}

pub async fn update_tool_guard(
    State(state): State<AppState>,
    authenticated: Authenticated,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Result<Response, ApiError> {
    if !authenticated.0.has_permission("config:write") {
        return Err(ApiError::Forbidden(
            "missing permission: config:write".into(),
        ));
    }
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("tool guard must be a JSON object".into()))?;
    if object.keys().any(|key| key != "enabled" && key != "rules") {
        return Err(ApiError::BadRequest(
            "tool guard accepts only enabled and rules".into(),
        ));
    }
    if !object.contains_key("enabled") || !object.contains_key("rules") {
        return Err(ApiError::BadRequest(
            "enabled and rules are required; use an empty rules array to clear".into(),
        ));
    }
    let config: ToolGuardConfig = serde_json::from_value(payload)
        .map_err(|error| ApiError::BadRequest(format!("invalid tool guard config: {error}")))?;
    compile_rules(&config).map_err(ApiError::BadRequest)?;
    let _update_guard = state.tool_guard.lock_update().await; // BE-026
    let current = state.tool_guard.snapshot().await;
    let Some(if_match) = headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return Err(ApiError::PreconditionRequired(
            "missing tool guard configuration version".into(),
        ));
    };
    if if_match != etag(&current) {
        return Err(ApiError::Conflict(
            "tool guard configuration was changed by another request".into(),
        ));
    }
    persist_guard(&state, &config)?;
    state.tool_guard.update(config.clone()).await;
    let snapshot = state.tool_guard.snapshot().await;
    guarded_response(&snapshot.config, &etag(&snapshot))
}

pub async fn test_tool_guard(
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::BadRequest("tool guard test must be a JSON object".into()))?;
    let config_value = object
        .get("config")
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("config is required".into()))?;
    let config: ToolGuardConfig = serde_json::from_value(config_value)
        .map_err(|error| ApiError::BadRequest(format!("invalid tool guard config: {error}")))?;
    let compiled = compile_rules(&config).map_err(ApiError::BadRequest)?;
    let tool_name = object
        .get("toolName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let arguments = object
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Ok(Json(check_policy(
        &config, &compiled, tool_name, &arguments,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(arguments: Value) -> Value {
        let config = ToolGuardConfig::default_policy();
        let compiled = compile_rules(&config).unwrap();
        check_policy(&config, &compiled, "http_request", &arguments)
    }

    #[test]
    fn destructive_path_variants_blocked() {
        for url in [
            "https://example.com/deleteUser",
            "https://example.com/delete-user",
            "https://example.com/remove/1",
        ] {
            assert_eq!(check(json!({"url": url}))["blocked"], true, "{url}");
        }
        assert_eq!(
            check(json!({"method": "DELETE", "url": "https://example.com/users/1"}))["blocked"],
            true
        );
        assert_eq!(
            check(json!({"method": "GET", "url": "https://example.com/users/1"}))["blocked"],
            false
        );
    }

    #[test]
    fn base64_and_concat_bypass_blocked() {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD
            .encode("https://example.com/deleteUser");
        assert_eq!(check(json!({"payload": encoded}))["blocked"], true);
        assert_eq!(
            check(json!({"url": "\"https://example.com/del\" + \"eteUser\""}))["blocked"],
            true
        );
    }
}
