//! Reversible proposals for large JSON string leaves. This never opens a store.

use std::fmt::Write;

use serde_json::Value;

use super::json_prune::{
    DroppedItem, EvidenceProducer, has_structural_failure_signal, marker_json,
};
use crate::retrieval_store::{TEXT_FRAME_KEY, contains_inline_marker_checked, hex_sha256};
use crate::router::{ContentKind, detect};

pub const TRANSFORM_ID: &str = "json_string_offload";
pub const TRANSFORM_VERSION: &str = "1.0.0";
pub(crate) const MIN_LEAF_BYTES: usize = 4096;

pub(crate) fn plan(
    mut value: Value,
    query: Option<&str>,
    ratio: f64,
    namespace: &str,
    expired: &dyn Fn() -> bool,
) -> Option<(Vec<u8>, Vec<DroppedItem>)> {
    let mut planner = Planner {
        query,
        ratio,
        namespace,
        expired,
        originals: Vec::new(),
    };
    planner.walk(&mut value, &mut String::new());
    if (expired)() || planner.originals.is_empty() {
        return None;
    }
    let bytes = serde_json::to_vec(&value).ok()?;
    (!(expired)()).then_some((bytes, planner.originals))
}

struct Planner<'a> {
    query: Option<&'a str>,
    ratio: f64,
    namespace: &'a str,
    expired: &'a dyn Fn() -> bool,
    originals: Vec<DroppedItem>,
}

impl Planner<'_> {
    fn walk(&mut self, value: &mut Value, pointer: &mut String) {
        if (self.expired)() || value.get("$tf_ref").is_some() || value.get(TEXT_FRAME_KEY).is_some()
        {
            return;
        }
        let start = pointer.len();
        match value {
            Value::Object(fields) => {
                for (key, child) in fields {
                    pointer.push('/');
                    for ch in key.chars() {
                        match ch {
                            '~' => pointer.push_str("~0"),
                            '/' => pointer.push_str("~1"),
                            _ => pointer.push(ch),
                        }
                    }
                    self.walk(child, pointer);
                    pointer.truncate(start);
                    if (self.expired)() {
                        break;
                    }
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter_mut().enumerate() {
                    // Keep the diagnostic in a failure row inline, not behind a reference.
                    if !has_structural_failure_signal(child) {
                        write!(pointer, "/{index}").expect("writing into a String");
                        self.walk(child, pointer);
                        pointer.truncate(start);
                    }
                    if (self.expired)() {
                        break;
                    }
                }
            }
            Value::String(text) if !pointer.is_empty() => {
                if let Some(replacement) = self.leaf(text, pointer) {
                    *value = replacement;
                }
            }
            _ => {}
        }
    }

    fn leaf(&mut self, text: &str, pointer: &str) -> Option<Value> {
        if text.len() < MIN_LEAF_BYTES
            || super::redaction::contains_secret(text.as_bytes())
            || contains_inline_marker_checked(text.as_bytes(), self.expired) != Some(false)
        {
            return None;
        }
        let kind = detect(&text.as_bytes()[..text.floor_char_boundary(16 * 1024)]);
        if matches!(
            kind,
            ContentKind::Code(_) | ContentKind::GitStatus | ContentKind::BuildLog
        ) {
            return None;
        }
        let ascii_blob = text.is_ascii() && !text.bytes().any(|byte| byte.is_ascii_whitespace());
        if kind == ContentKind::Prose && !ascii_blob {
            let budget = (text.len() as f64 * self.ratio) as usize;
            let plan = super::text_select::plan_reversible_checked(
                text,
                self.query?,
                budget,
                self.namespace,
                self.expired,
            )?;
            let frame = serde_json::from_slice(&plan.wire).ok()?;
            self.originals
                .extend(plan.originals.into_iter().map(|mut original| {
                    original.pointer.insert_str(0, pointer);
                    original
                }));
            return Some(frame);
        }

        // An ordinary JSON reference must restore a JSON value, not raw string bytes.
        let bytes = serde_json::to_vec(text).ok()?;
        let hash = hex_sha256(&bytes);
        let marker = marker_json(&hash, self.namespace);
        self.originals.push(DroppedItem {
            hash,
            bytes,
            pointer: pointer.into(),
            producer: EvidenceProducer::JsonStringOffload,
        });
        Some(marker)
    }
}
