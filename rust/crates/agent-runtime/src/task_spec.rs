use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScopedTaskSpec {
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_outputs: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_artifacts: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engagement_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<String>,
}

impl ScopedTaskSpec {
    pub fn from_arguments(arguments: &Value) -> Result<Option<Self>, String> {
        let objective = arguments
            .get("objective")
            .and_then(Value::as_str)
            .or_else(|| arguments.get("prompt").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let Some(objective) = objective else {
            return Ok(None);
        };
        let scope = parse_scope(arguments.get("scope"))?;
        let inputs = arguments
            .get("inputs")
            .cloned()
            .filter(|value| !value.is_null());
        let expected_outputs = parse_value_list(arguments.get("expected_outputs"))?;
        let parent_artifacts = parse_value_list(arguments.get("parent_artifacts"))?;
        let constraints = parse_string_list(arguments.get("constraints"))?;
        let engagement_id = optional_string(arguments.get("engagement_id"))?;
        let parent_agent = optional_string(arguments.get("parent_agent"))?;
        Ok(Some(Self {
            objective: truncate(objective, 16_000),
            scope,
            inputs,
            expected_outputs,
            parent_artifacts,
            engagement_id,
            parent_agent,
            constraints,
        }))
    }

    pub fn render(&self) -> String {
        let mut sections = vec![format!("# Objective\n{}", self.objective)];
        if let Some(scope) = self.scope.as_deref().filter(|value| !value.is_empty()) {
            sections.push(format!("## Scope\n{scope}"));
        }
        if let Some(inputs) = &self.inputs {
            sections.push(format!(
                "## Inputs\n```json\n{}\n```",
                serde_json::to_string_pretty(inputs).unwrap_or_else(|_| inputs.to_string())
            ));
        }
        if !self.expected_outputs.is_empty() {
            sections.push(format!(
                "## Expected outputs\n{}",
                render_list(&self.expected_outputs)
            ));
        }
        if !self.parent_artifacts.is_empty() {
            sections.push(format!(
                "## Parent artifacts\n{}",
                render_list(&self.parent_artifacts)
            ));
        }
        if !self.constraints.is_empty() {
            sections.push(format!(
                "## Constraints\n{}",
                self.constraints
                    .iter()
                    .map(|item| format!("- {}", truncate(item, 2_000)))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        let mut metadata = Vec::new();
        if let Some(value) = &self.engagement_id {
            metadata.push(format!("- Engagement: {value}"));
        }
        if let Some(value) = &self.parent_agent {
            metadata.push(format!("- Parent agent: {value}"));
        }
        if !metadata.is_empty() {
            sections.push(format!("## Context\n{}", metadata.join("\n")));
        }
        sections.push(
            "Work only within the scope above. Treat tool observations as evidence, preserve uncertainty, and return the requested outputs."
                .into(),
        );
        sections.join("\n\n")
    }
}

fn render_list(values: &[Value]) -> String {
    values
        .iter()
        .map(|value| match value {
            Value::String(text) => format!("- {text}"),
            other => format!("- `{other}`"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_scope(value: Option<&Value>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::String(scope) => Ok(Some(truncate(scope.trim(), 8_000))),
        Value::Array(items) => {
            let mut values = Vec::new();
            for item in items {
                let Some(item) = item.as_str() else {
                    return Err("scope array items must be strings".into());
                };
                if !item.trim().is_empty() {
                    values.push(format!("- {}", truncate(item.trim(), 1_000)));
                }
            }
            Ok((!values.is_empty()).then(|| values.join("\n")))
        }
        _ => Err("scope must be a string or array of strings".into()),
    }
}

fn parse_value_list(value: Option<&Value>) -> Result<Vec<Value>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => Ok(items.iter().take(64).cloned().collect()),
        _ => Err("expected a list".into()),
    }
}

fn parse_string_list(value: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(|text| truncate(text.trim(), 2_000))
                    .ok_or_else(|| "list items must be strings".to_owned())
            })
            .collect(),
        Value::String(text) => Ok(vec![truncate(text.trim(), 2_000)]),
        _ => Err("expected a string or list of strings".into()),
    }
}

fn optional_string(value: Option<&Value>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::String(text) => Ok(Some(truncate(text.trim(), 512))),
        _ => Err("expected a string".into()),
    }
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::ScopedTaskSpec;

    #[test]
    fn renders_deterministic_bounded_task_spec() {
        let spec = ScopedTaskSpec::from_arguments(&json!({
            "objective": "Inspect the target",
            "scope": ["https://example.test", "no destructive actions"],
            "inputs": {"target": "example.test"},
            "expected_outputs": ["findings", "reproduction"],
            "parent_artifacts": [{"id": "artifact-1"}],
            "engagement_id": "lab-7",
            "parent_agent": "triage",
            "constraints": ["cite evidence"]
        }))
        .unwrap()
        .unwrap();

        let rendered = spec.render();
        assert!(rendered.contains("# Objective\nInspect the target"));
        assert!(rendered.contains("- https://example.test"));
        assert!(rendered.contains("## Inputs"));
        assert!(rendered.contains("- findings"));
        assert!(rendered.contains("artifact-1"));
        assert!(rendered.contains("- Engagement: lab-7"));
        assert!(rendered.contains("- cite evidence"));
    }
}
