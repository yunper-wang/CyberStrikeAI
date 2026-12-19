use std::collections::HashSet;

use agent_core::{Message, Role, ToolSpec};

pub(crate) fn repair_orphaned_tool_results(messages: &[Message]) -> Vec<Message> {
    let mut known_calls = HashSet::new();
    let mut repaired = Vec::with_capacity(messages.len());
    for message in messages {
        match message.role {
            Role::Assistant => {
                known_calls.extend(message.tool_calls.iter().map(|call| call.id.clone()));
                repaired.push(message.clone());
            }
            Role::Tool => {
                if message
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|call_id| known_calls.contains(call_id))
                {
                    repaired.push(message.clone());
                }
            }
            Role::System | Role::User => repaired.push(message.clone()),
        }
    }
    repaired
}

pub(crate) fn unknown_tool_message(name: &str, tools: &[ToolSpec]) -> String {
    let mut ranked = tools
        .iter()
        .map(|tool| (similarity(name, &tool.name), tool.name.as_str()))
        .filter(|(score, _)| *score > 0)
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.cmp(right.1))
    });
    let suggestions = ranked
        .into_iter()
        .take(3)
        .map(|(_, name)| name)
        .collect::<Vec<_>>();
    if suggestions.is_empty() {
        return format!("unknown tool: {name}");
    }
    format!(
        "unknown tool: {name}. Did you mean {}? Use only tools exposed in this turn.",
        suggestions
            .iter()
            .map(|candidate| format!("`{candidate}`"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn similarity(requested: &str, candidate: &str) -> u32 {
    let requested = normalize(requested);
    let candidate = normalize(candidate);
    if requested.is_empty() || candidate.is_empty() {
        return 0;
    }
    let mut score = 0;
    if requested == candidate {
        score += 100;
    } else if candidate.contains(&requested) || requested.contains(&candidate) {
        score += 60;
    }
    let left = tokens(&requested);
    let right = tokens(&candidate);
    score += left.intersection(&right).count() as u32 * 20;
    let distance = levenshtein(&requested, &candidate) as u32;
    let longest = requested.len().max(candidate.len()) as u32;
    if longest > 0 && distance <= longest / 3 {
        score += 30u32.saturating_sub(distance);
    }
    score
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn tokens(value: &str) -> HashSet<&str> {
    value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect()
}

fn levenshtein(left: &str, right: &str) -> usize {
    let right_chars = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right_chars.len()).collect::<Vec<_>>();
    for (left_index, left_char) in left.chars().enumerate() {
        let mut current = vec![left_index + 1];
        for (right_index, right_char) in right_chars.iter().enumerate() {
            let substitution = previous[right_index] + usize::from(left_char != *right_char);
            current.push(
                (current[right_index] + 1)
                    .min(previous[right_index + 1] + 1)
                    .min(substitution),
            );
        }
        previous = current;
    }
    previous[right_chars.len()]
}

#[cfg(test)]
mod tests {
    use agent_core::{Message, Role};
    use serde_json::json;

    use super::*;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
            output_schema: None,
        }
    }

    #[test]
    fn removes_tool_results_without_a_matching_assistant_call() {
        let messages = vec![
            Message::user("go"),
            Message::tool("orphan", "probe", "untrusted", false),
            Message::assistant(
                Vec::new(),
                vec![agent_core::ToolCall {
                    id: "known".into(),
                    name: "probe".into(),
                    arguments: json!({}),
                    provider_id: None,
                }],
            ),
            Message::tool("known", "probe", "ok", false),
        ];

        let repaired = repair_orphaned_tool_results(&messages);

        assert!(!repaired
            .iter()
            .any(|message| message.role == Role::Tool && message.tool_call_id.as_deref() == Some("orphan")));
        assert!(repaired
            .iter()
            .any(|message| message.role == Role::Tool && message.tool_call_id.as_deref() == Some("known")));
    }

    #[test]
    fn suggests_similar_tools_for_an_unknown_tool() {
        let message = unknown_tool_message("web_serch", &[spec("web_search"), spec("asset_search")]);
        assert!(message.starts_with("unknown tool: web_serch"));
        assert!(message.contains("`web_search`"));
    }
}
