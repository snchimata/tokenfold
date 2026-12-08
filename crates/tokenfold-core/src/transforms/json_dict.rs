//! `json_value_dict` transform (canonical id `"json_value_dict"`, v1.0.0).
//!
//! Content-aware, **losslessly reversible** value deduplication for generic JSON data.
//! Where `json_field_fold` factors out repeated *keys*, this factors out repeated *values*:
//! the same large object/array/string appearing many times (a constant nested record, a
//! repeated timestamp, an identical config blob) is stored once in a dictionary and every
//! occurrence is replaced by a compact reference.
//!
//! ```text
//! {"a":{"x":1,"y":2,"z":3},"b":{"x":1,"y":2,"z":3}}
//!   -> {"__tf_dict__":[{"x":1,"y":2,"z":3}],
//!       "__tf_data__":{"a":{"__tf_ref__":0},"b":{"__tf_ref__":0}}}
//! ```
//!
//! It runs *after* `json_field_fold` in the pipeline, so it also collapses the repeated
//! nested values that folding surfaces across rows. Only values whose serialized form is
//! large enough that a reference is cheaper are dictionaried (see `MIN_VALUE_BYTES`), and the
//! pipeline's exact-token gate drops the whole transform if it fails to net a saving — so it
//! can never make a payload worse. Reversibility is guaranteed by `round_trips` (the pipeline
//! safety gate): a fold that wouldn't restore exactly is rolled back.

use std::collections::HashMap;

use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Value};

/// Canonical transform id, as registered with the pipeline.
pub const TRANSFORM_ID: &str = "json_value_dict";

/// Semantic version of this transform's output behavior.
pub const TRANSFORM_VERSION: &str = "1.0.0";

const DICT: &str = "__tf_dict__";
const DATA: &str = "__tf_data__";
const REF: &str = "__tf_ref__";

/// Minimum serialized byte length for a value to be worth dictionarying. A reference is
/// `{"__tf_ref__":N}` (~16 bytes), so shorter values would only grow; the exact-token gate is
/// the final arbiter, this is just a cheap pre-filter that keeps the transform net-positive.
const MIN_VALUE_BYTES: usize = 24;

/// A value must repeat at least this many times to be dictionaried.
const MIN_COUNT: usize = 2;

#[derive(Debug, thiserror::Error)]
pub enum JsonDictError {
    #[error("invalid json: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// Replaces repeated large values in `input` with dictionary references. No-op-safe: empty
/// input returns empty; input with nothing worth dictionarying returns unchanged.
pub fn dict_json(input: &[u8]) -> Result<Vec<u8>, JsonDictError> {
    DictWork {
        checked: false,
        expired: || false,
    }
    .generate(input)
    .map(|output| output.expect("unbounded dictionary cannot expire"))
}

pub(crate) fn dict_json_checked(
    input: &[u8],
    expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, JsonDictError> {
    DictWork {
        checked: true,
        expired,
    }
    .generate(input)
}

/// Inverse of [`dict_json`]: expands every `{__tf_ref__: i}` back to `dict[i]`.
pub fn undict_json(input: &[u8]) -> Result<Vec<u8>, JsonDictError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_slice(input)?;
    let restored = restore(&value);
    Ok(serde_json::to_vec(&restored)?)
}

pub(crate) fn undict_json_limited(
    value: &Value,
    max_bytes: usize,
) -> serde_json::Result<Option<Vec<u8>>> {
    undict_json_limited_checked(value, max_bytes, || false)
}

pub(crate) fn undict_json_limited_checked(
    value: &Value,
    max_bytes: usize,
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    use super::json::write_json_limited_checked;

    match as_wrapper(value) {
        Some((dict, data)) => {
            write_json_limited_checked(&Expanded { value: data, dict }, max_bytes, expired)
        }
        None => write_json_limited_checked(value, max_bytes, expired),
    }
}

struct Expanded<'a> {
    value: &'a Value,
    dict: &'a [Value],
}

impl Serialize for Expanded<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self { value, dict } = *self;
        if let Some(entry) = as_ref(value).and_then(|index| dict.get(index)) {
            // Legacy dictionary entries are copied in one step, not interpreted again.
            return entry.serialize(serializer);
        }
        match value {
            Value::Object(fields) => {
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for (key, value) in fields {
                    map.serialize_entry(key, &Self { value, dict })?;
                }
                map.end()
            }
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for value in items {
                    seq.serialize_element(&Self { value, dict })?;
                }
                seq.end()
            }
            _ => value.serialize(serializer),
        }
    }
}

/// True iff expanding `after` reproduces `before` exactly (as JSON values) — the pipeline's
/// safety gate for this transform.
pub fn round_trips(before: &[u8], after: &[u8]) -> bool {
    let (Ok(before_v), Ok(after_v)) = (
        serde_json::from_slice::<Value>(before),
        serde_json::from_slice::<Value>(after),
    ) else {
        return false;
    };
    restore(&after_v) == before_v
}

pub(crate) fn round_trips_checked(
    before: &[u8],
    after: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    let Ok(Some(original)) = super::json::parse_json_checked(before, &mut expired) else {
        return false;
    };
    let Ok(Some(candidate)) = super::json::parse_json_checked(after, &mut expired) else {
        return false;
    };
    let (dict, data) =
        as_wrapper(&candidate).map_or((None, &candidate), |(dict, data)| (Some(dict), data));
    matches_expanded(&original, data, dict, &mut expired) && !expired()
}

fn matches_expanded(
    original: &Value,
    data: &Value,
    dict: Option<&[Value]>,
    expired: &mut impl FnMut() -> bool,
) -> bool {
    if expired() {
        return false;
    }
    if let Some(entries) = dict
        && let Some(idx) = as_ref(data)
    {
        // The public decoder treats a referenced entry as literal, not another reference.
        return matches_expanded(original, entries.get(idx).unwrap_or(data), None, expired);
    }
    match (original, data) {
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .get(key)
                        .is_some_and(|other| matches_expanded(value, other, dict, expired))
                })
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(a, b)| matches_expanded(a, b, dict, expired))
        }
        (Value::String(left), Value::String(right)) => {
            left.len() == right.len()
                && left
                    .as_bytes()
                    .chunks(4096)
                    .zip(right.as_bytes().chunks(4096))
                    .all(|(a, b)| !expired() && a == b)
        }
        _ => original == data,
    }
}

/// Canonical dictionary key for a value, or `None` if it isn't a dictionary candidate
/// (too small, or a scalar that a reference couldn't beat).
struct DictWork<F> {
    checked: bool,
    expired: F,
}

impl<F: FnMut() -> bool> DictWork<F> {
    fn parse(&mut self, input: &[u8]) -> serde_json::Result<Option<Value>> {
        if self.checked {
            super::json::parse_json_checked(input, &mut self.expired)
        } else {
            serde_json::from_slice(input).map(Some)
        }
    }

    fn serialize(&mut self, value: &Value) -> serde_json::Result<Option<Vec<u8>>> {
        if self.checked {
            super::json::write_json_checked(value, &mut self.expired)
        } else {
            serde_json::to_vec(value).map(Some)
        }
    }

    fn key(&mut self, value: &Value) -> Option<Vec<u8>> {
        if !matches!(value, Value::Object(_) | Value::Array(_) | Value::String(_)) {
            return None;
        }
        self.serialize(value)
            .ok()
            .flatten()
            .filter(|key| key.len() >= MIN_VALUE_BYTES)
    }

    fn generate(mut self, input: &[u8]) -> Result<Option<Vec<u8>>, JsonDictError> {
        if input.is_empty() {
            return Ok((!(self.expired)()).then(Vec::new));
        }
        let Some(value) = self.parse(input)? else {
            return Ok(None);
        };
        let mut counts = HashMap::new();
        if !self.count_dictable(&value, &mut counts) {
            return Ok(None);
        }
        let mut index = Vec::new();
        let mut index_of = HashMap::new();
        let Some(data) = self.replace(value, &counts, &mut index, &mut index_of) else {
            return Ok(None);
        };
        drop(counts);
        drop(index_of);
        if index.is_empty() {
            let unchanged = input.to_vec();
            return Ok((!(self.expired)()).then_some(unchanged));
        }
        let mut dict = Vec::with_capacity(index.len());
        for key in index {
            let Some(entry) = self.parse(&key)? else {
                return Ok(None);
            };
            dict.push(entry);
        }
        let mut wrapper = Map::new();
        wrapper.insert(DICT.to_string(), Value::Array(dict));
        wrapper.insert(DATA.to_string(), data);
        Ok(self.serialize(&Value::Object(wrapper))?)
    }

    fn count_dictable(&mut self, value: &Value, counts: &mut HashMap<Vec<u8>, usize>) -> bool {
        if (self.expired)() {
            return false;
        }
        if let Some(key) = self.key(value) {
            *counts.entry(key).or_insert(0) += 1;
        }
        match value {
            Value::Object(map) => map.values().all(|value| self.count_dictable(value, counts)),
            Value::Array(items) => items.iter().all(|value| self.count_dictable(value, counts)),
            _ => !(self.expired)(),
        }
    }

    // Assign references top-down so a repeated parent does not allocate dead child entries.
    fn replace(
        &mut self,
        mut value: Value,
        counts: &HashMap<Vec<u8>, usize>,
        index: &mut Vec<Vec<u8>>,
        index_of: &mut HashMap<Vec<u8>, usize>,
    ) -> Option<Value> {
        if (self.expired)() {
            return None;
        }
        if let Some(key) = self.key(&value)
            && counts.get(&key).copied().unwrap_or(0) >= MIN_COUNT
        {
            let idx = *index_of.entry(key.clone()).or_insert_with(|| {
                index.push(key);
                index.len() - 1
            });
            let mut reference = Map::new();
            reference.insert(REF.to_string(), Value::from(idx as u64));
            return Some(Value::Object(reference));
        }
        match &mut value {
            Value::Object(map) => {
                for child in map.values_mut() {
                    *child = self.replace(child.take(), counts, index, index_of)?;
                }
            }
            Value::Array(items) => {
                for child in items {
                    *child = self.replace(child.take(), counts, index, index_of)?;
                }
            }
            _ => {}
        }
        (!(self.expired)()).then_some(value)
    }
}

/// Expands a whole document: if it's our `{__tf_dict__, __tf_data__}` wrapper, resolve every
/// reference in the data against the dictionary; otherwise return it unchanged.
fn restore(v: &Value) -> Value {
    let Some((dict, data)) = as_wrapper(v) else {
        return v.clone();
    };
    expand(data, dict)
}

fn as_wrapper(v: &Value) -> Option<(&[Value], &Value)> {
    let m = v.as_object()?;
    if m.len() != 2 {
        return None;
    }
    let dict = m.get(DICT)?.as_array()?;
    let data = m.get(DATA)?;
    Some((dict, data))
}

fn expand(v: &Value, dict: &[Value]) -> Value {
    if let Some(idx) = as_ref(v) {
        // Dictionary entries are stored ref-free, so this resolves in one step; out-of-range
        // indices are left as-is (the round-trip gate then rejects the fold).
        return dict.get(idx).cloned().unwrap_or_else(|| v.clone());
    }
    match v {
        Value::Object(m) => {
            let mut o = Map::new();
            for (k, val) in m {
                o.insert(k.clone(), expand(val, dict));
            }
            Value::Object(o)
        }
        Value::Array(a) => Value::Array(a.iter().map(|it| expand(it, dict)).collect()),
        _ => v.clone(),
    }
}

fn as_ref(v: &Value) -> Option<usize> {
    let m = v.as_object()?;
    if m.len() != 1 {
        return None;
    }
    Some(m.get(REF)?.as_u64()? as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(b: &[u8]) -> Value {
        serde_json::from_slice(b).unwrap()
    }

    #[test]
    fn checked_dictionary_matches_legacy_bytes_or_cancels_without_a_frame() {
        let input = br#"[{"entry":{"label":"a sufficiently long shared value","num":1.25}},{"entry":{"label":"a sufficiently long shared value","num":1.25}}]"#;
        let mut polls = 0usize;
        let checked = dict_json_checked(input, || {
            polls += 1;
            false
        })
        .unwrap()
        .unwrap();
        assert_ne!(checked, input);
        assert_eq!(checked, dict_json(input).unwrap());
        assert!(round_trips_checked(input, &checked, || false));
        for cutoff in 1..=polls {
            let mut remaining = cutoff;
            assert!(
                dict_json_checked(input, || {
                    remaining = remaining.saturating_sub(1);
                    remaining == 0
                })
                .unwrap()
                .is_none(),
                "emitted dictionary after poll {cutoff}"
            );
        }
    }

    #[test]
    fn checked_dictionary_proof_resolves_only_one_reference_level() {
        let before = br#"{"entry":{"inside":{"__tf_ref__":1}},"literal":{"__tf_ref__":42}}"#;
        let frame = br#"{"__tf_dict__":[{"inside":{"__tf_ref__":1}},"not expanded"],"__tf_data__":{"entry":{"__tf_ref__":0},"literal":{"__tf_ref__":42}}}"#;
        let wrong = br#"{"__tf_dict__":[{"inside":"not expanded"},"not expanded"],"__tf_data__":{"entry":{"__tf_ref__":0},"literal":{"__tf_ref__":42}}}"#;
        assert!(round_trips(before, frame));
        assert!(round_trips_checked(before, frame, || false));
        assert!(!round_trips_checked(before, wrong, || false));
        let mut polls = 0usize;
        assert!(round_trips_checked(before, frame, || {
            polls += 1;
            false
        }));
        for cutoff in 1..=polls {
            let mut remaining = cutoff;
            assert!(!round_trips_checked(before, frame, || {
                remaining = remaining.saturating_sub(1);
                remaining == 0
            }));
        }
    }

    #[test]
    fn dedups_a_repeated_large_object() {
        let obj = r#"{"kind":"widget","color":"blue","size":"large"}"#;
        let input = format!(r#"{{"a":{obj},"b":{obj},"c":{obj}}}"#);
        let out = dict_json(input.as_bytes()).unwrap();
        let s = String::from_utf8(out.clone()).unwrap();
        assert!(s.contains("__tf_dict__"), "expected dict form, got {s}");
        // the object literal appears once (in the dict), not three times
        assert_eq!(s.matches("widget").count(), 1);
        assert!(round_trips(input.as_bytes(), &out));
    }

    #[test]
    fn dict_then_undict_reproduces_original() {
        let obj = r#"{"kind":"widget","color":"blue","size":"large"}"#;
        let input = format!(r#"[{obj},{obj},{obj},{obj}]"#);
        let folded = dict_json(input.as_bytes()).unwrap();
        let back = undict_json(&folded).unwrap();
        assert_eq!(parse(&back), parse(input.as_bytes()));
    }

    #[test]
    fn short_repeated_values_are_left_alone() {
        // "member" is short; a reference would be longer, so it must NOT be dictionaried.
        let input = br#"{"a":"member","b":"member","c":"member"}"#;
        let out = dict_json(input).unwrap();
        assert_eq!(parse(&out), parse(input));
        assert!(!String::from_utf8(out).unwrap().contains("__tf_dict__"));
    }

    #[test]
    fn single_occurrence_is_not_dictionaried() {
        let input = br#"{"only":{"a":"quite a long value here indeed yes"}}"#;
        let out = dict_json(input).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("__tf_dict__"));
    }

    #[test]
    fn nested_repeats_do_not_create_dead_entries() {
        let inner = r#"{"deeply":"nested repeated value that is long"}"#;
        let parent = format!(r#"{{"p":{inner},"q":"x"}}"#);
        let input = format!(r#"[{parent},{parent}]"#);
        let out = dict_json(input.as_bytes()).unwrap();
        assert!(round_trips(input.as_bytes(), &out));
    }

    #[test]
    fn empty_and_invalid_inputs() {
        assert!(dict_json(b"").unwrap().is_empty());
        assert!(dict_json(b"{bad").is_err());
    }

    use proptest::prelude::*;

    fn arb_json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|n| Value::Number(n.into())),
            "[^\"\\\\]{0,20}".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 48, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                prop::collection::hash_map("[a-z]{1,6}", inner, 0..6)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #[test]
        fn dict_then_undict_is_the_identity_on_arbitrary_json(v in arb_json()) {
            let bytes = serde_json::to_vec(&v).unwrap();
            let dicted = dict_json(&bytes).unwrap();
            prop_assert!(round_trips(&bytes, &dicted));
            prop_assert!(round_trips_checked(&bytes, &dicted, || false));
            let checked = dict_json_checked(&bytes, || false).unwrap();
            prop_assert_eq!(checked.as_deref(), Some(dicted.as_slice()));
            let back: Value = serde_json::from_slice(&undict_json(&dicted).unwrap()).unwrap();
            prop_assert_eq!(back, v);
        }
    }
}
