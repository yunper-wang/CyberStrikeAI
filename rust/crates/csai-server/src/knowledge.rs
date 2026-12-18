use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::db::{Database, DatabaseError, sqlite_time_now};

const EMBEDDING_DIMENSIONS: usize = 32;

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
        std::fs::create_dir_all(parent)
            .map_err(|error| DatabaseError::Invalid(format!("failed to create directory: {error}")))?;
    }
    std::fs::write(&path, content)
        .map_err(|error| DatabaseError::Invalid(format!("failed to write knowledge file: {error}")))?;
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
    let new_path = item_path(base_path, &category, &title)?;
    if new_path != existing_path && new_path.exists() {
        return Err(DatabaseError::Invalid(
            "a knowledge item with the same path already exists".into(),
        ));
    }
    if let Some(parent) = new_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| DatabaseError::Invalid(format!("failed to create directory: {error}")))?;
    }
    std::fs::write(&new_path, content)
        .map_err(|error| DatabaseError::Invalid(format!("failed to write knowledge file: {error}")))?;
    if new_path != existing_path {
        let _ = std::fs::remove_file(&existing.file_path);
        if let Some(old_parent) = Path::new(&existing.file_path).parent()
            && old_parent != base_path
        {
            let _ = std::fs::remove_dir(old_parent);
        }
    }
    let now = sqlite_time_now();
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
    .execute(db.pool())
    .await?;
    sqlx::query("DELETE FROM knowledge_embeddings WHERE item_id = ?")
        .bind(id)
        .execute(db.pool())
        .await?;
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
    let total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(DISTINCT category) FROM knowledge_base_items",
    )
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
        let items = list_knowledge_items(db, &category, 0, 0, false).await?;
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
    let pattern = format!("%{keyword}%");
    let rows = sqlx::query(
        r#"
        SELECT id, category, title, file_path, '' AS content, created_at, updated_at
        FROM knowledge_base_items
        WHERE (LOWER(title) LIKE LOWER(?) OR LOWER(category) LIKE LOWER(?)
               OR LOWER(file_path) LIKE LOWER(?) OR LOWER(COALESCE(content, '')) LIKE LOWER(?))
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
    let item = get_knowledge_item(db, item_id)
        .await?
        .ok_or_else(|| DatabaseError::Invalid("knowledge item not found".into()))?;
    sqlx::query("DELETE FROM knowledge_embeddings WHERE item_id = ?")
        .bind(item_id)
        .execute(db.pool())
        .await?;
    let chunks = chunk_text(&item.content, 512, 50);
    let now = sqlite_time_now();
    let mut transaction = db.pool().begin().await?;
    for (index, chunk) in chunks.iter().enumerate() {
        let vector = embed(chunk);
        sqlx::query(
            r#"
            INSERT INTO knowledge_embeddings
                (id, item_id, chunk_index, chunk_text, embedding, sub_indexes,
                 embedding_model, embedding_dim, created_at)
            VALUES (?, ?, ?, ?, ?, '', 'rust-hash-v1', ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(item_id)
        .bind(index as i64)
        .bind(chunk)
        .bind(serde_json::to_string(&vector).unwrap_or_else(|_| "[]".into()))
        .bind(EMBEDDING_DIMENSIONS as i64)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(chunks.len())
}

pub async fn index_missing_knowledge(db: &Database) -> Result<usize, DatabaseError> {
    let ids = sqlx::query_scalar::<_, String>(
        r#"
        SELECT i.id FROM knowledge_base_items i
        WHERE NOT EXISTS (
            SELECT 1 FROM knowledge_embeddings e WHERE e.item_id = i.id
        )
        "#,
    )
    .fetch_all(db.pool())
    .await?;
    for id in &ids {
        index_knowledge_item(db, id).await?;
    }
    Ok(ids.len())
}

pub async fn rebuild_knowledge_index(db: &Database) -> Result<usize, DatabaseError> {
    sqlx::query("DELETE FROM knowledge_embeddings")
        .execute(db.pool())
        .await?;
    index_missing_knowledge(db).await
}

pub async fn scan_knowledge_files(
    db: &Database,
    base_path: &Path,
) -> Result<usize, DatabaseError> {
    if !base_path.exists() {
        std::fs::create_dir_all(base_path)
            .map_err(|error| DatabaseError::Invalid(format!("failed to create knowledge dir: {error}")))?;
        return Ok(0);
    }
    let existing = sqlx::query("SELECT id, file_path, COALESCE(content, '') AS content FROM knowledge_base_items")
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
    Ok(changed)
}

pub async fn search_knowledge_semantic(
    db: &Database,
    query: &str,
    risk_type: &str,
    limit: i64,
) -> Result<Vec<Value>, DatabaseError> {
    let query_vector = embed(query);
    let rows = sqlx::query(
        r#"
        SELECT e.item_id, e.chunk_index, e.chunk_text, e.embedding,
               i.category, i.title, i.file_path
        FROM knowledge_embeddings e
        JOIN knowledge_base_items i ON i.id = e.item_id
        WHERE (? = '' OR i.category = ?)
        "#,
    )
    .bind(risk_type)
    .bind(risk_type)
    .fetch_all(db.pool())
    .await?;
    let mut scored = rows
        .into_iter()
        .filter_map(|row| {
            let raw: String = row.get("embedding");
            let vector = serde_json::from_str::<Vec<f32>>(&raw).ok()?;
            let similarity = cosine_similarity(&query_vector, &vector);
            Some((
                similarity,
                json!({
                    "itemId": row.get::<String, _>("item_id"),
                    "chunkIndex": row.get::<i64, _>("chunk_index"),
                    "chunkText": row.get::<String, _>("chunk_text"),
                    "category": row.get::<String, _>("category"),
                    "title": row.get::<String, _>("title"),
                    "filePath": row.get::<String, _>("file_path"),
                    "similarity": similarity,
                    "score": similarity,
                }),
            ))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    scored.truncate(limit.clamp(1, 100) as usize);
    Ok(scored.into_iter().map(|(_, value)| value).collect())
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
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_base_items")
        .fetch_one(db.pool())
        .await?;
    let indexed: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT item_id) FROM knowledge_embeddings",
    )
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

fn embed(text: &str) -> Vec<f32> {
    let mut vector = vec![0.0_f32; EMBEDDING_DIMENSIONS];
    let normalized = text.to_lowercase();
    for token in normalized
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|token| !token.is_empty())
    {
        let mut hash = 2_166_136_261_u32;
        for byte in token.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(16_777_619);
        }
        let index = hash as usize % EMBEDDING_DIMENSIONS;
        vector[index] += 1.0;
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}

fn cosine_similarity(left: &[f32], right: &[f32]) -> f64 {
    if left.len() != right.len() || left.is_empty() {
        return 0.0;
    }
    let dot = left
        .iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum::<f32>();
    let left_norm = left.iter().map(|value| value * value).sum::<f32>().sqrt();
    let right_norm = right.iter().map(|value| value * value).sum::<f32>().sqrt();
    if left_norm == 0.0 || right_norm == 0.0 {
        0.0
    } else {
        f64::from(dot / (left_norm * right_norm))
    }
}
