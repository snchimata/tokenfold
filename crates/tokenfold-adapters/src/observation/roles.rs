//! Explicit policy for instruction text in otherwise protected provider turns.

use super::{Eligible, ObservationPolicy, RawBlock, RawChat, is_eligible, result_text_parts};
use crate::AdapterFormat;
use serde_json::{Value, value::RawValue};
use tokenfold_core::router::{ContentKind, detect};
use tokenfold_core::{CompressionPolicy, InputFormat};

pub(super) struct Selection<'a> {
    pub compression: &'a CompressionPolicy,
    pub observation: &'a ObservationPolicy,
    pub skip: &'a dyn Fn(&str) -> bool,
    pub expired: &'a dyn Fn() -> bool,
}

impl Selection<'_> {
    pub(super) fn user_allowed(&self, index: usize, latest: Option<usize>) -> bool {
        self.compression.role_policy.compress_user_messages
            && (!self.compression.preserve_latest_user_message || latest != Some(index))
    }

    pub(super) fn text<'a>(
        &self,
        value: &'a Value,
        wire: Option<&'a RawValue>,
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
        let format = if is_eligible(content, self.observation) {
            InputFormat::Json
        } else if detect(content.as_bytes()) == ContentKind::BuildLog {
            InputFormat::CommandOutput
        } else {
            return None;
        };
        Some(Eligible {
            wire: wire?.get(),
            content,
            object: false,
            role_format: Some(format),
            path: path(),
            role,
            tool: None,
        })
    }

    pub(super) fn content<'a>(
        &self,
        value: &'a Value,
        raw: Option<&'a RawValue>,
        block_type: &str,
        role: &'a str,
        path: &str,
        units: &mut Vec<Eligible<'a>>,
    ) {
        if value.is_string() {
            units.extend(self.text(value, raw, role, || path.into()));
        } else if let Some(parts) = value.as_array()
            && let Some(raw) = raw
            && let Ok(blocks) = serde_json::from_str::<Vec<RawBlock<'a>>>(raw.get())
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
    payload: &'a [u8],
    selection: &Selection<'_>,
    units: &mut Vec<Eligible<'a>>,
) {
    let Some(messages) = baseline["messages"].as_array() else {
        return;
    };
    let Ok(raw) = serde_json::from_slice::<RawChat<'a>>(payload) else {
        return;
    };
    let roles = selection.compression.role_policy;
    if format == AdapterFormat::AnthropicMessages && roles.compress_system {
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
    for (index, (message, wire)) in messages.iter().zip(raw.messages).enumerate() {
        if (selection.expired)() {
            return;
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
