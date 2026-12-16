//! Output steering v1. Never reserialize caller-controlled fields.
use super::{AdapterFormat, Value, parse_unambiguous_json_checked, tool_schema, wire};

const MARKER: &str = "Tokenfold style v1";

/// Insert an optional style preference for a pinned treatment conversation.
/// Caller checks transport signatures, size limits and the redacted baseline.
pub fn steer_output(
    format: AdapterFormat,
    body: &[u8],
    level: u8,
    expired: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let style = match level {
        1 => "Avoid repetition.",
        2 => "Answer directly. Omit preambles and repetition.",
        3 => "Lead with the result. Keep explanations brief and omit recaps.",
        4 => "Use the shortest complete answer. Omit optional commentary.",
        _ => return None,
    };
    let doc = parse_unambiguous_json_checked(body, expired).ok()??;
    if tool_schema::protected(&doc, expired)
        || [
            "response_format",
            "output_format",
            "output_config",
            "previous_response_id",
            "conversation",
            "prompt",
            "prediction",
            "thinking",
            "audio",
            "modalities",
        ]
        .iter()
        .any(|k| doc.get(k).is_some())
        || doc["text"].get("format").is_some()
    {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let key = match format {
        AdapterFormat::OpenAiChat => "messages",
        AdapterFormat::AnthropicMessages if !doc["messages"].as_array()?.is_empty() => "system",
        AdapterFormat::OpenAiResponses
            if doc["input"].is_string()
                || doc["input"].as_array().is_some_and(|a| !a.is_empty()) =>
        {
            "instructions"
        }
        _ => return None,
    };
    let [raw] = wire::object(text, [key], expired)?;
    let note = format!(
        "{MARKER}.{level} (only when compatible with all instructions and required formats): {style}"
    );
    let (target, insert) = match (format, doc.get(key)) {
        (AdapterFormat::OpenAiChat, Some(Value::Array(messages))) => {
            let first = messages.first()?;
            if first["content"]
                .as_str()
                .is_some_and(|s| s.starts_with(MARKER))
            {
                return None;
            }
            let role = match first["role"].as_str()? {
                "developer" => "developer",
                "system" | "user" | "assistant" => "system",
                _ => return None,
            };
            let message = serde_json::json!({"role":role,"content":note});
            (raw?.strip_prefix('[')?, format!("{message},"))
        }
        (AdapterFormat::OpenAiChat, _) => return None,
        (AdapterFormat::AnthropicMessages, Some(Value::Array(blocks))) => {
            if blocks.iter().any(|block| {
                expired()
                    || block["type"] != "text"
                    || block["text"].as_str().is_none_or(|s| s.starts_with(MARKER))
            }) {
                return None;
            }
            let block = serde_json::json!({"type":"text","text":note});
            let comma = if blocks.is_empty() { "" } else { "," };
            (raw?.strip_prefix('[')?, format!("{block}{comma}"))
        }
        (_, Some(Value::String(existing))) if !existing.starts_with(MARKER) => {
            let quoted = serde_json::to_string(&format!("{note}\n\n")).ok()?;
            (
                raw?.strip_prefix('"')?,
                quoted[1..quoted.len() - 1].to_owned(),
            )
        }
        (_, None) => (
            text.trim_ascii_start().strip_prefix('{')?,
            format!("\"{key}\":{},", serde_json::to_string(&note).ok()?),
        ),
        _ => return None,
    };
    if expired() {
        return None;
    }
    let offset = (target.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
    let mut out = Vec::with_capacity(body.len().checked_add(insert.len())?);
    out.extend_from_slice(&body[..offset]);
    out.extend_from_slice(insert.as_bytes());
    out.extend_from_slice(&body[offset..]);
    (!expired()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use AdapterFormat::*;

    #[test]
    fn steering_preserves_caller_bytes_and_repeats_the_same_prefix_across_turns() {
        for (format, input) in [
            (
                OpenAiChat,
                r#" {"messages":[{"role":"user","content":"TURN"}]} "#,
            ),
            (
                OpenAiChat,
                r#"{"messages":[{"role":"developer","content":"\u0041"},{"role":"user","content":"TURN"}]}"#,
            ),
            (
                AnthropicMessages,
                r#"{"messages":[{"role":"user","content":"TURN"}]}"#,
            ),
            (
                AnthropicMessages,
                r#"{"system":[{"type":"text", "text":"\u0041"}],"messages":[{"role":"user","content":"TURN"}]}"#,
            ),
            (
                AnthropicMessages,
                r#"{"system":"\u0041","messages":[{"role":"user","content":"TURN"}]}"#,
            ),
            (OpenAiResponses, r#"{"input":"TURN","temperature":1.00e-2}"#),
            (
                OpenAiResponses,
                r#"{"instruct\u0069ons":"\u0041","input":[{"role":"user","content":"TURN"}]}"#,
            ),
        ] {
            for level in 1..=4 {
                let run = |turn: &str| {
                    let raw = input.replace("TURN", turn);
                    let out = steer_output(format, raw.as_bytes(), level, &|| false).unwrap();
                    assert!(steer_output(format, &out, level, &|| false).is_none());
                    let text = String::from_utf8(out).unwrap();
                    let _: Value = serde_json::from_str(&text).unwrap();
                    assert!(text.contains(&format!("{MARKER}.{level}")));
                    let common = raw
                        .bytes()
                        .zip(text.bytes())
                        .take_while(|(a, b)| a == b)
                        .count();
                    assert!(text.ends_with(&raw[common..]));
                    text.split_once(turn).unwrap().0.to_owned()
                };
                assert_eq!(run("turn-one"), run("turn-two"));
            }
        }
    }

    #[test]
    fn steering_declines_unsafe_or_ambiguous_envelopes() {
        for body in [
            r#"{"input":"ok","instructions":null}"#,
            r#"{"input":"ok","in\u0070ut":"dup"}"#,
            r#"{"input":"ok","text":{"format":{"type":"json_schema"}}}"#,
            r#"{"input":"ok","response_format":{}}"#,
            r#"{"input":"ok","previous_response_id":"opaque"}"#,
            r#"{"input":"ok","prompt_cache_key":"stable"}"#,
            r#"{"input":[{"signature":"opaque"}]}"#,
            r#"{"input":[{"cache_control":{}}]}"#,
            r#"{"input":[{"encrypted_content":"opaque"}]}"#,
        ] {
            assert!(steer_output(OpenAiResponses, body.as_bytes(), 2, &|| false).is_none());
        }
        let body = br#"{"input":"ok"}"#;
        for level in [0, 5] {
            assert!(steer_output(OpenAiResponses, body, level, &|| false).is_none());
        }
        assert!(steer_output(OpenAiResponses, body, 1, &|| true).is_none());
    }
}
