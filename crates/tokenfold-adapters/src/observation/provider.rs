//! Explicit Responses and GenerateContent selectors. Selection is independent of proxy routing.

use super::{
    Eligible, ObservationPolicy, RawBlock, is_eligible, opaque_text_slots, protects_file_read,
    result_text_parts, roles::Selection, tool_result_format, wire,
};
use crate::{is_responses_tool_output, responses_output_type_for_call};
use serde_json::Value;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use tokenfold_core::InputFormat;
use tokenfold_core::safety::{json_matches_minified_checked, parse_unambiguous_json_checked};
use tokenfold_core::sdk::OpaqueTextSlots;

struct RawResponses<'a> {
    input: Option<&'a str>,
    instructions: Option<&'a str>,
}

impl<'a> RawResponses<'a> {
    fn read(payload: &'a str, expired: &dyn Fn() -> bool) -> Option<Self> {
        let [_, _, input, instructions] = wire::object(
            payload,
            [
                "previous_response_id",
                "conversation",
                "input",
                "instructions",
            ],
            expired,
        )?;
        Some(Self {
            input,
            instructions,
        })
    }
}

struct RawResponseItem<'a> {
    output: Option<&'a str>,
    content: Option<&'a str>,
}

impl<'a> RawResponseItem<'a> {
    fn read_array(input: &'a str, expired: &dyn Fn() -> bool) -> Option<Vec<Self>> {
        wire::array(input, expired, |item| {
            let [_, _, _, _, _, _, _, _, output, content] = wire::object(
                item,
                [
                    "type",
                    "call_id",
                    "status",
                    "role",
                    "name",
                    "namespace",
                    "arguments",
                    "input",
                    "output",
                    "content",
                ],
                expired,
            )?;
            Some(Self { output, content })
        })
    }
}

#[derive(Default)]
struct ResponsesLinks<'a> {
    calls: HashMap<&'a str, (usize, &'a Value)>,
    batch_sizes: Vec<usize>,
    in_call_batch: bool,
    answered: HashSet<&'a str>,
}

impl<'a> ResponsesLinks<'a> {
    fn record_non_output(&mut self, item: &'a Value) -> Option<()> {
        if responses_output_type_for_call(item).is_none() {
            self.in_call_batch = false;
            return Some(());
        }
        if !self.in_call_batch {
            self.batch_sizes.push(0);
            self.in_call_batch = true;
        }
        let batch = self.batch_sizes.len() - 1;
        let id = item["call_id"].as_str().filter(|id| !id.is_empty())?;
        if self.answered.contains(id) || self.calls.insert(id, (batch, item)).is_some() {
            return None;
        }
        self.batch_sizes[batch] += 1;
        Some(())
    }

    // None is an invalid result; Some(None) is a result without a visible local call.
    fn link_output(&mut self, item: &'a Value) -> Option<Option<(usize, &'a Value)>> {
        self.in_call_batch = false;
        let id = item["call_id"].as_str().filter(|id| !id.is_empty())?;
        if !self.answered.insert(id) {
            return None;
        }
        let call = self.calls.get(id).copied();
        if call
            .is_some_and(|(_, call)| responses_output_type_for_call(call) != item["type"].as_str())
        {
            return None;
        }
        Some(call)
    }

    fn complete(&self, counts: &HashMap<usize, usize>, expired: impl Fn() -> bool) -> bool {
        counts
            .iter()
            .all(|(&batch, &count)| !expired() && self.batch_sizes[batch] == count)
    }
}

fn responses_server_context(baseline: &Value) -> bool {
    [
        baseline["previous_response_id"].as_str(),
        baseline["conversation"].as_str(),
        baseline["conversation"]["id"].as_str(),
    ]
    .into_iter()
    .flatten()
    .any(|id| !id.is_empty())
}

pub(super) fn responses_units<'a>(
    baseline: &'a Value,
    payload: &'a str,
    selection: &Selection<'_>,
    guard_numbers: bool,
) -> Vec<Eligible<'a>> {
    let Selection {
        compression,
        expired,
        ..
    } = *selection;
    let frozen = compression.role_policy.frozen_prefix_messages;
    let Some(items) = baseline["input"].as_array() else {
        return Vec::new();
    };
    let Some(raw) = RawResponses::read(payload, expired) else {
        return Vec::new();
    };
    let Some(input) = raw
        .input
        .and_then(|input| RawResponseItem::read_array(input, expired))
    else {
        return Vec::new();
    };
    let server_context = responses_server_context(baseline);
    let protect_unresolved = server_context
        && (!compression.excluded_tools.is_empty()
            || crate::tools::catalog_declares_retrieve(baseline));
    let mut links = ResponsesLinks::default();
    let mut selected = Vec::new();
    let mut group = Vec::new();
    let mut group_counts = HashMap::<usize, usize>::new();
    let mut eligible_group = true;
    let invalid_json_group = Cell::new(false);
    let mut invalid_tool_json = false;
    for (index, (item, raw)) in items.iter().zip(input).enumerate() {
        if expired() {
            return Vec::new();
        }
        if !is_responses_tool_output(item) {
            if (eligible_group || invalid_json_group.get())
                && links.complete(&group_counts, || !eligible_group && expired())
            {
                if eligible_group {
                    selected.append(&mut group);
                }
                invalid_tool_json |= invalid_json_group.get();
            }
            invalid_json_group.set(false);
            group.clear();
            group_counts.clear();
            eligible_group = true;
            if links.record_non_output(item).is_none() {
                return Vec::new();
            }
            continue;
        }
        eligible_group &= index >= frozen;
        let Some(link) = links.link_output(item) else {
            return Vec::new();
        };
        let (tool, mcp, arguments) = if let Some((batch, call)) = link {
            *group_counts.entry(batch).or_default() += 1;
            if call["type"] == "custom_tool_call" {
                eligible_group &= call["input"].is_string();
                (call["name"].as_str(), false, &call["input"])
            } else {
                let mcp = call["namespace"]
                    .as_str()
                    .and_then(|ns| ns.strip_prefix("mcp__"))
                    .is_some_and(|server| !server.is_empty());
                (call["name"].as_str(), mcp, &call["arguments"])
            }
        } else if server_context {
            // A continuation can omit its initiating call. Do not infer its tool from caller text.
            eligible_group &= !protect_unresolved;
            eligible_group &= !compression.protect_reads || compression.pruning.is_none();
            (item["name"].as_str(), false, &Value::Null)
        } else {
            return Vec::new();
        };
        eligible_group &= !selection.excludes_tool(tool);
        eligible_group &= !protects_file_read(tool, arguments, compression, expired);
        if eligible_group {
            let diagnostic =
                (link.is_some() && selection.invalid_tool_json.is_some() && !invalid_tool_json)
                    .then_some(&invalid_json_group);
            let exec = link.is_some_and(|(_, call)| {
                call["type"] == "function_call"
                    && call["namespace"].is_null()
                    && tool == Some("exec_command")
                    && call.get("status").is_none_or(|status| status == "completed")
                    && arguments.as_str().is_some_and(|args| {
                        matches!(parse_unambiguous_json_checked(args.as_bytes(), expired),
                            Ok(Some(Value::Object(fields)))
                            if fields.get("cmd").and_then(Value::as_str).is_some_and(|cmd| !cmd.trim().is_empty()))
                    })
            });
            // Codex emits a separate timing block before the actual functions.exec output.
            let timing = link.is_some_and(|(_, call)| {
                call["type"] == "custom_tool_call"
                    && call.get("namespace").is_none_or(|ns| ns == "functions")
                    && tool == Some("exec")
                    && call["status"] == "completed"
                    && arguments.as_str().is_some_and(|s| !s.trim().is_empty())
                    && item["output"][0]["type"] == "input_text"
                    && item["output"][0]["text"]
                        .as_str()
                        .is_some_and(completed_timing)
            });
            let units = response_item_units(
                item,
                &raw,
                (index, tool, mcp, exec, timing),
                selection,
                guard_numbers,
                diagnostic,
            );
            if let Some(mut units) = units
                && !units.iter().any(|unit| {
                    // A continuation's output name cannot prove its initiating tool.
                    unit.excluded_by_hook(compression)
                        || super::pack_protects(compression, link.and(tool), unit.kind())
                })
            {
                if compression.sdk_inspect_units && link.is_none() {
                    for unit in &mut units {
                        unit.tool = None;
                    }
                }
                group.append(&mut units);
            } else {
                eligible_group = false;
            }
        }
    }
    if (eligible_group || invalid_json_group.get())
        && links.complete(&group_counts, || !eligible_group && expired())
    {
        if eligible_group {
            selected.append(&mut group);
        }
        invalid_tool_json |= invalid_json_group.get();
    }
    if invalid_tool_json && let Some(seen) = selection.invalid_tool_json {
        seen.set(true);
    }
    selected
}

pub(super) fn linked_opaque_responses_parts(
    payload: &[u8],
    claims: &BTreeMap<usize, OpaqueTextSlots>,
    expired: &dyn Fn() -> bool,
) -> bool {
    let Ok(Some(wire)) = parse_unambiguous_json_checked(payload, expired) else {
        return false;
    };
    let Some(items) = wire["input"].as_array() else {
        return false;
    };
    let server_context = responses_server_context(&wire);
    let mut links = ResponsesLinks::default();
    let mut counts = HashMap::new();
    let mut group_valid = true;
    let mut claimed_run = false;
    let mut pending = claims.iter().peekable();
    for (index, item) in items.iter().enumerate() {
        if expired() {
            return false;
        }
        let slots = pending
            .next_if(|(target, _)| **target == index)
            .map(|(_, slots)| slots);
        if !is_responses_tool_output(item) {
            if slots.is_some()
                || (claimed_run && (!group_valid || !links.complete(&counts, expired)))
            {
                return false;
            }
            claimed_run = false;
            group_valid = true;
            counts.clear();
            if links.record_non_output(item).is_none() {
                return false;
            }
            continue;
        }
        if let Some(slots) = slots {
            if !opaque_text_slots(item.get("output"), slots, "input_text") {
                return false;
            }
            claimed_run = true;
        }
        match links.link_output(item) {
            Some(Some((batch, call))) => {
                *counts.entry(batch).or_default() += 1;
                group_valid &= (item["status"].is_null() || item["status"] == "completed")
                    && (item["output"].is_string()
                        || item["output"].is_array()
                        || matches!(slots, Some(OpaqueTextSlots::Single(None))))
                    && (call["type"] != "custom_tool_call" || call["input"].is_string());
            }
            Some(None) if server_context => group_valid = false,
            _ => return false,
        }
    }
    !claims.is_empty()
        && pending.peek().is_none()
        && (!claimed_run || (group_valid && links.complete(&counts, expired)))
        && !expired()
}

fn response_item_units<'a>(
    item: &'a Value,
    raw: &RawResponseItem<'a>,
    (index, tool, mcp, exec, timing): (usize, Option<&'a str>, bool, bool, bool),
    selection: &Selection<'_>,
    guard_numbers: bool,
    invalid_tool_json: Option<&Cell<bool>>,
) -> Option<Vec<Eligible<'a>>> {
    let Selection {
        observation: policy,
        skip,
        expired,
        allow_tool_prose,
        allow_tool_logs,
        allow_tool_diffs,
        ..
    } = *selection;
    if !item["status"].is_null() && item["status"] != "completed" {
        return None;
    }
    let output = &item["output"];
    let wire = raw.output?;
    let parts = if output.is_array() {
        RawBlock::read_array(wire, expired)?
    } else {
        Vec::new()
    };
    let units = result_text_parts(output, "input_text")
        .skip(usize::from(timing))
        .map(|(part, content)| {
            let content = content?;
            let mcp_body = codex_mcp_body(content);
            let framed = mcp
                && tool.is_some_and(|tool| !tool.is_empty())
                && part.is_none()
                && content.len() >= policy.min_content_tokens
                && mcp_body.is_some_and(|body| {
                    codex_mcp_can_shrink(
                        body,
                        super::lossless_mixed(selection.compression),
                        expired,
                    ) || (guard_numbers
                        && tokenfold_core::transforms::json::has_out_of_range_integer(
                            body.as_bytes(),
                            expired,
                        ) == Some(true))
                });
            // A rejected MCP frame must not re-enter through mixed-text selection.
            if (!framed && mcp_body.is_some()) || expired() || skip(content) {
                return None;
            }
            let command_json = exec
                && part.is_none()
                && codex_exec_body(content).is_some_and(|body| is_eligible(body, policy, expired));
            // Do not let the mixed-text fallback rewrite failed or running command frames.
            if tool == Some("exec_command")
                && (content.starts_with("Chunk ID: ") || content.starts_with("Wall time: "))
                && (!exec || codex_exec_body(content).is_none())
            {
                return None;
            }
            let format = if framed || command_json {
                InputFormat::Json
            } else {
                tool_result_format(
                    content,
                    policy,
                    expired,
                    guard_numbers,
                    allow_tool_prose,
                    allow_tool_logs,
                    allow_tool_diffs,
                    selection.compression,
                    invalid_tool_json,
                )?
            };
            // Already compact discovery results cannot shrink; leave their whole batch inline.
            if timing
                && format == InputFormat::Json
                && selection.compression.proxy_tool_folds()
                && selection.compression.representation
                    == Some(tokenfold_core::Representation::Json)
                && !guard_numbers
                && json_matches_minified_checked(content.as_bytes(), content.as_bytes(), expired)
            {
                return None;
            }
            let wire = match part {
                Some(index) => parts.get(index)?.text?,
                None => wire,
            };
            Some(Eligible {
                wire,
                content,
                object: false,
                format,
                chat_part_of: None,
                path: match part {
                    Some(part) => format!("/input/{index}/output/{part}/text"),
                    None => format!("/input/{index}/output"),
                },
                role: "tool",
                tool,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!units.is_empty()).then_some(units)
}

fn completed_timing(text: &str) -> bool {
    text.strip_prefix("Script completed\nWall time ")
        .and_then(|s| s.strip_suffix(" seconds\nOutput:\n"))
        .and_then(|s| s.split_once('.'))
        .is_some_and(|(seconds, tenth)| {
            (1..=10).contains(&seconds.len())
                && seconds.bytes().all(|b| b.is_ascii_digit())
                && tenth.len() == 1
                && tenth.as_bytes()[0].is_ascii_digit()
        })
}

fn after_wall_time(content: &str) -> Option<&str> {
    let content = content.strip_prefix("Wall time: ")?;
    let line_end = content.as_bytes()[..content.len().min(32)]
        .iter()
        .position(|&byte| byte == b'\n')?;
    let (header, rest) = content.split_at(line_end);
    let (seconds, fraction) = header.strip_suffix(" seconds")?.split_once('.')?;
    if seconds.is_empty()
        || !seconds.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() != 4
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(rest)
}

pub(super) fn codex_exec_body(content: &str) -> Option<&str> {
    let content = if let Some(chunk) = content.strip_prefix("Chunk ID: ") {
        let id = chunk.get(..6)?;
        if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        chunk[6..].strip_prefix('\n')?
    } else {
        content
    };
    let rest = after_wall_time(content)?.strip_prefix("\nProcess exited with code 0\n")?;
    let rest = if let Some(count) = rest.strip_prefix("Original token count: ") {
        let end = count.as_bytes().iter().take(21).position(|&b| b == b'\n')?;
        if end == 0 || !count.as_bytes()[..end].iter().all(u8::is_ascii_digit) {
            return None;
        }
        &count[end + 1..]
    } else {
        rest
    };
    let body = rest.strip_prefix("Output:\n")?;
    Some(
        body.strip_suffix("\r\n")
            .or_else(|| body.strip_suffix('\n'))
            .unwrap_or(body),
    )
}

pub(super) fn codex_mcp_body(content: &str) -> Option<&str> {
    after_wall_time(content)?
        .strip_prefix("\nOutput:\n")
        .filter(|body| body.starts_with('['))
}

fn codex_mcp_can_shrink(body: &str, fold: bool, expired: &dyn Fn() -> bool) -> bool {
    let Ok(Some(Value::Array(blocks))) = parse_unambiguous_json_checked(body.as_bytes(), expired)
    else {
        return false;
    };
    let mut shrinkable = false;
    for block in &blocks {
        if expired() || !block.is_object() {
            return false;
        }
        if block["type"] != "text" {
            continue;
        }
        let Some(text) = block["text"].as_str() else {
            return false;
        };
        if tokenfold_core::retrieval_store::contains_inline_marker_checked(text.as_bytes(), expired)
            != Some(false)
        {
            return false;
        }
        if !shrinkable && is_mcp_json(text, expired) {
            shrinkable =
                fold || !json_matches_minified_checked(text.as_bytes(), text.as_bytes(), expired);
        }
    }
    shrinkable && !expired()
}

fn is_mcp_json(text: &str, expired: &dyn Fn() -> bool) -> bool {
    is_eligible(
        text,
        &ObservationPolicy {
            enabled: true,
            min_content_tokens: 0,
        },
        expired,
    )
}

pub(super) fn compress_codex_mcp(
    original_wire: &str,
    content: &str,
    body: &str,
    policy: &tokenfold_core::CompressionPolicy,
    start: std::time::Instant,
    estimator: &dyn tokenfold_core::token_estimator::TokenEstimator,
    expired: &dyn Fn() -> bool,
) -> Result<Option<Vec<u8>>, String> {
    use super::{compress_result, proves_text_replacement};

    let Ok(Some(Value::Array(blocks))) = parse_unambiguous_json_checked(body.as_bytes(), expired)
    else {
        return if expired() {
            Err("deadline".into())
        } else {
            Ok(None)
        };
    };
    let Some(wire) = RawBlock::read_array(body, expired) else {
        return if expired() {
            Err("deadline".into())
        } else {
            Ok(None)
        };
    };
    let proof_clock = policy.deadline_ms.map(|_| expired);
    let mut edits = Vec::new();
    for (block, raw) in blocks.iter().zip(wire) {
        if expired() {
            return Err("deadline".into());
        }
        if block["type"] != "text" {
            continue;
        }
        let (Some(text), Some(span)) = (block["text"].as_str(), raw.text) else {
            return Ok(None);
        };
        if !is_mcp_json(text, expired) {
            continue;
        }
        if policy
            .original_rewrite_guard(text.as_bytes(), expired)
            .is_some()
        {
            return if expired() {
                Err("deadline".into())
            } else {
                Ok(None)
            };
        }
        let Some(replacement) = compress_result(text, InputFormat::Json, policy, start, estimator)?
        else {
            continue;
        };
        if !proves_text_replacement(
            text,
            &replacement,
            InputFormat::Json,
            policy.representation,
            proof_clock,
        ) {
            return if expired() {
                Err("deadline".into())
            } else {
                Ok(None)
            };
        }
        let offset = span.as_ptr() as usize - content.as_ptr() as usize;
        let nested =
            serde_json::to_string(&replacement).map_err(|_| "MCP text could not be serialized")?;
        edits.push((offset..offset + span.len(), nested));
    }
    if expired() {
        return Err("deadline".into());
    }
    if edits.is_empty() {
        return Ok(None);
    }
    wire::splice_string(original_wire, &edits, expired)
        .map(Some)
        .ok_or_else(|| {
            if expired() {
                "deadline".into()
            } else {
                "could not prove MCP text wire spans".into()
            }
        })
}

pub(super) fn responses_result_contents(baseline: &Value) -> Vec<String> {
    baseline["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| is_responses_tool_output(item))
        .flat_map(|item| result_text_parts(&item["output"], "input_text"))
        .filter_map(|(_, text)| text.map(str::to_owned))
        .collect()
}

fn responses_message(item: &Value) -> bool {
    (item.get("type").is_none() || item["type"] == "message")
        && (item["status"].is_null() || item["status"] == "completed")
}

pub(super) fn responses_role_units<'a>(
    baseline: &'a Value,
    payload: &'a str,
    selection: &Selection<'_>,
    units: &mut Vec<Eligible<'a>>,
) {
    let Some(raw) = RawResponses::read(payload, selection.expired) else {
        return;
    };
    let roles = selection.compression.role_policy;
    if roles.compress_system && roles.frozen_prefix_messages == 0 {
        units.extend(selection.text(
            &baseline["instructions"],
            raw.instructions,
            "system",
            || "/instructions".into(),
        ));
    }
    let Some(items) = baseline["input"].as_array() else {
        if roles.frozen_prefix_messages == 0 && selection.user_allowed(0, Some(0)) {
            units.extend(selection.text(&baseline["input"], raw.input, "user", || "/input".into()));
        }
        return;
    };
    let Some(input) = raw
        .input
        .and_then(|input| RawResponseItem::read_array(input, selection.expired))
    else {
        return;
    };
    let latest = items.iter().rposition(|item| {
        responses_message(item)
            && item["role"] == "user"
            && result_text_parts(&item["content"], "input_text").any(|(_, text)| text.is_some())
    });
    for (index, (item, wire)) in items.iter().zip(input).enumerate() {
        if (selection.expired)() {
            return;
        }
        if index < roles.frozen_prefix_messages || !responses_message(item) {
            continue;
        }
        let role = match item["role"].as_str() {
            Some("user") if selection.user_allowed(index, latest) => "user",
            Some(role @ ("system" | "developer")) if roles.compress_system => role,
            _ => continue,
        };
        selection.content(
            &item["content"],
            wire.content,
            "input_text",
            role,
            &format!("/input/{index}/content"),
            units,
        );
    }
}

pub(super) struct RawGemini<'a> {
    pub(super) contents_wire: &'a str,
    pub(super) contents: Vec<RawGeminiTurn<'a>>,
    system_instruction: Option<RawGeminiTurn<'a>>,
}

impl<'a> RawGemini<'a> {
    pub(super) fn read(input: &'a str, expired: &dyn Fn() -> bool) -> Option<Self> {
        let [contents, camel_system, snake_system] = wire::object(
            input,
            ["contents", "systemInstruction", "system_instruction"],
            expired,
        )?;
        if camel_system.is_some() && snake_system.is_some() {
            return None;
        }
        let system = camel_system.or(snake_system);
        let contents_wire = contents?;
        let contents = wire::array(contents_wire, expired, |turn| {
            RawGeminiTurn::read(turn, expired)
        })?;
        let system_instruction = match system {
            Some(turn) => Some(RawGeminiTurn::read(turn, expired)?),
            None => None,
        };
        Some(Self {
            contents_wire,
            contents,
            system_instruction,
        })
    }
}

pub(super) struct RawGeminiTurn<'a> {
    pub(super) wire: &'a str,
    pub(super) parts: Vec<RawGeminiPart<'a>>,
}

impl<'a> RawGeminiTurn<'a> {
    fn read(input: &'a str, expired: &dyn Fn() -> bool) -> Option<Self> {
        let [_, parts] = wire::object(input, ["role", "parts"], expired)?;
        let parts = wire::array(parts?, expired, |part| {
            let [call, result, text, signature, snake_signature, thought] = wire::object(
                part,
                [
                    "functionCall",
                    "functionResponse",
                    "text",
                    "thoughtSignature",
                    "thought_signature",
                    "thought",
                ],
                expired,
            )?;
            if let Some(call) = call {
                wire::object(call, ["name", "id", "response"], expired)?;
            }
            let response = match result {
                Some(result) => wire::object(result, ["name", "id", "response"], expired)?[2],
                None => None,
            };
            Some(RawGeminiPart {
                response,
                text,
                protected: (signature.is_some()
                    || snake_signature.is_some()
                    || thought == Some("true"))
                .then_some(part),
            })
        })?;
        Some(Self { wire: input, parts })
    }
}

pub(super) struct RawGeminiPart<'a> {
    pub(super) response: Option<&'a str>,
    text: Option<&'a str>,
    pub(super) protected: Option<&'a str>,
}

pub(super) fn gemini_protected_parts(body: &[u8]) -> Option<Vec<(usize, usize, &str)>> {
    // A last-wins parse could hide an escaped secret in a duplicate key inside a thought part.
    let document = tokenfold_core::safety::parse_unambiguous_json(body).ok()?;
    if document.get("systemInstruction").is_some() && document.get("system_instruction").is_some() {
        return None;
    }
    let raw = RawGemini::read(std::str::from_utf8(body).ok()?, &|| false)?;
    Some(
        raw.contents
            .iter()
            .chain(raw.system_instruction.iter())
            .enumerate()
            .flat_map(|(turn, entry)| {
                entry
                    .parts
                    .iter()
                    .enumerate()
                    .filter_map(move |(index, part)| Some((turn, index, part.protected?)))
            })
            .collect(),
    )
}

fn function_key(function: &Value) -> Option<(Option<&str>, &str)> {
    let name = function["name"].as_str().filter(|name| !name.is_empty())?;
    let id = match function.get("id") {
        Some(id) => Some(id.as_str().filter(|id| !id.is_empty())?),
        None => None,
    };
    Some((id, name))
}

fn exclusive_function_part(part: &Value, expected: &str) -> bool {
    const DATA_FIELDS: &[&str] = &[
        "text",
        "inlineData",
        "fileData",
        "functionCall",
        "functionResponse",
        "executableCode",
        "codeExecutionResult",
        "inline_data",
        "file_data",
        "function_call",
        "function_response",
        "executable_code",
        "code_execution_result",
    ];
    let mut data = DATA_FIELDS.iter().filter(|&&key| part.get(key).is_some());
    data.next() == Some(&expected) && data.next().is_none()
}

pub(super) fn gemini_units<'a>(
    baseline: &'a Value,
    payload: &'a str,
    selection: &Selection<'_>,
    strict_sdk: bool,
) -> Vec<Eligible<'a>> {
    let frozen = selection.compression.role_policy.frozen_prefix_messages;
    if baseline["contents"]
        .as_array()
        .is_some_and(|turns| turns.len() <= frozen)
    {
        return Vec::new();
    }
    gemini_latest_exchange(
        baseline,
        payload,
        selection.observation,
        selection.skip,
        selection.expired,
        strict_sdk,
    )
    .filter(|units| {
        !units
            .iter()
            .any(|unit| selection.excludes_tool(unit.tool) || unit.protected(selection.compression))
    })
    .unwrap_or_default()
}

fn ambiguous_sdk_gemini_part(part: &Value, unexpected_function: &str) -> bool {
    part.get(unexpected_function).is_some()
        || part.get("function_call").is_some()
        || part.get("function_response").is_some()
        || part
            .get("thought")
            .is_some_and(|thought| !thought.is_boolean())
}

fn gemini_latest_exchange<'a>(
    baseline: &'a Value,
    payload: &'a str,
    policy: &ObservationPolicy,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
    strict_sdk: bool,
) -> Option<Vec<Eligible<'a>>> {
    // Only the newest matched exchange may change. Earlier turns may be cached.
    let contents = baseline["contents"].as_array()?;
    let [.., model, user] = contents.as_slice() else {
        return None;
    };
    if model["role"] != "model" || user["role"] != "user" {
        return None;
    }
    let raw = RawGemini::read(payload, expired)?;
    let mut calls = HashSet::new();
    let mut ids = HashSet::new();
    for part in model["parts"].as_array()? {
        if strict_sdk && ambiguous_sdk_gemini_part(part, "functionResponse") {
            return None;
        }
        if let Some(function) = part.get("functionCall") {
            if !exclusive_function_part(part, "functionCall") {
                return None;
            }
            let key = function_key(function)?;
            if expired() || key.0.is_some_and(|id| !ids.insert(id)) || !calls.insert(key) {
                return None;
            }
        }
    }
    let mut units = Vec::new();
    for (index, (part, raw)) in user["parts"]
        .as_array()?
        .iter()
        .zip(&raw.contents.last()?.parts)
        .enumerate()
    {
        if strict_sdk && ambiguous_sdk_gemini_part(part, "functionCall") {
            return None;
        }
        if let Some(function) = part.get("functionResponse") {
            if expired()
                || !exclusive_function_part(part, "functionResponse")
                || raw.protected.is_some()
                || !calls.remove(&function_key(function)?)
            {
                return None;
            }
            let wire = raw.response?;
            if wire.len() < policy.min_content_tokens
                || skip(wire)
                || !matches!(
                    tokenfold_core::safety::parse_unambiguous_json_checked(
                        wire.as_bytes(),
                        expired
                    ),
                    Ok(Some(Value::Object(_)))
                )
            {
                return None;
            }
            units.push(Eligible {
                wire,
                content: wire,
                object: true,
                format: InputFormat::Json,
                chat_part_of: None,
                path: format!(
                    "/contents/{}/parts/{index}/functionResponse/response",
                    contents.len() - 1
                ),
                role: "tool",
                tool: function["name"].as_str(),
            });
        }
    }
    calls.is_empty().then_some(units)
}

pub(super) fn gemini_result_contents(body: &[u8], expired: &dyn Fn() -> bool) -> Vec<String> {
    let Ok(Some(baseline)) = tokenfold_core::transforms::json::parse_json_checked(body, expired)
    else {
        return Vec::new();
    };
    let Ok(body) = std::str::from_utf8(body) else {
        return Vec::new();
    };
    gemini_latest_exchange(
        &baseline,
        body,
        &ObservationPolicy::default(),
        &|_| false,
        expired,
        false,
    )
    .unwrap_or_default()
    .into_iter()
    .map(|unit| unit.wire.to_owned())
    .collect()
}

fn gemini_role_text(part: &Value) -> bool {
    exclusive_function_part(part, "text")
        && part["text"].is_string()
        && !part
            .get("thought")
            .is_some_and(|value| value.as_bool() != Some(false))
        && part.get("thoughtSignature").is_none()
        && part.get("thought_signature").is_none()
}

pub(super) fn gemini_role_units<'a>(
    baseline: &'a Value,
    payload: &'a str,
    selection: &Selection<'_>,
    units: &mut Vec<Eligible<'a>>,
) {
    let Some(turns) = baseline["contents"].as_array() else {
        return;
    };
    let Some(raw) = RawGemini::read(payload, selection.expired) else {
        return;
    };
    let role_texts = |turn: &'a Value,
                      raw: RawGeminiTurn<'a>,
                      role,
                      path: &str,
                      units: &mut Vec<Eligible<'a>>| {
        let Some(parts) = turn["parts"].as_array() else {
            return;
        };
        if parts.iter().any(|part| {
            part.get("text")
                .is_some_and(|text| !text.is_string() || !exclusive_function_part(part, "text"))
        }) {
            return;
        }
        for (index, (part, wire)) in parts.iter().zip(raw.parts).enumerate() {
            if (selection.expired)() {
                return;
            }
            if gemini_role_text(part) {
                units.extend(selection.text(&part["text"], wire.text, role, || {
                    format!("{path}/parts/{index}/text")
                }));
            }
        }
    };
    if selection.compression.role_policy.compress_system
        && selection.compression.role_policy.frozen_prefix_messages == 0
        && let Some(system) = raw.system_instruction
    {
        role_texts(
            &baseline["systemInstruction"],
            system,
            "system",
            "/systemInstruction",
            units,
        );
    }
    let is_user = |turn: &Value| turn["role"] == "user" || turn.get("role").is_none();
    let latest = turns.iter().rposition(|turn| {
        is_user(turn)
            && turn["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .any(gemini_role_text)
    });
    for (index, (turn, wire)) in turns.iter().zip(raw.contents).enumerate() {
        if (selection.expired)() {
            return;
        }
        if index >= selection.compression.role_policy.frozen_prefix_messages
            && is_user(turn)
            && selection.user_allowed(index, latest)
        {
            role_texts(turn, wire, "user", &format!("/contents/{index}"), units);
        }
    }
}
