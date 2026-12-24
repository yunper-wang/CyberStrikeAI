use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;

use agent_core::{ToolCall, ToolContext, ToolResult, ToolSpec};
use agent_tools::{ToolError, ToolExecutor};
use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::Row;

use crate::db::Database;
use crate::server::{ApiError, AppState, Authenticated};

#[derive(Debug, Deserialize, Default)]
pub struct SkillsQuery {
    search: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    depth: Option<String>,
    section: Option<String>,
    path: Option<String>,
    resource_path: Option<String>,
    skill_script_path: Option<String>,
}

#[derive(Debug, Serialize)]
struct PackageFile {
    path: String,
    size: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_dir: bool,
}

#[derive(Debug, Serialize)]
struct ScriptFile {
    name: String,
    rel_path: String,
    size: u64,
}

#[derive(Debug, Serialize)]
struct Section {
    id: String,
    title: String,
    heading: String,
    level: usize,
}

#[derive(Debug)]
struct ParsedSkill {
    manifest: Map<String, Value>,
    body: String,
}

pub(crate) fn resolve_skills_directory(
    document: &serde_yaml::Value,
    config_directory: &Path,
) -> PathBuf {
    let configured = document
        .get("skills_dir")
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("skills");
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else {
        config_directory.join(path)
    }
}

fn skills_directory(state: &AppState) -> PathBuf {
    let parent = state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    match state.config_document.read() {
        Ok(document) => resolve_skills_directory(&document, parent),
        Err(_) => parent.join("skills"),
    }
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
}

fn validate_skill_name(name: &str) -> Result<(), ApiError> {
    if valid_skill_name(name) {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "skill 目录名须为小写字母、数字、连字符（与 Agent Skills name 一致）".into(),
        ))
    }
}

fn skill_directory(root: &Path, name: &str) -> Result<PathBuf, ApiError> {
    validate_skill_name(name)?;
    let path = root.join(name);
    if !path.join("SKILL.md").is_file() {
        return Err(ApiError::NotFound("skill不存在".into()));
    }
    Ok(path)
}

fn parse_skill(raw: &str) -> Result<ParsedSkill, ApiError> {
    let raw = raw.trim_start_matches('\u{feff}').trim_start();
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err(ApiError::BadRequest(
            "SKILL.md 缺少 YAML front matter".into(),
        ));
    }
    let mut front = Vec::new();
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
            front.push(line);
        }
    }
    if !closed {
        return Err(ApiError::BadRequest(
            "SKILL.md 缺少结束的 --- 分隔符".into(),
        ));
    }
    let manifest = serde_yaml::from_str::<Value>(&front.join("\n"))
        .map_err(|error| ApiError::BadRequest(format!("SKILL.md front matter 无效: {error}")))?
        .as_object()
        .cloned()
        .ok_or_else(|| ApiError::BadRequest("SKILL.md front matter 必须是对象".into()))?;
    Ok(ParsedSkill {
        manifest,
        body: body.join("\n").trim().to_owned(),
    })
}

fn render_skill(manifest: &Map<String, Value>, content: &str) -> Result<String, ApiError> {
    let yaml = serde_yaml::to_string(manifest)
        .map_err(|error| ApiError::Internal(format!("序列化 SKILL.md 失败: {error}")))?;
    Ok(format!("---\n{yaml}---\n\n{}\n", content.trim()))
}

fn string_field(manifest: &Map<String, Value>, key: &str) -> String {
    manifest
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(value)) => value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn version_from_manifest(manifest: &Map<String, Value>) -> String {
    let direct = string_field(manifest, "version");
    if !direct.is_empty() {
        return direct;
    }
    manifest
        .get("metadata")
        .and_then(|metadata| metadata.get("version"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn tags_from_manifest(manifest: &Map<String, Value>) -> Vec<String> {
    string_list(manifest.get("tags"))
        .into_iter()
        .chain(
            manifest
                .get("metadata")
                .and_then(|metadata| metadata.get("tags"))
                .map(|tags| string_list(Some(tags)))
                .unwrap_or_default(),
        )
        .collect()
}

fn walk_package(root: &Path, current: &Path, files: &mut Vec<PackageFile>) -> Result<(), ApiError> {
    if files.len() >= 4000 {
        return Err(ApiError::BadRequest(
            "skill package exceeds 4000 files".into(),
        ));
    }
    let entries = std::fs::read_dir(current)
        .map_err(|error| ApiError::Internal(format!("读取 skill 文件失败: {error}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| ApiError::Internal("skill path is outside root".into()))?;
        // BE-009: 遍历不跟随 symlink（防循环/越界枚举）。
        let metadata = entry
            .metadata()
            .map_err(|error| ApiError::Internal(format!("读取 skill 元数据失败: {error}")))?;
        if entry
            .path()
            .symlink_metadata()
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        files.push(PackageFile {
            path: relative.to_string_lossy().replace('\\', "/"),
            size: metadata.len(),
            is_dir: metadata.is_dir(),
        });
        if metadata.is_dir() {
            walk_package(root, &path, files)?;
        }
    }
    Ok(())
}

fn package_files(root: &Path) -> Result<Vec<PackageFile>, ApiError> {
    let mut files = Vec::new();
    walk_package(root, root, &mut files)?;
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

fn scripts(root: &Path) -> Result<Vec<ScriptFile>, ApiError> {
    let directory = root.join("scripts");
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut scripts = package_files(&directory)?
        .into_iter()
        .filter(|file| !file.is_dir)
        .map(|file| ScriptFile {
            name: Path::new(&file.path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned(),
            rel_path: file.path,
            size: file.size,
        })
        .collect::<Vec<_>>();
    scripts.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    Ok(scripts)
}

fn sections(body: &str) -> Vec<Section> {
    body.lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            let level = trimmed
                .chars()
                .take_while(|character| *character == '#')
                .count();
            if !(1..=6).contains(&level) {
                return None;
            }
            let title = trimmed[level..].trim();
            if title.is_empty() {
                return None;
            }
            let id = title
                .to_lowercase()
                .chars()
                .map(|character| {
                    if character.is_ascii_alphanumeric() {
                        character
                    } else {
                        '-'
                    }
                })
                .collect::<String>();
            Some(Section {
                id: id.trim_matches('-').to_owned(),
                title: title.to_owned(),
                heading: trimmed.to_owned(),
                level,
            })
        })
        .collect()
}

fn modified_time(path: &Path) -> String {
    path.metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| chrono::DateTime::from_timestamp(duration.as_secs() as i64, 0))
        .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn load_skill(
    root: &Path,
    name: &str,
    content_override: Option<String>,
) -> Result<(ParsedSkill, PathBuf), ApiError> {
    let directory = skill_directory(root, name)?;
    let path = directory.join("SKILL.md");
    let raw = std::fs::read_to_string(&path)
        .map_err(|error| ApiError::NotFound(format!("skill不存在: {error}")))?;
    let mut parsed = parse_skill(&raw)?;
    if string_field(&parsed.manifest, "name") != name {
        return Err(ApiError::BadRequest(
            "SKILL.md front matter 的 name 必须与目录名一致".into(),
        ));
    }
    if let Some(content) = content_override
        && !content.is_empty()
    {
        parsed.body = content;
    }
    Ok((parsed, directory))
}

fn skill_summary(root: &Path, name: &str) -> Result<Value, ApiError> {
    let (skill, directory) = load_skill(root, name, None)?;
    let files = package_files(&directory)?;
    let script_count = scripts(&directory)?.len();
    let file_count = files.iter().filter(|file| !file.is_dir).count();
    let skill_md = directory.join("SKILL.md");
    Ok(json!({
        "id": name,
        "name": string_field(&skill.manifest, "name"),
        "dir_name": name,
        "description": string_field(&skill.manifest, "description"),
        "version": version_from_manifest(&skill.manifest),
        "path": directory,
        "tags": tags_from_manifest(&skill.manifest),
        "triggers": [],
        "script_count": script_count,
        "file_count": file_count,
        "file_size": skill_md.metadata().map(|metadata| metadata.len()).unwrap_or(0),
        "mod_time": modified_time(&skill_md),
        "progressive": true,
    }))
}

fn safe_relative(root: &Path, relative: &str) -> Result<PathBuf, ApiError> {
    let relative = relative.trim().replace('\\', "/");
    let relative = relative.trim_start_matches('/');
    if relative.is_empty()
        || relative
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(ApiError::BadRequest("invalid path".into()));
    }
    let path = Path::new(relative);
    if path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(ApiError::BadRequest("invalid path".into()));
    }
    // BE-009: 拒绝根目录以下 symlink 组件。
    let mut current = root.to_path_buf();
    for component in path.components() {
        if let Component::Normal(part) = component {
            current.push(part);
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(ApiError::Forbidden(
                        "路径包含符号链接，已拒绝访问".into(),
                    ));
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    Ok(root.join(path))
}

pub async fn list_skills(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Query(query): Query<SkillsQuery>,
) -> Result<Json<Value>, ApiError> {
    let root = skills_directory(&state);
    let search = query.search.unwrap_or_default().trim().to_ascii_lowercase();
    let mut skills = Vec::new();
    if root.is_dir() {
        let mut directories = std::fs::read_dir(&root)
            .map_err(|error| ApiError::Internal(format!("读取 skills 目录失败: {error}")))?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("SKILL.md").is_file())
            .collect::<Vec<_>>();
        directories.sort();
        for directory in directories {
            let Some(name) = directory.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(summary) = skill_summary(&root, name) else {
                continue;
            };
            let haystack = [
                summary
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                summary
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                summary
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                summary
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                summary
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                &summary["tags"].to_string(),
            ]
            .join(" ")
            .to_ascii_lowercase();
            if search.is_empty() || haystack.contains(&search) {
                skills.push(summary);
            }
        }
    }
    let total = skills.len();
    let limit = query.limit.unwrap_or(20).clamp(1, 10_000);
    let offset = query.offset.unwrap_or(0);
    let page = skills
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "skills": page,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

pub async fn get_skill(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<SkillsQuery>,
) -> Result<Json<Value>, ApiError> {
    let root = skills_directory(&state);
    let directory = skill_directory(&root, &name)?;
    let resource = query
        .resource_path
        .or(query.skill_script_path)
        .unwrap_or_default();
    if !resource.trim().is_empty() {
        let path = safe_relative(&directory, &resource)?;
        let content = std::fs::read_to_string(path)
            .map_err(|error| ApiError::NotFound(format!("读取 skill 资源失败: {error}")))?;
        return Ok(Json(json!({
            "skill": { "id": name },
            "resource": { "path": resource, "content": content },
        })));
    }
    let depth = query.depth.unwrap_or_else(|| "full".into());
    if depth != "full" && depth != "summary" {
        return Err(ApiError::BadRequest("depth 仅支持 summary 或 full".into()));
    }
    let section = query.section.unwrap_or_default();
    let (mut skill, directory) = load_skill(&root, &name, None)?;
    if !section.trim().is_empty() {
        let heading = format!("## {}", section.trim());
        skill.body = skill
            .body
            .split(&heading)
            .nth(1)
            .map(|part| {
                part.lines()
                    .take_while(|line| !line.starts_with("## "))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
    }
    let files = package_files(&directory)?;
    let scripts = scripts(&directory)?;
    let skill_md = directory.join("SKILL.md");
    Ok(Json(json!({
        "skill": {
            "id": name,
            "name": string_field(&skill.manifest, "name"),
            "description": string_field(&skill.manifest, "description"),
            "content": skill.body,
            "path": directory,
            "version": version_from_manifest(&skill.manifest),
            "tags": tags_from_manifest(&skill.manifest),
            "scripts": scripts,
            "sections": sections(&skill.body),
            "package_files": files,
            "file_size": skill_md.metadata().map(|metadata| metadata.len()).unwrap_or(0),
            "mod_time": modified_time(&skill_md),
            "depth": depth,
            "section": section,
        }
    })))
}

pub async fn create_skill(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    validate_skill_name(name)?;
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .filter(|content| !content.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("content is required".into()))?;
    if description.is_empty() {
        return Err(ApiError::BadRequest("description is required".into()));
    }
    let root = skills_directory(&state);
    let directory = root.join(name);
    let path = directory.join("SKILL.md");
    if path.exists() {
        return Err(ApiError::BadRequest("skill已存在".into()));
    }
    let mut manifest = Map::new();
    manifest.insert("name".into(), json!(name));
    manifest.insert("description".into(), json!(description));
    let rendered = render_skill(&manifest, content)?;
    std::fs::create_dir_all(&directory)
        .map_err(|error| ApiError::Internal(format!("创建 skill 目录失败: {error}")))?;
    crate::atomic_fs::write_atomic(&path, rendered.as_bytes(), false)
        .map_err(|error| ApiError::Internal(format!("创建 SKILL.md 失败: {error}")))?;
    Ok(Json(json!({
        "message": "skill已创建",
        "skill": { "name": name, "path": directory },
    })))
}

pub async fn update_skill(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let root = skills_directory(&state);
    let (skill, directory) = load_skill(&root, &name, None)?;
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .filter(|content| !content.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("content is required".into()))?;
    let mut manifest = skill.manifest;
    if let Some(description) = payload
        .get("description")
        .and_then(Value::as_str)
        .filter(|description| !description.trim().is_empty())
    {
        manifest.insert("description".into(), json!(description.trim()));
    }
    crate::atomic_fs::write_atomic(
        &directory.join("SKILL.md"),
        render_skill(&manifest, content)?.as_bytes(),
        false,
    )
    .map_err(|error| ApiError::Internal(format!("更新 SKILL.md 失败: {error}")))?;
    Ok(Json(json!({ "message": "skill已更新" })))
}

pub async fn delete_skill(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let root = skills_directory(&state);
    let directory = skill_directory(&root, &name)?;
    std::fs::remove_dir_all(directory)
        .map_err(|error| ApiError::Internal(format!("删除 skill 失败: {error}")))?;
    Ok(Json(
        json!({ "message": "skill已删除", "affected_roles": [] }),
    ))
}

pub async fn list_skill_files(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let root = skills_directory(&state);
    let directory = skill_directory(&root, &name)?;
    Ok(Json(json!({ "files": package_files(&directory)? })))
}

pub async fn get_skill_file(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<SkillsQuery>,
) -> Result<Json<Value>, ApiError> {
    let relative = query
        .path
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("query path is required".into()))?;
    let root = skills_directory(&state);
    let directory = skill_directory(&root, &name)?;
    let path = safe_relative(&directory, &relative)?;
    let content = std::fs::read_to_string(path)
        .map_err(|error| ApiError::NotFound(format!("读取 skill 文件失败: {error}")))?;
    Ok(Json(json!({ "path": relative, "content": content })))
}

pub async fn put_skill_file(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let relative = payload
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("path is required".into()))?
        .to_owned();
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let root = skills_directory(&state);
    let directory = skill_directory(&root, &name)?;
    if relative == "SKILL.md" {
        let parsed = parse_skill(content)?;
        if string_field(&parsed.manifest, "name") != name {
            return Err(ApiError::BadRequest(
                "SKILL.md front matter 的 name 必须与目录名一致".into(),
            ));
        }
    }
    let path = safe_relative(&directory, &relative)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| ApiError::Internal(format!("创建 skill 目录失败: {error}")))?;
    }
    crate::atomic_fs::write_atomic(&path, content.as_bytes(), false)
        .map_err(|error| ApiError::Internal(format!("写入 skill 文件失败: {error}")))?;
    Ok(Json(json!({ "message": "saved", "path": relative })))
}

pub async fn skill_bound_roles(
    State(_state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({
        "skill": name,
        "bound_roles": [],
        "bound_count": 0,
    })))
}

pub async fn skill_stats(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    let root = skills_directory(&state);
    let names = if root.is_dir() {
        let mut names = std::fs::read_dir(&root)
            .map_err(|error| ApiError::Internal(format!("读取 skills 目录失败: {error}")))?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("SKILL.md").is_file())
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect::<Vec<_>>();
        names.sort();
        names
    } else {
        Vec::new()
    };
    ensure_skill_stats_table(&state.db)
        .await
        .map_err(crate::db::DatabaseError::from)?;
    let rows = sqlx::query(
        "SELECT skill_name, total_calls, success_calls, failed_calls, COALESCE(last_call_time, '') AS last_call_time FROM skill_stats",
    )
    .fetch_all(state.db.pool())
    .await
    .map_err(crate::db::DatabaseError::from)?;
    let stored = rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("skill_name"),
                (
                    row.get::<i64, _>("total_calls"),
                    row.get::<i64, _>("success_calls"),
                    row.get::<i64, _>("failed_calls"),
                    row.get::<String, _>("last_call_time"),
                ),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut total_calls = 0_i64;
    let mut total_success = 0_i64;
    let mut total_failed = 0_i64;
    let stats = names
        .iter()
        .map(|name| {
            let (calls, success, failed, last_call_time) = stored
                .get(name)
                .cloned()
                .unwrap_or_else(|| (0, 0, 0, String::new()));
            total_calls += calls;
            total_success += success;
            total_failed += failed;
            json!({
                "skill_name": name,
                "total_calls": calls,
                "success_calls": success,
                "failed_calls": failed,
                "last_call_time": last_call_time,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "total_skills": names.len(),
        "total_calls": total_calls,
        "total_success": total_success,
        "total_failed": total_failed,
        "skills_dir": root,
        "stats": stats,
    })))
}

pub async fn clear_skill_stats(
    State(state): State<AppState>,
    _authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    sqlx::query("DELETE FROM skill_stats")
        .execute(state.db.pool())
        .await
        .map_err(crate::db::DatabaseError::from)?;
    Ok(Json(json!({ "message": "已清空所有Skills统计信息" })))
}

pub async fn clear_skill_stats_by_name(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_skill_name(&name)?;
    sqlx::query("DELETE FROM skill_stats WHERE skill_name = ?")
        .bind(&name)
        .execute(state.db.pool())
        .await
        .map_err(crate::db::DatabaseError::from)?;
    Ok(Json(json!({
        "message": format!("已清空skill '{name}' 的统计信息")
    })))
}

// ---------------------------------------------------------------------------
// 对话内 skill 工具（渐进式披露）：系统提示词只注入技能目录，模型按需调用
// skill 工具加载完整 SKILL.md。与 1.8 Go 版机制一致。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillCatalogEntry {
    pub name: String,
    pub description: String,
}

/// 扫描 skills 目录，返回可注入系统提示词的技能目录（名称 + 描述）。
/// 无法解析的技能包跳过，不阻断对话。
pub(crate) fn skill_catalog(root: &Path) -> Vec<SkillCatalogEntry> {
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut directories = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("SKILL.md").is_file())
        .collect::<Vec<_>>();
    directories.sort();
    directories
        .into_iter()
        .filter_map(|directory| {
            let name = directory.file_name()?.to_str()?.to_owned();
            let summary = skill_summary(root, &name).ok()?;
            let description = summary
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            Some(SkillCatalogEntry { name, description })
        })
        .collect()
}

/// 渲染注入系统提示词的技能目录段落；目录为空返回 None（不追加空段落）。
pub(crate) fn skill_catalog_prompt(root: &Path, tool_name: &str) -> Option<String> {
    let catalog = skill_catalog(root);
    if catalog.is_empty() {
        return None;
    }
    let mut prompt = String::from(
        "Available skills (progressive disclosure): when a task matches a skill below, \
         call the `",
    );
    prompt.push_str(tool_name);
    prompt.push_str(
        "` tool with the exact skill name to load its full instructions before acting.\n",
    );
    for entry in &catalog {
        prompt.push_str("- ");
        prompt.push_str(&entry.name);
        if !entry.description.is_empty() {
            prompt.push_str(": ");
            prompt.push_str(&entry.description);
        }
        prompt.push('\n');
    }
    Some(prompt.trim_end().to_owned())
}

/// 加载技能正文 + 资源文件清单，供 skill 工具返回给模型。
pub(crate) fn load_skill_for_tool(root: &Path, name: &str) -> Result<String, String> {
    let name = name.trim();
    // 复用 validate_skill_name / skill_directory：小写字母、数字、连字符，
    // 天然防路径穿越（不含 / 与 .）。
    let (skill, directory) =
        load_skill(root, name, None).map_err(|error| error.to_string())?;
    let description = string_field(&skill.manifest, "description");
    let mut output = format!("# Skill: {name}\n");
    if !description.is_empty() {
        output.push_str(&format!("\n{description}\n"));
    }
    output.push_str(&format!("\nSkill directory: {}\n\n", directory.display()));
    output.push_str(&skill.body);
    let resources = package_files(&directory)
        .map(|files| {
            files
                .into_iter()
                .filter(|file| !file.is_dir && file.path != "SKILL.md")
                .map(|file| file.path)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !resources.is_empty() {
        output.push_str("\n\n## Skill resources\n");
        output.push_str(
            "The following files ship with this skill (paths relative to the skill directory):\n",
        );
        for resource in resources {
            output.push_str("- ");
            output.push_str(&resource);
            output.push('\n');
        }
    }
    Ok(output.trim_end().to_owned())
}

pub(crate) fn skill_tool_spec(tool_name: &str) -> ToolSpec {
    ToolSpec {
        name: tool_name.to_owned(),
        description: "Load a skill by name: returns the full SKILL.md instructions and the \
                      list of bundled resource files. Call this before acting whenever the \
                      task matches one of the available skills listed in the system prompt."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exact skill name from the available skills list."
                }
            },
            "required": ["name"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

async fn ensure_skill_stats_table(db: &Database) -> Result<(), sqlx::Error> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS skill_stats (\
            skill_name TEXT PRIMARY KEY, \
            total_calls INTEGER NOT NULL DEFAULT 0, \
            success_calls INTEGER NOT NULL DEFAULT 0, \
            failed_calls INTEGER NOT NULL DEFAULT 0, \
            last_call_time TEXT)",
    )
    .execute(db.pool())
    .await?;
    Ok(())
}

/// 记录一次 skill 工具调用统计；失败只记日志，不影响工具结果。
pub(crate) async fn record_skill_call(db: &Database, name: &str, success: bool) {
    let result = async {
        ensure_skill_stats_table(db).await?;
        sqlx::query(
            "INSERT INTO skill_stats (skill_name, total_calls, success_calls, failed_calls, last_call_time) \
             VALUES (?, 1, ?, ?, datetime('now')) \
             ON CONFLICT(skill_name) DO UPDATE SET \
                total_calls = total_calls + 1, \
                success_calls = success_calls + excluded.success_calls, \
                failed_calls = failed_calls + excluded.failed_calls, \
                last_call_time = excluded.last_call_time",
        )
        .bind(name)
        .bind(i64::from(success))
        .bind(i64::from(!success))
        .execute(db.pool())
        .await?;
        Ok::<(), sqlx::Error>(())
    }
    .await;
    if let Err(error) = result {
        eprintln!("csai-server: failed to record skill call stats for {name}: {error}");
    }
}

/// skill 工具执行器：按配置文档动态解析 skills_dir，技能增删无需重启。
pub(crate) struct SkillTool {
    config_document: Arc<RwLock<serde_yaml::Value>>,
    config_directory: PathBuf,
    db: Database,
}

impl SkillTool {
    pub(crate) fn new(
        config_document: Arc<RwLock<serde_yaml::Value>>,
        config_directory: PathBuf,
        db: Database,
    ) -> Self {
        Self {
            config_document,
            config_directory,
            db,
        }
    }

    fn skills_root(&self) -> PathBuf {
        match self.config_document.read() {
            Ok(document) => resolve_skills_directory(&document, &self.config_directory),
            Err(_) => self.config_directory.join("skills"),
        }
    }
}

#[async_trait]
impl ToolExecutor for SkillTool {
    async fn execute(
        &self,
        call: ToolCall,
        _context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let Some(name) = call
            .arguments
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            return Ok(ToolResult::error(
                "skill tool requires a non-empty \"name\" argument",
            ));
        };
        let root = self.skills_root();
        match load_skill_for_tool(&root, name) {
            Ok(content) => {
                record_skill_call(&self.db, name, true).await;
                Ok(ToolResult::ok(content))
            }
            Err(error) => {
                if valid_skill_name(name) {
                    record_skill_call(&self.db, name, false).await;
                }
                let available = skill_catalog(&root)
                    .into_iter()
                    .map(|entry| entry.name)
                    .collect::<Vec<_>>();
                let hint = if available.is_empty() {
                    "no skills are currently available".to_owned()
                } else {
                    format!("available skills: {}", available.join(", "))
                };
                Ok(ToolResult::error(format!(
                    "failed to load skill '{name}': {error}; {hint}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod skill_tool_tests {
    use super::*;

    fn write_skill(root: &Path, name: &str, description: &str, body: &str) {
        let directory = root.join(name);
        std::fs::create_dir_all(directory.join("scripts")).expect("create skill dir");
        std::fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}\n"),
        )
        .expect("write SKILL.md");
        std::fs::write(directory.join("scripts").join("run.sh"), "echo hi\n")
            .expect("write script");
    }

    #[test]
    fn catalog_lists_skills_and_prompt_includes_them() {
        let temporary = tempfile::tempdir().expect("tempdir");
        write_skill(temporary.path(), "demo-skill", "演示技能", "正文内容");
        write_skill(temporary.path(), "other-skill", "另一个", "其他正文");
        let catalog = skill_catalog(temporary.path());
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0].name, "demo-skill");
        assert_eq!(catalog[0].description, "演示技能");
        let prompt = skill_catalog_prompt(temporary.path(), "skill").expect("prompt");
        assert!(prompt.contains("Available skills"));
        assert!(prompt.contains("- demo-skill: 演示技能"));
        assert!(prompt.contains("`skill` tool"));
    }

    #[test]
    fn catalog_prompt_is_none_for_empty_directory() {
        let temporary = tempfile::tempdir().expect("tempdir");
        assert!(skill_catalog(temporary.path()).is_empty());
        assert!(skill_catalog_prompt(temporary.path(), "skill").is_none());
        assert!(skill_catalog_prompt(&temporary.path().join("missing"), "skill").is_none());
    }

    #[test]
    fn load_skill_for_tool_returns_body_and_resources() {
        let temporary = tempfile::tempdir().expect("tempdir");
        write_skill(temporary.path(), "demo-skill", "演示技能", "# 步骤\n先做 A");
        let content = load_skill_for_tool(temporary.path(), "demo-skill").expect("load");
        assert!(content.contains("# Skill: demo-skill"));
        assert!(content.contains("先做 A"));
        assert!(content.contains("scripts/run.sh"));
    }

    #[test]
    fn load_skill_for_tool_rejects_unknown_and_traversal_names() {
        let temporary = tempfile::tempdir().expect("tempdir");
        write_skill(temporary.path(), "demo-skill", "演示", "正文");
        assert!(load_skill_for_tool(temporary.path(), "no-such-skill").is_err());
        assert!(load_skill_for_tool(temporary.path(), "../demo-skill").is_err());
        assert!(load_skill_for_tool(temporary.path(), "Demo_Skill").is_err());
    }
}
