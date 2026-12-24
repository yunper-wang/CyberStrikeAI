mod jsonl;

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use agent_core::{ContentPart, Message};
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
/// Byte budgets: message counts alone do not bound memory when individual
/// messages carry large tool results (256 conversations x 1024 messages of
/// unbounded size was effectively no cap at all).
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_BYTES_PER_CONVERSATION: usize = 4 * 1024 * 1024;

/// Approximate retained size of one message: text/image payloads plus tool
/// call arguments. Deliberately an estimate (no serialization), used only
/// for eviction accounting.
fn message_bytes(message: &Message) -> usize {
    let content: usize = message
        .content
        .iter()
        .map(|part| match part {
            ContentPart::Text { text } => text.len(),
            ContentPart::Thinking { text, signature } => {
                text.len() + signature.as_deref().map_or(0, str::len)
            }
            ContentPart::Image { mime_type, data } => mime_type.len() + data.len(),
        })
        .sum();
    let calls: usize = message
        .tool_calls
        .iter()
        .map(|call| call.id.len() + call.name.len() + value_bytes(&call.arguments))
        .sum();
    content + calls + 64
}

fn value_bytes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => 8,
        serde_json::Value::String(text) => text.len() + 2,
        serde_json::Value::Array(items) => items.iter().map(value_bytes).sum::<usize>() + 2,
        serde_json::Value::Object(map) => {
            map.iter()
                .map(|(key, value)| key.len() + value_bytes(value))
                .sum::<usize>()
                + 2
        }
    }
}

struct StoreInner {
    conversations: HashMap<String, Vec<Message>>,
    /// Conversation ids in least-recently-appended order, for eviction.
    order: VecDeque<String>,
    /// Estimated retained bytes per conversation and in total.
    bytes: HashMap<String, usize>,
    total_bytes: usize,
    max_total_bytes: usize,
    max_bytes_per_conversation: usize,
}

impl StoreInner {
    fn remove_conversation(&mut self, conversation_id: &str) {
        self.conversations.remove(conversation_id);
        if let Some(bytes) = self.bytes.remove(conversation_id) {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }
}

pub struct InMemorySessionStore {
    inner: Mutex<StoreInner>,
}

impl Default for InMemorySessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySessionStore {
    pub fn new() -> Self {
        Self::with_byte_budgets(MAX_TOTAL_BYTES, MAX_BYTES_PER_CONVERSATION)
    }

    pub fn with_byte_budgets(max_total_bytes: usize, max_bytes_per_conversation: usize) -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                conversations: HashMap::new(),
                order: VecDeque::new(),
                bytes: HashMap::new(),
                total_bytes: 0,
                max_total_bytes: max_total_bytes.max(1),
                max_bytes_per_conversation: max_bytes_per_conversation.max(1),
            }),
        }
    }

    /// Estimated bytes currently retained across all conversations.
    pub fn retained_bytes(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.total_bytes)
            .unwrap_or_default()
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
                inner.remove_conversation(&oldest);
            }
            inner.order.push_back(conversation_id.to_owned());
        } else if let Some(position) = inner.order.iter().position(|id| id == conversation_id) {
            // Refresh recency so active conversations are evicted last.
            inner.order.remove(position);
            inner.order.push_back(conversation_id.to_owned());
        }
        {
            let conversation = inner
                .conversations
                .entry(conversation_id.to_owned())
                .or_default();
            conversation.extend_from_slice(messages);
            if conversation.len() > MAX_MESSAGES_PER_CONVERSATION {
                let excess = conversation.len() - MAX_MESSAGES_PER_CONVERSATION;
                conversation.drain(..excess);
            }
        }
        // Recompute this conversation's bytes after count trimming, then
        // drop oldest messages until the per-conversation budget holds.
        // The newest message is always kept, even if it alone exceeds the
        // budget, so a single oversized turn is not silently lost.
        let mut conversation_bytes: usize = inner
            .conversations
            .get(conversation_id)
            .map(|conversation| conversation.iter().map(message_bytes).sum())
            .unwrap_or_default();
        let max_bytes_per_conversation = inner.max_bytes_per_conversation;
        if conversation_bytes > max_bytes_per_conversation
            && let Some(conversation) = inner.conversations.get_mut(conversation_id)
        {
            let mut drop_count = 0;
            while conversation_bytes > max_bytes_per_conversation
                && drop_count + 1 < conversation.len()
            {
                conversation_bytes =
                    conversation_bytes.saturating_sub(message_bytes(&conversation[drop_count]));
                drop_count += 1;
            }
            conversation.drain(..drop_count);
        }
        let previous = inner
            .bytes
            .insert(conversation_id.to_owned(), conversation_bytes)
            .unwrap_or_default();
        inner.total_bytes = inner
            .total_bytes
            .saturating_sub(previous)
            .saturating_add(conversation_bytes);
        // Total budget: evict least-recently-appended conversations other
        // than the one just written.
        while inner.total_bytes > inner.max_total_bytes {
            let Some(position) = inner.order.iter().position(|id| id != conversation_id) else {
                break;
            };
            let oldest = inner
                .order
                .remove(position)
                .expect("position from order scan");
            inner.remove_conversation(&oldest);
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
    async fn byte_budget_evicts_oldest_conversations() {
        // Each message ~1064 estimated bytes; total budget fits about two.
        let store = InMemorySessionStore::with_byte_budgets(2_500, 10_000);
        for index in 0..6 {
            store
                .append(&format!("c{index}"), &[Message::user("x".repeat(1_000))])
                .await
                .expect("append");
            assert!(
                store.retained_bytes() <= 2_500,
                "retained {} exceeds budget after c{index}",
                store.retained_bytes()
            );
        }
        assert!(store.snapshot("c0").is_empty(), "oldest evicted");
        assert_eq!(store.snapshot("c5").len(), 1, "newest kept");
    }

    #[tokio::test]
    async fn per_conversation_byte_budget_drops_oldest_messages() {
        let store = InMemorySessionStore::with_byte_budgets(1_000_000, 2_500);
        for index in 0..6 {
            store
                .append(
                    "c",
                    &[Message::user(format!("m{index}-{}", "x".repeat(1_000)))],
                )
                .await
                .expect("append");
        }
        let snapshot = store.snapshot("c");
        assert!(
            snapshot.len() < 6,
            "old messages dropped: {}",
            snapshot.len()
        );
        assert!(
            snapshot
                .last()
                .is_some_and(|message| message.text().starts_with("m5-")),
            "newest message kept"
        );
        assert!(store.retained_bytes() <= 2_500);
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
