//! Reversible JSON range summaries. Planning does not open a store.

use std::{cmp::Ordering, fmt::Write};

use serde_json::{Number, Value, json};

use super::json_prune::{DroppedItem, EvidenceProducer, marker_json};
use crate::retrieval_store::hex_sha256_checked;

pub(crate) const ID: &str = "json_numeric_summary";
pub(crate) const VERSION: &str = "1.0.0";
pub(crate) const KEY: &str = "$tf_numeric_summary_v1";

pub(crate) fn plan(
    mut value: Value,
    min_items: usize,
    max_bytes: usize,
    namespace: &str,
    expired: &dyn Fn() -> bool,
) -> Option<(Vec<u8>, Vec<DroppedItem>)> {
    let mut planner = Planner {
        min_items: min_items.max(2),
        namespace,
        expired,
        originals: Vec::new(),
    };
    planner.walk(&mut value, &mut String::new())?;
    if planner.originals.is_empty() {
        return None;
    }
    let output = super::json::write_json_limited_checked(&value, max_bytes, expired).ok()??;
    // Each marker adds nested objects; a valid source can otherwise exceed the restore parser's depth.
    crate::safety::parse_unambiguous_json_checked(&output, expired).ok()??;
    (!expired()).then_some((output, planner.originals))
}

struct Planner<'a> {
    min_items: usize,
    namespace: &'a str,
    expired: &'a dyn Fn() -> bool,
    originals: Vec<DroppedItem>,
}

impl Planner<'_> {
    fn walk(&mut self, value: &mut Value, pointer: &mut String) -> Option<()> {
        if (self.expired)() {
            return None;
        }
        let start = pointer.len();
        match value {
            Value::Object(fields) => {
                for (key, child) in fields {
                    pointer.push('/');
                    pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    self.walk(child, pointer)?;
                    pointer.truncate(start);
                }
            }
            Value::Array(items) => {
                if items.len() >= self.min_items
                    && let Some((min, max)) = extrema(items, self.expired)
                {
                    let original = super::json::write_json_limited_checked(
                        items,
                        crate::sdk::MAX_RESTORE_BYTES,
                        self.expired,
                    )
                    .ok()??;
                    let hash = hex_sha256_checked(&original, self.expired)?;
                    let frame = json!({(KEY): {
                        "count": items.len(), "min": min, "max": max,
                        "source": marker_json(&hash, self.namespace),
                    }});
                    if serde_json::to_vec(&frame).ok()?.len() < original.len() {
                        self.originals.push(DroppedItem {
                            hash,
                            bytes: original,
                            pointer: format!("{pointer}/{KEY}/source"),
                            producer: EvidenceProducer::JsonNumericSummary,
                        });
                        *value = frame;
                    }
                } else {
                    for (index, child) in items.iter_mut().enumerate() {
                        write!(pointer, "/{index}").expect("writing into a String");
                        self.walk(child, pointer)?;
                        pointer.truncate(start);
                    }
                }
            }
            _ => (),
        }
        (!(self.expired)()).then_some(())
    }
}

pub(crate) fn extrema<'a>(
    items: &'a [Value],
    expired: &dyn Fn() -> bool,
) -> Option<(&'a Number, &'a Number)> {
    let mut min = items.first()?.as_number()?;
    let mut max = min;
    for item in &items[1..] {
        if expired() {
            return None;
        }
        let item = item.as_number()?;
        if compare(item, min).is_lt() {
            min = item;
        }
        if compare(item, max).is_gt() {
            max = item;
        }
    }
    Some((min, max))
}

fn compare(a: &Number, b: &Number) -> Ordering {
    let integer = |n: &Number| {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
    };
    let float = |n: &Number| n.as_f64().expect("JSON number is finite");
    let float_int = |f: f64, i: i128| {
        // Each JSON integer fits well inside i128, so saturation cannot compare equal.
        (f as i128)
            .cmp(&i)
            .then_with(|| f.fract().partial_cmp(&0.0).expect("finite fraction"))
    };
    match (integer(a), integer(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (None, Some(b)) => float_int(float(a), b),
        (Some(a), None) => float_int(float(b), a).reverse(),
        (None, None) => float(a).partial_cmp(&float(b)).expect("finite numbers"),
    }
}
