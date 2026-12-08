//! Adapts provider-shaped JSON payloads. [`compress_for`] retains the legacy Chat
//! Completions and Anthropic Messages path. [`observation`] works on explicit provider
//! tool-result units rather than sending the envelope through generic JSON compression.
//!
//! # Why four variants collapse onto two wire shapes
//!
//! [`AdapterFormat::LiteLlmProxy`] and [`AdapterFormat::VercelAiSdk`] map to the *identical*
//! OpenAI chat-completions wire shape as [`AdapterFormat::OpenAiChat`]: LiteLLM's proxy and the
//! Vercel AI SDK's OpenAI-compatible provider both transmit that same `{"messages": [...]}`
//! shape on the wire, so both route through the same adapter as `OpenAiChat` rather than getting
//! bespoke handling.
//!
//! LangChain, Agno, ASGI, and Strands are framework/agent layers, not distinct wire formats of
//! their own — they ultimately transmit OpenAI-chat-shaped or Anthropic-messages-shaped JSON to
//! the provider, so there is no separate byte-level shape for this crate to adapt for them.
//! Callers targeting those frameworks use [`AdapterFormat::OpenAiChat`] or
//! [`AdapterFormat::AnthropicMessages`] directly, matching whichever wire shape that framework
//! actually emits underneath.
//!
//! The scope boundary is deliberate. What this crate owes is provider-shape parity for the wire
//! shapes it actually adapts, and an optional extension crate like this one must not grow a
//! provider SDK dependency per framework name. Adapters therefore cover wire shapes, not every
//! framework name, so the framework/agent layers above stay out of this crate's surface until
//! they emit a shape of their own.

pub mod dedup;
pub mod fit_request;
pub mod manifest;
pub mod observation;
#[doc(hidden)]
pub mod sdk;
pub mod select;
pub mod select_runtime;
pub mod semantic;
pub mod session;
pub mod tools;

use tokenfold_core::{CompressionInput, CompressionOutput, CompressionPolicy, TokenFoldError};

pub use observation::ObservationPolicy;

/// The provider wire-shape a payload should be adapted through.
///
/// See the module docs for why `LiteLlmProxy` and `VercelAiSdk` collapse onto the same
/// OpenAI-shaped adapter as `OpenAiChat`, and why LangChain/Agno/ASGI/Strands aren't variants at
/// all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterFormat {
    /// OpenAI `/v1/chat/completions` request/response wire shape.
    OpenAiChat,
    /// Anthropic `/v1/messages` request/response wire shape.
    AnthropicMessages,
    /// OpenAI Responses input items, supported by the observation adapter.
    OpenAiResponses,
    /// Gemini GenerateContent turns, supported by the observation adapter.
    GeminiGenerateContent,
    /// LiteLLM's proxy: transmits the OpenAI chat-completions wire shape.
    LiteLlmProxy,
    /// Vercel AI SDK's OpenAI-compatible provider: transmits the OpenAI chat-completions wire
    /// shape.
    VercelAiSdk,
}

/// Routes `payload` through [`tokenfold_core::compress`] using the [`InputFormat`] that matches
/// `format`'s wire shape: `OpenAiChat`/`LiteLlmProxy`/`VercelAiSdk` all use
/// [`InputFormat::OpenAiJson`], and `AnthropicMessages` uses [`InputFormat::AnthropicJson`].
///
/// Responses and Gemini GenerateContent require the observation adapter, not this legacy path.
///
/// [`InputFormat`]: tokenfold_core::InputFormat
/// [`InputFormat::OpenAiJson`]: tokenfold_core::InputFormat::OpenAiJson
/// [`InputFormat::AnthropicJson`]: tokenfold_core::InputFormat::AnthropicJson
pub fn compress_for(
    format: AdapterFormat,
    payload: &[u8],
    policy: &CompressionPolicy,
) -> Result<CompressionOutput, TokenFoldError> {
    let input = match format {
        AdapterFormat::OpenAiChat | AdapterFormat::LiteLlmProxy | AdapterFormat::VercelAiSdk => {
            CompressionInput::openai_json(payload.to_vec())
        }
        AdapterFormat::AnthropicMessages => CompressionInput::anthropic_json(payload.to_vec()),
        AdapterFormat::OpenAiResponses | AdapterFormat::GeminiGenerateContent => {
            return Err(TokenFoldError::InvalidInput(
                "use the observation adapter for this wire format".into(),
            ));
        }
    };
    tokenfold_core::compress(input, policy)
}

/// Verifies that `compressed` still has the provider wire-shape a downstream SDK expects for
/// `format`, relative to `original`. Both `original` and `compressed` are parsed as JSON.
///
/// For OpenAI-shaped formats (`OpenAiChat`, `LiteLlmProxy`, `VercelAiSdk`):
/// - both must have a top-level `messages` array of the same length;
/// - for each index, the `role` field must exist and be byte-identical between `original` and
///   `compressed` (a message's `content` may shrink, but its `role` must never change or be
///   dropped);
/// - the per-message fields `tool_calls`, `function_call`, `tool_call_id` and `name` must match
///   exactly, including presence (`None` vs `Some`). A tool call's `id`,
///   `function.name`/`function.arguments` and a tool result's `tool_call_id` are what link calls to
///   results, so rewriting or dropping any of them corrupts the request.
///
/// For `AnthropicMessages`:
/// - both must have a `messages` array of the same length with a matching `role` per index;
/// - if `original` has a top-level `model` field, `compressed` must have the identical value for
///   it.
///
/// Responses allows only string and input-text changes to typed function outputs.
/// Gemini GenerateContent permits only lexical changes with identical JSON values.
///
/// Returns `Err(String)` describing exactly what mismatched on failure, `Ok(())` on success.
pub fn verify_shape_parity(
    format: AdapterFormat,
    original: &[u8],
    compressed: &[u8],
) -> Result<(), String> {
    verify_shape_parity_until(format, original, compressed, None)
}

pub(crate) fn verify_shape_parity_until(
    format: AdapterFormat,
    original: &[u8],
    compressed: &[u8],
    expired: Option<&dyn Fn() -> bool>,
) -> Result<(), String> {
    let parse = |bytes, side| {
        let parsed = match expired {
            Some(check) => tokenfold_core::transforms::json::parse_json_checked(bytes, check),
            None => serde_json::from_slice(bytes).map(Some),
        };
        parsed
            .map_err(|e| format!("{side} payload is not valid JSON: {e}"))?
            .ok_or_else(|| "deadline".to_owned())
    };
    let mut original = parse(original, "original")?;
    let mut compressed = parse(compressed, "compressed")?;

    let result = match format {
        AdapterFormat::OpenAiChat | AdapterFormat::LiteLlmProxy | AdapterFormat::VercelAiSdk => {
            verify_openai_shape(&original, &compressed, expired)
        }
        AdapterFormat::AnthropicMessages => verify_anthropic_shape(&original, &compressed, expired),
        AdapterFormat::OpenAiResponses => {
            mask_responses_output_text(&mut original, expired)?;
            mask_responses_output_text(&mut compressed, expired)?;
            shape_equal(&original, &compressed, expired)
                .then_some(())
                .ok_or_else(|| "Responses envelope changed outside function output text".into())
        }
        AdapterFormat::GeminiGenerateContent => (original
            .get("contents")
            .is_some_and(serde_json::Value::is_array)
            && shape_equal(&original, &compressed, expired))
        .then_some(())
        .ok_or_else(|| "Gemini GenerateContent structure changed".into()),
    };
    check_shape_deadline(expired)?;
    result
}

fn check_shape_deadline(expired: Option<&dyn Fn() -> bool>) -> Result<(), String> {
    if expired.is_some_and(|check| check()) {
        return Err("deadline".into());
    }
    Ok(())
}

fn shape_equal(
    left: &serde_json::Value,
    right: &serde_json::Value,
    expired: Option<&dyn Fn() -> bool>,
) -> bool {
    use serde_json::Value;

    let Some(check) = expired else {
        return left == right;
    };
    if check() {
        return false;
    }
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    !check()
                        && b.get(key)
                            .is_some_and(|other| shape_equal(value, other, expired))
                })
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| shape_equal(a, b, expired))
        }
        (Value::String(a), Value::String(b)) => {
            a.len() == b.len()
                && a.as_bytes()
                    .chunks(4096)
                    .zip(b.as_bytes().chunks(4096))
                    .all(|(a, b)| !check() && a == b)
        }
        _ => left == right,
    }
}

fn mask_responses_output_text(
    value: &mut serde_json::Value,
    expired: Option<&dyn Fn() -> bool>,
) -> Result<(), String> {
    let items = value
        .get_mut("input")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or("Responses payload is missing an input array")?;
    for item in items {
        check_shape_deadline(expired)?;
        if item["type"] != "function_call_output" {
            continue;
        }
        match item.get_mut("output") {
            Some(serde_json::Value::String(text)) => text.clear(),
            Some(serde_json::Value::Array(parts)) => {
                for part in parts {
                    check_shape_deadline(expired)?;
                    if part["type"] == "input_text"
                        && let Some(serde_json::Value::String(text)) = part.get_mut("text")
                    {
                        text.clear();
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn messages_array<'a>(
    value: &'a serde_json::Value,
    label: &str,
) -> Result<&'a Vec<serde_json::Value>, String> {
    value
        .get("messages")
        .and_then(|m| m.as_array())
        .ok_or_else(|| format!("{label} payload is missing a top-level `messages` array"))
}

fn verify_role_parity(
    orig_messages: &[serde_json::Value],
    comp_messages: &[serde_json::Value],
    expired: Option<&dyn Fn() -> bool>,
) -> Result<(), String> {
    if orig_messages.len() != comp_messages.len() {
        return Err(format!(
            "`messages` array length mismatch: original has {}, compressed has {}",
            orig_messages.len(),
            comp_messages.len()
        ));
    }

    for (i, (orig_msg, comp_msg)) in orig_messages.iter().zip(comp_messages.iter()).enumerate() {
        check_shape_deadline(expired)?;
        let orig_role = orig_msg
            .get("role")
            .ok_or_else(|| format!("message index {i}: original message is missing `role`"))?;
        let comp_role = comp_msg
            .get("role")
            .ok_or_else(|| format!("message index {i}: `role` was dropped in compressed output"))?;
        if !shape_equal(orig_role, comp_role, expired) {
            check_shape_deadline(expired)?;
            if expired.is_some() {
                return Err(format!("message index {i}: `role` changed"));
            }
            return Err(format!(
                "message index {i}: `role` changed from {orig_role} to {comp_role}"
            ));
        }
    }

    Ok(())
}

fn verify_openai_shape(
    original: &serde_json::Value,
    compressed: &serde_json::Value,
    expired: Option<&dyn Fn() -> bool>,
) -> Result<(), String> {
    let orig_messages = messages_array(original, "original")?;
    let comp_messages = messages_array(compressed, "compressed")?;

    verify_role_parity(orig_messages, comp_messages, expired)?;

    for (i, (orig_msg, comp_msg)) in orig_messages.iter().zip(comp_messages.iter()).enumerate() {
        check_shape_deadline(expired)?;
        for key in ["tool_calls", "function_call", "tool_call_id", "name"] {
            let same = match (orig_msg.get(key), comp_msg.get(key)) {
                (Some(a), Some(b)) => shape_equal(a, b, expired),
                (None, None) => true,
                _ => false,
            };
            if !same {
                check_shape_deadline(expired)?;
                if expired.is_some() {
                    return Err(format!(
                        "message index {i}: immutable field `{key}` changed"
                    ));
                }
                return Err(format!(
                    "message index {i}: immutable field `{key}` changed from {} to {}",
                    described_field(orig_msg, key),
                    described_field(comp_msg, key)
                ));
            }
        }
    }

    Ok(())
}

/// Renders `msg[key]` for a mismatch message, distinguishing an absent key from a JSON `null`.
fn described_field(msg: &serde_json::Value, key: &str) -> String {
    match msg.get(key) {
        Some(value) => value.to_string(),
        None => "(absent)".to_string(),
    }
}

fn verify_anthropic_shape(
    original: &serde_json::Value,
    compressed: &serde_json::Value,
    expired: Option<&dyn Fn() -> bool>,
) -> Result<(), String> {
    let orig_messages = messages_array(original, "original")?;
    let comp_messages = messages_array(compressed, "compressed")?;

    verify_role_parity(orig_messages, comp_messages, expired)?;

    if let Some(orig_model) = original.get("model") {
        match compressed.get("model") {
            Some(comp_model) if shape_equal(orig_model, comp_model, expired) => {}
            Some(comp_model) => {
                check_shape_deadline(expired)?;
                if expired.is_some() {
                    return Err("top-level `model` changed".into());
                }
                return Err(format!(
                    "top-level `model` changed from {orig_model} to {comp_model}"
                ));
            }
            None => {
                return Err("top-level `model` was dropped in compressed output".to_string());
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timed_shape_verification_keeps_existing_provider_invariants() {
        for (format, original, changed) in [
            (
                AdapterFormat::OpenAiChat,
                json!({"messages":[{"role":"assistant","tool_calls":[{"id":"one","function":{"arguments":"{}"}}]}]}),
                json!({"messages":[{"role":"assistant","tool_calls":[{"id":"two","function":{"arguments":"{}"}}]}]}),
            ),
            (
                AdapterFormat::AnthropicMessages,
                json!({"model":"one","messages":[{"role":"user","content":"text"}]}),
                json!({"model":"two","messages":[{"role":"user","content":"text"}]}),
            ),
            (
                AdapterFormat::OpenAiResponses,
                json!({"previous_response_id":"one","input":[{"type":"function_call_output","output":"x"}]}),
                json!({"previous_response_id":"two","input":[{"type":"function_call_output","output":"y"}]}),
            ),
            (
                AdapterFormat::GeminiGenerateContent,
                json!({"contents":[{"parts":[{"functionResponse":{"response":{"status":"one"}}}]}]}),
                json!({"contents":[{"parts":[{"functionResponse":{"response":{"status":"two"}}}]}]}),
            ),
        ] {
            let pretty = serde_json::to_vec_pretty(&original).unwrap();
            let compact = serde_json::to_vec(&original).unwrap();
            let changed = serde_json::to_vec(&changed).unwrap();
            assert!(verify_shape_parity_until(format, &pretty, &compact, Some(&|| false)).is_ok());
            assert!(verify_shape_parity_until(format, &pretty, &changed, Some(&|| false)).is_err());
            assert!(
                verify_shape_parity_until(format, &pretty, b"{", Some(&|| false))
                    .unwrap_err()
                    .starts_with("compressed payload is not valid JSON")
            );
        }
    }

    #[test]
    fn timed_shape_comparison_checks_inside_long_protected_strings() {
        let value = json!({"opaque":"x".repeat(128 * 1024)});
        let checks = std::cell::Cell::new(0);
        assert!(!shape_equal(
            &value,
            &value,
            Some(&|| {
                checks.set(checks.get() + 1);
                checks.get() == 8
            })
        ));
        assert_eq!(checks.get(), 8);
    }

    fn default_policy() -> CompressionPolicy {
        CompressionPolicy::builder().build().unwrap()
    }

    /// A 2-message OpenAI chat-completions conversation (user question, assistant tool call)
    /// plus a `tools` array whose schema has an `examples` field long enough for
    /// `schema_compaction` to actually shrink.
    fn openai_fixture() -> serde_json::Value {
        json!({
            "model": "gpt-4",
            "messages": [
                {
                    "role": "user",
                    "content": "What's the weather in Boston, Chicago, and Denver?"
                },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_abc123",
                            "type": "function",
                            "function": {
                                "name": "get_weather",
                                "arguments": "{\"location\":\"Boston, MA\"}"
                            }
                        }
                    ]
                }
            ],
            "tools": [
                {
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "description": "Get the current weather for a location.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "location": {
                                    "type": "string",
                                    "examples": [
                                        "Boston, MA",
                                        "New York, NY",
                                        "Paris, France",
                                        "Tokyo, Japan"
                                    ]
                                }
                            },
                            "required": ["location"]
                        }
                    }
                }
            ]
        })
    }

    /// A 2-message Anthropic messages conversation plus a `tools` array whose schema has an
    /// `examples` field long enough for `schema_compaction` to actually shrink.
    fn anthropic_fixture() -> serde_json::Value {
        json!({
            "model": "claude-3-opus-20240229",
            "system": "You are a helpful assistant with access to tools.",
            "messages": [
                {
                    "role": "user",
                    "content": "What's the weather in Boston, Chicago, and Denver today?"
                },
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Let me check that for you."}]
                }
            ],
            "tools": [
                {
                    "name": "get_weather",
                    "description": "Get the current weather for a location.",
                    "input_schema": {
                        "type": "object",
                        "properties": {
                            "location": {
                                "type": "string",
                                "examples": [
                                    "Boston, MA",
                                    "New York, NY",
                                    "Paris, France",
                                    "Tokyo, Japan"
                                ]
                            }
                        },
                        "required": ["location"]
                    }
                }
            ]
        })
    }

    #[test]
    fn openai_chat_round_trip_preserves_provider_shape() {
        let payload = serde_json::to_vec(&openai_fixture()).unwrap();
        let policy = default_policy();
        let output = compress_for(AdapterFormat::OpenAiChat, &payload, &policy).unwrap();
        let result = verify_shape_parity(AdapterFormat::OpenAiChat, &payload, &output.bytes);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn anthropic_messages_round_trip_preserves_provider_shape() {
        let payload = serde_json::to_vec(&anthropic_fixture()).unwrap();
        let policy = default_policy();
        let output = compress_for(AdapterFormat::AnthropicMessages, &payload, &policy).unwrap();
        let result = verify_shape_parity(AdapterFormat::AnthropicMessages, &payload, &output.bytes);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn litellm_proxy_round_trip_preserves_openai_shape() {
        // LiteLLM's proxy transmits the OpenAI chat-completions wire shape on the wire (see the
        // module docs), so it uses the same fixture shape as `openai_chat_round_trip...`.
        let payload = serde_json::to_vec(&openai_fixture()).unwrap();
        let policy = default_policy();
        let output = compress_for(AdapterFormat::LiteLlmProxy, &payload, &policy).unwrap();
        let result = verify_shape_parity(AdapterFormat::LiteLlmProxy, &payload, &output.bytes);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn vercel_ai_sdk_round_trip_preserves_openai_shape() {
        // The Vercel AI SDK's OpenAI-compatible provider transmits the OpenAI chat-completions
        // wire shape on the wire (see the module docs), so it uses the same fixture shape as
        // `openai_chat_round_trip...`.
        let payload = serde_json::to_vec(&openai_fixture()).unwrap();
        let policy = default_policy();
        let output = compress_for(AdapterFormat::VercelAiSdk, &payload, &policy).unwrap();
        let result = verify_shape_parity(AdapterFormat::VercelAiSdk, &payload, &output.bytes);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn observation_contract_rejects_changed_tool_call_fields() {
        let original = openai_fixture();
        let original_bytes = serde_json::to_vec(&original).unwrap();
        for (pointer, replacement) in [
            ("/messages/1/tool_calls/0/id", json!("call_other")),
            (
                "/messages/1/tool_calls/0/function/name",
                json!("other_tool"),
            ),
            (
                "/messages/1/tool_calls/0/function/arguments",
                json!("{\"location\": \"Rome\"}"),
            ),
        ] {
            let mut changed = original.clone();
            *changed
                .pointer_mut(pointer)
                .unwrap_or_else(|| panic!("fixture is missing {pointer}")) = replacement;
            let changed_bytes = serde_json::to_vec(&changed).unwrap();
            assert!(
                verify_shape_parity(AdapterFormat::OpenAiChat, &original_bytes, &changed_bytes)
                    .is_err(),
                "{pointer} can be rewritten without failing shape verification"
            );
        }
    }

    #[test]
    fn observation_contract_rejects_changed_result_identity() {
        let mut original = openai_fixture();
        original["messages"].as_array_mut().unwrap().push(json!({
            "role": "tool",
            "tool_call_id": "call_abc123",
            "content": "{\"temperature\": 18}"
        }));
        let original_bytes = serde_json::to_vec(&original).unwrap();

        let mut changed = original.clone();
        changed["messages"][2]["tool_call_id"] = json!("call_other");
        let changed_bytes = serde_json::to_vec(&changed).unwrap();

        assert!(
            verify_shape_parity(AdapterFormat::OpenAiChat, &original_bytes, &changed_bytes)
                .is_err()
        );
    }

    #[test]
    fn dropped_role_field_is_detected_as_a_shape_mismatch() {
        let original = serde_json::to_vec(&openai_fixture()).unwrap();

        let mut mangled = openai_fixture();
        mangled["messages"][0]
            .as_object_mut()
            .expect("message 0 is an object")
            .remove("role");
        let compressed = serde_json::to_vec(&mangled).unwrap();

        let result = verify_shape_parity(AdapterFormat::OpenAiChat, &original, &compressed);
        assert!(result.is_err());
    }
}
