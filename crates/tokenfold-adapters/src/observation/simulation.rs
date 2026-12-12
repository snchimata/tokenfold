use serde_json::Value;
use tokenfold_core::report::{SimulationBlock, SimulationBlocks};

use super::wire;
use crate::{AdapterFormat, is_responses_tool_output, responses_output_type_for_call};

const MAX_SOURCE_BYTES: usize = 128 * 1024;
const MAX_BLOCKS: usize = 128;

/// Count isolated raw source spans; deliberately do not infer missing framing by subtraction.
pub(super) fn blocks(
    format: AdapterFormat,
    payload: &[u8],
    exact: bool,
    expired: &dyn Fn() -> bool,
    mut count: impl FnMut(&[u8]) -> Option<usize>,
) -> Option<SimulationBlocks> {
    if payload.len() > MAX_SOURCE_BYTES || expired() {
        return None;
    }
    // Do not apply a permissive SDK JSON parse to diagnostic role attribution.
    let parsed =
        tokenfold_core::safety::parse_unambiguous_json_checked(payload, expired).ok()??;
    let text = std::str::from_utf8(payload).ok()?;
    let (sequence, system, alias) = match format {
        AdapterFormat::OpenAiChat => ("messages", "system", None),
        AdapterFormat::AnthropicMessages => ("messages", "system", None),
        AdapterFormat::OpenAiResponses => ("input", "instructions", None),
        AdapterFormat::GeminiGenerateContent => {
            ("contents", "systemInstruction", Some("system_instruction"))
        }
        _ => return None,
    };
    if alias.is_some_and(|alias| parsed.get(system).is_some() && parsed.get(alias).is_some()) {
        return None;
    }
    let (messages, system, tools) = if let Some(alias) = alias {
        let [messages, system, alias, tools] =
            wire::object(text, [sequence, system, alias, "tools"], expired)?;
        (messages, system.or(alias), tools)
    } else {
        let [messages, system, tools] = wire::object(text, [sequence, system, "tools"], expired)?;
        (messages, system, tools)
    };
    let mut blocks = SimulationBlocks::new();
    let mut remaining = MAX_BLOCKS;
    let mut record = |label, span: &str| {
        remaining = remaining.checked_sub(1)?;
        let tokens = count(span.as_bytes())? as u64;
        let block = blocks
            .entry(label)
            .or_insert(SimulationBlock { tokens: 0, exact });
        block.tokens = block.tokens.checked_add(tokens)?;
        Some(())
    };

    if let Some(span) = system {
        record("system", span)?;
    }
    if let Some(span) = tools {
        record("tool_definitions", span)?;
    }
    let source = parsed.get(sequence)?;
    let messages = messages?;
    if format == AdapterFormat::OpenAiResponses && source.is_string() {
        record("user", messages)?;
    } else {
        let mut items = source.as_array()?.iter();
        wire::array(messages, expired, |raw| {
            record_item(format, items.next()?, raw, expired, &mut record)
        })?;
        if items.next().is_some() {
            return None;
        }
    }
    (!expired()).then_some(blocks)
}

fn record_item(
    format: AdapterFormat,
    item: &Value,
    raw: &str,
    expired: &dyn Fn() -> bool,
    record: &mut impl FnMut(&'static str, &str) -> Option<()>,
) -> Option<()> {
    let role = match item["role"].as_str() {
        Some("system" | "developer") => "system",
        Some("user") => "user",
        Some("assistant" | "model") => "assistant",
        Some("tool" | "function") => "tool_results",
        _ => "other",
    };
    let key = match format {
        AdapterFormat::AnthropicMessages => "content",
        AdapterFormat::GeminiGenerateContent => "parts",
        AdapterFormat::OpenAiResponses if is_responses_tool_output(item) => {
            return record("tool_results", raw);
        }
        AdapterFormat::OpenAiResponses if item["type"] == "reasoning" => {
            return record("reasoning", raw);
        }
        AdapterFormat::OpenAiResponses if responses_output_type_for_call(item).is_some() => {
            return record("assistant", raw);
        }
        _ => return record(role, raw),
    };
    let Some(parts) = item[key].as_array() else {
        return record(role, raw);
    };
    let mut parts = parts.iter();
    let [spans] = wire::object(raw, [key], expired)?;
    wire::array(spans?, expired, |span| {
        let part = parts.next()?;
        let label = if format == AdapterFormat::GeminiGenerateContent {
            if part.get("functionResponse").is_some() || part.get("function_response").is_some() {
                "tool_results"
            } else if part["thought"] == true {
                "reasoning"
            } else if ["inlineData", "fileData", "inline_data", "file_data"]
                .iter()
                .any(|key| part.get(*key).is_some())
            {
                "media"
            } else {
                role
            }
        } else {
            match part["type"].as_str() {
                Some("tool_result") => "tool_results",
                Some("thinking" | "redacted_thinking") => "reasoning",
                Some("image" | "audio" | "document") => "media",
                _ => role,
            }
        };
        record(label, span)
    })?;
    parts.next().is_none().then_some(())
}
