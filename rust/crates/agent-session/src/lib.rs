mod jsonl;

use std::collections::{HashMap, VecDeque};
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

/// Bounds for the in-memory store. The server persists conversations in
/// SQLite and passes history explicitly, so this store is only a fallback;
/// without caps it duplicated every message (including tool results) for
/// every conversation for the life of the process.
const MAX_CONVERSATIONS: usize = 256;
const MAX_MESSAGES_PER_CONVERSATION: usize = 1024;

#[derive(Default)]
struct StoreInner {
    conversations: HashMap<String, Vec<Message>>,
    /// Conversation ids in least-recently-appended order, for eviction.
    order: VecDeque<String>,
}

#[derive(Default)]
pub struct InMemorySessionStore {
    inner: Mutex<StoreInner>,
}

impl InMemorySessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self, conversation_id: &str) -> Vec<Message> {
        self.inner
            .lock()
            .expect("session store mutex poisoned")
            .conversations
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
        let mut inner = self
            .inner
            .lock()
            .map_err(|error| SessionError::Backend(error.to_string()))?;
        if !inner.conversations.contains_key(conversation_id) {
            while inner.conversations.len() >= MAX_CONVERSATIONS {
                let Some(oldest) = inner.order.pop_front() else {
                    break;
                };
                inner.conversations.remove(&oldest);
            }
            inner.order.push_back(conversation_id.to_owned());
        } else if let Some(position) = inner.order.iter().position(|id| id == conversation_id) {
            // Refresh recency so active conversations are evicted last.
            inner.order.remove(position);
            inner.order.push_back(conversation_id.to_owned());
        }
        let conversation = inner
            .conversations
            .entry(conversation_id.to_owned())
            .or_default();
        conversation.extend_from_slice(messages);
        if conversation.len() > MAX_MESSAGES_PER_CONVERSATION {
            let excess = conversation.len() - MAX_MESSAGES_PER_CONVERSATION;
            conversation.drain(..excess);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(count: usize) -> Vec<Message> {
        (0..count)
            .map(|index| Message::user(format!("m{index}")))
            .collect()
    }

    #[tokio::test]
    async fn evicts_least_recently_appended_conversations() {
        let store = InMemorySessionStore::new();
        for index in 0..MAX_CONVERSATIONS {
            store
                .append(&format!("c{index}"), &messages(1))
                .await
                .expect("append");
        }
        // Touch c0 so c1 becomes the eviction candidate.
        store.append("c0", &messages(1)).await.expect("append");
        store
            .append("overflow", &messages(1))
            .await
            .expect("append");
        assert_eq!(store.snapshot("c0").len(), 2);
        assert!(store.snapshot("c1").is_empty());
        assert_eq!(store.snapshot("overflow").len(), 1);
    }

    #[tokio::test]
    async fn caps_messages_per_conversation_keeping_newest() {
        let store = InMemorySessionStore::new();
        store
            .append("c", &messages(MAX_MESSAGES_PER_CONVERSATION + 10))
            .await
            .expect("append");
        let snapshot = store.snapshot("c");
        assert_eq!(snapshot.len(), MAX_MESSAGES_PER_CONVERSATION);
        assert_eq!(
            snapshot.first(),
            Some(&Message::user("m10")),
            "oldest messages are dropped first"
        );
    }
}
