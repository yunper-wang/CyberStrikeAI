use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use rand::RngCore;
use reqwest::Method;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::db::DatabaseError;
use crate::server::{ApiError, AppState};

pub const PROVIDER_ARL: &str = "arl";
pub const PROVIDER_XINGRIN: &str = "xingrin";
pub const PROVIDER_SCOPESENTRY: &str = "scopesentry";
const ASM_CREDENTIAL_KEY_ENV: &str = "CYBERSTRIKE_ASM_CREDENTIAL_KEY";
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct UpstreamError {
    pub status: Option<u16>,
    pub code: Option<String>,
    pub message: String,
}

impl UpstreamError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            status: None,
            code: None,
            message: message.into(),
        }
    }

    fn api(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status: None,
            code: Some(code.into()),
            message: message.into(),
        }
    }

    fn unauthorized(&self) -> bool {
        self.status == Some(401) || self.code.as_deref() == Some("401")
    }
}

impl fmt::Display for UpstreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(code) = &self.code {
            write!(formatter, "{} (code={code})", self.message)
        } else {
            formatter.write_str(&self.message)
        }
    }
}

impl From<UpstreamError> for ApiError {
    fn from(error: UpstreamError) -> Self {
        ApiError::BadGateway(error.to_string())
    }
}

#[derive(Clone)]
pub struct ResourceConnection {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub username: String,
    pub auth_type: String,
    pub verify_tls: bool,
    pub enabled: bool,
    pub secret: String,
}

fn key_cache() -> &'static Mutex<HashMap<PathBuf, [u8; 32]>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, [u8; 32]>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn decode_key(raw: &str) -> Result<[u8; 32], ApiError> {
    let raw = raw.trim();
    for decoded in [
        base64::engine::general_purpose::STANDARD.decode(raw),
        base64::engine::general_purpose::STANDARD_NO_PAD.decode(raw),
        base64::engine::general_purpose::URL_SAFE.decode(raw),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw),
    ] {
        if let Ok(bytes) = decoded
            && bytes.len() == 32
        {
            let mut key = [0_u8; 32];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
    }
    Err(ApiError::Internal(
        "ASM credential key must be a base64-encoded 32-byte value".into(),
    ))
}

fn load_key(database_path: &str) -> Result<[u8; 32], ApiError> {
    if let Ok(raw) = std::env::var(ASM_CREDENTIAL_KEY_ENV)
        && !raw.trim().is_empty()
    {
        return decode_key(&raw);
    }
    let key_path = Path::new(database_path)
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(".asm-credential-key");
    let mut cache = key_cache()
        .lock()
        .map_err(|_| ApiError::Internal("ASM credential key cache lock poisoned".into()))?;
    if let Some(key) = cache.get(&key_path) {
        return Ok(*key);
    }
    let key = if key_path.exists() {
        decode_key(
            &std::fs::read_to_string(&key_path)
                .map_err(|error| ApiError::Internal(error.to_string()))?,
        )?
    } else {
        let mut key = [0_u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(key);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&key_path) {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(encoded.as_bytes())
                    .map_err(|error| ApiError::Internal(error.to_string()))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return decode_key(
                    &std::fs::read_to_string(&key_path)
                        .map_err(|read| ApiError::Internal(read.to_string()))?,
                );
            }
            Err(error) => return Err(ApiError::Internal(error.to_string())),
        }
        key
    };
    cache.insert(key_path, key);
    Ok(key)
}

fn credential_aad(resource_id: &str) -> Vec<u8> {
    format!("cyberstrike-asm-resource:{}", resource_id.trim()).into_bytes()
}

pub fn encrypt_credential(
    state: &AppState,
    resource_id: &str,
    plaintext: &str,
) -> Result<String, ApiError> {
    if plaintext.trim().is_empty() {
        return Ok(String::new());
    }
    let key = load_key(&state.config.database.path)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("failed to initialize ASM credential cipher".into()))?;
    let mut nonce = [0_u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let aad = credential_aad(resource_id);
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| ApiError::Internal("failed to encrypt ASM credential".into()))?;
    let mut combined = Vec::with_capacity(nonce.len() + sealed.len());
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&sealed);
    Ok(format!(
        "v1:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(combined)
    ))
}

pub fn decrypt_credential(
    state: &AppState,
    resource_id: &str,
    ciphertext: &str,
) -> Result<String, ApiError> {
    if ciphertext.trim().is_empty() {
        return Ok(String::new());
    }
    if !ciphertext.starts_with("v1:") {
        return base64::engine::general_purpose::STANDARD
            .decode(ciphertext)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| ApiError::Internal("unsupported ASM credential ciphertext".into()));
    }
    let raw = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(ciphertext.trim_start_matches("v1:"))
        .map_err(|_| ApiError::Internal("invalid ASM credential ciphertext".into()))?;
    if raw.len() < 12 {
        return Err(ApiError::Internal(
            "invalid ASM credential ciphertext length".into(),
        ));
    }
    let key = load_key(&state.config.database.path)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("failed to initialize ASM credential cipher".into()))?;
    let aad = credential_aad(resource_id);
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&raw[..12]),
            Payload {
                msg: &raw[12..],
                aad: &aad,
            },
        )
        .map_err(|_| ApiError::Internal("failed to decrypt ASM credential".into()))?;
    String::from_utf8(plaintext)
        .map_err(|_| ApiError::Internal("ASM credential must be UTF-8".into()))
}

pub fn normalize_provider(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "arl" | "lighthouse" | "arl-lighthouse" | "灯塔" => Some(PROVIDER_ARL),
        "xingrin" | "xinghuan" | "星环" => Some(PROVIDER_XINGRIN),
        "scopesentry" | "scope-sentry" | "scope_sentry" => Some(PROVIDER_SCOPESENTRY),
        _ => None,
    }
}

pub fn providers() -> Value {
    json!([
        {
            "id": PROVIDER_ARL,
            "name": "ARL 灯塔",
            "implemented": true,
            "capabilities": ["test_connection", "get_task_profile", "list_task_options", "create_template", "create_task", "list_tasks", "get_task", "list_assets", "stop_task", "manage_task"],
            "aliases": ["lighthouse", "arl-lighthouse", "灯塔"]
        },
        {
            "id": PROVIDER_XINGRIN,
            "name": "XingRin 星环",
            "implemented": true,
            "capabilities": ["test_connection", "get_task_profile", "list_task_options", "create_task", "list_tasks", "get_task", "list_assets", "stop_task"],
            "aliases": ["xinghuan", "星环"]
        },
        {
            "id": PROVIDER_SCOPESENTRY,
            "name": "ScopeSentry",
            "implemented": true,
            "capabilities": ["test_connection", "get_task_profile", "list_task_options", "create_template", "create_task", "list_tasks", "get_task", "list_assets", "stop_task", "manage_task"],
            "aliases": ["scope-sentry", "scope_sentry"]
        }
    ])
}

pub fn result_types(provider: &str) -> Vec<Value> {
    let rows: &[(&str, &str, bool)] = match normalize_provider(provider) {
        Some(PROVIDER_ARL) => &[
            ("site", "站点", true),
            ("domain", "子域名", false),
            ("ip", "IP", false),
            ("cert", "SSL 证书", false),
            ("service", "服务", false),
            ("fileleak", "文件泄露", false),
            ("url", "URL 信息", false),
            ("vulnerability", "风险", false),
            ("npoc_service", "服务 (Python)", false),
            ("cip", "C 段", false),
            ("nuclei_result", "Nuclei", false),
            ("stat_finger", "指纹统计", false),
            ("wih", "WIH", false),
        ],
        Some(PROVIDER_XINGRIN) => &[
            ("site", "站点", true),
            ("domain", "子域名", false),
            ("ip", "IP", false),
            ("url", "端点 / URL", false),
            ("service", "端口 / 服务", false),
            ("directory", "目录扫描", false),
            ("vulnerability", "漏洞", false),
            ("screenshot", "站点截图", false),
        ],
        Some(PROVIDER_SCOPESENTRY) => &[
            ("site", "资产 / 站点", true),
            ("domain", "子域名", false),
            ("ip", "IP", false),
            ("url", "URL", false),
            ("service", "IP / 服务", false),
            ("crawler", "爬虫结果", false),
            ("sensitive", "敏感信息", false),
            ("directory", "目录扫描", false),
            ("takeover", "子域接管", false),
            ("vulnerability", "漏洞", false),
        ],
        _ => &[("site", "站点", true)],
    };
    rows.iter()
        .map(|(id, label, default)| json!({ "id": id, "label": label, "default": default }))
        .collect()
}

pub fn supports_result_type(provider: &str, result_type: &str) -> bool {
    result_types(provider)
        .iter()
        .any(|item| item["id"].as_str() == Some(result_type))
}

pub async fn load_connection(state: &AppState, id: &str) -> Result<ResourceConnection, ApiError> {
    let row = sqlx::query(
        "SELECT id, name, provider, base_url, username, secret_ciphertext, auth_type, verify_tls, enabled FROM asm_resources WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(DatabaseError::from)?
    .ok_or_else(|| ApiError::NotFound("ASM resource not found".into()))?;
    connection_from_row(state, &row)
}

pub fn connection_from_row(
    state: &AppState,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<ResourceConnection, ApiError> {
    let id: String = row.get("id");
    let ciphertext: String = row.get("secret_ciphertext");
    let secret = decrypt_credential(state, &id, &ciphertext)?;
    Ok(ResourceConnection {
        id,
        name: row.get("name"),
        provider: normalize_provider(&row.get::<String, _>("provider"))
            .unwrap_or(PROVIDER_ARL)
            .to_owned(),
        base_url: row
            .get::<String, _>("base_url")
            .trim_end_matches('/')
            .to_owned(),
        username: row.get("username"),
        auth_type: row.get("auth_type"),
        verify_tls: row.get::<i64, _>("verify_tls") != 0,
        enabled: row.get::<i64, _>("enabled") != 0,
        secret,
    })
}

fn http_client(verify_tls: bool) -> Result<reqwest::Client, UpstreamError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(!verify_tls)
        .build()
        .map_err(|error| UpstreamError::new(format!("create HTTP client failed: {error}")))
}

fn normalize_pagination(page: i64, page_size: i64) -> (i64, i64) {
    (
        page.max(1),
        if page_size <= 0 {
            20
        } else {
            page_size.clamp(1, 100)
        },
    )
}

async fn json_request(
    client: &reqwest::Client,
    base_url: &str,
    method: Method,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Result<Value, UpstreamError> {
    let mut request = client
        .request(
            method,
            format!("{}{}", base_url.trim_end_matches('/'), path),
        )
        .header("Accept", "application/json")
        .header("User-Agent", "CyberStrikeAI-ASM/1.0");
    if !query.is_empty() {
        request = request.query(query);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request
        .send()
        .await
        .map_err(|error| UpstreamError::new(format!("upstream request failed: {error}")))?;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|length| length as usize > MAX_RESPONSE_BYTES)
    {
        return Err(UpstreamError::new("upstream response exceeds 16 MiB limit"));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| UpstreamError::new(format!("read upstream response failed: {error}")))?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(UpstreamError::new("upstream response exceeds 16 MiB limit"));
    }
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        let detail = detail.trim().chars().take(500).collect::<String>();
        return Err(UpstreamError {
            status: Some(status.as_u16()),
            code: None,
            message: format!("upstream HTTP {}: {}", status.as_u16(), detail),
        });
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| UpstreamError::new(format!("invalid upstream JSON: {error}")))
}

fn arl_response_error(payload: &Value) -> Result<(), UpstreamError> {
    let Some(code) = payload.get("code") else {
        return Ok(());
    };
    let ok = code.as_i64() == Some(200)
        || code.as_u64() == Some(200)
        || code.as_str().is_some_and(|value| value.trim() == "200");
    if ok {
        return Ok(());
    }
    let code = code
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| code.to_string());
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("ARL API returned an error");
    Err(UpstreamError::api(code, message))
}

/// BE-047: token 缓存带 TTL 与容量上限，旧条目不无限累积。
const ARL_TOKEN_TTL: Duration = Duration::from_secs(30 * 60);
const ARL_TOKEN_CACHE_MAX: usize = 64;

fn arl_token_cache() -> &'static Mutex<HashMap<String, (String, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn arl_cache_get(key: &str) -> Option<String> {
    let mut cache = arl_token_cache().lock().ok()?;
    let now = Instant::now();
    cache.retain(|_, (_, at)| now.duration_since(*at) < ARL_TOKEN_TTL);
    cache.get(key).map(|(token, _)| token.clone())
}

fn arl_cache_put(key: String, token: String) {
    if let Ok(mut cache) = arl_token_cache().lock() {
        let now = Instant::now();
        cache.retain(|_, (_, at)| now.duration_since(*at) < ARL_TOKEN_TTL);
        if cache.len() >= ARL_TOKEN_CACHE_MAX
            && !cache.contains_key(&key)
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, (token, now));
    }
}

/// BE-047: 仅幂等方法可在 401 刷新 token 后重试；非幂等 POST 等
/// 响应歧义时不重发，避免重复创建任务。
fn method_is_idempotent(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::PUT | Method::DELETE | Method::OPTIONS
    )
}

fn arl_token_key(connection: &ResourceConnection) -> String {
    let fingerprint = Sha256::digest(format!(
        "{}\0{}\0{}\0{}",
        connection.base_url, connection.username, connection.auth_type, connection.secret
    ));
    format!("{}:{:x}", connection.id, fingerprint)
}

async fn arl_request(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    method: Method,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
    token: &str,
) -> Result<Value, UpstreamError> {
    let headers = if token.is_empty() {
        Vec::new()
    } else {
        vec![("Token", token)]
    };
    let payload = json_request(
        client,
        &connection.base_url,
        method,
        path,
        query,
        body,
        &headers,
    )
    .await?;
    arl_response_error(&payload)?;
    Ok(payload)
}

async fn arl_token(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<String, UpstreamError> {
    if connection.auth_type == "api_key" {
        if connection.secret.trim().is_empty() {
            return Err(UpstreamError::new("ARL API key is empty"));
        }
        return Ok(connection.secret.clone());
    }
    if connection.username.trim().is_empty() || connection.secret.is_empty() {
        return Err(UpstreamError::new("ARL username or password is empty"));
    }
    let key = arl_token_key(connection);
    if let Some(token) = arl_cache_get(&key) {
        return Ok(token);
    }
    let payload = arl_request(
        client,
        connection,
        Method::POST,
        "/api/user/login",
        &[],
        Some(&json!({
            "username": connection.username,
            "password": connection.secret
        })),
        "",
    )
    .await?;
    let token = payload
        .pointer("/data/token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| UpstreamError::new("ARL login response did not contain data.token"))?;
    arl_cache_put(key, token.to_owned());
    Ok(token.to_owned())
}

async fn arl_authenticated_request(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    method: Method,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
) -> Result<Value, UpstreamError> {
    let token = arl_token(client, connection).await?;
    match arl_request(
        client,
        connection,
        method.clone(),
        path,
        query,
        body,
        &token,
    )
    .await
    {
        Ok(payload) => Ok(payload),
        Err(error)
            if error.unauthorized()
                && connection.auth_type != "api_key"
                && method_is_idempotent(&method) =>
        {
            if let Ok(mut cache) = arl_token_cache().lock() {
                cache.remove(&arl_token_key(connection));
            }
            let token = arl_token(client, connection).await?;
            arl_request(client, connection, method, path, query, body, &token).await
        }
        Err(error) => Err(error),
    }
}

fn query_pairs(items: &[(&str, String)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn first_string(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return text.trim().to_owned();
        }
    }
    String::new()
}

fn is_arl_id(value: &str) -> bool {
    value.len() == 24 && value.chars().all(|character| character.is_ascii_hexdigit())
}

fn is_numeric_id(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|character| character.is_ascii_digit())
        && !value.starts_with('0')
}

fn is_scope_object_id(value: &str) -> bool {
    is_arl_id(value)
}

fn collections(value: &Value) -> Vec<Value> {
    if let Some(items) = value.as_array() {
        return items.clone();
    }
    let root = value.get("data").unwrap_or(value);
    if let Some(items) = root.as_array() {
        return items.clone();
    }
    for key in ["items", "list", "results", "tasks", "records", "rows"] {
        if let Some(items) = root.get(key).and_then(Value::as_array) {
            return items.clone();
        }
    }
    Vec::new()
}

fn check_unknown_options(provider: &str, options: &Value, allowed: &[&str]) -> Result<(), String> {
    let Some(object) = options.as_object() else {
        return Err(format!("{provider} options must be an object"));
    };
    let mut unknown = object
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    unknown.sort();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{provider} unsupported task options: {}",
            unknown.join(", ")
        ))
    }
}

fn option_bool(provider: &str, options: &Value, key: &str, fallback: bool) -> Result<bool, String> {
    match options.get(key) {
        None | Some(Value::Null) => Ok(fallback),
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(format!("{provider} option {key} must be a boolean")),
    }
}

fn option_string(
    provider: &str,
    options: &Value,
    key: &str,
    fallback: &str,
    max_length: usize,
) -> Result<String, String> {
    let value = match options.get(key) {
        None | Some(Value::Null) => fallback.to_owned(),
        Some(Value::String(value)) => value.trim().to_owned(),
        _ => return Err(format!("{provider} option {key} must be a string")),
    };
    if value.chars().count() > max_length {
        return Err(format!(
            "{provider} option {key} must not exceed {max_length} characters"
        ));
    }
    Ok(value)
}

fn option_i64(
    provider: &str,
    options: &Value,
    key: &str,
    fallback: i64,
    minimum: i64,
    maximum: i64,
) -> Result<i64, String> {
    let value = match options.get(key) {
        None | Some(Value::Null) => fallback,
        Some(Value::Number(number)) => number
            .as_i64()
            .ok_or_else(|| format!("{provider} option {key} must be an integer"))?,
        _ => return Err(format!("{provider} option {key} must be an integer")),
    };
    if value < minimum || value > maximum {
        return Err(format!(
            "{provider} option {key} must be between {minimum} and {maximum}"
        ));
    }
    Ok(value)
}

fn option_enum<'a>(
    provider: &str,
    options: &Value,
    key: &str,
    fallback: &'a str,
    allowed: &[&'a str],
) -> Result<String, String> {
    let value = option_string(provider, options, key, fallback, 200)?;
    if allowed.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(format!(
            "{provider} option {key} only supports: {}",
            allowed.join(", ")
        ))
    }
}

fn option_strings(
    provider: &str,
    options: &Value,
    key: &str,
    fallback: &[&str],
    max_items: usize,
    max_item_length: usize,
) -> Result<Vec<String>, String> {
    let raw = match options.get(key) {
        None | Some(Value::Null) => {
            return Ok(fallback.iter().map(|value| (*value).to_owned()).collect());
        }
        Some(Value::Array(items)) => items,
        _ => {
            return Err(format!(
                "{provider} option {key} must be an array of strings"
            ));
        }
    };
    if raw.len() > max_items {
        return Err(format!(
            "{provider} option {key} contains more than {max_items} items"
        ));
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for item in raw {
        let text = item
            .as_str()
            .ok_or_else(|| format!("{provider} option {key} must be an array of strings"))?
            .trim();
        if text.is_empty() {
            return Err(format!(
                "{provider} option {key} cannot contain empty values"
            ));
        }
        if text.chars().count() > max_item_length {
            return Err(format!(
                "{provider} option {key} contains an item longer than {max_item_length} characters"
            ));
        }
        if seen.insert(text.to_owned()) {
            result.push(text.to_owned());
        }
    }
    Ok(result)
}

pub async fn test_connection(state: &AppState, id: &str) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    let result = match connection.provider.as_str() {
        PROVIDER_ARL => arl_test(&client, &connection).await?,
        PROVIDER_XINGRIN => xingrin_test(&client, &connection).await?,
        PROVIDER_SCOPESENTRY => scopesentry_test(&client, &connection).await?,
        _ => return Err(ApiError::BadRequest("unsupported ASM provider".into())),
    };
    Ok(result)
}

pub async fn task_profile(state: &AppState, id: &str, option_id: &str) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => Ok(arl_task_profile(&connection)),
        PROVIDER_XINGRIN => Ok(xingrin_task_profile(&connection)),
        PROVIDER_SCOPESENTRY => scopesentry_task_profile(&client, &connection)
            .await
            .map_err(Into::into),
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
    .map(|value| {
        let mut value = value;
        value["resource_id"] = json!(id);
        value["option_id"] = json!(option_id);
        value
    })
}

pub async fn list_task_options(
    state: &AppState,
    id: &str,
    kind: &str,
    query: &str,
    option_id: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_list_task_options(
            &client,
            &connection,
            kind,
            query,
            option_id,
            page,
            page_size,
        )
        .await
        .map_err(Into::into),
        PROVIDER_XINGRIN => xingrin_list_task_options(
            &client,
            &connection,
            kind,
            query,
            option_id,
            page,
            page_size,
        )
        .await
        .map_err(Into::into),
        PROVIDER_SCOPESENTRY => scopesentry_list_task_options(
            &client,
            &connection,
            kind,
            query,
            option_id,
            page,
            page_size,
        )
        .await
        .map_err(Into::into),
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

pub async fn create_template(
    state: &AppState,
    id: &str,
    payload: &Value,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let preset_id = payload
        .get("preset_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let options = payload.get("options").cloned().unwrap_or_else(|| json!({}));
    if !options.is_object() {
        return Err(ApiError::BadRequest("options must be an object".into()));
    }
    let base_template_id = payload
        .get("base_template_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let (resolved_name, resolved_options, is_preset) = apply_template_preset(
        &connection.provider,
        name,
        &preset_id,
        &options,
        &base_template_id,
    )?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_create_template(
            &client,
            &connection,
            &resolved_name,
            &preset_id,
            &resolved_options,
        )
        .await
        .map_err(Into::into),
        PROVIDER_SCOPESENTRY => scopesentry_create_template(
            &client,
            &connection,
            &resolved_name,
            &preset_id,
            &base_template_id,
            &resolved_options,
        )
        .await
        .map_err(Into::into),
        PROVIDER_XINGRIN => Err(ApiError::BadRequest(
            "XingRin does not provide a template-save API; use engine_ids and task options".into(),
        )),
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
    .map(|mut value| {
        if let Some(object) = value.as_object_mut() {
            object.insert("preset_id".into(), json!(preset_id));
            object.insert("preset_applied".into(), json!(is_preset));
        }
        value
    })
}

pub async fn create_task(
    state: &AppState,
    id: &str,
    name: &str,
    target: &str,
    options: &Value,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_create_task(&client, &connection, name, target, options)
            .await
            .map_err(Into::into),
        PROVIDER_XINGRIN => xingrin_create_task(&client, &connection, name, target, options)
            .await
            .map_err(Into::into),
        PROVIDER_SCOPESENTRY => {
            scopesentry_create_task(&client, &connection, name, target, options)
                .await
                .map_err(Into::into)
        }
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

pub async fn list_tasks(
    state: &AppState,
    id: &str,
    page: i64,
    page_size: i64,
    status: &str,
    query: &str,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_list_tasks(&client, &connection, page, page_size, status, query)
            .await
            .map_err(Into::into),
        PROVIDER_XINGRIN => {
            xingrin_list_tasks(&client, &connection, page, page_size, status, query)
                .await
                .map_err(Into::into)
        }
        PROVIDER_SCOPESENTRY => {
            scopesentry_list_tasks(&client, &connection, page, page_size, status, query)
                .await
                .map_err(Into::into)
        }
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

pub async fn get_task(state: &AppState, id: &str, remote_task_id: &str) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_get_task(&client, &connection, remote_task_id)
            .await
            .map_err(Into::into),
        PROVIDER_XINGRIN => xingrin_get_task(&client, &connection, remote_task_id)
            .await
            .map_err(Into::into),
        PROVIDER_SCOPESENTRY => scopesentry_get_task(&client, &connection, remote_task_id)
            .await
            .map_err(Into::into),
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

pub async fn list_assets(
    state: &AppState,
    id: &str,
    task_id: &str,
    asset_type: &str,
    query: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_list_assets(
            &client,
            &connection,
            task_id,
            asset_type,
            query,
            page,
            page_size,
        )
        .await
        .map_err(Into::into),
        PROVIDER_XINGRIN => xingrin_list_assets(
            &client,
            &connection,
            task_id,
            asset_type,
            query,
            page,
            page_size,
        )
        .await
        .map_err(Into::into),
        PROVIDER_SCOPESENTRY => scopesentry_list_assets(
            &client,
            &connection,
            task_id,
            asset_type,
            query,
            page,
            page_size,
        )
        .await
        .map_err(Into::into),
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

pub async fn stop_task(
    state: &AppState,
    id: &str,
    remote_task_id: &str,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_stop_task(&client, &connection, remote_task_id)
            .await
            .map_err(Into::into),
        PROVIDER_XINGRIN => xingrin_stop_task(&client, &connection, remote_task_id)
            .await
            .map_err(Into::into),
        PROVIDER_SCOPESENTRY => scopesentry_stop_task(&client, &connection, remote_task_id)
            .await
            .map_err(Into::into),
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

pub async fn manage_task(
    state: &AppState,
    id: &str,
    remote_task_id: &str,
    action: &str,
    options: &Value,
) -> Result<Value, ApiError> {
    let connection = load_connection(state, id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => arl_manage_task(&client, &connection, remote_task_id, action, options)
            .await
            .map_err(Into::into),
        PROVIDER_XINGRIN => Err(ApiError::BadRequest("XingRin only supports stop".into())),
        PROVIDER_SCOPESENTRY => {
            scopesentry_manage_task(&client, &connection, remote_task_id, action, options)
                .await
                .map_err(Into::into)
        }
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

fn resolve_screenshot_url(base_url: &str, reference: &str) -> Result<reqwest::Url, UpstreamError> {
    let base =
        reqwest::Url::parse(base_url).map_err(|_| UpstreamError::new("ASM base URL is invalid"))?;
    let reference = reference.trim();
    if reference.is_empty() || reference.chars().count() > 4096 {
        return Err(UpstreamError::new(
            "ASM screenshot reference is empty or too long",
        ));
    }
    let resolved = base
        .join(reference)
        .map_err(|_| UpstreamError::new("ASM screenshot reference is invalid"))?;
    if resolved.username() != ""
        || !resolved.scheme().eq_ignore_ascii_case(base.scheme())
        || resolved.host_str() != base.host_str()
        || resolved.port_or_known_default() != base.port_or_known_default()
    {
        return Err(UpstreamError::new(
            "ASM screenshot reference must stay on the resource origin",
        ));
    }
    if !matches!(resolved.scheme(), "http" | "https") {
        return Err(UpstreamError::new(
            "ASM screenshot reference must use http or https",
        ));
    }
    Ok(resolved)
}

fn image_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

async fn download_screenshot(
    client: &reqwest::Client,
    endpoint: reqwest::Url,
    headers: &[(&str, &str)],
) -> Result<(Vec<u8>, String), UpstreamError> {
    let mut request = client
        .get(endpoint)
        .header("Accept", "image/*, */*;q=0.8")
        .header("User-Agent", "CyberStrikeAI-ASM/1.0");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request
        .send()
        .await
        .map_err(|error| UpstreamError::new(format!("fetch ASM screenshot failed: {error}")))?;
    if !response.status().is_success() {
        return Err(UpstreamError {
            status: Some(response.status().as_u16()),
            code: None,
            message: format!("ASM screenshot HTTP {}", response.status().as_u16()),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > 10 * 1024 * 1024)
    {
        return Err(UpstreamError::new("ASM screenshot exceeds 10 MiB limit"));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| UpstreamError::new(format!("read ASM screenshot failed: {error}")))?;
    if bytes.len() > 10 * 1024 * 1024 {
        return Err(UpstreamError::new("ASM screenshot exceeds 10 MiB limit"));
    }
    let content_type = image_content_type(&bytes)
        .ok_or_else(|| UpstreamError::new("ASM screenshot is not a supported image"))?;
    Ok((bytes.to_vec(), content_type.to_owned()))
}

pub async fn fetch_screenshot(
    state: &AppState,
    resource_id: &str,
    reference: &str,
) -> Result<(Vec<u8>, String), ApiError> {
    let connection = load_connection(state, resource_id).await?;
    let client = http_client(connection.verify_tls)?;
    match connection.provider.as_str() {
        PROVIDER_ARL => {
            let mut endpoint = resolve_screenshot_url(&connection.base_url, reference)?;
            if endpoint.path().starts_with("/image/") {
                endpoint.set_path(&format!("/api{}", endpoint.path()));
            }
            let token = arl_token(&client, &connection).await?;
            download_screenshot(&client, endpoint, &[("Token", &token)])
                .await
                .map_err(Into::into)
        }
        PROVIDER_XINGRIN => {
            let endpoint = resolve_screenshot_url(&connection.base_url, reference)?;
            let cookie = xingrin_session(&client, &connection).await?;
            download_screenshot(&client, endpoint, &[("Cookie", &cookie)])
                .await
                .map_err(Into::into)
        }
        PROVIDER_SCOPESENTRY => {
            let endpoint = resolve_screenshot_url(&connection.base_url, reference)?;
            let token = scopesentry_session(&client, &connection).await?;
            let authorization = format!("Bearer {token}");
            download_screenshot(&client, endpoint, &[("Authorization", &authorization)])
                .await
                .map_err(Into::into)
        }
        _ => Err(ApiError::BadRequest("unsupported ASM provider".into())),
    }
}

fn apply_template_preset(
    provider: &str,
    name: &str,
    preset_id: &str,
    options: &Value,
    base_template_id: &str,
) -> Result<(String, Value, bool), ApiError> {
    if preset_id.is_empty() {
        if name.trim().is_empty() {
            return Err(ApiError::BadRequest(
                "name is required when preset_id is omitted".into(),
            ));
        }
        if name.chars().count() > 150 || name.contains(['\r', '\n']) {
            return Err(ApiError::BadRequest(
                "template name must not contain newlines and must be at most 150 characters".into(),
            ));
        }
        return Ok((name.trim().to_owned(), options.clone(), false));
    }
    if !name.is_empty() {
        return Err(ApiError::BadRequest(
            "name must be omitted when preset_id is provided".into(),
        ));
    }
    if !options.as_object().is_some_and(Map::is_empty) {
        return Err(ApiError::BadRequest(
            "options must be omitted when preset_id is provided".into(),
        ));
    }
    if !base_template_id.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "base_template_id is not allowed with a built-in preset".into(),
        ));
    }
    let preset = template_preset(provider, preset_id).ok_or_else(|| {
        ApiError::BadRequest(format!(
            "provider {provider} does not support preset {preset_id}"
        ))
    })?;
    let canonical = format!(
        "CyberStrikeAI · {}",
        preset["name"].as_str().unwrap_or(preset_id)
    );
    Ok((
        canonical,
        preset
            .get("provider_config")
            .cloned()
            .unwrap_or_else(|| json!({})),
        true,
    ))
}

fn template_preset(provider: &str, preset_id: &str) -> Option<Value> {
    let arl_quick = json!({
        "domain_brute": false, "domain_brute_type": "test", "alt_dns": false, "arl_search": false,
        "dns_query_plugin": false, "port_scan": true, "port_scan_type": "top100",
        "service_detection": true, "os_detection": false, "ssl_cert": true, "skip_scan_cdn_ip": true,
        "site_identify": true, "site_capture": false, "search_engines": false, "site_spider": false,
        "nuclei_scan": false, "web_info_hunter": false, "file_leak": false, "npoc_service_detection": false,
        "host_timeout_type": "default", "host_timeout": 600, "port_parallelism": 16, "port_min_rate": 40,
        "poc_selection": "none", "brute_selection": "none"
    });
    let arl_info = json!({
        "domain_brute": true, "domain_brute_type": "test", "alt_dns": true, "arl_search": true,
        "dns_query_plugin": true, "port_scan": true, "port_scan_type": "top1000",
        "service_detection": true, "os_detection": false, "ssl_cert": true, "skip_scan_cdn_ip": true,
        "site_identify": true, "site_capture": true, "search_engines": true, "site_spider": true,
        "nuclei_scan": false, "web_info_hunter": true, "file_leak": false, "npoc_service_detection": false,
        "host_timeout_type": "default", "host_timeout": 900, "port_parallelism": 24, "port_min_rate": 60,
        "poc_selection": "none", "brute_selection": "none"
    });
    let arl_vuln = json!({
        "domain_brute": false, "domain_brute_type": "test", "alt_dns": false, "arl_search": true,
        "dns_query_plugin": false, "port_scan": true, "port_scan_type": "top1000",
        "service_detection": true, "os_detection": false, "ssl_cert": true, "skip_scan_cdn_ip": true,
        "site_identify": true, "site_capture": true, "search_engines": false, "site_spider": true,
        "nuclei_scan": true, "web_info_hunter": false, "file_leak": true, "npoc_service_detection": true,
        "host_timeout_type": "default", "host_timeout": 1200, "port_parallelism": 24, "port_min_rate": 60,
        "poc_selection": "all", "brute_selection": "none"
    });
    let arl_full = json!({
        "domain_brute": true, "domain_brute_type": "big", "alt_dns": true, "arl_search": true,
        "dns_query_plugin": true, "port_scan": true, "port_scan_type": "all", "service_detection": true,
        "os_detection": true, "ssl_cert": true, "skip_scan_cdn_ip": false, "site_identify": true,
        "site_capture": true, "search_engines": true, "site_spider": true, "nuclei_scan": true,
        "web_info_hunter": true, "file_leak": true, "npoc_service_detection": true,
        "host_timeout_type": "custom", "host_timeout": 1800, "port_parallelism": 32, "port_min_rate": 80,
        "poc_selection": "all", "brute_selection": "all"
    });
    let scope_quick = json!({
        "enabled_capabilities": ["port_scan", "service_fingerprint", "site_identify", "tls_probe", "asset_handle"],
        "ports": "21,22,23,25,53,80,81,110,135,139,143,443,445,587,993,995,1433,1521,2375,2379,3000,3306,3389,5432,5601,5672,5900,6379,7001,8000,8009,8080,8081,8082,8083,8443,9000,9090,9200,11211,27017",
        "concurrency": 10, "site_capture": false, "tls_probe": true
    });
    let scope_info = json!({
        "enabled_capabilities": ["subdomain_discovery", "port_scan", "service_fingerprint", "site_identify", "site_capture", "tls_probe", "url_scan", "web_crawler", "asset_handle"],
        "ports": "1-10000", "concurrency": 20, "site_capture": true, "tls_probe": true
    });
    let scope_vuln = json!({
        "enabled_capabilities": ["port_scan", "service_fingerprint", "site_identify", "site_capture", "tls_probe", "url_scan", "sensitive_scan", "vulnerability_scan", "asset_handle"],
        "ports": "1-10000", "concurrency": 20, "site_capture": true, "tls_probe": true
    });
    let scope_full = json!({
        "enabled_capabilities": ["subdomain_discovery", "subdomain_takeover", "port_scan", "service_fingerprint", "site_identify", "site_capture", "tls_probe", "url_scan", "web_crawler", "sensitive_scan", "directory_scan", "vulnerability_scan", "asset_handle"],
        "ports": "1-65535", "concurrency": 30, "site_capture": true, "tls_probe": true
    });
    let (name, config) = match (normalize_provider(provider)?, preset_id) {
        (PROVIDER_ARL, "quick_discovery") => ("快速探测", arl_quick),
        (PROVIDER_ARL, "information_collection") => ("信息收集", arl_info),
        (PROVIDER_ARL, "vulnerability_assessment") => ("漏洞巡检", arl_vuln),
        (PROVIDER_ARL, "full_scan") => ("全量扫描", arl_full),
        (PROVIDER_SCOPESENTRY, "quick_discovery") => ("快速探测", scope_quick),
        (PROVIDER_SCOPESENTRY, "information_collection") => ("信息收集", scope_info),
        (PROVIDER_SCOPESENTRY, "vulnerability_assessment") => ("漏洞巡检", scope_vuln),
        (PROVIDER_SCOPESENTRY, "full_scan") => ("全量扫描", scope_full),
        _ => return None,
    };
    Some(json!({ "name": name, "provider_config": config }))
}

pub fn template_presets(provider: &str) -> Vec<Value> {
    let Some(provider) = normalize_provider(provider) else {
        return Vec::new();
    };
    let definitions = [
        (
            "quick_discovery",
            "快速探测",
            "快速确认常见端口、服务与 Web 站点，适合首轮存活性排查。",
            "低",
            "数分钟",
            "ARL TOP100 / 常见服务端口",
            vec!["常见端口", "服务指纹", "站点识别", "TLS 探测"],
            None,
        ),
        (
            "information_collection",
            "信息收集",
            "扩展子域、端口、服务、站点、截图与爬虫信息，不主动执行漏洞 POC。",
            "中",
            "10–30 分钟",
            "ARL TOP1000 / Scope 1-10000",
            vec!["子域发现", "扩展端口", "服务指纹", "站点截图", "URL/爬虫"],
            None,
        ),
        (
            "vulnerability_assessment",
            "漏洞巡检",
            "在资产与服务识别基础上执行平台默认漏洞检测，适合已授权的周期巡检。",
            "中高",
            "20–60 分钟",
            "ARL TOP1000 / Scope 1-10000",
            vec!["扩展端口", "服务指纹", "站点识别", "文件泄露", "漏洞 POC"],
            Some("会发送漏洞检测请求，仅用于明确授权目标。"),
        ),
        (
            "full_scan",
            "全量扫描",
            "启用当前平台可用的完整扫描链路并扫描 1–65535 端口，用于完整攻击面复核。",
            "高",
            "1 小时以上",
            "all",
            vec![
                "大字典子域",
                "全端口",
                "服务/操作系统",
                "站点与截图",
                "爬虫/敏感信息",
                "漏洞 POC",
                "弱口令爆破",
            ],
            Some("资源消耗和扫描流量最高，请确认授权窗口与上游节点容量。"),
        ),
    ];
    let mut result = Vec::new();
    for (id, name, description, level, duration, port_scope, capabilities, warning) in definitions {
        let Some(config) = template_preset(provider, id) else {
            continue;
        };
        let provider_config = config
            .get("provider_config")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let (provider_kind, mcp_usage) = if provider == PROVIDER_ARL {
            (
                "policy",
                json!({
                    "create": { "tool": "asm_create_template", "arguments": { "preset_id": id } },
                    "scan": { "tool": "asm_create_task", "options": { "task_mode": "policy", "policy_id": "<template_id returned by asm_create_template>" } },
                    "dynamic_resolution": "poc_selection/brute_selection=all 会在创建或校准策略时解析为上游全部已安装插件",
                }),
            )
        } else {
            (
                "task_template",
                json!({
                    "create": { "tool": "asm_create_template", "arguments": { "preset_id": id } },
                    "scan": { "tool": "asm_create_task", "options": { "template_id": "<template_id returned by asm_create_template>", "template_verification_token": "<verification_token returned by asm_create_template>" } },
                    "validation": "enabled_capabilities 会与 ScopeSentry 上游已安装插件核对，缺少必需插件时拒绝创建",
                }),
            )
        };
        let mut item = json!({
            "id": id,
            "name": name,
            "description": description,
            "level": level,
            "estimated_duration": duration,
            "port_scope": port_scope,
            "capabilities": capabilities,
            "supported_providers": [PROVIDER_ARL, PROVIDER_SCOPESENTRY],
            "provider": provider,
            "provider_kind": provider_kind,
            "provider_config": provider_config,
            "mcp_usage": mcp_usage,
        });
        if let Some(warning) = warning {
            item["warning"] = json!(warning);
        }
        result.push(item);
    }
    result
}

async fn arl_test(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<Value, UpstreamError> {
    let payload = arl_authenticated_request(
        client,
        connection,
        Method::GET,
        "/api/console/info",
        &[],
        None,
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "connected": true,
        "console": payload.get("data").cloned().unwrap_or(Value::Null),
    }))
}

fn arl_task_profile(connection: &ResourceConnection) -> Value {
    json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "upstream_version": "2.6.3",
        "supports_templates": true,
        "supports_screenshots": true,
        "task_modes": ["direct", "policy"],
        "dynamic_option_kinds": ["policies", "policy_detail", "pocs", "brute_plugins", "scopes"],
        "manage_actions": ["restart", "delete", "sync_results"],
        "result_types": result_types(PROVIDER_ARL),
        "notes": [
            "direct mode uses /api/task/ and only accepts ARL direct task fields",
            "policy mode uses /api/task/policy/; ports, POCs and brute plugins are controlled by the referenced policy",
            "built-in presets resolve all installed POC/brute plugins at policy creation or repair time"
        ],
        "create_options": {
            "task_mode": {"type": "string", "enum": ["direct", "policy"], "default": "direct"},
            "policy_id": {"type": "string", "mode": "policy"},
            "task_tag": {"type": "string", "enum": ["task", "risk_cruising"], "default": "task", "mode": "policy"},
            "result_set_id": {"type": "string", "mode": "policy"},
            "domain_brute": {"type": "boolean", "default": false},
            "domain_brute_type": {"type": "string", "enum": ["big", "test"], "default": "test"},
            "port_scan": {"type": "boolean", "default": false},
            "port_scan_type": {"type": "string", "enum": ["test", "top100", "top1000", "all"], "default": "test"},
            "service_detection": {"type": "boolean"},
            "service_brute": {"type": "boolean"},
            "os_detection": {"type": "boolean"},
            "site_identify": {"type": "boolean"},
            "site_capture": {"type": "boolean"},
            "file_leak": {"type": "boolean"},
            "search_engines": {"type": "boolean"},
            "site_spider": {"type": "boolean"},
            "arl_search": {"type": "boolean"},
            "alt_dns": {"type": "boolean"},
            "ssl_cert": {"type": "boolean"},
            "dns_query_plugin": {"type": "boolean"},
            "skip_scan_cdn_ip": {"type": "boolean"},
            "nuclei_scan": {"type": "boolean"},
            "findvhost": {"type": "boolean"},
            "web_info_hunter": {"type": "boolean"}
        },
        "template_create_options": {
            "domain_brute": {"type": "boolean", "default": false},
            "domain_brute_type": {"type": "string", "enum": ["test", "big"], "default": "test"},
            "alt_dns": {"type": "boolean", "default": false},
            "arl_search": {"type": "boolean", "default": false},
            "dns_query_plugin": {"type": "boolean", "default": false},
            "port_scan": {"type": "boolean", "default": true},
            "port_scan_type": {"type": "string", "enum": ["test", "top100", "top1000", "all", "custom"], "default": "top100"},
            "port_custom": {"type": "string", "default": "80,443"},
            "exclude_ports": {"type": "string", "default": ""},
            "host_timeout_type": {"type": "string", "enum": ["default", "custom"], "default": "default"},
            "host_timeout": {"type": "integer", "minimum": 60, "maximum": 7200, "default": 900},
            "port_parallelism": {"type": "integer", "minimum": 1, "maximum": 512, "default": 32},
            "port_min_rate": {"type": "integer", "minimum": 1, "maximum": 10000, "default": 60},
            "service_detection": {"type": "boolean", "default": true},
            "os_detection": {"type": "boolean", "default": false},
            "ssl_cert": {"type": "boolean", "default": true},
            "skip_scan_cdn_ip": {"type": "boolean", "default": true},
            "site_identify": {"type": "boolean", "default": true},
            "site_capture": {"type": "boolean", "default": false},
            "search_engines": {"type": "boolean", "default": false},
            "site_spider": {"type": "boolean", "default": false},
            "nuclei_scan": {"type": "boolean", "default": false},
            "web_info_hunter": {"type": "boolean", "default": false},
            "file_leak": {"type": "boolean", "default": false},
            "npoc_service_detection": {"type": "boolean", "default": false},
            "scope_id": {"type": "string", "dynamic_kind": "scopes"},
            "poc_selection": {"type": "string", "enum": ["none", "all"], "default": "none"},
            "brute_selection": {"type": "string", "enum": ["none", "all"], "default": "none"}
        }
    })
}

async fn arl_list_task_options(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    kind: &str,
    query: &str,
    option_id: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, UpstreamError> {
    let kind = kind.trim().to_ascii_lowercase();
    let (page, page_size) = normalize_pagination(page, page_size);
    let mut query_pairs = query_pairs(&[
        ("page", page.to_string()),
        ("size", page_size.to_string()),
        ("order", "-_id".into()),
    ]);
    if !query.trim().is_empty() {
        query_pairs.push(("name".into(), query.trim().to_owned()));
    }
    let (path, extra) = match kind.as_str() {
        "policies" => ("/api/policy/", None),
        "policy_detail" => {
            if !is_arl_id(option_id.trim()) {
                return Err(UpstreamError::new("ARL policy option_id is invalid"));
            }
            ("/api/policy/", Some(("_id", option_id.trim().to_owned())))
        }
        "pocs" => ("/api/poc/", Some(("plugin_type", "poc".into()))),
        "brute_plugins" => ("/api/poc/", Some(("plugin_type", "brute".into()))),
        "scopes" => ("/api/asset_scope/", None),
        _ => {
            return Err(UpstreamError::new(format!(
                "ARL does not support dynamic option kind: {kind}"
            )));
        }
    };
    if let Some((key, value)) = extra {
        query_pairs.push((key.into(), value));
    }
    let payload =
        arl_authenticated_request(client, connection, Method::GET, path, &query_pairs, None)
            .await?;
    Ok(json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "kind": kind,
        "options": payload,
    }))
}

fn arl_policy_port_valid(value: &str) -> bool {
    value
        .chars()
        .all(|character| character.is_ascii_digit() || matches!(character, ',' | '-' | ' '))
}

fn build_arl_policy_request(
    name: &str,
    options: &Value,
) -> Result<(Value, String, String), String> {
    const ALLOWED: &[&str] = &[
        "domain_brute",
        "domain_brute_type",
        "alt_dns",
        "arl_search",
        "dns_query_plugin",
        "port_scan",
        "port_scan_type",
        "service_detection",
        "os_detection",
        "ssl_cert",
        "skip_scan_cdn_ip",
        "port_custom",
        "host_timeout_type",
        "host_timeout",
        "port_parallelism",
        "port_min_rate",
        "exclude_ports",
        "site_identify",
        "site_capture",
        "search_engines",
        "site_spider",
        "nuclei_scan",
        "web_info_hunter",
        "file_leak",
        "npoc_service_detection",
        "scope_id",
        "poc_selection",
        "brute_selection",
    ];
    let options = if options.is_null() {
        &json!({})
    } else {
        options
    };
    check_unknown_options("ARL policy", options, ALLOWED)?;
    let flags = [
        ("domain_brute", false),
        ("alt_dns", false),
        ("arl_search", false),
        ("dns_query_plugin", false),
        ("port_scan", true),
        ("service_detection", true),
        ("os_detection", false),
        ("ssl_cert", true),
        ("skip_scan_cdn_ip", true),
        ("site_identify", true),
        ("site_capture", false),
        ("search_engines", false),
        ("site_spider", false),
        ("nuclei_scan", false),
        ("web_info_hunter", false),
        ("file_leak", false),
        ("npoc_service_detection", false),
    ];
    let mut values = BTreeMap::new();
    for (key, fallback) in flags {
        values.insert(
            key.to_owned(),
            json!(option_bool("ARL policy", options, key, fallback)?),
        );
    }
    let domain_brute_type = option_enum(
        "ARL policy",
        options,
        "domain_brute_type",
        "test",
        &["test", "big"],
    )?;
    let port_scan_type = option_enum(
        "ARL policy",
        options,
        "port_scan_type",
        "top100",
        &["test", "top100", "top1000", "all", "custom"],
    )?;
    let host_timeout_type = option_enum(
        "ARL policy",
        options,
        "host_timeout_type",
        "default",
        &["default", "custom"],
    )?;
    let host_timeout = option_i64("ARL policy", options, "host_timeout", 900, 60, 7200)?;
    let port_parallelism = option_i64("ARL policy", options, "port_parallelism", 32, 1, 512)?;
    let port_min_rate = option_i64("ARL policy", options, "port_min_rate", 60, 1, 10000)?;
    let port_custom = option_string("ARL policy", options, "port_custom", "80,443", 500)?;
    let exclude_ports = option_string("ARL policy", options, "exclude_ports", "", 500)?;
    if !arl_policy_port_valid(&port_custom) || !arl_policy_port_valid(&exclude_ports) {
        return Err(
            "ARL policy port expressions may only contain digits, commas, hyphens and spaces"
                .into(),
        );
    }
    let scope_id = option_string("ARL policy", options, "scope_id", "", 64)?;
    if !scope_id.is_empty() && !is_arl_id(&scope_id) {
        return Err("ARL policy scope_id is invalid".into());
    }
    let poc_selection = option_enum(
        "ARL policy",
        options,
        "poc_selection",
        "none",
        &["none", "all"],
    )?;
    let brute_selection = option_enum(
        "ARL policy",
        options,
        "brute_selection",
        "none",
        &["none", "all"],
    )?;
    let body = json!({
        "name": name,
        "desc": "Controlled scan policy created by CyberStrikeAI",
        "policy": {
            "domain_config": {
                "domain_brute": values["domain_brute"],
                "domain_brute_type": domain_brute_type,
                "alt_dns": values["alt_dns"],
                "arl_search": values["arl_search"],
                "dns_query_plugin": values["dns_query_plugin"]
            },
            "ip_config": {
                "port_scan": values["port_scan"],
                "port_scan_type": port_scan_type,
                "service_detection": values["service_detection"],
                "os_detection": values["os_detection"],
                "ssl_cert": values["ssl_cert"],
                "skip_scan_cdn_ip": values["skip_scan_cdn_ip"],
                "port_custom": port_custom,
                "host_timeout_type": host_timeout_type,
                "host_timeout": host_timeout,
                "port_parallelism": port_parallelism,
                "port_min_rate": port_min_rate,
                "exclude_ports": exclude_ports
            },
            "site_config": {
                "site_identify": values["site_identify"],
                "site_capture": values["site_capture"],
                "search_engines": values["search_engines"],
                "site_spider": values["site_spider"],
                "nuclei_scan": values["nuclei_scan"],
                "web_info_hunter": values["web_info_hunter"]
            },
            "file_leak": values["file_leak"],
            "npoc_service_detection": values["npoc_service_detection"],
            "poc_config": [],
            "brute_config": [],
            "scope_config": {"scope_id": scope_id}
        }
    });
    Ok((body, poc_selection, brute_selection))
}

async fn arl_policy_plugin_config(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    plugin_type: &str,
) -> Result<Vec<Value>, UpstreamError> {
    let mut seen = HashSet::new();
    let mut plugins = Vec::new();
    for page in 1..=100 {
        let query = query_pairs(&[
            ("page", page.to_string()),
            ("size", "1000".into()),
            ("order", "-_id".into()),
            ("plugin_type", plugin_type.to_owned()),
        ]);
        let payload =
            arl_authenticated_request(client, connection, Method::GET, "/api/poc/", &query, None)
                .await?;
        let items = payload
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in &items {
            let name = first_string(item, &["plugin_name"]);
            if !name.is_empty() && seen.insert(name.clone()) {
                plugins.push(json!({ "plugin_name": name, "enable": true }));
            }
        }
        if items.len() < 1000 {
            break;
        }
    }
    if plugins.is_empty() {
        return Err(UpstreamError::new(format!(
            "ARL did not return any installed {plugin_type} plugins"
        )));
    }
    Ok(plugins)
}

fn json_subset_equal(expected: &Value, actual: &Value) -> bool {
    match expected {
        Value::Object(expected_map) => actual.as_object().is_some_and(|actual_map| {
            expected_map.iter().all(|(key, expected_value)| {
                actual_map
                    .get(key)
                    .is_some_and(|actual_value| json_subset_equal(expected_value, actual_value))
            })
        }),
        Value::Array(expected_items) => actual.as_array().is_some_and(|actual_items| {
            expected_items.len() == actual_items.len()
                && expected_items
                    .iter()
                    .zip(actual_items)
                    .all(|(expected_item, actual_item)| {
                        json_subset_equal(expected_item, actual_item)
                    })
        }),
        _ => expected == actual,
    }
}

async fn arl_read_policy_detail(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    policy_id: &str,
) -> Result<Value, UpstreamError> {
    let query = query_pairs(&[
        ("page", "1".into()),
        ("size", "1".into()),
        ("order", "-_id".into()),
        ("_id", policy_id.to_owned()),
    ]);
    let payload = arl_authenticated_request(
        client,
        connection,
        Method::GET,
        "/api/policy/",
        &query,
        None,
    )
    .await?;
    for item in payload
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if first_string(item, &["_id"]).eq_ignore_ascii_case(policy_id) {
            return Ok(item.clone());
        }
    }
    if let Some(data) = payload.get("data")
        && first_string(data, &["_id"]).eq_ignore_ascii_case(policy_id)
    {
        return Ok(data.clone());
    }
    Err(UpstreamError::new(format!(
        "ARL did not return policy {policy_id}"
    )))
}

async fn arl_create_template(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    name: &str,
    preset_id: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    let (mut body, poc_selection, brute_selection) =
        build_arl_policy_request(name, options).map_err(UpstreamError::new)?;
    let poc_config = if poc_selection == "all" {
        arl_policy_plugin_config(client, connection, "poc").await?
    } else {
        Vec::new()
    };
    let brute_config = if brute_selection == "all" {
        arl_policy_plugin_config(client, connection, "brute").await?
    } else {
        Vec::new()
    };
    if let Some(policy) = body.get_mut("policy").and_then(Value::as_object_mut) {
        policy.insert("poc_config".into(), json!(poc_config));
        policy.insert("brute_config".into(), json!(brute_config));
    }
    let plugin_summary = json!({
        "poc_selection": poc_selection,
        "poc_count": poc_config.len(),
        "brute_selection": brute_selection,
        "brute_count": brute_config.len(),
    });
    let list_query = query_pairs(&[
        ("page", "1".into()),
        ("size", "100".into()),
        ("order", "-_id".into()),
        ("name", name.to_owned()),
    ]);
    let existing = arl_authenticated_request(
        client,
        connection,
        Method::GET,
        "/api/policy/",
        &list_query,
        None,
    )
    .await?;
    let existing_id = existing
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find_map(|item| {
                first_string(item, &["name"])
                    .eq_ignore_ascii_case(name)
                    .then(|| first_string(item, &["_id"]))
                    .filter(|id| !id.is_empty())
            })
        });
    let (policy_id, reused, updated, response) = if let Some(policy_id) = existing_id {
        if preset_id.is_empty() {
            return Err(UpstreamError::new(format!(
                "ARL policy name already exists: {name}"
            )));
        }
        let response = arl_authenticated_request(
            client,
            connection,
            Method::POST,
            "/api/policy/edit/",
            &[],
            Some(&json!({ "policy_id": policy_id, "policy_data": body })),
        )
        .await?;
        (policy_id, true, true, response)
    } else {
        let response = arl_authenticated_request(
            client,
            connection,
            Method::POST,
            "/api/policy/add/",
            &[],
            Some(&body),
        )
        .await?;
        let policy_id = first_string(
            response.get("data").unwrap_or(&Value::Null),
            &["policy_id", "_id", "id"],
        );
        if !is_arl_id(&policy_id) {
            return Err(UpstreamError::new(
                "ARL policy creation did not return a valid policy_id",
            ));
        }
        (policy_id, false, false, response)
    };
    let requested_policy = body.get("policy").cloned().unwrap_or_else(|| json!({}));
    let mut result = json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "template_kind": "policy",
        "template_id": policy_id,
        "policy_id": policy_id,
        "template_name": name,
        "reused": reused,
        "updated": updated,
        "response": response,
        "plugin_summary": plugin_summary,
    });
    match arl_read_policy_detail(client, connection, &policy_id).await {
        Ok(detail) => {
            let effective = detail.get("policy").cloned();
            if let Some(effective) = effective {
                result["template_verified"] =
                    json!(json_subset_equal(&requested_policy, &effective));
                result["effective_policy"] = effective;
                if result["template_verified"] != json!(true) {
                    result["verification_warning"] =
                        json!("upstream effective policy differs from requested configuration");
                }
            } else {
                result["template_verified"] = json!(false);
                result["verification_warning"] =
                    json!("policy was saved but detail did not contain a policy object");
            }
        }
        Err(error) => {
            result["template_verified"] = json!(false);
            result["verification_warning"] =
                json!(format!("policy was saved but read-back failed: {error}"));
        }
    }
    Ok(result)
}

fn extract_task_id(payload: &Value) -> String {
    for pointer in [
        "/data/task_id",
        "/data/taskId",
        "/data/_id",
        "/data/id",
        "/task_id",
        "/taskId",
        "/_id",
        "/id",
        "/task/id",
        "/result/id",
        "/scan/id",
    ] {
        if let Some(value) = payload.pointer(pointer)
            && let Some(text) = value
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .or_else(|| value.as_i64().map(|number| number.to_string()))
        {
            return text;
        }
    }
    for key in ["items", "results", "list", "scans"] {
        if let Some(first) = payload
            .get("data")
            .unwrap_or(payload)
            .get(key)
            .and_then(Value::as_array)
            .and_then(|items| items.first())
        {
            let id = first_string(first, &["id", "_id", "task_id", "taskId"]);
            if !id.is_empty() {
                return id;
            }
        }
    }
    String::new()
}

fn arl_direct_defaults() -> Value {
    json!({
        "domain_brute": false, "domain_brute_type": "test", "port_scan_type": "test",
        "port_scan": false, "service_detection": false, "service_brute": false,
        "os_detection": false, "site_identify": true, "site_capture": false,
        "file_leak": false, "search_engines": false, "site_spider": false,
        "arl_search": false, "alt_dns": false, "ssl_cert": false,
        "dns_query_plugin": false, "skip_scan_cdn_ip": true, "nuclei_scan": false,
        "findvhost": false, "web_info_hunter": false
    })
}

fn build_arl_task_request(
    name: &str,
    target: &str,
    options: &Value,
) -> Result<(String, Value), String> {
    let target = target.trim();
    if target.is_empty() || target.chars().count() > 10_000 {
        return Err("ARL target is required and must not exceed 10000 characters".into());
    }
    let name = if name.trim().is_empty() {
        "CyberStrikeAI ASM task"
    } else {
        name.trim()
    };
    if name.chars().count() > 200 {
        return Err("ARL task name must not exceed 200 characters".into());
    }
    let options = if options.is_null() {
        &json!({})
    } else {
        options
    };
    let mode = option_enum("ARL", options, "task_mode", "direct", &["direct", "policy"])?;
    if mode == "policy" {
        check_unknown_options(
            "ARL policy mode",
            options,
            &["task_mode", "policy_id", "task_tag", "result_set_id"],
        )?;
        let policy_id = option_string("ARL", options, "policy_id", "", 64)?;
        if !is_arl_id(&policy_id) {
            return Err("ARL policy mode requires a valid policy_id".into());
        }
        let task_tag = option_enum(
            "ARL",
            options,
            "task_tag",
            "task",
            &["task", "risk_cruising"],
        )?;
        let mut body = json!({
            "name": name,
            "target": target,
            "policy_id": policy_id,
            "task_tag": task_tag
        });
        let result_set_id = option_string("ARL", options, "result_set_id", "", 64)?;
        if !result_set_id.is_empty() {
            if !is_arl_id(&result_set_id) {
                return Err("ARL result_set_id is invalid".into());
            }
            body["result_set_id"] = json!(result_set_id);
        }
        return Ok(("/api/task/policy/".into(), body));
    }
    const ALLOWED: &[&str] = &[
        "task_mode",
        "domain_brute",
        "domain_brute_type",
        "port_scan_type",
        "port_scan",
        "service_detection",
        "service_brute",
        "os_detection",
        "site_identify",
        "site_capture",
        "file_leak",
        "search_engines",
        "site_spider",
        "arl_search",
        "alt_dns",
        "ssl_cert",
        "dns_query_plugin",
        "skip_scan_cdn_ip",
        "nuclei_scan",
        "findvhost",
        "web_info_hunter",
    ];
    check_unknown_options("ARL direct mode", options, ALLOWED)?;
    let defaults = arl_direct_defaults();
    let mut body = json!({ "name": name, "target": target });
    for key in defaults
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, _)| key)
    {
        let fallback = &defaults[key];
        body[key] = match fallback {
            Value::Bool(value) => {
                json!(option_bool("ARL", options, key, *value)?)
            }
            Value::String(value) if key == "domain_brute_type" => {
                json!(option_enum("ARL", options, key, value, &["test", "big"])?)
            }
            Value::String(value) => json!(option_enum(
                "ARL",
                options,
                key,
                value,
                &["test", "top100", "top1000", "all"]
            )?),
            _ => fallback.clone(),
        };
    }
    Ok(("/api/task/".into(), body))
}

async fn arl_create_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    name: &str,
    target: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    let (endpoint, body) =
        build_arl_task_request(name, target, options).map_err(UpstreamError::new)?;
    let payload = arl_authenticated_request(
        client,
        connection,
        Method::POST,
        &endpoint,
        &[],
        Some(&body),
    )
    .await?;
    let mut remote_id = extract_task_id(&payload);
    if !is_arl_id(&remote_id) {
        let task_name = body["name"].as_str().unwrap_or_default();
        let task_target = body["target"].as_str().unwrap_or_default();
        for _ in 0..5 {
            let listed = arl_list_tasks(client, connection, 1, 100, "", task_name).await?;
            let items = collections(listed.get("tasks").unwrap_or(&listed));
            if let Some(found) = items.into_iter().find(|item| {
                (first_string(item, &["name"]).is_empty()
                    || first_string(item, &["name"]).eq_ignore_ascii_case(task_name))
                    && (first_string(item, &["target", "targetName", "domain", "ip"]).is_empty()
                        || first_string(item, &["target", "targetName", "domain", "ip"])
                            .eq_ignore_ascii_case(task_target))
            }) {
                remote_id = first_string(&found, &["id", "_id", "task_id"]);
                if is_arl_id(&remote_id) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let mut result = json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "remote_task_id": remote_id,
        "response": payload,
        "effective_options": body,
    });
    if endpoint == "/api/task/policy/" {
        result["execution_profile"] = json!({
            "kind": "policy",
            "label": "ARL 策略",
            "id": body["policy_id"],
        });
    }
    Ok(result)
}

async fn arl_list_tasks(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    page: i64,
    page_size: i64,
    status: &str,
    query: &str,
) -> Result<Value, UpstreamError> {
    let (page, page_size) = normalize_pagination(page, page_size);
    let mut pairs = query_pairs(&[
        ("page", page.to_string()),
        ("size", page_size.to_string()),
        ("order", "-_id".into()),
    ]);
    if !status.trim().is_empty() {
        pairs.push(("status".into(), status.trim().to_owned()));
    }
    if !query.trim().is_empty() {
        pairs.push(("name".into(), query.trim().to_owned()));
    }
    let payload =
        arl_authenticated_request(client, connection, Method::GET, "/api/task/", &pairs, None)
            .await?;
    Ok(json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "tasks": payload,
        "page": page,
        "page_size": page_size,
    }))
}

async fn arl_get_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
) -> Result<Value, UpstreamError> {
    if !is_arl_id(task_id) {
        return Err(UpstreamError::new("ARL task ID is invalid"));
    }
    let query = query_pairs(&[
        ("page", "1".into()),
        ("size", "1".into()),
        ("order", "-_id".into()),
        ("_id", task_id.to_owned()),
    ]);
    let payload =
        arl_authenticated_request(client, connection, Method::GET, "/api/task/", &query, None)
            .await?;
    Ok(json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "task": payload,
        "remote_task_id": task_id,
    }))
}

async fn arl_list_assets(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
    asset_type: &str,
    query: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, UpstreamError> {
    let asset_type = if asset_type.trim().is_empty() {
        "site".to_owned()
    } else {
        asset_type.trim().to_ascii_lowercase()
    };
    let (path, query_field) = match asset_type.as_str() {
        "site" => ("/api/site/", "site"),
        "domain" => ("/api/domain/", "domain"),
        "ip" => ("/api/ip/", "ip"),
        "url" => ("/api/url/", "url"),
        "service" => ("/api/service/", "service_name"),
        "vulnerability" => ("/api/vuln/", "vul_name"),
        "cert" => ("/api/cert/", "ip"),
        "fileleak" => ("/api/fileleak/", "url"),
        "npoc_service" => ("/api/npoc_service/", "host"),
        "cip" => ("/api/cip/", "cidr_ip"),
        "nuclei_result" => ("/api/nuclei_result/", "vuln_url"),
        "stat_finger" => ("/api/stat_finger/", "name"),
        "wih" => ("/api/wih/", "content"),
        _ => {
            return Err(UpstreamError::new(format!(
                "ARL does not support result type: {asset_type}"
            )));
        }
    };
    let (page, page_size) = normalize_pagination(page, page_size);
    let mut pairs = query_pairs(&[
        ("page", page.to_string()),
        ("size", page_size.to_string()),
        ("order", "-_id".into()),
    ]);
    if !task_id.trim().is_empty() {
        if !is_arl_id(task_id.trim()) {
            return Err(UpstreamError::new("ARL task ID is invalid"));
        }
        pairs.push(("task_id".into(), task_id.trim().to_owned()));
    }
    if !query.trim().is_empty() {
        pairs.push((query_field.into(), query.trim().to_owned()));
    }
    let payload =
        arl_authenticated_request(client, connection, Method::GET, path, &pairs, None).await?;
    Ok(json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "asset_type": asset_type,
        "results": payload,
        "page": page,
        "page_size": page_size,
    }))
}

async fn arl_stop_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
) -> Result<Value, UpstreamError> {
    if !is_arl_id(task_id) {
        return Err(UpstreamError::new("ARL task ID is invalid"));
    }
    match arl_authenticated_request(
        client,
        connection,
        Method::GET,
        &format!("/api/task/stop/{task_id}"),
        &[],
        None,
    )
    .await
    {
        Ok(payload) => Ok(json!({
            "provider": PROVIDER_ARL,
            "resource_id": connection.id,
            "response": payload,
        })),
        Err(error) if error.code.as_deref() == Some("105") => Ok(json!({
            "provider": PROVIDER_ARL,
            "resource_id": connection.id,
            "already_finished": true,
            "message": error.message,
        })),
        Err(error) => Err(error),
    }
}

async fn arl_manage_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
    action: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    if !is_arl_id(task_id) {
        return Err(UpstreamError::new("ARL task ID is invalid"));
    }
    let (path, body) = match action.trim().to_ascii_lowercase().as_str() {
        "restart" | "resume" => ("/api/task/restart/", json!({ "task_id": [task_id] })),
        "delete" => (
            "/api/task/delete/",
            json!({
                "task_id": [task_id],
                "del_task_data": options.get("delete_results").and_then(Value::as_bool).unwrap_or(false)
            }),
        ),
        "sync_results" => {
            let scope_id = options
                .get("scope_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !is_arl_id(scope_id) {
                return Err(UpstreamError::new(
                    "ARL result sync requires a valid scope_id",
                ));
            }
            (
                "/api/task/sync/",
                json!({ "task_id": task_id, "scope_id": scope_id }),
            )
        }
        _ => {
            return Err(UpstreamError::new(format!(
                "ARL does not support task action: {action}"
            )));
        }
    };
    let payload =
        arl_authenticated_request(client, connection, Method::POST, path, &[], Some(&body)).await?;
    Ok(json!({
        "provider": PROVIDER_ARL,
        "resource_id": connection.id,
        "action": action,
        "response": payload,
    }))
}

async fn xingrin_json_request(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    method: Method,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
    cookie: &str,
) -> Result<(Value, Vec<String>), UpstreamError> {
    let mut request = client
        .request(method, format!("{}{}", connection.base_url, path))
        .header("Accept", "application/json")
        .header("User-Agent", "CyberStrikeAI-ASM/1.0");
    if !query.is_empty() {
        request = request.query(query);
    }
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request
        .send()
        .await
        .map_err(|error| UpstreamError::new(format!("XingRin request failed: {error}")))?;
    let status = response.status();
    let cookies = response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| UpstreamError::new(format!("read XingRin response failed: {error}")))?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(UpstreamError::new("XingRin response exceeds 16 MiB limit"));
    }
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(UpstreamError {
            status: Some(status.as_u16()),
            code: None,
            message: format!(
                "XingRin HTTP {}: {}",
                status.as_u16(),
                detail.trim().chars().take(500).collect::<String>()
            ),
        });
    }
    let payload = if bytes.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|error| UpstreamError::new(format!("invalid XingRin JSON: {error}")))?
    };
    Ok((payload, cookies))
}

async fn xingrin_session(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<String, UpstreamError> {
    if connection.auth_type != "password" {
        return Err(UpstreamError::new(
            "XingRin currently only supports username/password authentication",
        ));
    }
    if connection.username.trim().is_empty() || connection.secret.is_empty() {
        return Err(UpstreamError::new("XingRin username or password is empty"));
    }
    let (_, cookies) = xingrin_json_request(
        client,
        connection,
        Method::POST,
        "/api/auth/login/",
        &[],
        Some(&json!({
            "username": connection.username,
            "password": connection.secret
        })),
        "",
    )
    .await?;
    if cookies.is_empty() {
        return Err(UpstreamError::new(
            "XingRin login succeeded but returned no session cookie",
        ));
    }
    Ok(cookies.join("; "))
}

async fn xingrin_test(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<Value, UpstreamError> {
    let cookie = xingrin_session(client, connection).await?;
    let (session, _) = xingrin_json_request(
        client,
        connection,
        Method::GET,
        "/api/auth/me/",
        &[],
        None,
        &cookie,
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "connected": true,
        "session": session,
    }))
}

fn xingrin_task_profile(connection: &ResourceConnection) -> Value {
    json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "upstream_version": "v1.5.8",
        "supports_templates": false,
        "supports_screenshots": true,
        "task_modes": ["quick_scan"],
        "dynamic_option_kinds": ["engines", "workers", "wordlists", "nuclei_repositories"],
        "manage_actions": [],
        "result_types": result_types(PROVIDER_XINGRIN),
        "notes": [
            "quick_scan accepts between 1 and 5000 targets separated by whitespace, commas or newlines",
            "task names are generated by XingRin upstream",
            "wordlists and nuclei repositories must be queried from asm_list_task_options"
        ],
        "create_options": {
            "engine_ids": {"type": "array", "items": {"type": "integer"}},
            "subdomain_discovery": {"type": "boolean", "default": false},
            "subdomain_bruteforce": {"type": "boolean", "default": false},
            "subdomain_permutation": {"type": "boolean", "default": true},
            "subdomain_resolve": {"type": "boolean", "default": true},
            "subdomain_wordlist": {"type": "string", "dynamic_kind": "wordlists"},
            "port_scan": {"type": "boolean", "default": true},
            "port_scan_passive": {"type": "boolean", "default": false},
            "ports": {"type": "string", "default": "80,443,8080,8083"},
            "top_ports": {"type": "integer", "minimum": 0, "maximum": 65535},
            "site_identify": {"type": "boolean", "default": true},
            "fingerprint_libraries": {"type": "array", "items": {"enum": ["ehole", "goby", "wappalyzer", "fingers", "fingerprinthub", "arl"]}},
            "directory_scan": {"type": "boolean", "default": false},
            "directory_wordlist": {"type": "string", "dynamic_kind": "wordlists"},
            "directory_concurrency": {"type": "integer", "minimum": 1, "maximum": 50, "default": 3},
            "site_capture": {"type": "boolean", "default": false},
            "screenshot_sources": {"type": "array", "items": {"enum": ["websites", "endpoints"]}},
            "url_fetch": {"type": "boolean", "default": false},
            "crawl_depth": {"type": "integer", "minimum": 1, "maximum": 20, "default": 3},
            "nuclei_scan": {"type": "boolean", "default": false},
            "nuclei_template_repos": {"type": "array", "items": {"type": "string"}},
            "nuclei_severity": {"type": "string", "default": "medium,high,critical"},
            "nuclei_tags": {"type": "string", "default": "cve"},
            "dalfox_scan": {"type": "boolean", "default": false},
            "rate_limit": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 20},
            "concurrency": {"type": "integer", "minimum": 1, "maximum": 200, "default": 5},
            "request_timeout": {"type": "integer", "minimum": 1, "maximum": 120, "default": 8}
        }
    })
}

async fn xingrin_list_task_options(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    kind: &str,
    query: &str,
    option_id: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, UpstreamError> {
    let kind = kind.trim().to_ascii_lowercase();
    let endpoint = match kind.as_str() {
        "engines" => "/api/engines/",
        "workers" => "/api/workers/",
        "wordlists" => "/api/wordlists/",
        "nuclei_repositories" => "/api/nuclei/repos/",
        _ => {
            return Err(UpstreamError::new(format!(
                "XingRin does not support dynamic option kind: {kind}"
            )));
        }
    };
    let (page, page_size) = normalize_pagination(page, page_size);
    let mut pairs = query_pairs(&[
        ("page", page.to_string()),
        ("pageSize", page_size.to_string()),
    ]);
    if !query.trim().is_empty() {
        pairs.push(("search".into(), query.trim().to_owned()));
    }
    let cookie = xingrin_session(client, connection).await?;
    let (mut payload, _) = xingrin_json_request(
        client,
        connection,
        Method::GET,
        endpoint,
        &pairs,
        None,
        &cookie,
    )
    .await?;
    if kind == "engines" {
        if !option_id.trim().is_empty() {
            if !is_numeric_id(option_id.trim()) {
                return Err(UpstreamError::new("XingRin engine option_id is invalid"));
            }
            let found = collections(&payload)
                .into_iter()
                .find(|item| first_string(item, &["id"]) == option_id.trim())
                .ok_or_else(|| {
                    UpstreamError::new(format!(
                        "XingRin engine ID does not exist: {}",
                        option_id.trim()
                    ))
                })?;
            payload = json!({ "item": found });
        } else if let Some(items) = payload.get_mut("results").and_then(Value::as_array_mut) {
            for item in items {
                if let Some(object) = item.as_object_mut() {
                    object.remove("configuration");
                }
            }
        } else if let Some(items) = payload.as_array_mut() {
            for item in items {
                if let Some(object) = item.as_object_mut() {
                    object.remove("configuration");
                }
            }
        }
    }
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "kind": kind,
        "options": payload,
    }))
}

fn validate_ports(value: &str, label: &str, default: &str) -> Result<String, String> {
    let value = if value.trim().is_empty() {
        default
    } else {
        value.trim()
    };
    if value.len() > 200
        || !value
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ',' | '-'))
    {
        return Err(format!(
            "{label} ports only support comma-separated ports or ranges"
        ));
    }
    for part in value.split(',') {
        let mut bounds = part.split('-');
        let first = bounds
            .next()
            .and_then(|text| text.parse::<u16>().ok())
            .filter(|port| *port > 0)
            .ok_or_else(|| format!("{label} ports contains an invalid port"))?;
        let mut previous = first;
        for bound in bounds {
            let port = bound
                .parse::<u16>()
                .map_err(|_| format!("{label} ports contains an invalid port"))?;
            if port < previous {
                return Err(format!("{label} ports range is reversed"));
            }
            previous = port;
        }
    }
    Ok(value.to_owned())
}

fn build_xingrin_configuration(options: &Value) -> Result<String, String> {
    const ALLOWED: &[&str] = &[
        "engine_ids",
        "subdomain_discovery",
        "subdomain_bruteforce",
        "subdomain_permutation",
        "subdomain_resolve",
        "subdomain_wordlist",
        "port_scan",
        "port_scan_passive",
        "ports",
        "top_ports",
        "site_identify",
        "fingerprint_libraries",
        "directory_scan",
        "directory_wordlist",
        "site_capture",
        "screenshot_sources",
        "url_fetch",
        "crawl_depth",
        "nuclei_scan",
        "nuclei_template_repos",
        "nuclei_severity",
        "nuclei_tags",
        "dalfox_scan",
        "rate_limit",
        "concurrency",
        "directory_concurrency",
        "request_timeout",
    ];
    let options = if options.is_null() {
        &json!({})
    } else {
        options
    };
    check_unknown_options("XingRin", options, ALLOWED)?;
    let subdomain_discovery = option_bool("XingRin", options, "subdomain_discovery", false)?;
    let subdomain_bruteforce = option_bool("XingRin", options, "subdomain_bruteforce", false)?;
    let subdomain_permutation = option_bool("XingRin", options, "subdomain_permutation", true)?;
    let subdomain_resolve = option_bool("XingRin", options, "subdomain_resolve", true)?;
    let port_scan = option_bool("XingRin", options, "port_scan", true)?;
    let port_scan_passive = option_bool("XingRin", options, "port_scan_passive", false)?;
    let mut site_scan = option_bool("XingRin", options, "site_identify", true)?;
    let directory_scan = option_bool("XingRin", options, "directory_scan", false)?;
    let site_capture = option_bool("XingRin", options, "site_capture", false)?;
    let url_fetch = option_bool("XingRin", options, "url_fetch", false)?;
    let nuclei_scan = option_bool("XingRin", options, "nuclei_scan", false)?;
    let dalfox_scan = option_bool("XingRin", options, "dalfox_scan", false)?;
    if !subdomain_discovery
        && !port_scan
        && !site_scan
        && !directory_scan
        && !site_capture
        && !url_fetch
        && !nuclei_scan
        && !dalfox_scan
    {
        return Err("XingRin requires at least one scanning stage".into());
    }
    if directory_scan || site_capture || url_fetch || nuclei_scan || dalfox_scan {
        site_scan = true;
    }
    let ports = validate_ports(
        options.get("ports").and_then(Value::as_str).unwrap_or(""),
        "XingRin",
        "80,443,8080,8083",
    )?;
    let top_ports = option_i64("XingRin", options, "top_ports", 0, 0, 65535)?;
    if options.get("ports").is_some() && top_ports > 0 {
        return Err("XingRin ports and top_ports cannot be used together".into());
    }
    let rate_limit = option_i64("XingRin", options, "rate_limit", 20, 1, 1000)?;
    let concurrency = option_i64("XingRin", options, "concurrency", 5, 1, 200)?;
    let directory_concurrency = option_i64("XingRin", options, "directory_concurrency", 3, 1, 50)?;
    let request_timeout = option_i64("XingRin", options, "request_timeout", 8, 1, 120)?;
    let crawl_depth = option_i64("XingRin", options, "crawl_depth", 3, 1, 20)?;
    let mut config = Map::new();
    if subdomain_discovery {
        let wordlist = option_string(
            "XingRin",
            options,
            "subdomain_wordlist",
            "subdomains-top1million-110000.txt",
            200,
        )?;
        config.insert(
            "subdomain_discovery".into(),
            json!({
                "passive_tools": {
                    "subfinder": {"enabled": true, "timeout": 3600},
                    "sublist3r": {"enabled": true, "timeout": 3600},
                    "assetfinder": {"enabled": true, "timeout": 3600}
                },
                "bruteforce": {"enabled": subdomain_bruteforce, "subdomain_bruteforce": {"wordlist-name": wordlist}},
                "permutation": {"enabled": subdomain_permutation, "subdomain_permutation_resolve": {"timeout": 7200}},
                "resolve": {"enabled": subdomain_resolve, "subdomain_resolve": {"timeout": "auto"}}
            }),
        );
    }
    if port_scan {
        let mut active = json!({"enabled": true, "threads": concurrency, "rate": rate_limit});
        if top_ports > 0 {
            active["top-ports"] = json!(top_ports);
        } else {
            active["ports"] = json!(ports);
        }
        config.insert(
            "port_scan".into(),
            json!({"tools": {"naabu_active": active, "naabu_passive": {"enabled": port_scan_passive}}}),
        );
    }
    if site_scan {
        let libraries = option_strings(
            "XingRin",
            options,
            "fingerprint_libraries",
            &[
                "ehole",
                "goby",
                "wappalyzer",
                "fingers",
                "fingerprinthub",
                "arl",
            ],
            6,
            32,
        )?;
        for library in &libraries {
            if ![
                "ehole",
                "goby",
                "wappalyzer",
                "fingers",
                "fingerprinthub",
                "arl",
            ]
            .contains(&library.as_str())
            {
                return Err(format!(
                    "unsupported XingRin fingerprint library: {library}"
                ));
            }
        }
        config.insert(
            "site_scan".into(),
            json!({"tools": {"httpx": {
                "enabled": true, "threads": concurrency, "rate-limit": rate_limit,
                "request-timeout": request_timeout, "retries": 1
            }}}),
        );
        config.insert(
            "fingerprint_detect".into(),
            json!({"tools": {"xingfinger": {"enabled": true, "fingerprint-libs": libraries}}}),
        );
    }
    if directory_scan {
        let wordlist = option_string(
            "XingRin",
            options,
            "directory_wordlist",
            "dir_default.txt",
            200,
        )?;
        config.insert(
            "directory_scan".into(),
            json!({"tools": {"ffuf": {
                "enabled": true, "max-workers": directory_concurrency, "wordlist-name": wordlist,
                "delay": "0.1-2.0", "threads": concurrency, "request-timeout": request_timeout,
                "match-codes": "200,201,301,302,401,403", "rate": rate_limit
            }}}),
        );
    }
    if site_capture {
        let sources = option_strings(
            "XingRin",
            options,
            "screenshot_sources",
            &["websites"],
            2,
            16,
        )?;
        if sources
            .iter()
            .any(|source| source != "websites" && source != "endpoints")
        {
            return Err("XingRin screenshot_sources only supports websites or endpoints".into());
        }
        config.insert(
            "screenshot".into(),
            json!({"tools": {"playwright": {
                "enabled": true, "concurrency": concurrency, "url_sources": sources
            }}}),
        );
    }
    if url_fetch {
        config.insert(
            "url_fetch".into(),
            json!({"tools": {
                "waymore": {"enabled": true, "timeout": 3600},
                "katana": {
                    "enabled": true, "depth": crawl_depth, "threads": concurrency,
                    "rate-limit": rate_limit, "random-delay": 1, "retry": 2,
                    "request-timeout": request_timeout
                },
                "uro": {"enabled": true},
                "httpx": {
                    "enabled": true, "threads": concurrency, "rate-limit": rate_limit,
                    "request-timeout": request_timeout, "retries": 1
                }
            }}),
        );
    }
    if nuclei_scan || dalfox_scan {
        let repositories = option_strings(
            "XingRin",
            options,
            "nuclei_template_repos",
            &["nuclei-templates"],
            20,
            200,
        )?;
        let severity = option_string(
            "XingRin",
            options,
            "nuclei_severity",
            "medium,high,critical",
            100,
        )?;
        for item in severity.split(',') {
            if !["info", "low", "medium", "high", "critical", "unknown"].contains(&item.trim()) {
                return Err(format!("invalid XingRin nuclei severity: {item}"));
            }
        }
        let tags = option_string("XingRin", options, "nuclei_tags", "cve", 200)?;
        if !tags.is_empty()
            && !tags
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ',' | '.' | '-'))
        {
            return Err("XingRin nuclei_tags format is invalid".into());
        }
        config.insert(
            "vuln_scan".into(),
            json!({"tools": {
                "dalfox_xss": {
                    "enabled": dalfox_scan, "request-timeout": request_timeout,
                    "only-poc": "r", "ignore-return": "302,404,403", "delay": 50,
                    "worker": concurrency
                },
                "nuclei": {
                    "enabled": nuclei_scan, "template-repo-names": repositories,
                    "concurrency": concurrency, "rate-limit": rate_limit,
                    "request-timeout": request_timeout, "severity": severity, "tags": tags
                }
            }}),
        );
    }
    serde_yaml::to_string(&Value::Object(config))
        .map_err(|error| format!("generate XingRin YAML configuration failed: {error}"))
}

fn xingrin_targets(target: &str) -> Result<Vec<Value>, String> {
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for value in target.split(|character: char| character == ',' || character.is_whitespace()) {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if value.len() > 2048 {
            return Err("XingRin target is too long".into());
        }
        if seen.insert(value.to_owned()) {
            targets.push(json!({ "name": value }));
        }
    }
    if targets.is_empty() || targets.len() > 5000 {
        return Err("XingRin must contain between 1 and 5000 targets".into());
    }
    Ok(targets)
}

async fn xingrin_selected_engines(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    cookie: &str,
    options: &Value,
) -> Result<(Vec<Value>, Vec<String>), UpstreamError> {
    let (engines, _) = xingrin_json_request(
        client,
        connection,
        Method::GET,
        "/api/engines/",
        &[],
        None,
        cookie,
    )
    .await?;
    let items = collections(&engines);
    if items.is_empty() {
        return Err(UpstreamError::new("XingRin returned no scan engines"));
    }
    let selected = match options.get("engine_ids") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => {
            if values.len() > 20 {
                return Err(UpstreamError::new(
                    "XingRin engine_ids may contain at most 20 items",
                ));
            }
            let mut ids = Vec::new();
            let mut seen = HashSet::new();
            for value in values {
                let id = value
                    .as_i64()
                    .filter(|value| *value > 0 && *value <= i32::MAX as i64)
                    .ok_or_else(|| {
                        UpstreamError::new("XingRin engine_ids must contain positive integers")
                    })?;
                if seen.insert(id) {
                    ids.push(id);
                }
            }
            ids
        }
        _ => {
            return Err(UpstreamError::new(
                "XingRin engine_ids must be an array of integers",
            ));
        }
    };
    if selected.is_empty() {
        let engine = items
            .iter()
            .find(|item| first_string(item, &["name"]).eq_ignore_ascii_case("full scan"))
            .or_else(|| items.first())
            .ok_or_else(|| UpstreamError::new("XingRin scan engine data is invalid"))?;
        let id = engine.get("id").cloned().unwrap_or(Value::Null);
        let name = first_string(engine, &["name"]);
        if id.is_null() || name.is_empty() {
            return Err(UpstreamError::new("XingRin scan engine data is invalid"));
        }
        return Ok((vec![id], vec![name]));
    }
    let mut ids = Vec::new();
    let mut names = Vec::new();
    let mut remaining = selected.iter().copied().collect::<HashSet<_>>();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_i64) else {
            continue;
        };
        if !remaining.remove(&id) {
            continue;
        }
        let name = first_string(&item, &["name"]);
        if name.is_empty() {
            return Err(UpstreamError::new(format!(
                "XingRin engine {id} has no name"
            )));
        }
        ids.push(item["id"].clone());
        names.push(name);
    }
    if !remaining.is_empty() {
        let missing = remaining
            .into_iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(UpstreamError::new(format!(
            "XingRin engine IDs do not exist: {missing}"
        )));
    }
    Ok((ids, names))
}

async fn xingrin_create_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    _name: &str,
    target: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    let configuration = build_xingrin_configuration(options).map_err(UpstreamError::new)?;
    let targets = xingrin_targets(target).map_err(UpstreamError::new)?;
    let cookie = xingrin_session(client, connection).await?;
    let (engine_ids, engine_names) =
        xingrin_selected_engines(client, connection, &cookie, options).await?;
    let body = json!({
        "targets": targets,
        "configuration": configuration,
        "engine_ids": engine_ids,
        "engine_names": engine_names,
    });
    let (payload, _) = xingrin_json_request(
        client,
        connection,
        Method::POST,
        "/api/scans/quick/",
        &[],
        Some(&body),
        &cookie,
    )
    .await?;
    let remote_id = extract_task_id(&payload);
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "remote_task_id": remote_id,
        "response": payload,
        "execution_profile": {
            "kind": "engine",
            "label": "XingRin 引擎",
            "ids": engine_ids,
            "names": engine_names,
        }
    }))
}

async fn xingrin_list_tasks(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    page: i64,
    page_size: i64,
    status: &str,
    query: &str,
) -> Result<Value, UpstreamError> {
    let (page, page_size) = normalize_pagination(page, page_size);
    let mut pairs = query_pairs(&[
        ("page", page.to_string()),
        ("pageSize", page_size.to_string()),
    ]);
    if !query.trim().is_empty() {
        pairs.push(("search".into(), query.trim().to_owned()));
    }
    if !status.trim().is_empty() {
        pairs.push(("status".into(), status.trim().to_owned()));
    }
    let cookie = xingrin_session(client, connection).await?;
    let (payload, _) = xingrin_json_request(
        client,
        connection,
        Method::GET,
        "/api/scans/",
        &pairs,
        None,
        &cookie,
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "tasks": payload,
        "page": page,
        "page_size": page_size,
    }))
}

async fn xingrin_get_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
) -> Result<Value, UpstreamError> {
    if !is_numeric_id(task_id) {
        return Err(UpstreamError::new("XingRin task ID is invalid"));
    }
    let cookie = xingrin_session(client, connection).await?;
    let (payload, _) = xingrin_json_request(
        client,
        connection,
        Method::GET,
        &format!("/api/scans/{task_id}/"),
        &[],
        None,
        &cookie,
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "task": payload,
        "remote_task_id": task_id,
    }))
}

async fn xingrin_list_assets(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
    asset_type: &str,
    query: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, UpstreamError> {
    let asset_type = if asset_type.trim().is_empty() {
        "site".to_owned()
    } else {
        asset_type.trim().to_ascii_lowercase()
    };
    let (segment, query_field) = match asset_type.as_str() {
        "site" => ("websites", "url"),
        "domain" => ("subdomains", "name"),
        "ip" => ("ip-addresses", "ip"),
        "url" => ("endpoints", "url"),
        "service" => ("ip-addresses", "ip"),
        "directory" => ("directories", "url"),
        "vulnerability" => ("vulnerabilities", "url"),
        "screenshot" => ("screenshots", "url"),
        _ => {
            return Err(UpstreamError::new(format!(
                "XingRin does not support result type: {asset_type}"
            )));
        }
    };
    let (page, page_size) = normalize_pagination(page, page_size);
    let mut pairs = query_pairs(&[
        ("page", page.to_string()),
        ("pageSize", page_size.to_string()),
    ]);
    if !query.trim().is_empty() {
        if query.chars().count() > 500 {
            return Err(UpstreamError::new("XingRin asset query is too long"));
        }
        let escaped = query.replace('\\', "\\\\").replace('"', "\\\"");
        pairs.push(("filter".into(), format!("{query_field}=\"{escaped}\"")));
    }
    let cookie = xingrin_session(client, connection).await?;
    let mut path = format!("/api/assets/{segment}/");
    if !task_id.trim().is_empty() {
        if !is_numeric_id(task_id.trim()) {
            return Err(UpstreamError::new("XingRin task ID is invalid"));
        }
        path = format!("/api/scans/{}/{segment}/", task_id.trim());
    }
    let (mut payload, _) = xingrin_json_request(
        client,
        connection,
        Method::GET,
        &path,
        &pairs,
        None,
        &cookie,
    )
    .await?;
    if asset_type == "screenshot"
        && let Some(items) = payload.get_mut("results").and_then(Value::as_array_mut)
    {
        for item in items {
            let id = first_string(item, &["id"]);
            if !id.is_empty() {
                item["screenshot_path"] = json!(if task_id.trim().is_empty() {
                    format!("/api/assets/screenshots/{id}/image/")
                } else {
                    format!("/api/scans/{}/{id}/image/", task_id.trim())
                });
            }
        }
    }
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "asset_type": asset_type,
        "results": payload,
        "page": page,
        "page_size": page_size,
    }))
}

async fn xingrin_stop_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
) -> Result<Value, UpstreamError> {
    if !is_numeric_id(task_id) {
        return Err(UpstreamError::new("XingRin task ID is invalid"));
    }
    let cookie = xingrin_session(client, connection).await?;
    let (payload, _) = xingrin_json_request(
        client,
        connection,
        Method::POST,
        &format!("/api/scans/{task_id}/stop/"),
        &[],
        Some(&json!({})),
        &cookie,
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_XINGRIN,
        "resource_id": connection.id,
        "response": payload,
    }))
}

const SCOPE_CAPABILITY_MODULES: &[(&str, &str, &[&str])] = &[
    ("subdomain_discovery", "SubdomainScan", &[]),
    ("subdomain_takeover", "SubdomainSecurity", &[]),
    ("port_scan", "PortScan", &[]),
    ("service_fingerprint", "PortFingerprint", &[]),
    ("site_identify", "AssetMapping", &[]),
    ("url_scan", "URLScan", &[]),
    ("web_crawler", "WebCrawler", &[]),
    ("sensitive_scan", "URLSecurity", &["sensitive"]),
    ("directory_scan", "DirScan", &[]),
    ("vulnerability_scan", "VulnerabilityScan", &[]),
    ("passive_scan", "PassiveScan", &[]),
    ("asset_handle", "AssetHandle", &[]),
];

const SCOPE_REQUIRED_CAPABILITIES: &[&str] = &[
    "subdomain_discovery",
    "subdomain_takeover",
    "port_scan",
    "service_fingerprint",
    "site_identify",
    "site_capture",
    "tls_probe",
    "url_scan",
    "web_crawler",
    "sensitive_scan",
    "directory_scan",
    "vulnerability_scan",
    "passive_scan",
    "asset_handle",
];

async fn scopesentry_request(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    token: &str,
    method: Method,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
) -> Result<Value, UpstreamError> {
    let auth = format!("Bearer {token}");
    let mut headers = Vec::with_capacity(2);
    if !token.is_empty() {
        headers.push(("Authorization", auth.as_str()));
    }
    headers.push(("Accept-Language", "zh-CN"));
    json_request(
        client,
        &connection.base_url,
        method,
        path,
        query,
        body,
        &headers,
    )
    .await
}

async fn scopesentry_session(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<String, UpstreamError> {
    if connection.auth_type != "password" {
        return Err(UpstreamError::new(
            "ScopeSentry only supports username/password authentication",
        ));
    }
    if connection.username.trim().is_empty() || connection.secret.is_empty() {
        return Err(UpstreamError::new(
            "ScopeSentry username or password is empty",
        ));
    }
    let login = scopesentry_request(
        client,
        connection,
        "",
        Method::POST,
        "/api/user/login",
        &[],
        Some(&json!({
            "username": connection.username,
            "password": connection.secret
        })),
    )
    .await?;
    let data = login.get("data").unwrap_or(&login);
    let token = first_string(data, &["access_token", "accessToken", "token"]);
    if token.is_empty() {
        return Err(UpstreamError::new(
            "ScopeSentry login response did not contain access_token",
        ));
    }
    Ok(token)
}

async fn scopesentry_test(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<Value, UpstreamError> {
    let token = scopesentry_session(client, connection).await?;
    let nodes = scopesentry_request(
        client,
        connection,
        &token,
        Method::GET,
        "/api/node/online",
        &[],
        None,
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "connected": true,
        "nodes": nodes.get("data").cloned().unwrap_or(nodes),
    }))
}

fn scopesentry_data(value: &Value) -> &Value {
    value.get("data").unwrap_or(value)
}

fn scopesentry_collection(value: &Value) -> Vec<Value> {
    let data = scopesentry_data(value);
    if let Some(items) = data.as_array() {
        return items.clone();
    }
    for key in ["list", "results", "items"] {
        if let Some(items) = data.get(key).and_then(Value::as_array) {
            return items.clone();
        }
    }
    Vec::new()
}

fn scopesentry_online_nodes(value: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for item in scopesentry_collection(value) {
        let name = item
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                item.get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if !name.is_empty() && seen.insert(name.clone()) {
            result.push(name);
        }
    }
    result
}

fn scope_plugin_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => value.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn scope_selection_enabled(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::String(value)) => !value.trim().is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

fn scope_module_candidates<'a>(
    plugins: &'a [Value],
    module: &str,
    names: &[&str],
) -> Vec<&'a Value> {
    plugins
        .iter()
        .filter(|plugin| {
            first_string(plugin, &["module"]).eq_ignore_ascii_case(module)
                && (names.is_empty()
                    || names
                        .iter()
                        .any(|name| first_string(plugin, &["name"]).eq_ignore_ascii_case(name)))
        })
        .filter(|plugin| !first_string(plugin, &["hash"]).is_empty())
        .collect()
}

fn scope_capability_available(plugins: &[Value], module: &str, names: &[&str]) -> bool {
    !scope_module_candidates(plugins, module, names).is_empty()
}

fn scope_capability_enabled(
    template: &Value,
    plugins: &[Value],
    module: &str,
    names: &[&str],
) -> bool {
    if names.is_empty() {
        return scope_selection_enabled(template.get(module));
    }
    let selected = template
        .get(module)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<HashSet<_>>();
    if selected.is_empty() {
        return false;
    }
    names.iter().all(|name| {
        scope_module_candidates(plugins, module, &[*name])
            .iter()
            .any(|plugin| selected.contains(first_string(plugin, &["hash"]).as_str()))
    })
}

fn scope_template_parameters(template: &Value, module: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for key in ["Parameters", "ParameterLists"] {
        if let Some(values) = template
            .get(key)
            .and_then(|value| value.get(module))
            .and_then(Value::as_object)
        {
            for value in values.values() {
                let text = value.as_str().unwrap_or("").trim();
                if !text.is_empty() && seen.insert(text.to_owned()) {
                    result.push(text.to_owned());
                }
            }
        }
    }
    result
}

fn scope_parameter_flag(parameters: &[String], name: &str) -> bool {
    let flag = format!("-{name}");
    let flag_equals = format!("-{name}=true");
    parameters.iter().any(|parameter| {
        let fields = parameter
            .to_ascii_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        fields.iter().enumerate().any(|(index, field)| {
            (*field == flag && fields.get(index + 1).is_some_and(|value| value == "true"))
                || *field == flag_equals
        })
    })
}

fn scope_port_summary(template: &Value, enabled: bool) -> (String, String) {
    if !enabled {
        return ("disabled".into(), String::new());
    }
    for parameter in scope_template_parameters(template, "PortScan") {
        let fields = parameter.split_whitespace().collect::<Vec<_>>();
        for (index, field) in fields.iter().enumerate() {
            let value = if *field == "-port" {
                fields.get(index + 1).copied()
            } else {
                field.strip_prefix("-port=")
            };
            if let Some(value) = value {
                let expression = value.trim_matches(['"', '\'']).to_owned();
                let normalized = expression.to_ascii_lowercase();
                let scope = if matches!(normalized.as_str(), "1-65535" | "{port.all}" | "all") {
                    "all"
                } else if normalized.contains("top1000") {
                    "top1000"
                } else if normalized.contains("top100") {
                    "top100"
                } else {
                    "custom"
                };
                return (scope.into(), expression);
            }
        }
    }
    ("unknown".into(), String::new())
}

fn scope_available_capabilities(plugins: &[Value]) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut available = Vec::new();
    let mut unavailable = Vec::new();
    for capability in SCOPE_REQUIRED_CAPABILITIES {
        let value = if *capability == "site_capture" || *capability == "tls_probe" {
            scope_capability_available(plugins, "AssetMapping", &[])
        } else {
            SCOPE_CAPABILITY_MODULES
                .iter()
                .find(|(item, _, _)| item == capability)
                .is_some_and(|(_, module, names)| {
                    scope_capability_available(plugins, module, names)
                })
        };
        if value {
            available.push(*capability);
        } else {
            unavailable.push(*capability);
        }
    }
    (available, unavailable)
}

fn scope_template_summary(template: &Value, plugins: &[Value]) -> Value {
    let mut capabilities = Map::new();
    let mut enabled = Vec::new();
    let mut disabled = Vec::new();
    for (capability, module, names) in SCOPE_CAPABILITY_MODULES {
        let value = scope_capability_enabled(template, plugins, module, names);
        capabilities.insert((*capability).to_owned(), json!(value));
        if value {
            enabled.push(*capability);
        } else {
            disabled.push(*capability);
        }
    }
    let asset_mapping = scope_template_parameters(template, "AssetMapping");
    let site_identify = capabilities
        .get("site_identify")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    for capability in ["site_capture", "tls_probe"] {
        let flag = if capability == "site_capture" {
            "screenshot"
        } else {
            "tlsprobe"
        };
        let value = site_identify && scope_parameter_flag(&asset_mapping, flag);
        capabilities.insert(capability.to_owned(), json!(value));
        if value {
            enabled.push(capability);
        } else {
            disabled.push(capability);
        }
    }
    let port_enabled = capabilities
        .get("port_scan")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (port_scope, port_expression) = scope_port_summary(template, port_enabled);
    let (available, unavailable) = scope_available_capabilities(plugins);
    let vulnerability_scan = capabilities
        .get("vulnerability_scan")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let selected_pocs = ["vullist", "VulList"]
        .iter()
        .find_map(|key| {
            template
                .get(*key)
                .and_then(Value::as_array)
                .filter(|items| !items.is_empty())
                .map(Vec::len)
        })
        .unwrap_or(0);
    let poc_selection = if !vulnerability_scan {
        "disabled"
    } else if selected_pocs > 0 {
        "selected"
    } else {
        "template_default"
    };
    json!({
        "template_id": first_string(template, &["id"]),
        "template_name": first_string(template, &["name"]),
        "port_scope": port_scope,
        "port_expression": port_expression,
        "full_ports": port_scope == "all",
        "capabilities": capabilities,
        "enabled_capabilities": enabled,
        "disabled_capabilities": disabled,
        "available_capabilities": available,
        "unavailable_capabilities": unavailable,
        "all_capabilities": disabled.is_empty(),
        "poc_selection": poc_selection,
        "selected_poc_count": selected_pocs,
    })
}

fn scope_verification_token(template: &Value) -> Result<String, UpstreamError> {
    let raw = serde_json::to_vec(template).map_err(|error| {
        UpstreamError::new(format!("encode ScopeSentry template failed: {error}"))
    })?;
    Ok(format!("sha256:{:x}", Sha256::digest(raw)))
}

async fn scopesentry_plugins(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    token: &str,
) -> Result<Vec<Value>, UpstreamError> {
    let payload = scopesentry_request(
        client,
        connection,
        token,
        Method::POST,
        "/api/plugin",
        &[],
        Some(&json!({"pageIndex": 1, "pageSize": 200, "search": ""})),
    )
    .await?;
    Ok(scopesentry_collection(&payload))
}

fn scope_compact_options(kind: &str, payload: &Value) -> Value {
    let fields: Option<&[&str]> = match kind {
        "templates" => Some(&["id", "name"]),
        "port_dictionaries" => Some(&["id", "name"]),
        "dictionaries" => Some(&["id", "name", "category", "size"]),
        "plugins" => Some(&[
            "id",
            "name",
            "module",
            "introduction",
            "version",
            "help",
            "isSystem",
            "status",
        ]),
        "pocs" => Some(&["id", "name", "Template ID", "level", "tags", "time"]),
        "projects" => Some(&["id", "name", "description"]),
        _ => None,
    };
    let Some(fields) = fields else {
        return payload.clone();
    };
    let list = scopesentry_collection(payload)
        .into_iter()
        .map(|item| {
            let mut summary = Map::new();
            for field in fields {
                if let Some(value) = item.get(*field) {
                    summary.insert((*field).to_owned(), value.clone());
                }
            }
            Value::Object(summary)
        })
        .collect::<Vec<_>>();
    let mut result = Map::new();
    result.insert("list".into(), json!(list));
    if let Some(data) = scopesentry_data(payload).as_object() {
        for key in ["total", "pageIndex", "pageSize"] {
            if let Some(value) = data.get(key) {
                result.insert(key.to_owned(), value.clone());
            }
        }
    }
    Value::Object(result)
}

async fn scopesentry_task_profile(
    client: &reqwest::Client,
    connection: &ResourceConnection,
) -> Result<Value, UpstreamError> {
    let token = scopesentry_session(client, connection).await?;
    let plugins = scopesentry_plugins(client, connection, &token).await?;
    let (available, unavailable) = scope_available_capabilities(&plugins);
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "upstream_version": "v1.9.3",
        "supports_templates": true,
        "supports_screenshots": true,
        "available_template_capabilities": available,
        "unavailable_template_capabilities": unavailable,
        "task_modes": ["immediate", "scheduled"],
        "dynamic_option_kinds": ["nodes", "templates", "template_detail", "port_dictionaries", "dictionaries", "plugins", "pocs", "projects"],
        "manage_actions": ["resume", "restart", "delete"],
        "result_types": result_types(PROVIDER_SCOPESENTRY),
        "notes": [
            "supplying template_id reuses the complete upstream template",
            "template_id must first be inspected through template_detail and its verification token returned on creation",
            "required_port_scope and required_capabilities are asserted before upstream task creation",
            "when template_id is omitted a fingerprint-scoped low-load template is generated from structured fields"
        ],
        "template_create_options": {
            "base_template_id": {"type": "string", "dynamic_kind": "templates"},
            "enabled_capabilities": {"type": "array", "items": {"type": "string", "enum": available}},
            "ports": {"type": "string"},
            "concurrency": {"type": "integer", "minimum": 1, "maximum": 200},
            "site_capture": {"type": "boolean"},
            "tls_probe": {"type": "boolean"},
            "poc_ids": {"type": "array", "items": {"type": "string"}, "dynamic_kind": "pocs"}
        },
        "create_options": {
            "template_id": {"type": "string", "dynamic_kind": "templates"},
            "template_verification_token": {"type": "string", "requires": "template_id"},
            "required_port_scope": {"type": "string", "enum": ["all", "top1000", "top100", "custom"]},
            "required_capabilities": {"type": "array", "items": {"type": "string", "enum": available}},
            "node_names": {"type": "array", "items": {"type": "string"}, "dynamic_kind": "nodes"},
            "all_nodes": {"type": "boolean", "default": false},
            "ignore": {"type": "string"},
            "duplicates": {"type": "string", "enum": ["None", "subdomain"], "default": "None"},
            "target_source": {"type": "string", "enum": ["general", "project", "asset", "RootDomain", "subdomain"], "default": "general"},
            "project_ids": {"type": "array", "items": {"type": "string"}, "dynamic_kind": "projects"},
            "source_search": {"type": "string"},
            "source_limit": {"type": "integer", "minimum": 1, "maximum": 100000, "default": 1000},
            "source_filter": {"type": "object"},
            "scheduled": {"type": "boolean", "default": false},
            "cycle_type": {"type": "string", "enum": ["daily", "ndays", "nhours", "weekly", "monthly"], "default": "daily"},
            "hour": {"type": "integer", "minimum": 0, "maximum": 23, "default": 0},
            "minute": {"type": "integer", "minimum": 0, "maximum": 59, "default": 0},
            "day": {"type": "integer", "minimum": 1, "maximum": 31, "default": 1},
            "week": {"type": "integer", "minimum": 0, "maximum": 6, "default": 1},
            "port_scan": {"type": "boolean", "default": true},
            "site_identify": {"type": "boolean", "default": true},
            "ports": {"type": "string", "default": "80,443,8080,8082"},
            "concurrency": {"type": "integer", "minimum": 1, "maximum": 200, "default": 20},
            "site_capture": {"type": "boolean", "default": false},
            "tls_probe": {"type": "boolean", "default": false}
        }
    }))
}

async fn scopesentry_list_task_options(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    kind: &str,
    query: &str,
    option_id: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, UpstreamError> {
    let kind = kind.trim().to_ascii_lowercase();
    let (page, page_size) = normalize_pagination(page, page_size);
    let token = scopesentry_session(client, connection).await?;
    let (method, endpoint, params, body) = match kind.as_str() {
        "nodes" => (Method::GET, "/api/node/online", Vec::new(), None),
        "templates" => (
            Method::POST,
            "/api/task/template",
            Vec::new(),
            Some(
                json!({"pageIndex": page, "pageSize": page_size, "search": query, "query": query}),
            ),
        ),
        "template_detail" => {
            if !is_scope_object_id(option_id.trim()) {
                return Err(UpstreamError::new(
                    "ScopeSentry template option_id is invalid",
                ));
            }
            (
                Method::POST,
                "/api/task/template/detail",
                Vec::new(),
                Some(json!({"id": option_id.trim()})),
            )
        }
        "port_dictionaries" => (
            Method::POST,
            "/api/dictionary/port/data",
            Vec::new(),
            Some(json!({"pageIndex": page, "pageSize": page_size, "search": query})),
        ),
        "dictionaries" => (
            Method::GET,
            "/api/dictionary/manage/list",
            query_pairs(&[
                ("pageIndex", page.to_string()),
                ("pageSize", page_size.to_string()),
                ("search", query.to_owned()),
            ]),
            None,
        ),
        "plugins" => (
            Method::POST,
            "/api/plugin",
            Vec::new(),
            Some(json!({"pageIndex": page, "pageSize": page_size, "search": query})),
        ),
        "pocs" => (
            Method::POST,
            "/api/poc",
            Vec::new(),
            Some(json!({
                "pageIndex": page, "pageSize": page_size, "search": query,
                "filter": {"level": []}
            })),
        ),
        "projects" => (Method::GET, "/api/project/all", Vec::new(), None),
        _ => {
            return Err(UpstreamError::new(format!(
                "ScopeSentry does not support dynamic option kind: {kind}"
            )));
        }
    };
    let payload = scopesentry_request(
        client,
        connection,
        &token,
        method,
        endpoint,
        &params,
        body.as_ref(),
    )
    .await?;
    if kind == "template_detail" {
        let plugins = scopesentry_plugins(client, connection, &token).await?;
        let template = scopesentry_data(&payload);
        if !template.is_object() {
            return Err(UpstreamError::new(
                "ScopeSentry template detail response is invalid",
            ));
        }
        let summary = scope_template_summary(template, &plugins);
        let verification_token = scope_verification_token(template)?;
        return Ok(json!({
            "provider": PROVIDER_SCOPESENTRY,
            "resource_id": connection.id,
            "kind": kind,
            "options": {
                "detail": payload,
                "capability_summary": summary,
                "verification_token": verification_token
            }
        }));
    }
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "kind": kind,
        "options": scope_compact_options(&kind, &payload),
    }))
}

fn scope_ports(value: &str) -> Result<String, String> {
    let value = if value.trim().is_empty() {
        "80,443,8080,8082".to_owned()
    } else {
        value.trim().to_owned()
    };
    if value.len() > 200 {
        return Err("ScopeSentry ports value is too long".into());
    }
    for part in value.split(',') {
        let mut previous = 0_u16;
        for bound in part.split('-') {
            let port = bound
                .trim()
                .parse::<u16>()
                .map_err(|_| "ScopeSentry ports contains an invalid port".to_owned())?;
            if port == 0 || port < previous {
                return Err("ScopeSentry ports contains an invalid port".into());
            }
            previous = port;
        }
    }
    Ok(value)
}

fn scope_set_parameter(command: &str, name: &str, value: &str) -> String {
    let fields = command.split_whitespace().collect::<Vec<_>>();
    let mut replaced = false;
    let mut result = Vec::new();
    let mut index = 0;
    while index < fields.len() {
        let field = fields[index];
        if field == format!("-{name}") {
            result.push(format!("-{name}"));
            result.push(value.to_owned());
            replaced = true;
            index += if index + 1 < fields.len() { 2 } else { 1 };
            continue;
        }
        if field.starts_with(&format!("-{name}=")) {
            result.push(format!("-{name}={value}"));
            replaced = true;
        } else {
            result.push(field.to_owned());
        }
        index += 1;
    }
    if !replaced {
        result.push(format!("-{name}"));
        result.push(value.to_owned());
    }
    result.join(" ")
}

fn scope_update_parameters(template: &mut Value, module: &str, update: impl Fn(&str) -> String) {
    for key in ["Parameters", "ParameterLists"] {
        if let Some(parameters) = template
            .get_mut(key)
            .and_then(Value::as_object_mut)
            .and_then(|parameters| parameters.get_mut(module))
            .and_then(Value::as_object_mut)
        {
            for value in parameters.values_mut() {
                let current = value.as_str().unwrap_or("").to_owned();
                *value = json!(update(&current));
            }
        }
    }
}

fn scope_capability_set(options: &Value) -> Result<(HashSet<String>, bool), String> {
    let configured = options.get("enabled_capabilities").is_some();
    let values = option_strings(
        "ScopeSentry",
        options,
        "enabled_capabilities",
        &[],
        SCOPE_REQUIRED_CAPABILITIES.len(),
        64,
    )?;
    if configured && values.is_empty() {
        return Err("ScopeSentry enabled_capabilities must contain at least one capability".into());
    }
    let mut result = HashSet::new();
    for value in values {
        let capability = value.trim().to_ascii_lowercase();
        if !SCOPE_REQUIRED_CAPABILITIES.contains(&capability.as_str()) {
            return Err(format!(
                "ScopeSentry does not support template capability: {capability}"
            ));
        }
        result.insert(capability);
    }
    if result.contains("service_fingerprint") && !result.contains("port_scan") {
        return Err("ScopeSentry service_fingerprint requires port_scan".into());
    }
    if (result.contains("site_capture") || result.contains("tls_probe"))
        && !result.contains("site_identify")
    {
        return Err("ScopeSentry site_capture/tls_probe requires site_identify".into());
    }
    Ok((result, configured))
}

fn scope_enable_installed_plugins(
    template: &mut Value,
    options: &Value,
    plugins: &[Value],
) -> Result<Vec<Value>, String> {
    let (capabilities, configured) = scope_capability_set(options)?;
    if !configured {
        return Ok(Vec::new());
    }
    let mut enabled = Vec::new();
    let mut missing = Vec::new();
    let parameters = template
        .get("Parameters")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let parameter_lists = template
        .get("ParameterLists")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (capability, module, names) in SCOPE_CAPABILITY_MODULES {
        if !capabilities.contains(*capability)
            || scope_capability_enabled(template, plugins, module, names)
        {
            continue;
        }
        let mut candidates = scope_module_candidates(plugins, module, names);
        let system = candidates
            .iter()
            .copied()
            .filter(|plugin| scope_plugin_bool(plugin.get("isSystem")))
            .collect::<Vec<_>>();
        if !system.is_empty() {
            candidates = system;
        }
        if candidates.is_empty() {
            missing.push(format!("{capability} ({module})"));
            continue;
        }
        let mut selection = template
            .get(*module)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut selected = selection
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<HashSet<_>>();
        let mut module_parameters = parameters
            .get(*module)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut module_parameter_lists = parameter_lists
            .get(*module)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for plugin in candidates {
            let hash = first_string(plugin, &["hash"]);
            if selected.insert(hash.clone()) {
                selection.push(json!(hash));
            }
            module_parameters.insert(
                hash.clone(),
                json!(
                    plugin
                        .get("parameter")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                ),
            );
            if let Some(parameter_list) = plugin
                .get("parameterList")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
            {
                module_parameter_lists.insert(hash.clone(), json!(parameter_list.trim()));
            }
            enabled.push(json!({
                "capability": capability,
                "module": module,
                "plugin": first_string(plugin, &["name"]),
                "hash": hash
            }));
        }
        template[*module] = json!(selection);
        let parameters_mut = template
            .as_object_mut()
            .and_then(|object| {
                object
                    .entry("Parameters")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
            })
            .ok_or_else(|| "invalid ScopeSentry template Parameters".to_owned())?;
        parameters_mut.insert((*module).to_owned(), Value::Object(module_parameters));
        let lists_mut = template
            .as_object_mut()
            .and_then(|object| {
                object
                    .entry("ParameterLists")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
            })
            .ok_or_else(|| "invalid ScopeSentry template ParameterLists".to_owned())?;
        lists_mut.insert((*module).to_owned(), Value::Object(module_parameter_lists));
    }
    if !missing.is_empty() {
        return Err(format!(
            "ScopeSentry upstream does not have installed plugins for: {}",
            missing.join(", ")
        ));
    }
    Ok(enabled)
}

fn scope_customize_template(
    source: &Value,
    name: &str,
    options: &Value,
    plugins: &[Value],
) -> Result<Value, String> {
    const ALLOWED: &[&str] = &[
        "enabled_capabilities",
        "ports",
        "concurrency",
        "site_capture",
        "tls_probe",
        "poc_ids",
    ];
    check_unknown_options("ScopeSentry template", options, ALLOWED)?;
    let mut result = source.clone();
    if let Some(object) = result.as_object_mut() {
        object.remove("id");
        object.insert("name".into(), json!(name));
        object.insert("TaskName".into(), json!(""));
    }
    let (capabilities, configured) = scope_capability_set(options)?;
    if configured {
        for (capability, module, _) in SCOPE_CAPABILITY_MODULES {
            if capabilities.contains(*capability) {
                continue;
            }
            result[*module] = json!([]);
            for key in ["Parameters", "ParameterLists"] {
                if let Some(parameter) = result
                    .get_mut(key)
                    .and_then(Value::as_object_mut)
                    .and_then(|object| object.get_mut(*module))
                    .and_then(Value::as_object_mut)
                {
                    parameter.clear();
                }
            }
        }
    }
    if options.get("ports").is_some() {
        let ports = scope_ports(options.get("ports").and_then(Value::as_str).unwrap_or(""))?;
        if !scope_selection_enabled(result.get("PortScan")) {
            return Err("ScopeSentry ports requires port_scan".into());
        }
        scope_update_parameters(&mut result, "PortScan", |command| {
            scope_set_parameter(command, "port", &ports)
        });
    }
    if options.get("concurrency").is_some() {
        let concurrency = option_i64("ScopeSentry", options, "concurrency", 20, 1, 200)?;
        if !scope_selection_enabled(result.get("PortScan")) {
            return Err("ScopeSentry concurrency requires port_scan".into());
        }
        scope_update_parameters(&mut result, "PortScan", |command| {
            scope_set_parameter(command, "b", &concurrency.to_string())
        });
    }
    let site_enabled = scope_selection_enabled(result.get("AssetMapping"));
    for field in ["site_capture", "tls_probe"] {
        if options.get(field).is_none() && !configured {
            continue;
        }
        let mut value = capabilities.contains(field);
        if options.get(field).is_some() {
            value = option_bool("ScopeSentry", options, field, value)?;
        }
        if value && !site_enabled {
            return Err(format!(
                "ScopeSentry enabling {field} requires site_identify"
            ));
        }
        if site_enabled {
            let flag = if field == "site_capture" {
                "screenshot"
            } else {
                "tlsprobe"
            };
            scope_update_parameters(&mut result, "AssetMapping", |command| {
                scope_set_parameter(command, flag, if value { "true" } else { "false" })
            });
        }
    }
    if options.get("poc_ids").is_some() {
        let poc_ids = option_strings("ScopeSentry", options, "poc_ids", &[], 500, 200)?;
        if !poc_ids.is_empty() && !scope_selection_enabled(result.get("VulnerabilityScan")) {
            return Err("ScopeSentry poc_ids requires vulnerability_scan".into());
        }
        result["VulList"] = json!(poc_ids);
        result["vullist"] = json!(poc_ids);
    }
    let summary = scope_template_summary(&result, plugins);
    if configured {
        let actual = summary
            .get("capabilities")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let missing = capabilities
            .iter()
            .filter(|capability| {
                !actual
                    .get(capability.as_str())
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .cloned()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "ScopeSentry base template lacks requested capabilities: {}",
                missing.join(", ")
            ));
        }
    }
    Ok(result)
}

async fn scope_template_by_name(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    token: &str,
    name: &str,
) -> Result<Option<String>, UpstreamError> {
    let payload = scopesentry_request(
        client,
        connection,
        token,
        Method::POST,
        "/api/task/template",
        &[],
        Some(&json!({"pageIndex": 1, "pageSize": 100, "query": name, "search": name})),
    )
    .await?;
    Ok(scopesentry_collection(&payload)
        .into_iter()
        .find_map(|item| {
            first_string(&item, &["name"])
                .eq_ignore_ascii_case(name)
                .then(|| first_string(&item, &["id"]))
                .filter(|id| !id.is_empty())
        }))
}

async fn scopesentry_create_template(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    name: &str,
    preset_id: &str,
    base_template_id: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    let token = scopesentry_session(client, connection).await?;
    let existing = scope_template_by_name(client, connection, &token, name).await?;
    if existing.is_some() && preset_id.is_empty() {
        return Err(UpstreamError::new(format!(
            "ScopeSentry template already exists: {name}"
        )));
    }
    let mut base_id = if existing.is_some() {
        existing.clone().unwrap_or_default()
    } else if !base_template_id.trim().is_empty() {
        if !is_scope_object_id(base_template_id.trim()) {
            return Err(UpstreamError::new(
                "ScopeSentry base_template_id is invalid",
            ));
        }
        base_template_id.trim().to_ascii_lowercase()
    } else {
        scope_template_by_name(client, connection, &token, "default")
            .await?
            .ok_or_else(|| UpstreamError::new("ScopeSentry default template was not found"))?
    };
    let detail = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/template/detail",
        &[],
        Some(&json!({"id": base_id})),
    )
    .await?;
    let source = scopesentry_data(&detail);
    if !source.is_object() {
        return Err(UpstreamError::new(
            "ScopeSentry base template detail is invalid",
        ));
    }
    let plugins = scopesentry_plugins(client, connection, &token).await?;
    let mut baseline = source.clone();
    if let Some(object) = baseline.as_object_mut() {
        object.remove("id");
        object.insert("name".into(), json!(name));
        object.insert("TaskName".into(), json!(""));
    }
    let mut enabled_source = source.clone();
    let auto_enabled = if options.get("enabled_capabilities").is_some() {
        scope_enable_installed_plugins(&mut enabled_source, options, &plugins)
            .map_err(UpstreamError::new)?
    } else {
        Vec::new()
    };
    let profile = scope_customize_template(&enabled_source, name, options, &plugins)
        .map_err(UpstreamError::new)?;
    let existing_id = existing.clone().unwrap_or_default();
    if !existing_id.is_empty() && baseline == profile {
        let summary = scope_template_summary(source, &plugins);
        return Ok(json!({
            "provider": PROVIDER_SCOPESENTRY,
            "resource_id": connection.id,
            "template_kind": "task_template",
            "template_id": existing_id,
            "template_name": name,
            "reused": true,
            "repaired": false,
            "capability_summary": summary,
            "verification_token": scope_verification_token(source)?,
            "auto_enabled_plugins": auto_enabled,
        }));
    }
    scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/template/save",
        &[],
        Some(&json!({"id": existing_id, "result": profile})),
    )
    .await?;
    if !existing_id.is_empty() {
        let detail = scopesentry_request(
            client,
            connection,
            &token,
            Method::POST,
            "/api/task/template/detail",
            &[],
            Some(&json!({"id": existing_id})),
        )
        .await?;
        let template = scopesentry_data(&detail);
        return Ok(json!({
            "provider": PROVIDER_SCOPESENTRY,
            "resource_id": connection.id,
            "template_kind": "task_template",
            "template_id": existing_id,
            "template_name": name,
            "base_template_id": base_id,
            "reused": true,
            "repaired": true,
            "capability_summary": scope_template_summary(template, &plugins),
            "verification_token": scope_verification_token(template)?,
            "auto_enabled_plugins": auto_enabled,
        }));
    }
    for _ in 0..10 {
        if let Some(template_id) = scope_template_by_name(client, connection, &token, name).await? {
            let detail = scopesentry_request(
                client,
                connection,
                &token,
                Method::POST,
                "/api/task/template/detail",
                &[],
                Some(&json!({"id": template_id})),
            )
            .await?;
            let template = scopesentry_data(&detail);
            return Ok(json!({
                "provider": PROVIDER_SCOPESENTRY,
                "resource_id": connection.id,
                "template_kind": "task_template",
                "template_id": template_id,
                "template_name": name,
                "base_template_id": base_id,
                "reused": false,
                "repaired": false,
                "capability_summary": scope_template_summary(template, &plugins),
                "verification_token": scope_verification_token(template)?,
                "auto_enabled_plugins": auto_enabled,
            }));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = &mut base_id;
    Err(UpstreamError::new(format!(
        "ScopeSentry template was saved but could not be found: {name}"
    )))
}

#[allow(clippy::too_many_arguments)]
fn scope_prune_template(
    source: &Value,
    name: &str,
    ports: &str,
    concurrency: i64,
    port_scan: bool,
    site_identify: bool,
    site_capture: bool,
    tls_probe: bool,
) -> Value {
    let mut result = source.clone();
    if let Some(object) = result.as_object_mut() {
        object.remove("id");
        object.insert("name".into(), json!(name));
        object.insert("TaskName".into(), json!(""));
        object.insert("VulList".into(), json!([]));
        object.insert("vullist".into(), json!([]));
    }
    let keep: HashMap<&str, bool> = HashMap::from([
        ("PortScan", port_scan),
        ("PortFingerprint", port_scan),
        ("AssetMapping", site_identify),
        ("AssetHandle", true),
    ]);
    let modules = [
        "TargetHandler",
        "SubdomainScan",
        "SubdomainSecurity",
        "PortScanPreparation",
        "PortScan",
        "PortFingerprint",
        "AssetMapping",
        "AssetHandle",
        "URLScan",
        "WebCrawler",
        "URLSecurity",
        "DirScan",
        "VulnerabilityScan",
        "PassiveScan",
    ];
    for module in modules {
        if !keep.get(module).copied().unwrap_or(false) {
            result[module] = json!([]);
        }
    }
    for key in ["Parameters", "ParameterLists"] {
        if let Some(parameters) = result.get_mut(key).and_then(Value::as_object_mut) {
            for module in modules {
                if !keep.get(module).copied().unwrap_or(false) {
                    parameters.insert(module.to_owned(), json!({}));
                }
            }
        }
    }
    if port_scan {
        scope_update_parameters(&mut result, "PortScan", |_| {
            format!("-port {ports} -b {concurrency} -t 5000")
        });
    }
    if site_identify {
        scope_update_parameters(&mut result, "AssetMapping", |_| {
            format!(
                "-cdncheck true -screenshot {} -tlsprobe {}",
                if site_capture { "true" } else { "false" },
                if tls_probe { "true" } else { "false" }
            )
        });
    }
    result
}

fn scope_low_load_template_name(
    ports: &str,
    concurrency: i64,
    port_scan: bool,
    site_identify: bool,
    site_capture: bool,
    tls_probe: bool,
) -> String {
    let profile = format!(
        "ports={ports};concurrency={concurrency};port_scan={port_scan};site_identify={site_identify};site_capture={site_capture};tls_probe={tls_probe}"
    );
    let digest = Sha256::digest(profile.as_bytes());
    format!("CyberStrikeAI low-load {}", hex::encode(&digest[..6]))
}

async fn scope_ensure_template(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    token: &str,
    options: &Value,
) -> Result<String, UpstreamError> {
    let ports = scope_ports(options.get("ports").and_then(Value::as_str).unwrap_or(""))
        .map_err(UpstreamError::new)?;
    let port_scan =
        option_bool("ScopeSentry", options, "port_scan", true).map_err(UpstreamError::new)?;
    let site_identify =
        option_bool("ScopeSentry", options, "site_identify", true).map_err(UpstreamError::new)?;
    if !port_scan && !site_identify {
        return Err(UpstreamError::new(
            "ScopeSentry requires port_scan or site_identify",
        ));
    }
    let concurrency = option_i64("ScopeSentry", options, "concurrency", 20, 1, 200)
        .map_err(UpstreamError::new)?;
    let site_capture =
        option_bool("ScopeSentry", options, "site_capture", false).map_err(UpstreamError::new)?;
    let tls_probe =
        option_bool("ScopeSentry", options, "tls_probe", false).map_err(UpstreamError::new)?;
    let template_name = scope_low_load_template_name(
        &ports,
        concurrency,
        port_scan,
        site_identify,
        site_capture,
        tls_probe,
    );
    let existing = scope_template_by_name(client, connection, token, &template_name).await?;
    let default_id = scope_template_by_name(client, connection, token, "default")
        .await?
        .ok_or_else(|| UpstreamError::new("ScopeSentry default template was not found"))?;
    let detail = scopesentry_request(
        client,
        connection,
        token,
        Method::POST,
        "/api/task/template/detail",
        &[],
        Some(&json!({"id": default_id})),
    )
    .await?;
    let source = scopesentry_data(&detail);
    if !source.is_object() {
        return Err(UpstreamError::new(
            "ScopeSentry default template detail is invalid",
        ));
    }
    let profile = scope_prune_template(
        source,
        &template_name,
        &ports,
        concurrency,
        port_scan,
        site_identify,
        site_capture,
        tls_probe,
    );
    scopesentry_request(
        client,
        connection,
        token,
        Method::POST,
        "/api/task/template/save",
        &[],
        Some(&json!({"id": existing.clone().unwrap_or_default(), "result": profile})),
    )
    .await?;
    if let Some(id) = existing {
        return Ok(id);
    }
    for _ in 0..10 {
        if let Some(id) = scope_template_by_name(client, connection, token, &template_name).await? {
            return Ok(id);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(UpstreamError::new(
        "ScopeSentry low-load template was saved but could not be found",
    ))
}

fn scope_validate_capability_expectations(options: &Value, summary: &Value) -> Result<(), String> {
    let required_scope = option_enum(
        "ScopeSentry",
        options,
        "required_port_scope",
        "",
        &["", "all", "top1000", "top100", "custom"],
    )?;
    let actual_scope = summary
        .get("port_scope")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !required_scope.is_empty() && required_scope != actual_scope {
        return Err(format!(
            "ScopeSentry template port scope mismatch: required {required_scope}, actual {actual_scope} ({})",
            summary
                .get("port_expression")
                .and_then(Value::as_str)
                .unwrap_or("")
        ));
    }
    let required = option_strings(
        "ScopeSentry",
        options,
        "required_capabilities",
        &[],
        SCOPE_REQUIRED_CAPABILITIES.len(),
        64,
    )?;
    let capabilities = summary
        .get("capabilities")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut missing = Vec::new();
    for capability in required {
        let capability = capability.trim().to_ascii_lowercase();
        if !SCOPE_REQUIRED_CAPABILITIES.contains(&capability.as_str()) {
            return Err(format!(
                "ScopeSentry does not support capability assertion: {capability}"
            ));
        }
        if !capabilities
            .get(&capability)
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            missing.push(capability);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "ScopeSentry template does not enable required capabilities: {}",
            missing.join(", ")
        ));
    }
    Ok(())
}

fn scope_select_nodes(
    upstream: &Value,
    requested: &[String],
    all_nodes: bool,
) -> Result<Vec<String>, String> {
    let available = scopesentry_online_nodes(upstream);
    if available.is_empty() {
        return Err("ScopeSentry returned no online scan nodes".into());
    }
    if all_nodes {
        return Ok(available);
    }
    if requested.is_empty() {
        return Ok(vec![available[0].clone()]);
    }
    let lookup = available.into_iter().collect::<HashSet<_>>();
    for node in requested {
        if !lookup.contains(node) {
            return Err(format!("ScopeSentry node is offline: {node}"));
        }
    }
    Ok(requested.to_vec())
}

fn scope_source_filter(options: &Value) -> Result<Value, String> {
    let Some(value) = options.get("source_filter") else {
        return Ok(json!({}));
    };
    if value.is_null() {
        return Ok(json!({}));
    }
    let object = value
        .as_object()
        .ok_or_else(|| "ScopeSentry source_filter must be an object".to_owned())?;
    if object.len() > 50 {
        return Err("ScopeSentry source_filter contains too many fields".into());
    }
    let mut result = Map::new();
    for (key, raw) in object {
        if key.is_empty()
            || key.len() > 100
            || !key
                .chars()
                .next()
                .is_some_and(|value| value.is_ascii_alphabetic())
            || !key
                .chars()
                .all(|value| value.is_ascii_alphanumeric() || matches!(value, '_' | '.' | '-'))
            || key.contains("..")
        {
            return Err(format!("ScopeSentry source_filter field is invalid: {key}"));
        }
        let items = raw
            .as_array()
            .ok_or_else(|| format!("ScopeSentry source_filter.{key} must be an array"))?;
        if items.len() > 1000 {
            return Err(format!(
                "ScopeSentry source_filter.{key} exceeds 1000 items"
            ));
        }
        if items
            .iter()
            .any(|item| !(item.is_string() || item.is_boolean() || item.is_number()))
        {
            return Err(format!(
                "ScopeSentry source_filter.{key} contains an unsupported value"
            ));
        }
        result.insert(key.clone(), raw.clone());
    }
    Ok(Value::Object(result))
}

async fn scopesentry_create_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    name: &str,
    target: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    const ALLOWED: &[&str] = &[
        "template_id",
        "node_names",
        "all_nodes",
        "ignore",
        "duplicates",
        "target_source",
        "project_ids",
        "source_search",
        "source_limit",
        "source_filter",
        "scheduled",
        "cycle_type",
        "hour",
        "minute",
        "day",
        "week",
        "port_scan",
        "site_identify",
        "ports",
        "concurrency",
        "site_capture",
        "tls_probe",
        "template_verification_token",
        "required_port_scope",
        "required_capabilities",
    ];
    let options = if options.is_null() {
        &json!({})
    } else {
        options
    };
    check_unknown_options("ScopeSentry", options, ALLOWED).map_err(UpstreamError::new)?;
    let target = target.trim();
    if target.chars().count() > 10_000 {
        return Err(UpstreamError::new(
            "ScopeSentry target must not exceed 10000 characters",
        ));
    }
    let target_source = option_enum(
        "ScopeSentry",
        options,
        "target_source",
        "general",
        &["general", "project", "asset", "RootDomain", "subdomain"],
    )
    .map_err(UpstreamError::new)?;
    if target_source == "general" && target.is_empty() {
        return Err(UpstreamError::new(
            "ScopeSentry general mode requires a target",
        ));
    }
    let token = scopesentry_session(client, connection).await?;
    let nodes_payload = scopesentry_request(
        client,
        connection,
        &token,
        Method::GET,
        "/api/node/online",
        &[],
        None,
    )
    .await?;
    let plugins = scopesentry_plugins(client, connection, &token).await?;
    let all_nodes =
        option_bool("ScopeSentry", options, "all_nodes", false).map_err(UpstreamError::new)?;
    let requested_nodes = option_strings("ScopeSentry", options, "node_names", &[], 100, 200)
        .map_err(UpstreamError::new)?;
    let selected_nodes = scope_select_nodes(&nodes_payload, &requested_nodes, all_nodes)
        .map_err(UpstreamError::new)?;
    let template_id =
        option_string("ScopeSentry", options, "template_id", "", 64).map_err(UpstreamError::new)?;
    let (template_id, template_summary) = if !template_id.is_empty() {
        if !is_scope_object_id(&template_id) {
            return Err(UpstreamError::new("ScopeSentry template_id is invalid"));
        }
        for field in [
            "port_scan",
            "site_identify",
            "ports",
            "concurrency",
            "site_capture",
            "tls_probe",
        ] {
            if options.get(field).is_some() {
                return Err(UpstreamError::new(format!(
                    "ScopeSentry cannot override {field} when template_id is supplied"
                )));
            }
        }
        let verification_token = option_string(
            "ScopeSentry",
            options,
            "template_verification_token",
            "",
            100,
        )
        .map_err(UpstreamError::new)?;
        if verification_token.is_empty() {
            return Err(UpstreamError::new(format!(
                "ScopeSentry template_id {template_id} requires template_verification_token from template_detail"
            )));
        }
        let detail = scopesentry_request(
            client,
            connection,
            &token,
            Method::POST,
            "/api/task/template/detail",
            &[],
            Some(&json!({"id": template_id})),
        )
        .await?;
        let template = scopesentry_data(&detail);
        let summary = scope_template_summary(template, &plugins);
        let actual_token = scope_verification_token(template)?;
        if verification_token != actual_token {
            return Err(UpstreamError::new(format!(
                "ScopeSentry template changed after inspection; re-query template_detail for {template_id}"
            )));
        }
        scope_validate_capability_expectations(options, &summary).map_err(UpstreamError::new)?;
        (template_id, summary)
    } else {
        let template_id = scope_ensure_template(client, connection, &token, options).await?;
        let detail = scopesentry_request(
            client,
            connection,
            &token,
            Method::POST,
            "/api/task/template/detail",
            &[],
            Some(&json!({"id": template_id})),
        )
        .await?;
        let summary = scope_template_summary(scopesentry_data(&detail), &plugins);
        (template_id, summary)
    };
    let task_name = if name.trim().is_empty() {
        format!(
            "CyberStrikeAI ASM {}",
            chrono::Utc::now().format("%Y%m%d-%H%M%S%.3f")
        )
    } else {
        name.trim().to_owned()
    };
    if task_name.chars().count() > 150 {
        return Err(UpstreamError::new(
            "ScopeSentry task name must not exceed 150 characters",
        ));
    }
    let ignore =
        option_string("ScopeSentry", options, "ignore", "", 10_000).map_err(UpstreamError::new)?;
    let duplicates = option_enum(
        "ScopeSentry",
        options,
        "duplicates",
        "None",
        &["None", "subdomain"],
    )
    .map_err(UpstreamError::new)?;
    let project_ids = option_strings("ScopeSentry", options, "project_ids", &[], 100, 64)
        .map_err(UpstreamError::new)?;
    for id in &project_ids {
        if !is_scope_object_id(id) {
            return Err(UpstreamError::new(
                "ScopeSentry project_ids contains an invalid ID",
            ));
        }
    }
    if target_source == "project" && project_ids.is_empty() {
        return Err(UpstreamError::new(
            "ScopeSentry project target_source requires project_ids",
        ));
    }
    let source_search = option_string("ScopeSentry", options, "source_search", "", 1000)
        .map_err(UpstreamError::new)?;
    let source_limit = option_i64("ScopeSentry", options, "source_limit", 1000, 1, 100_000)
        .map_err(UpstreamError::new)?;
    let source_filter = scope_source_filter(options).map_err(UpstreamError::new)?;
    let scheduled =
        option_bool("ScopeSentry", options, "scheduled", false).map_err(UpstreamError::new)?;
    let cycle_type = option_enum(
        "ScopeSentry",
        options,
        "cycle_type",
        "daily",
        &["daily", "ndays", "nhours", "weekly", "monthly"],
    )
    .map_err(UpstreamError::new)?;
    let hour = option_i64("ScopeSentry", options, "hour", 0, 0, 23).map_err(UpstreamError::new)?;
    let minute =
        option_i64("ScopeSentry", options, "minute", 0, 0, 59).map_err(UpstreamError::new)?;
    let day = option_i64("ScopeSentry", options, "day", 1, 1, 31).map_err(UpstreamError::new)?;
    let week = option_i64("ScopeSentry", options, "week", 1, 0, 6).map_err(UpstreamError::new)?;
    let endpoint = if scheduled {
        "/api/task/scheduled/add"
    } else {
        "/api/task/add"
    };
    let request_body = json!({
        "name": task_name,
        "node": selected_nodes,
        "allNode": all_nodes,
        "scheduledTasks": scheduled,
        "target": target,
        "ignore": ignore,
        "template": template_id,
        "project": project_ids,
        "search": source_search,
        "filter": source_filter,
        "duplicates": duplicates,
        "targetSource": target_source,
        "targetNumber": source_limit,
        "targetIds": [],
        "bindProject": null,
        "cycleType": cycle_type,
        "hour": hour,
        "minute": minute,
        "day": day,
        "week": week
    });
    scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        endpoint,
        &[],
        Some(&request_body),
    )
    .await?;
    let list_endpoint = if scheduled {
        "/api/task/scheduled"
    } else {
        "/api/task/"
    };
    for _ in 0..15 {
        let listed = scopesentry_request(
            client,
            connection,
            &token,
            Method::POST,
            list_endpoint,
            &[],
            Some(&json!({"pageIndex": 1, "pageSize": 20, "search": task_name})),
        )
        .await?;
        if let Some(mut task) = scopesentry_collection(&listed).into_iter().find(|task| {
            first_string(task, &["name"]) == task_name
                && is_scope_object_id(&first_string(task, &["id"]))
        }) {
            if scheduled {
                task["status"] = json!("submitted");
                task["stage"] = json!("scheduled");
                task["task_kind"] = json!("scheduled");
            }
            return Ok(json!({
                "provider": PROVIDER_SCOPESENTRY,
                "resource_id": connection.id,
                "remote_task_id": first_string(&task, &["id"]),
                "task": task,
                "template_id": template_id,
                "nodes": selected_nodes,
                "template_verified": true,
                "effective_template": template_summary,
                "scheduled": scheduled,
                "execution_profile": {
                    "kind": "template",
                    "label": "ScopeSentry 模板",
                    "id": template_id,
                    "name": template_summary.get("template_name").and_then(Value::as_str).unwrap_or("")
                }
            }));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(UpstreamError::new(
        "ScopeSentry task was submitted but its ID could not be read",
    ))
}

fn scope_normalized_status(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str).map(str::trim) {
        Some("1") | Some("running") => "running",
        Some("2") | Some("stopped") => "stopped",
        Some("3") | Some("completed") => "completed",
        _ => "unknown",
    }
}

async fn scopesentry_enrich_template_profile(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    token: &str,
    task: &mut Value,
) {
    let template_id = first_string(task, &["template", "template_id", "templateId"]);
    if !is_scope_object_id(&template_id) {
        return;
    }
    let Ok(detail) = scopesentry_request(
        client,
        connection,
        token,
        Method::POST,
        "/api/task/template/detail",
        &[],
        Some(&json!({"id": template_id})),
    )
    .await
    else {
        return;
    };
    let name = first_string(scopesentry_data(&detail), &["name"]);
    if !name.is_empty() {
        task["template_name"] = json!(name);
        task["execution_profile"] = json!({
            "kind": "template",
            "label": "ScopeSentry 模板",
            "id": template_id,
            "name": name
        });
    }
}

async fn scopesentry_list_tasks(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    page: i64,
    page_size: i64,
    _status: &str,
    query: &str,
) -> Result<Value, UpstreamError> {
    let (page, page_size) = normalize_pagination(page, page_size);
    let token = scopesentry_session(client, connection).await?;
    let body = json!({
        "pageIndex": page,
        "pageSize": page_size,
        "search": query.trim()
    });
    let immediate = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/",
        &[],
        Some(&body),
    )
    .await?;
    let scheduled = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/scheduled",
        &[],
        Some(&body),
    )
    .await?;
    let mut tasks = scopesentry_collection(&immediate);
    for task in &mut tasks {
        scopesentry_enrich_template_profile(client, connection, &token, task).await;
    }
    let mut scheduled_tasks = scopesentry_collection(&scheduled);
    for task in &mut scheduled_tasks {
        if let Some(object) = task.as_object_mut() {
            object.insert("status".into(), json!("submitted"));
            object.insert("stage".into(), json!("scheduled"));
            object.insert("task_kind".into(), json!("scheduled"));
        }
        scopesentry_enrich_template_profile(client, connection, &token, task).await;
    }
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "tasks": immediate,
        "scheduled_tasks": scheduled,
        "page": page,
        "page_size": page_size,
    }))
}

async fn scopesentry_get_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
) -> Result<Value, UpstreamError> {
    if !is_scope_object_id(task_id) {
        return Err(UpstreamError::new("ScopeSentry task ID is invalid"));
    }
    let token = scopesentry_session(client, connection).await?;
    let immediate = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/detail",
        &[],
        Some(&json!({"id": task_id})),
    )
    .await;
    if let Ok(mut payload) = immediate {
        let mut task = scopesentry_data(&payload).clone();
        if first_string(&task, &["id"]).eq_ignore_ascii_case(task_id) {
            scopesentry_enrich_template_profile(client, connection, &token, &mut task).await;
            let status = task.get("status").cloned();
            payload["task"] = task;
            payload["task_kind"] = json!("immediate");
            payload["normalized_status"] = json!(scope_normalized_status(status.as_ref()));
            return Ok(payload);
        }
    }
    let mut scheduled = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/scheduled/detail",
        &[],
        Some(&json!({"id": task_id})),
    )
    .await?;
    let mut task = scopesentry_data(&scheduled).clone();
    if !first_string(&task, &["id"]).eq_ignore_ascii_case(task_id) {
        return Err(UpstreamError::new(
            "ScopeSentry scheduled task detail is invalid",
        ));
    }
    task["status"] = json!("submitted");
    task["stage"] = json!("scheduled");
    task["task_kind"] = json!("scheduled");
    scopesentry_enrich_template_profile(client, connection, &token, &mut task).await;
    scheduled["task"] = task;
    scheduled["normalized_status"] = json!("submitted");
    scheduled["task_kind"] = json!("scheduled");
    Ok(scheduled)
}

async fn scopesentry_list_assets(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
    asset_type: &str,
    query: &str,
    page: i64,
    page_size: i64,
) -> Result<Value, UpstreamError> {
    let asset_type = if asset_type.trim().is_empty() {
        "site".to_owned()
    } else {
        asset_type.trim().to_ascii_lowercase()
    };
    let (path, field, index) = match asset_type.as_str() {
        "site" => ("/api/assets/asset", "domain", "asset"),
        "domain" => ("/api/assets/subdomain", "domain", "subdomain"),
        "ip" => ("/api/assets/ip", "ip", "IPAsset"),
        "url" => ("/api/assets/url", "url", "UrlScan"),
        "service" => ("/api/assets/ip", "service", "IPAsset"),
        "crawler" => ("/api/assets/crawler", "url", "crawler"),
        "sensitive" => ("/api/assets/sensitive", "url", "SensitiveResult"),
        "directory" => ("/api/assets/dirscan", "url", "DirScanResult"),
        "takeover" => (
            "/api/assets/subdomain/taker",
            "domain",
            "SubdomainTakerResult",
        ),
        "vulnerability" => ("/api/assets/vulnerability", "url", "vulnerability"),
        _ => {
            return Err(UpstreamError::new(format!(
                "ScopeSentry does not support result type: {asset_type}"
            )));
        }
    };
    let token = scopesentry_session(client, connection).await?;
    let mut expressions = Vec::new();
    let mut exact_task_name = String::new();
    if !task_id.trim().is_empty() {
        if !is_scope_object_id(task_id.trim()) {
            return Err(UpstreamError::new("ScopeSentry task ID is invalid"));
        }
        let detail = scopesentry_get_task(client, connection, task_id.trim()).await?;
        let task = detail.get("task").unwrap_or(&detail);
        let name = first_string(scopesentry_data(task), &["name"]);
        if name.is_empty() {
            return Err(UpstreamError::new(format!(
                "ScopeSentry task name is empty; refusing to fetch all assets for {}",
                task_id.trim()
            )));
        }
        exact_task_name = name.clone();
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        expressions.push(format!("task=\"{escaped}\""));
    }
    if !query.trim().is_empty() {
        if query.chars().count() > 500 {
            return Err(UpstreamError::new("ScopeSentry asset query is too long"));
        }
        let escaped = query.replace('\\', "\\\\").replace('"', "\\\"");
        expressions.push(format!("{field}=\"{escaped}\""));
    }
    let (page, page_size) = normalize_pagination(page, page_size);
    let body = json!({
        "pageIndex": page,
        "pageSize": page_size,
        "search": expressions.join("&&"),
        "filter": {},
        "sort": {}
    });
    let mut payload = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        path,
        &[],
        Some(&body),
    )
    .await?;
    let raw_page_count = scopesentry_collection(&payload).len();
    let mut filtered_out = 0_usize;
    if !exact_task_name.is_empty()
        && let Some(list) = payload
            .get_mut("data")
            .and_then(|data| data.get_mut("list"))
            .and_then(Value::as_array_mut)
    {
        let before = list.len();
        list.retain(|row| {
            let labels = ["taskName", "task_name", "task", "tasks"]
                .iter()
                .flat_map(|key| match row.get(*key) {
                    Some(Value::String(value)) => vec![value.trim().to_owned()],
                    Some(Value::Array(values)) => values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|value| value.trim().to_owned())
                        .collect(),
                    _ => Vec::new(),
                })
                .filter(|label| !label.is_empty())
                .collect::<Vec<_>>();
            labels.is_empty()
                || labels
                    .iter()
                    .any(|label| label.eq_ignore_ascii_case(&exact_task_name))
        });
        filtered_out = before.saturating_sub(list.len());
    }
    let mut total = payload
        .pointer("/data/total")
        .cloned()
        .unwrap_or(Value::Null);
    if total.is_null()
        && let Ok(total_payload) = scopesentry_request(
            client,
            connection,
            &token,
            Method::POST,
            "/api/assets/common/total",
            &[],
            Some(&json!({
                "pageIndex": page, "pageSize": page_size, "search": body["search"],
                "filter": body["filter"], "index": index
            })),
        )
        .await
    {
        total = total_payload
            .pointer("/data/total")
            .cloned()
            .unwrap_or(Value::Null);
    }
    if filtered_out > 0 && page == 1 && raw_page_count < page_size as usize {
        let kept = raw_page_count - filtered_out;
        total = json!(kept);
        if let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut) {
            data.insert("total".into(), json!(kept));
        }
    }
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "asset_type": asset_type,
        "results": payload,
        "total": total,
        "raw_page_count": raw_page_count,
        "filtered_out_count": filtered_out,
        "page": page,
        "page_size": page_size,
    }))
}

async fn scopesentry_stop_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
) -> Result<Value, UpstreamError> {
    if !is_scope_object_id(task_id) {
        return Err(UpstreamError::new("ScopeSentry task ID is invalid"));
    }
    let detail = scopesentry_get_task(client, connection, task_id).await?;
    if detail.get("task_kind").and_then(Value::as_str) == Some("scheduled")
        || detail
            .get("task")
            .and_then(|task| task.get("task_kind"))
            .and_then(Value::as_str)
            == Some("scheduled")
    {
        return Err(UpstreamError::new(
            "ScopeSentry scheduled tasks cannot be stopped; use manage_task action=delete",
        ));
    }
    let token = scopesentry_session(client, connection).await?;
    let payload = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        "/api/task/stop",
        &[],
        Some(&json!({"ids": [task_id]})),
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "response": payload,
    }))
}

async fn scopesentry_manage_task(
    client: &reqwest::Client,
    connection: &ResourceConnection,
    task_id: &str,
    action: &str,
    options: &Value,
) -> Result<Value, UpstreamError> {
    if !is_scope_object_id(task_id) {
        return Err(UpstreamError::new("ScopeSentry task ID is invalid"));
    }
    let detail = scopesentry_get_task(client, connection, task_id).await?;
    let scheduled = detail.get("task_kind").and_then(Value::as_str) == Some("scheduled")
        || detail
            .get("task")
            .and_then(|task| task.get("task_kind"))
            .and_then(Value::as_str)
            == Some("scheduled");
    let action = action.trim().to_ascii_lowercase();
    if scheduled && action != "delete" {
        return Err(UpstreamError::new(format!(
            "ScopeSentry scheduled tasks do not support {action}; only delete is allowed"
        )));
    }
    let (path, body) = match action.as_str() {
        "resume" => ("/api/task/start", json!({"ids": [task_id]})),
        "restart" => ("/api/task/retest", json!({"id": task_id})),
        "delete" if scheduled => {
            if options.as_object().is_some_and(|object| !object.is_empty()) {
                return Err(UpstreamError::new(
                    "ScopeSentry scheduled task deletion does not accept extra options",
                ));
            }
            ("/api/task/scheduled/delete", json!({"ids": [task_id]}))
        }
        "delete" => (
            "/api/task/delete",
            json!({
                "ids": [task_id],
                "delA": option_bool("ScopeSentry", options, "delete_results", false)
                    .map_err(UpstreamError::new)?
            }),
        ),
        _ => {
            return Err(UpstreamError::new(format!(
                "ScopeSentry does not support task action: {action}"
            )));
        }
    };
    let token = scopesentry_session(client, connection).await?;
    let payload = scopesentry_request(
        client,
        connection,
        &token,
        Method::POST,
        path,
        &[],
        Some(&body),
    )
    .await?;
    Ok(json!({
        "provider": PROVIDER_SCOPESENTRY,
        "resource_id": connection.id,
        "action": action,
        "response": payload,
    }))
}

#[cfg(test)]
mod be047_tests {
    use super::*;

    #[test]
    fn only_idempotent_methods_retry_after_401() {
        assert!(method_is_idempotent(&Method::GET));
        assert!(method_is_idempotent(&Method::PUT));
        assert!(method_is_idempotent(&Method::DELETE));
        assert!(!method_is_idempotent(&Method::POST));
        assert!(!method_is_idempotent(&Method::PATCH));
    }

    #[test]
    fn token_cache_is_capped() {
        for i in 0..(ARL_TOKEN_CACHE_MAX + 20) {
            arl_cache_put(format!("be047-{i}"), "tok".into());
        }
        let len = arl_token_cache().lock().unwrap().len();
        assert!(len <= ARL_TOKEN_CACHE_MAX, "cache len {len}");
    }
}
