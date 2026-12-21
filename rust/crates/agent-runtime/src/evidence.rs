use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_core::{RunRequest, ToolCall, ToolResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex as AsyncMutex;

const MAX_EVIDENCE_CONTENT_BYTES: usize = 256 * 1024;
const MAX_EVIDENCE_STRUCTURED_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum EvidenceStoreError {
    #[error("evidence store failed: {0}")]
    Backend(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    ToolObservation,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvidenceRecord {
    pub id: String,
    pub run_id: String,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    pub tool_name: String,
    pub source: EvidenceSource,
    pub content: String,
    pub is_error: bool,
    pub truncated: bool,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
}

impl EvidenceRecord {
    pub fn from_tool_result(request: &RunRequest, call: &ToolCall, result: &ToolResult) -> Self {
        let id = result
            .execution_id
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("{}:{}", request.run_id, call.id));
        let raw_content = if result.content.is_empty() {
            result
                .structured
                .as_ref()
                .map(Value::to_string)
                .unwrap_or_default()
        } else {
            result.content.clone()
        };
        let (content, truncated) = bound_utf8(&raw_content, MAX_EVIDENCE_CONTENT_BYTES);
        let structured = result
            .structured
            .as_ref()
            .filter(|value| {
                serde_json::to_vec(value)
                    .map(|encoded| encoded.len() <= MAX_EVIDENCE_STRUCTURED_BYTES)
                    .unwrap_or(false)
            })
            .cloned();
        Self {
            id,
            run_id: request.run_id.clone(),
            conversation_id: request.conversation_id.clone(),
            execution_id: result.execution_id.clone(),
            tool_name: call.name.clone(),
            source: EvidenceSource::ToolObservation,
            content,
            is_error: result.is_error,
            truncated,
            created_at_ms: now_unix_ms(),
            structured,
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn bound_utf8(content: &str, max_bytes: usize) -> (String, bool) {
    if content.len() <= max_bytes {
        return (content.to_owned(), false);
    }
    let marker = "\n[evidence truncated]";
    if max_bytes <= marker.len() {
        return (truncate_utf8(content, max_bytes), true);
    }
    let mut bounded = truncate_utf8(content, max_bytes - marker.len());
    bounded.push_str(marker);
    (bounded, true)
}

fn truncate_utf8(content: &str, max_bytes: usize) -> String {
    if content.len() <= max_bytes {
        return content.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    content[..end].to_owned()
}

#[async_trait]
pub trait EvidenceStore: Send + Sync {
    async fn append(&self, record: EvidenceRecord) -> Result<bool, EvidenceStoreError>;
    async fn get(&self, id: &str) -> Result<Option<EvidenceRecord>, EvidenceStoreError>;
    async fn list(&self) -> Result<Vec<EvidenceRecord>, EvidenceStoreError>;
    async fn list_by_run(&self, run_id: &str) -> Result<Vec<EvidenceRecord>, EvidenceStoreError>;
}

#[derive(Default)]
struct MemoryEvidenceState {
    records: HashMap<String, EvidenceRecord>,
    order: Vec<String>,
}

impl MemoryEvidenceState {
    fn append(&mut self, record: EvidenceRecord) -> bool {
        if self.records.contains_key(&record.id) {
            return false;
        }
        self.order.push(record.id.clone());
        self.records.insert(record.id.clone(), record);
        true
    }

    fn list(&self) -> Vec<EvidenceRecord> {
        self.order
            .iter()
            .filter_map(|id| self.records.get(id).cloned())
            .collect()
    }
}

#[derive(Default)]
pub struct InMemoryEvidenceStore {
    state: Mutex<MemoryEvidenceState>,
}

impl InMemoryEvidenceStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .expect("evidence store mutex poisoned")
            .records
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl EvidenceStore for InMemoryEvidenceStore {
    async fn append(&self, record: EvidenceRecord) -> Result<bool, EvidenceStoreError> {
        let mut state = self
            .state
            .lock()
            .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
        Ok(state.append(record))
    }

    async fn get(&self, id: &str) -> Result<Option<EvidenceRecord>, EvidenceStoreError> {
        let state = self
            .state
            .lock()
            .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
        Ok(state.records.get(id).cloned())
    }

    async fn list(&self) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
        let state = self
            .state
            .lock()
            .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
        Ok(state.list())
    }

    async fn list_by_run(&self, run_id: &str) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
        Ok(self
            .list()
            .await?
            .into_iter()
            .filter(|record| record.run_id == run_id)
            .collect())
    }
}

pub struct JsonlEvidenceStore {
    path: PathBuf,
    append_lock: AsyncMutex<()>,
    state: Mutex<MemoryEvidenceState>,
}

impl JsonlEvidenceStore {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, EvidenceStoreError> {
        let path = path.as_ref().to_path_buf();
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(EvidenceStoreError::Backend(format!(
                    "failed to read evidence log {}: {error}",
                    path.display()
                )));
            }
        };

        let mut state = MemoryEvidenceState::default();
        let mut valid_len = 0usize;
        let mut truncated_tail = false;
        for segment in content.split_inclusive('\n') {
            let trimmed = segment.trim();
            if trimmed.is_empty() {
                valid_len += segment.len();
                continue;
            }
            match serde_json::from_str::<EvidenceRecord>(trimmed) {
                Ok(record) => {
                    state.append(record);
                    valid_len += segment.len();
                }
                Err(error) => {
                    if segment.ends_with('\n') {
                        return Err(EvidenceStoreError::Backend(format!(
                            "corrupted evidence log {}: {error}",
                            path.display()
                        )));
                    }
                    truncated_tail = true;
                    break;
                }
            }
        }

        if valid_len < content.len() {
            let file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .await
                .map_err(|error| {
                    EvidenceStoreError::Backend(format!(
                        "failed to repair evidence log {}: {error}",
                        path.display()
                    ))
                })?;
            file.set_len(valid_len as u64).await.map_err(|error| {
                EvidenceStoreError::Backend(format!(
                    "failed to truncate evidence log {}: {error}",
                    path.display()
                ))
            })?;
            file.sync_data().await.map_err(|error| {
                EvidenceStoreError::Backend(format!(
                    "failed to sync repaired evidence log {}: {error}",
                    path.display()
                ))
            })?;
        } else if !content.is_empty() && !content.ends_with('\n') && !truncated_tail {
            let mut file = tokio::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .await
                .map_err(|error| {
                    EvidenceStoreError::Backend(format!(
                        "failed to normalize evidence log {}: {error}",
                        path.display()
                    ))
                })?;
            file.write_all(b"\n").await.map_err(|error| {
                EvidenceStoreError::Backend(format!(
                    "failed to normalize evidence log {}: {error}",
                    path.display()
                ))
            })?;
            file.sync_data().await.map_err(|error| {
                EvidenceStoreError::Backend(format!(
                    "failed to normalize evidence log {}: {error}",
                    path.display()
                ))
            })?;
        }

        Ok(Self {
            path,
            append_lock: AsyncMutex::new(()),
            state: Mutex::new(state),
        })
    }

    async fn append_record(&self, record: &EvidenceRecord) -> Result<(), EvidenceStoreError> {
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|error| {
                EvidenceStoreError::Backend(format!(
                    "failed to create evidence log directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let mut line = serde_json::to_vec(record).map_err(|error| {
            EvidenceStoreError::Backend(format!("failed to encode evidence record: {error}"))
        })?;
        line.push(b'\n');
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .await
            .map_err(|error| {
                EvidenceStoreError::Backend(format!(
                    "failed to open evidence log {}: {error}",
                    self.path.display()
                ))
            })?;
        file.write_all(&line).await.map_err(|error| {
            EvidenceStoreError::Backend(format!(
                "failed to append evidence log {}: {error}",
                self.path.display()
            ))
        })?;
        file.sync_data().await.map_err(|error| {
            EvidenceStoreError::Backend(format!(
                "failed to sync evidence log {}: {error}",
                self.path.display()
            ))
        })?;
        Ok(())
    }
}

#[async_trait]
impl EvidenceStore for JsonlEvidenceStore {
    async fn append(&self, record: EvidenceRecord) -> Result<bool, EvidenceStoreError> {
        let _append_guard = self.append_lock.lock().await;
        {
            let state = self
                .state
                .lock()
                .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
            if state.records.contains_key(&record.id) {
                return Ok(false);
            }
        }
        self.append_record(&record).await?;
        let mut state = self
            .state
            .lock()
            .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
        Ok(state.append(record))
    }

    async fn get(&self, id: &str) -> Result<Option<EvidenceRecord>, EvidenceStoreError> {
        let state = self
            .state
            .lock()
            .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
        Ok(state.records.get(id).cloned())
    }

    async fn list(&self) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
        let state = self
            .state
            .lock()
            .map_err(|error| EvidenceStoreError::Backend(error.to_string()))?;
        Ok(state.list())
    }

    async fn list_by_run(&self, run_id: &str) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
        Ok(self
            .list()
            .await?
            .into_iter()
            .filter(|record| record.run_id == run_id)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, run_id: &str, content: &str) -> EvidenceRecord {
        EvidenceRecord {
            id: id.into(),
            run_id: run_id.into(),
            conversation_id: "conv".into(),
            execution_id: Some(id.into()),
            tool_name: "probe".into(),
            source: EvidenceSource::ToolObservation,
            content: content.into(),
            is_error: false,
            truncated: false,
            created_at_ms: 1,
            structured: None,
        }
    }

    #[tokio::test]
    async fn evidence_log_is_append_only_and_survives_reopen() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("evidence.jsonl");
        let store = JsonlEvidenceStore::open(&path).await.expect("open");
        assert!(
            store
                .append(record("exec-1", "run-1", "first"))
                .await
                .unwrap()
        );
        assert!(
            !store
                .append(record("exec-1", "run-1", "duplicate"))
                .await
                .unwrap()
        );

        let reopened = JsonlEvidenceStore::open(&path).await.expect("reopen");
        let records = reopened.list_by_run("run-1").await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].content, "first");
    }

    #[tokio::test]
    async fn evidence_log_repairs_a_truncated_tail() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("evidence.jsonl");
        let store = JsonlEvidenceStore::open(&path).await.expect("open");
        store
            .append(record("exec-1", "run-1", "first"))
            .await
            .unwrap();
        drop(store);

        let mut content = tokio::fs::read_to_string(&path).await.unwrap();
        content.push_str("{\"id\":\"broken\"");
        tokio::fs::write(&path, content).await.unwrap();

        let reopened = JsonlEvidenceStore::open(&path).await.expect("reopen");
        assert_eq!(reopened.list().await.unwrap().len(), 1);
    }

    #[test]
    fn bounds_large_evidence_content_without_breaking_utf8() {
        let content = "证".repeat(200_000);
        let bounded = bound_utf8(&content, 1024);
        assert!(bounded.1);
        assert!(bounded.0.is_char_boundary(bounded.0.len()));
        assert!(bounded.0.len() <= 1024);
    }
}
