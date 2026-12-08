//! Explicit Responses and GenerateContent selectors. Selection is independent of proxy routing.

use super::{
    Eligible, ObservationPolicy, RawBlock, is_eligible, result_text_parts, roles::Selection,
};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::{HashMap, HashSet};
use tokenfold_core::safety::parse_unambiguous_json;

#[derive(Deserialize)]
struct RawResponses<'a> {
    #[serde(rename = "previous_response_id", borrow)]
    _previous_response_id: Option<&'a RawValue>,
    #[serde(rename = "conversation", borrow)]
    _conversation: Option<&'a RawValue>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    #[serde(borrow)]
    instructions: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct RawResponseItem<'a> {
    #[serde(rename = "type", borrow)]
    _kind: Option<&'a RawValue>,
    #[serde(rename = "call_id", borrow)]
    _call_id: Option<&'a RawValue>,
    #[serde(rename = "status", borrow)]
    _status: Option<&'a RawValue>,
    #[serde(rename = "role", borrow)]
    _role: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

fn is_output(item: &Value) -> bool {
    item["type"] == "function_call_output"
}

pub(super) fn responses_units<'a>(
    baseline: &'a Value,
    payload: &'a [u8],
    policy: &ObservationPolicy,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
) -> Vec<Eligible<'a>> {
    let Some(items) = baseline["input"].as_array() else {
        return Vec::new();
    };
    let Ok(raw) = serde_json::from_slice::<RawResponses<'a>>(payload) else {
        return Vec::new();
    };
    let Some(input) = raw
        .input
        .and_then(|input| serde_json::from_str::<Vec<RawResponseItem<'a>>>(input.get()).ok())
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
    let wire = raw.output?.get();
    let parts = if output.is_array() {
        serde_json::from_str::<Vec<RawBlock<'a>>>(wire).ok()?
    } else {
        Vec::new()
    };
    let units = result_text_parts(output, "input_text")
        .map(|(part, content)| {
            let content = content?;
            if expired() || skip(content) || !is_eligible(content, policy) {
                return None;
            }
            let wire = match part {
                Some(index) => parts.get(index)?.text?.get(),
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
    payload: &'a [u8],
    selection: &Selection<'_>,
    units: &mut Vec<Eligible<'a>>,
) {
    let Ok(raw) = serde_json::from_slice::<RawResponses<'a>>(payload) else {
        return;
    };
    let roles = selection.compression.role_policy;
    if roles.compress_system {
        units.extend(selection.text(
            &baseline["instructions"],
            raw.instructions,
            "system",
            || "/instructions".into(),
        ));
    }
    let Some(items) = baseline["input"].as_array() else {
        if selection.user_allowed(0, Some(0)) {
            units.extend(selection.text(&baseline["input"], raw.input, "user", || "/input".into()));
        }
        return;
    };
    let Some(input) = raw
        .input
        .and_then(|input| serde_json::from_str::<Vec<RawResponseItem<'a>>>(input.get()).ok())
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
        if !responses_message(item) {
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

#[derive(Deserialize)]
struct RawGemini<'a> {
    #[serde(borrow)]
    contents: Vec<RawGeminiTurn<'a>>,
    #[serde(rename = "systemInstruction", borrow)]
    system_instruction: Option<RawGeminiTurn<'a>>,
}

#[derive(Deserialize)]
struct RawGeminiTurn<'a> {
    #[serde(rename = "role", borrow)]
    _role: Option<&'a RawValue>,
    #[serde(borrow)]
    parts: Vec<RawGeminiPart<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGeminiPart<'a> {
    #[serde(rename = "functionCall", borrow)]
    _function_call: Option<RawGeminiFunction<'a>>,
    #[serde(borrow)]
    function_response: Option<RawGeminiFunction<'a>>,
    #[serde(borrow)]
    text: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct RawGeminiFunction<'a> {
    #[serde(rename = "name", borrow)]
    _name: Option<&'a RawValue>,
    #[serde(rename = "id", borrow)]
    _id: Option<&'a RawValue>,
    #[serde(borrow)]
    response: Option<&'a RawValue>,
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
    payload: &'a [u8],
    policy: &ObservationPolicy,
    skip: &dyn Fn(&str) -> bool,
    expired: &dyn Fn() -> bool,
) -> Vec<Eligible<'a>> {
    gemini_latest_exchange(baseline, payload, policy, skip, expired).unwrap_or_default()
}

fn gemini_latest_exchange<'a>(
    baseline: &'a Value,
    payload: &'a [u8],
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
    let raw = serde_json::from_slice::<RawGemini<'a>>(payload).ok()?;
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
            let wire = raw.function_response.as_ref()?.response?.get();
            if wire.len() < policy.min_content_tokens
                || skip(wire)
                || !matches!(
                    parse_unambiguous_json(wire.as_bytes()),
                    Ok(Value::Object(_))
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
    let Ok(baseline) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    gemini_units(
        &baseline,
        body,
        &ObservationPolicy::default(),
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
    payload: &'a [u8],
    selection: &Selection<'_>,
    units: &mut Vec<Eligible<'a>>,
) {
    let Some(turns) = baseline["contents"].as_array() else {
        return;
    };
    let Ok(raw) = serde_json::from_slice::<RawGemini<'a>>(payload) else {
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
        if is_user(turn) && selection.user_allowed(index, latest) {
            role_texts(turn, wire, "user", &format!("/contents/{index}"), units);
        }
    }
}
