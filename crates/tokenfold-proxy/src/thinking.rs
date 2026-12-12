//! Protect the raw bytes of Anthropic assistant thinking blocks during local rewriting.
//! A client-supplied signature is not proof of origin and never bypasses redaction.

use serde::Deserialize;
use serde_json::value::RawValue;
use tokenfold_core::transforms::redaction::contains_secret;

pub(crate) const CONFLICT: (u16, &str) =
    (422, "cannot safely rewrite protected Anthropic thinking");

pub(crate) fn conflict(body: &[u8]) -> bool {
    blocks(body).map_or(true, |blocks| {
        blocks
            .iter()
            .any(|(_, _, raw)| contains_secret(raw.as_bytes()))
    })
}

pub(crate) fn has_protected_blocks(body: &[u8]) -> bool {
    blocks(body).map_or(true, |blocks| !blocks.is_empty())
}

pub(crate) fn local_redaction_conflict(body: &[u8]) -> bool {
    blocks(body).map_or(true, |blocks| {
        blocks
            .into_iter()
            .any(|(_, _, raw)| raw_contains_secret(raw))
    })
}

pub(crate) fn raw_contains_secret(raw: &str) -> bool {
    use serde_json::Value;

    fn decoded_secret(value: &Value) -> bool {
        match value {
            Value::String(text) => contains_secret(text.as_bytes()),
            Value::Array(values) => values.iter().any(decoded_secret),
            Value::Object(fields) => fields
                .iter()
                .any(|(key, value)| contains_secret(key.as_bytes()) || decoded_secret(value)),
            _ => false,
        }
    }

    contains_secret(raw.as_bytes())
        || (raw.contains('\\')
            && serde_json::from_str(raw).map_or(true, |value| decoded_secret(&value)))
}

pub(crate) fn unchanged(before: &[u8], after: &[u8]) -> bool {
    before == after
        || matches!((blocks(before), blocks(after)), (Ok(before), Ok(after)) if before == after)
}

fn blocks(body: &[u8]) -> Result<Vec<(usize, usize, &str)>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow)]
        messages: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Message<'a> {
        role: Option<String>,
        #[serde(borrow)]
        content: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Kind {
        #[serde(rename = "type")]
        kind: Option<String>,
    }

    // Preserve the established invalid-JSON passthrough contract: malformed bytes do not
    // represent a valid signed block. In a valid document, ambiguous managed fields fail closed.
    let mut protected = Vec::new();
    let Ok(raw) = serde_json::from_slice::<&RawValue>(body) else {
        return Ok(protected);
    };
    if !raw.get().starts_with('{') {
        return Ok(protected);
    }
    let envelope: Envelope<'_> = serde_json::from_str(raw.get())?;
    let Some(messages) = envelope
        .messages
        .filter(|value| value.get().starts_with('['))
    else {
        return Ok(protected);
    };
    for (message_index, message) in serde_json::from_str::<Vec<&RawValue>>(messages.get())?
        .into_iter()
        .enumerate()
    {
        if !message.get().starts_with('{') {
            continue;
        }
        let message: Message<'_> = serde_json::from_str(message.get())?;
        if message.role.as_deref() != Some("assistant") {
            continue;
        }
        let Some(content) = message.content.filter(|value| value.get().starts_with('[')) else {
            continue;
        };
        for (block_index, block) in serde_json::from_str::<Vec<&RawValue>>(content.get())?
            .into_iter()
            .enumerate()
        {
            if block.get().starts_with('{') {
                let kind: Kind = serde_json::from_str(block.get())?;
                if matches!(kind.kind.as_deref(), Some("thinking" | "redacted_thinking")) {
                    protected.push((message_index, block_index, block.get()));
                }
            }
        }
    }
    Ok(protected)
}
