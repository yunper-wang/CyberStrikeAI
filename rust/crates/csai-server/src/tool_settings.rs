use std::collections::BTreeMap;

use serde_json::Value;
use serde_yaml::{Mapping, Value as YamlValue};

fn mapping(value: &mut YamlValue) -> &mut Mapping {
    if !value.is_mapping() {
        *value = YamlValue::Mapping(Mapping::new());
    }
    value
        .as_mapping_mut()
        .expect("value was normalized to a mapping")
}

fn child_mapping<'a>(parent: &'a mut Mapping, key: &str) -> &'a mut YamlValue {
    let key = YamlValue::String(key.to_owned());
    let value = parent
        .entry(key)
        .or_insert_with(|| YamlValue::Mapping(Mapping::new()));
    if !value.is_mapping() {
        *value = YamlValue::Mapping(Mapping::new());
    }
    value
}

fn configured_internal_enabled(document: &YamlValue, name: &str) -> Option<bool> {
    let security = document.get("security")?;
    if let Some(value) = security
        .get("tool_enabled")
        .and_then(|states| states.get(name))
        .and_then(YamlValue::as_bool)
    {
        return Some(value);
    }
    security
        .get("tools")
        .and_then(YamlValue::as_sequence)
        .and_then(|tools| {
            tools.iter().find(|tool| {
                tool.get("name").and_then(YamlValue::as_str) == Some(name)
            })
        })
        .map(|tool| {
            tool.get("enabled")
                .and_then(YamlValue::as_bool)
                .unwrap_or(false)
        })
}

pub(crate) fn internal_tool_enabled(document: &YamlValue, name: &str) -> bool {
    configured_internal_enabled(document, name).unwrap_or(true)
}

pub(crate) fn external_tool_enabled(document: &YamlValue, server: &str, tool: &str) -> bool {
    let Some(config) = document
        .get("external_mcp")
        .and_then(|section| section.get("servers"))
        .and_then(|servers| servers.get(server))
    else {
        return false;
    };
    let enabled = config
        .get("external_mcp_enable")
        .and_then(YamlValue::as_bool)
        .unwrap_or(false)
        && !config
            .get("disabled")
            .and_then(YamlValue::as_bool)
            .unwrap_or(false);
    if !enabled {
        return false;
    }
    config
        .get("tool_enabled")
        .and_then(|tools| tools.get(tool))
        .and_then(YamlValue::as_bool)
        .unwrap_or(true)
}

pub(crate) fn seed_default_tool_states(
    document: &mut YamlValue,
    defaults: &BTreeMap<String, bool>,
) {
    if defaults.is_empty() {
        return;
    }
    let missing = defaults
        .iter()
        .filter(|(name, _)| configured_internal_enabled(document, name).is_none())
        .map(|(name, enabled)| (name.clone(), *enabled))
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return;
    }
    let root = mapping(document);
    let security = child_mapping(root, "security");
    let security_map = mapping(security);
    for (name, enabled) in missing {
        let states = child_mapping(security_map, "tool_enabled");
        mapping(states).insert(
            YamlValue::String(name),
            YamlValue::Bool(enabled),
        );
    }
}

fn required_name(update: &Value, index: usize) -> Result<String, String> {
    let name = update
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if name.is_empty() {
        return Err(format!("tools[{index}].name is required"));
    }
    if name.len() > 128 || name.chars().any(char::is_control) {
        return Err(format!("tools[{index}].name is invalid"));
    }
    Ok(name.to_owned())
}

pub(crate) fn apply_tool_updates(
    document: &mut YamlValue,
    updates: &[Value],
) -> Result<(), String> {
    struct Update {
        name: String,
        enabled: bool,
        external_mcp: Option<String>,
    }

    let mut parsed = Vec::with_capacity(updates.len());
    for (index, update) in updates.iter().enumerate() {
        if !update.is_object() {
            return Err(format!("tools[{index}] must be an object"));
        }
        let name = required_name(update, index)?;
        let enabled = update
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("tools[{index}].enabled must be a boolean"))?;
        let is_external = update
            .get("is_external")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let external_mcp = update
            .get("external_mcp")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if is_external && external_mcp.is_none() {
            return Err(format!(
                "tools[{index}].external_mcp is required for external tools"
            ));
        }
        if let Some(server) = external_mcp.as_deref()
            && document
                .get("external_mcp")
                .and_then(|section| section.get("servers"))
                .and_then(|servers| servers.get(server))
                .is_none()
        {
            return Err(format!("external MCP server does not exist: {server}"));
        }
        parsed.push(Update {
            name,
            enabled,
            external_mcp: is_external.then_some(external_mcp).flatten(),
        });
    }

    let root = mapping(document);
    for update in parsed {
        if let Some(server) = update.external_mcp {
            let external = child_mapping(root, "external_mcp");
            let servers = child_mapping(mapping(external), "servers");
            let server_config = child_mapping(mapping(servers), &server);
            let server_map = mapping(server_config);
            let tool_states = child_mapping(server_map, "tool_enabled");
            mapping(tool_states).insert(
                YamlValue::String(update.name),
                YamlValue::Bool(update.enabled),
            );
            if update.enabled {
                server_map.insert(
                    YamlValue::String("external_mcp_enable".into()),
                    YamlValue::Bool(true),
                );
                server_map.insert(
                    YamlValue::String("disabled".into()),
                    YamlValue::Bool(false),
                );
            }
            continue;
        }

        let security = child_mapping(root, "security");
        let security_map = mapping(security);
        let states = child_mapping(security_map, "tool_enabled");
        mapping(states).insert(
            YamlValue::String(update.name.clone()),
            YamlValue::Bool(update.enabled),
        );
        if let Some(tools) = security_map
            .get_mut("tools")
            .and_then(YamlValue::as_sequence_mut)
        {
            for tool in tools {
                let Some(tool_map) = tool.as_mapping_mut() else {
                    continue;
                };
                if tool_map.get("name").and_then(YamlValue::as_str) == Some(update.name.as_str()) {
                    tool_map.insert(
                        YamlValue::String("enabled".into()),
                        YamlValue::Bool(update.enabled),
                    );
                }
            }
        }
    }
    Ok(())
}
