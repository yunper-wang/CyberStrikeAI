use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::HeaderValue;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::Response;
use chrono::{SecondsFormat, Utc};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tar::{Builder, EntryType, Header};
use tempfile::NamedTempFile;

use crate::server::{ApiError, AppState, Authenticated, ensure_permission as require};

const MAGIC: &[u8; 8] = b"CSAIBKP1";
const HEADER_BYTES: usize = 45;
const SALT_BYTES: usize = 16;
const NONCE_PREFIX_BYTES: usize = 8;
const DEFAULT_ARGON_TIME: u32 = 3;
const DEFAULT_ARGON_MEMORY_KIB: u32 = 64 * 1024;
const DEFAULT_ARGON_THREADS: u8 = 4;
const DEFAULT_CHUNK_BYTES: u32 = 64 * 1024;
const MIN_ARGON_TIME: u32 = 1;
const MAX_ARGON_TIME: u32 = 16;
const MIN_ARGON_MEMORY_KIB: u32 = 8 * 1024;
const MAX_ARGON_MEMORY_KIB: u32 = 512 * 1024;
const MIN_ARGON_THREADS: u8 = 1;
const MAX_ARGON_THREADS: u8 = 16;
const MIN_CHUNK_BYTES: u32 = 4 * 1024;
const MAX_CHUNK_BYTES: u32 = 4 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024 * 1024;
/// BE-020: inspect 暂存区总配额，超限删最旧，防反复上传填盘。
const MAX_STAGING_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FILE_ENTRIES: usize = 1_000_000;
pub const MIN_PASSPHRASE_LENGTH: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupEntry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupManifest {
    pub main_database: String,
    pub roots: BTreeMap<String, String>,
    pub secret_key_fingerprint: String,
    pub format: u32,
    pub version: String,
    pub created_at: String,
    pub entries: Vec<BackupEntry>,
    pub skipped: Vec<String>,
    pub external_secret_key: bool,
    pub secret_key_excluded: bool,
    pub encrypted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupRestoreReport {
    pub destination: String,
    pub restored_entries: usize,
    pub manifest: BackupManifest,
}

impl Default for BackupManifest {
    fn default() -> Self {
        Self {
            main_database: String::new(),
            roots: BTreeMap::new(),
            secret_key_fingerprint: String::new(),
            format: 0,
            version: String::new(),
            created_at: String::new(),
            entries: Vec::new(),
            skipped: Vec::new(),
            external_secret_key: false,
            secret_key_excluded: true,
            encrypted: true,
        }
    }
}

#[derive(Debug, Clone)]
struct BackupPlan {
    version: String,
    main_database: String,
    roots: BTreeMap<String, String>,
    config_path: Option<PathBuf>,
    config_fallback: Vec<u8>,
    extra_files: BTreeMap<String, PathBuf>,
    secret_key_paths: BTreeSet<PathBuf>,
    secret_key_fingerprint: String,
    external_secret_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BackupExportRequest {
    pub passphrase: String,
}

#[derive(Debug)]
struct EncryptedHeader {
    salt: [u8; SALT_BYTES],
    argon_time: u32,
    argon_memory_kib: u32,
    argon_threads: u8,
    chunk_bytes: u32,
    nonce_prefix: [u8; NONCE_PREFIX_BYTES],
}

pub async fn backup_status(
    State(state): State<AppState>,
    authenticated: Authenticated,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:read")?;
    let plan = build_plan(&state)?;
    Ok(Json(json!({
        "format": 1,
        "encrypted": true,
        "secret_key_excluded": true,
        "min_passphrase_length": MIN_PASSPHRASE_LENGTH,
        "roots": plan.roots,
        "external_secret_key": plan.external_secret_key,
        "restore_mode": "offline",
        "maintenance": false,
    })))
}

pub(crate) async fn export_backup(
    State(state): State<AppState>,
    authenticated: Authenticated,
    Json(request): Json<BackupExportRequest>,
) -> Result<Response, ApiError> {
    require(&authenticated.0, "config:write")?;
    validate_passphrase(&request.passphrase)?;
    let plan = build_plan(&state)?;
    let archived = create_encrypted_backup(&state, plan, &request.passphrase).await?;
    let filename = format!(
        "csai-backup-{}.csai-backup",
        Utc::now().format("%Y%m%d-%H%M%S")
    );
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
        .unwrap_or_else(|_| {
            HeaderValue::from_static("attachment; filename=\"backup.csai-backup\"")
        });
    let mut response = Response::new(Body::from(archived));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response
        .headers_mut()
        .insert(CONTENT_DISPOSITION, disposition);
    Ok(response)
}

pub(crate) async fn inspect_backup(
    State(state): State<AppState>,
    authenticated: Authenticated,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    require(&authenticated.0, "config:write")?;
    let staging_root = staging_root(&state)?;
    cleanup_staging(&staging_root);
    enforce_staging_quota(&staging_root, MAX_STAGING_BYTES);
    let mut passphrase = String::new();
    let mut uploaded: Option<NamedTempFile> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::BadRequest(format!("invalid multipart body: {error}")))?
    {
        match field.name().unwrap_or_default() {
            "passphrase" => {
                passphrase = field
                    .text()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?;
            }
            "file" => {
                let mut file = NamedTempFile::new_in(&staging_root)
                    .map_err(|error| ApiError::Internal(error.to_string()))?;
                let mut written = 0_u64;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|error| ApiError::BadRequest(error.to_string()))?
                {
                    written = written.saturating_add(chunk.len() as u64);
                    if written > MAX_ARCHIVE_BYTES {
                        return Err(ApiError::BadRequest("备份文件超过 50 GiB 上限".into()));
                    }
                    file.write_all(&chunk)
                        .map_err(|error| ApiError::Internal(error.to_string()))?;
                }
                uploaded = Some(file);
            }
            _ => {}
        }
    }
    let uploaded = uploaded
        .ok_or_else(|| ApiError::BadRequest("请选择已加密的 .csai-backup 备份文件".into()))?;
    if passphrase.trim().is_empty() {
        return Err(ApiError::BadRequest("请输入备份解密口令".into()));
    }
    let (_, staged_path) = uploaded
        .keep()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let validation = inspect_backup_file(&staged_path, &passphrase);
    let manifest = match validation {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = fs::remove_file(&staged_path);
            return Err(error);
        }
    };
    enforce_staging_quota(&staging_root, MAX_STAGING_BYTES);
    // BE-020: 响应中只回指纹前缀，不外露完整 SHA256 供离线猜测。
    let mut manifest = manifest;
    if manifest.secret_key_fingerprint.len() > 8 {
        manifest.secret_key_fingerprint =
            format!("{}…", &manifest.secret_key_fingerprint[..8]);
    }
    Ok(Json(json!({
        "manifest": manifest,
        "staged_path": staged_path.display().to_string(),
        "instructions": "备份内容与加密校验均通过。恢复前请停止 CyberStrikeAI，保留目标实例的 data 目录与主密钥，并按照备份清单离线恢复；恢复完成后不会自动启动任务。",
    })))
}

fn validate_passphrase(passphrase: &str) -> Result<(), ApiError> {
    if passphrase.trim().chars().count() < MIN_PASSPHRASE_LENGTH {
        return Err(ApiError::BadRequest(format!(
            "备份加密口令至少需要 {MIN_PASSPHRASE_LENGTH} 个非空字符"
        )));
    }
    Ok(())
}

fn build_plan(state: &AppState) -> Result<BackupPlan, ApiError> {
    let config_base = state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let document = state
        .config_document
        .read()
        .map_err(|_| ApiError::Internal("configuration lock poisoned".into()))?
        .clone();
    let runtime_path = |value: &str| {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        }
    };
    let database_raw = if state.config.database.path.trim().is_empty() {
        "data/conversations.db"
    } else {
        state.config.database.path.trim()
    };
    let database_path = runtime_path(database_raw);
    let data_root = database_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("data"))
        .to_path_buf();
    let main_database = format!(
        "data/{}",
        database_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("conversations.db")
    );
    let workspace_raw = if state.config.agent.workspace_root_dir.trim().is_empty() {
        "tmp/rust-agent-workspace"
    } else {
        state.config.agent.workspace_root_dir.trim()
    };
    let workspace_root = runtime_path(workspace_raw);
    let configured_sessions = state
        .config
        .agent_runtime
        .session_dir
        .as_deref()
        .filter(|value| !value.trim().is_empty());
    let sessions_root = runtime_path(configured_sessions.unwrap_or_else(|| {
        let current = Path::new("data/agent-sessions");
        let legacy = Path::new("data/pi-sessions");
        if !current.exists() && legacy.exists() {
            "data/pi-sessions"
        } else {
            "data/agent-sessions"
        }
    }));
    let reduction_root = document
        .get("multi_agent")
        .and_then(|value| value.get("runtime"))
        .and_then(|value| value.get("reduction_root_dir"))
        .and_then(serde_yaml::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|value| base_join(&config_base, value))
        .unwrap_or_else(|| {
            let path = PathBuf::from("tmp/reduction");
            if path.is_absolute() {
                path
            } else {
                config_base.join(path)
            }
        });
    let mut roots = BTreeMap::new();
    roots.insert("data".into(), data_root.display().to_string());
    roots.insert("sessions".into(), sessions_root.display().to_string());
    roots.insert("workspace".into(), workspace_root.display().to_string());
    roots.insert(
        "knowledge".into(),
        base_join(
            &config_base,
            yaml_string(&document, &["knowledge", "base_path"]).unwrap_or("knowledge_base"),
        )
        .display()
        .to_string(),
    );
    roots.insert(
        "skills".into(),
        base_join(
            &config_base,
            yaml_string(&document, &["skills_dir"]).unwrap_or("skills"),
        )
        .display()
        .to_string(),
    );
    roots.insert(
        "roles".into(),
        base_join(
            &config_base,
            yaml_string(&document, &["roles_dir"]).unwrap_or("roles"),
        )
        .display()
        .to_string(),
    );
    roots.insert(
        "agents".into(),
        base_join(
            &config_base,
            yaml_string(&document, &["agents_dir"]).unwrap_or("agents"),
        )
        .display()
        .to_string(),
    );
    roots.insert(
        "uploads".into(),
        config_base.join("chat_uploads").display().to_string(),
    );
    roots.insert("reduction".into(), reduction_root.display().to_string());
    roots.insert(
        "c2".into(),
        workspace_root.join("c2-payloads").display().to_string(),
    );
    if let Some(value) = document
        .get("multi_agent")
        .and_then(|value| value.get("runtime"))
        .and_then(|value| value.get("checkpoint_dir"))
        .and_then(serde_yaml::Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        roots.insert(
            "legacy_checkpoints".into(),
            base_join(&config_base, value).display().to_string(),
        );
    }
    let mut extra_files = BTreeMap::new();
    if let Some(value) = yaml_string(&document, &["database", "knowledge_db_path"]) {
        let path = runtime_path(value);
        if absolutize(&path) != absolutize(&database_path) {
            extra_files.insert("database/knowledge.db".into(), path);
        }
    }
    let mut secret_key_paths = BTreeSet::new();
    secret_key_paths.insert(base_join(&data_root, "secret.key"));
    secret_key_paths.insert(base_join(&workspace_root, "secrets.key"));
    let external_secret_key = std::env::var("CSAI_SECRET_KEY")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let fingerprint_source = if external_secret_key {
        std::env::var("CSAI_SECRET_KEY").ok()
    } else {
        fs::read_to_string(base_join(&data_root, "secret.key"))
            .ok()
            .or_else(|| fs::read_to_string(base_join(&workspace_root, "secrets.key")).ok())
    };
    let secret_key_fingerprint = fingerprint_source
        .map(|value| hex::encode(Sha256::digest(value.trim().as_bytes())))
        .unwrap_or_default();
    let config_path = state.config_path.clone();
    let config_fallback = serde_yaml::to_string(&state.config)
        .map_err(|error| ApiError::Internal(format!("failed to serialize configuration: {error}")))?
        .into_bytes();
    Ok(BackupPlan {
        version: state.config.version.clone(),
        main_database,
        roots,
        config_path,
        config_fallback,
        extra_files,
        secret_key_paths,
        secret_key_fingerprint,
        external_secret_key,
    })
}

fn yaml_string<'a>(document: &'a serde_yaml::Value, path: &[&str]) -> Option<&'a str> {
    let mut value = document;
    for key in path {
        value = value.get(*key)?;
    }
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn base_join(base: &Path, relative: &str) -> PathBuf {
    let path = PathBuf::from(relative);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

async fn create_encrypted_backup(
    state: &AppState,
    plan: BackupPlan,
    passphrase: &str,
) -> Result<Vec<u8>, ApiError> {
    let temporary = tempfile::tempdir()
        .map_err(|error| ApiError::Internal(format!("failed to prepare backup: {error}")))?;
    let (sources, skipped) = collect_sources(&plan, temporary.path())?;
    let mut prepared = BTreeMap::new();
    for (index, (archive_name, source)) in sources.into_iter().enumerate() {
        if is_sqlite_file(&source)? {
            let snapshot = temporary.path().join(format!("snapshot-{index}.db"));
            snapshot_sqlite(state, &source, &snapshot).await?;
            prepared.insert(archive_name, snapshot);
        } else {
            prepared.insert(archive_name, source);
        }
    }
    let passphrase = passphrase.to_owned();
    let temporary_root = temporary.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        archive_and_encrypt(prepared, skipped, plan, &temporary_root, &passphrase)
    })
    .await
    .map_err(|error| ApiError::Internal(format!("backup task failed: {error}")))?
}

fn collect_sources(
    plan: &BackupPlan,
    temporary_root: &Path,
) -> Result<(BTreeMap<String, PathBuf>, Vec<String>), ApiError> {
    let mut sources = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut seen = BTreeSet::new();
    let mut entries = 0_usize;
    let config_name = "configuration/config.yaml".to_owned();
    if let Some(path) = plan.config_path.as_deref().filter(|path| path.is_file()) {
        sources.insert(config_name.clone(), path.to_path_buf());
        seen.insert(file_identity(path));
        entries += 1;
    } else {
        let fallback = temporary_root.join("config-fallback.yaml");
        fs::write(&fallback, &plan.config_fallback)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        sources.insert(config_name, fallback);
        entries += 1;
    }
    for (archive_name, path) in &plan.extra_files {
        if !path.is_file() || sources.contains_key(archive_name) {
            continue;
        }
        if seen.insert(file_identity(path)) {
            sources.insert(archive_name.clone(), path.clone());
            entries += 1;
        }
    }
    for (root_name, root_value) in &plan.roots {
        let root = PathBuf::from(root_value);
        if !root.exists() {
            continue;
        }
        if !root.is_dir() {
            skipped.push(root_name.clone());
            continue;
        }
        let mut pending = vec![root.clone()];
        while let Some(directory) = pending.pop() {
            let mut children = fs::read_dir(&directory)
                .map_err(|error| {
                    ApiError::Internal(format!(
                        "failed to read backup root {}: {error}",
                        directory.display()
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| ApiError::Internal(error.to_string()))?;
            children.sort_by_key(|entry| entry.file_name());
            for child in children.into_iter().rev() {
                let path = child.path();
                let metadata = match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(_) => continue,
                };
                if metadata.file_type().is_symlink() {
                    skipped.push(display_archive_name(root_name, &root, &path));
                    continue;
                }
                let name = child.file_name();
                let name_text = name.to_string_lossy();
                if metadata.is_dir() {
                    if matches!(name_text.as_ref(), ".git" | "node_modules" | ".backups")
                        || name_text.starts_with(".restore-")
                    {
                        skipped.push(display_archive_name(root_name, &root, &path));
                    } else {
                        pending.push(path);
                    }
                    continue;
                }
                if !metadata.is_file() || is_excluded_file(&path, &name_text, plan) {
                    skipped.push(display_archive_name(root_name, &root, &path));
                    continue;
                }
                let relative = path.strip_prefix(&root).map_err(|_| {
                    ApiError::Internal("backup path escaped its configured root".into())
                })?;
                let relative = slash_path(relative).ok_or_else(|| {
                    ApiError::Internal("backup path contains invalid UTF-8".into())
                })?;
                let archive_name = format!("{root_name}/{relative}");
                if !seen.insert(file_identity(&path)) {
                    continue;
                }
                entries += 1;
                if entries > MAX_FILE_ENTRIES {
                    return Err(ApiError::Internal("备份文件数量过多".into()));
                }
                sources.insert(archive_name, path);
            }
        }
    }
    skipped.sort();
    skipped.dedup();
    Ok((sources, skipped))
}

fn display_archive_name(root_name: &str, root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .and_then(slash_path)
        .map(|relative| format!("{root_name}/{relative}"))
        .unwrap_or_else(|| root_name.to_owned())
}

fn slash_path(path: &Path) -> Option<String> {
    let values = path
        .components()
        .map(|component| match component {
            std::path::Component::Normal(value) => value.to_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(values.join("/"))
}

fn file_identity(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| absolutize(path))
}

fn is_excluded_file(path: &Path, file_name: &str, plan: &BackupPlan) -> bool {
    let identity = absolutize(path);
    plan.secret_key_paths
        .iter()
        .any(|secret| *secret == identity)
        || file_name.ends_with("-wal")
        || file_name.ends_with("-shm")
        || file_name == ".instance.lock"
}

fn is_sqlite_file(path: &Path) -> Result<bool, ApiError> {
    let mut file = File::open(path).map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut header = [0_u8; 16];
    let read = file
        .read(&mut header)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(read == header.len() && &header == b"SQLite format 3\0")
}

async fn snapshot_sqlite(
    state: &AppState,
    source: &Path,
    destination: &Path,
) -> Result<(), ApiError> {
    let destination_text = destination
        .to_str()
        .ok_or_else(|| ApiError::Internal("backup snapshot path is not UTF-8".into()))?
        .to_owned();
    if absolutize(source) == absolutize(Path::new(&state.config.database.path)) {
        sqlx::query("VACUUM INTO ?")
            .bind(destination_text)
            .execute(state.db.pool())
            .await?;
        return Ok(());
    }
    let options = SqliteConnectOptions::new()
        .filename(source)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let result = sqlx::query("VACUUM INTO ?")
        .bind(destination_text)
        .execute(&pool)
        .await;
    pool.close().await;
    result.map(|_| ()).map_err(ApiError::from)
}

fn archive_and_encrypt(
    sources: BTreeMap<String, PathBuf>,
    skipped: Vec<String>,
    plan: BackupPlan,
    temporary_root: &Path,
    passphrase: &str,
) -> Result<Vec<u8>, ApiError> {
    let archive_path = temporary_root.join("archive.tar.gz");
    let archive_file =
        File::create(&archive_path).map_err(|error| ApiError::Internal(error.to_string()))?;
    let encoder = GzEncoder::new(BufWriter::new(archive_file), Compression::default());
    let mut builder = Builder::new(encoder);
    let mut manifest = BackupManifest {
        main_database: plan.main_database.clone(),
        roots: plan.roots.clone(),
        secret_key_fingerprint: plan.secret_key_fingerprint.clone(),
        format: 1,
        version: plan.version.clone(),
        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true),
        entries: Vec::new(),
        skipped: skipped.clone(),
        external_secret_key: plan.external_secret_key,
        secret_key_excluded: true,
        encrypted: true,
    };
    let mut archived_bytes = 0_u64;
    for (name, source) in sources {
        let metadata =
            fs::metadata(&source).map_err(|error| ApiError::Internal(error.to_string()))?;
        if !metadata.is_file() || metadata.len() > MAX_ARCHIVE_BYTES {
            return Err(ApiError::Internal(format!(
                "backup entry is not a regular file: {name}"
            )));
        }
        archived_bytes = archived_bytes.saturating_add(metadata.len());
        if archived_bytes > MAX_ARCHIVE_BYTES {
            return Err(ApiError::Internal("备份解压后超过 50 GiB".into()));
        }
        let digest = hash_file(&source)?;
        let mut file =
            File::open(&source).map_err(|error| ApiError::Internal(error.to_string()))?;
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o600);
        header.set_size(metadata.len());
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        header.set_mtime(modified);
        header.set_path(&name).map_err(|error| {
            ApiError::Internal(format!("invalid backup archive path {name}: {error}"))
        })?;
        header.set_cksum();
        builder
            .append_data(&mut header, &name, &mut file)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        manifest.entries.push(BackupEntry {
            name,
            size: metadata.len(),
            sha256: digest,
        });
        if manifest.entries.len() > MAX_FILE_ENTRIES {
            return Err(ApiError::Internal("备份文件数量过多".into()));
        }
    }
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|error| ApiError::Internal(error.to_string()))?;
    if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ApiError::Internal("备份清单超过 32 MiB".into()));
    }
    let mut manifest_header = Header::new_gnu();
    manifest_header.set_entry_type(EntryType::Regular);
    manifest_header.set_mode(0o600);
    manifest_header.set_size(manifest_bytes.len() as u64);
    manifest_header.set_mtime(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
    );
    manifest_header
        .set_path("manifest.json")
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    manifest_header.set_cksum();
    builder
        .append_data(
            &mut manifest_header,
            "manifest.json",
            manifest_bytes.as_slice(),
        )
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let encoder = builder
        .into_inner()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut writer = encoder
        .finish()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    writer
        .flush()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    drop(writer);
    let archive =
        File::open(&archive_path).map_err(|error| ApiError::Internal(error.to_string()))?;
    encrypt_reader(BufReader::new(archive), passphrase)
}

fn hash_file(path: &Path) -> Result<String, ApiError> {
    let mut file = File::open(path).map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn derive_key(passphrase: &str, header: &EncryptedHeader) -> Result<[u8; 32], ApiError> {
    let params = Params::new(
        header.argon_memory_kib,
        header.argon_time,
        header.argon_threads.into(),
        Some(32),
    )
    .map_err(|_| ApiError::BadRequest("加密备份头参数无效".into()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0_u8; 32];
    argon
        .hash_password_into(passphrase.as_bytes(), &header.salt, &mut key)
        .map_err(|_| ApiError::Internal("failed to derive backup key".into()))?;
    Ok(key)
}

impl EncryptedHeader {
    fn random() -> Result<Self, ApiError> {
        let mut salt = [0_u8; SALT_BYTES];
        let mut nonce_prefix = [0_u8; NONCE_PREFIX_BYTES];
        OsRng
            .try_fill_bytes(&mut salt)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        OsRng
            .try_fill_bytes(&mut nonce_prefix)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        Ok(Self {
            salt,
            argon_time: DEFAULT_ARGON_TIME,
            argon_memory_kib: DEFAULT_ARGON_MEMORY_KIB,
            argon_threads: DEFAULT_ARGON_THREADS,
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            nonce_prefix,
        })
    }

    fn marshal(&self) -> Vec<u8> {
        let mut output = Vec::with_capacity(HEADER_BYTES);
        output.extend_from_slice(MAGIC);
        output.extend_from_slice(&self.salt);
        output.extend_from_slice(&self.argon_time.to_be_bytes());
        output.extend_from_slice(&self.argon_memory_kib.to_be_bytes());
        output.push(self.argon_threads);
        output.extend_from_slice(&self.chunk_bytes.to_be_bytes());
        output.extend_from_slice(&self.nonce_prefix);
        output
    }

    fn parse(bytes: &[u8]) -> Result<Self, ApiError> {
        if bytes.len() != HEADER_BYTES || &bytes[..MAGIC.len()] != MAGIC {
            return Err(ApiError::BadRequest("不是有效的加密备份归档".into()));
        }
        let mut salt = [0_u8; SALT_BYTES];
        salt.copy_from_slice(&bytes[8..24]);
        let argon_time = u32::from_be_bytes(bytes[24..28].try_into().unwrap_or_default());
        let argon_memory_kib = u32::from_be_bytes(bytes[28..32].try_into().unwrap_or_default());
        let argon_threads = bytes[32];
        let chunk_bytes = u32::from_be_bytes(bytes[33..37].try_into().unwrap_or_default());
        let mut nonce_prefix = [0_u8; NONCE_PREFIX_BYTES];
        nonce_prefix.copy_from_slice(&bytes[37..45]);
        if !(MIN_ARGON_TIME..=MAX_ARGON_TIME).contains(&argon_time)
            || !(MIN_ARGON_MEMORY_KIB..=MAX_ARGON_MEMORY_KIB).contains(&argon_memory_kib)
            || !(MIN_ARGON_THREADS..=MAX_ARGON_THREADS).contains(&argon_threads)
            || !(MIN_CHUNK_BYTES..=MAX_CHUNK_BYTES).contains(&chunk_bytes)
        {
            return Err(ApiError::BadRequest("加密备份头参数无效".into()));
        }
        Ok(Self {
            salt,
            argon_time,
            argon_memory_kib,
            argon_threads,
            chunk_bytes,
            nonce_prefix,
        })
    }
}

fn chunk_nonce(prefix: &[u8; NONCE_PREFIX_BYTES], sequence: u32) -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce[..NONCE_PREFIX_BYTES].copy_from_slice(prefix);
    nonce[NONCE_PREFIX_BYTES..].copy_from_slice(&sequence.to_be_bytes());
    nonce
}

fn chunk_aad(header_bytes: &[u8], sequence: u32, final_chunk: bool) -> Vec<u8> {
    let mut aad = Vec::with_capacity(header_bytes.len() + 5);
    aad.extend_from_slice(header_bytes);
    aad.extend_from_slice(&sequence.to_be_bytes());
    aad.push(u8::from(final_chunk));
    aad
}

fn encrypt_reader<R: Read>(reader: R, passphrase: &str) -> Result<Vec<u8>, ApiError> {
    validate_passphrase(passphrase)?;
    let header = EncryptedHeader::random()?;
    let header_bytes = header.marshal();
    let key = derive_key(passphrase, &header)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("failed to initialize backup cipher".into()))?;
    let mut output = Vec::with_capacity(header_bytes.len() + 1024);
    output.extend_from_slice(&header_bytes);
    let mut reader = BufReader::new(reader);
    let chunk_size = header.chunk_bytes as usize;
    let mut sequence = 0_u32;
    loop {
        let mut chunk = vec![0_u8; chunk_size];
        let mut filled = 0;
        while filled < chunk_size {
            let read = reader
                .read(&mut chunk[filled..])
                .map_err(|error| ApiError::Internal(error.to_string()))?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        let has_more = filled == chunk_size
            && !reader
                .fill_buf()
                .map_err(|error| ApiError::Internal(error.to_string()))?
                .is_empty();
        let final_chunk = filled == 0 || (filled < chunk_size) || !has_more;
        let nonce = chunk_nonce(&header.nonce_prefix, sequence);
        let aad = chunk_aad(&header_bytes, sequence, final_chunk);
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &chunk[..filled],
                    aad: &aad,
                },
            )
            .map_err(|_| ApiError::Internal("failed to encrypt backup".into()))?;
        let length = u32::try_from(sealed.len())
            .map_err(|_| ApiError::Internal("encrypted backup chunk is too large".into()))?;
        output.extend_from_slice(&length.to_be_bytes());
        output.push(u8::from(final_chunk));
        output.extend_from_slice(&sealed);
        if final_chunk {
            break;
        }
        sequence = sequence.checked_add(1).ok_or_else(|| {
            ApiError::Internal("encrypted backup exceeds maximum chunk count".into())
        })?;
    }
    Ok(output)
}

fn decrypt_file(input_path: &Path, output_path: &Path, passphrase: &str) -> Result<(), ApiError> {
    let input = File::open(input_path).map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let mut reader = BufReader::new(input);
    let mut header_bytes = [0_u8; HEADER_BYTES];
    reader
        .read_exact(&mut header_bytes)
        .map_err(|_| ApiError::BadRequest("无法读取加密备份头（归档为空或已损坏）".into()))?;
    let header = EncryptedHeader::parse(&header_bytes)?;
    let key = derive_key(passphrase, &header)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("failed to initialize backup cipher".into()))?;
    let output =
        File::create(output_path).map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut writer = BufWriter::new(output);
    let mut sequence = 0_u32;
    let max_ciphertext = header.chunk_bytes as usize + 16;
    let mut total = 0_u64;
    loop {
        let mut frame = [0_u8; 5];
        reader
            .read_exact(&mut frame)
            .map_err(|_| ApiError::BadRequest("加密备份不完整或已被截断".into()))?;
        let length = u32::from_be_bytes(frame[..4].try_into().unwrap_or_default()) as usize;
        let final_flag = frame[4];
        if final_flag > 1 {
            return Err(ApiError::BadRequest("加密备份块标记无效".into()));
        }
        if length < 16 || length > max_ciphertext {
            return Err(ApiError::BadRequest("加密备份块长度无效".into()));
        }
        let mut ciphertext = vec![0_u8; length];
        reader
            .read_exact(&mut ciphertext)
            .map_err(|_| ApiError::BadRequest("加密备份不完整或已被截断".into()))?;
        let nonce = chunk_nonce(&header.nonce_prefix, sequence);
        let aad = chunk_aad(&header_bytes, sequence, final_flag == 1);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| {
                if sequence == 0 {
                    ApiError::BadRequest("备份口令错误或归档已损坏".into())
                } else {
                    ApiError::BadRequest("加密备份校验失败（内容可能已被篡改）".into())
                }
            })?;
        total = total.saturating_add(plaintext.len() as u64);
        if total > MAX_ARCHIVE_BYTES {
            return Err(ApiError::BadRequest("备份解压后超过 50 GiB".into()));
        }
        writer
            .write_all(&plaintext)
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        if final_flag == 1 {
            let mut extra = [0_u8; 1];
            if reader
                .read(&mut extra)
                .map_err(|error| ApiError::Internal(error.to_string()))?
                > 0
            {
                return Err(ApiError::BadRequest("加密备份末尾包含多余数据".into()));
            }
            break;
        }
        sequence = sequence
            .checked_add(1)
            .ok_or_else(|| ApiError::BadRequest("加密备份块序号溢出".into()))?;
    }
    writer
        .flush()
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(())
}

fn inspect_backup_file(path: &Path, passphrase: &str) -> Result<BackupManifest, ApiError> {
    let mut head = [0_u8; MAGIC.len()];
    let mut file = File::open(path).map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let read = file
        .read(&mut head)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if read != head.len() || &head != MAGIC {
        return Err(ApiError::BadRequest(
            "仅支持通过控制台检验已加密的 .csai-backup 备份文件（旧版明文 tar.gz 请直接在命令行离线恢复）".into(),
        ));
    }
    let temporary = tempfile::tempdir().map_err(|error| ApiError::Internal(error.to_string()))?;
    let archive = temporary.path().join("archive.tar.gz");
    decrypt_file(path, &archive, passphrase)?;
    inspect_archive(&archive)
}

pub fn restore_backup_file(
    encrypted_path: &Path,
    passphrase: &str,
    destination: &Path,
) -> Result<BackupRestoreReport, ApiError> {
    let mut head = [0_u8; MAGIC.len()];
    let mut file = File::open(encrypted_path)
        .map_err(|error| ApiError::BadRequest(format!("无法打开备份文件: {error}")))?;
    let read = file
        .read(&mut head)
        .map_err(|error| ApiError::BadRequest(format!("无法读取备份头: {error}")))?;
    if read != head.len() || &head != MAGIC {
        return Err(ApiError::BadRequest(
            "恢复仅支持已加密的 .csai-backup 文件".into(),
        ));
    }

    if destination.as_os_str().is_empty() {
        return Err(ApiError::BadRequest("恢复目标不能为空".into()));
    }
    let destination_existed = validate_restore_destination(destination)?;
    let temporary = tempfile::tempdir().map_err(|error| {
        ApiError::Internal(format!("failed to create restore staging dir: {error}"))
    })?;
    let archive_path = temporary.path().join("archive.tar.gz");
    decrypt_file(encrypted_path, &archive_path, passphrase)?;
    let manifest = inspect_archive(&archive_path)?;
    let expected = manifest
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| ApiError::BadRequest(format!("无法创建恢复目录父级: {error}")))?;
    let staging = tempfile::Builder::new()
        .prefix(".csai-restore-")
        .tempdir_in(parent)
        .map_err(|error| {
            ApiError::Internal(format!(
                "failed to create restore staging directory: {error}"
            ))
        })?;
    let staging_path = staging.path().to_path_buf();

    let archive_file =
        File::open(&archive_path).map_err(|error| ApiError::Internal(error.to_string()))?;
    let decoder = GzDecoder::new(BufReader::new(archive_file));
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| ApiError::BadRequest(format!("备份归档无法读取: {error}")))?;
    let mut restored_entries = 0_usize;
    for entry in entries {
        let mut entry =
            entry.map_err(|error| ApiError::BadRequest(format!("备份归档损坏: {error}")))?;
        if !entry.header().entry_type().is_file() {
            return Err(ApiError::BadRequest("备份含不允许的路径或文件类型".into()));
        }
        let raw_path = entry
            .path()
            .map_err(|_| ApiError::BadRequest("备份含不允许的路径或文件类型".into()))?
            .to_path_buf();
        let name = validate_archive_name(&raw_path)?;
        if name == "manifest.json" {
            continue;
        }
        let expected_entry = expected
            .get(name.as_str())
            .ok_or_else(|| ApiError::BadRequest("备份包含清单外条目".into()))?;
        let target = staging_path.join(&name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                ApiError::Internal(format!("failed to create {}: {error}", parent.display()))
            })?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| {
                ApiError::BadRequest(format!("无法写入恢复目标 {}: {error}", target.display()))
            })?;
        let (size, digest) = copy_entry_with_digest(&mut entry, &mut output, expected_entry.size)
            .map_err(|error| {
            ApiError::BadRequest(format!("恢复条目 {} 校验失败: {error}", target.display()))
        })?;
        output.sync_all().map_err(|error| {
            ApiError::Internal(format!("failed to sync {}: {error}", target.display()))
        })?;
        if size != expected_entry.size || digest != expected_entry.sha256 {
            return Err(ApiError::BadRequest(format!("恢复条目摘要不匹配: {name}")));
        }
        restored_entries += 1;
    }
    if restored_entries != manifest.entries.len() {
        return Err(ApiError::BadRequest("恢复条目数量与清单不匹配".into()));
    }
    let manifest_path = staging_path.join("manifest.json");
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let mut manifest_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&manifest_path)
        .map_err(|error| {
            ApiError::Internal(format!(
                "failed to write {}: {error}",
                manifest_path.display()
            ))
        })?;
    manifest_file
        .write_all(&manifest_bytes)
        .and_then(|_| manifest_file.sync_all())
        .map_err(|error| {
            ApiError::Internal(format!(
                "failed to write {}: {error}",
                manifest_path.display()
            ))
        })?;

    let staging_path = staging.keep();
    if let Err(error) = publish_restore(&staging_path, destination, destination_existed) {
        let _ = fs::remove_dir_all(&staging_path);
        return Err(error);
    }
    Ok(BackupRestoreReport {
        destination: destination.display().to_string(),
        restored_entries,
        manifest,
    })
}

fn validate_restore_destination(destination: &Path) -> Result<bool, ApiError> {
    match fs::symlink_metadata(destination) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(ApiError::BadRequest(
                    "恢复目标必须是空目录，且不能是符号链接".into(),
                ));
            }
            let mut entries = fs::read_dir(destination)
                .map_err(|error| ApiError::BadRequest(format!("无法读取恢复目标: {error}")))?;
            if entries.next().is_some() {
                return Err(ApiError::BadRequest(
                    "恢复目标目录必须为空，避免覆盖现有数据".into(),
                ));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ApiError::BadRequest(format!("无法检查恢复目录: {error}"))),
    }
}

fn publish_restore(
    staging: &Path,
    destination: &Path,
    destination_existed: bool,
) -> Result<(), ApiError> {
    if destination_existed {
        fs::remove_dir(destination).map_err(|error| {
            ApiError::Internal(format!(
                "failed to replace empty restore destination: {error}"
            ))
        })?;
    }
    if let Err(error) = fs::rename(staging, destination) {
        if destination_existed && !destination.exists() {
            let _ = fs::create_dir(destination);
        }
        return Err(ApiError::Internal(format!(
            "failed to publish restored directory: {error}"
        )));
    }
    Ok(())
}

fn copy_entry_with_digest(
    reader: &mut impl Read,
    writer: &mut impl Write,
    expected_size: u64,
) -> std::io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > expected_size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "entry exceeds manifest size",
            ));
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read])?;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn inspect_archive(path: &Path) -> Result<BackupManifest, ApiError> {
    let file = File::open(path).map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let decoder = GzDecoder::new(BufReader::new(file));
    let mut archive = tar::Archive::new(decoder);
    let mut manifest: Option<BackupManifest> = None;
    let mut actual = BTreeMap::new();
    let mut total = 0_u64;
    let entries = archive
        .entries()
        .map_err(|error| ApiError::BadRequest(format!("备份归档无法读取: {error}")))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|error| ApiError::BadRequest(format!("备份归档损坏: {error}")))?;
        if !entry.header().entry_type().is_file() {
            return Err(ApiError::BadRequest("备份含不允许的路径或文件类型".into()));
        }
        let raw_path = entry
            .path()
            .map_err(|_| ApiError::BadRequest("备份含不允许的路径或文件类型".into()))?
            .to_path_buf();
        let name = validate_archive_name(&raw_path)?;
        let size = entry.size();
        if size > MAX_ARCHIVE_BYTES {
            return Err(ApiError::BadRequest("备份条目不完整".into()));
        }
        total = total.saturating_add(size);
        if total > MAX_ARCHIVE_BYTES {
            return Err(ApiError::BadRequest("备份解压后超过 50 GiB".into()));
        }
        if name == "manifest.json" {
            if manifest.is_some() {
                return Err(ApiError::BadRequest("备份包含重复 manifest.json".into()));
            }
            if size > MAX_MANIFEST_BYTES {
                return Err(ApiError::BadRequest("manifest too large".into()));
            }
            let mut data = Vec::with_capacity(size as usize);
            entry
                .read_to_end(&mut data)
                .map_err(|error| ApiError::BadRequest(format!("备份清单损坏: {error}")))?;
            manifest = Some(
                serde_json::from_slice(&data)
                    .map_err(|error| ApiError::BadRequest(format!("备份清单格式无效: {error}")))?,
            );
            continue;
        }
        if actual.len() >= MAX_FILE_ENTRIES {
            return Err(ApiError::BadRequest("备份文件数量过多".into()));
        }
        if actual.contains_key(&name) {
            return Err(ApiError::BadRequest("备份包含重复条目".into()));
        }
        let digest = hash_reader(&mut entry)?;
        actual.insert(
            name.clone(),
            BackupEntry {
                name,
                size,
                sha256: digest,
            },
        );
    }
    let manifest = manifest.ok_or_else(|| ApiError::BadRequest("备份缺少 manifest.json".into()))?;
    if manifest.format != 1
        || manifest.roots.get("data").is_none_or(String::is_empty)
        || manifest.main_database.is_empty()
        || manifest.entries.len() != actual.len()
    {
        return Err(ApiError::BadRequest("备份清单不匹配".into()));
    }
    if !actual.contains_key(&manifest.main_database) {
        return Err(ApiError::BadRequest("备份缺少主数据库条目".into()));
    }
    let mut seen_manifest = BTreeSet::new();
    for entry in &manifest.entries {
        if !seen_manifest.insert(&entry.name) {
            return Err(ApiError::BadRequest("备份清单包含重复条目".into()));
        }
        if actual.get(&entry.name) != Some(entry) {
            return Err(ApiError::BadRequest("备份内容校验失败".into()));
        }
    }
    Ok(manifest)
}

fn validate_archive_name(path: &Path) -> Result<String, ApiError> {
    let Some(name) = path.to_str() else {
        return Err(ApiError::BadRequest("备份含不允许的路径或文件类型".into()));
    };
    if name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ApiError::BadRequest("备份含不允许的路径或文件类型".into()));
    }
    if name
        .rsplit('/')
        .next()
        .is_some_and(|part| matches!(part, "secret.key" | "secrets.key"))
    {
        return Err(ApiError::BadRequest("备份不允许包含明文 secret.key".into()));
    }
    Ok(name.to_owned())
}

fn hash_reader<R: Read>(reader: &mut R) -> Result<String, ApiError> {
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| ApiError::BadRequest(format!("备份条目不完整: {error}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn staging_root(state: &AppState) -> Result<PathBuf, ApiError> {
    let root = state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(".backups");
    fs::create_dir_all(&root).map_err(|error| ApiError::Internal(error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
            .map_err(|error| ApiError::Internal(error.to_string()))?;
    }
    Ok(root)
}

fn enforce_staging_quota(root: &Path, quota: u64) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            Some((
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                metadata.len(),
                entry.path(),
            ))
        })
        .collect();
    files.sort_by_key(|(modified, _, _)| *modified);
    let mut total: u64 = files.iter().map(|(_, size, _)| *size).sum();
    let keep_newest = files.last().map(|(_, _, path)| path.clone());
    for (_, size, path) in files {
        if total <= quota || Some(&path) == keep_newest.as_ref() {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn cleanup_staging(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let Some(cutoff) = SystemTime::now().checked_sub(Duration::from_secs(24 * 60 * 60)) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata
            .modified()
            .ok()
            .is_some_and(|modified| modified < cutoff)
        {
            let path = entry.path();
            if metadata.is_dir() {
                let _ = fs::remove_dir_all(path);
            } else {
                let _ = fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn encryption_round_trips_across_multiple_chunks() {
        let mut plaintext = Vec::new();
        for index in 0..(DEFAULT_CHUNK_BYTES as usize * 2 + 137) {
            plaintext.push((index % 251) as u8);
        }
        let encrypted = encrypt_reader(Cursor::new(&plaintext), "backup-passphrase").unwrap();
        assert_eq!(&encrypted[..MAGIC.len()], MAGIC);
        let temporary = tempfile::tempdir().unwrap();
        let encrypted_path = temporary.path().join("backup.csai-backup");
        let decrypted_path = temporary.path().join("archive.tar.gz");
        fs::write(&encrypted_path, encrypted).unwrap();
        decrypt_file(&encrypted_path, &decrypted_path, "backup-passphrase").unwrap();
        assert_eq!(fs::read(decrypted_path).unwrap(), plaintext);
    }

    #[test]
    fn wrong_passphrase_is_rejected() {
        let encrypted =
            encrypt_reader(Cursor::new(b"secret archive"), "backup-passphrase").unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let encrypted_path = temporary.path().join("backup.csai-backup");
        let decrypted_path = temporary.path().join("archive.tar.gz");
        fs::write(&encrypted_path, encrypted).unwrap();
        let error = decrypt_file(&encrypted_path, &decrypted_path, "wrong-passphrase").unwrap_err();
        assert!(error.to_string().contains("口令错误"));
    }

    #[test]
    fn archive_paths_are_strictly_validated() {
        for invalid in ["../escape", "/absolute", "a/./b", "a//b", "a\\b"] {
            assert!(validate_archive_name(Path::new(invalid)).is_err());
        }
        assert!(validate_archive_name(Path::new("data/secret.key")).is_err());
        assert!(validate_archive_name(Path::new("workspace/secrets.key")).is_err());
        assert_eq!(
            validate_archive_name(Path::new("data/conversations.db")).unwrap(),
            "data/conversations.db"
        );
    }

    #[test]
    fn encrypted_archive_with_secret_key_is_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let archive_path = temporary.path().join("archive.tar.gz");
        let output = File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(BufWriter::new(output), Compression::default());
        let mut builder = Builder::new(encoder);
        let mut header = Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o600);
        header.set_cksum();
        builder
            .append_data(&mut header, "data/secret.key", &b"key"[..])
            .unwrap();
        let encoder = builder.into_inner().unwrap();
        let mut writer = encoder.finish().unwrap();
        writer.flush().unwrap();
        let encrypted =
            encrypt_reader(File::open(&archive_path).unwrap(), "backup-passphrase").unwrap();
        let encrypted_path = temporary.path().join("backup.csai-backup");
        fs::write(&encrypted_path, encrypted).unwrap();
        let error = inspect_backup_file(&encrypted_path, "backup-passphrase").unwrap_err();
        assert!(error.to_string().contains("secret.key"));
    }

    fn write_test_archive(path: &Path, files: &[(&str, &[u8])]) {
        let output = File::create(path).unwrap();
        let encoder = GzEncoder::new(BufWriter::new(output), Compression::default());
        let mut builder = Builder::new(encoder);
        for (name, bytes) in files {
            let mut header = Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            builder.append_data(&mut header, *name, *bytes).unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        let mut writer = encoder.finish().unwrap();
        writer.flush().unwrap();
    }

    #[test]
    fn duplicate_manifest_is_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        let archive_path = temporary.path().join("archive.tar.gz");
        let manifest = serde_json::to_vec(&BackupManifest {
            format: 1,
            version: "test".into(),
            main_database: "data/conversations.db".into(),
            roots: BTreeMap::from([("data".into(), "data".into())]),
            ..Default::default()
        })
        .unwrap();
        write_test_archive(
            &archive_path,
            &[
                ("manifest.json", manifest.as_slice()),
                ("manifest.json", manifest.as_slice()),
            ],
        );
        let error = inspect_archive(&archive_path).unwrap_err();
        assert!(error.to_string().contains("重复 manifest.json"));
    }

    #[test]
    fn restore_rejects_mismatched_content_without_touching_an_empty_destination() {
        let temporary = tempfile::tempdir().unwrap();
        let archive_path = temporary.path().join("archive.tar.gz");
        let data = b"database";
        let manifest = BackupManifest {
            format: 1,
            version: "test".into(),
            main_database: "data/conversations.db".into(),
            roots: BTreeMap::from([("data".into(), "data".into())]),
            entries: vec![BackupEntry {
                name: "data/conversations.db".into(),
                size: data.len() as u64,
                sha256: "0".repeat(64),
            }],
            ..Default::default()
        };
        let manifest = serde_json::to_vec(&manifest).unwrap();
        write_test_archive(
            &archive_path,
            &[
                ("manifest.json", manifest.as_slice()),
                ("data/conversations.db", data.as_slice()),
            ],
        );
        let encrypted =
            encrypt_reader(File::open(&archive_path).unwrap(), "backup-passphrase").unwrap();
        let backup_path = temporary.path().join("backup.csai-backup");
        fs::write(&backup_path, encrypted).unwrap();
        let destination = temporary.path().join("restore");
        fs::create_dir(&destination).unwrap();
        let error =
            restore_backup_file(&backup_path, "backup-passphrase", &destination).unwrap_err();
        assert!(error.to_string().contains("校验失败"));
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    }

    #[test]
    fn restore_atomically_replaces_an_empty_destination() {
        let temporary = tempfile::tempdir().unwrap();
        let archive_path = temporary.path().join("archive.tar.gz");
        let data = b"database";
        let digest = hex::encode(Sha256::digest(data));
        let manifest = BackupManifest {
            format: 1,
            version: "test".into(),
            main_database: "data/conversations.db".into(),
            roots: BTreeMap::from([("data".into(), "data".into())]),
            entries: vec![BackupEntry {
                name: "data/conversations.db".into(),
                size: data.len() as u64,
                sha256: digest,
            }],
            ..Default::default()
        };
        let manifest = serde_json::to_vec(&manifest).unwrap();
        write_test_archive(
            &archive_path,
            &[
                ("manifest.json", manifest.as_slice()),
                ("data/conversations.db", data.as_slice()),
            ],
        );
        let encrypted =
            encrypt_reader(File::open(&archive_path).unwrap(), "backup-passphrase").unwrap();
        let backup_path = temporary.path().join("backup.csai-backup");
        fs::write(&backup_path, encrypted).unwrap();
        let destination = temporary.path().join("restore");
        fs::create_dir(&destination).unwrap();

        let report = restore_backup_file(&backup_path, "backup-passphrase", &destination).unwrap();
        assert_eq!(report.restored_entries, 1);
        assert_eq!(
            fs::read(destination.join("data/conversations.db")).unwrap(),
            data
        );
        assert!(destination.join("manifest.json").is_file());
    }
}
