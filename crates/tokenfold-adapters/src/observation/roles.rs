//! Explicit policy for instruction text in otherwise protected provider turns.

use super::{
    Eligible, ObservationPolicy, RawBlock, RawChat, is_eligible, is_excluded_tool,
    result_text_parts,
};
use crate::AdapterFormat;
use serde_json::Value;
use std::cell::Cell;
use tokenfold_core::router::{ContentKind, detect};
use tokenfold_core::{CompressionPolicy, InputFormat};

pub(super) struct Selection<'a> {
    pub compression: &'a CompressionPolicy,
    pub observation: &'a ObservationPolicy,
    pub skip: &'a dyn Fn(&str) -> bool,
    pub expired: &'a dyn Fn() -> bool,
    pub allow_tool_prose: bool,
    pub allow_tool_logs: bool,
    pub allow_tool_diffs: bool,
    pub invalid_tool_json: Option<&'a Cell<bool>>,
}

impl Selection<'_> {
    pub(super) fn excludes_tool(&self, name: Option<&str>) -> bool {
        is_excluded_tool(name, &self.compression.excluded_tools)
    }

    pub(super) fn user_allowed(&self, index: usize, latest: Option<usize>) -> bool {
        self.compression.role_policy.compress_user_messages
            && (!self.compression.preserve_latest_user_message || latest != Some(index))
    }

    pub(super) fn text<'a>(
        &self,
        value: &'a Value,
        wire: Option<&'a str>,
        role: &'a str,
        path: impl FnOnce() -> String,
    ) -> Option<Eligible<'a>> {
        let content = value.as_str()?;
        if content.is_empty()
            || content.len() < self.observation.min_content_tokens
            || (self.expired)()
            || (self.skip)(content)
        {
            return None;
        }
        let format = if is_eligible(content, self.observation, self.expired) {
            InputFormat::Json
        } else if !(self.expired)() && detect(content.as_bytes()) == ContentKind::BuildLog {
            InputFormat::CommandOutput
        } else {
            return None;
        };
        Some(Eligible {
            wire: wire?,
            content,
            object: false,
            format,
            chat_part_of: None,
            path: path(),
            role,
            tool: None,
        })
        .filter(|unit| !unit.excluded_by_hook(self.compression))
    }

    pub(super) fn content<'a>(
        &self,
        value: &'a Value,
        raw: Option<&'a str>,
        block_type: &str,
        role: &'a str,
        path: &str,
        units: &mut Vec<Eligible<'a>>,
    ) {
        if value.is_string() {
            units.extend(self.text(value, raw, role, || path.into()));
        } else if let Some(parts) = value.as_array()
            && let Some(raw) = raw
            && let Some(blocks) = RawBlock::read_array(raw, self.expired)
        {
            if parts
                .iter()
                .any(|part| part["type"] == block_type && !part["text"].is_string())
            {
                return;
            }
            for (index, (part, block)) in parts.iter().zip(blocks).enumerate() {
                if (self.expired)() {
                    break;
                }
                if part["type"] == block_type {
                    units.extend(self.text(&part["text"], block.text, role, || {
                        format!("{path}/{index}/text")
                    }));
                }
            }
        }
    }
}

pub(super) fn chat_roles<'a>(
    format: AdapterFormat,
    baseline: &'a Value,
    raw: &RawChat<'a>,
    selection: &Selection<'_>,
    units: &mut Vec<Eligible<'a>>,
) {
    let Some(messages) = baseline["messages"].as_array() else {
        return;
    };
    let roles = selection.compression.role_policy;
    if format == AdapterFormat::AnthropicMessages
        && roles.compress_system
        && roles.frozen_prefix_messages == 0
    {
        selection.content(
            &baseline["system"],
            raw.system,
            "text",
            "system",
            "/system",
            units,
        );
    }
    let latest = messages.iter().rposition(|message| {
        message["role"] == "user"
            && result_text_parts(&message["content"], "text").any(|(_, text)| text.is_some())
    });
    for (index, (message, wire)) in messages.iter().zip(&raw.messages).enumerate() {
        if (selection.expired)() {
            return;
        }
        if index < roles.frozen_prefix_messages {
            continue;
        }
        let role = match message["role"].as_str() {
            Some("user") if selection.user_allowed(index, latest) => "user",
            Some(role @ ("system" | "developer"))
                if format == AdapterFormat::OpenAiChat && roles.compress_system =>
            {
                role
            }
            _ => continue,
        };
        selection.content(
            &message["content"],
            wire.content,
            "text",
            role,
            &format!("/messages/{index}/content"),
            units,
        );
    }
}
