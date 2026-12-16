//! Match only complete, unambiguous file snapshots already admitted by the provider selector.
use std::collections::{HashMap, HashSet};

use serde_json::Value;
use tokenfold_core::{
    retrieval_store::contains_inline_marker_checked,
    router::has_workflow_tags,
    safety::parse_unambiguous_json_checked,
    transforms::{json_prune::structural_failure_signal_checked, redaction::contains_secret},
};

use super::{AdapterFormat, Eligible, conversation_items, preceding_tool_calls, single_data_path};

pub(super) fn superseded(
    format: AdapterFormat,
    baseline: &Value,
    eligible: &[Eligible<'_>],
    expired: &dyn Fn() -> bool,
) -> HashSet<String> {
    let Some(items) = conversation_items(format, baseline).as_array() else {
        return HashSet::new();
    };
    let mut seen = HashSet::new();
    let mut latest = HashMap::new();
    let mut older = HashSet::new();
    // Eligible units are in wire order. Do not merge reads across tools or normalize paths.
    for unit in eligible {
        if expired() {
            return HashSet::new();
        }
        if unit.role != "tool" {
            continue;
        }
        let Some(tool @ ("read" | "read_file" | "read_text_file")) = unit.tool else {
            continue;
        };
        let Some((id, path)) = read(format, items, unit, expired) else {
            continue;
        };
        if !seen.insert(id) {
            return HashSet::new();
        }
        if let Some(previous) = latest.insert((tool, path), unit.path.as_str()) {
            older.insert(previous.to_owned());
        }
    }
    older
}

fn read<'a>(
    format: AdapterFormat,
    items: &'a [Value],
    unit: &Eligible<'_>,
    expired: &dyn Fn() -> bool,
) -> Option<(&'a str, String)> {
    let i = unit.path.split('/').nth(2)?.parse::<usize>().ok()?;
    let previous = i.checked_sub(1)?;
    let message = items.get(i)?;
    // The selector already verified each call/result ID and excluded frozen or protected units.
    let (id, args, result, content) = match format {
        AdapterFormat::OpenAiChat => {
            let [call] = preceding_tool_calls(items, i)? else {
                return None;
            };
            if call["type"] != "function" {
                return None;
            }
            (
                &call["id"],
                &call["function"]["arguments"],
                message,
                &message["content"],
            )
        }
        AdapterFormat::OpenAiResponses => {
            let call = &items[previous];
            if call["type"] != "function_call"
                || call["call_id"] != message["call_id"]
                || call.get("namespace").is_some()
                || call.get("status").is_some_and(|v| v != "completed")
                || previous
                    .checked_sub(1)
                    .is_some_and(|j| crate::responses_output_type_for_call(&items[j]).is_some())
                || items
                    .get(i + 1)
                    .is_some_and(crate::is_responses_tool_output)
            {
                return None;
            }
            (
                &call["call_id"],
                &call["arguments"],
                message,
                &message["output"],
            )
        }
        AdapterFormat::AnthropicMessages => {
            let [call] = items[previous]["content"].as_array()?.as_slice() else {
                return None;
            };
            let [result] = message["content"].as_array()?.as_slice() else {
                return None;
            };
            (&call["id"], &call["input"], result, &result["content"])
        }
        _ => return None,
    };
    if content.as_str()? != unit.content
        || result.get("status").is_some_and(|v| v != "completed")
        || unit.content.len() > tokenfold_core::sdk::MAX_RESTORE_BYTES
        || !complete(result, expired)
    {
        return None;
    }
    let parsed;
    let args = if format == AdapterFormat::AnthropicMessages {
        args
    } else {
        let encoded = args.as_str()?;
        if encoded.len() > 16 * 1024 {
            return None;
        }
        parsed = parse_unambiguous_json_checked(encoded.as_bytes(), expired).ok()??;
        &parsed
    };
    if !single_data_path(args) {
        return None;
    }
    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))?
        .as_str()?;
    if !(path.starts_with('/')
        || matches!(path.as_bytes(), [drive,b':',b'/' | b'\\',..] if drive.is_ascii_alphabetic()))
        || path.chars().any(char::is_control)
        || contains_secret(path.as_bytes())
    {
        return None;
    }

    // A text message alone could be an error or a truncated preview. Require a complete data value.
    let bytes = unit.content.as_bytes();
    let data = parse_unambiguous_json_checked(bytes, expired).ok()??;
    if !matches!(data, Value::Object(_) | Value::Array(_))
        || has_workflow_tags(bytes)
        || contains_inline_marker_checked(bytes, expired) != Some(false)
        || !complete(&data, expired)
    {
        return None;
    }
    Some((id.as_str()?, path.to_owned()))
}

fn complete(value: &Value, expired: &dyn Fn() -> bool) -> bool {
    if expired() {
        return false;
    }
    match value {
        Value::Object(fields) => {
            structural_failure_signal_checked(value, expired) == Some(false)
                && fields.iter().all(|(key, child)| {
                    if key.eq_ignore_ascii_case("status")
                        && child.as_str().is_some_and(|status| {
                            matches!(status, "incomplete" | "in_progress" | "cancelled")
                        })
                    {
                        return false;
                    }
                    ![
                        "truncated",
                        "is_truncated",
                        "isTruncated",
                        "partial",
                        "has_more",
                        "hasMore",
                        "incomplete",
                        "next_cursor",
                        "nextCursor",
                    ]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                        && !contains_secret(key.as_bytes())
                        && complete(child, expired)
                })
        }
        Value::Array(items) => items.iter().all(|item| complete(item, expired)),
        Value::String(text) => !contains_secret(text.as_bytes()),
        _ => true,
    }
}

#[test]
fn lifecycle_rejects_partial_or_failed_snapshots() {
    use serde_json::json;

    let data = json!({"rows":[{"status":"ok"}]});
    assert!(complete(&data, &|| false));
    assert!(!complete(&data, &|| true));
    for value in [
        json!({"rows":[{"status":"error"}]}),
        json!({"isTruncated":true}),
        json!({"status":"incomplete"}),
        json!({"error":"file not found"}),
    ] {
        assert!(!complete(&value, &|| false));
    }
}
