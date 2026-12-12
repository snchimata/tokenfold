//! Reversible proposals for large JSON string leaves. This never opens a store.

use std::fmt::Write;

use serde_json::Value;

use super::json_prune::{
    DroppedItem, EvidenceProducer, marker_json, structural_failure_signal_checked,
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
    let bytes = super::json::write_json_checked(&value, expired).ok()??;
    Some((bytes, planner.originals))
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
                    let Some(failure) = structural_failure_signal_checked(child, self.expired)
                    else {
                        return;
                    };
                    if !failure {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn offload_failure_audit_honors_expiry_before_staging_the_next_leaf() {
        let opaque = "v8.4~Q_n-38:".repeat(420);
        let stage = |status: &str, expired: &dyn Fn() -> bool| {
            let mut value = serde_json::json!({"rows":[{"status":status}],"artifact":opaque});
            let mut planner = Planner {
                query: None,
                ratio: 0.1,
                namespace: "test",
                expired,
                originals: Vec::new(),
            };
            planner.walk(&mut value, &mut String::new());
            planner.originals.len()
        };
        let polls = Cell::new(0);
        assert_eq!(
            stage("fatal", &|| {
                polls.set(polls.get() + 1);
                false
            }),
            1
        );
        let short_budget = polls.get();
        let long_status = format!("fatal{}", " \t\u{3000}".repeat(8192));
        assert_eq!(stage(&long_status, &|| false), 1);
        polls.set(0);
        assert_eq!(
            stage(&long_status, &|| {
                polls.set(polls.get() + 1);
                polls.get() > short_budget
            }),
            0,
            "expiry in the typed failure audit must stop the walker before the next leaf"
        );
    }

    #[test]
    fn final_offload_serialization_polls_before_releasing_the_proposal() {
        let opaque = "v8.4~Q_n-38:".repeat(420);
        let input = |detail: &str| serde_json::json!({"rows": [{"status": "error", "detail": detail}], "artifact": opaque});
        let polls = Cell::new(0);
        let count_polls = || {
            polls.set(polls.get() + 1);
            false
        };
        plan(input("short"), None, 0.1, "test", &count_polls).unwrap();
        let small_budget = polls.get();

        // The failure row is not traversed. Only the final JSON write grows.
        let detail = r#"keep "quoted" detail \ "#.repeat(1024);
        let (wire, originals) = plan(input(&detail), None, 0.1, "test", &|| false).unwrap();
        let mut expected = input(&detail);
        expected["artifact"] = marker_json(&hex_sha256(&originals[0].bytes), "test");
        assert_eq!(wire, serde_json::to_vec(&expected).unwrap());
        assert_eq!(originals.len(), 1);

        polls.set(0);
        let expire_after_small_proposal = || {
            polls.set(polls.get() + 1);
            polls.get() > small_budget
        };
        assert!(
            plan(
                input(&detail),
                None,
                0.1,
                "test",
                &expire_after_small_proposal,
            )
            .is_none(),
            "the longer serialization must poll again and discard all staged evidence"
        );
    }
}
