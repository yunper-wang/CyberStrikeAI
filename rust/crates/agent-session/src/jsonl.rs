use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_core::Message;
use async_trait::async_trait;
use tokio::io::AsyncWriteExt;

use crate::{SessionError, SessionStore};

pub struct JsonlSessionStore {
    directory: PathBuf,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl JsonlSessionStore {
    pub fn new(directory: impl AsRef<Path>) -> Self {
        Self {
            directory: directory.as_ref().to_path_buf(),
            locks: Mutex::new(HashMap::new()),
        }
    }

    fn path_for(&self, conversation_id: &str) -> PathBuf {
        self.directory
            .join(format!("{}.jsonl", encode_filename(conversation_id)))
    }

    fn conversation_lock(&self, conversation_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .expect("session lock mutex poisoned")
            .entry(conversation_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

#[async_trait]
impl SessionStore for JsonlSessionStore {
    async fn load(&self, conversation_id: &str) -> Result<Vec<Message>, SessionError> {
        let lock = self.conversation_lock(conversation_id);
        let _guard = lock.lock().await;

        let path = self.path_for(conversation_id);
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(SessionError::Backend(format!(
                    "failed to read {}: {error}",
                    path.display()
                )));
            }
        };

        let mut messages = Vec::new();
        for (index, line) in content.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let message: Message = serde_json::from_str(line).map_err(|error| {
                SessionError::Backend(format!(
                    "corrupted session file {} at line {}: {error}",
                    path.display(),
                    index + 1
                ))
            })?;
            messages.push(message);
        }
        Ok(messages)
    }

    async fn append(
        &self,
        conversation_id: &str,
        messages: &[Message],
    ) -> Result<(), SessionError> {
        if messages.is_empty() {
            return Ok(());
        }

        let lock = self.conversation_lock(conversation_id);
        let _guard = lock.lock().await;

        tokio::fs::create_dir_all(&self.directory)
            .await
            .map_err(|error| {
                SessionError::Backend(format!(
                    "failed to create session directory {}: {error}",
                    self.directory.display()
                ))
            })?;

        let path = self.path_for(conversation_id);
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .map_err(|error| {
                SessionError::Backend(format!(
                    "failed to open session file {}: {error}",
                    path.display()
                ))
            })?;

        let mut buffer = Vec::new();
        for message in messages {
            serde_json::to_writer(&mut buffer, message).map_err(|error| {
                SessionError::Backend(format!("failed to encode session message: {error}"))
            })?;
            buffer.push(b'\n');
        }

        file.write_all(&buffer).await.map_err(|error| {
            SessionError::Backend(format!(
                "failed to append session file {}: {error}",
                path.display()
            ))
        })?;
        file.flush().await.map_err(|error| {
            SessionError::Backend(format!(
                "failed to flush session file {}: {error}",
                path.display()
            ))
        })?;
        Ok(())
    }
}

fn encode_filename(conversation_id: &str) -> String {
    let mut encoded = String::with_capacity(conversation_id.len() * 2);
    for byte in conversation_id.as_bytes() {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persists_and_reloads_messages_across_store_instances() {
        let directory = tempfile::tempdir().expect("tempdir");
        let store = JsonlSessionStore::new(directory.path());
        let messages = vec![
            Message::user("hello"),
            Message::assistant(
                vec![agent_core::ContentPart::Text {
                    text: "world".into(),
                }],
                Vec::new(),
            ),
        ];

        store.append("conv-1", &messages).await.expect("append");
        let reopened = JsonlSessionStore::new(directory.path());
        let loaded = reopened.load("conv-1").await.expect("load");
        assert_eq!(loaded, messages);

        store
            .append("conv-1", &[Message::user("next")])
            .await
            .expect("append again");
        let loaded = reopened.load("conv-1").await.expect("load again");
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[2], Message::user("next"));
    }

    #[tokio::test]
    async fn missing_conversation_returns_empty_list() {
        let directory = tempfile::tempdir().expect("tempdir");
        let store = JsonlSessionStore::new(directory.path());
        assert!(store.load("missing").await.expect("load").is_empty());
    }

    #[tokio::test]
    async fn conversation_id_is_encoded_into_a_safe_filename() {
        let directory = tempfile::tempdir().expect("tempdir");
        let store = JsonlSessionStore::new(directory.path());
        store
            .append("../../escape", &[Message::user("safe")])
            .await
            .expect("append");

        let entries: Vec<_> = std::fs::read_dir(directory.path())
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        let name = entries[0].to_string_lossy();
        assert!(name.ends_with(".jsonl"));
        assert!(!name.contains('/') && !name.contains(".."));
    }
}
