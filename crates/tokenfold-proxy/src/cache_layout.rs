//! Report-only Claude Messages cache diagnostics. Never infer a target in an opaque block.

use serde_json::Value;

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

fn system_has_iso_date(system: &Value, expired: &dyn Fn() -> bool) -> bool {
    const MAX_SYSTEM_TEXT_BYTES: usize = 64 * 1024;
    // Scan complete text blocks so a truncated token cannot look like a date.
    if let Some(text) = system.as_str() {
        return text.len() <= MAX_SYSTEM_TEXT_BYTES && has_iso_date(text, expired);
    }
    let mut remaining = MAX_SYSTEM_TEXT_BYTES;
    for block in system.as_array().into_iter().flatten() {
        if expired() {
            return false;
        }
        if block["type"] != "text" {
            continue;
        }
        if let Some(text) = block["text"].as_str() {
            let Some(budget) = remaining.checked_sub(text.len()) else {
                return false;
            };
            remaining = budget;
            if has_iso_date(text, expired) {
                return true;
            }
        }
    }
    false
}

fn has_iso_date(text: &str, expired: &dyn Fn() -> bool) -> bool {
    let bytes = text.as_bytes();
    let identifier_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let number = |digits: &[u8]| {
        digits.iter().try_fold(0_u16, |n, &b| {
            b.is_ascii_digit().then(|| n * 10 + u16::from(b - b'0'))
        })
    };
    for (start, date) in bytes.windows(10).enumerate() {
        if start.is_multiple_of(256) && expired() {
            return false;
        }
        if date[4] != b'-' || date[7] != b'-' {
            continue;
        }
        let (Some(year), Some(month), Some(day)) =
            (number(&date[..4]), number(&date[5..7]), number(&date[8..]))
        else {
            continue;
        };
        let last = match month {
            2 if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => continue,
        };
        if (1..=last).contains(&day)
            && !text
                .get(..start)
                .and_then(|prefix| prefix.chars().next_back())
                .is_some_and(identifier_char)
            && !text
                .get(start + 10..)
                .and_then(|suffix| suffix.chars().next())
                .is_some_and(identifier_char)
        {
            return !expired();
        }
    }
    false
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
        let text = format!("{}2026-12-11", " ".repeat(1024));
        let polls = Cell::new(0);
        assert!(!has_iso_date(&text, &|| {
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
