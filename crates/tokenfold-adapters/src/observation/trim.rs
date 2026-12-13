//! Plan a reversible edit only for plain, alternating text turns.
use super::{AdapterFormat, Value, parse_unambiguous_json_checked, wire};
use tokenfold_core::retrieval_store::hex_sha256_checked;
use tokenfold_core::transforms::redaction::contains_secret;

pub struct TrimmedTurns {
    pub bytes: Vec<u8>,
    pub original: Vec<u8>,
    pub dropped_turns: usize,
}

fn safe_text(text: &str) -> bool {
    !text.trim().is_empty()
        && !text.contains("tokenfold:retrieve")
        && !text.contains("$tf_ref")
        && !text.contains("$tf_text_v1")
        && !contains_secret(text.as_bytes())
}

fn text_content(value: &Value, kind: &str) -> bool {
    match value {
        Value::String(text) => safe_text(text),
        Value::Array(items) if items.len() == 1 => {
            let item = &items[0];
            item.as_object().is_some_and(|map| map.len() == 2)
                && item["type"] == kind
                && item["text"].as_str().is_some_and(safe_text)
        }
        _ => false,
    }
}

/// Keep the last user-led turns, including a pending user turn. The caller must publish
/// `original` safely before forwarding the candidate, and enforce transport and policy gates.
pub fn trim_turns(
    format: AdapterFormat,
    body: &[u8],
    keep: usize,
    namespace: &str,
    ttl: u64,
    expired: &dyn Fn() -> bool,
) -> Option<TrimmedTurns> {
    use AdapterFormat::{AnthropicMessages, OpenAiChat, OpenAiResponses};
    let key = match format {
        OpenAiResponses => "input",
        AnthropicMessages | OpenAiChat => "messages",
        _ => return None,
    };
    if expired()
        || keep == 0
        || ttl == 0
        || !safe_text(namespace)
        || namespace.ends_with('.')
        || !namespace
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(&ch))
        || contains_secret(body)
    {
        return None;
    }
    let doc = parse_unambiguous_json_checked(body, expired).ok()??;
    for (name, value) in doc.as_object()? {
        if expired() {
            return None;
        }
        match name.as_str() {
            name if name == key => {}
            "model" if value.as_str().is_some_and(safe_text) => {}
            "max_tokens" | "max_completion_tokens" | "max_output_tokens" if value.is_u64() => {}
            "stream" if value.is_boolean() => {}
            "temperature" | "top_p" if value.is_number() => {}
            "system" if format == AnthropicMessages && text_content(value, "text") => {}
            "instructions"
                if format == OpenAiResponses && value.as_str().is_some_and(safe_text) => {}
            _ => return None,
        }
    }
    let messages = doc[key].as_array()?;
    let mut start = 0;
    let mut users = 0usize;
    for (i, message) in messages.iter().enumerate() {
        if expired() {
            return None;
        }
        let typed = format == OpenAiResponses && message["type"] == "message";
        if message.as_object()?.len() != 2 + usize::from(typed) {
            return None;
        }
        let role = message["role"].as_str()?;
        let kind = match (format, role) {
            (OpenAiResponses, "assistant") => "output_text",
            (OpenAiResponses, _) => "input_text",
            _ => "text",
        };
        if !text_content(&message["content"], kind) {
            return None;
        }
        match role {
            "system" | "developer" if format != AnthropicMessages && i == start => start += 1,
            "user" if (i - start).is_multiple_of(2) => users += 1,
            "assistant" if !(i - start).is_multiple_of(2) => {}
            _ => return None,
        }
    }
    if users <= keep || expired() {
        return None;
    }
    let dropped_turns = users - keep;
    let retained = start + 2 * dropped_turns;
    let text = std::str::from_utf8(body).ok()?;
    let [raw] = wire::object(text, [key], expired)?;
    let spans = wire::array(raw?, expired, Some)?;
    let offset = |s: &str| (s.as_ptr() as usize).checked_sub(body.as_ptr() as usize);
    let first = offset(spans[start])?;
    let last = spans[retained - 1];
    let end = offset(last)? + last.len();
    let next = offset(spans[retained])?;
    let [content] = wire::object(spans[retained], ["content"], expired)?;
    let content = content?;
    let quoted = if content.starts_with('[') {
        let blocks = wire::array(content, expired, Some)?;
        let [raw] = wire::object(blocks.first()?, ["text"], expired)?;
        raw?
    } else {
        content
    };
    let insertion = offset(quoted.strip_prefix('"')?)?;
    // The array delimiters belong to the stored value. Preserve original separators
    // between removed messages and every byte of the retained turns.
    let mut original = Vec::with_capacity(end - first + 2);
    original.push(b'[');
    original.extend_from_slice(&body[first..end]);
    original.push(b']');
    let hash = hex_sha256_checked(&original, expired)?;
    let marker = format!(
        "[tokenfold:retrieve hash={hash} alg=sha256 namespace={namespace} bytes={} ttl={ttl}]\\n",
        original.len()
    );
    if marker.len() >= next - first || expired() {
        return None;
    }
    let mut bytes = Vec::with_capacity(body.len() - (next - first) + marker.len());
    bytes.extend_from_slice(&body[..first]);
    bytes.extend_from_slice(&body[next..insertion]);
    bytes.extend_from_slice(marker.as_bytes());
    bytes.extend_from_slice(&body[insertion..]);
    (!expired()).then_some(TrimmedTurns {
        bytes,
        original,
        dropped_turns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use AdapterFormat::{AnthropicMessages, OpenAiChat, OpenAiResponses};

    fn plan(format: AdapterFormat, text: &str) -> Option<TrimmedTurns> {
        trim_turns(format, text.as_bytes(), 1, "my-team", 60, &|| false)
    }

    #[test]
    fn trim_preserves_system_and_kept_wire_and_stores_exact_complete_pairs() {
        let old = format!(
            r#"{{"role":"user","content":"{}"}}, {{ "role":"assistant","content":"\u0061" }}"#,
            "old ".repeat(90)
        );
        for (format, prefix, block) in [
            (
                OpenAiChat,
                r#" {"messages":[{"role":"developer","content":"keep  me"}, "#,
                "text",
            ),
            (
                AnthropicMessages,
                r#"{"system":"keep \/ me","messages":[ "#,
                "text",
            ),
            (
                OpenAiResponses,
                r#"{"instructions":"keep  me","input":[ "#,
                "input_text",
            ),
        ] {
            let tail =
                format!(r#"{{"role":"user","content":[{{"type":"{block}","text":"\/α"}}]}}] }}"#);
            let body = format!("{prefix}{old},\n{old}, {tail}");
            let result = plan(format, &body).unwrap();
            assert_eq!(result.dropped_turns, 2);
            assert_eq!(result.original, format!("[{old},\n{old}]").as_bytes());
            let hash = tokenfold_core::retrieval_store::hex_sha256(&result.original);
            let marker = format!(
                "[tokenfold:retrieve hash={hash} alg=sha256 namespace=my-team bytes={} ttl=60]",
                result.original.len()
            );
            let expected = format!("{prefix}{tail}").replace(r"\/α", &format!(r"{marker}\n\/α"));
            assert_eq!(result.bytes, expected.as_bytes());
            assert!(trim_turns(format, &result.bytes, 1, "my-team", 60, &|| false).is_none());
        }
    }

    #[test]
    fn trim_refuses_protected_ambiguous_or_unpaired_turns_and_invalid_markers() {
        let body = format!(
            r#"{{"messages":[{{"role":"user","content":"{}"}},{{"role":"assistant","content":"past"}},{{"role":"user","content":"now"}}]}}"#,
            "old ".repeat(90)
        );
        assert!(plan(OpenAiChat, &body).is_some());
        for changed in [
            body.replace("assistant", "tool"),
            body.replace("assistant", "system"),
            body.replace("assistant", "user"),
            body.replacen('{', r#"{"tools":[],"#, 1),
            body.replacen('{', r#"{"messages":[],"#, 1),
            body.replace(r#""past""#, r#""past","cache_control":null"#),
            body.replace(r#""past""#, r#""past","signature":"opaque""#),
            body.replace("past", r"sk\u002dTESTONLY0123456789abcdefghijkl"),
            body.replace("past", r"[tokenfold\u003aretrieve hash=x]"),
            body.replace("past", r"\u0024tf_ref"),
        ] {
            assert!(plan(OpenAiChat, &changed).is_none());
        }
        for ns in [
            "",
            "..",
            "../unsafe",
            "fake] text",
            "team/other",
            "ns\\path",
        ] {
            assert!(trim_turns(OpenAiChat, body.as_bytes(), 1, ns, 60, &|| false).is_none());
        }
        for (keep, ttl, expired) in [(0, 60, false), (2, 60, false), (1, 0, false), (1, 60, true)] {
            assert!(
                trim_turns(OpenAiChat, body.as_bytes(), keep, "default", ttl, &|| {
                    expired
                })
                .is_none()
            );
        }
    }
}
