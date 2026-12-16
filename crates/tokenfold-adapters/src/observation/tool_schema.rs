//! Opt-in tool annotations only. The core transform owns schema semantics;
//! this boundary owns provider shapes and preserves the original wire text.

use super::{AdapterFormat, Value, parse_unambiguous_json_checked, wire};
use tokenfold_core::transforms::schema::compact_tool_annotations;

/// Try a strictly smaller provider request from the authorized post-redaction
/// baseline. The caller must exclude pinned prefixes and transport signatures.
pub fn compact_tool_schemas(
    format: AdapterFormat,
    body: &[u8],
    mut expired: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let mut doc = parse_unambiguous_json_checked(body, expired).ok()??;
    let valid = match format {
        AdapterFormat::OpenAiChat | AdapterFormat::AnthropicMessages => doc["messages"].is_array(),
        AdapterFormat::OpenAiResponses => doc["input"].is_array() || doc["input"].is_string(),
        _ => false,
    };
    if !valid || protected(&doc, expired) {
        return None;
    }
    let mut removed = 0;
    for tool in doc.get_mut("tools")?.as_array_mut()? {
        if expired() {
            return None;
        }
        let (definition, field) = match format {
            AdapterFormat::OpenAiChat if tool["type"] == "function" => {
                (tool.get_mut("function")?, "parameters")
            }
            AdapterFormat::OpenAiResponses if tool["type"] == "function" => (tool, "parameters"),
            AdapterFormat::AnthropicMessages
                if tool.get("type").is_none() || tool["type"] == "custom" =>
            {
                (tool, "input_schema")
            }
            _ => continue,
        };
        if definition.get("name")?.as_str()?.is_empty() {
            return None;
        }
        if let Some(schema) = definition.get_mut(field) {
            removed += compact_tool_annotations(schema, &mut expired)?;
        }
    }
    if removed == 0 {
        return None;
    }
    let candidate = wire::retain_members(std::str::from_utf8(body).ok()?, &doc, removed, expired)?;
    (candidate.len() < body.len() && !expired()).then_some(candidate)
}

pub(super) fn protected(value: &Value, expired: &dyn Fn() -> bool) -> bool {
    expired()
        || match value {
            Value::Object(map) => map.iter().any(|(key, child)| {
                matches!(
                    key.as_str(),
                    "$ref"
                        | "$recursiveRef"
                        | "$dynamicRef"
                        | "cache_control"
                        | "prompt_cache_key"
                        | "prompt_cache_retention"
                        | "signature"
                        | "thoughtSignature"
                        | "thought_signature"
                        | "encrypted_content"
                ) || protected(child, expired)
            }),
            Value::Array(items) => items.iter().any(|child| protected(child, expired)),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AdapterFormat::*;

    #[test]
    fn tool_annotations_preserve_raw_constraints_and_unrelated_fields() {
        let schema = r#"{"ti\u0074le":"first","examples":[],"type":"object","properties":{"title":{"title":"only"},"n":{"maximum":1.2300e+04,"$comment":"middle","enum":["\u0061"],"title":"last","examples":[]}}}"#;
        let expected = r#"{"type":"object","properties":{"title":{},"n":{"maximum":1.2300e+04,"enum":["\u0061"]}}}"#;
        for (format, request) in [
            (
                OpenAiChat,
                r#" { "messages":[], "tools":[{"type":"function","function":{"name":"x","parameters":SCHEMA}}],"title":"leave" } "#,
            ),
            (
                OpenAiResponses,
                r#"{"input":"\u0062","tools":[{"type":"function","name":"x","parameters":SCHEMA},{"type":"custom","parameters":{"title":"leave"}}]}"#,
            ),
            (
                AnthropicMessages,
                r#"{"messages":[],"tools":[{"name":"x","input_schema":SCHEMA}],"examples":[2,3]}"#,
            ),
        ] {
            let input = request.replace("SCHEMA", schema);
            let out = compact_tool_schemas(format, input.as_bytes(), &|| false).unwrap();
            assert_eq!(out, request.replace("SCHEMA", expected).as_bytes());
            assert!(compact_tool_schemas(format, &out, &|| false).is_none());
            assert!(compact_tool_schemas(format, input.as_bytes(), &|| true).is_none());
        }
    }

    #[test]
    fn tool_annotations_reject_ambiguous_referenced_and_protected_requests() {
        for field in [
            r#""m\u0065ssages":[]"#,
            r#""extra":{"cache_control":{}}"#,
            r#""prompt_cache_key":"stable""#,
            r#""extra":[{"signature":"keep"}]"#,
            r##""extra":{"$ref":"#/tools/0/input_schema/title"}"##,
        ] {
            let body =
                r#"{"messages":[],FIELD,"tools":[{"name":"x","input_schema":{"title":"drop"}}]}"#
                    .replace("FIELD", field);
            assert!(compact_tool_schemas(AnthropicMessages, body.as_bytes(), &|| false).is_none());
        }
    }
}
