mod jsonl;

use std::collections::HashMap;
use std::sync::Mutex;

use agent_core::Message;
use async_trait::async_trait;

pub use jsonl::JsonlSessionStore;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session store failed: {0}")]
    Backend(String),
}

#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn load(&self, conversation_id: &str) -> Result<Vec<Message>, SessionError>;
    async fn append(&self, conversation_id: &str, messages: &[Message])
    -> Result<(), SessionError>;
}

#[derive(Default)]
pub struct InMemorySessionStore {
    conversations: Mutex<HashMap<String, Vec<Message>>>,
}

impl InMemorySessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self, conversation_id: &str) -> Vec<Message> {
        self.conversations
            .lock()
            .expect("session store mutex poisoned")
            .get(conversation_id)
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait]
impl SessionStore for InMemorySessionStore {
    async fn load(&self, conversation_id: &str) -> Result<Vec<Message>, SessionError> {
        Ok(self.snapshot(conversation_id))
    }

    async fn append(
        &self,
        conversation_id: &str,
        messages: &[Message],
    ) -> Result<(), SessionError> {
        let mut conversations = self
            .conversations
            .lock()
            .map_err(|error| SessionError::Backend(error.to_string()))?;
        conversations
            .entry(conversation_id.to_owned())
            .or_default()
            .extend_from_slice(messages);
        Ok(())
    }
}
