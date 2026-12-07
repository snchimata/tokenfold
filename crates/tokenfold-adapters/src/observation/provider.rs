//! Explicit Responses and GenerateContent selectors. Selection is independent of proxy routing.

use super::{Eligible, ObservationPolicy, RawBlock, is_eligible, result_text_parts};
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
    input: Vec<RawResponseItem<'a>>,
}

#[derive(Deserialize)]
struct RawResponseItem<'a> {
    #[serde(rename = "type", borrow)]
    _kind: Option<&'a RawValue>,
    #[serde(rename = "call_id", borrow)]
    _call_id: Option<&'a RawValue>,
    #[serde(rename = "status", borrow)]
    _status: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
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
    let server_context = [
        baseline["previous_response_id"].as_str(),
        baseline["conversation"].as_str(),
        baseline["conversation"]["id"].as_str(),
    ]
    .into_iter()
    .flatten()
    .any(|id| !id.is_empty());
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
    for (item, raw) in items.iter().zip(raw.input) {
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
                    !id.is_empty() && !answered.contains(id) && calls.insert(id, batch).is_none()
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
        if let Some(&batch) = calls.get(id) {
            *group_counts.entry(batch).or_default() += 1;
        } else if !server_context {
            return Vec::new();
        }
        if eligible_group {
            let units = response_item_units(item, &raw, policy, skip, expired);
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

#[derive(Deserialize)]
struct RawGemini<'a> {
    #[serde(borrow)]
    contents: Vec<RawGeminiTurn<'a>>,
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
    let [.., model, user] = baseline["contents"].as_array()?.as_slice() else {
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
    for (part, raw) in user["parts"]
        .as_array()?
        .iter()
        .zip(&raw.contents.last()?.parts)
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
