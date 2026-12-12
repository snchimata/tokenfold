//! Fail-closed safety invariants: JSON validity, object key-order preservation, protected
//! content survival, and no redaction bypass — the four properties every transform in the
//! pipeline must leave intact regardless of which transforms ran before it. The
//! pipeline checks these after every transform; a violation rolls that transform back
//! (pre-transform bytes restored) rather than shipping a corrupted or unsafe output.

use serde::{
    Deserialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::fmt;

const PROOF_CHUNK_BYTES: usize = 4096;

/// Parses JSON without discarding duplicate object keys, including escaped spellings.
/// Use for fidelity checks where the last-key-wins behavior of Value alone is not safe.
pub fn parse_unambiguous_json(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<UniqueValue>(bytes).map(|parsed| parsed.0)
}

#[doc(hidden)]
pub fn parse_unambiguous_json_checked(
    bytes: &[u8],
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Value>> {
    crate::transforms::json::read_json_checked::<UniqueValue>(bytes, expired)
        .map(|value| value.map(|v| v.0))
}

#[doc(hidden)]
pub fn parse_unambiguous_tool_json_checked(
    bytes: &[u8],
    expired: impl FnMut() -> bool,
    invalid_body: &mut bool,
) -> serde_json::Result<Option<Value>> {
    crate::transforms::json::read_json_document_checked::<UniqueValue>(
        bytes,
        expired,
        Some(invalid_body),
    )
    .map(|value| value.map(|v| v.0))
}

// serde_json::Value silently keeps the last duplicate key; which is not an unambiguous observation.
struct UniqueValue(Value);
impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueValue;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON without duplicate keys")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::Bool(v)))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(UniqueValue(v.into()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(UniqueValue(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(|v| UniqueValue(Value::Number(v)))
                    .ok_or_else(|| E::custom("nonfinite number"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(UniqueValue(v.into()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(UniqueValue(v.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(v) = a.next_element::<UniqueValue>()? {
                    items.push(v.0);
                }
                Ok(UniqueValue(Value::Array(items)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut map = Map::new();
                while let Some(k) = a.next_key::<String>()? {
                    if map.contains_key(&k) {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                    let v = a.next_value::<UniqueValue>()?;
                    map.insert(k, v.0);
                }
                Ok(UniqueValue(Value::Object(map)))
            }
        }
        d.deserialize_any(UniqueVisitor)
    }
}

/// Invariant 1: after any JSON transform, the output must still parse as JSON.
pub fn json_still_valid(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes).is_ok()
}

/// Invariant 2: after any JSON transform, every object's key order must be unchanged.
/// Compares the depth-first sequence of object keys (not values, not array lengths — a
/// transform may legitimately shorten an array while leaving every object's key order alone).
pub fn json_key_order_preserved(before: &[u8], after: &[u8]) -> bool {
    let (Ok(before_value), Ok(after_value)) = (
        serde_json::from_slice::<Value>(before),
        serde_json::from_slice::<Value>(after),
    ) else {
        return false;
    };
    key_order_matches(&before_value, &after_value, &mut || false)
}

pub(crate) fn json_key_order_preserved_checked(
    before: &[u8],
    after: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    use crate::transforms::json::parse_json_checked;
    let Ok(Some(before)) = parse_json_checked(before, &mut expired) else {
        return false;
    };
    let Ok(Some(after)) = parse_json_checked(after, &mut expired) else {
        return false;
    };
    key_order_matches(&before, &after, &mut expired)
}

/// Check the source grammar and prove that only insignificant whitespace was removed.
#[doc(hidden)]
pub fn json_matches_minified_checked(
    before: &[u8],
    after: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    (before.is_empty()
        || crate::router::validate_json_checked(before, &mut expired)
            .is_ok_and(|parsed| parsed.is_some()))
        && validated_json_matches_minified(before, after, expired)
}

/// Verify that minification of already validated JSON removed only whitespace outside strings.
/// Comparing wire bytes also proves literal spelling, duplicate keys and provider role binding.
pub(crate) fn validated_json_matches_minified(
    before: &[u8],
    after: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    let mut candidate = after.iter().copied();
    let mut quoted = false;
    let mut escaped = false;
    for chunk in before.chunks(PROOF_CHUNK_BYTES) {
        if expired() {
            return false;
        }
        for &byte in chunk {
            if escaped {
                escaped = false;
            } else if byte == b'"' {
                quoted = !quoted;
            } else if quoted {
                escaped = byte == b'\\';
            } else if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                continue;
            }
            if candidate.next() != Some(byte) {
                return false;
            }
        }
    }
    !expired() && !quoted && candidate.next().is_none()
}

fn key_order_matches(before: &Value, after: &Value, expired: &mut impl FnMut() -> bool) -> bool {
    let mut before_keys = Vec::new();
    let mut after_keys = Vec::new();
    collect_key_order(before, &mut before_keys, expired)
        && collect_key_order(after, &mut after_keys, expired)
        && before_keys.len() == after_keys.len()
        && before_keys.iter().zip(after_keys).all(|(left, right)| {
            left.len() == right.len()
                && left
                    .as_bytes()
                    .chunks(PROOF_CHUNK_BYTES)
                    .zip(right.as_bytes().chunks(PROOF_CHUNK_BYTES))
                    .all(|(a, b)| !expired() && a == b)
        })
        && !expired()
}

fn collect_key_order<'a>(
    value: &'a Value,
    out: &mut Vec<&'a str>,
    expired: &mut impl FnMut() -> bool,
) -> bool {
    if expired() {
        return false;
    }
    match value {
        Value::Object(map) => map.iter().all(|(key, child)| {
            out.push(key);
            collect_key_order(child, out, expired)
        }),
        Value::Array(items) => items
            .iter()
            .all(|item| collect_key_order(item, out, expired)),
        _ => true,
    }
}

/// Compare parsed JSON using Value equality, or return false if interrupted.
#[doc(hidden)]
pub fn json_values_equal_checked(
    left: &Value,
    right: &Value,
    expired: &mut impl FnMut() -> bool,
) -> bool {
    if expired() {
        return false;
    }
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    !expired()
                        && b.get(key)
                            .is_some_and(|other| json_values_equal_checked(value, other, expired))
                })
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| json_values_equal_checked(a, b, expired))
        }
        (Value::String(a), Value::String(b)) => {
            a.len() == b.len()
                && a.as_bytes()
                    .chunks(PROOF_CHUNK_BYTES)
                    .zip(b.as_bytes().chunks(PROOF_CHUNK_BYTES))
                    .all(|(a, b)| !expired() && a == b)
        }
        _ => left == right,
    }
}

/// Invariant 3: every protected-content segment (system turns, latest user message, diff
/// headers) must still be present, byte-for-byte, somewhere in the output. Segments are
/// checked individually (see `budget::protected_segments`) because concatenating them into
/// one blob would rarely be contiguous in the real document.
pub fn protected_segments_present(segments: &[Vec<u8>], output: &[u8]) -> bool {
    segments
        .iter()
        .all(|segment| contains_subslice(output, segment))
}

pub(crate) fn protected_segments_present_checked(
    segments: &[Vec<u8>],
    output: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    for needle in segments {
        if expired() {
            return false;
        }
        if needle.is_empty() {
            continue;
        }
        let mut found = false;
        for (offset, window) in output.windows(needle.len()).enumerate() {
            if offset.is_multiple_of(PROOF_CHUNK_BYTES) && expired() {
                return false;
            }
            if window[0] == needle[0]
                && window
                    .chunks(PROOF_CHUNK_BYTES)
                    .zip(needle.chunks(PROOF_CHUNK_BYTES))
                    .all(|(a, b)| !expired() && a == b)
            {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    !expired()
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Invariant 4: `secret_redaction` output must not contain any pattern that matched in the
/// original. Re-running redaction over its own output and confirming no further match is
/// found is equivalent to a fresh scan, without needing a separate "scan only" API.
pub fn no_redaction_bypass(redacted_output: &[u8]) -> bool {
    crate::transforms::redaction::redact(redacted_output).redacted_count == 0
}

#[cfg(test)]
mod tests {
    #[test]
    fn checked_value_equality_matches_serde_semantics() {
        let left: Value = serde_json::from_str(r#"{"title":"é","items":[1,2],"n":1.0}"#).unwrap();
        for candidate in [
            r#"{"items":[1,2],"n":1.0,"title":"\u00e9"}"#,
            r#"{"title":"é","items":[2,1],"n":1.0}"#,
            r#"{"title":"é","items":[1,2],"n":1}"#,
            r#"{"title":"é","items":[1,2],"n":1.0,"new":null}"#,
            r#"{"title":"e","items":[1,2],"n":1.0}"#,
        ] {
            let right = serde_json::from_str(candidate).unwrap();
            assert_eq!(
                json_values_equal_checked(&left, &right, &mut || false),
                left == right
            );
        }
    }

    use super::*;

    #[test]
    fn checked_key_order_proof_requires_complete_matching_keys() {
        let before = br#"{"tools":[{"name":"search","examples":["keep","drop"]}],"model":"demo"}"#;
        let after = br#"{"tools":[{"name":"search","examples":["keep"]}],"model":"demo"}"#;
        let reordered = br#"{"model":"demo","tools":[{"name":"search","examples":["keep"]}]}"#;
        assert!(!json_key_order_preserved_checked(before, reordered, || {
            false
        }));
        assert!(!json_key_order_preserved_checked(
            before,
            b"not JSON",
            || false
        ));
        let mut polls = 0usize;
        assert!(json_key_order_preserved_checked(before, after, || {
            polls += 1;
            false
        }));
        for cutoff in 1..=polls {
            let mut remaining = cutoff;
            assert!(!json_key_order_preserved_checked(before, after, || {
                remaining = remaining.saturating_sub(1);
                remaining == 0
            }));
        }
    }

    #[test]
    fn checked_protected_byte_proof_can_cancel_search_and_long_match() {
        let needle = b"protected suffix".to_vec();
        let mut output = vec![b'x'; 3 * PROOF_CHUNK_BYTES];
        assert!(!protected_segments_present_checked(
            std::slice::from_ref(&needle),
            &output,
            || false
        ));
        output.extend_from_slice(&needle);
        assert!(protected_segments_present_checked(
            std::slice::from_ref(&needle),
            &output,
            || false
        ));
        let mut polls = 0;
        assert!(!protected_segments_present_checked(
            &[needle],
            &output,
            || {
                polls += 1;
                polls >= 3
            }
        ));

        let literal = vec![b'a'; 2 * PROOF_CHUNK_BYTES];
        let mut polls = 0;
        assert!(!protected_segments_present_checked(
            std::slice::from_ref(&literal),
            &literal,
            || {
                polls += 1;
                polls >= 4
            }
        ));
        assert!(protected_segments_present_checked(
            std::slice::from_ref(&literal),
            &literal,
            || false
        ));
    }

    #[test]
    fn json_literal_proof_keeps_escape_state_at_chunk_boundary() {
        let prefix = br#"{ "s" : ""#;
        let padding = vec![b'x'; 4095 - prefix.len()];
        let before = [prefix.as_slice(), &padding, br#"\" inside" }"#].concat();
        let after = [br#"{"s":""#.as_slice(), &padding, br#"\" inside"}"#].concat();
        assert!(validated_json_matches_minified(&before, &after, || false));
        let mut polls = 0;
        assert!(!validated_json_matches_minified(&before, &after, || {
            polls += 1;
            polls >= 2
        }));
    }

    #[test]
    fn json_still_valid_detects_broken_json() {
        assert!(json_still_valid(b"{\"a\":1}"));
        assert!(!json_still_valid(b"{not json"));
    }

    #[test]
    fn key_order_preserved_across_whitespace_only_change() {
        let before = br#"{"b": 1, "a": 2}"#;
        let after = br#"{"b":1,"a":2}"#;
        assert!(json_key_order_preserved(before, after));
    }

    #[test]
    fn key_order_violation_detected() {
        let before = br#"{"b": 1, "a": 2}"#;
        let after = br#"{"a":2,"b":1}"#;
        assert!(!json_key_order_preserved(before, after));
    }

    #[test]
    fn key_order_preserved_when_nested_array_is_shortened() {
        let before = br#"{"name":"x","examples":[1,2,3,4,5]}"#;
        let after = br#"{"name":"x","examples":[1]}"#;
        assert!(json_key_order_preserved(before, after));
    }

    #[test]
    fn protected_segments_present_checks_each_segment_independently() {
        let segments = vec![b"system prompt".to_vec(), b"latest question".to_vec()];
        let output = b"preamble system prompt middle latest question tail".to_vec();
        assert!(protected_segments_present(&segments, &output));
    }

    #[test]
    fn protected_segments_present_fails_when_one_segment_is_missing() {
        let segments = vec![b"system prompt".to_vec(), b"latest question".to_vec()];
        let output = b"preamble system prompt middle tail".to_vec();
        assert!(!protected_segments_present(&segments, &output));
    }

    #[test]
    fn empty_segment_list_is_trivially_satisfied() {
        assert!(protected_segments_present(&[], b"anything"));
    }

    #[test]
    fn no_redaction_bypass_true_after_clean_redaction() {
        let outcome = crate::transforms::redaction::redact(b"Bearer sk-abcdEFGH1234567890123456");
        assert!(no_redaction_bypass(&outcome.bytes));
    }
}
