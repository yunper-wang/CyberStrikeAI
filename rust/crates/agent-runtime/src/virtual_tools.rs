use std::collections::BTreeSet;

use agent_core::{RunRequest, ToolSpec, deduplicate_tool_specs};
use serde_json::{Value, json};

pub const TOOL_SEARCH_NAME: &str = "tool_search";
pub const CODEMODE_NAME: &str = "codemode";
const MAX_SEARCH_RESULTS: usize = 10;
const MAX_CODEMODE_CALLS: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct CodemodeCall {
    pub tool: String,
    pub arguments: Value,
}

pub fn search_enabled(request: &RunRequest) -> bool {
    request.tool_search && request.tools.len() >= request.tool_search_min_tools.max(1)
}

pub fn visible_tools(request: &RunRequest, active: &BTreeSet<String>) -> Vec<ToolSpec> {
    let tools = if !search_enabled(request) {
        let mut tools = request
            .tools
            .iter()
            .filter(|tool| !(request.codemode && tool.name == CODEMODE_NAME))
            .cloned()
            .collect::<Vec<_>>();
        if request.codemode {
            tools.push(codemode_spec());
        }
        tools
    } else {
        let mut tools = request
            .tools
            .iter()
            .filter(|tool| tool.name != TOOL_SEARCH_NAME && active.contains(&tool.name))
            .cloned()
            .collect::<Vec<_>>();
        tools.push(tool_search_spec());
        if request.codemode {
            tools.retain(|tool| tool.name != CODEMODE_NAME);
            tools.push(codemode_spec());
        }
        tools
    };
    deduplicate_tool_specs(tools)
}

pub fn tool_search_spec() -> ToolSpec {
    ToolSpec {
        name: TOOL_SEARCH_NAME.into(),
        description:
            "Search available tools by name or description and make matching tools callable.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Space-separated keywords to match tool names or descriptions."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

pub fn codemode_spec() -> ToolSpec {
    ToolSpec {
        name: CODEMODE_NAME.into(),
        description: "Run up to 20 tool calls in order and return every result as structured JSON."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "calls": {
                    "type": "array",
                    "maxItems": MAX_CODEMODE_CALLS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "tool": {"type": "string", "minLength": 1},
                            "arguments": {"type": "object"}
                        },
                        "required": ["tool", "arguments"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["calls"],
            "additionalProperties": false
        }),
        output_schema: None,
    }
}

pub fn search_tools(request: &RunRequest, query: &str) -> Vec<ToolSpec> {
    let terms = query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    if terms.is_empty() {
        return Vec::new();
    }

    let mut matches = request
        .tools
        .iter()
        .filter(|tool| {
            tool.name != TOOL_SEARCH_NAME && !(request.codemode && tool.name == CODEMODE_NAME)
        })
        .filter_map(|tool| {
            let haystack = format!("{} {}", tool.name, tool.description).to_lowercase();
            if !terms.iter().all(|term| haystack.contains(term)) {
                return None;
            }
            let score = terms
                .iter()
                .map(|term| {
                    usize::from(tool.name.to_lowercase().contains(term)) * 2
                        + usize::from(haystack.contains(term))
                })
                .sum::<usize>();
            Some((score, tool))
        })
        .collect::<Vec<_>>();
    matches.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.name.cmp(&right.name))
    });
    matches
        .into_iter()
        .take(MAX_SEARCH_RESULTS)
        .map(|(_, tool)| tool.clone())
        .collect()
}

pub fn parse_codemode_calls(arguments: &Value) -> Result<Vec<CodemodeCall>, String> {
    let calls = arguments
        .get("calls")
        .and_then(Value::as_array)
        .ok_or_else(|| "calls must be an array".to_string())?;
    if calls.len() > MAX_CODEMODE_CALLS {
        return Err(format!(
            "calls exceeds maximum of {MAX_CODEMODE_CALLS} items"
        ));
    }

    calls
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let object = value
                .as_object()
                .ok_or_else(|| format!("calls[{index}] must be an object"))?;
            let tool = object
                .get("tool")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| format!("calls[{index}].tool must be a non-empty string"))?;
            let arguments = object
                .get("arguments")
                .filter(|arguments| arguments.is_object())
                .cloned()
                .ok_or_else(|| format!("calls[{index}].arguments must be an object"))?;
            Ok(CodemodeCall {
                tool: tool.to_string(),
                arguments,
            })
        })
        .collect()
}
