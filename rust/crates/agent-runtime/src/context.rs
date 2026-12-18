use agent_core::{ContentPart, Message, Role, RuntimeError};
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct CompactionResult {
    pub messages: Vec<Message>,
    pub summary: Option<String>,
    pub dropped_messages: usize,
}

#[async_trait]
pub trait ContextCompactor: Send + Sync {
    async fn compact(&self, messages: &[Message]) -> Result<CompactionResult, RuntimeError>;
}

#[derive(Debug, Clone, Copy)]
pub struct SlidingWindowCompactor {
    pub max_messages: usize,
    pub max_chars: usize,
}

impl SlidingWindowCompactor {
    pub fn new(max_messages: usize, max_chars: usize) -> Self {
        Self {
            max_messages: max_messages.max(1),
            max_chars: max_chars.max(1),
        }
    }

    fn summarize(dropped: &[Message], max_chars: usize) -> String {
        let mut lines = Vec::new();
        for message in dropped {
            let text = message.text();
            if text.trim().is_empty() {
                continue;
            }
            let role = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            lines.push(format!("{role}: {}", truncate_chars(text.trim(), 160)));
        }
        truncate_chars(&lines.join("\n"), max_chars)
    }
}

#[async_trait]
impl ContextCompactor for SlidingWindowCompactor {
    async fn compact(&self, messages: &[Message]) -> Result<CompactionResult, RuntimeError> {
        let total_chars: usize = messages.iter().map(message_chars).sum();
        if messages.len() <= self.max_messages && total_chars <= self.max_chars {
            return Ok(CompactionResult {
                messages: messages.to_vec(),
                summary: None,
                dropped_messages: 0,
            });
        }

        let units = group_into_turn_units(messages);
        let mut kept_units: Vec<&[Message]> = Vec::new();
        let mut kept_messages = 0usize;
        let mut kept_chars = 0usize;

        for unit in units.iter().rev() {
            let unit_chars: usize = unit.iter().map(message_chars).sum();
            let would_overflow = kept_messages + unit.len() > self.max_messages
                || kept_chars + unit_chars > self.max_chars;
            if !kept_units.is_empty() && would_overflow {
                break;
            }
            kept_units.push(unit.as_slice());
            kept_messages += unit.len();
            kept_chars += unit_chars;
        }
        kept_units.reverse();

        let kept_count = kept_messages;
        let dropped_count = messages.len().saturating_sub(kept_count);
        if dropped_count == 0 {
            return Ok(CompactionResult {
                messages: messages.to_vec(),
                summary: None,
                dropped_messages: 0,
            });
        }

        let dropped_prefix_len = messages.len().saturating_sub(kept_count);
        let summary = Self::summarize(
            &messages[..dropped_prefix_len],
            self.max_chars.min(4_000),
        );

        let mut compacted = Vec::with_capacity(kept_count + 1);
        if !summary.is_empty() {
            compacted.push(Message::user(format!(
                "<conversation_summary>\n{summary}\n</conversation_summary>"
            )));
        }
        for unit in kept_units {
            compacted.extend_from_slice(unit);
        }

        Ok(CompactionResult {
            messages: compacted,
            summary: Some(summary),
            dropped_messages: dropped_count,
        })
    }
}

fn group_into_turn_units(messages: &[Message]) -> Vec<Vec<Message>> {
    let mut units: Vec<Vec<Message>> = Vec::new();
    for message in messages {
        if message.role == Role::User || units.is_empty() {
            units.push(Vec::new());
        }
        units
            .last_mut()
            .expect("units must not be empty")
            .push(message.clone());
    }
    units
}

fn message_chars(message: &Message) -> usize {
    message
        .content
        .iter()
        .map(|part| match part {
            ContentPart::Text { text } | ContentPart::Thinking { text } => text.chars().count(),
            ContentPart::Image { data, .. } => data.chars().count(),
        })
        .sum::<usize>()
        + message
            .tool_calls
            .iter()
            .map(|call| call.name.chars().count() + call.arguments.to_string().chars().count())
            .sum::<usize>()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push_str("...");
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn compacts_old_turns_into_summary_and_keeps_recent_turns() {
        let compactor = SlidingWindowCompactor::new(3, 200);
        let messages = vec![
            Message::user("u1"),
            Message::user("assistant one"),
            Message::user("u2"),
            Message::user("assistant two"),
            Message::user("u3"),
            Message::user("assistant three"),
            Message::user("u4"),
        ];
        let result = compactor.compact(&messages).await.expect("compact");
        assert!(result.dropped_messages > 0);
        assert!(result
            .messages
            .first()
            .expect("summary")
            .text()
            .starts_with("<conversation_summary>"));
        assert_eq!(result.messages.last().expect("last").text(), "u4");
        assert!(result.messages.len() <= 4);
    }

    #[tokio::test]
    async fn no_compaction_when_within_limits() {
        let compactor = SlidingWindowCompactor::new(10, 1_000);
        let messages = vec![Message::user("hello"), Message::user("world")];
        let result = compactor.compact(&messages).await.expect("compact");
        assert_eq!(result.dropped_messages, 0);
        assert_eq!(result.messages, messages);
        assert!(result.summary.is_none());
    }
}
