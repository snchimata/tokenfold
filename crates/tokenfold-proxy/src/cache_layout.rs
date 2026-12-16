//! Report-only Claude Messages cache diagnostics. Never infer a target in an opaque block.

use serde_json::Value;
use tokenfold_core::cache_drift::system_has_iso_date;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ttl {
    Short,
    Long,
}

fn marker(block: &Value) -> Option<&Value> {
    block.get("cache_control").filter(|value| !value.is_null())
}

fn ttl(marker: &Value) -> Result<Ttl, &'static str> {
    if marker["type"].as_str() != Some("ephemeral") {
        return Err("invalid_marker");
    }
    match marker.get("ttl").map(Value::as_str) {
        None | Some(Some("5m")) => Ok(Ttl::Short),
        Some(Some("1h")) => Ok(Ttl::Long),
        _ => Err("invalid_marker"),
    }
}

#[derive(Default)]
enum Last {
    #[default]
    Unknown,
    Unmarked,
    Marked(Ttl),
}

#[derive(Default)]
struct Layout {
    explicit: usize,
    seen_short: bool,
    batch_short: bool,
    last: Last,
}

impl Layout {
    fn finish_batch(&mut self) {
        self.seen_short |= std::mem::take(&mut self.batch_short);
    }

    fn block(&mut self, block: &Value, tool: bool) -> Result<(), &'static str> {
        let marker = marker(block);
        let kind = block["type"].as_str();
        let forbidden = matches!(kind, Some("thinking" | "redacted_thinking"))
            || (kind == Some("text") && block["text"].as_str() == Some(""));
        if !tool && forbidden {
            return if marker.is_some() {
                Err("unsupported_placement")
            } else {
                Ok(())
            };
        }
        let possible_batch = !tool && matches!(kind, Some("tool_use" | "tool_result"));
        if !possible_batch {
            self.finish_batch();
        }
        let known = if tool {
            block["name"].as_str().is_some_and(|name| !name.is_empty())
        } else {
            match kind {
                Some("text") => block["text"].is_string(),
                Some("image" | "document") => true,
                // A toolset may place any member's explicit marker at the batch end.
                _ => false,
            }
        };
        self.last = if known { Last::Unmarked } else { Last::Unknown };
        if let Some(marker) = marker {
            let duration = ttl(marker)?;
            self.explicit += 1;
            if self.explicit > 4 {
                return Err("too_many_breakpoints");
            }
            if self.seen_short && duration == Ttl::Long {
                return Err("ttl_order");
            }
            if possible_batch {
                self.batch_short |= duration == Ttl::Short;
            } else {
                self.seen_short |= duration == Ttl::Short;
            }
            if known {
                self.last = Last::Marked(duration);
            }
        }
        Ok(())
    }
}

pub(crate) fn diagnostic(
    request: &Value,
    expired: &dyn Fn() -> bool,
) -> Option<(&'static str, &'static str)> {
    warning(request, expired)
        .map(|reason| ("invalid Anthropic cache_control layout", reason))
        .or_else(|| {
            system_has_iso_date(&request["system"], expired)
                .then_some(("Anthropic cache prefix drift", "system_prompt_date"))
        })
}

/// Caller supplies unambiguous Messages JSON. Only authorize a known final text target.
pub(crate) fn advice(request: &Value, expired: &dyn Fn() -> bool) -> Option<&'static str> {
    if expired()
        || !matches!(
            request["model"].as_str()?,
            "claude-sonnet-4-6"
                | "claude-opus-4-6"
                | "claude-haiku-4-5"
                | "claude-haiku-4-5-20251001"
        )
    {
        return None;
    }
    // Even null or misplaced markers are caller-owned. Never add another breakpoint.
    if has_cache_control(request, expired)? {
        return Some("existing");
    }
    for (key, value) in request.as_object()? {
        let supported = match key.as_str() {
            "model" | "messages" | "max_tokens" | "system" | "tools" => true,
            "stream" => value.is_boolean(),
            "temperature" | "top_p" => value.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)),
            "top_k" => value.as_u64().is_some(),
            "stop_sequences" => value
                .as_array()?
                .iter()
                .all(|v| !expired() && v.is_string()),
            _ => false,
        };
        if !supported || expired() {
            return None;
        }
    }
    let messages = request["messages"].as_array()?;
    if request["max_tokens"].as_u64()? == 0
        || messages.first()?["role"] != "user"
        || messages.last()?["role"] != "user"
    {
        return None;
    }
    for message in messages {
        if expired()
            || message.as_object()?.len() != 2
            || !matches!(message["role"].as_str()?, "user" | "assistant")
        {
            return None;
        }
        text_bytes(&message["content"], expired)?;
    }
    if let Some(tools) = request.get("tools") {
        for tool in tools.as_array()? {
            if expired()
                || tool["name"].as_str()?.trim().is_empty()
                || tool["input_schema"]["type"] != "object"
                || tool
                    .as_object()?
                    .iter()
                    .any(|(key, value)| match key.as_str() {
                        "name" | "input_schema" => false,
                        "description" => !value.is_string(),
                        "type" => value != "custom",
                        _ => true,
                    })
            {
                return None;
            }
        }
    }
    if let Some(system) = request.get("system") {
        // The drift detector only checks complete blocks within this bound.
        if text_bytes(system, expired)? > 64 * 1024 {
            return None;
        }
        if system_has_iso_date(system, expired) {
            return (!expired()).then_some("drift");
        }
    }
    (!expired()).then_some("eligible")
}

fn text_bytes(value: &Value, expired: &dyn Fn() -> bool) -> Option<usize> {
    let length = |s: &str| (!s.trim().is_empty()).then_some(s.len());
    if let Some(text) = value.as_str() {
        return length(text);
    }
    let mut total = 0;
    for block in value.as_array()? {
        if expired() || block.as_object()?.len() != 2 || block["type"] != "text" {
            return None;
        }
        total += length(block["text"].as_str()?)?;
    }
    (total > 0).then_some(total)
}

fn has_cache_control(value: &Value, expired: &dyn Fn() -> bool) -> Option<bool> {
    if expired() {
        return None;
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "cache_control" || has_cache_control(child, expired)? {
                    return Some(true);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                if has_cache_control(child, expired)? {
                    return Some(true);
                }
            }
        }
        _ => {}
    }
    Some(false)
}

fn warning(request: &Value, expired: &dyn Fn() -> bool) -> Option<&'static str> {
    check(request, expired).err()
}

fn check(request: &Value, expired: &dyn Fn() -> bool) -> Result<(), &'static str> {
    if expired() {
        return Ok(());
    }
    let automatic = marker(request).map(ttl).transpose()?;
    let mut layout = Layout::default();
    // Provider prefix order is independent of JSON key insertion order.
    for (field, tool) in [("tools", true), ("system", false)] {
        match &request[field] {
            Value::Array(blocks) => {
                for block in blocks {
                    if expired() {
                        return Ok(());
                    }
                    layout.block(block, tool)?;
                }
            }
            Value::String(text) if !tool && !text.is_empty() => layout.last = Last::Unmarked,
            Value::Null | Value::String(_) => {}
            _ => layout.last = Last::Unknown,
        }
    }
    for message in request["messages"].as_array().into_iter().flatten() {
        if expired() {
            return Ok(());
        }
        if marker(message).is_some() {
            return Err("unsupported_placement");
        }
        layout.finish_batch();
        match &message["content"] {
            Value::String(text) if !text.is_empty() => layout.last = Last::Unmarked,
            Value::String(_) => {}
            Value::Array(blocks) => {
                for block in blocks {
                    if expired() {
                        return Ok(());
                    }
                    layout.block(block, false)?;
                    // A tool result's structured child blocks are not breakpoints.
                    if block["type"].as_str() == Some("tool_result") {
                        for child in block["content"].as_array().into_iter().flatten() {
                            if expired() {
                                return Ok(());
                            }
                            if marker(child).is_some() {
                                return Err("unsupported_placement");
                            }
                        }
                    }
                }
            }
            _ => layout.last = Last::Unknown,
        }
    }
    layout.finish_batch();
    if let Some(automatic) = automatic {
        match layout.last {
            Last::Unknown => {}
            Last::Marked(existing) if existing == automatic => {}
            Last::Marked(_) => return Err("automatic_ttl_conflict"),
            Last::Unmarked if layout.explicit == 4 => return Err("too_many_breakpoints"),
            Last::Unmarked if layout.seen_short && automatic == Ttl::Long => {
                return Err("ttl_order");
            }
            Last::Unmarked => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn cache_advice_requires_a_known_plain_user_tail_and_preserves_explicit_markers() {
        let mut request = json!({
            "model":"claude-sonnet-4-6","max_tokens":40, "stream":true,
            "tools":[{"name":"search","input_schema":{"type":"object"}}],
            "system":[{"type":"text","text":"instructions"}],
            "messages":[{"role":"user","content":"question one"},{"role":"assistant","content":"answer"},
                        {"role":"user","content":[{"type":"text","text":"question"}]}]
        });
        let advise = |v: &Value| advice(v, &|| false);
        assert_eq!(advise(&request), Some("eligible"));
        for (path, replacement) in [
            ("/model", json!("other")),
            ("/max_tokens", json!(0)),
            ("/messages/2/role", json!("assistant")),
            ("/messages/2/content", json!([])),
            ("/messages/2/content", json!(" ")),
            (
                "/messages/0/content",
                json!([{"type":"thinking","thinking":"thought"}]),
            ),
            ("/system", json!("x".repeat(65537))),
            ("/tools/0", json!({"type":"server_tool","name":"opaque"})),
        ] {
            let mut candidate = request.clone();
            *candidate.pointer_mut(path).unwrap() = replacement;
            assert_eq!(advise(&candidate), None, "{path}");
        }
        let polls = Cell::new(0);
        assert_eq!(
            advice(&request, &|| {
                polls.set(polls.get() + 1);
                polls.get() >= 5
            }),
            None
        );
        request["system"] = json!("Today: 2026-12-13.");
        assert_eq!(advise(&request), Some("drift"));
        for path in ["", "/tools/0", "/messages/2/content/0"] {
            let mut candidate = request.clone();
            candidate.pointer_mut(path).unwrap()["cache_control"] = Value::Null;
            assert_eq!(advise(&candidate), Some("existing"));
        }
    }

    #[test]
    fn system_date_diagnostic_requires_a_complete_bounded_iso_date() {
        const DRIFT: (&str, &str) = ("Anthropic cache prefix drift", "system_prompt_date");
        for text in [
            "Today: 2026-12-11.",
            "Préface (2024-02-29)",
            "今日：2026-12-11。",
        ] {
            assert_eq!(diagnostic(&json!({"system":text}), &|| false), Some(DRIFT));
        }
        for text in [
            "",
            "2026-12",
            "2026/12/11",
            "2026-2-03",
            "2026-13-11",
            "2025-02-29",
            "build2026-12-11x",
            "release-2026-12-11",
            "é2026-12-11",
            "2026-12-11年末",
            "2026-12-111",
        ] {
            assert_eq!(
                diagnostic(&json!({"system":text}), &|| false),
                None,
                "{text}"
            );
        }
        let at_limit = format!("{}2026-12-11", " ".repeat(64 * 1024 - 10));
        assert_eq!(
            diagnostic(&json!({"system":at_limit}), &|| false),
            Some(DRIFT)
        );
        assert_eq!(
            diagnostic(&json!({"system":format!("{at_limit}1")}), &|| false),
            None
        );
        assert_eq!(
            diagnostic(
                &json!({"system":[
                    {"type":"text","text":" ".repeat(64 * 1024)},
                    {"type":"text","text":"2026-12-11"}
                ]}),
                &|| false
            ),
            None
        );
        assert_eq!(diagnostic(&json!({"system":"2026-12-11"}), &|| true), None);
    }

    #[test]
    fn system_date_scan_stops_when_the_deadline_expires_inside_a_text_block() {
        let text = json!(format!("{}2026-12-11", " ".repeat(1024)));
        let polls = Cell::new(0);
        assert!(!system_has_iso_date(&text, &|| {
            polls.set(polls.get() + 1);
            polls.get() >= 3
        }));
        assert_eq!(polls.get(), 3);
    }

    #[test]
    fn explicit_and_automatic_breakpoints_share_four_slots() {
        let short = json!({"type":"ephemeral"});
        let mut request = json!({
            "messages":[{"role":"user","content":[
                {"type":"text","text":"one","cache_control":short},
                {"type":"text","text":"two","cache_control":short}
            ]}],
            "system":[{"type":"text","text":"system","cache_control":short}],
            "tools":[{"name":"a","cache_control":short}],
            "cache_control":short,
        });
        let content = |block| json!({"role":"user","content":[block]});
        let check = |request: &Value| warning(request, &|| false);
        assert_eq!(check(&request), None, "same final TTL is a no-op");
        let extra = |block| {
            let mut case = request.clone();
            case["messages"]
                .as_array_mut()
                .unwrap()
                .push(content(block));
            case
        };
        assert_eq!(
            check(&extra(
                json!({"type":"text","text":"three","cache_control":short})
            )),
            Some("too_many_breakpoints")
        );
        assert_eq!(
            check(&extra(
                json!({"type":"text","text":"three","cache_control":null})
            )),
            Some("too_many_breakpoints")
        );
        assert_eq!(check(&extra(json!({"type":"future_server_block"}))), None);
        assert_eq!(
            check(&extra(
                json!({"type":"tool_result","tool_use_id":"opaque","content":"result"})
            )),
            None,
            "an opaque batch tail need not use an extra automatic slot"
        );
        assert_eq!(
            check(&extra(json!({"type":"thinking","thinking":"opaque"}))),
            None,
            "automatic caching falls back past known ineligible blocks"
        );
        request["cache_control"]["ttl"] = json!("1h");
        assert_eq!(check(&request), Some("automatic_ttl_conflict"));
    }

    #[test]
    fn rejects_protected_and_child_locations_and_polls_the_deadline() {
        let short = json!({"type":"ephemeral"});
        let long = json!({"type":"ephemeral","ttl":"1h"});
        let block = |value| json!({"messages":[{"role":"assistant","content":[value]}]});
        for invalid in [
            block(json!({"type":"thinking","cache_control":short})),
            block(json!({"type":"text","text":"","cache_control":short})),
            block(
                json!({"type":"tool_result","content":[{"type":"text","text":"x","cache_control":short}]}),
            ),
            json!({"messages":[{"role":"user","content":"text","cache_control":short}]}),
        ] {
            assert_eq!(warning(&invalid, &|| false), Some("unsupported_placement"));
        }
        let automatically_out_of_order = json!({
            "messages":[{"role":"user","content":"hello"}],
            "tools":[{"name":"a","cache_control":short}],
            "cache_control":long,
        });
        assert_eq!(
            warning(&automatically_out_of_order, &|| false),
            Some("ttl_order")
        );
        let expired = Cell::new(0);
        assert_eq!(
            warning(&automatically_out_of_order, &|| {
                expired.set(expired.get() + 1);
                expired.get() > 1
            }),
            None
        );
    }
}
