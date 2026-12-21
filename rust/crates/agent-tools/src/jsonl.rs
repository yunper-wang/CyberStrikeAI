use std::collections::HashMap;
use std::path::{Path, PathBuf};

use agent_core::ToolResult;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::{BeginExecution, ExecutionStoreError, StoredExecution, ToolExecutionStore};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum ExecutionLogRecord {
    InFlight {
        execution_id: String,
    },
    Completed {
        execution_id: String,
        result: ToolResult,
    },
    Uncertain {
        execution_id: String,
    },
}

pub struct JsonlToolExecutionStore {
    path: PathBuf,
    records: Mutex<HashMap<String, StoredExecution>>,
}

impl JsonlToolExecutionStore {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, ExecutionStoreError> {
        let path = path.as_ref().to_path_buf();
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(ExecutionStoreError::Backend(format!(
                    "failed to read execution log {}: {error}",
                    path.display()
                )));
            }
        };

        let mut records = HashMap::new();
        let mut valid_len = 0usize;
        let mut truncated_tail = false;

        for segment in content.split_inclusive('\n') {
            let trimmed = segment.trim();
            if trimmed.is_empty() {
                valid_len += segment.len();
                continue;
            }

            match serde_json::from_str::<ExecutionLogRecord>(trimmed) {
                Ok(record) => {
                    apply_record(&mut records, record);
                    valid_len += segment.len();
                }
                Err(error) => {
                    if segment.ends_with('\n') {
                        return Err(ExecutionStoreError::Backend(format!(
                            "corrupted execution log {}: {error}",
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
                    ExecutionStoreError::Backend(format!(
                        "failed to repair execution log {}: {error}",
                        path.display()
                    ))
                })?;
            file.set_len(valid_len as u64).await.map_err(|error| {
                ExecutionStoreError::Backend(format!(
                    "failed to truncate execution log {}: {error}",
                    path.display()
                ))
            })?;
            file.sync_data().await.map_err(|error| {
                ExecutionStoreError::Backend(format!(
                    "failed to sync repaired execution log {}: {error}",
                    path.display()
                ))
            })?;
        } else if !content.is_empty() && !content.ends_with('\n') && !truncated_tail {
            let mut file = tokio::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .await
                .map_err(|error| {
                    ExecutionStoreError::Backend(format!(
                        "failed to normalize execution log {}: {error}",
                        path.display()
                    ))
                })?;
            file.write_all(b"\n").await.map_err(|error| {
                ExecutionStoreError::Backend(format!(
                    "failed to normalize execution log {}: {error}",
                    path.display()
                ))
            })?;
            file.sync_data().await.map_err(|error| {
                ExecutionStoreError::Backend(format!(
                    "failed to sync execution log {}: {error}",
                    path.display()
                ))
            })?;
        }

        Ok(Self {
            path,
            records: Mutex::new(records),
        })
    }

    pub async fn len(&self) -> usize {
        self.records.lock().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
    }

    async fn append_record(&self, record: &ExecutionLogRecord) -> Result<(), ExecutionStoreError> {
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|error| {
                ExecutionStoreError::Backend(format!(
                    "failed to create execution log directory {}: {error}",
                    parent.display()
                ))
            })?;
        }

        let mut line = serde_json::to_vec(record).map_err(|error| {
            ExecutionStoreError::Backend(format!("failed to encode execution record: {error}"))
        })?;
        line.push(b'\n');

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .await
            .map_err(|error| {
                ExecutionStoreError::Backend(format!(
                    "failed to open execution log {}: {error}",
                    self.path.display()
                ))
            })?;
        file.write_all(&line).await.map_err(|error| {
            ExecutionStoreError::Backend(format!(
                "failed to append execution log {}: {error}",
                self.path.display()
            ))
        })?;
        file.sync_data().await.map_err(|error| {
            ExecutionStoreError::Backend(format!(
                "failed to sync execution log {}: {error}",
                self.path.display()
            ))
        })?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl ToolExecutionStore for JsonlToolExecutionStore {
    async fn begin(&self, execution_id: &str) -> Result<BeginExecution, ExecutionStoreError> {
        let mut records = self.records.lock().await;
        match records.get(execution_id) {
            None => {
                self.append_record(&ExecutionLogRecord::InFlight {
                    execution_id: execution_id.to_owned(),
                })
                .await?;
                records.insert(execution_id.to_owned(), StoredExecution::InFlight);
                Ok(BeginExecution::Execute)
            }
            Some(StoredExecution::Completed(result)) => Ok(BeginExecution::Reuse(result.clone())),
            Some(StoredExecution::InFlight | StoredExecution::Uncertain) => {
                Ok(BeginExecution::Uncertain)
            }
        }
    }

    async fn complete(
        &self,
        execution_id: &str,
        result: &ToolResult,
    ) -> Result<(), ExecutionStoreError> {
        let mut records = self.records.lock().await;
        self.append_record(&ExecutionLogRecord::Completed {
            execution_id: execution_id.to_owned(),
            result: result.clone(),
        })
        .await?;
        records.insert(
            execution_id.to_owned(),
            StoredExecution::Completed(result.clone()),
        );
        Ok(())
    }

    async fn mark_uncertain(&self, execution_id: &str) -> Result<(), ExecutionStoreError> {
        let mut records = self.records.lock().await;
        self.append_record(&ExecutionLogRecord::Uncertain {
            execution_id: execution_id.to_owned(),
        })
        .await?;
        records.insert(execution_id.to_owned(), StoredExecution::Uncertain);
        Ok(())
    }
}

fn apply_record(records: &mut HashMap<String, StoredExecution>, record: ExecutionLogRecord) {
    match record {
        ExecutionLogRecord::InFlight { execution_id } => {
            records.insert(execution_id, StoredExecution::InFlight);
        }
        ExecutionLogRecord::Completed {
            execution_id,
            result,
        } => {
            records.insert(execution_id, StoredExecution::Completed(result));
        }
        ExecutionLogRecord::Uncertain { execution_id } => {
            records.insert(execution_id, StoredExecution::Uncertain);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BeginExecution;

    #[tokio::test]
    async fn persists_completed_receipt_across_reopen() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("executions.jsonl");
        let store = JsonlToolExecutionStore::open(&path).await.expect("open");

        assert_eq!(
            store.begin("exec-1").await.expect("begin"),
            BeginExecution::Execute
        );
        let result = ToolResult::ok("done");
        store.complete("exec-1", &result).await.expect("complete");

        let reopened = JsonlToolExecutionStore::open(&path).await.expect("reopen");
        assert_eq!(
            reopened.begin("exec-1").await.expect("begin"),
            BeginExecution::Reuse(result)
        );
        assert_eq!(reopened.len().await, 1);
    }

    #[tokio::test]
    async fn persists_in_flight_as_uncertain_after_reopen() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("executions.jsonl");
        let store = JsonlToolExecutionStore::open(&path).await.expect("open");
        assert_eq!(
            store.begin("exec-2").await.expect("begin"),
            BeginExecution::Execute
        );
        drop(store);

        let reopened = JsonlToolExecutionStore::open(&path).await.expect("reopen");
        assert_eq!(
            reopened.begin("exec-2").await.expect("begin"),
            BeginExecution::Uncertain
        );
    }

    #[tokio::test]
    async fn persists_explicit_uncertain_state() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("executions.jsonl");
        let store = JsonlToolExecutionStore::open(&path).await.expect("open");
        store
            .mark_uncertain("exec-3")
            .await
            .expect("mark uncertain");
        drop(store);

        let reopened = JsonlToolExecutionStore::open(&path).await.expect("reopen");
        assert_eq!(
            reopened.begin("exec-3").await.expect("begin"),
            BeginExecution::Uncertain
        );
    }

    #[tokio::test]
    async fn repairs_truncated_tail_without_losing_completed_receipts() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("executions.jsonl");
        let store = JsonlToolExecutionStore::open(&path).await.expect("open");
        store
            .complete("exec-4", &ToolResult::ok("completed"))
            .await
            .expect("complete");
        drop(store);

        let mut content = tokio::fs::read_to_string(&path).await.expect("read");
        content.push_str("{\"event\":\"in_flight\",\"execution_id\":\"trunc");
        tokio::fs::write(&path, content).await.expect("write tail");

        let reopened = JsonlToolExecutionStore::open(&path).await.expect("reopen");
        assert_eq!(
            reopened.begin("exec-4").await.expect("begin"),
            BeginExecution::Reuse(ToolResult::ok("completed"))
        );
        assert_eq!(
            reopened.begin("exec-5").await.expect("begin"),
            BeginExecution::Execute
        );
        drop(reopened);

        let final_store = JsonlToolExecutionStore::open(&path).await.expect("reopen");
        assert_eq!(
            final_store.begin("exec-4").await.expect("begin"),
            BeginExecution::Reuse(ToolResult::ok("completed"))
        );
        assert_eq!(
            final_store.begin("exec-5").await.expect("begin"),
            BeginExecution::Uncertain
        );
    }
}
