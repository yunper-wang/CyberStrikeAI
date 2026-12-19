use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::Method;
use serde_json::Value;
use url::Url;

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

pub const WARNING_CONTEXT_UNKNOWN: &str = "context_window_unknown";
pub const WARNING_RUNTIME_UNKNOWN: &str = "context_runtime_unknown";
pub const WARNING_OLLAMA_V1_IGNORES_NUM_CTX: &str = "ollama_v1_ignores_num_ctx";
pub const WARNING_OLLAMA_RUNTIME_UNKNOWN: &str = "ollama_runtime_context_unknown";
pub const WARNING_LLAMACPP_PARALLEL_SLOTS: &str = "llamacpp_parallel_slots";
pub const WARNING_BUDGET_EXCEEDS_WINDOW: &str = "configured_budget_exceeds_context_window";

#[derive(Debug, Clone, Default)]
pub struct ContextInfo {
    pub backend: String,
    pub context_window: u64,
    pub source: String,
    pub loaded: bool,
    pub runtime_slots: u64,
    pub runtime_unknown: bool,
    pub warnings: Vec<String>,
    pub probe_failed: bool,
    pub probe_status: u16,
}

impl ContextInfo {
    pub fn is_local_backend(&self) -> bool {
        matches!(
            self.backend.as_str(),
            "ollama" | "llamacpp" | "lmstudio" | "omlx" | "vllm"
        )
    }
}

pub async fn detect_context(
    base_url: &str,
    model: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
) -> ContextInfo {
    let raw = if base_url.trim().is_empty() {
        "https://api.openai.com/v1"
    } else {
        base_url.trim()
    };
    let raw = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let Ok(parsed) = Url::parse(&raw) else {
        return ContextInfo {
            probe_failed: true,
            warnings: vec![WARNING_CONTEXT_UNKNOWN.into()],
            ..ContextInfo::default()
        };
    };
    let base = parsed.as_str().trim_end_matches('/').to_owned();
    let model = model.trim();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    for root in probe_roots(&parsed) {
        if let Some(info) =
            detect_ollama(&client, &root, &base, model, api_key, headers).await
        {
            return info;
        }
        if let Some(info) = detect_llama_cpp(&client, &root, api_key, headers).await {
            return info;
        }
        if let Some(info) = detect_lm_studio(&client, &root, model, api_key, headers).await
        {
            return info;
        }
    }
    detect_openai_compatible(&client, &base, model, api_key, headers).await
}

fn probe_roots(parsed: &Url) -> Vec<String> {
    let mut roots = Vec::new();
    let origin = parsed.origin().ascii_serialization();
    let path = parsed
        .path()
        .trim_end_matches('/')
        .trim_end_matches("/v1");
    let prefix = format!("{origin}{path}");
    for root in [prefix, origin] {
        let root = root.trim_end_matches('/').to_owned();
        if !root.is_empty() && !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

fn model_matches(candidate: &str, wanted: &str) -> bool {
    let candidate = candidate.trim().to_ascii_lowercase();
    let wanted = wanted.trim().to_ascii_lowercase();
    if candidate.is_empty() || wanted.is_empty() {
        return false;
    }
    let candidate_base = candidate.strip_suffix(":latest").unwrap_or(&candidate);
    let wanted_base = wanted.strip_suffix(":latest").unwrap_or(&wanted);
    candidate == wanted
        || candidate_base == wanted_base
        || candidate.ends_with(&format!("/{wanted}"))
        || wanted.ends_with(&format!("/{candidate}"))
}

fn raw_int(value: Option<&Value>) -> u64 {
    let Some(value) = value else {
        return 0;
    };
    if let Some(number) = value.as_u64() {
        return number;
    }
    if let Some(number) = value.as_i64() {
        return number.max(0) as u64;
    }
    if let Some(text) = value.as_str() {
        return text.trim().parse::<u64>().unwrap_or(0);
    }
    0
}

async fn probe_json(
    client: &reqwest::Client,
    method: Method,
    url: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&Value>,
) -> (u16, Option<Value>) {
    let mut request = client
        .request(method, url)
        .timeout(PROBE_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/json");
    if !api_key.trim().is_empty() {
        request = request.bearer_auth(api_key.trim());
    }
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            request = request.header(name, value);
        }
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    match tokio::time::timeout(PROBE_TIMEOUT, request.send()).await {
        Ok(Ok(response)) => {
            let status = response.status().as_u16();
            if !response.status().is_success() {
                return (status, None);
            }
            let parsed = response.json::<Value>().await.ok();
            (status, parsed)
        }
        _ => (0, None),
    }
}

async fn detect_ollama(
    client: &reqwest::Client,
    root: &str,
    base: &str,
    model: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
) -> Option<ContextInfo> {
    let (status, version) = probe_json(
        client,
        Method::GET,
        &format!("{root}/api/version"),
        api_key,
        headers,
        None,
    )
    .await;
    let has_version = status == 200
        && version
            .as_ref()
            .and_then(|value| value.get("version"))
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
    if !has_version {
        return None;
    }
    let mut info = ContextInfo {
        backend: "ollama".into(),
        ..ContextInfo::default()
    };
    if base.trim_end_matches('/').ends_with("/v1") {
        info.warnings.push(WARNING_OLLAMA_V1_IGNORES_NUM_CTX.into());
    }

    let (status, ps) = probe_json(
        client,
        Method::GET,
        &format!("{root}/api/ps"),
        api_key,
        headers,
        None,
    )
    .await;
    if status == 200
        && let Some(models) = ps
            .as_ref()
            .and_then(|value| value.get("models"))
            .and_then(Value::as_array)
    {
        let best = models
            .iter()
            .filter(|entry| {
                let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
                let model_name = entry.get("model").and_then(Value::as_str).unwrap_or("");
                model_matches(name, model) || model_matches(model_name, model)
            })
            .map(|entry| raw_int(entry.get("context_length")))
            .filter(|length| *length > 0)
            .max()
            .unwrap_or(0);
        if best > 0 {
            info.context_window = best;
            info.source = "ollama_ps".into();
            info.loaded = true;
            return Some(info);
        }
    }

    let show = serde_json::json!({"model": model});
    let (status, shown) = probe_json(
        client,
        Method::POST,
        &format!("{root}/api/show"),
        api_key,
        headers,
        Some(&show),
    )
    .await;
    if status == 200
        && let Some(shown) = shown
    {
        let parameters = shown
            .get("parameters")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(window) = ollama_num_ctx(parameters) {
            info.context_window = window;
            info.source = "ollama_show_num_ctx".into();
            return Some(info);
        }
        if let Some(window) = ollama_model_context(shown.get("model_info")) {
            info.context_window = window;
            info.source = "ollama_show_model_max".into();
            info.runtime_unknown = true;
            info.warnings.push(WARNING_OLLAMA_RUNTIME_UNKNOWN.into());
            return Some(info);
        }
    }
    info.runtime_unknown = true;
    info.warnings
        .extend([WARNING_OLLAMA_RUNTIME_UNKNOWN.into(), WARNING_CONTEXT_UNKNOWN.into()]);
    Some(info)
}

fn ollama_num_ctx(parameters: &str) -> Option<u64> {
    parameters.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let key = fields.next()?;
        let value = fields.next()?;
        if !key.eq_ignore_ascii_case("num_ctx") {
            return None;
        }
        value.parse::<u64>().ok().filter(|value| *value > 0)
    })
}

fn ollama_model_context(model_info: Option<&Value>) -> Option<u64> {
    let info = model_info?.as_object()?;
    let architecture = info
        .get("general.architecture")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !architecture.is_empty() {
        let window = raw_int(info.get(&format!("{architecture}.context_length")));
        if window > 0 {
            return Some(window);
        }
    }
    info.iter()
        .filter(|(key, _)| key.ends_with(".context_length"))
        .map(|(_, value)| raw_int(Some(value)))
        .filter(|window| *window > 0)
        .max()
}

async fn detect_llama_cpp(
    client: &reqwest::Client,
    root: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
) -> Option<ContextInfo> {
    let (status, props) = probe_json(
        client,
        Method::GET,
        &format!("{root}/props"),
        api_key,
        headers,
        None,
    )
    .await;
    if status != 200 {
        return None;
    }
    let props = props?;
    let mut window = raw_int(
        props
            .pointer("/default_generation_settings/params/n_ctx"),
    );
    if window == 0 {
        window = raw_int(props.pointer("/default_generation_settings/n_ctx"));
    }
    if window == 0 {
        window = raw_int(props.get("n_ctx"));
    }
    let slots = raw_int(props.get("total_slots"));
    if window == 0 && slots == 0 {
        return None;
    }
    let mut info = ContextInfo {
        backend: "llamacpp".into(),
        context_window: window,
        source: if window > 0 {
            "llamacpp_props".into()
        } else {
            String::new()
        },
        loaded: true,
        runtime_slots: slots,
        ..ContextInfo::default()
    };
    if slots > 1 {
        info.warnings.push(WARNING_LLAMACPP_PARALLEL_SLOTS.into());
    }
    if window == 0 {
        info.warnings.push(WARNING_CONTEXT_UNKNOWN.into());
    }
    Some(info)
}

async fn detect_lm_studio(
    client: &reqwest::Client,
    root: &str,
    model: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
) -> Option<ContextInfo> {
    for path in ["/api/v0/models", "/api/v1/models"] {
        let (status, payload) = probe_json(
            client,
            Method::GET,
            &format!("{root}{path}"),
            api_key,
            headers,
            None,
        )
        .await;
        if status != 200 {
            continue;
        }
        let Some(payload) = payload else {
            continue;
        };
        let Some(models) = payload
            .get("data")
            .and_then(Value::as_array)
            .filter(|models| !models.is_empty())
            .or_else(|| payload.get("models").and_then(Value::as_array))
        else {
            continue;
        };
        let chosen = models
            .iter()
            .find(|entry| {
                model_matches(
                    entry.get("id").and_then(Value::as_str).unwrap_or_default(),
                    model,
                )
            })
            .or_else(|| (models.len() == 1).then(|| &models[0]));
        let Some(chosen) = chosen else {
            continue;
        };
        let has_identity = chosen
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
            || chosen
                .get("state")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty())
            || raw_int(chosen.get("loaded_context_length")) > 0
            || chosen
                .get("loaded_instances")
                .and_then(Value::as_array)
                .is_some_and(|instances| !instances.is_empty());
        if !has_identity {
            continue;
        }
        let mut info = ContextInfo {
            backend: "lmstudio".into(),
            ..ContextInfo::default()
        };
        let loaded = raw_int(chosen.get("loaded_context_length"));
        if loaded > 0 {
            info.context_window = loaded;
            info.source = "lmstudio_loaded_context".into();
            info.loaded = true;
            return Some(info);
        }
        if let Some(instances) = chosen
            .get("loaded_instances")
            .and_then(Value::as_array)
        {
            for instance in instances {
                let context = raw_int(instance.get("context_length"));
                if context > 0 {
                    info.context_window = context;
                    info.source = "lmstudio_loaded_instance".into();
                    info.loaded = true;
                    return Some(info);
                }
                let config_context =
                    raw_int(instance.pointer("/config/context_length"));
                if config_context > 0 {
                    info.context_window = config_context;
                    info.source = "lmstudio_loaded_instance_config".into();
                    info.loaded = true;
                    return Some(info);
                }
            }
        }
        let max_context = raw_int(chosen.get("max_context_length"));
        if max_context > 0 {
            info.context_window = max_context;
            info.source = "lmstudio_model_max".into();
            info.runtime_unknown = true;
            info.warnings.push(WARNING_RUNTIME_UNKNOWN.into());
            return Some(info);
        }
        info.warnings.push(WARNING_CONTEXT_UNKNOWN.into());
        return Some(info);
    }
    None
}

async fn detect_openai_compatible(
    client: &reqwest::Client,
    base: &str,
    model: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
) -> ContextInfo {
    let (status, payload) = probe_json(
        client,
        Method::GET,
        &format!("{}/models", base.trim_end_matches('/')),
        api_key,
        headers,
        None,
    )
    .await;
    if status != 200 {
        return ContextInfo {
            backend: "openai_compatible".into(),
            probe_failed: true,
            probe_status: status,
            warnings: vec![WARNING_CONTEXT_UNKNOWN.into()],
            ..ContextInfo::default()
        };
    }
    let mut info = ContextInfo {
        backend: "openai_compatible".into(),
        ..ContextInfo::default()
    };
    let models = payload
        .as_ref()
        .and_then(|value| value.get("data"))
        .and_then(Value::as_array);
    let chosen = models.and_then(|models| {
        models
            .iter()
            .find(|entry| {
                model_matches(
                    entry.get("id").and_then(Value::as_str).unwrap_or_default(),
                    model,
                )
            })
            .or_else(|| (models.len() == 1).then(|| &models[0]))
    });
    if let Some(chosen) = chosen {
        let owned_by = chosen
            .get("owned_by")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if matches!(owned_by.as_str(), "omlx" | "vllm") {
            info.backend = owned_by.clone();
        }
        let candidates = [
            ("openai_models_max_model_len", raw_int(chosen.get("max_model_len"))),
            (
                "openai_models_context_length",
                raw_int(chosen.get("context_length")),
            ),
            (
                "openai_models_max_context_length",
                raw_int(chosen.get("max_context_length")),
            ),
            (
                "openai_models_context_window",
                raw_int(chosen.get("context_window")),
            ),
        ];
        if let Some((source, window)) =
            candidates.into_iter().find(|(_, window)| *window > 0)
        {
            info.context_window = window;
            info.source = source.into();
        }
        if info.backend == "omlx" {
            if let Some(runtime) = detect_omlx_runtime(
                client,
                base,
                chosen.get("id").and_then(Value::as_str).unwrap_or(model),
                api_key,
                headers,
            )
            .await
            {
                return runtime;
            }
            if info.context_window > 0 {
                info.source = info.source.replacen("openai_", "omlx_", 1);
            }
        }
        if info.context_window > 0 {
            info.loaded = info.backend != "omlx";
            return info;
        }
    }
    info.warnings.push(WARNING_CONTEXT_UNKNOWN.into());
    info
}

async fn detect_omlx_runtime(
    client: &reqwest::Client,
    base: &str,
    model: &str,
    api_key: &str,
    headers: &BTreeMap<String, String>,
) -> Option<ContextInfo> {
    let (status, payload) = probe_json(
        client,
        Method::GET,
        &format!("{}/models/status", base.trim_end_matches('/')),
        api_key,
        headers,
        None,
    )
    .await;
    if status != 200 {
        return None;
    }
    let payload = payload?;
    let models = payload.get("models")?.as_array()?;
    for entry in models {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
        let alias = entry
            .get("model_alias")
            .and_then(Value::as_str)
            .unwrap_or("");
        let window = raw_int(entry.get("max_context_window"));
        if window > 0 && (model_matches(id, model) || model_matches(alias, model)) {
            return Some(ContextInfo {
                backend: "omlx".into(),
                context_window: window,
                source: "omlx_models_status".into(),
                loaded: entry.get("loaded").and_then(Value::as_bool).unwrap_or(false),
                ..ContextInfo::default()
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::{get, post};
    use serde_json::json;

    async fn spawn(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock");
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn reads_context_window_from_openai_compatible_models() {
        let app = Router::new().route(
            "/v1/models",
            get(|| async {
                axum::Json(json!({
                    "data": [{
                        "id": "deepseek-flash",
                        "owned_by": "deepseek",
                        "context_window": 1048576
                    }]
                }))
            }),
        );
        let base = spawn(app).await;
        let info = detect_context(
            &format!("{base}/v1"),
            "deepseek-flash",
            "fixture",
            &BTreeMap::new(),
        )
        .await;
        assert_eq!(info.backend, "openai_compatible");
        assert_eq!(info.context_window, 1_048_576);
        assert_eq!(info.source, "openai_models_context_window");
        assert!(!info.probe_failed);
        assert!(info.warnings.is_empty());
    }

    #[tokio::test]
    async fn reports_metadata_probe_status_when_models_endpoint_fails() {
        let app = Router::new().route(
            "/v1/models",
            get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        );
        let base = spawn(app).await;
        let info = detect_context(
            &format!("{base}/v1"),
            "unknown/model",
            "",
            &BTreeMap::new(),
        )
        .await;
        assert!(info.probe_failed);
        assert_eq!(info.probe_status, 503);
    }

    #[tokio::test]
    async fn reads_ollama_runtime_context_behind_prefix() {
        let app = Router::new()
            .route(
                "/ollama/api/version",
                get(|| async { axum::Json(json!({"version": "0.12.0"})) }),
            )
            .route(
                "/ollama/api/ps",
                get(|| async {
                    axum::Json(json!({
                        "models": [{
                            "name": "qwen3:8b",
                            "context_length": 65536
                        }]
                    }))
                }),
            )
            .route(
                "/ollama/api/show",
                post(|| async { axum::Json(json!({})) }),
            );
        let base = spawn(app).await;
        let info = detect_context(
            &format!("{base}/ollama/v1"),
            "qwen3:8b",
            "",
            &BTreeMap::new(),
        )
        .await;
        assert_eq!(info.backend, "ollama");
        assert_eq!(info.context_window, 65536);
        assert_eq!(info.source, "ollama_ps");
        assert!(
            info.warnings
                .iter()
                .any(|warning| warning == WARNING_OLLAMA_V1_IGNORES_NUM_CTX)
        );
    }
}
