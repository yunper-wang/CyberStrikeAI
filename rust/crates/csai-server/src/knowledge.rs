use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::config::KnowledgeConfig;
use crate::db::{Database, DatabaseError, sqlite_time_now};
use crate::server::ApiError;

const LOCAL_EMBEDDING_DIMENSIONS: usize = 256;
const LOCAL_EMBEDDING_MODEL: &str = "local-hash-v2";

pub fn knowledge_settings(config_document: &serde_yaml::Value) -> KnowledgeConfig {
    config_document
        .get("knowledge")
        .cloned()
        .and_then(|value| serde_yaml::from_value(value).ok())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeItem {
    pub id: String,
    pub category: String,
    pub title: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRetrievalLog {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub conversation_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message_id: String,
    pub query: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub risk_type: String,
    pub retrieved_items: Vec<String>,
    pub created_at: String,
}

pub fn knowledge_base_path(config_document: &serde_yaml::Value) -> PathBuf {
    let configured = config_document
        .get("knowledge")
        .and_then(|knowledge| knowledge.get("base_path"))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("knowledge");
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else {
        PathBuf::from(".").join(path)
    }
}

fn validate_segment(value: &str, label: &str) -> Result<String, DatabaseError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(DatabaseError::Invalid(format!("{label} is required")));
    }
    if value.len() > 180
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0')
    {
        return Err(DatabaseError::Invalid(format!("invalid {label}")));
    }
    Ok(value.to_owned())
}

fn item_path(base_path: &Path, category: &str, title: &str) -> Result<PathBuf, DatabaseError> {
    let category = validate_segment(category, "category")?;
    let title = validate_segment(title, "title")?;
    Ok(base_path.join(category).join(format!("{title}.md")))
}

pub async fn create_knowledge_item(
    db: &Database,
    base_path: &Path,
    category: &str,
    title: &str,
    content: &str,
) -> Result<KnowledgeItem, DatabaseError> {
    let category = validate_segment(category, "category")?;
    let title = validate_segment(title, "title")?;
    if content.trim().is_empty() {
        return Err(DatabaseError::Invalid("content is required".into()));
    }
    let path = item_path(base_path, &category, &title)?;
    if path.exists() {
        return Err(DatabaseError::Invalid(
            "a knowledge item with the same path already exists".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            DatabaseError::Invalid(format!("failed to create directory: {error}"))
        })?;
    }
    crate::atomic_fs::write_atomic(&path, content.as_bytes(), false).map_err(|error| {
        DatabaseError::Invalid(format!("failed to write knowledge file: {error}"))
    })?;
    let id = Uuid::new_v4().to_string();
    let now = sqlite_time_now();
    let result = sqlx::query(
        r#"
        INSERT INTO knowledge_base_items
            (id, category, title, file_path, content, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&id)
    .bind(&category)
    .bind(&title)
    .bind(path.to_string_lossy().as_ref())
    .bind(content)
    .bind(&now)
    .bind(&now)
    .execute(db.pool())
    .await;
    if let Err(error) = result {
        let _ = std::fs::remove_file(&path);
        return Err(error.into());
    }
    invalidate_embedding_cache(db);
    Ok(KnowledgeItem {
        id,
        category,
        title,
        file_path: path.to_string_lossy().into_owned(),
        content: content.to_owned(),
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn update_knowledge_item(
    db: &Database,
    base_path: &Path,
    id: &str,
    category: &str,
    title: &str,
    content: &str,
) -> Result<KnowledgeItem, DatabaseError> {
    let category = validate_segment(category, "category")?;
    let title = validate_segment(title, "title")?;
    let existing = get_knowledge_item(db, id)
        .await?
        .ok_or_else(|| DatabaseError::Invalid("knowledge item not found".into()))?;
    let existing_path = PathBuf::from(&existing.file_path);
    // BE-041: 旧路径必须在知识库根内才允许删除（与 delete 同口径）
    let existing_inside = path_inside_base(base_path, &existing_path);
    let new_path = item_path(base_path, &category, &title)?;
    if new_path != existing_path && new_path.exists() {
        return Err(DatabaseError::Invalid(
            "a knowledge item with the same path already exists".into(),
        ));
    }
    if let Some(parent) = new_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            DatabaseError::Invalid(format!("failed to create directory: {error}"))
        })?;
    }
    // 同路径覆盖前备份旧内容供 DB 失败回滚
    let old_content = if new_path == existing_path {
        std::fs::read(&existing_path).ok()
    } else {
        None
    };
    crate::atomic_fs::write_atomic(&new_path, content.as_bytes(), false).map_err(|error| {
        DatabaseError::Invalid(format!("failed to write knowledge file: {error}"))
    })?;
    let now = sqlite_time_now();
    let db_result = async {
        let mut transaction = db.pool().begin().await?;
        sqlx::query(
            r#"
            UPDATE knowledge_base_items
            SET category = ?, title = ?, file_path = ?, content = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&category)
        .bind(&title)
        .bind(new_path.to_string_lossy().as_ref())
        .bind(content)
        .bind(&now)
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM knowledge_embeddings WHERE item_id = ?")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok::<(), DatabaseError>(())
    }
    .await;
    if let Err(error) = db_result {
        // DB 失败回滚文件侧
        if new_path != existing_path {
            let _ = std::fs::remove_file(&new_path);
        } else if let Some(old) = old_content {
            let _ = crate::atomic_fs::write_atomic(&existing_path, &old, false);
        }
        return Err(error);
    }
    if new_path != existing_path && existing_inside {
        let _ = std::fs::remove_file(&existing_path);
        if let Some(old_parent) = existing_path.parent()
            && old_parent != base_path
            && path_inside_base(base_path, old_parent)
        {
            let _ = std::fs::remove_dir(old_parent);
        }
    }
    invalidate_embedding_cache(db);
    Ok(KnowledgeItem {
        id: id.to_owned(),
        category,
        title,
        file_path: new_path.to_string_lossy().into_owned(),
        content: content.to_owned(),
        created_at: existing.created_at,
        updated_at: now,
    })
}

pub async fn delete_knowledge_item(
    db: &Database,
    base_path: &Path,
    id: &str,
) -> Result<bool, DatabaseError> {
    let Some(item) = get_knowledge_item(db, id).await? else {
        return Ok(false);
    };
    let path = PathBuf::from(&item.file_path);
    if !path_inside_base(base_path, &path) {
        return Err(DatabaseError::Invalid(
            "knowledge file path escapes configured base directory".into(),
        ));
    }
    let _ = std::fs::remove_file(&path);
    sqlx::query("DELETE FROM knowledge_base_items WHERE id = ?")
        .bind(id)
        .execute(db.pool())
        .await?;
    if let Some(parent) = path.parent()
        && parent != base_path
    {
        let _ = std::fs::remove_dir(parent);
    }
    invalidate_embedding_cache(db);
    Ok(true)
}

pub async fn get_knowledge_item(
    db: &Database,
    id: &str,
) -> Result<Option<KnowledgeItem>, DatabaseError> {
    let row = sqlx::query(
        r#"
        SELECT id, category, title, file_path, COALESCE(content, '') AS content,
               created_at, updated_at
        FROM knowledge_base_items WHERE id = ?
        "#,
    )
    .bind(id)
    .fetch_optional(db.pool())
    .await?;
    Ok(row.map(item_from_row))
}

pub async fn list_knowledge_categories(
    db: &Database,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Value>, i64), DatabaseError> {
    let total =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(DISTINCT category) FROM knowledge_base_items")
            .fetch_one(db.pool())
            .await?;
    let rows = sqlx::query(
        r#"
        SELECT category, COUNT(*) AS item_count
        FROM knowledge_base_items GROUP BY category ORDER BY category
        LIMIT ? OFFSET ?
        "#,
    )
    .bind(limit)
    .bind(offset)
    .fetch_all(db.pool())
    .await?;
    let mut categories = Vec::with_capacity(rows.len());
    for row in rows {
        let category: String = row.get("category");
        let item_count: i64 = row.get("item_count");
        let items = list_knowledge_items(db, &category, -1, 0, false).await?;
        categories.push(json!({
            "category": category,
            "itemCount": item_count,
            "items": items,
        }));
    }
    Ok((categories, total))
}

pub async fn list_knowledge_items(
    db: &Database,
    category: &str,
    limit: i64,
    offset: i64,
    include_content: bool,
) -> Result<Vec<KnowledgeItem>, DatabaseError> {
    let rows = if category.is_empty() {
        sqlx::query(
            r#"
            SELECT id, category, title, file_path, COALESCE(content, '') AS content,
                   created_at, updated_at
            FROM knowledge_base_items
            ORDER BY category, title LIMIT ? OFFSET ?
            "#,
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(db.pool())
        .await?
    } else {
        sqlx::query(
            r#"
            SELECT id, category, title, file_path, COALESCE(content, '') AS content,
                   created_at, updated_at
            FROM knowledge_base_items WHERE category = ?
            ORDER BY category, title LIMIT ? OFFSET ?
            "#,
        )
        .bind(category)
        .bind(limit)
        .bind(offset)
        .fetch_all(db.pool())
        .await?
    };
    Ok(rows
        .into_iter()
        .map(|row| {
            let mut item = item_from_row(row);
            if !include_content {
                item.content.clear();
            }
            item
        })
        .collect())
}

pub async fn search_knowledge_keyword(
    db: &Database,
    keyword: &str,
    category: &str,
) -> Result<Vec<KnowledgeItem>, DatabaseError> {
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return Err(DatabaseError::Invalid("search keyword is required".into()));
    }
    let pattern = format!("%{}%", crate::db::escape_like(keyword));
    let rows = sqlx::query(
        r#"
        SELECT id, category, title, file_path, '' AS content, created_at, updated_at
        FROM knowledge_base_items
        WHERE (LOWER(title) LIKE LOWER(?) ESCAPE '\' OR LOWER(category) LIKE LOWER(?) ESCAPE '\'
               OR LOWER(file_path) LIKE LOWER(?) ESCAPE '\' OR LOWER(COALESCE(content, '')) LIKE LOWER(?) ESCAPE '\')
          AND (? = '' OR category = ?)
        ORDER BY category, title
        "#,
    )
    .bind(&pattern)
    .bind(&pattern)
    .bind(&pattern)
    .bind(&pattern)
    .bind(category)
    .bind(category)
    .fetch_all(db.pool())
    .await?;
    Ok(rows.into_iter().map(item_from_row).collect())
}

pub async fn index_knowledge_item(db: &Database, item_id: &str) -> Result<usize, DatabaseError> {
    index_knowledge_item_with_config(db, item_id, &KnowledgeConfig::default()).await
}

pub async fn index_knowledge_item_with_config(
    db: &Database,
    item_id: &str,
    settings: &KnowledgeConfig,
) -> Result<usize, DatabaseError> {
    let item = get_knowledge_item(db, item_id)
        .await?
        .ok_or_else(|| DatabaseError::Invalid("knowledge item not found".into()))?;
    let mut chunks = chunk_text_with_config(&item.content, &settings.indexing);
    let max_chunks = settings.indexing.max_chunks_per_item.max(0) as usize;
    if max_chunks > 0 {
        chunks.truncate(max_chunks);
    }
    let batch_size = settings.indexing.batch_size.clamp(1, 128) as usize;
    let mut vectors = Vec::with_capacity(chunks.len());
    for batch in chunks.chunks(batch_size) {
        vectors.extend(embed_texts(settings, batch).await?);
    }
    if vectors.len() != chunks.len() {
        return Err(DatabaseError::Invalid(
            "embedding provider returned an unexpected vector count".into(),
        ));
    }
    let embedding_model = effective_embedding_model(settings);
    let sub_indexes = normalized_sub_indexes(settings, &item.category).join(",");
    let now = sqlite_time_now();
    let mut transaction = db.pool().begin().await?;
    sqlx::query("DELETE FROM knowledge_embeddings WHERE item_id = ?")
        .bind(item_id)
        .execute(&mut *transaction)
        .await?;
    for (index, (chunk, vector)) in chunks.iter().zip(vectors.iter()).enumerate() {
        sqlx::query(
            r#"
            INSERT INTO knowledge_embeddings
                (id, item_id, chunk_index, chunk_text, embedding, sub_indexes,
                 embedding_model, embedding_dim, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(item_id)
        .bind(index as i64)
        .bind(chunk)
        .bind(serde_json::to_string(&vector).unwrap_or_else(|_| "[]".into()))
        .bind(&sub_indexes)
        .bind(&embedding_model)
        .bind(vector.len() as i64)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    invalidate_embedding_cache(db);
    Ok(chunks.len())
}

pub async fn index_missing_knowledge(db: &Database) -> Result<usize, DatabaseError> {
    index_missing_knowledge_with_config(db, &KnowledgeConfig::default()).await
}

pub async fn index_missing_knowledge_with_config(
    db: &Database,
    settings: &KnowledgeConfig,
) -> Result<usize, DatabaseError> {
    let active_model = effective_embedding_model(settings);
    let ids = sqlx::query_scalar::<_, String>(
        r#"
        SELECT i.id FROM knowledge_base_items i
        WHERE NOT EXISTS (
            SELECT 1 FROM knowledge_embeddings e
            WHERE e.item_id = i.id
              AND e.embedding_model = ?
              AND e.embedding_dim > 0
        )
        "#,
    )
    .bind(&active_model)
    .fetch_all(db.pool())
    .await?;
    for id in &ids {
        index_knowledge_item_with_config(db, id, settings).await?;
    }
    Ok(ids.len())
}

pub async fn rebuild_knowledge_index(db: &Database) -> Result<usize, DatabaseError> {
    rebuild_knowledge_index_with_config(db, &KnowledgeConfig::default()).await
}

pub async fn rebuild_knowledge_index_with_config(
    db: &Database,
    settings: &KnowledgeConfig,
) -> Result<usize, DatabaseError> {
    sqlx::query("DELETE FROM knowledge_embeddings")
        .execute(db.pool())
        .await?;
    invalidate_embedding_cache(db);
    index_missing_knowledge_with_config(db, settings).await
}

pub async fn scan_knowledge_files(db: &Database, base_path: &Path) -> Result<usize, DatabaseError> {
    if !base_path.exists() {
        std::fs::create_dir_all(base_path).map_err(|error| {
            DatabaseError::Invalid(format!("failed to create knowledge dir: {error}"))
        })?;
        return Ok(0);
    }
    let existing = sqlx::query(
        "SELECT id, file_path, COALESCE(content, '') AS content FROM knowledge_base_items",
    )
    .fetch_all(db.pool())
    .await?
    .into_iter()
    .map(|row| {
        (
            row.get::<String, _>("file_path"),
            (row.get::<String, _>("id"), row.get::<String, _>("content")),
        )
    })
    .collect::<HashMap<_, _>>();
    let mut changed = 0;
    for path in markdown_files(base_path) {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let path_text = path.to_string_lossy().into_owned();
        if existing
            .get(&path_text)
            .is_some_and(|(_, current)| current == &content)
        {
            continue;
        }
        let category = path
            .parent()
            .and_then(|parent| parent.strip_prefix(base_path).ok())
            .map(|relative| {
                relative
                    .components()
                    .next()
                    .map(|component| component.as_os_str().to_string_lossy().into_owned())
                    .unwrap_or_else(|| "未分类".into())
            })
            .unwrap_or_else(|| "未分类".into());
        let title = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "untitled".into());
        let now = sqlite_time_now();
        if let Some((id, _)) = existing.get(&path_text) {
            sqlx::query(
                "UPDATE knowledge_base_items SET category = ?, title = ?, content = ?, updated_at = ? WHERE id = ?",
            )
            .bind(&category)
            .bind(&title)
            .bind(&content)
            .bind(&now)
            .bind(id)
            .execute(db.pool())
            .await?;
            sqlx::query("DELETE FROM knowledge_embeddings WHERE item_id = ?")
                .bind(id)
                .execute(db.pool())
                .await?;
        } else {
            sqlx::query(
                r#"
                INSERT INTO knowledge_base_items
                    (id, category, title, file_path, content, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&category)
            .bind(&title)
            .bind(&path_text)
            .bind(&content)
            .bind(&now)
            .bind(&now)
            .execute(db.pool())
            .await?;
        }
        changed += 1;
    }
    if changed > 0 {
        invalidate_embedding_cache(db);
    }
    Ok(changed)
}

/// In-memory embedding index cache.
///
/// Semantic search used to `fetch_all` every embedding row (JSON text,
/// ~4KB per 256-dim vector) plus chunk text on every query, re-parse all
/// vectors, and build a JSON result object for every row above the
/// threshold before sorting: O(corpus) allocation churn per search, with
/// RSS ratcheting up and not returning. Now vectors are parsed once into
/// a compact `Arc<[f32]>` index (with precomputed norms), reused across
/// searches, and only the top-`prefetch` candidates materialize JSON.
///
/// Invalidation: every knowledge mutation in this module drops the cached
/// index, and each search first checks a cheap SQL fingerprint
/// (row count / max rowid / total stored bytes) so writes that bypass
/// this module (another process, manual SQL) are also picked up.
const MAX_CACHED_EMBEDDING_BYTES: usize = 128 * 1024 * 1024;
const EMBEDDING_LOAD_BATCH: i64 = 512;

struct CachedEmbedding {
    item_id: String,
    chunk_index: i64,
    chunk_text: Arc<str>,
    vector: Arc<[f32]>,
    norm: f32,
    sub_indexes: String,
    embedding_model: String,
    category: String,
    title: String,
    file_path: String,
}

struct CachedEmbeddingIndex {
    fingerprint: (i64, i64, i64),
    entries: Vec<CachedEmbedding>,
    bytes: usize,
}

fn embedding_cache() -> &'static Mutex<HashMap<u64, Arc<CachedEmbeddingIndex>>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Arc<CachedEmbeddingIndex>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_embedding_cache(db: &Database) {
    if let Ok(mut cache) = embedding_cache().lock() {
        cache.remove(&db.instance_id());
    }
}

async fn embedding_fingerprint(db: &Database) -> Result<(i64, i64, i64), DatabaseError> {
    let row: (i64, i64, i64) = sqlx::query_as(
        r#"
        SELECT COUNT(*),
               COALESCE(MAX(rowid), 0),
               COALESCE(SUM(LENGTH(embedding) + LENGTH(chunk_text)), 0)
        FROM knowledge_embeddings
        "#,
    )
    .fetch_one(db.pool())
    .await?;
    Ok(row)
}

async fn cached_embedding_index(db: &Database) -> Result<Arc<CachedEmbeddingIndex>, DatabaseError> {
    let fingerprint = embedding_fingerprint(db).await?;
    if let Ok(cache) = embedding_cache().lock()
        && let Some(index) = cache.get(&db.instance_id())
        && index.fingerprint == fingerprint
    {
        return Ok(index.clone());
    }
    // Load in batches so transient memory stays bounded regardless of
    // corpus size; unparseable embedding rows are skipped, as before.
    let mut entries = Vec::new();
    let mut bytes = 0usize;
    let mut offset = 0i64;
    loop {
        let rows = sqlx::query(
            r#"
            SELECT e.item_id, e.chunk_index, e.chunk_text, e.embedding,
                   e.sub_indexes, e.embedding_model,
                   i.category, i.title, i.file_path
            FROM knowledge_embeddings e
            JOIN knowledge_base_items i ON i.id = e.item_id
            ORDER BY e.rowid
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(EMBEDDING_LOAD_BATCH)
        .bind(offset)
        .fetch_all(db.pool())
        .await?;
        let batch_len = rows.len() as i64;
        for row in rows {
            let raw: String = row.get("embedding");
            let Ok(vector) = serde_json::from_str::<Vec<f32>>(&raw) else {
                continue;
            };
            let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
            let chunk_text: String = row.get("chunk_text");
            bytes = bytes
                .saturating_add(vector.len() * std::mem::size_of::<f32>())
                .saturating_add(chunk_text.len())
                .saturating_add(192);
            entries.push(CachedEmbedding {
                item_id: row.get("item_id"),
                chunk_index: row.get("chunk_index"),
                chunk_text: Arc::from(chunk_text.as_str()),
                vector: Arc::from(vector),
                norm,
                sub_indexes: row.get("sub_indexes"),
                embedding_model: row.get("embedding_model"),
                category: row.get("category"),
                title: row.get("title"),
                file_path: row.get("file_path"),
            });
        }
        if batch_len < EMBEDDING_LOAD_BATCH {
            break;
        }
        offset += batch_len;
    }
    let index = Arc::new(CachedEmbeddingIndex {
        fingerprint,
        entries,
        bytes,
    });
    // Cache only if the corpus did not change under us and the index fits
    // the byte budget; otherwise this search still uses it, uncached.
    if index.bytes <= MAX_CACHED_EMBEDDING_BYTES
        && embedding_fingerprint(db).await? == fingerprint
        && let Ok(mut cache) = embedding_cache().lock()
    {
        cache.insert(db.instance_id(), index.clone());
        // Keep the cross-database total bounded (tests open many DBs).
        let mut total: usize = cache.values().map(|cached| cached.bytes).sum();
        if total > MAX_CACHED_EMBEDDING_BYTES {
            let keys: Vec<u64> = cache
                .keys()
                .copied()
                .filter(|key| *key != db.instance_id())
                .collect();
            for key in keys {
                if total <= MAX_CACHED_EMBEDDING_BYTES {
                    break;
                }
                if let Some(evicted) = cache.remove(&key) {
                    total = total.saturating_sub(evicted.bytes);
                }
            }
        }
    }
    Ok(index)
}

/// One scored candidate in the bounded top-k heap. Ordering is by score,
/// with earlier corpus position winning ties (matching the previous
/// stable sort), so the heap minimum is the eviction candidate.
struct ScoredCandidate {
    score: f64,
    seq: usize,
    entry: usize,
    similarity: f64,
    lexical: f64,
    matched_query: usize,
}

impl PartialEq for ScoredCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for ScoredCandidate {}
impl PartialOrd for ScoredCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ScoredCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

pub async fn search_knowledge_semantic(
    db: &Database,
    query: &str,
    risk_type: &str,
    limit: i64,
) -> Result<Vec<Value>, DatabaseError> {
    search_knowledge_semantic_with_config(db, query, risk_type, limit, &KnowledgeConfig::default())
        .await
}

pub async fn search_knowledge_semantic_with_config(
    db: &Database,
    query: &str,
    risk_type: &str,
    limit: i64,
    settings: &KnowledgeConfig,
) -> Result<Vec<Value>, DatabaseError> {
    let limit = if limit <= 0 {
        settings.retrieval.top_k.clamp(1, 100)
    } else {
        limit.clamp(1, 100)
    };
    let prefetch = settings
        .retrieval
        .post_retrieve
        .prefetch_top_k
        .max(limit)
        .clamp(limit, 500);
    let threshold = settings.retrieval.similarity_threshold.clamp(0.0, 1.0);
    let variants = query_variants(query, settings.retrieval.multi_query.max_queries);
    let query_vectors = embed_texts(settings, &variants).await?;
    let query_norms = query_vectors
        .iter()
        .map(|vector| vector.iter().map(|value| value * value).sum::<f32>().sqrt())
        .collect::<Vec<_>>();
    let index = cached_embedding_index(db).await?;
    let sub_index_filter = settings
        .retrieval
        .sub_index_filter
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    // Bounded top-k: at most `prefetch` candidates are retained, and JSON
    // results are built only for those, instead of for every row above
    // the threshold.
    let keep = (prefetch as usize).max(1);
    let mut heap: BinaryHeap<Reverse<ScoredCandidate>> = BinaryHeap::with_capacity(keep + 1);
    for (seq, entry) in index.entries.iter().enumerate() {
        if !risk_type.is_empty() && entry.category != risk_type {
            continue;
        }
        if !sub_index_filter.is_empty() {
            let matches = entry.sub_indexes.split(',').map(str::trim).any(|value| {
                sub_index_filter
                    .iter()
                    .any(|filter| value.eq_ignore_ascii_case(filter))
            });
            if !matches {
                continue;
            }
        }
        // Best query variant by cosine similarity; on ties the later
        // variant wins, matching the previous `max_by` behavior.
        let mut similarity = f64::NEG_INFINITY;
        let mut matched_query = 0usize;
        for (variant_index, query_vector) in query_vectors.iter().enumerate() {
            let candidate = cosine_with_norms(
                query_vector,
                query_norms[variant_index],
                &entry.vector,
                entry.norm,
            );
            if candidate >= similarity {
                similarity = candidate;
                matched_query = variant_index;
            }
        }
        if similarity < threshold {
            continue;
        }
        let lexical = lexical_overlap(query, &entry.chunk_text);
        let score = similarity * 0.85 + lexical * 0.15;
        let candidate = ScoredCandidate {
            score,
            seq,
            entry: seq,
            similarity,
            lexical,
            matched_query,
        };
        if heap.len() < keep {
            heap.push(Reverse(candidate));
        } else if heap.peek().is_some_and(|Reverse(worst)| candidate > *worst) {
            heap.pop();
            heap.push(Reverse(candidate));
        }
    }
    let mut candidates = heap
        .into_iter()
        .map(|Reverse(candidate)| candidate)
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| right.cmp(left));
    let mut scored = candidates
        .into_iter()
        .map(|candidate| {
            let entry = &index.entries[candidate.entry];
            (
                candidate.score,
                json!({
                    "itemId": entry.item_id,
                    "chunkIndex": entry.chunk_index,
                    "chunkText": truncate_context_text(&entry.chunk_text, settings),
                    "category": entry.category,
                    "title": entry.title,
                    "filePath": entry.file_path,
                    "subIndexes": entry.sub_indexes,
                    "embeddingModel": entry.embedding_model,
                    "similarity": candidate.similarity,
                    "lexicalScore": candidate.lexical,
                    "score": candidate.score,
                    "matchedQuery": variants[candidate.matched_query],
                }),
            )
        })
        .collect::<Vec<_>>();
    if !scored.is_empty() {
        rerank_results(query, settings, &mut scored).await;
    }
    scored.truncate(limit as usize);
    Ok(scored.into_iter().map(|(_, value)| value).collect())
}

fn effective_embedding_model(settings: &KnowledgeConfig) -> String {
    if uses_local_embedding(settings) {
        return LOCAL_EMBEDDING_MODEL.into();
    }
    let model = settings.embedding.model.trim();
    if !model.is_empty() {
        model.to_owned()
    } else if !settings.embedding.provider.trim().is_empty() {
        settings.embedding.provider.trim().to_owned()
    } else {
        "openai-compatible".into()
    }
}

fn uses_local_embedding(settings: &KnowledgeConfig) -> bool {
    settings.embedding.base_url.trim().is_empty()
        || matches!(
            settings
                .embedding
                .provider
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "local" | "rust" | "hash" | "local-hash"
        )
}

fn normalized_sub_indexes(settings: &KnowledgeConfig, category: &str) -> Vec<String> {
    let mut indexes = settings
        .indexing
        .sub_indexes
        .iter()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    let category = category.trim().to_ascii_lowercase();
    if !category.is_empty() {
        indexes.push(category);
    }
    indexes.sort();
    indexes.dedup();
    indexes
}

fn chunk_text_with_config(
    content: &str,
    indexing: &crate::config::KnowledgeIndexingConfig,
) -> Vec<String> {
    let size = indexing.chunk_size.clamp(128, 4096) as usize;
    let overlap = indexing
        .chunk_overlap
        .clamp(0, indexing.chunk_size.saturating_sub(1).max(0)) as usize;
    let strategy = indexing.chunk_strategy.trim().to_ascii_lowercase();
    if !strategy.contains("markdown") {
        return chunk_text(content, size, overlap);
    }
    let mut sections = Vec::new();
    let mut current = String::new();
    for line in content.lines() {
        if line.trim_start().starts_with('#') && !current.trim().is_empty() {
            sections.push(std::mem::take(&mut current));
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        sections.push(current);
    }
    if sections.is_empty() {
        return vec![String::new()];
    }
    sections
        .into_iter()
        .flat_map(|section| chunk_text(&section, size, overlap))
        .collect()
}

fn query_variants(query: &str, max_queries: i64) -> Vec<String> {
    let max_queries = max_queries.clamp(1, 8) as usize;
    let query = query.trim();
    let mut variants = vec![query.to_owned()];
    if max_queries == 1 || query.is_empty() {
        return variants;
    }
    let words = query
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|word| word.chars().count() >= 2)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for word in &words {
        if variants.len() >= max_queries {
            break;
        }
        if !variants.iter().any(|variant| variant == word) {
            variants.push(word.clone());
        }
    }
    for pair in words.windows(2) {
        if variants.len() >= max_queries {
            break;
        }
        let variant = format!("{} {}", pair[0], pair[1]);
        if !variants.iter().any(|existing| existing == &variant) {
            variants.push(variant);
        }
    }
    variants
}

fn lexical_overlap(query: &str, text: &str) -> f64 {
    let normalized_query = query.to_ascii_lowercase();
    let query_terms = normalized_query
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|term| term.chars().count() >= 2)
        .collect::<Vec<_>>();
    if query_terms.is_empty() {
        return 0.0;
    }
    let text = text.to_ascii_lowercase();
    query_terms
        .iter()
        .filter(|term| text.contains(**term))
        .count() as f64
        / query_terms.len() as f64
}

fn truncate_context_text(text: &str, settings: &KnowledgeConfig) -> String {
    let mut limit = settings.retrieval.post_retrieve.max_context_chars.max(0) as usize;
    let token_limit = settings.retrieval.post_retrieve.max_context_tokens.max(0) as usize;
    if token_limit > 0 {
        let token_chars = token_limit.saturating_mul(4);
        limit = if limit == 0 {
            token_chars
        } else {
            limit.min(token_chars)
        };
    }
    if limit == 0 || text.chars().count() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

async fn embed_texts(
    settings: &KnowledgeConfig,
    texts: &[String],
) -> Result<Vec<Vec<f32>>, DatabaseError> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if uses_local_embedding(settings) {
        return Ok(texts.iter().map(|text| local_embed(text)).collect());
    }
    let model = settings.embedding.model.trim();
    if model.is_empty() {
        return Err(DatabaseError::Invalid(
            "knowledge.embedding.model is required when a remote embedding endpoint is configured"
                .into(),
        ));
    }
    let base_url = settings.embedding.base_url.trim().trim_end_matches('/');
    let endpoint = if base_url.ends_with("/embeddings") {
        base_url.to_owned()
    } else {
        format!("{base_url}/embeddings")
    };
    let timeout = settings.indexing.request_timeout_seconds.clamp(1, 600) as u64;
    let retries = settings.indexing.max_retries.clamp(0, 8) as usize;
    let retry_delay = settings.indexing.retry_delay_ms.clamp(0, 60_000) as u64;
    let rate_delay = settings.indexing.rate_limit_delay_ms.clamp(0, 60_000) as u64;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout))
        .build()
        .map_err(|error| DatabaseError::Invalid(format!("embedding client failed: {error}")))?;
    let mut last_error = None;
    for attempt in 0..=retries {
        let mut request = client.post(&endpoint).json(&json!({
            "model": model,
            "input": texts,
        }));
        if !settings.embedding.api_key.trim().is_empty() {
            request = request.bearer_auth(settings.embedding.api_key.trim());
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                if status.is_success() {
                    match parse_embedding_response(&body) {
                        Ok(vectors) if vectors.len() == texts.len() => return Ok(vectors),
                        Ok(vectors) => {
                            last_error = Some(format!(
                                "embedding provider returned {} vectors for {} inputs",
                                vectors.len(),
                                texts.len()
                            ));
                        }
                        Err(error) => last_error = Some(error),
                    }
                } else {
                    last_error = Some(format!(
                        "embedding request failed with status {}: {}",
                        status.as_u16(),
                        body.chars().take(300).collect::<String>()
                    ));
                }
            }
            Err(error) => last_error = Some(format!("embedding request failed: {error}")),
        }
        if attempt < retries && retry_delay > 0 {
            tokio::time::sleep(Duration::from_millis(retry_delay)).await;
        }
    }
    if rate_delay > 0 {
        tokio::time::sleep(Duration::from_millis(rate_delay)).await;
    }
    Err(DatabaseError::Invalid(
        last_error.unwrap_or_else(|| "embedding request failed".into()),
    ))
}

fn parse_embedding_response(body: &str) -> Result<Vec<Vec<f32>>, String> {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|error| format!("invalid embedding response: {error}"))?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.get("embeddings").and_then(Value::as_array))
        .ok_or_else(|| "embedding response is missing data".to_owned())?;
    let mut vectors = Vec::with_capacity(data.len());
    for item in data {
        let raw = item
            .get("embedding")
            .or_else(|| item.get("vector"))
            .or_else(|| item.as_array().map(|_| item))
            .and_then(Value::as_array)
            .ok_or_else(|| "embedding item is missing a vector".to_owned())?;
        let vector = raw
            .iter()
            .map(|value| {
                value
                    .as_f64()
                    .map(|value| value as f32)
                    .ok_or_else(|| "embedding vector contains a non-numeric value".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if vector.is_empty() {
            return Err("embedding vector is empty".into());
        }
        vectors.push(vector);
    }
    if let Some(width) = vectors.first().map(Vec::len)
        && vectors.iter().any(|vector| vector.len() != width)
    {
        return Err("embedding vectors have inconsistent dimensions".into());
    }
    Ok(vectors)
}

async fn rerank_results(query: &str, settings: &KnowledgeConfig, results: &mut [(f64, Value)]) {
    let rerank = &settings.retrieval.rerank;
    if rerank.base_url.trim().is_empty() || rerank.model.trim().is_empty() {
        return;
    }
    let base_url = rerank.base_url.trim().trim_end_matches('/');
    let endpoint = if base_url.ends_with("/rerank") {
        base_url.to_owned()
    } else {
        format!("{base_url}/rerank")
    };
    let documents = results
        .iter()
        .map(|(_, result)| {
            result
                .get("chunkText")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
        .collect::<Vec<_>>();
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(
            settings.indexing.request_timeout_seconds.clamp(1, 600) as u64,
        ))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("knowledge rerank client could not be created: {error}");
            return;
        }
    };
    let mut request = client.post(endpoint).json(&json!({
        "model": rerank.model.trim(),
        "query": query,
        "documents": documents,
        "top_n": results.len(),
    }));
    if !rerank.api_key.trim().is_empty() {
        request = request.bearer_auth(rerank.api_key.trim());
    }
    let response = match request.send().await {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            eprintln!(
                "knowledge rerank request failed with status {}",
                response.status().as_u16()
            );
            return;
        }
        Err(error) => {
            eprintln!("knowledge rerank request failed: {error}");
            return;
        }
    };
    let Ok(body) = response.json::<Value>().await else {
        eprintln!("knowledge rerank returned invalid JSON");
        return;
    };
    let Some(items) = body
        .get("results")
        .or_else(|| body.get("data"))
        .and_then(Value::as_array)
    else {
        eprintln!("knowledge rerank response is missing results");
        return;
    };
    let mut reranked = Vec::with_capacity(items.len());
    for item in items {
        let Some(index) = item
            .get("index")
            .or_else(|| item.get("document_index"))
            .and_then(Value::as_u64)
            .map(|index| index as usize)
        else {
            continue;
        };
        let Some((_, result)) = results.get_mut(index) else {
            continue;
        };
        let score = item
            .get("relevance_score")
            .or_else(|| item.get("score"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if let Some(object) = result.as_object_mut() {
            object.insert("rerankScore".into(), json!(score));
            object.insert("score".into(), json!(score));
            object.insert("rerankApplied".into(), json!(true));
        }
        reranked.push((score, result.clone()));
    }
    if !reranked.is_empty() {
        reranked.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (slot, replacement) in results.iter_mut().zip(reranked) {
            *slot = replacement;
        }
    }
}

fn local_embed(text: &str) -> Vec<f32> {
    let normalized = text.to_lowercase();
    let mut counts = HashMap::<String, f32>::new();
    for token in normalized
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|token| !token.is_empty())
    {
        *counts.entry(token.to_owned()).or_default() += 1.0;
        let characters = token.chars().collect::<Vec<_>>();
        if characters.len() > 3 {
            for window in characters.windows(3) {
                *counts.entry(window.iter().collect()).or_default() += 0.5;
            }
        }
    }
    let mut vector = vec![0.0_f32; LOCAL_EMBEDDING_DIMENSIONS];
    for (token, count) in counts {
        let mut hash = 2_166_136_261_u32;
        for byte in token.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(16_777_619);
        }
        let index = hash as usize % LOCAL_EMBEDDING_DIMENSIONS;
        vector[index] += 1.0 + count.ln();
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}

pub async fn record_retrieval_log(
    db: &Database,
    conversation_id: &str,
    message_id: &str,
    query: &str,
    risk_type: &str,
    item_ids: &[String],
) -> Result<(), DatabaseError> {
    sqlx::query(
        r#"
        INSERT INTO knowledge_retrieval_logs
            (id, conversation_id, message_id, query, risk_type, retrieved_items, created_at)
        VALUES (
            ?,
            (SELECT id FROM conversations WHERE id = NULLIF(?, '')),
            (SELECT id FROM messages WHERE id = NULLIF(?, '')),
            ?, NULLIF(?, ''), ?, ?
        )
        "#,
    )
    .bind(Uuid::new_v4().to_string())
    .bind(conversation_id)
    .bind(message_id)
    .bind(query)
    .bind(risk_type)
    .bind(serde_json::to_string(item_ids).unwrap_or_else(|_| "[]".into()))
    .bind(sqlite_time_now())
    .execute(db.pool())
    .await?;
    Ok(())
}

pub async fn list_retrieval_logs(
    db: &Database,
    conversation_id: &str,
    message_id: &str,
    limit: i64,
) -> Result<Vec<KnowledgeRetrievalLog>, DatabaseError> {
    let rows = sqlx::query(
        r#"
        SELECT id, COALESCE(conversation_id, '') AS conversation_id,
               COALESCE(message_id, '') AS message_id, query,
               COALESCE(risk_type, '') AS risk_type,
               COALESCE(retrieved_items, '[]') AS retrieved_items, created_at
        FROM knowledge_retrieval_logs
        WHERE (? = '' OR conversation_id = ?)
          AND (? = '' OR message_id = ?)
        ORDER BY created_at DESC LIMIT ?
        "#,
    )
    .bind(conversation_id)
    .bind(conversation_id)
    .bind(message_id)
    .bind(message_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(db.pool())
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| KnowledgeRetrievalLog {
            id: row.get("id"),
            conversation_id: row.get("conversation_id"),
            message_id: row.get("message_id"),
            query: row.get("query"),
            risk_type: row.get("risk_type"),
            retrieved_items: serde_json::from_str(&row.get::<String, _>("retrieved_items"))
                .unwrap_or_default(),
            created_at: row.get("created_at"),
        })
        .collect())
}

pub async fn delete_retrieval_log(db: &Database, id: &str) -> Result<(), DatabaseError> {
    sqlx::query("DELETE FROM knowledge_retrieval_logs WHERE id = ?")
        .bind(id)
        .execute(db.pool())
        .await?;
    Ok(())
}

pub async fn knowledge_index_status(db: &Database) -> Result<Value, DatabaseError> {
    knowledge_index_status_with_config(db, &KnowledgeConfig::default()).await
}

pub async fn knowledge_index_status_with_config(
    db: &Database,
    settings: &KnowledgeConfig,
) -> Result<Value, DatabaseError> {
    let active_model = effective_embedding_model(settings);
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items")
        .fetch_one(db.pool())
        .await?;
    let indexed: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT item_id) FROM knowledge_embeddings WHERE embedding_model = ? AND embedding_dim > 0",
    )
    .bind(&active_model)
    .fetch_one(db.pool())
    .await?;
    let progress = if total == 0 {
        100.0
    } else {
        indexed as f64 / total as f64 * 100.0
    };
    Ok(json!({
        "total_items": total,
        "indexed_items": indexed,
        "progress_percent": progress,
        "is_complete": indexed >= total,
        "is_rebuilding": false,
        "embedding_model": active_model,
    }))
}

pub async fn knowledge_stats(db: &Database) -> Result<Value, DatabaseError> {
    let categories: i64 =
        sqlx::query_scalar("SELECT COUNT(DISTINCT category) FROM knowledge_base_items")
            .fetch_one(db.pool())
            .await?;
    let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items")
        .fetch_one(db.pool())
        .await?;
    Ok(json!({
        "total_categories": categories,
        "total_items": items,
    }))
}

pub(crate) async fn execute_tool_with_config(
    db: &Database,
    conversation_id: &str,
    name: &str,
    arguments: &Value,
    settings: &KnowledgeConfig,
) -> Result<Value, ApiError> {
    match name {
        "list_knowledge_risk_types" => {
            let rows = sqlx::query_scalar::<_, String>(
                "SELECT DISTINCT category FROM knowledge_base_items ORDER BY category",
            )
            .fetch_all(db.pool())
            .await
            .map_err(DatabaseError::from)?;
            Ok(json!({
                "risk_types": rows,
                "count": rows.len(),
            }))
        }
        "search_knowledge_base" => {
            let query = arguments
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ApiError::BadRequest("query is required".into()))?;
            let risk_type = arguments
                .get("risk_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let limit = arguments
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .clamp(1, 20) as i64;
            let mut results =
                search_knowledge_semantic_with_config(db, query, risk_type, limit, settings)
                    .await?;
            if results.is_empty() {
                let keyword_rows = search_knowledge_keyword(db, query, risk_type).await?;
                results = keyword_rows
                    .into_iter()
                    .take(limit as usize)
                    .map(|item| {
                        json!({
                            "itemId": item.id,
                            "chunkIndex": 0,
                            "chunkText": item.content,
                            "category": item.category,
                            "title": item.title,
                            "filePath": item.file_path,
                            "similarity": 0.0,
                            "score": 0.0,
                        })
                    })
                    .collect();
            }
            let item_ids = results
                .iter()
                .filter_map(|item| item.get("itemId").and_then(Value::as_str))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let _ =
                record_retrieval_log(db, conversation_id, "", query, risk_type, &item_ids).await;
            Ok(json!({
                "query": query,
                "risk_type": risk_type,
                "results": results,
                "count": results.len(),
            }))
        }
        "lookup_security_taxonomy" => {
            let source = arguments
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let query = arguments
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if !matches!(source.as_str(), "wstg" | "cwe" | "attack") {
                return Err(ApiError::BadRequest(
                    "source must be wstg, cwe or attack".into(),
                ));
            }
            if query.is_empty() {
                return Err(ApiError::BadRequest("query is required".into()));
            }
            let limit = arguments
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .clamp(1, 20) as usize;
            let matches = taxonomy_search(&source, query, limit);
            Ok(json!({
                "source": source,
                "query": query,
                "entries": matches.into_iter().map(|entry| json!({
                    "id": entry.id,
                    "title": entry.title,
                    "summary": entry.summary,
                })).collect::<Vec<_>>(),
                "note": "Taxonomy entries are offline reference material; verify before citing.",
            }))
        }
        _ => Err(ApiError::BadRequest(format!(
            "unsupported knowledge tool: {name}"
        ))),
    }
}

const TAXONOMY_WSTG: &str = include_str!("../assets/taxonomy/wstg.json");
const TAXONOMY_CWE: &str = include_str!("../assets/taxonomy/cwe.json");
const TAXONOMY_ATTACK: &str = include_str!("../assets/taxonomy/attack.json");

#[derive(Debug, Clone, serde::Deserialize)]
struct TaxonomyEntry {
    id: String,
    title: String,
    summary: String,
}

fn taxonomy_pack() -> &'static std::collections::HashMap<&'static str, Vec<TaxonomyEntry>> {
    static PACK: std::sync::OnceLock<std::collections::HashMap<&'static str, Vec<TaxonomyEntry>>> =
        std::sync::OnceLock::new();
    PACK.get_or_init(|| {
        let mut pack = std::collections::HashMap::new();
        for (source, raw) in [
            ("wstg", TAXONOMY_WSTG),
            ("cwe", TAXONOMY_CWE),
            ("attack", TAXONOMY_ATTACK),
        ] {
            let entries = serde_json::from_str::<Vec<TaxonomyEntry>>(raw).unwrap_or_default();
            pack.insert(source, entries);
        }
        pack
    })
}

fn taxonomy_search(source: &str, query: &str, limit: usize) -> Vec<TaxonomyEntry> {
    let Some(entries) = taxonomy_pack().get(source) else {
        return Vec::new();
    };
    let terms = query
        .to_ascii_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if terms.is_empty() {
        return Vec::new();
    }
    let limit = limit.clamp(1, 20);
    let allow_wstg_v42 =
        source == "wstg" && query.trim().to_ascii_lowercase().starts_with("wstg-v42-");
    let mut results = Vec::with_capacity(limit);
    let mut exact_id: Option<&str> = None;
    for entry in entries {
        if entry.id.eq_ignore_ascii_case(query.trim()) {
            exact_id = Some(entry.id.as_str());
            results.push(entry.clone());
            break;
        }
    }
    for entry in entries {
        if results.len() >= limit {
            break;
        }
        if exact_id.is_some_and(|id| id.eq_ignore_ascii_case(&entry.id)) {
            continue;
        }
        if !allow_wstg_v42 && entry.id.starts_with("WSTG-v42-") {
            continue;
        }
        let text = format!("{} {} {}", entry.id, entry.title, entry.summary).to_ascii_lowercase();
        if terms.iter().all(|term| text.contains(term)) {
            results.push(entry.clone());
        }
    }
    results
}

fn item_from_row(row: sqlx::sqlite::SqliteRow) -> KnowledgeItem {
    KnowledgeItem {
        id: row.get("id"),
        category: row.get("category"),
        title: row.get("title"),
        file_path: row.get("file_path"),
        content: row.get("content"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

fn path_inside_base(base_path: &Path, path: &Path) -> bool {
    let Ok(base) = base_path.canonicalize() else {
        return false;
    };
    let Ok(parent) = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or(())
    else {
        return false;
    };
    parent.starts_with(base)
}

fn markdown_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn chunk_text(content: &str, size: usize, overlap: usize) -> Vec<String> {
    let characters = content.chars().collect::<Vec<_>>();
    if characters.is_empty() {
        return vec![String::new()];
    }
    let step = size.saturating_sub(overlap).max(1);
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < characters.len() {
        let end = (start + size).min(characters.len());
        chunks.push(characters[start..end].iter().collect());
        if end == characters.len() {
            break;
        }
        start += step;
    }
    chunks
}

fn cosine_with_norms(left: &[f32], left_norm: f32, right: &[f32], right_norm: f32) -> f64 {
    if left.len() != right.len() || left.is_empty() || left_norm == 0.0 || right_norm == 0.0 {
        return 0.0;
    }
    let dot = left
        .iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum::<f32>();
    f64::from(dot / (left_norm * right_norm))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_response_parses_openai_and_flat_vectors() {
        let vectors = parse_embedding_response(
            r#"{"data":[{"index":1,"embedding":[0.25,0.5]},{"index":0,"embedding":[1,0]}]}"#,
        )
        .expect("openai vectors");
        assert_eq!(vectors, vec![vec![0.25, 0.5], vec![1.0, 0.0]]);

        let vectors =
            parse_embedding_response(r#"{"embeddings":[[1,2,3]]}"#).expect("flat vectors");
        assert_eq!(vectors, vec![vec![1.0, 2.0, 3.0]]);
    }

    #[test]
    fn query_variants_are_bounded_and_deduplicated() {
        let variants = query_variants("sql injection bypass", 4);
        assert_eq!(variants.len(), 4);
        assert_eq!(variants[0], "sql injection bypass");
        assert!(variants.iter().all(|value| !value.trim().is_empty()));
        assert_eq!(
            variants
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            variants.len()
        );
    }

    #[test]
    fn local_embedding_is_deterministic_and_normalized() {
        let first = local_embed("sql injection");
        let second = local_embed("SQL injection");
        assert_eq!(first, second);
        let norm = first.iter().map(|value| value * value).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.0001);
        assert_ne!(first, local_embed("kerberos delegation"));
    }

    #[tokio::test]
    async fn semantic_search_cache_is_correct_and_invalidates() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = Database::connect(temp.path().join("kb.db"))
            .await
            .expect("db");
        let base = temp.path().join("knowledge");
        // Seed 60 items; one exact match for the query.
        for index in 0..60 {
            let content = if index == 42 {
                "sql injection bypass union select waf evasion".to_owned()
            } else {
                format!("kerberos delegation ticket topic {index} unrelated content")
            };
            let item =
                create_knowledge_item(&db, &base, "web", &format!("title-{index}"), &content)
                    .await
                    .expect("create");
            index_knowledge_item(&db, &item.id).await.expect("index");
        }
        let settings = KnowledgeConfig::default();
        let first =
            search_knowledge_semantic_with_config(&db, "sql injection bypass", "", 5, &settings)
                .await
                .expect("search");
        assert!(!first.is_empty());
        assert_eq!(first[0]["title"], "title-42", "exact match ranks first");
        let scores: Vec<f64> = first
            .iter()
            .map(|result| result["score"].as_f64().unwrap_or_default())
            .collect();
        assert!(
            scores.windows(2).all(|pair| pair[0] >= pair[1]),
            "results sorted by score desc: {scores:?}"
        );
        // Second search is a cache hit and must return identical results.
        let second =
            search_knowledge_semantic_with_config(&db, "sql injection bypass", "", 5, &settings)
                .await
                .expect("cached search");
        assert_eq!(first, second);
        // A write bypassing this module (direct SQL) must be picked up via
        // the fingerprint check.
        let chunk = "sql injection bypass union select waf evasion exact";
        sqlx::query(
            "INSERT INTO knowledge_base_items (id, category, title, file_path, content, created_at, updated_at) VALUES ('direct', 'web', 'direct-title', 'x.md', ?, '2026-01-01', '2026-01-01')",
        )
        .bind(chunk)
        .execute(db.pool())
        .await
        .expect("direct item");
        sqlx::query(
            "INSERT INTO knowledge_embeddings (id, item_id, chunk_index, chunk_text, embedding, sub_indexes, embedding_model, embedding_dim, created_at) VALUES ('direct-emb', 'direct', 0, ?, ?, 'web', 'local-hash-v2', 256, '2026-01-01')",
        )
        .bind(chunk)
        .bind(serde_json::to_string(&local_embed(chunk)).expect("vector json"))
        .execute(db.pool())
        .await
        .expect("direct embedding");
        let third =
            search_knowledge_semantic_with_config(&db, "sql injection bypass", "", 5, &settings)
                .await
                .expect("search after direct write");
        assert!(
            third.iter().any(|result| result["title"] == "direct-title"),
            "fingerprint invalidation must surface direct writes: {third:?}"
        );
        // Deleting through the module invalidates too.
        let items = list_knowledge_items(&db, "web", 100, 0, false)
            .await
            .expect("list");
        let exact = items
            .iter()
            .find(|item| item.title == "title-42")
            .expect("exact item");
        assert!(
            delete_knowledge_item(&db, &base, &exact.id)
                .await
                .expect("delete")
        );
        let fourth =
            search_knowledge_semantic_with_config(&db, "sql injection bypass", "", 5, &settings)
                .await
                .expect("search after delete");
        assert!(
            fourth.iter().all(|result| result["title"] != "title-42"),
            "deleted item must not be served from cache"
        );
    }

    #[test]
    fn context_limits_apply_character_and_token_budgets() {
        let mut settings = KnowledgeConfig::default();
        settings.retrieval.post_retrieve.max_context_chars = 8;
        settings.retrieval.post_retrieve.max_context_tokens = 1;
        assert_eq!(
            truncate_context_text("abcdefghijk", &settings)
                .chars()
                .count(),
            4
        );
    }
}
