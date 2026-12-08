//! Explicit Responses and GenerateContent selectors. Selection is independent of proxy routing.

use super::{
    Eligible, ObservationPolicy, RawBlock, is_eligible, result_text_parts, roles::Selection, wire,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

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
            let [_, _, _, _, output, content] = wire::object(
                item,
                ["type", "call_id", "status", "role", "output", "content"],
                expired,
            )?;
            Some(Self { output, content })
        })
    }
}

fn is_output(item: &Value) -> bool {
    item["type"] == "function_call_output"
}

pub(super) fn responses_units<'a>(
    baseline: &'a Value,
    payload: &'a str,
    policy: &ObservationPolicy,
    frozen: usize,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
) -> Vec<Eligible<'a>> {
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
    let server_context = [
        baseline["previous_response_id"].as_str(),
        baseline["conversation"].as_str(),
        baseline["conversation"]["id"].as_str(),
    ]
    .into_iter()
    .flatten()
    .any(|id| !id.is_empty());
    let protect_unresolved = server_context && crate::tools::catalog_declares_retrieve(baseline);
    let mut calls = HashMap::new();
    let mut batch_sizes = Vec::<usize>::new();
    let mut in_call_batch = false;
    let mut answered = HashSet::new();
    let mut selected = Vec::new();
    let mut group = Vec::new();
    let mut group_counts = HashMap::<usize, usize>::new();
    let mut eligible_group = true;
    let complete = |counts: &HashMap<usize, usize>, sizes: &[usize]| {
        counts.iter().all(|(&batch, &count)| sizes[batch] == count)
    };
    for (index, (item, raw)) in items.iter().zip(input).enumerate() {
        if expired() {
            return Vec::new();
        }
        if !is_output(item) {
            if eligible_group && complete(&group_counts, &batch_sizes) {
                selected.append(&mut group);
            }
            group.clear();
            group_counts.clear();
            eligible_group = true;
            if item["type"] == "function_call" {
                if !in_call_batch {
                    batch_sizes.push(0);
                    in_call_batch = true;
                }
                let batch = batch_sizes.len() - 1;
                if !item["call_id"].as_str().is_some_and(|id| {
                    !id.is_empty()
                        && !answered.contains(id)
                        && calls.insert(id, (batch, item["name"].as_str())).is_none()
                }) {
                    return Vec::new();
                }
                batch_sizes[batch] += 1;
            } else {
                in_call_batch = false;
            }
            continue;
        }
        in_call_batch = false;
        eligible_group &= index >= frozen;
        let Some(id) = item["call_id"].as_str().filter(|id| !id.is_empty()) else {
            return Vec::new();
        };
        if !answered.insert(id) {
            return Vec::new();
        }
        let tool = if let Some(&(batch, name)) = calls.get(id) {
            *group_counts.entry(batch).or_default() += 1;
            name
        } else if server_context {
            // A continuation can omit its initiating call. Do not infer its tool from caller text.
            eligible_group &= !protect_unresolved;
            item["name"].as_str()
        } else {
            return Vec::new();
        };
        if eligible_group {
            let units = response_item_units(item, &raw, (index, tool), policy, skip, expired);
            if let Some(mut units) = units {
                group.append(&mut units);
            } else {
                eligible_group = false;
            }
        }
    }
    if eligible_group && complete(&group_counts, &batch_sizes) {
        selected.append(&mut group);
    }
    selected
}

fn response_item_units<'a>(
    item: &'a Value,
    raw: &RawResponseItem<'a>,
    (index, tool): (usize, Option<&'a str>),
    policy: &ObservationPolicy,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
) -> Option<Vec<Eligible<'a>>> {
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
        .map(|(part, content)| {
            let content = content?;
            if expired() || skip(content) || !is_eligible(content, policy, expired) {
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
                role_format: None,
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

pub(super) fn responses_result_contents(baseline: &Value) -> Vec<String> {
    baseline["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| is_output(item))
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

struct RawGemini<'a> {
    contents: Vec<RawGeminiTurn<'a>>,
    system_instruction: Option<RawGeminiTurn<'a>>,
}

impl<'a> RawGemini<'a> {
    fn read(input: &'a str, expired: &dyn Fn() -> bool) -> Option<Self> {
        let [contents, system] = wire::object(input, ["contents", "systemInstruction"], expired)?;
        let contents = wire::array(contents?, expired, |turn| {
            RawGeminiTurn::read(turn, expired)
        })?;
        let system_instruction = match system {
            Some(turn) => Some(RawGeminiTurn::read(turn, expired)?),
            None => None,
        };
        Some(Self {
            contents,
            system_instruction,
        })
    }
}

struct RawGeminiTurn<'a> {
    parts: Vec<RawGeminiPart<'a>>,
}

impl<'a> RawGeminiTurn<'a> {
    fn read(input: &'a str, expired: &dyn Fn() -> bool) -> Option<Self> {
        let [_, parts] = wire::object(input, ["role", "parts"], expired)?;
        let parts = wire::array(parts?, expired, |part| {
            let [call, result, text] =
                wire::object(part, ["functionCall", "functionResponse", "text"], expired)?;
            if let Some(call) = call {
                wire::object(call, ["name", "id", "response"], expired)?;
            }
            let response = match result {
                Some(result) => wire::object(result, ["name", "id", "response"], expired)?[2],
                None => None,
            };
            Some(RawGeminiPart { response, text })
        })?;
        Some(Self { parts })
    }
}

struct RawGeminiPart<'a> {
    response: Option<&'a str>,
    text: Option<&'a str>,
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
    policy: &ObservationPolicy,
    frozen: usize,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
) -> Vec<Eligible<'a>> {
    if baseline["contents"]
        .as_array()
        .is_some_and(|turns| turns.len() <= frozen)
    {
        return Vec::new();
    }
    gemini_latest_exchange(baseline, payload, policy, skip, expired).unwrap_or_default()
}

fn gemini_latest_exchange<'a>(
    baseline: &'a Value,
    payload: &'a str,
    policy: &ObservationPolicy,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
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
        if let Some(function) = part.get("functionResponse") {
            if expired()
                || !exclusive_function_part(part, "functionResponse")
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
                role_format: None,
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
    gemini_units(
        &baseline,
        body,
        &ObservationPolicy::default(),
        0,
        &|_| false,
        expired,
    )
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
