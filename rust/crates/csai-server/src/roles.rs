use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use serde_json::{Map, Value, json};

use crate::server::config::persist_config_document;
use crate::server::{ApiError, AppState, Authenticated};

fn config_directory(state: &AppState) -> PathBuf {
    state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn roles_directory_at(config_directory: &Path, document: &serde_yaml::Value) -> PathBuf {
    let configured = document
        .get("roles_dir")
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("roles");
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else {
        config_directory.join(path)
    }
}

fn roles_directory(state: &AppState, document: &serde_yaml::Value) -> PathBuf {
    roles_directory_at(&config_directory(state), document)
}

fn validate_role_name(name: &str) -> Result<(), ApiError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::BadRequest("角色名称不能为空".into()));
    }
    if trimmed != name || name.chars().count() > 64 {
        return Err(ApiError::BadRequest(
            "角色名称不能包含首尾空格，长度不能超过 64 个字符".into(),
        ));
    }
    if name.contains("..")
        || name
            .chars()
            .any(|character| character.is_control() || r#"/\:*?"<>|"#.contains(character))
    {
        return Err(ApiError::BadRequest(
            "角色名称不能包含路径、控制字符或文件名特殊字符".into(),
        ));
    }
    Ok(())
}

fn sanitize_file_name(name: &str) -> String {
    let sanitized = name
        .chars()
        .map(|character| {
            if matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ' '
            ) {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    if sanitized.is_empty() {
        "role".into()
    } else {
        sanitized
    }
}

/// Normalize a role name coming from a client request.
///
/// Legacy frontends persisted the selected role with JSON encoding, so a
/// stored value could be sent verbatim as `"Web应用扫描"` (including the
/// surrounding quotes). The role registry keys are the bare names, so such
/// requests failed with `role not found: "Web应用扫描"` even though the role
/// exists. Decode a JSON-quoted string (or strip one pair of surrounding
/// double quotes) and trim whitespace so legacy clients keep working.
pub(crate) fn normalize_role_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(decoded) = serde_json::from_str::<String>(trimmed) {
            return decoded.trim().to_owned();
        }
        return trimmed[1..trimmed.len() - 1].trim().to_owned();
    }
    trimmed.to_owned()
}

fn role_name(role: &Value, fallback: &str) -> String {
    role.get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

fn role_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("yaml")
                            || extension.eq_ignore_ascii_case("yml")
                    })
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

pub(crate) fn load_roles_at(
    config_directory: &Path,
    document: &serde_yaml::Value,
) -> BTreeMap<String, Value> {
    let mut roles = BTreeMap::new();
    if let Some(mapping) = document
        .get("roles")
        .and_then(serde_yaml::Value::as_mapping)
    {
        for (key, value) in mapping {
            let Some(key) = key.as_str() else {
                continue;
            };
            let Ok(mut role) = serde_json::to_value(value) else {
                continue;
            };
            let name = role_name(&role, key);
            if let Some(object) = role.as_object_mut() {
                object
                    .entry("name".to_string())
                    .or_insert_with(|| json!(name));
            }
            roles.insert(name.clone(), role.clone());
            // Keep the config mapping key reachable as an alias when it
            // differs from the role's own `name` field.
            roles.entry(key.trim().to_owned()).or_insert(role);
        }
    }
    for path in role_files(&roles_directory_at(config_directory, document)) {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut role) = serde_yaml::from_str::<Value>(&raw) else {
            continue;
        };
        let fallback = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("role");
        let name = role_name(&role, fallback);
        if let Some(object) = role.as_object_mut() {
            object
                .entry("name".to_string())
                .or_insert_with(|| json!(name));
        }
        roles.entry(name).or_insert_with(|| role.clone());
        // Keep the file stem reachable as an alias when it differs from
        // the role's own `name` field.
        roles.entry(fallback.trim().to_owned()).or_insert(role);
    }
    roles
}

pub(crate) fn load_roles(
    state: &AppState,
    document: &serde_yaml::Value,
) -> BTreeMap<String, Value> {
    load_roles_at(&config_directory(state), document)
}

fn write_role_file(directory: &Path, role: &Value) -> Result<(), ApiError> {
    std::fs::create_dir_all(directory)
        .map_err(|error| ApiError::Internal(format!("创建角色目录失败: {error}")))?;
    let name = role
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("角色名称不能为空".into()))?;
    let yaml = serde_yaml::to_string(role)
        .map_err(|error| ApiError::Internal(format!("序列化角色配置失败: {error}")))?;
    let path = directory.join(format!("{}.yaml", sanitize_file_name(name)));
    crate::atomic_fs::write_atomic(&path, yaml.as_bytes(), false)
        .map_err(|error| ApiError::Internal(format!("保存角色配置文件失败: {error}")))
}

fn remove_role_file(directory: &Path, name: &str) {
    let base = sanitize_file_name(name);
    for extension in ["yaml", "yml"] {
        let path = directory.join(format!("{base}.{extension}"));
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn persist_roles(state: &AppState, roles: &BTreeMap<String, Value>) -> Result<(), ApiError> {
    let directory = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        roles_directory(state, &document)
    };
    std::fs::create_dir_all(&directory)
        .map_err(|error| ApiError::Internal(format!("创建角色目录失败: {error}")))?;
    for role in roles.values() {
        write_role_file(&directory, role)?;
    }
    let desired_files = roles
        .keys()
        .map(|name| format!("{}.yaml", sanitize_file_name(name)))
        .collect::<std::collections::BTreeSet<_>>();
    for path in role_files(&directory) {
        if let Some(filename) = path.file_name().and_then(|name| name.to_str())
            && !desired_files.contains(filename)
        {
            let _ = std::fs::remove_file(path);
        }
    }
    let mut document = state
        .config_document
        .write()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    if !document.is_mapping() {
        *document = serde_yaml::Value::Mapping(Default::default());
    }
    let mapping = roles
        .iter()
        .map(|(name, role)| {
            (
                serde_yaml::Value::String(name.clone()),
                serde_yaml::to_value(role).unwrap_or(serde_yaml::Value::Null),
            )
        })
        .collect::<serde_yaml::Mapping>();
    if let Some(root) = document.as_mapping_mut() {
        root.insert(
            serde_yaml::Value::String("roles".into()),
            serde_yaml::Value::Mapping(mapping),
        );
    }
    persist_config_document(state, &document)
}

/// `enabled` 尊重传入值：显式 false 必须落为禁用；缺失时用 `default`
/// （创建默认启用，更新默认保留原值）；非布尔值直接报错，不再静默强制 true。
fn normalize_role_enabled(role: &mut Map<String, Value>, default: bool) -> Result<(), ApiError> {
    match role.get("enabled") {
        None => {
            role.insert("enabled".into(), Value::Bool(default));
            Ok(())
        }
        Some(Value::Bool(_)) => Ok(()),
        Some(_) => Err(ApiError::BadRequest(
            "enabled must be a boolean".into(),
        )),
    }
}

fn object_payload(payload: Value) -> Result<Map<String, Value>, ApiError> {
    payload
        .as_object()
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("无效的请求参数".into()))
}

pub async fn list_roles(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let roles = load_roles(&state, &document)
        .into_values()
        .collect::<Vec<_>>();
    Ok(Json(json!({ "roles": roles })))
}

pub async fn get_role(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
    let roles = load_roles(&state, &document);
    let role = roles
        .get(&name)
        .cloned()
        .ok_or_else(|| ApiError::NotFound("角色不存在".into()))?;
    Ok(Json(json!({ "role": role })))
}

pub async fn create_role(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut role = object_payload(payload)?;
    let name = role
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    validate_role_name(&name)?;
    normalize_role_enabled(&mut role, true)?;
    let role = Value::Object(role);
    let mut roles = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        load_roles(&state, &document)
    };
    if roles.contains_key(&name) {
        return Err(ApiError::BadRequest("角色已存在".into()));
    }
    roles.insert(name.clone(), role.clone());
    persist_roles(&state, &roles)?;
    Ok(Json(json!({ "message": "角色已创建", "role": role })))
}

pub async fn update_role(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(original_name): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    validate_role_name(&original_name)?;
    let mut role = object_payload(payload)?;
    let new_name = role
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&original_name)
        .to_owned();
    validate_role_name(&new_name)?;
    role.insert("name".into(), Value::String(new_name.clone()));
    let mut roles = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        load_roles(&state, &document)
    };
    let Some(existing) = roles.get(&original_name) else {
        return Err(ApiError::NotFound("角色不存在".into()));
    };
    let existing_enabled = existing
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    normalize_role_enabled(&mut role, existing_enabled)?;
    let role = Value::Object(role);
    if new_name != original_name && roles.contains_key(&new_name) {
        return Err(ApiError::Conflict("角色已存在".into()));
    }
    if new_name != original_name && original_name == "默认" {
        return Err(ApiError::BadRequest("不能重命名默认角色".into()));
    }
    roles.remove(&original_name);
    roles.insert(new_name.clone(), role.clone());
    persist_roles(&state, &roles)?;
    if new_name != original_name {
        let directory = {
            let document = state
                .config_document
                .read()
                .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
            roles_directory(&state, &document)
        };
        remove_role_file(&directory, &original_name);
    }
    Ok(Json(json!({ "message": "角色已更新", "role": role })))
}

pub async fn delete_role(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    if name == "默认" {
        return Err(ApiError::BadRequest("不能删除默认角色".into()));
    }
    let mut roles = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        load_roles(&state, &document)
    };
    if roles.remove(&name).is_none() {
        return Err(ApiError::NotFound("角色不存在".into()));
    }
    persist_roles(&state, &roles)?;
    let directory = {
        let document = state
            .config_document
            .read()
            .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?;
        roles_directory(&state, &document)
    };
    remove_role_file(&directory, &name);
    Ok(Json(json!({ "message": "角色已删除" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_role_name_decodes_legacy_json_quoted_value() {
        assert_eq!(normalize_role_name("\"Web应用扫描\""), "Web应用扫描");
        assert_eq!(normalize_role_name("  Web应用扫描  "), "Web应用扫描");
        assert_eq!(normalize_role_name("\"默认\""), "默认");
        assert_eq!(normalize_role_name(""), "");
    }

    #[test]
    fn load_roles_at_finds_chinese_role_file_for_multi_agent_request() {
        let root = std::env::temp_dir().join(format!(
            "csai-roles-test-{}",
            std::process::id()
        ));
        let roles_dir = root.join("roles");
        std::fs::create_dir_all(&roles_dir).expect("create roles dir");
        std::fs::write(
            roles_dir.join("Web应用扫描.yaml"),
            "name: Web应用扫描\ndescription: Web应用漏洞扫描专家\nuser_prompt: scan\nenabled: true\n",
        )
        .expect("write role file");
        let document = serde_yaml::Value::Mapping(Default::default());
        let roles = load_roles_at(&root, &document);
        // Bare name (current clients) and legacy JSON-quoted name both hit.
        assert!(roles.contains_key("Web应用扫描"));
        assert!(roles.contains_key(&normalize_role_name("\"Web应用扫描\"")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_role_enabled_respects_explicit_false() {
        let mut role = Map::from_iter([("enabled".into(), Value::Bool(false))]);
        normalize_role_enabled(&mut role, true).expect("explicit false");
        assert_eq!(role["enabled"], Value::Bool(false));
        let mut role = Map::new();
        normalize_role_enabled(&mut role, true).expect("missing defaults");
        assert_eq!(role["enabled"], Value::Bool(true));
        let mut role = Map::new();
        normalize_role_enabled(&mut role, false).expect("update preserves");
        assert_eq!(role["enabled"], Value::Bool(false));
        let mut role = Map::from_iter([("enabled".into(), Value::String("false".into()))]);
        assert!(normalize_role_enabled(&mut role, true).is_err());
    }
}
