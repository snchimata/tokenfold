//! Only complete text answers; cached replies never replay a tool action or mutable provider state.
use serde_json::Value;
use tokenfold_core::{safety::parse_unambiguous_json, transforms::redaction::contains_secret};
use ureq::http::HeaderMap;

pub(super) fn response(headers: &HeaderMap, bytes: &[u8]) -> bool {
    let mut types = headers.get_all("content-type").iter();
    let Some(kind) = types.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if types.next().is_some()
        || !matches!(
            kind.trim().to_ascii_lowercase().as_str(),
            "application/json"
                | "application/json; charset=utf-8"
                | "application/json;charset=utf-8"
        )
        || [
            "cache-control",
            "pragma",
            "expires",
            "age",
            "vary",
            "set-cookie",
            "set-cookie2",
            "content-encoding",
            "content-range",
            "content-md5",
            "content-digest",
            "digest",
            "repr-digest",
            "signature",
            "signature-input",
            "trailer",
            "www-authenticate",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return false;
    }
    let Ok(value) = parse_unambiguous_json(bytes) else {
        return false;
    };
    text_answer(&value) && !contains_secret(bytes) && safe_fields(&value)
}

pub(super) fn safe_fields(value: &Value) -> bool {
    // Check decoded keys and values too: JSON escaping can hide credentials and marker text.
    let safe = |text: &str| {
        !text.contains("$tf_")
            && !text.contains("[tokenfold:retrieve")
            && !contains_secret(text.as_bytes())
    };
    match value {
        Value::String(text) => safe(text),
        Value::Array(items) => items.iter().all(safe_fields),
        Value::Object(fields) => fields.iter().all(|(key, item)| {
            safe(key)
                && (item.is_null()
                    || (!matches!(
                        key.as_str(),
                        "error"
                            | "errors"
                            | "incomplete_details"
                            | "tool_calls"
                            | "function_call"
                            | "functionCall"
                            | "functionResponse"
                            | "thoughtSignature"
                            | "tool_use"
                            | "signature"
                    ) && safe_fields(item)))
        }),
        _ => true,
    }
}

fn all(value: &Value, accept: impl Fn(&Value) -> bool) -> bool {
    value
        .as_array()
        .is_some_and(|items| !items.is_empty() && items.iter().all(accept))
}

fn text_answer(root: &Value) -> bool {
    let has = |key: &str| root.get(key).is_some();
    match (
        has("choices"),
        has("output"),
        has("content"),
        has("candidates"),
    ) {
        (true, false, false, false) => all(&root["choices"], |choice| {
            let msg = &choice["message"];
            choice["finish_reason"] == "stop"
                && msg["role"] == "assistant"
                && msg["content"].is_string()
                && msg["audio"].is_null()
                && msg["refusal"].is_null()
        }),
        (false, true, false, false) => {
            root["status"] == "completed"
                && all(&root["output"], |item| {
                    item["type"] == "message"
                        && item["role"] == "assistant"
                        && item["status"] == "completed"
                        && all(&item["content"], |part| {
                            part["type"] == "output_text" && part["text"].is_string()
                        })
                })
        }
        (false, false, true, false) => {
            root["type"] == "message"
                && root["role"] == "assistant"
                && root["stop_reason"] == "end_turn"
                && all(&root["content"], |part| {
                    part["type"] == "text" && part["text"].is_string()
                })
        }
        (false, false, false, true) => all(&root["candidates"], |candidate| {
            let content = &candidate["content"];
            candidate["finishReason"] == "STOP"
                && content["role"] == "model"
                && all(&content["parts"], |part| {
                    part.as_object().is_some_and(|map| map.len() == 1) && part["text"].is_string()
                })
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str =
        r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;

    #[test]
    fn only_final_unambiguous_text_answers_are_reusable() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            "application/json; charset=utf-8".parse().unwrap(),
        );
        for wire in [
            CHAT,
            r#"{"status":"completed","error":null,"output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok"}]}]}"#,
            r#"{"type":"message","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"text":"ok"}]}}]}"#,
        ] {
            assert!(response(&headers, wire.as_bytes()));
        }
        for wire in [
            CHAT.replace("stop","length"),
            CHAT.replace(r#""ok""#, r#""ok","tool_calls":[{}]"#),
            CHAT.replace(r#""ok""#, r#""ok","content":"other""#),
            CHAT.replace("ok",r#"\u0024tf_ref"#),
            CHAT.replace("ok","[tokenfold:retrieve hash=example]"),
            CHAT.replace("ok",&format!(r#"\u0067hp_{}"#, "A".repeat(36))),
            CHAT.replace(r#""choices""#, r#""error":{},"choices""#),
            CHAT.replace(r#""choices""#, r#""output":[],"choices""#),
            r#"{"status":"completed","output":[{"type":"function_call"}]}"#.into(),
            r#"{"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"text":"ok","functionCall":{}}]}}]}"#.into(),
        ] {
            assert!(!response(&headers, wire.as_bytes()));
        }
    }

    #[test]
    fn never_ignore_response_privacy_or_representation_constraints() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        for (name, value) in [
            ("cache-control", "no-store"),
            ("cache-control", "private"),
            ("set-cookie", "id=a"),
            ("vary", "*"),
            ("signature", "sig"),
            ("content-encoding", "gzip"),
            ("content-type", "application/json"),
        ] {
            let mut h = headers.clone();
            h.append(name, value.parse().unwrap());
            assert!(!response(&h, CHAT.as_bytes()));
        }
    }
}
