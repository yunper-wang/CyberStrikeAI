use std::time::Duration;

use axum::Json;
use axum::extract::State;
use base64::Engine;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::{ApiError, AppState, Authenticated};

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct SpaceSearchRequest {
    provider: String,
    query: String,
    size: i64,
    page: i64,
    fields: String,
    full: bool,
}

#[derive(Debug, Deserialize)]
pub struct ParseRequest {
    provider: String,
    text: String,
}

#[derive(Debug, Clone, Default)]
struct ProviderConfig {
    api_key: String,
    base_url: String,
}

fn normalize_provider(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "fofa" => Some("fofa"),
        "zoomeye" | "zoom-eye" => Some("zoomeye"),
        "quake" => Some("quake"),
        "shodan" => Some("shodan"),
        _ => None,
    }
}

fn provider_label(provider: &str) -> &'static str {
    match provider {
        "zoomeye" => "ZoomEye",
        "quake" => "Quake",
        "shodan" => "Shodan",
        _ => "FOFA",
    }
}

fn default_fields(provider: &str) -> &'static str {
    match provider {
        "zoomeye" => "ip,port,domain,hostname,title,service,app,country,city",
        "quake" => {
            "ip,port,domain,service.name,service.http.title,location.country_cn,location.province_cn,location.city_cn"
        }
        "shodan" => {
            "ip_str,port,hostnames,domains,org,isp,location.country_name,location.city,product,transport"
        }
        _ => "host,ip,port,domain,title,protocol,country,region,city,server",
    }
}

fn provider_config_from_document(document: &serde_yaml::Value, provider: &str) -> ProviderConfig {
    let environment_key = match provider {
        "zoomeye" => "ZOOMEYE_API_KEY",
        "quake" => "QUAKE_API_KEY",
        "shodan" => "SHODAN_API_KEY",
        _ => "FOFA_API_KEY",
    };
    let environment_key = std::env::var(environment_key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut config = document
        .get(provider)
        .cloned()
        .and_then(|value| serde_json::to_value(value).ok())
        .map(|value| ProviderConfig {
            api_key: value
                .get("api_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned(),
            base_url: value
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned(),
        })
        .unwrap_or_default();
    if let Some(api_key) = environment_key {
        config.api_key = api_key;
    }
    if provider == "zoomeye" {
        config.base_url = config
            .base_url
            .replace("://api.zoomeye.org", "://api.zoomeye.ai");
    } else if provider == "quake" {
        config.base_url = config
            .base_url
            .replace("://quake.360.cn", "://quake.360.net");
    }
    if config.base_url.is_empty() {
        config.base_url = match provider {
            "zoomeye" => "https://api.zoomeye.ai/v2/search",
            "quake" => "https://quake.360.net/api/v3/search/quake_service",
            "shodan" => "https://api.shodan.io",
            _ => "https://fofa.info/api/v1/search/all",
        }
        .into();
    }
    config
}

fn provider_config(state: &AppState, provider: &str) -> ProviderConfig {
    let document = state
        .config_document
        .read()
        .map(|document| document.clone())
        .unwrap_or(serde_yaml::Value::Null);
    provider_config_from_document(&document, provider)
}

pub async fn search_configured(
    document: &serde_yaml::Value,
    provider: &str,
    query: &str,
    size: i64,
    page: i64,
    fields: &str,
    full: bool,
) -> Result<Value, String> {
    let provider = normalize_provider(provider).ok_or_else(|| {
        "provider is unsupported; expected fofa, zoomeye, quake or shodan".to_owned()
    })?;
    let query = query.trim();
    if query.is_empty() {
        return Err("query must not be empty".into());
    }
    let mut request = SpaceSearchRequest {
        provider: provider.to_owned(),
        query: query.to_owned(),
        size: if size <= 0 {
            100
        } else {
            size.clamp(1, 10_000)
        },
        page: if page <= 0 { 1 } else { page },
        fields: fields.trim().to_owned(),
        full,
    };
    if request.fields.is_empty() {
        request.fields = default_fields(provider).into();
    }
    if provider == "fofa" {
        request.fields = request
            .fields
            .split(',')
            .map(|field| {
                if field.trim() == "province" {
                    "region"
                } else {
                    field.trim()
                }
            })
            .collect::<Vec<_>>()
            .join(",");
    }
    let config = provider_config_from_document(document, provider);
    if config.api_key.is_empty() {
        return Err(format!(
            "{} API key is not configured",
            provider_label(provider)
        ));
    }
    let result = match provider {
        "fofa" => search_fofa(&config, request).await.map(|value| value.0),
        "zoomeye" => search_zoomeye(&config, request).await.map(|value| value.0),
        "quake" => search_quake(&config, request).await.map(|value| value.0),
        "shodan" => search_shodan(&config, request).await.map(|value| value.0),
        _ => unreachable!(),
    };
    result.map_err(|error| error.to_string())
}

fn search_client(timeout_seconds: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_seconds))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("failed to initialize asset search client: {error}"))
}

fn clean_fields(raw: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    raw.split(',')
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .filter(|field| seen.insert((*field).to_owned()))
        .map(str::to_owned)
        .collect()
}

fn value_by_path(row: &Value, path: &str) -> Value {
    if let Some(value) = row.get(path) {
        return value.clone();
    }
    let mut current = row;
    for part in path.split('.') {
        let Some(next) = current.get(part) else {
            return Value::Null;
        };
        current = next;
    }
    current.clone()
}

fn project_rows(rows: Vec<Value>, fields: &[String]) -> Vec<Value> {
    if fields.is_empty() {
        return rows;
    }
    rows.into_iter()
        .map(|row| {
            let mut projected = serde_json::Map::new();
            for field in fields {
                projected.insert(field.clone(), value_by_path(&row, field));
            }
            Value::Object(projected)
        })
        .collect()
}

fn response_error(value: &Value) -> Option<String> {
    for key in ["error", "message", "errmsg", "msg"] {
        if let Some(message) = value.get(key).and_then(Value::as_str)
            && !message.trim().is_empty()
        {
            return Some(message.trim().to_owned());
        }
    }
    None
}

fn rows_from_data(value: Option<&Value>) -> Result<Vec<Value>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    if let Some(rows) = value.as_array() {
        return Ok(rows.clone());
    }
    if let Some(object) = value.as_object() {
        for key in ["data", "items", "matches", "results", "list", "records"] {
            if let Some(rows) = object.get(key).and_then(Value::as_array) {
                return Ok(rows.clone());
            }
        }
        return Ok(Vec::new());
    }
    Err("asset search response contained an unexpected data shape".into())
}

pub async fn parse_natural_language(
    State(_state): State<AppState>,
    _authenticated: Authenticated,
    Json(request): Json<ParseRequest>,
) -> Result<Json<Value>, ApiError> {
    let provider = normalize_provider(&request.provider).ok_or_else(|| {
        ApiError::BadRequest(
            "provider is unsupported; expected fofa, zoomeye, quake or shodan".into(),
        )
    })?;
    let text = request.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("text must not be empty".into()));
    }
    Ok(Json(parse_query(provider, text)))
}

fn parse_query(provider: &str, text: &str) -> Value {
    if looks_like_native_query(provider, text) {
        return json!({
            "query": text,
            "explanation": "输入已符合当前搜索引擎的原生查询语法，按原文保留。",
            "warnings": []
        });
    }
    let ip_regex = Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}\b").expect("valid IPv4 regex");
    let domain_regex =
        Regex::new(r"(?i)\b(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}\b")
            .expect("valid domain regex");
    let port_regex =
        Regex::new(r"(?i)(?:port|端口)\s*[:：=]?\s*(\d{1,5})").expect("valid port regex");
    let mut clauses = Vec::new();
    let mut explanation = Vec::new();
    let mut consumed = Vec::new();

    if let Some(ip) = ip_regex.find(text) {
        clauses.push(match provider {
            "quake" => format!("ip:\"{}\"", ip.as_str()),
            "shodan" => format!("ip:{}", ip.as_str()),
            _ => format!("ip=\"{}\"", ip.as_str()),
        });
        consumed.push((ip.start(), ip.end()));
        explanation.push("识别到 IP 地址".to_owned());
    }
    if clauses.is_empty()
        && let Some(domain) = domain_regex.find(text)
    {
        clauses.push(match provider {
            "quake" => format!("domain:\"{}\"", domain.as_str()),
            "shodan" => format!("hostname:{}", domain.as_str()),
            "zoomeye" => format!("domain=\"{}\"", domain.as_str()),
            _ => format!("domain=\"{}\"", domain.as_str()),
        });
        consumed.push((domain.start(), domain.end()));
        explanation.push("识别到域名".to_owned());
    }
    if let Some(captures) = port_regex.captures(text)
        && let Ok(port) = captures[1].parse::<u16>()
    {
        clauses.push(match provider {
            "quake" | "shodan" => format!("port:{port}"),
            _ => format!("port={port}"),
        });
        explanation.push(format!("识别到端口 {port}"));
    }
    let lower = text.to_ascii_lowercase();
    for product in ["nginx", "apache", "openssh", "ssh", "http", "https", "rdp"] {
        if lower.contains(product) {
            clauses.push(match provider {
                "quake" => format!("service.name:\"{product}\""),
                "shodan" => format!("product:{product}"),
                "zoomeye" => format!("app=\"{product}\""),
                _ => format!("app=\"{product}\""),
            });
            explanation.push(format!("识别到产品/服务 {product}"));
            break;
        }
    }
    for (chinese, code) in [
        ("中国", "CN"),
        ("美国", "US"),
        ("日本", "JP"),
        ("德国", "DE"),
        ("英国", "GB"),
        ("新加坡", "SG"),
    ] {
        if text.contains(chinese) {
            clauses.push(match provider {
                "quake" => format!("location.country_cn:\"{chinese}\""),
                "shodan" => format!("country:{code}"),
                _ => format!("country=\"{code}\""),
            });
            explanation.push(format!("识别到国家/地区 {chinese}"));
            break;
        }
    }
    let joined = clauses.join(match provider {
        "quake" => " AND ",
        "shodan" => " ",
        _ => " && ",
    });
    let mut warnings = Vec::new();
    if joined.is_empty() {
        let cleaned = text
            .split_whitespace()
            .filter(|part| {
                !consumed
                    .iter()
                    .any(|(start, end)| part.len() <= end.saturating_sub(*start))
            })
            .take(6)
            .collect::<Vec<_>>()
            .join(" ");
        if cleaned.is_empty() {
            warnings.push(format!(
                "未能从输入中提取明确的 {} 查询条件，请补充域名、IP、端口或产品。",
                provider_label(provider)
            ));
            return json!({ "query": "", "warnings": warnings });
        }
        return json!({
            "query": cleaned,
            "explanation": "未识别到结构化字段，保留关键词作为全文检索条件。",
            "warnings": warnings
        });
    }
    json!({
        "query": joined,
        "explanation": explanation.join("；"),
        "warnings": warnings
    })
}

fn looks_like_native_query(provider: &str, text: &str) -> bool {
    match provider {
        "quake" => text.contains(" AND ") || text.contains(" OR ") || text.contains(':'),
        "shodan" => text.contains(':') && !text.contains("http://") && !text.contains("https://"),
        _ => {
            text.contains("&&")
                || text.contains("||")
                || text.contains("=\"")
                || text.contains("= \"")
        }
    }
}

pub async fn search(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Json(mut request): Json<SpaceSearchRequest>,
) -> Result<Json<Value>, ApiError> {
    let provider = normalize_provider(&request.provider).ok_or_else(|| {
        ApiError::BadRequest(
            "provider is unsupported; expected fofa, zoomeye, quake or shodan".into(),
        )
    })?;
    request.query = request.query.trim().to_owned();
    if request.query.is_empty() {
        return Err(ApiError::BadRequest("query must not be empty".into()));
    }
    if request.size <= 0 {
        request.size = 100;
    }
    request.size = request.size.clamp(1, 10_000);
    if request.page <= 0 {
        request.page = 1;
    }
    if request.fields.trim().is_empty() {
        request.fields = default_fields(provider).into();
    }
    if provider == "fofa" {
        request.fields = request
            .fields
            .split(',')
            .map(|field| {
                if field.trim() == "province" {
                    "region"
                } else {
                    field.trim()
                }
            })
            .collect::<Vec<_>>()
            .join(",");
    }
    let config = provider_config(&state, provider);
    if config.api_key.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "{} API key is not configured; set {}",
            provider_label(provider),
            match provider {
                "zoomeye" => "ZOOMEYE_API_KEY",
                "quake" => "QUAKE_API_KEY",
                "shodan" => "SHODAN_API_KEY",
                _ => "FOFA_API_KEY",
            }
        )));
    }
    match provider {
        "fofa" => search_fofa(&config, request).await,
        "zoomeye" => search_zoomeye(&config, request).await,
        "quake" => search_quake(&config, request).await,
        "shodan" => search_shodan(&config, request).await,
        _ => unreachable!(),
    }
}

async fn search_fofa(
    config: &ProviderConfig,
    request: SpaceSearchRequest,
) -> Result<Json<Value>, ApiError> {
    let client = search_client(60).map_err(ApiError::BadGateway)?;
    let query = base64::engine::general_purpose::STANDARD.encode(request.query.as_bytes());
    let response = client
        .get(&config.base_url)
        .query(&[
            ("key", config.api_key.as_str()),
            ("qbase64", query.as_str()),
            ("size", &request.size.to_string()),
            ("page", &request.page.to_string()),
            ("fields", request.fields.as_str()),
            ("full", if request.full { "true" } else { "false" }),
        ])
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "CyberStrikeAI/1.0")
        .send()
        .await
        .map_err(|error| ApiError::BadGateway(format!("FOFA request failed: {error}")))?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| ApiError::BadGateway("FOFA returned invalid JSON".into()))?;
    if !status.is_success() {
        return Err(ApiError::BadGateway(format!("FOFA returned HTTP {status}")));
    }
    if value.get("error").and_then(Value::as_bool) == Some(true) {
        return Err(ApiError::BadGateway(
            response_error(&value).unwrap_or_else(|| "FOFA returned an error".into()),
        ));
    }
    let raw_rows = value
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let fields = clean_fields(&request.fields);
    let rows = raw_rows
        .into_iter()
        .map(|row| {
            let values = row.as_array();
            let mut projected = serde_json::Map::new();
            for (index, field) in fields.iter().enumerate() {
                projected.insert(
                    field.clone(),
                    values
                        .and_then(|values| values.get(index))
                        .cloned()
                        .unwrap_or(Value::Null),
                );
            }
            Value::Object(projected)
        })
        .collect::<Vec<_>>();
    Ok(Json(space_search_response(
        "fofa",
        &request,
        fields,
        value
            .get("size")
            .and_then(Value::as_i64)
            .unwrap_or(request.size),
        value
            .get("page")
            .and_then(Value::as_i64)
            .unwrap_or(request.page),
        value
            .get("total")
            .and_then(Value::as_i64)
            .unwrap_or(rows.len() as i64),
        rows,
    )))
}

fn space_search_response(
    provider: &str,
    request: &SpaceSearchRequest,
    fields: Vec<String>,
    size: i64,
    page: i64,
    total: i64,
    rows: Vec<Value>,
) -> Value {
    json!({
        "provider": provider,
        "query": request.query,
        "size": size,
        "page": page,
        "total": total,
        "fields": fields,
        "results_count": rows.len(),
        "results": rows,
    })
}

async fn post_provider_json(
    provider: &str,
    config: &ProviderConfig,
    url: &str,
    header_name: &str,
    body: Value,
) -> Result<Value, ApiError> {
    let client = search_client(60).map_err(ApiError::BadGateway)?;
    let response = client
        .post(url)
        .header(header_name, &config.api_key)
        .json(&body)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| ApiError::BadGateway(format!("{provider} request failed: {error}")))?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| ApiError::BadGateway(format!("{provider} returned invalid JSON")))?;
    if !status.is_success() {
        return Err(ApiError::BadGateway(format!(
            "{provider} returned HTTP {status}: {}",
            response_error(&value).unwrap_or_default()
        )));
    }
    Ok(value)
}

async fn search_zoomeye(
    config: &ProviderConfig,
    request: SpaceSearchRequest,
) -> Result<Json<Value>, ApiError> {
    let query = base64::engine::general_purpose::STANDARD.encode(request.query.as_bytes());
    let value = post_provider_json(
        "ZoomEye",
        config,
        &config.base_url,
        "API-KEY",
        json!({
            "qbase64": query,
            "page": request.page,
            "pagesize": request.size,
            "fields": request.fields,
        }),
    )
    .await?;
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 60000 {
        return Err(ApiError::BadGateway(
            response_error(&value).unwrap_or_else(|| "ZoomEye returned an error".into()),
        ));
    }
    let rows = rows_from_data(value.get("data")).map_err(ApiError::BadGateway)?;
    let fields = clean_fields(&request.fields);
    let rows = project_rows(rows, &fields);
    Ok(Json(space_search_response(
        "zoomeye",
        &request,
        fields,
        value
            .get("pagesize")
            .and_then(Value::as_i64)
            .unwrap_or(request.size),
        value
            .get("page")
            .and_then(Value::as_i64)
            .unwrap_or(request.page),
        value
            .get("total")
            .and_then(Value::as_i64)
            .unwrap_or(rows.len() as i64),
        rows,
    )))
}

async fn search_quake(
    config: &ProviderConfig,
    request: SpaceSearchRequest,
) -> Result<Json<Value>, ApiError> {
    let fields = clean_fields(&request.fields);
    let value = post_provider_json(
        "Quake",
        config,
        &config.base_url,
        "X-QuakeToken",
        json!({
            "query": request.query,
            "size": request.size,
            "start": (request.page - 1).saturating_mul(request.size),
            "latest": request.full,
            "include": fields,
        }),
    )
    .await?;
    let code = value
        .get("code")
        .and_then(|code| {
            code.as_i64()
                .or_else(|| code.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(-1);
    if code != 0 {
        return Err(ApiError::BadGateway(
            response_error(&value).unwrap_or_else(|| "Quake returned an error".into()),
        ));
    }
    let rows = rows_from_data(value.get("data")).map_err(ApiError::BadGateway)?;
    let rows = project_rows(rows, &fields);
    let total = value
        .get("total_count")
        .or_else(|| value.pointer("/meta/pagination/total"))
        .and_then(Value::as_i64)
        .unwrap_or(rows.len() as i64);
    Ok(Json(space_search_response(
        "quake",
        &request,
        fields,
        request.size,
        request.page,
        total,
        rows,
    )))
}

async fn search_shodan(
    config: &ProviderConfig,
    request: SpaceSearchRequest,
) -> Result<Json<Value>, ApiError> {
    let client = search_client(60).map_err(ApiError::BadGateway)?;
    let base = format!(
        "{}/shodan/host/search",
        config.base_url.trim_end_matches('/')
    );
    let target_size = request.size.clamp(1, 1000);
    let pages = (target_size + 99) / 100;
    let mut rows = Vec::new();
    let mut total = 0_i64;
    for offset in 0..pages {
        let page = request.page + offset;
        let response = client
            .get(&base)
            .query(&[
                ("key", config.api_key.as_str()),
                ("query", request.query.as_str()),
                ("page", page.to_string().as_str()),
                ("minify", "false"),
                ("fields", request.fields.as_str()),
            ])
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| ApiError::BadGateway(format!("Shodan request failed: {error}")))?;
        let status = response.status();
        let value: Value = response
            .json()
            .await
            .map_err(|_| ApiError::BadGateway("Shodan returned invalid JSON".into()))?;
        if !status.is_success() || value.get("error").is_some_and(|error| !error.is_null()) {
            return Err(ApiError::BadGateway(
                response_error(&value).unwrap_or_else(|| format!("Shodan returned HTTP {status}")),
            ));
        }
        total = value.get("total").and_then(Value::as_i64).unwrap_or(total);
        let page_rows = rows_from_data(value.get("matches")).map_err(ApiError::BadGateway)?;
        if page_rows.is_empty() {
            break;
        }
        rows.extend(page_rows);
        if rows.len() >= target_size as usize {
            rows.truncate(target_size as usize);
            break;
        }
    }
    let fields = clean_fields(&request.fields);
    let rows = project_rows(rows, &fields);
    let expected = if total <= 0 {
        0
    } else {
        let remaining = total - (request.page - 1) * 100;
        remaining.clamp(0, target_size)
    };
    let shortfall = (expected - rows.len() as i64).max(0);
    let mut response = space_search_response(
        "shodan",
        &request,
        fields,
        target_size,
        request.page,
        total,
        rows,
    );
    if expected > 0 {
        response["expected_count"] = json!(expected);
    }
    if shortfall > 0 {
        response["shortfall"] = json!(shortfall);
        response["warning"] = json!(format!(
            "Shodan reported {total} matches but returned {} of {expected} requested rows",
            response["results_count"]
        ));
    }
    Ok(Json(response))
}
