use crate::InputFormat;

/// Detects a compression input format from the content, not the surface that read it.
/// Unstructured command output is a caller hint; the content-only fallback is plain text.
pub fn detect_format(bytes: &[u8]) -> InputFormat {
    let first = bytes
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace());
    if matches!(first, Some(b'{' | b'['))
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes)
    {
        if let Some(object) = value.as_object()
            && let Some(messages) = object.get("messages").and_then(serde_json::Value::as_array)
            && !messages.is_empty()
        {
            return if object.contains_key("system") {
                InputFormat::AnthropicJson
            } else {
                InputFormat::OpenAiJson
            };
        }
        return InputFormat::Json;
    }

    if bytes.starts_with(b"diff --git")
        || bytes.starts_with(b"@@")
        || String::from_utf8_lossy(bytes).contains("\n+++ ")
    {
        InputFormat::GitDiff
    } else {
        InputFormat::PlainText
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_keeps_chat_json_and_diff_apart_from_plain_text() {
        use InputFormat::*;
        let cases: &[(&[u8], InputFormat)] = &[
            (
                br#" {"messages":[{"role":"user","content":"hello"}]}"#,
                OpenAiJson,
            ),
            (
                br#"{"system":"be brief","messages":[{"role":"user","content":"hello"}]}"#,
                AnthropicJson,
            ),
            (br#"{"messages":[]}"#, Json),
            (b"\t[1, 2]", Json),
            (b"42", PlainText),
            (br#""text""#, PlainText),
            (b"{unfinished", PlainText),
            (b"diff --git a/a b/a\n", GitDiff),
            (b"@@ -1 +1 @@\n", GitDiff),
            (b"--- a/a\n+++ b/a\n", GitDiff),
            (b"--- ordinary divider ---", PlainText),
            (b"\xff\xfe", PlainText),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_format(input), *expected, "{input:?}");
        }
    }
}
