use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Query, State};
use axum::http::HeaderValue;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::server::{ApiError, AppState, Authenticated, require_permission};

const REDUCTION_PREFIX: &str = "__reduction__/";
const WORKSPACE_PREFIX: &str = "__workspace__/";
const ARTIFACT_PREFIX: &str = "__conversation_artifact__/";
const MAX_EDIT_BYTES: usize = 2 * 1024 * 1024;

/// BUG-R7: pageSize 接受数字或 "all"（文件夹浏览），不再反序列化失败。
fn deserialize_page_size<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(match raw.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) if value.eq_ignore_ascii_case("all") => Some(usize::MAX),
        Some(value) => Some(
            value
                .parse::<usize>()
                .map_err(|_| serde::de::Error::custom("pageSize must be a number or 'all'"))?,
        ),
    })
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChatUploadsQuery {
    conversation: Option<String>,
    project: Option<String>,
    source: Option<String>,
    search: Option<String>,
    page: Option<usize>,
    #[serde(default, deserialize_with = "deserialize_page_size")]
    page_size: Option<usize>,
    path: Option<String>,
    kind: Option<String>,
}

fn config_base(state: &AppState) -> PathBuf {
    state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn workspace_root(state: &AppState) -> PathBuf {
    let configured = state
        .config_document
        .read()
        .ok()
        .and_then(|document| {
            document
                .get("agent")
                .and_then(|agent| agent.get("workspace_root_dir"))
                .and_then(serde_yaml::Value::as_str)
                .map(str::to_owned)
        })
        .filter(|value| !value.trim().is_empty());
    configured
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                config_base(state).join(path)
            }
        })
        .unwrap_or_else(|| config_base(state).join("tmp/workspace"))
}

fn roots(state: &AppState) -> StoredRoots {
    let base = config_base(state);
    StoredRoots {
        upload: base.join("chat_uploads"),
        reduction: base.join("tmp/reduction"),
        workspace: workspace_root(state),
        artifacts: base.join("data/conversation_artifacts"),
    }
}

struct StoredRoots {
    upload: PathBuf,
    reduction: PathBuf,
    workspace: PathBuf,
    artifacts: PathBuf,
}

struct ResolvedPath {
    root: PathBuf,
    absolute: PathBuf,
    relative: String,
    source: &'static str,
}

fn normalize_relative(path: &str) -> Result<String, ApiError> {
    let path = path.trim().replace('\\', "/");
    let path = path.trim_matches('/');
    if path.is_empty() {
        return Ok(String::new());
    }
    let mut components = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(component) => {
                let value = component
                    .to_str()
                    .ok_or_else(|| ApiError::BadRequest("invalid path".into()))?;
                if value.contains('\0') || value == "." || value == ".." {
                    return Err(ApiError::BadRequest("invalid path".into()));
                }
                components.push(value.to_owned());
            }
            _ => return Err(ApiError::BadRequest("invalid path".into())),
        }
    }
    Ok(components.join("/"))
}

/// BE-008: 拒绝根目录以下任一 symlink 组件，防借链接读写删根外文件。
fn reject_symlink_components(root: &Path, relative: &str) -> Result<(), ApiError> {
    let mut current = root.to_path_buf();
    for component in relative.split('/').filter(|part| !part.is_empty()) {
        current.push(component);
        if let Ok(metadata) = std::fs::symlink_metadata(&current) {
            if metadata.file_type().is_symlink() {
                return Err(ApiError::Forbidden(
                    "路径包含符号链接，已拒绝访问".into(),
                ));
            }
        } else {
            break; // 后续组件尚不存在，写入时逐级创建普通目录
        }
    }
    Ok(())
}

fn resolve_path(state: &AppState, path: &str) -> Result<ResolvedPath, ApiError> {
    let roots = roots(state);
    let trimmed = path.trim();
    let (root, source, relative_input) = if let Some(rest) = trimmed.strip_prefix(REDUCTION_PREFIX)
    {
        (roots.reduction, "reduction", rest)
    } else if let Some(rest) = trimmed.strip_prefix(WORKSPACE_PREFIX) {
        (roots.workspace, "workspace", rest)
    } else if let Some(rest) = trimmed.strip_prefix(ARTIFACT_PREFIX) {
        (roots.artifacts, "conversation_artifact", rest)
    } else {
        (roots.upload, "upload", trimmed)
    };
    let relative = normalize_relative(relative_input)?;
    reject_symlink_components(&root, &relative)?;
    let absolute = if relative.is_empty() {
        root.clone()
    } else {
        root.join(&relative)
    };
    Ok(ResolvedPath {
        root,
        absolute,
        relative,
        source,
    })
}

async fn can_access_path(
    state: &AppState,
    authenticated: &Authenticated,
    path: &str,
) -> Result<bool, ApiError> {
    let session = &authenticated.0;
    if session.scope == "all" {
        return Ok(true);
    }
    let resolved = resolve_path(state, path)?;
    let relative = resolved.relative;
    if resolved.source == "upload" {
        let owner: Option<String> = sqlx::query_scalar(
            "SELECT owner_user_id FROM chat_upload_owners WHERE relative_path = ?",
        )
        .bind(&relative)
        .fetch_optional(state.db.pool())
        .await
        .map_err(crate::db::DatabaseError::from)?;
        if owner.as_deref() == Some(session.user.id.as_str()) {
            return Ok(true);
        }
        let recorded: Option<(String, String)> = sqlx::query_as(
            "SELECT conversation_id, owner_user_id FROM chat_upload_artifacts WHERE relative_path = ?",
        )
        .bind(&relative)
        .fetch_optional(state.db.pool())
        .await
        .map_err(crate::db::DatabaseError::from)?;
        if let Some((conversation_id, owner_user_id)) = recorded {
            if owner_user_id == session.user.id {
                return Ok(true);
            }
            return Ok(state
                .db
                .user_can_access(
                    &session.user.id,
                    &session.scope,
                    "conversation",
                    &conversation_id,
                )
                .await?);
        }
        let parts = relative.split('/').collect::<Vec<_>>();
        let conversation_id = parts.get(1).copied();
        let Some(conversation_id) = conversation_id.filter(|id| !id.is_empty() && *id != "_manual")
        else {
            return Ok(false);
        };
        return Ok(state
            .db
            .user_can_access(
                &session.user.id,
                &session.scope,
                "conversation",
                conversation_id,
            )
            .await?);
    }
    let parts = relative.split('/').collect::<Vec<_>>();
    match (resolved.source, parts.as_slice()) {
        ("reduction" | "workspace", ["conversations", id, ..]) => Ok(state
            .db
            .user_can_access(&session.user.id, &session.scope, "conversation", id)
            .await?),
        ("reduction" | "workspace", ["projects", id, ..]) => Ok(state
            .db
            .user_can_access_project(&session.user.id, &session.scope, id)
            .await?),
        ("conversation_artifact", [id, ..]) if !id.is_empty() && *id != "default" => Ok(state
            .db
            .user_can_access(&session.user.id, &session.scope, "conversation", id)
            .await?),
        _ => Ok(false),
    }
}

pub(crate) async fn authorize_chat_attachment(
    state: &AppState,
    authenticated: &Authenticated,
    supplied_path: &str,
) -> Result<String, ApiError> {
    let supplied_path = supplied_path.trim();
    if supplied_path.is_empty() {
        return Err(ApiError::BadRequest(
            "attachment serverPath must not be empty".into(),
        ));
    }
    let supplied = PathBuf::from(supplied_path);
    let initial = if supplied.is_absolute() {
        supplied
    } else {
        resolve_path(state, supplied_path)?.absolute
    };
    let canonical = std::fs::canonicalize(&initial)
        .map_err(|_| ApiError::BadRequest("attachment file does not exist".into()))?;
    let metadata = std::fs::metadata(&canonical)
        .map_err(|_| ApiError::BadRequest("attachment file does not exist".into()))?;
    if !metadata.is_file() {
        return Err(ApiError::BadRequest(
            "attachment serverPath must reference a regular file".into(),
        ));
    }
    let roots = roots(state);
    let candidates = [
        (&roots.upload, ""),
        (&roots.reduction, REDUCTION_PREFIX),
        (&roots.workspace, WORKSPACE_PREFIX),
        (&roots.artifacts, ARTIFACT_PREFIX),
    ];
    let mut resolved_virtual = None;
    for (root, prefix) in candidates {
        let Ok(canonical_root) = std::fs::canonicalize(root) else {
            continue;
        };
        let Ok(relative) = canonical.strip_prefix(&canonical_root) else {
            continue;
        };
        let relative = normalize_relative(&relative.to_string_lossy())?;
        if relative.is_empty() {
            continue;
        }
        resolved_virtual = Some(format!("{prefix}{relative}"));
        break;
    }
    let Some(virtual_path) = resolved_virtual else {
        return Err(ApiError::Forbidden(
            "attachment is outside the authorized file roots".into(),
        ));
    };
    if !can_access_path(state, authenticated, &virtual_path).await? {
        return Err(ApiError::Forbidden(
            "attachment is outside the authorized file roots".into(),
        ));
    }
    Ok(canonical.to_string_lossy().into_owned())
}

fn modified_unix(path: &Path) -> i64 {
    path.metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

async fn conversation_metadata(state: &AppState, id: &str) -> (String, String) {
    if id.is_empty() || id == "_manual" || id == "_new" || !id.contains('-') {
        return (String::new(), String::new());
    }
    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT title, COALESCE(project_id, '') FROM conversations WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .ok()
    .flatten();
    let Some((title, project_id)) = row else {
        return (String::new(), String::new());
    };
    let project_name = if project_id.is_empty() {
        String::new()
    } else {
        sqlx::query_scalar::<_, String>("SELECT name FROM projects WHERE id = ?")
            .bind(&project_id)
            .fetch_optional(state.db.pool())
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    (project_id, format!("{title}\n{project_name}"))
}

fn walk_files(current: &Path, files: &mut Vec<(PathBuf, bool)>) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // BE-008: 列表遍历不跟随 symlink。
        if path
            .symlink_metadata()
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        let is_dir = path.is_dir();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with('.'))
        {
            continue;
        }
        files.push((path.clone(), is_dir));
        if is_dir {
            walk_files(&path, files);
        }
    }
}

async fn collect_items(
    state: &AppState,
    authenticated: &Authenticated,
    conversation_filter: &str,
    project_filter: &str,
) -> Result<(Vec<Value>, Vec<String>), ApiError> {
    let roots = roots(state);
    std::fs::create_dir_all(&roots.upload)
        .map_err(|error| ApiError::Internal(format!("创建 chat_uploads 目录失败: {error}")))?;
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for (root, prefix, source) in [
        (&roots.upload, "", "upload"),
        (&roots.reduction, REDUCTION_PREFIX, "reduction"),
        (&roots.workspace, WORKSPACE_PREFIX, "workspace"),
        (&roots.artifacts, ARTIFACT_PREFIX, "conversation_artifact"),
    ] {
        if !root.is_dir() {
            continue;
        }
        let mut entries = Vec::new();
        walk_files(root, &mut entries);
        for (path, is_dir) in entries {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            if is_dir {
                if source == "upload" {
                    folders.push(relative);
                }
                continue;
            }
            let virtual_path = format!("{prefix}{relative}");
            if !can_access_path(state, authenticated, &virtual_path).await? {
                continue;
            }
            let parts = relative.split('/').collect::<Vec<_>>();
            let (date, conversation_id, sub_path) = if source == "upload" {
                (
                    parts.first().copied().unwrap_or_default().to_owned(),
                    parts.get(1).copied().unwrap_or_default().to_owned(),
                    if parts.len() >= 4 {
                        parts[2..parts.len() - 1].join("/")
                    } else {
                        String::new()
                    },
                )
            } else if matches!(source, "reduction" | "workspace")
                && parts.first() == Some(&"conversations")
            {
                (
                    String::new(),
                    parts.get(1).copied().unwrap_or_default().to_owned(),
                    parts
                        .get(2..parts.len() - 1)
                        .map(|parts| parts.join("/"))
                        .unwrap_or_default(),
                )
            } else if source == "conversation_artifact" {
                (
                    String::new(),
                    parts.first().copied().unwrap_or_default().to_owned(),
                    parts
                        .get(1..parts.len() - 1)
                        .map(|parts| parts.join("/"))
                        .unwrap_or_default(),
                )
            } else {
                (String::new(), String::new(), String::new())
            };
            let (project_id, combined) = conversation_metadata(state, &conversation_id).await;
            let (conversation_title, project_name) = combined
                .split_once('\n')
                .map(|(title, project)| (title.to_owned(), project.to_owned()))
                .unwrap_or((combined, String::new()));
            if !conversation_filter.is_empty() && conversation_id != conversation_filter {
                continue;
            }
            if !project_filter.is_empty() && project_id != project_filter {
                continue;
            }
            let metadata = path.metadata().ok();
            files.push(json!({
                "relativePath": virtual_path,
                "absolutePath": path,
                "name": path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                "source": source,
                "size": metadata.as_ref().map(|value| value.len()).unwrap_or(0),
                "modifiedUnix": modified_unix(&path),
                "date": date,
                "conversationId": conversation_id,
                "conversationTitle": conversation_title,
                "projectId": project_id,
                "projectName": project_name,
                "subPath": sub_path,
            }));
        }
    }
    files.sort_by(|left, right| {
        right["modifiedUnix"]
            .as_i64()
            .unwrap_or_default()
            .cmp(&left["modifiedUnix"].as_i64().unwrap_or_default())
    });
    folders.sort();
    Ok((files, folders))
}

pub async fn list_chat_uploads(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ChatUploadsQuery>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:read")?;
    let (mut files, folders) = collect_items(
        &state,
        &authenticated,
        query.conversation.as_deref().unwrap_or_default().trim(),
        query.project.as_deref().unwrap_or_default().trim(),
    )
    .await?;
    let source = query.source.as_deref().unwrap_or_default().trim();
    let search = query
        .search
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    files.retain(|file| {
        (source.is_empty() || file["source"] == source)
            && (search.is_empty()
                || file["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .contains(&search)
                || file["relativePath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .contains(&search))
    });
    let total = files.len();
    let page = query.page.unwrap_or(1).max(1);
    // BUG-R7: "all" 上限 10000，其余上限 200。
    let page_size = query.page_size.unwrap_or(20).clamp(1, 10_000);
    let paged = files
        .into_iter()
        .skip((page - 1).saturating_mul(page_size))
        .take(page_size)
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "files": paged,
        "folders": folders,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

pub async fn download_chat_upload(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ChatUploadsQuery>,
) -> Result<Response, ApiError> {
    require_permission(&authenticated, "files:read")?;
    let path = query.path.unwrap_or_default();
    if path.trim().is_empty() {
        return Err(ApiError::BadRequest("path is required".into()));
    }
    if !can_access_path(&state, &authenticated, &path).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let resolved = resolve_path(&state, &path)?;
    let metadata = std::fs::metadata(&resolved.absolute)
        .map_err(|_| ApiError::NotFound("file not found".into()))?;
    if !metadata.is_file() {
        return Err(ApiError::NotFound("file not found".into()));
    }
    let bytes = std::fs::read(&resolved.absolute)
        .map_err(|error| ApiError::Internal(format!("读取文件失败: {error}")))?;
    let mut filename = resolved
        .absolute
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download")
        .to_owned();
    if resolved.absolute.extension().is_none()
        && resolved.source != "upload"
        && resolved.source != "workspace"
    {
        filename.push_str(".txt");
    }
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        filename.replace('"', "_")
    ))
    .map_err(|_| ApiError::Internal("invalid filename".into()))?;
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert(CONTENT_DISPOSITION, disposition);
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(response)
}

pub async fn resolve_chat_upload_path(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ChatUploadsQuery>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:read")?;
    let path = query.path.unwrap_or_default();
    if !path.trim().is_empty() && !can_access_path(&state, &authenticated, &path).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let resolved = resolve_path(&state, &path)?;
    let metadata = std::fs::metadata(&resolved.absolute)
        .map_err(|_| ApiError::NotFound("path not found".into()))?;
    let kind = query.kind.unwrap_or_else(|| "file".into());
    if kind == "directory" && !metadata.is_dir() {
        return Err(ApiError::BadRequest("not a directory".into()));
    }
    if kind != "directory" && metadata.is_dir() {
        return Err(ApiError::BadRequest("not a file".into()));
    }
    Ok(Json(json!({
        "absolutePath": resolved.absolute,
        "isDir": metadata.is_dir(),
    })))
}

pub async fn delete_chat_upload(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:delete")?;
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::BadRequest("invalid body".into()))?;
    // 文件夹删除口径：空文件夹直接删；非空必须显式 recursive=true，
    // 否则 409 明示项数，前端据此二次确认后带 recursive 重试。
    let recursive = payload
        .get("recursive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !can_access_path(&state, &authenticated, path).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let resolved = resolve_path(&state, path)?;
    if resolved.relative.is_empty() {
        return Err(ApiError::BadRequest("不能删除根目录".into()));
    }
    let metadata = std::fs::metadata(&resolved.absolute)
        .map_err(|_| ApiError::NotFound("file not found".into()))?;
    if metadata.is_dir() {
        let entry_count = std::fs::read_dir(&resolved.absolute)
            .map(|entries| entries.count())
            .unwrap_or(0);
        if entry_count > 0 && !recursive {
            return Err(ApiError::Conflict(format!(
                "文件夹非空（包含 {entry_count} 项），确认后将连同全部内容一起删除"
            )));
        }
        if recursive {
            std::fs::remove_dir_all(&resolved.absolute)
                .map_err(|error| ApiError::Internal(error.to_string()))?;
        } else {
            std::fs::remove_dir(&resolved.absolute)
                .map_err(|error| ApiError::Internal(error.to_string()))?;
        }
    } else {
        std::fs::remove_file(&resolved.absolute)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
    }
    if resolved.source == "upload" {
        let prefix = format!(
            "{}/%",
            resolved.relative.replace('%', "\\%").replace('_', "\\_")
        );
        sqlx::query("DELETE FROM chat_upload_artifacts WHERE relative_path = ? OR relative_path LIKE ? ESCAPE '\\'")
            .bind(&resolved.relative)
            .bind(&prefix)
            .execute(state.db.pool())
            .await
            .map_err(crate::db::DatabaseError::from)?;
        sqlx::query("DELETE FROM chat_upload_owners WHERE relative_path = ? OR relative_path LIKE ? ESCAPE '\\'")
            .bind(&resolved.relative)
            .bind(prefix)
            .execute(state.db.pool())
            .await
            .map_err(crate::db::DatabaseError::from)?;
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn mkdir_chat_upload(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:write")?;
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if name.is_empty()
        || name.chars().count() > 200
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
    {
        return Err(ApiError::BadRequest("invalid name".into()));
    }
    let parent = payload
        .get("parent")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let parent = normalize_relative(parent)?;
    if !parent.is_empty() && !can_access_path(&state, &authenticated, &parent).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let relative = if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    };
    let resolved = resolve_path(&state, &relative)?;
    if resolved.source != "upload" {
        return Err(ApiError::BadRequest("invalid name".into()));
    }
    // 新装未列表时 upload 根目录可能尚不存在，根下建文件夹不应报 parent not found
    std::fs::create_dir_all(&resolved.root)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    if let Some(parent) = resolved.absolute.parent()
        && !parent.is_dir()
    {
        return Err(ApiError::BadRequest("parent not found".into()));
    }
    if resolved.absolute.exists() {
        return Err(ApiError::Conflict("already exists".into()));
    }
    std::fs::create_dir_all(&resolved.absolute)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    // BE-040: 目录登记 owner，避免孤儿目录无人可访问/清理
    let _ = sqlx::query(
        "INSERT INTO chat_upload_owners (relative_path, owner_user_id, created_at) VALUES (?, ?, ?) ON CONFLICT(relative_path) DO UPDATE SET owner_user_id = excluded.owner_user_id",
    )
    .bind(&resolved.relative)
    .bind(&authenticated.0.user.id)
    .bind(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    .execute(state.db.pool())
    .await;
    Ok(Json(
        json!({ "ok": true, "relativePath": resolved.relative }),
    ))
}

pub async fn rename_chat_upload(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:write")?;
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if path.is_empty() || !can_access_path(&state, &authenticated, path).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let new_name = payload
        .get("newName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if new_name.is_empty()
        || new_name == "."
        || new_name == ".."
        || new_name.contains(['/', '\\', '\0'])
    {
        return Err(ApiError::BadRequest("invalid newName".into()));
    }
    let resolved = resolve_path(&state, path)?;
    if resolved.source != "upload" {
        return Err(ApiError::BadRequest("invalid target path".into()));
    }
    let source_metadata = std::fs::metadata(&resolved.absolute)
        .map_err(|_| ApiError::NotFound("file not found".into()))?;
    let target = resolved
        .absolute
        .parent()
        .unwrap_or(&resolved.root)
        .join(new_name);
    let no_replace = payload
        .get("noReplace")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if no_replace {
        if !source_metadata.is_file() {
            return Err(ApiError::BadRequest("仅可重命名上传的普通文件".into()));
        }
        if target.exists() {
            return Err(ApiError::Conflict("该名称已存在".into()));
        }
        std::fs::hard_link(&resolved.absolute, &target)
            .map_err(|_| ApiError::Conflict("该名称已存在".into()))?;
        std::fs::remove_file(&resolved.absolute)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
    } else if target.exists() {
        return Err(ApiError::Conflict("该名称已存在".into()));
    } else {
        std::fs::rename(&resolved.absolute, &target)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
    }
    let target_relative = target
        .strip_prefix(&resolved.root)
        .map_err(|_| ApiError::Internal("invalid target path".into()))?
        .to_string_lossy()
        .replace('\\', "/");
    let old_prefix = format!(
        "{}/",
        resolved.relative.replace('%', "\\%").replace('_', "\\_")
    );
    let new_prefix = format!("{target_relative}/");
    sqlx::query(
        r#"
        UPDATE chat_upload_artifacts
        SET relative_path = CASE
            WHEN relative_path = ? THEN ?
            ELSE ? || SUBSTR(relative_path, LENGTH(?) + 1)
        END
        WHERE relative_path = ? OR relative_path LIKE ? ESCAPE '\'
        "#,
    )
    .bind(&resolved.relative)
    .bind(&target_relative)
    .bind(&new_prefix)
    .bind(&old_prefix)
    .bind(&resolved.relative)
    .bind(format!("{old_prefix}%"))
    .execute(state.db.pool())
    .await
    .map_err(crate::db::DatabaseError::from)?;
    sqlx::query(
        r#"
        UPDATE chat_upload_owners
        SET relative_path = CASE
            WHEN relative_path = ? THEN ?
            ELSE ? || SUBSTR(relative_path, LENGTH(?) + 1)
        END
        WHERE relative_path = ? OR relative_path LIKE ? ESCAPE '\'
        "#,
    )
    .bind(&resolved.relative)
    .bind(&target_relative)
    .bind(&new_prefix)
    .bind(&old_prefix)
    .bind(&resolved.relative)
    .bind(format!("{old_prefix}%"))
    .execute(state.db.pool())
    .await
    .map_err(crate::db::DatabaseError::from)?;
    Ok(Json(json!({ "ok": true, "relativePath": target_relative })))
}

pub async fn get_chat_upload_content(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ChatUploadsQuery>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:read")?;
    let path = query.path.unwrap_or_default();
    if !can_access_path(&state, &authenticated, &path).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let resolved = resolve_path(&state, &path)?;
    let metadata = std::fs::metadata(&resolved.absolute)
        .map_err(|_| ApiError::NotFound("file not found".into()))?;
    if !metadata.is_file() {
        return Err(ApiError::NotFound("file not found".into()));
    }
    if metadata.len() > MAX_EDIT_BYTES as u64 {
        return Err(ApiError::Internal("file too large for editor".into()));
    }
    let bytes =
        std::fs::read(&resolved.absolute).map_err(|error| ApiError::Internal(error.to_string()))?;
    if bytes.contains(&0) {
        return Err(ApiError::BadRequest(
            "binary file not editable in UI".into(),
        ));
    }
    let content = String::from_utf8(bytes.clone())
        .map_err(|_| ApiError::BadRequest("binary file not editable in UI".into()))?;
    Ok(Json(json!({
        "content": content,
        "revision": hex::encode(Sha256::digest(&bytes)),
    })))
}

pub async fn put_chat_upload_content(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:write")?;
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !can_access_path(&state, &authenticated, path).await? {
        return Err(ApiError::Forbidden("无权访问该资源".into()));
    }
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("invalid body".into()))?;
    if content.len() > MAX_EDIT_BYTES {
        return Err(ApiError::BadRequest("content too large".into()));
    }
    let resolved = resolve_path(&state, path)?;
    if resolved.source != "upload" {
        return Err(ApiError::BadRequest("invalid path".into()));
    }
    let revision = payload
        .get("revision")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if resolved.absolute.exists() {
        // BE-040: 已存在文件必须带 revision，防无条件覆盖他人修改
        if revision.is_empty() {
            return Err(ApiError::Conflict(
                "缺少 revision，请重新打开文件后编辑".into(),
            ));
        }
        let bytes = std::fs::read(&resolved.absolute)
            .map_err(|_| ApiError::Conflict("附件已被移动或删除".into()))?;
        if hex::encode(Sha256::digest(bytes)) != revision {
            return Err(ApiError::Conflict("附件已更新，请重新打开后编辑".into()));
        }
    }
    crate::atomic_fs::write_atomic(&resolved.absolute, content.as_bytes(), false)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

fn unique_upload_name(filename: &str) -> String {
    let basename = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .replace('\0', "_");
    let basename = if basename.is_empty() || basename == "." {
        "file".into()
    } else {
        basename
    };
    let suffix = format!(
        "_{}_{}",
        Utc::now().format("%H%M%S"),
        &Uuid::new_v4().simple().to_string()[..6]
    );
    if let Some((stem, extension)) = basename.rsplit_once('.') {
        format!("{stem}{suffix}.{extension}")
    } else {
        format!("{basename}{suffix}")
    }
}

pub async fn upload_chat_upload(
    State(state): State<AppState>,
    authenticated: Authenticated,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    require_permission(&authenticated, "files:write")?;
    let mut file_name = None;
    let mut file_bytes = None;
    let mut conversation_id = String::new();
    let mut relative_dir = String::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::BadRequest(format!("invalid multipart body: {error}")))?
    {
        match field.name().unwrap_or_default() {
            "file" => {
                file_name = field.file_name().map(str::to_owned);
                file_bytes = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|error| ApiError::BadRequest(error.to_string()))?,
                );
            }
            "conversationId" => {
                conversation_id = field
                    .text()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            }
            "relativeDir" => {
                relative_dir = field
                    .text()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            }
            _ => {}
        }
    }
    let Some(bytes) = file_bytes else {
        return Err(ApiError::BadRequest("missing file".into()));
    };
    let conversation_id = conversation_id.trim().to_owned();
    if !conversation_id.is_empty()
        && !state
            .db
            .user_can_access(
                &authenticated.0.user.id,
                &authenticated.0.scope,
                "conversation",
                &conversation_id,
            )
            .await?
    {
        return Err(ApiError::Forbidden("无权向该对话上传文件".into()));
    }
    let unique_name = unique_upload_name(file_name.as_deref().unwrap_or("file"));
    let relative_directory = if !relative_dir.trim().is_empty() {
        let normalized = normalize_relative(&relative_dir)?;
        if !can_access_path(&state, &authenticated, &normalized).await? {
            return Err(ApiError::Forbidden("无权访问该资源".into()));
        }
        normalized
    } else {
        let conversation = if conversation_id.is_empty() {
            "_manual"
        } else {
            &conversation_id
        }
        .replace(['/', '\\'], "_");
        format!("{}/{conversation}", Utc::now().format("%Y-%m-%d"))
    };
    let relative = if relative_directory.is_empty() {
        unique_name.clone()
    } else {
        format!("{relative_directory}/{unique_name}")
    };
    let resolved = resolve_path(&state, &relative)?;
    if resolved.source != "upload" {
        return Err(ApiError::BadRequest("invalid path".into()));
    }
    std::fs::create_dir_all(resolved.absolute.parent().unwrap_or(&resolved.root))
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    crate::atomic_fs::write_atomic(&resolved.absolute, &bytes, false)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let artifact_conversation = if conversation_id.trim().is_empty() {
        resolved
            .relative
            .split('/')
            .nth(1)
            .unwrap_or("_manual")
            .to_owned()
    } else {
        conversation_id.trim().to_owned()
    };
    let database_result = async {
        let mut transaction = state.db.pool().begin().await?;
        let conversation_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?)")
                .bind(&artifact_conversation)
                .fetch_one(&mut *transaction)
                .await?;
        if conversation_exists {
            sqlx::query(
                r#"
                INSERT INTO chat_upload_artifacts
                    (relative_path, conversation_id, owner_user_id, created_at)
                VALUES (?, ?, ?, ?)
                ON CONFLICT(relative_path) DO UPDATE SET
                    conversation_id = excluded.conversation_id,
                    owner_user_id = excluded.owner_user_id
                "#,
            )
            .bind(&resolved.relative)
            .bind(&artifact_conversation)
            .bind(&authenticated.0.user.id)
            .bind(crate::db::sqlite_time_now())
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query(
            r#"
            INSERT INTO chat_upload_owners (relative_path, owner_user_id, created_at)
            VALUES (?, ?, ?)
            ON CONFLICT(relative_path) DO UPDATE SET
                owner_user_id = excluded.owner_user_id
            "#,
        )
        .bind(&resolved.relative)
        .bind(&authenticated.0.user.id)
        .bind(crate::db::sqlite_time_now())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok::<(), sqlx::Error>(())
    }
    .await;
    if let Err(error) = database_result {
        let _ = std::fs::remove_file(&resolved.absolute);
        return Err(crate::db::DatabaseError::from(error).into());
    }
    Ok(Json(json!({
        "ok": true,
        "relativePath": resolved.relative,
        "absolutePath": resolved.absolute,
        "name": unique_name,
    })))
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn zip_stored(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let offset = output.len() as u32;
        let checksum = crc32(data);
        let size = data.len() as u32;
        output.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        output.extend_from_slice(&20_u16.to_le_bytes());
        output.extend_from_slice(&0x0800_u16.to_le_bytes());
        output.extend_from_slice(&0_u16.to_le_bytes());
        output.extend_from_slice(&0_u16.to_le_bytes());
        output.extend_from_slice(&0_u16.to_le_bytes());
        output.extend_from_slice(&checksum.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        output.extend_from_slice(&0_u16.to_le_bytes());
        output.extend_from_slice(name_bytes);
        output.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&0x0800_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let central_offset = output.len() as u32;
    let central_size = central.len() as u32;
    output.extend_from_slice(&central);
    output.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    output.extend_from_slice(&0_u16.to_le_bytes());
    output.extend_from_slice(&0_u16.to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    output.extend_from_slice(&central_size.to_le_bytes());
    output.extend_from_slice(&central_offset.to_le_bytes());
    output.extend_from_slice(&0_u16.to_le_bytes());
    output
}

pub async fn export_chat_uploads(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Query(query): Query<ChatUploadsQuery>,
) -> Result<Response, ApiError> {
    require_permission(&authenticated, "files:read")?;
    let (files, _) = collect_items(
        &state,
        &authenticated,
        query.conversation.as_deref().unwrap_or_default().trim(),
        query.project.as_deref().unwrap_or_default().trim(),
    )
    .await?;
    let source = query.source.as_deref().unwrap_or_default().trim();
    let search = query
        .search
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let files = files
        .into_iter()
        .filter(|file| {
            (source.is_empty() || file["source"] == source)
                && (search.is_empty()
                    || file["relativePath"]
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .contains(&search))
        })
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Err(ApiError::NotFound("no files to export".into()));
    }
    // BE-040: 读取失败文件记入 manifest skipped，不静默跳过
    let mut skipped: Vec<Value> = Vec::new();
    let mut file_entries: Vec<(String, Vec<u8>)> = Vec::new();
    for file in &files {
        let relative = file["relativePath"].as_str().unwrap_or("file");
        let Some(absolute) = file["absolutePath"].as_str() else {
            skipped.push(json!({"relativePath": relative, "reason": "missing absolutePath"}));
            continue;
        };
        let data = match std::fs::read(absolute) {
            Ok(data) => data,
            Err(error) => {
                skipped.push(json!({"relativePath": relative, "reason": error.to_string()}));
                continue;
            }
        };
        let source = file["source"].as_str().unwrap_or("upload");
        let zip_name = if source == "upload" {
            relative.to_owned()
        } else {
            format!(
                "internal/{source}/{}",
                relative
                    .split_once('/')
                    .map(|(_, rest)| rest)
                    .unwrap_or(relative)
            )
        };
        file_entries.push((zip_name, data));
    }
    let manifest = json!({
        "exportedAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "conversationId": query.conversation.as_deref().unwrap_or_default(),
        "projectId": query.project.as_deref().unwrap_or_default(),
        "source": source,
        "search": search,
        "fileCount": file_entries.len(),
        "requestedFileCount": files.len(),
        "skipped": skipped,
        "files": files,
        "layout": "chat uploads are stored under conversations/<conversationId>/; internal outputs are stored under internal/<source>/",
    });
    let mut entries = vec![(
        "manifest.json".to_owned(),
        serde_json::to_vec_pretty(&manifest).unwrap_or_else(|_| b"{}".to_vec()),
    )];
    entries.extend(file_entries);
    let archive = zip_stored(&entries);
    let filename = format!(
        "chat-files-{}.zip",
        DateTime::<Utc>::from(std::time::SystemTime::now()).format("%Y%m%d-%H%M%S")
    );
    let mut response = Response::new(Body::from(archive));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    response.headers_mut().insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    Ok(response)
}
