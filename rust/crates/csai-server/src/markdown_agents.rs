use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{ApiError, AppState, Authenticated};

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedAgent {
    id: String,
    name: String,
    description: String,
    tools: Vec<String>,
    instruction: String,
    bind_role: String,
    max_iterations: i64,
    kind: String,
}

#[derive(Debug, Clone)]
pub(crate) struct LoadedSpecialist {
    pub id: String,
    pub description: String,
    pub instruction: String,
    pub tools: Vec<String>,
    pub bind_role: String,
    pub max_iterations: u32,
}

#[derive(Debug, Serialize)]
struct AgentSummary {
    filename: String,
    id: String,
    name: String,
    description: String,
    is_orchestrator: bool,
    kind: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct AgentPayload {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    instruction: String,
    #[serde(default)]
    bind_role: String,
    #[serde(default)]
    max_iterations: i64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    raw: String,
}

fn agents_directory(state: &AppState) -> PathBuf {
    let configured = state
        .config_document
        .read()
        .ok()
        .and_then(|document| {
            document
                .get("agents_dir")
                .and_then(serde_yaml::Value::as_str)
                .map(str::to_owned)
        })
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "agents".into());
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        return path;
    }
    let parent = state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join(path)
}

fn validate_filename(filename: &str) -> Result<&str, ApiError> {
    if !filename.ends_with(".md")
        || filename.len() > 200
        || filename.starts_with('.')
        || filename.contains("..")
        || filename.contains('/')
        || filename.contains('\\')
        || filename
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || "._-".contains(character)))
    {
        return Err(ApiError::BadRequest("非法文件名".into()));
    }
    Ok(filename)
}

fn safe_join(directory: &Path, filename: &str) -> Result<PathBuf, ApiError> {
    validate_filename(filename.trim())?;
    Ok(directory.join(filename.trim()))
}

fn as_tool_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::String(value)) => value
            .split([',', ';', '|'])
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn split_front_matter(raw: &str) -> Result<(Option<Value>, String), ApiError> {
    let raw = raw.trim_start_matches('\u{feff}').trim();
    if !raw.starts_with("---") {
        return Ok((None, raw.to_owned()));
    }
    let mut lines = raw.lines();
    let opening = lines.next().unwrap_or_default().trim();
    if opening != "---" {
        return Ok((None, raw.to_owned()));
    }
    let mut front_matter = Vec::new();
    let mut body = Vec::new();
    let mut closed = false;
    for line in lines {
        if !closed && line.trim() == "---" {
            closed = true;
            continue;
        }
        if closed {
            body.push(line);
        } else {
            front_matter.push(line);
        }
    }
    if !closed {
        return Err(ApiError::BadRequest("缺少结束的 --- 分隔符".into()));
    }
    let mapping = if front_matter.iter().all(|line| line.trim().is_empty()) {
        Value::Object(Default::default())
    } else {
        serde_yaml::from_str::<Value>(&front_matter.join("\n"))
            .map_err(|error| ApiError::BadRequest(format!("front matter 无效: {error}")))?
    };
    if !mapping.is_object() {
        return Err(ApiError::BadRequest("front matter 必须是 YAML 对象".into()));
    }
    Ok((Some(mapping), body.join("\n").trim().to_owned()))
}

fn parse_agent(raw: &str) -> Result<ParsedAgent, ApiError> {
    let (front_matter, instruction) = split_front_matter(raw)?;
    let front_matter = front_matter.unwrap_or_else(|| Value::Object(Default::default()));
    Ok(ParsedAgent {
        id: front_matter
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        name: front_matter
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        description: front_matter
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        tools: as_tool_list(front_matter.get("tools")),
        instruction,
        bind_role: front_matter
            .get("bind_role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        max_iterations: front_matter
            .get("max_iterations")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        kind: front_matter
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    })
}

pub(crate) fn read_agent_instruction(
    directory: &Path,
    filename: &str,
) -> Result<Option<String>, ApiError> {
    validate_filename(filename)?;
    let path = directory.join(filename);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(ApiError::BadRequest(format!(
                "无法读取 Agent 提示词 {}: {error}",
                path.display()
            )));
        }
    };
    if raw.len() > 512 * 1024 {
        return Err(ApiError::BadRequest("Agent 提示词超过 512 KiB".into()));
    }
    let (_, instruction) = split_front_matter(&raw)?;
    let instruction = instruction.trim();
    Ok((!instruction.is_empty()).then(|| instruction.to_owned()))
}

fn is_orchestrator(filename: &str, kind: &str) -> bool {
    matches!(
        filename.to_ascii_lowercase().as_str(),
        "orchestrator.md" | "orchestrator-plan-execute.md" | "orchestrator-supervisor.md"
    ) || kind.eq_ignore_ascii_case("orchestrator")
}

fn slug_id(name: &str) -> String {
    let slug = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let slug = slug
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        "agent".into()
    } else {
        slug
    }
}

fn render_agent(payload: &AgentPayload) -> Result<String, ApiError> {
    if !payload.raw.trim().is_empty() {
        return Ok(payload.raw.clone());
    }
    let name = payload.name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("name 必填".into()));
    }
    let id = if payload.id.trim().is_empty() {
        slug_id(name)
    } else {
        payload.id.trim().to_owned()
    };
    let mut front = serde_json::Map::new();
    front.insert("name".into(), json!(name));
    front.insert("id".into(), json!(id));
    front.insert("description".into(), json!(payload.description.trim()));
    if !payload.tools.is_empty() {
        front.insert("tools".into(), json!(payload.tools));
    }
    if payload.max_iterations > 0 {
        front.insert("max_iterations".into(), json!(payload.max_iterations));
    }
    if !payload.bind_role.trim().is_empty() {
        front.insert("bind_role".into(), json!(payload.bind_role.trim()));
    }
    if !payload.kind.trim().is_empty() {
        front.insert("kind".into(), json!(payload.kind.trim()));
    }
    let yaml = serde_yaml::to_string(&front)
        .map_err(|error| ApiError::Internal(format!("序列化智能体失败: {error}")))?;
    Ok(format!(
        "---\n{yaml}---\n\n{}\n",
        payload.instruction.trim()
    ))
}

fn list_entries(directory: &Path) -> Result<Vec<AgentSummary>, ApiError> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(ApiError::Internal(format!("读取 agents 目录失败: {error}")));
        }
    };
    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        })
        .collect::<Vec<_>>();
    files.sort();
    let mut agents = Vec::new();
    for path in files {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let Some(raw) = std::fs::read_to_string(&path).ok() else {
            continue;
        };
        let Ok(parsed) = parse_agent(&raw) else {
            continue;
        };
        let id = if parsed.id.is_empty() {
            slug_id(&parsed.name)
        } else {
            parsed.id
        };
        agents.push(AgentSummary {
            is_orchestrator: is_orchestrator(&filename, &parsed.kind),
            filename,
            id,
            name: parsed.name,
            description: parsed.description,
            kind: parsed.kind,
        });
    }
    Ok(agents)
}

pub(crate) fn load_specialists(directory: &Path) -> Result<Vec<LoadedSpecialist>, ApiError> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(ApiError::Internal(format!("读取 agents 目录失败: {error}")));
        }
    };
    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        })
        .collect::<Vec<_>>();
    files.sort();
    let mut specialists = Vec::new();
    for path in files {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let raw = std::fs::read_to_string(&path).map_err(|error| {
            ApiError::BadRequest(format!("无法读取 Agent 文件 {}: {error}", path.display()))
        })?;
        let parsed = parse_agent(&raw)?;
        if is_orchestrator(&filename, &parsed.kind) {
            continue;
        }
        let id = if parsed.id.trim().is_empty() {
            let name = parsed.name.trim();
            if name.is_empty() {
                filename.trim_end_matches(".md").to_owned()
            } else {
                slug_id(name)
            }
        } else {
            parsed.id.trim().to_owned()
        };
        let instruction = parsed.instruction.trim();
        if instruction.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "Agent 文件缺少 instruction 正文: {filename}"
            )));
        }
        specialists.push(LoadedSpecialist {
            id,
            description: parsed.description.trim().to_owned(),
            instruction: instruction.to_owned(),
            tools: parsed.tools,
            bind_role: parsed.bind_role.trim().to_owned(),
            max_iterations: parsed.max_iterations.max(0) as u32,
        });
    }
    Ok(specialists)
}

pub async fn list_markdown_agents(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    if state.config_path.is_none() {
        return Ok(Json(json!({
            "agents": [],
            "dir": "",
            "error": "未配置 agents 目录"
        })));
    }
    let directory = agents_directory(&state);
    let agents = list_entries(&directory)?;
    Ok(Json(json!({
        "agents": agents,
        "dir": directory,
    })))
}

pub async fn get_markdown_agent(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(filename): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let directory = agents_directory(&state);
    let path = safe_join(&directory, &filename)?;
    let raw = std::fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ApiError::NotFound("文件不存在".into())
        } else {
            ApiError::Internal(error.to_string())
        }
    })?;
    let parsed = parse_agent(&raw)?;
    let id = if parsed.id.is_empty() {
        slug_id(&parsed.name)
    } else {
        parsed.id.clone()
    };
    Ok(Json(json!({
        "filename": filename,
        "raw": raw,
        "id": id,
        "name": parsed.name,
        "description": parsed.description,
        "tools": parsed.tools,
        "instruction": parsed.instruction,
        "bind_role": parsed.bind_role,
        "max_iterations": parsed.max_iterations,
        "kind": parsed.kind,
        "is_orchestrator": is_orchestrator(&filename, &parsed.kind),
    })))
}

pub async fn create_markdown_agent(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Json(payload): Json<AgentPayload>,
) -> Result<Json<Value>, ApiError> {
    let directory = agents_directory(&state);
    let filename = if payload.filename.trim().is_empty() {
        if payload.kind.eq_ignore_ascii_case("orchestrator") {
            "orchestrator.md".into()
        } else {
            format!("{}.md", slug_id(&payload.name))
        }
    } else {
        payload.filename.trim().to_owned()
    };
    let path = safe_join(&directory, &filename)?;
    if path.exists() {
        return Err(ApiError::Conflict("文件已存在".into()));
    }
    let content = render_agent(&payload)?;
    parse_agent(&content)?;
    std::fs::create_dir_all(&directory)
        .map_err(|error| ApiError::Internal(format!("创建 agents 目录失败: {error}")))?;
    crate::atomic_fs::write_atomic(&path, content.as_bytes(), false)
        .map_err(|error| ApiError::Internal(format!("写入智能体文件失败: {error}")))?;
    Ok(Json(json!({ "filename": filename, "message": "已创建" })))
}

pub async fn update_markdown_agent(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(filename): AxumPath<String>,
    Json(payload): Json<AgentPayload>,
) -> Result<Json<Value>, ApiError> {
    let directory = agents_directory(&state);
    let path = safe_join(&directory, &filename)?;
    if !path.exists() {
        return Err(ApiError::NotFound("文件不存在".into()));
    }
    let content = render_agent(&payload)?;
    parse_agent(&content)?;
    crate::atomic_fs::write_atomic(&path, content.as_bytes(), false)
        .map_err(|error| ApiError::Internal(format!("保存智能体文件失败: {error}")))?;
    Ok(Json(json!({ "message": "已保存" })))
}

pub async fn delete_markdown_agent(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(filename): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let directory = agents_directory(&state);
    let path = safe_join(&directory, &filename)?;
    std::fs::remove_file(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ApiError::NotFound("文件不存在".into())
        } else {
            ApiError::Internal(format!("删除智能体文件失败: {error}"))
        }
    })?;
    Ok(Json(json!({ "message": "已删除" })))
}
