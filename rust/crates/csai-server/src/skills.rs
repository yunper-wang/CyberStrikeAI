use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::Row;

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

fn skills_directory(state: &AppState) -> PathBuf {
    let configured = state
        .config_document
        .read()
        .ok()
        .and_then(|document| {
            document
                .get("skills_dir")
                .and_then(serde_yaml::Value::as_str)
                .map(str::to_owned)
        })
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "skills".into());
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
