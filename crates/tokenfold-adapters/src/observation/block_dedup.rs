//! Keep the line-block inverse independent of the compression policy and unit selection.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    time::{Duration, Instant},
};

use serde_json::Value;
use tokenfold_core::{
    CompressionPolicy, InputFormat,
    retrieval_store::contains_inline_marker_checked,
    router::{ContentKind, detect, has_workflow_tags},
    safety::parse_unambiguous_json_checked,
    sdk::MAX_RESTORE_BYTES,
    transforms::redaction::contains_secret,
};

use super::{
    Eligible, RawBlock, VerifiedCandidate, conversation_items, is_retrieve_name,
    preceding_tool_calls, result_group, result_text_parts, wire,
};
use crate::{
    AdapterFormat,
    dedup::blocks::{self, BlockError},
};

struct Leaf<'a> {
    exchange: Option<usize>,
    path: String,
    text: &'a str,
    wire: &'a str,
}

pub(super) struct Compact {
    pub candidate: VerifiedCandidate,
    pub edits: Vec<(usize, Range<usize>, Duration)>,
}

pub(super) fn compact_selected(
    format: AdapterFormat,
    body: &[u8],
    baseline: &Value,
    eligible: &[Eligible<'_>],
    policy: &CompressionPolicy,
    expired: &dyn Fn() -> bool,
) -> Option<Compact> {
    if !policy.cross_turn_dedup_enabled()
        || body.len() > MAX_RESTORE_BYTES
        || !matches!(
            format,
            AdapterFormat::OpenAiChat
                | AdapterFormat::AnthropicMessages
                | AdapterFormat::OpenAiResponses
        )
        || !policy.lossy_preserve.is_empty()
    {
        return None;
    }
    let exchanges = exchange_ids(
        format,
        conversation_items(format, baseline).as_array()?,
        expired,
    )?;
    let mut index = blocks::Index::default();
    let mut bytes = Vec::new();
    let mut edits = Vec::new();
    let mut chat_part_edits = Vec::new();
    let mut chat_messages = HashSet::new();
    let mut cursor = 0;
    for (unit, item) in eligible.iter().enumerate() {
        if expired() {
            return None;
        }
        let text = item.content.as_bytes();
        if item.role != "tool"
            || item.object
            || item.format == InputFormat::Json
            || item.tool.is_none_or(is_retrieve_name)
            || text.len() > blocks::MAX_UNIT_BYTES
            || !text.contains(&b'\n')
            || has_workflow_tags(text)
            || detect(&text[..item.content.floor_char_boundary(16 * 1024)])
                == ContentKind::GitStatus
            || contains_secret(text)
            || contains_inline_marker_checked(text, expired) != Some(false)
            || policy.original_rewrite_guard(text, expired).is_some()
            || serde_json::to_string(item.content).ok().as_deref() != Some(item.wire)
        {
            continue;
        }
        let mut message: usize = item.path.split('/').nth(2)?.parse().ok()?;
        let Some(exchange) = exchanges.get(message).copied().flatten() else {
            continue;
        };
        let unit_start = Instant::now();
        let Some(folded) = index.consider(&item.path, exchange, item.content, expired) else {
            continue;
        };
        let offset = (item.wire.as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
        if offset < cursor || !body.get(offset..)?.starts_with(item.wire.as_bytes()) {
            return None;
        }
        bytes.extend_from_slice(&body[cursor..offset]);
        cursor = offset + item.wire.len();
        let start = bytes.len();
        serde_json::to_writer(&mut bytes, &folded).ok()?;
        let span = start..bytes.len();
        if format == AdapterFormat::OpenAiChat {
            message = item.chat_part_of.unwrap_or(message);
            chat_messages.insert(message);
            if item.chat_part_of.is_some() {
                chat_part_edits.push(span.clone());
            }
        }
        edits.push((unit, span, unit_start.elapsed()));
    }
    if edits.is_empty() || expired() {
        return None;
    }
    bytes.extend_from_slice(&body[cursor..]);
    if bytes.len() >= body.len() || expand_request(format, &bytes, expired).ok()?.as_slice() != body
    {
        return None;
    }
    crate::verify_shape_parity_until(format, body, &bytes, Some(expired)).ok()?;
    Some(Compact {
        candidate: VerifiedCandidate {
            bytes,
            role_replacements: Vec::new(),
            chat_part_edits,
            edited_chat_results: chat_messages.len(),
        },
        edits,
    })
}

pub(super) fn has_frames(
    format: AdapterFormat,
    wire: &str,
    value: &Value,
    expired: &dyn Fn() -> bool,
) -> bool {
    matches!(
        format,
        AdapterFormat::OpenAiChat
            | AdapterFormat::OpenAiResponses
            | AdapterFormat::AnthropicMessages
    ) && wire.contains(blocks::HEADER.trim_end())
        && tool_leaves(format, wire, value, expired).is_none_or(|leaves| {
            leaves
                .iter()
                .any(|leaf| leaf.text.starts_with(blocks::HEADER))
        })
}

pub(crate) fn expand_request(
    format: AdapterFormat,
    body: &[u8],
    expired: &dyn Fn() -> bool,
) -> Result<Vec<u8>, BlockError> {
    if body.len() > MAX_RESTORE_BYTES {
        return Err(BlockError::OverLimit);
    }
    let raw = std::str::from_utf8(body).map_err(|_| BlockError::InvalidFrame)?;
    let value = parse_unambiguous_json_checked(body, expired)
        .map_err(|_| BlockError::InvalidFrame)?
        .ok_or(BlockError::Deadline)?;
    let leaves = tool_leaves(format, raw, &value, expired).ok_or_else(|| {
        if expired() {
            BlockError::Deadline
        } else {
            BlockError::InvalidFrame
        }
    })?;
    // Chat and Messages both use `messages`; a foreign tool frame is not plain input.
    if raw.contains(blocks::HEADER.trim_end()) {
        for peer in [
            AdapterFormat::OpenAiChat,
            AdapterFormat::AnthropicMessages,
            AdapterFormat::OpenAiResponses,
        ] {
            if peer != format
                && tool_leaves(peer, raw, &value, expired).is_some_and(|leaves| {
                    leaves
                        .iter()
                        .any(|leaf| leaf.text.starts_with(blocks::HEADER))
                })
            {
                return Err(BlockError::InvalidFrame);
            }
        }
    }
    // Cache only referenced sources, not every line in a request with no frames.
    let mut needed = HashSet::new();
    for leaf in &leaves {
        if expired() {
            return Err(BlockError::Deadline);
        }
        if let Some(frame) = leaf.text.strip_prefix(blocks::HEADER) {
            for line in frame.split_inclusive('\n') {
                if expired() {
                    return Err(BlockError::Deadline);
                }
                if let Some((path, _)) = blocks::parse_reference(line) {
                    needed.insert(path);
                    if needed.len() > blocks::MAX_SOURCES {
                        return Err(BlockError::OverLimit);
                    }
                }
            }
        }
    }
    let mut sources = HashMap::new();
    let mut result = Vec::new();
    let mut cursor = 0;
    for leaf in &leaves {
        if expired() {
            return Err(BlockError::Deadline);
        }
        let Some(expanded) = blocks::expand(leaf.text, MAX_RESTORE_BYTES, expired, |path| {
            sources
                .get(path)
                .and_then(|(exchange, lines): &(usize, Vec<&str>)| {
                    (*exchange < leaf.exchange?).then_some(lines.as_slice())
                })
        })?
        else {
            if needed.contains(leaf.path.as_str())
                && let Some(exchange) = leaf.exchange
                && let Some(lines) = blocks::inline_lines(leaf.text, expired)
            {
                sources.insert(leaf.path.as_str(), (exchange, lines));
            }
            continue;
        };
        // Canonical string encoding is what the producer verifies; don't normalize other wire.
        if serde_json::to_string(leaf.text).ok().as_deref() != Some(leaf.wire) {
            return Err(BlockError::InvalidFrame);
        }
        let offset = (leaf.wire.as_ptr() as usize) - (raw.as_ptr() as usize);
        let replacement = serde_json::to_vec(&expanded).map_err(|_| BlockError::InvalidFrame)?;
        append(&mut result, &body[cursor..offset])?;
        append(&mut result, &replacement)?;
        cursor = offset + leaf.wire.len();
    }
    if expired() {
        return Err(BlockError::Deadline);
    }
    append(&mut result, &body[cursor..])?;
    Ok(result)
}

fn append(output: &mut Vec<u8>, bytes: &[u8]) -> Result<(), BlockError> {
    if output.len().saturating_add(bytes.len()) > MAX_RESTORE_BYTES {
        return Err(BlockError::OverLimit);
    }
    output.extend_from_slice(bytes);
    Ok(())
}

fn tool_leaves<'a>(
    format: AdapterFormat,
    raw: &'a str,
    value: &'a Value,
    expired: &dyn Fn() -> bool,
) -> Option<Vec<Leaf<'a>>> {
    if format == AdapterFormat::OpenAiResponses
        && (value["input"].is_string()
            || (value["input"].is_null() && value["instructions"].is_string()))
    {
        return Some(Vec::new());
    }
    let key = match format {
        AdapterFormat::OpenAiChat | AdapterFormat::AnthropicMessages => "messages",
        AdapterFormat::OpenAiResponses => "input",
        _ => return None,
    };
    let [items] = wire::object(raw, [key], expired)?;
    let items = wire::array(items?, expired, Some)?;
    let mut leaves = Vec::new();
    let values = value[key].as_array()?;
    let exchanges = exchange_ids(format, values, expired)?;
    for (index, ((item, raw_item), exchange)) in values.iter().zip(items).zip(exchanges).enumerate()
    {
        if expired() {
            return None;
        }
        match format {
            AdapterFormat::OpenAiChat if item["role"] == "tool" => {
                let [raw] = wire::object(raw_item, ["content"], expired)?;
                add_text(
                    &item["content"],
                    raw,
                    "text",
                    format!("/messages/{index}/content"),
                    exchange,
                    &mut leaves,
                    expired,
                )?;
            }
            AdapterFormat::OpenAiResponses if item["type"] == "function_call_output" => {
                let [raw] = wire::object(raw_item, ["output"], expired)?;
                add_text(
                    &item["output"],
                    raw,
                    "input_text",
                    format!("/input/{index}/output"),
                    exchange,
                    &mut leaves,
                    expired,
                )?;
            }
            AdapterFormat::AnthropicMessages
                if item["role"] == "user" && item["content"].is_array() =>
            {
                let [raw] = wire::object(raw_item, ["content"], expired)?;
                let blocks = RawBlock::read_array(raw?, expired)?;
                for (part, (block, raw_block)) in
                    item["content"].as_array()?.iter().zip(blocks).enumerate()
                {
                    if block["type"] == "tool_result" {
                        add_text(
                            &block["content"],
                            raw_block.content,
                            "text",
                            format!("/messages/{index}/content/{part}/content"),
                            exchange,
                            &mut leaves,
                            expired,
                        )?;
                    }
                }
            }
            _ => (),
        }
    }
    Some(leaves)
}

fn add_text<'a>(
    value: &'a Value,
    raw: Option<&'a str>,
    kind: &'static str,
    path: String,
    exchange: Option<usize>,
    leaves: &mut Vec<Leaf<'a>>,
    expired: &dyn Fn() -> bool,
) -> Option<()> {
    if let (Some(text), Some(wire)) = (value.as_str(), raw) {
        leaves.push(Leaf {
            path,
            text,
            wire,
            exchange,
        });
    } else if value.is_array() {
        let parts = RawBlock::read_array(raw?, expired)?;
        for (index, text) in result_text_parts(value, kind) {
            let index = index?;
            leaves.push(Leaf {
                exchange,
                path: format!("{path}/{index}/text"),
                text: text?,
                wire: parts.get(index)?.text?,
            });
        }
    }
    Some(())
}

/// Map completed results to their initiating call batch, including interleaved Responses outputs.
fn exchange_ids(
    format: AdapterFormat,
    items: &[Value],
    expired: &dyn Fn() -> bool,
) -> Option<Vec<Option<usize>>> {
    let mut exchanges = vec![None; items.len()];
    match format {
        AdapterFormat::OpenAiChat => {
            let mut start = 0;
            while start < items.len() {
                if expired() {
                    return None;
                }
                if items[start]["role"] != "tool" {
                    start += 1;
                    continue;
                }
                let (results, end) = result_group(items, start);
                let valid = preceding_tool_calls(items, start).is_some_and(|calls| {
                    let mut ids = HashSet::new();
                    calls.len() == results.len()
                        && calls.iter().zip(results).all(|(call, result)| {
                            !expired()
                                && key(call, "id").is_some_and(|id| {
                                    ids.insert(id) && key(result, "tool_call_id") == Some(id)
                                })
                        })
                });
                if valid {
                    exchanges[start..end].fill(Some(start));
                }
                start = end;
            }
        }
        AdapterFormat::AnthropicMessages => {
            for (start, pair) in items.windows(2).enumerate() {
                if expired() {
                    return None;
                }
                if pair[0]["role"] != "assistant" || pair[1]["role"] != "user" {
                    continue;
                }
                let (Some(calls), Some(results)) =
                    (pair[0]["content"].as_array(), pair[1]["content"].as_array())
                else {
                    continue;
                };
                let mut ids = HashSet::new();
                if !calls.iter().all(|call| {
                    !expired()
                        && (call["type"] != "tool_use"
                            || key(call, "id").is_some_and(|id| ids.insert(id)))
                }) || ids.is_empty()
                {
                    continue;
                }
                let mut following_text = false;
                let valid = results.iter().all(|result| {
                    if expired() {
                        return false;
                    }
                    if result["type"] == "tool_result" {
                        !following_text
                            && result.get("is_error").is_none_or(|value| value == false)
                            && key(result, "tool_use_id").is_some_and(|id| ids.remove(id))
                    } else {
                        following_text = true;
                        true
                    }
                });
                if valid && ids.is_empty() {
                    exchanges[start + 1] = Some(start);
                }
            }
        }
        AdapterFormat::OpenAiResponses => {
            let mut batch = None;
            let mut pending = vec![0usize; items.len()];
            let mut calls = HashMap::new();
            let mut answered = HashSet::new();
            for (index, item) in items.iter().enumerate() {
                if expired() {
                    return None;
                }
                if let Some(output_kind) = crate::responses_output_type_for_call(item) {
                    let id = key(item, "call_id")?;
                    let start = *batch.get_or_insert(index);
                    if answered.contains(id) || calls.insert(id, (start, output_kind)).is_some() {
                        return None;
                    }
                    pending[start] += 1;
                } else {
                    batch = None;
                    if crate::is_responses_tool_output(item) {
                        let id = key(item, "call_id")?;
                        if !answered.insert(id) {
                            return None;
                        }
                        if let Some((start, output_kind)) = calls.remove(id) {
                            if item["type"] != output_kind {
                                return None;
                            }
                            if item["status"].is_null() || item["status"] == "completed" {
                                pending[start] -= 1;
                                // Custom results count toward batch completion, not dedup leaves.
                                if output_kind == "function_call_output" {
                                    exchanges[index] = Some(start);
                                }
                            }
                        }
                    }
                }
            }
            for exchange in &mut exchanges {
                if expired() {
                    return None;
                }
                *exchange = exchange.filter(|&start| pending[start] == 0);
            }
        }
        _ => return None,
    }
    (!expired()).then_some(exchanges)
}

fn key<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value[name].as_str().filter(|key| !key.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parallel_exchange_provenance_uses_linear_work() {
        let n = 1024;
        let calls = (0..n)
            .map(|id| json!({"id":id.to_string()}))
            .collect::<Vec<_>>();
        let mut items = vec![json!({"role":"assistant","tool_calls":calls})];
        items.extend((0..n).map(|id| json!({"role":"tool","tool_call_id":id.to_string()})));
        let checks = std::cell::Cell::new(0);
        let exchanges = exchange_ids(AdapterFormat::OpenAiChat, &items, &|| {
            checks.set(checks.get() + 1);
            false
        })
        .unwrap();
        assert!(exchanges[1..].iter().all(|&id| id == Some(1)));
        assert!(
            checks.get() <= 4 * n,
            "{} checks for {n} results",
            checks.get()
        );
    }

    #[test]
    fn interleaved_responses_keep_real_batch_ids_and_exclude_incomplete_batches() {
        let items = [
            json!({"type":"function_call","call_id":"a"}),
            json!({"type":"function_call","call_id":"b"}),
            json!({"type":"function_call_output","call_id":"a"}),
            json!({"type":"message","role":"user"}),
            json!({"type":"function_call_output","call_id":"b"}),
            json!({"type":"function_call_output","call_id":"orphan","name":"queue"}),
            json!({"type":"function_call","call_id":"c"}),
            json!({"type":"function_call","call_id":"d"}),
            json!({"type":"function_call_output","call_id":"c","status":"failed"}),
            json!({"type":"function_call_output","call_id":"d","status":"completed"}),
        ];
        assert_eq!(
            exchange_ids(AdapterFormat::OpenAiResponses, &items, &|| false).unwrap(),
            [
                None,
                None,
                Some(0),
                None,
                Some(0),
                None,
                None,
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn responses_dedup_treats_mixed_calls_as_one_exchange() {
        let items = [
            json!({"type":"function_call","call_id":"a"}),
            json!({"type":"custom_tool_call","call_id":"b"}),
            json!({"type":"function_call","call_id":"c"}),
            json!({"type":"function_call_output","call_id":"a"}),
            json!({"type":"custom_tool_call_output","call_id":"b"}),
            json!({"type":"function_call_output","call_id":"c"}),
            json!({"type":"function_call","call_id":"d"}),
            json!({"type":"function_call_output","call_id":"d"}),
        ];
        assert_eq!(
            exchange_ids(AdapterFormat::OpenAiResponses, &items, &|| false).unwrap(),
            [None, None, None, Some(0), None, Some(0), None, Some(6)]
        );
        let mut mismatched = items;
        mismatched[4]["type"] = json!("function_call_output");
        assert!(exchange_ids(AdapterFormat::OpenAiResponses, &mismatched, &|| false).is_none());
        mismatched[4] = json!({"type":"message","role":"user"});
        assert_eq!(
            exchange_ids(AdapterFormat::OpenAiResponses, &mismatched, &|| false).unwrap(),
            [None, None, None, None, None, None, None, Some(6)]
        );
    }
}
