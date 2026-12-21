use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Write};

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::db::sqlite_time_now;
use crate::server::{AppState, Authenticated};

const PACKAGE_FORMAT: &str = "cyberstrikeai.workflow-package";
const FORMAT_VERSION: &str = "1.0";
const MAX_ARCHIVE_BYTES: usize = 10 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowDocument {
    id: String,
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    version: i64,
    graph_json: String,
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageManifest {
    package_format: String,
    format_version: String,
    package_id: String,
    created_at: String,
    items: Vec<ManifestItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestItem {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    source_id: String,
    source_revision: i64,
    content_hash: String,
    graph_hash: String,
}

#[derive(Debug)]
pub struct PackageError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl PackageError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn unprocessable(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
    }

    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }
}

impl IntoResponse for PackageError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({
                "error": {
                    "code": self.code,
                    "message": self.message,
                }
            })),
        )
            .into_response()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn prefixed_hash(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}

fn canonical_graph(raw: &str) -> Result<(Value, String), PackageError> {
    let value = serde_json::from_str::<Value>(raw).map_err(|_| {
        PackageError::unprocessable("WFPKG_WORKFLOW_INVALID", "工作流图不是有效 JSON")
    })?;
    let canonical = serde_json::to_string(&value)
        .map_err(|_| PackageError::unprocessable("WFPKG_WORKFLOW_INVALID", "无法序列化工作流图"))?;
    Ok((value, canonical))
}

fn document_hashes(document: &WorkflowDocument) -> Result<(String, String, Vec<u8>), PackageError> {
    let (_, graph) = canonical_graph(&document.graph_json)?;
    let mut canonical_document = document.clone();
    canonical_document.graph_json = graph.clone();
    let payload = serde_json::to_vec(&canonical_document).map_err(|_| {
        PackageError::unprocessable("WFPKG_WORKFLOW_INVALID", "无法序列化工作流定义")
    })?;
    Ok((
        prefixed_hash(&payload),
        prefixed_hash(graph.as_bytes()),
        payload,
    ))
}

fn safe_archive_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\\') || path.starts_with('/') || path == ".." {
        return false;
    }
    let mut normalized = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return false;
        }
        normalized.push(part);
    }
    normalized.join("/") == path
}

fn safe_workflow_path(path: &str) -> bool {
    path.strip_prefix("workflows/")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/') && rest.ends_with(".json"))
        && safe_archive_path(path)
}

fn definition_from_row(row: &sqlx::sqlite::SqliteRow) -> WorkflowDocument {
    WorkflowDocument {
        id: row.get("id"),
        name: row.get("name"),
        description: row.get("description"),
        version: row.get("version"),
        graph_json: row.get("graph_json"),
        enabled: row.get::<i64, _>("enabled") != 0,
    }
}

async fn definition(state: &AppState, id: &str) -> Result<Option<WorkflowDocument>, PackageError> {
    let row = sqlx::query(
        "SELECT id, name, COALESCE(description, '') AS description, version, graph_json, enabled \
         FROM workflow_definitions WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_IMPORT_FAILED",
            "读取工作流失败",
        )
    })?;
    Ok(row.as_ref().map(definition_from_row))
}

fn parse_checksums(raw: &str) -> Result<HashMap<String, String>, PackageError> {
    let mut checksums = HashMap::new();
    for line in raw.trim().lines() {
        let line = line.trim();
        let Some((hash, path)) = line.split_once("  ") else {
            return Err(PackageError::unprocessable(
                "WFPKG_CHECKSUM_MISMATCH",
                "工作流包校验和格式无效",
            ));
        };
        if hash.len() != 64
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !safe_archive_path(path)
            || checksums
                .insert(
                    path.to_owned(),
                    format!("sha256:{}", hash.to_ascii_lowercase()),
                )
                .is_some()
        {
            return Err(PackageError::unprocessable(
                "WFPKG_CHECKSUM_MISMATCH",
                "工作流包校验和格式无效",
            ));
        }
    }
    Ok(checksums)
}

struct InspectedPackage {
    package_hash: String,
    manifest: PackageManifest,
    document: WorkflowDocument,
    content_hash: String,
    graph_hash: String,
    node_count: usize,
    edge_count: usize,
    payload: Vec<u8>,
}

fn inspect_archive(archive: &[u8]) -> Result<InspectedPackage, PackageError> {
    if archive.is_empty() {
        return Err(PackageError::unprocessable(
            "WFPKG_FILE_REQUIRED",
            "必须上传工作流包文件",
        ));
    }
    if archive.len() > MAX_ARCHIVE_BYTES {
        return Err(PackageError::unprocessable(
            "WFPKG_FILE_TOO_LARGE",
            "工作流包文件超过大小限制",
        ));
    }
    let mut zip = ZipArchive::new(Cursor::new(archive)).map_err(|_| {
        PackageError::unprocessable("WFPKG_INVALID_ARCHIVE", "工作流包不是有效 ZIP 文件")
    })?;
    let mut entries = BTreeMap::<String, Vec<u8>>::new();
    let mut extracted = 0_u64;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).map_err(|_| {
            PackageError::unprocessable("WFPKG_INVALID_ARCHIVE", "无法读取工作流包文件")
        })?;
        let name = file.name().to_owned();
        if !safe_archive_path(&name)
            || file.is_dir()
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(PackageError::unprocessable(
                "WFPKG_INVALID_ARCHIVE",
                "工作流包包含不安全文件路径",
            ));
        }
        if entries.contains_key(&name) {
            return Err(PackageError::unprocessable(
                "WFPKG_INVALID_ARCHIVE",
                "工作流包包含重复文件",
            ));
        }
        let size = file.size();
        if extracted.saturating_add(size) > MAX_EXTRACTED_BYTES {
            return Err(PackageError::unprocessable(
                "WFPKG_INVALID_ARCHIVE",
                "工作流包解压后超过大小限制",
            ));
        }
        let mut data = Vec::with_capacity(size as usize);
        let observed = file.read_to_end(&mut data).map_err(|_| {
            PackageError::unprocessable("WFPKG_INVALID_ARCHIVE", "无法读取工作流包文件")
        })?;
        extracted = extracted.saturating_add(observed as u64);
        if extracted > MAX_EXTRACTED_BYTES {
            return Err(PackageError::unprocessable(
                "WFPKG_INVALID_ARCHIVE",
                "工作流包解压后超过大小限制",
            ));
        }
        entries.insert(name, data);
    }
    let manifest_raw = entries.get("manifest.json").ok_or_else(|| {
        PackageError::unprocessable("WFPKG_UNSUPPORTED_FORMAT", "工作流包缺少必需文件")
    })?;
    let checksums_raw = entries.get("checksums.sha256").ok_or_else(|| {
        PackageError::unprocessable("WFPKG_UNSUPPORTED_FORMAT", "工作流包缺少必需文件")
    })?;
    let manifest: PackageManifest = serde_json::from_slice(manifest_raw).map_err(|_| {
        PackageError::unprocessable("WFPKG_INVALID_MANIFEST", "工作流包清单格式无效")
    })?;
    if manifest.package_format != PACKAGE_FORMAT
        || manifest.format_version != FORMAT_VERSION
        || manifest.package_id.trim().is_empty()
        || manifest.items.is_empty()
    {
        return Err(PackageError::unprocessable(
            "WFPKG_INVALID_MANIFEST",
            "工作流包清单格式不受支持",
        ));
    }
    if manifest.items.len() != 1 || manifest.items[0].kind != "workflow" {
        return Err(PackageError::unprocessable(
            "WFPKG_MULTIPLE_WORKFLOWS",
            "工作流包必须且只能包含一个工作流",
        ));
    }
    let item = &manifest.items[0];
    let workflow_raw = entries.get(&item.path).ok_or_else(|| {
        PackageError::unprocessable("WFPKG_INVALID_ARCHIVE", "工作流包包含未声明文件")
    })?;
    if !safe_workflow_path(&item.path) || entries.len() != 3 {
        return Err(PackageError::unprocessable(
            "WFPKG_INVALID_ARCHIVE",
            "工作流包包含未声明文件",
        ));
    }
    let checksums = parse_checksums(&String::from_utf8_lossy(checksums_raw))?;
    if checksums.len() != 2
        || checksums.get("manifest.json").map(String::as_str)
            != Some(prefixed_hash(manifest_raw).as_str())
        || checksums.get(&item.path).map(String::as_str)
            != Some(prefixed_hash(workflow_raw).as_str())
    {
        return Err(PackageError::unprocessable(
            "WFPKG_CHECKSUM_MISMATCH",
            "工作流包校验和不匹配",
        ));
    }
    if prefixed_hash(workflow_raw) != item.content_hash
        || !valid_hash(&item.content_hash)
        || !valid_hash(&item.graph_hash)
    {
        return Err(PackageError::unprocessable(
            "WFPKG_CHECKSUM_MISMATCH",
            "工作流包内容校验和不匹配",
        ));
    }
    let mut document: WorkflowDocument = serde_json::from_slice(workflow_raw)
        .map_err(|_| PackageError::unprocessable("WFPKG_WORKFLOW_INVALID", "工作流定义格式无效"))?;
    document.id = document.id.trim().to_owned();
    document.name = document.name.trim().to_owned();
    if document.id.is_empty()
        || document.name.is_empty()
        || document.version <= 0
        || document.graph_json.trim().is_empty()
    {
        return Err(PackageError::unprocessable(
            "WFPKG_WORKFLOW_INVALID",
            "工作流定义缺少必需字段",
        ));
    }
    if !crate::workflows::safe_package_workflow_id(&document.id)
        || document.id != item.source_id
        || document.version != item.source_revision
    {
        return Err(PackageError::unprocessable(
            "WFPKG_INVALID_MANIFEST",
            "工作流包清单与工作流内容不一致",
        ));
    }
    let (graph_value, graph_json) = canonical_graph(&document.graph_json)?;
    if item.graph_hash != prefixed_hash(graph_json.as_bytes()) {
        return Err(PackageError::unprocessable(
            "WFPKG_CHECKSUM_MISMATCH",
            "工作流图校验和不匹配",
        ));
    }
    crate::workflows::validate_graph(&graph_value)
        .map_err(|_| PackageError::unprocessable("WFPKG_WORKFLOW_INVALID", "工作流图校验失败"))?;
    let node_count = graph_value
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or_default();
    let edge_count = graph_value
        .get("edges")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or_default();
    document.graph_json = graph_json;
    let (content_hash, graph_hash, payload) = document_hashes(&document)?;
    Ok(InspectedPackage {
        package_hash: prefixed_hash(archive),
        manifest,
        document,
        content_hash,
        graph_hash,
        node_count,
        edge_count,
        payload,
    })
}

fn valid_hash(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn zip_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default())
}

fn export_archive(document: &WorkflowDocument) -> Result<(Vec<u8>, String, String), PackageError> {
    if !crate::workflows::safe_package_workflow_id(&document.id)
        || document.name.trim().is_empty()
        || document.version <= 0
        || document.graph_json.trim().is_empty()
    {
        return Err(PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_EXPORT_FAILED",
            "工作流定义不完整",
        ));
    }
    let (content_hash, graph_hash, payload) = document_hashes(document)?;
    let workflow_path = format!("workflows/{}.json", document.id);
    let package_id = format!(
        "pkg_{}",
        content_hash
            .strip_prefix("sha256:")
            .unwrap_or(&content_hash)
            .chars()
            .take(16)
            .collect::<String>()
    );
    let manifest = PackageManifest {
        package_format: PACKAGE_FORMAT.into(),
        format_version: FORMAT_VERSION.into(),
        package_id,
        created_at: "1970-01-01T00:00:00Z".into(),
        items: vec![ManifestItem {
            kind: "workflow".into(),
            path: workflow_path.clone(),
            source_id: document.id.clone(),
            source_revision: document.version,
            content_hash,
            graph_hash,
        }],
    };
    let manifest_bytes = serde_json::to_vec(&manifest).map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_EXPORT_FAILED",
            "无法序列化工作流包清单",
        )
    })?;
    let checksums = format!(
        "{}  manifest.json\n{}  {}\n",
        sha256_hex(&manifest_bytes),
        sha256_hex(&payload),
        workflow_path
    );
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("checksums.sha256", checksums.as_bytes()),
        ("manifest.json", manifest_bytes.as_slice()),
        (workflow_path.as_str(), payload.as_slice()),
    ] {
        archive.start_file(name, zip_options()).map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_EXPORT_FAILED",
                "无法创建 ZIP 条目",
            )
        })?;
        archive.write_all(data).map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_EXPORT_FAILED",
                "无法写入 ZIP 条目",
            )
        })?;
    }
    let bytes = archive
        .finish()
        .map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_EXPORT_FAILED",
                "无法完成工作流包",
            )
        })?
        .into_inner();
    let package_hash = prefixed_hash(&bytes);
    Ok((bytes, package_hash, document.id.clone()))
}

pub async fn export_package(
    State(state): State<AppState>,
    _authenticated: Authenticated,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, PackageError> {
    let document = definition(&state, id.trim()).await?.ok_or_else(|| {
        PackageError::new(
            StatusCode::NOT_FOUND,
            "WFPKG_WORKFLOW_NOT_FOUND",
            "工作流不存在",
        )
    })?;
    let (archive, package_hash, workflow_id) = export_archive(&document)?;
    let mut response = Response::new(Body::from(archive));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "attachment; filename=\"{workflow_id}.csapkg.zip\""
        ))
        .unwrap_or_else(|_| {
            HeaderValue::from_static("attachment; filename=\"workflow.csapkg.zip\"")
        }),
    );
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!(
            "\"{}\"",
            package_hash.trim_start_matches("sha256:")
        ))
        .map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_EXPORT_FAILED",
                "无法生成 ETag",
            )
        })?,
    );
    response.headers_mut().insert(
        "x-workflow-package-sha256",
        HeaderValue::from_str(&package_hash).map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_EXPORT_FAILED",
                "无法生成包校验头",
            )
        })?,
    );
    Ok(response)
}

pub async fn inspect_package(
    State(state): State<AppState>,
    authenticated: Authenticated,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<Value>), PackageError> {
    let mut archive = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| PackageError::unprocessable("WFPKG_FILE_REQUIRED", "必须上传工作流包文件"))?
    {
        if field.name() == Some("file") {
            archive = Some(field.bytes().await.map_err(|_| {
                PackageError::unprocessable("WFPKG_FILE_TOO_LARGE", "工作流包文件超过大小限制")
            })?);
            break;
        }
    }
    let archive = archive.ok_or_else(|| {
        PackageError::unprocessable("WFPKG_FILE_REQUIRED", "必须上传工作流包文件")
    })?;
    let inspected = inspect_archive(&archive)?;
    let (conflict_state, local, local_content_hash, local_graph_hash) =
        match definition(&state, &inspected.document.id).await? {
            Some(local) => {
                let (content, graph, _) = document_hashes(&local)?;
                if content == inspected.content_hash {
                    ("identical", Some(local), content, graph)
                } else {
                    ("id_conflict", Some(local), content, graph)
                }
            }
            None => ("none", None, String::new(), String::new()),
        };
    let created_at = Utc::now();
    let expires_at = created_at + Duration::minutes(30);
    let inspection_id = format!("wpi_{}", Uuid::new_v4().simple());
    let mut conflict = json!({ "state": conflict_state });
    if let Some(local) = &local {
        conflict["local_workflow"] = json!({
            "id": local.id,
            "version": local.version,
            "content_hash": local_content_hash,
            "graph_hash": local_graph_hash,
        });
    }
    let summary = json!({
        "id": inspection_id,
        "status": "ready",
        "expires_at": expires_at.to_rfc3339(),
        "package": {
            "package_format": inspected.manifest.package_format,
            "format_version": inspected.manifest.format_version,
            "package_id": inspected.manifest.package_id,
            "package_hash": inspected.package_hash,
        },
        "workflow": {
            "source_id": inspected.document.id,
            "name": inspected.document.name,
            "description": inspected.document.description,
            "source_revision": inspected.document.version,
            "enabled": inspected.document.enabled,
            "content_hash": inspected.content_hash,
            "graph_hash": inspected.graph_hash,
            "node_count": inspected.node_count,
            "edge_count": inspected.edge_count,
        },
        "conflict": conflict,
        "warnings": [],
    });
    sqlx::query(
        r#"
        INSERT INTO workflow_package_inspections
            (id, package_hash, manifest_json, workflow_payload_json, inspection_json,
             source_workflow_id, source_revision, source_content_hash, source_graph_hash,
             local_conflict_state, local_workflow_id, local_content_hash, local_graph_hash,
             created_by, status, created_at, expires_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULLIF(?, ''), NULLIF(?, ''), NULLIF(?, ''), ?, 'ready', ?, ?)
        "#,
    )
    .bind(&inspection_id)
    .bind(&inspected.package_hash)
    .bind(serde_json::to_string(&inspected.manifest).unwrap_or_else(|_| "{}".into()))
    .bind(String::from_utf8_lossy(&inspected.payload).into_owned())
    .bind(summary.to_string())
    .bind(&inspected.document.id)
    .bind(inspected.document.version)
    .bind(&inspected.content_hash)
    .bind(&inspected.graph_hash)
    .bind(conflict_state)
    .bind(local.as_ref().map(|value| value.id.as_str()).unwrap_or_default())
    .bind(&local_content_hash)
    .bind(&local_graph_hash)
    .bind(&authenticated.0.user.id)
    .bind(created_at.to_rfc3339())
    .bind(expires_at.to_rfc3339())
    .execute(state.db.pool())
    .await
    .map_err(|_| PackageError::new(StatusCode::INTERNAL_SERVER_ERROR, "WFPKG_IMPORT_FAILED", "保存预检失败"))?;
    Ok((StatusCode::CREATED, Json(json!({ "inspection": summary }))))
}

async fn expiring_inspection(
    state: &AppState,
    id: &str,
    actor: &str,
) -> Result<Option<sqlx::sqlite::SqliteRow>, PackageError> {
    let now = Utc::now().to_rfc3339();
    let _ = sqlx::query(
        "UPDATE workflow_package_inspections SET status='expired' WHERE status='ready' AND expires_at <= ?",
    )
    .bind(&now)
    .execute(state.db.pool())
    .await;
    sqlx::query("SELECT * FROM workflow_package_inspections WHERE id = ? AND created_by = ?")
        .bind(id)
        .bind(actor)
        .fetch_optional(state.db.pool())
        .await
        .map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_IMPORT_FAILED",
                "读取预检失败",
            )
        })
}

pub async fn get_inspection(
    State(state): State<AppState>,
    authenticated: Authenticated,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, PackageError> {
    let row = expiring_inspection(&state, id.trim(), &authenticated.0.user.id)
        .await?
        .ok_or_else(|| {
            PackageError::new(
                StatusCode::NOT_FOUND,
                "WFPKG_INSPECTION_NOT_FOUND",
                "预检不存在",
            )
        })?;
    if row.get::<String, _>("status") == "expired" {
        return Err(PackageError::conflict(
            "WFPKG_INSPECTION_EXPIRED",
            "预检已过期",
        ));
    }
    let summary: Value =
        serde_json::from_str(&row.get::<String, _>("inspection_json")).unwrap_or(Value::Null);
    Ok(Json(json!({ "inspection": summary })))
}

#[derive(Debug, Default, Deserialize)]
struct ImportResolution {
    #[serde(default)]
    action: String,
    #[serde(default)]
    new_workflow_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ImportRequest {
    #[serde(default)]
    inspection_id: String,
    #[serde(default)]
    resolution: ImportResolution,
    #[serde(default)]
    confirm_overwrite: bool,
}

fn request_hash(request: &ImportRequest) -> String {
    prefixed_hash(
        serde_json::to_string(&json!({
            "confirm_overwrite": request.confirm_overwrite,
            "inspection_id": request.inspection_id,
            "resolution": {
                "action": request.resolution.action,
                "new_workflow_id": request.resolution.new_workflow_id,
            }
        }))
        .unwrap_or_default()
        .as_bytes(),
    )
}

fn import_response_from_row(
    row: &sqlx::sqlite::SqliteRow,
    workflow: Option<&WorkflowDocument>,
) -> Value {
    let mut response = json!({
        "id": row.get::<String, _>("id"),
        "inspection_id": row.get::<String, _>("inspection_id"),
        "status": "succeeded",
        "result": row.get::<String, _>("result"),
        "action": row.get::<String, _>("action"),
        "source_workflow_id": row.get::<String, _>("source_workflow_id"),
        "target_workflow_id": row.get::<String, _>("target_workflow_id"),
        "applied_at": row.get::<Option<String>, _>("applied_at"),
    });
    if let Some(workflow) = workflow
        && let Ok((content_hash, graph_hash, _)) = document_hashes(workflow)
    {
        response["workflow"] = json!({
            "id": workflow.id,
            "version": workflow.version,
            "content_hash": content_hash,
            "graph_hash": graph_hash,
        });
    }
    response
}

pub async fn apply_import(
    State(state): State<AppState>,
    authenticated: Authenticated,
    headers: HeaderMap,
    Json(request): Json<ImportRequest>,
) -> Result<(StatusCode, Json<Value>), PackageError> {
    let idempotency_key = headers
        .get("Idempotency-Key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default();
    if Uuid::parse_str(idempotency_key).is_err() {
        return Err(PackageError::new(
            StatusCode::BAD_REQUEST,
            "WFPKG_IDEMPOTENCY_KEY_REQUIRED",
            "必须提供 UUID 幂等键",
        ));
    }
    let inspection_id = request.inspection_id.trim().to_owned();
    let action = request.resolution.action.trim().to_owned();
    let new_workflow_id = request.resolution.new_workflow_id.trim().to_owned();
    if action != "rename" && !new_workflow_id.is_empty() {
        return Err(PackageError::unprocessable(
            "WFPKG_INVALID_ACTION",
            "当前导入动作不接受新工作流 ID",
        ));
    }
    if !matches!(
        action.as_str(),
        "create" | "keep_existing" | "overwrite" | "rename"
    ) {
        return Err(PackageError::unprocessable(
            "WFPKG_INVALID_ACTION",
            "导入动作无效",
        ));
    }
    let request_hash = request_hash(&request);
    let actor = authenticated.0.user.id.clone();
    let mut transaction = state.db.pool().begin().await.map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_IMPORT_FAILED",
            "无法开始导入事务",
        )
    })?;
    let previous = sqlx::query(
        "SELECT * FROM workflow_package_imports WHERE actor_user_id = ? AND idempotency_key = ?",
    )
    .bind(&actor)
    .bind(idempotency_key)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_IMPORT_FAILED",
            "读取导入记录失败",
        )
    })?;
    if let Some(previous) = previous {
        if previous.get::<String, _>("request_hash") != request_hash {
            return Err(PackageError::conflict(
                "WFPKG_IDEMPOTENCY_KEY_REUSED",
                "幂等键已用于其他请求",
            ));
        }
        let resulting_id: String = previous.get("resulting_workflow_id");
        let workflow = if resulting_id.is_empty() {
            None
        } else {
            definition(&state, &resulting_id).await?
        };
        return Ok((
            StatusCode::OK,
            Json(json!({
                "import": import_response_from_row(&previous, workflow.as_ref())
            })),
        ));
    }
    let inspection =
        sqlx::query("SELECT * FROM workflow_package_inspections WHERE id = ? AND created_by = ?")
            .bind(&inspection_id)
            .bind(&actor)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|_| {
                PackageError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "WFPKG_IMPORT_FAILED",
                    "读取预检失败",
                )
            })?
            .ok_or_else(|| PackageError::conflict("WFPKG_INSPECTION_NOT_FOUND", "预检不存在"))?;
    let now = Utc::now();
    let expires_at = DateTime::parse_from_rfc3339(&inspection.get::<String, _>("expires_at"))
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let inspection_status: String = inspection.get("status");
    if expires_at <= now || inspection_status == "expired" {
        let _ =
            sqlx::query("UPDATE workflow_package_inspections SET status='expired' WHERE id = ?")
                .bind(&inspection_id)
                .execute(&mut *transaction)
                .await;
        let _ = transaction.commit().await;
        return Err(PackageError::conflict(
            "WFPKG_INSPECTION_EXPIRED",
            "预检已过期",
        ));
    }
    if inspection_status != "ready" {
        return Err(PackageError::conflict(
            "WFPKG_INSPECTION_CONSUMED",
            "预检已被使用",
        ));
    }
    let payload: WorkflowDocument = serde_json::from_str(
        &inspection.get::<String, _>("workflow_payload_json"),
    )
    .map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_IMPORT_FAILED",
            "预检内容损坏",
        )
    })?;
    let source_id: String = inspection.get("source_workflow_id");
    let conflict_state: String = inspection.get("local_conflict_state");
    let target_id = if action == "rename" {
        if !crate::workflows::valid_workflow_id(&new_workflow_id) {
            return Err(PackageError::unprocessable(
                "WFPKG_INVALID_RENAME_ID",
                "新工作流 ID 无效",
            ));
        }
        new_workflow_id
    } else {
        source_id.clone()
    };
    let source_current = definition(&state, &source_id).await?;
    if conflict_state == "none" {
        if source_current.is_some() {
            return Err(PackageError::conflict(
                "WFPKG_CONFLICT_CHANGED",
                "本地工作流已变化",
            ));
        }
    } else {
        let Some(current) = &source_current else {
            return Err(PackageError::conflict(
                "WFPKG_CONFLICT_CHANGED",
                "本地工作流已变化",
            ));
        };
        if current.id != inspection.get::<String, _>("local_workflow_id") || current.id != target_id
        {
            return Err(PackageError::conflict(
                "WFPKG_CONFLICT_CHANGED",
                "本地工作流已变化",
            ));
        }
        let (content, graph, _) = document_hashes(current)?;
        if content != inspection.get::<String, _>("local_content_hash")
            || graph != inspection.get::<String, _>("local_graph_hash")
        {
            return Err(PackageError::conflict(
                "WFPKG_CONFLICT_CHANGED",
                "本地工作流已变化",
            ));
        }
    }
    let target_current = if target_id == source_id {
        source_current
    } else {
        definition(&state, &target_id).await?
    };
    let result = match action.as_str() {
        "create" => {
            if conflict_state != "none" || target_current.is_some() {
                return Err(PackageError::conflict(
                    "WFPKG_ID_CONFLICT",
                    "目标工作流已存在",
                ));
            }
            "created"
        }
        "keep_existing" => {
            if conflict_state == "none" {
                return Err(PackageError::conflict(
                    "WFPKG_ID_CONFLICT",
                    "当前预检不允许保留本地",
                ));
            }
            if conflict_state == "identical" {
                "skipped_identical"
            } else {
                "kept_existing"
            }
        }
        "overwrite" => {
            if conflict_state != "id_conflict" {
                return Err(PackageError::conflict(
                    "WFPKG_ID_CONFLICT",
                    "当前预检不允许覆盖",
                ));
            }
            if !request.confirm_overwrite {
                return Err(PackageError::conflict(
                    "WFPKG_OVERWRITE_CONFIRMATION_REQUIRED",
                    "覆盖需要确认",
                ));
            }
            "overwritten"
        }
        "rename" => {
            if conflict_state != "id_conflict" || target_current.is_some() {
                return Err(PackageError::conflict(
                    "WFPKG_ID_CONFLICT",
                    "当前预检不允许另存",
                ));
            }
            "renamed"
        }
        _ => {
            return Err(PackageError::unprocessable(
                "WFPKG_INVALID_ACTION",
                "导入动作无效",
            ));
        }
    };
    let now_text = sqlite_time_now();
    if matches!(result, "created" | "renamed") {
        sqlx::query(
            "INSERT INTO workflow_definitions \
             (id, name, description, version, graph_json, enabled, created_at, updated_at) \
             VALUES (?, ?, ?, 1, ?, ?, ?, ?)",
        )
        .bind(&target_id)
        .bind(&payload.name)
        .bind(&payload.description)
        .bind(&payload.graph_json)
        .bind(i64::from(payload.enabled))
        .bind(&now_text)
        .bind(&now_text)
        .execute(&mut *transaction)
        .await
        .map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_IMPORT_FAILED",
                "写入工作流失败",
            )
        })?;
    } else if result == "overwritten" {
        sqlx::query(
            "UPDATE workflow_definitions SET name = ?, description = ?, version = version + 1, \
             graph_json = ?, enabled = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&payload.name)
        .bind(&payload.description)
        .bind(&payload.graph_json)
        .bind(i64::from(payload.enabled))
        .bind(&now_text)
        .bind(&target_id)
        .execute(&mut *transaction)
        .await
        .map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_IMPORT_FAILED",
                "覆盖工作流失败",
            )
        })?;
    }
    let import_id = format!("wpii_{}", Uuid::new_v4().simple());
    sqlx::query(
        r#"
        INSERT INTO workflow_package_imports
            (id, inspection_id, request_hash, idempotency_key, actor_user_id, action,
             source_workflow_id, target_workflow_id, resulting_workflow_id, result,
             created_at, applied_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&import_id)
    .bind(&inspection_id)
    .bind(&request_hash)
    .bind(idempotency_key)
    .bind(&actor)
    .bind(&action)
    .bind(&source_id)
    .bind(&target_id)
    .bind(&target_id)
    .bind(result)
    .bind(&now_text)
    .bind(&now_text)
    .execute(&mut *transaction)
    .await
    .map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_IMPORT_FAILED",
            "保存导入记录失败",
        )
    })?;
    sqlx::query(
        "UPDATE workflow_package_inspections SET status='consumed', consumed_at=? WHERE id=? AND status='ready'",
    )
    .bind(&now_text)
    .bind(&inspection_id)
    .execute(&mut *transaction)
    .await
    .map_err(|_| PackageError::new(StatusCode::INTERNAL_SERVER_ERROR, "WFPKG_IMPORT_FAILED", "更新预检状态失败"))?;
    transaction.commit().await.map_err(|_| {
        PackageError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WFPKG_IMPORT_FAILED",
            "提交导入事务失败",
        )
    })?;
    let workflow = definition(&state, &target_id).await?;
    let row = sqlx::query("SELECT * FROM workflow_package_imports WHERE id = ?")
        .bind(&import_id)
        .fetch_one(state.db.pool())
        .await
        .map_err(|_| {
            PackageError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WFPKG_IMPORT_FAILED",
                "读取导入结果失败",
            )
        })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "import": import_response_from_row(&row, workflow.as_ref())
        })),
    ))
}

pub async fn get_import(
    State(state): State<AppState>,
    authenticated: Authenticated,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, PackageError> {
    let row =
        sqlx::query("SELECT * FROM workflow_package_imports WHERE id = ? AND actor_user_id = ?")
            .bind(id.trim())
            .bind(&authenticated.0.user.id)
            .fetch_optional(state.db.pool())
            .await
            .map_err(|_| {
                PackageError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "WFPKG_IMPORT_FAILED",
                    "读取导入结果失败",
                )
            })?
            .ok_or_else(|| {
                PackageError::new(
                    StatusCode::NOT_FOUND,
                    "WFPKG_INSPECTION_NOT_FOUND",
                    "导入结果不存在",
                )
            })?;
    let resulting_id: String = row.get("resulting_workflow_id");
    let workflow = if resulting_id.is_empty() {
        None
    } else {
        definition(&state, &resulting_id).await?
    };
    Ok(Json(json!({
        "import": import_response_from_row(&row, workflow.as_ref())
    })))
}
