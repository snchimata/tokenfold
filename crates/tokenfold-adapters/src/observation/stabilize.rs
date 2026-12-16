//! Opt-in cache-key normalization for simple function tool declarations.

use super::{AdapterFormat, tool_schema::protected, wire};
use serde_json::Value;
use std::collections::HashSet;

/// Experimental key-order rewrite. Only the tools array may change on the wire.
pub fn stabilize_tools(
    format: AdapterFormat,
    body: &[u8],
    expired: &dyn Fn() -> bool,
) -> Option<(Vec<u8>, Vec<&'static str>)> {
    let mut doc = tokenfold_core::safety::parse_unambiguous_json_checked(body, expired).ok()??;
    let [Some(raw)] = wire::object(std::str::from_utf8(body).ok()?, ["tools"], expired)? else {
        return None;
    };
    // Re-encoding must not round numbers or change escape spellings.
    let compact = serde_json::to_vec(doc.get("tools")?).ok()?;
    if !tokenfold_core::safety::json_matches_minified_checked(raw.as_bytes(), &compact, expired)
        || expired()
    {
        return None;
    }
    let changed = stabilize(&mut doc, format, expired)?;
    let start = raw.as_ptr() as usize - body.as_ptr() as usize;
    let mut result = Vec::with_capacity(body.len());
    result.extend_from_slice(&body[..start]);
    serde_json::to_writer(&mut result, &doc["tools"]).ok()?;
    result.extend_from_slice(&body[start + raw.len()..]);
    (result.len() <= body.len() && !expired()).then_some((result, changed))
}

/// Sort declaration keys only, never tool lists, property names or nested schemas.
/// The caller must reject duplicate JSON keys, signed wire bodies and frozen prefixes.
/// Unsupported or already stable requests return `None` without changes.
fn stabilize(
    request: &mut Value,
    format: AdapterFormat,
    expired: &dyn Fn() -> bool,
) -> Option<Vec<&'static str>> {
    use AdapterFormat::{AnthropicMessages, OpenAiChat, OpenAiResponses};
    let schema = match format {
        OpenAiChat if request["messages"].is_array() => "parameters",
        OpenAiResponses if request["input"].is_array() || request["input"].is_string() => {
            "parameters"
        }
        AnthropicMessages if request["messages"].is_array() => "input_schema",
        _ => return None,
    };
    if protected(request, expired) || request.get("functions").is_some() {
        return None;
    }
    let tools = request.get_mut("tools")?.as_array_mut()?;
    // Validate the entire list first: a later unsupported tool must leave earlier ones intact.
    let mut names = HashSet::new();
    for tool in tools.iter() {
        if expired() {
            return None;
        }
        let definition = match format {
            OpenAiChat if tool["type"] == "function" && tool.as_object()?.len() == 2 => {
                &tool["function"]
            }
            OpenAiResponses if tool["type"] == "function" => tool,
            AnthropicMessages if tool.get("type").is_none() || tool["type"] == "custom" => tool,
            _ => return None,
        };
        let name = definition["name"].as_str()?;
        if name.trim().is_empty()
            || !names.insert(name)
            || definition
                .as_object()?
                .keys()
                .any(|key| match key.as_str() {
                    "name" | "description" | "strict" => false,
                    "type" => format == OpenAiChat,
                    field => field != schema,
                })
            || definition
                .get("description")
                .is_some_and(|v| !v.is_string())
            || definition.get("strict").is_some_and(|v| !v.is_boolean())
        {
            return None;
        }
        if let Some(value) = definition.get(schema) {
            if value["type"] != "object" || value.get("properties").is_some_and(|v| !v.is_object())
            {
                return None;
            }
        } else if format == AnthropicMessages {
            return None;
        }
    }

    let mut changed = [false; 3];
    for tool in tools {
        changed[0] |= sort(tool);
        let definition = if format == OpenAiChat {
            changed[1] |= sort(&mut tool["function"]);
            &mut tool["function"]
        } else {
            tool
        };
        if let Some(parameters) = definition.get_mut(schema) {
            changed[2] |= sort(parameters);
        }
    }
    let labels = ["tool", "function", "schema"]
        .into_iter()
        .zip(changed)
        .filter_map(|(label, applied)| applied.then_some(label))
        .collect::<Vec<_>>();
    (!labels.is_empty()).then_some(labels)
}

fn sort(value: &mut Value) -> bool {
    if let Some(fields) = value.as_object_mut()
        && !fields.keys().is_sorted()
    {
        fields.sort_keys();
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use AdapterFormat::*;
    use serde_json::json;

    #[test]
    fn wire_preserves_outer_bytes_and_rejects_changed_literals() {
        let raw = br#"{ "input" : "\u0061", "tools" : [ {"type":"function","name":"f"} ] }"#;
        let (result, labels) = stabilize_tools(OpenAiResponses, raw, &|| false).unwrap();
        assert_eq!(labels, ["tool"]);
        assert_eq!(
            result,
            br#"{ "input" : "\u0061", "tools" : [{"name":"f","type":"function"}] }"#
        );
        assert!(stabilize_tools(OpenAiResponses, raw, &|| true).is_none());
        for bad in [r#""name":"\u0066""#, r#""name":"g","name":"f""#] {
            let body = std::str::from_utf8(raw)
                .unwrap()
                .replace(r#""name":"f""#, bad);
            assert!(stabilize_tools(OpenAiResponses, body.as_bytes(), &|| false).is_none());
        }
    }

    #[test]
    fn stabilizes_only_declaration_keys_once() {
        let mut request = json!({"messages":[],"tools":[
            {"type":"function","function":{"parameters":{"type":"object","required":["z","a"],
                "properties":{"z":{"type":"string","description":"first"},"a":{}}},"name":"z"}},
            {"type":"function","function":{"name":"a"}}
        ]});
        assert_eq!(
            stabilize(&mut request, OpenAiChat, &|| false).unwrap(),
            ["tool", "function", "schema"]
        );
        assert_eq!(
            request.to_string(),
            r#"{"messages":[],"tools":[{"function":{"name":"z","parameters":{"properties":{"z":{"type":"string","description":"first"},"a":{}},"required":["z","a"],"type":"object"}},"type":"function"},{"function":{"name":"a"},"type":"function"}]}"#
        );
        assert_eq!(stabilize(&mut request, OpenAiChat, &|| false), None);
    }

    #[test]
    fn flat_tools_report_only_the_changes_made() {
        let mut responses = json!({"input":"test","tools":[{"type":"function","name":"f"}]});
        assert_eq!(
            stabilize(&mut responses, OpenAiResponses, &|| false).unwrap(),
            ["tool"]
        );
        let mut messages = json!({"messages":[],"tools":[{"input_schema":{"type":"object","properties":{}},"name":"f"}]});
        assert_eq!(
            stabilize(&mut messages, AnthropicMessages, &|| false).unwrap(),
            ["schema"]
        );
    }

    #[test]
    fn unsupported_or_protected_requests_are_unchanged() {
        for second in [
            json!({"type":"web_search"}),
            json!({"type":"function","name":"first"}),
            json!({"type":"function","name":"other","parameters":null}),
            json!({"type":"function","name":"other","function":{"name":"nested"}}),
            json!({"type":"function","name":"other","parameters":{"type":"object","$ref":"#"}}),
        ] {
            let mut request =
                json!({"input":[],"tools":[{"type":"function","name":"first"},second]});
            let before = request.to_string();
            assert_eq!(stabilize(&mut request, OpenAiResponses, &|| false), None);
            assert_eq!(request.to_string(), before);
        }
        let mut pinned = json!({"messages":[{"cache_control":{}}],"tools":[{"name":"f","input_schema":{"type":"object"}}]});
        assert_eq!(stabilize(&mut pinned, AnthropicMessages, &|| false), None);
    }
}
