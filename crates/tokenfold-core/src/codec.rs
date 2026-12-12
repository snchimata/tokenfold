use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::TokenFoldError;
use crate::transforms::{json_dict, json_fold, log_fold, mixed, runs, scalar_array, search};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputEncoding {
    #[default]
    Json,
    Toon,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecodeFormat {
    #[default]
    Auto,
    Json,
    Toon,
    Text,
}

pub fn encode_toon(input: &[u8]) -> Result<Vec<u8>, TokenFoldError> {
    Ok(encode_toon_verified(input, None, None)?
        .expect("unbounded TOON verification cannot expire")
        .0)
}

pub(crate) fn encode_toon_verified(
    input: &[u8],
    max_bytes: Option<usize>,
    mut expired: Option<&mut dyn FnMut() -> bool>,
) -> Result<Option<(Vec<u8>, Value)>, TokenFoldError> {
    let parsed = if let Some(check) = &mut expired {
        crate::transforms::json::parse_json_checked(input, check)
    } else {
        serde_json::from_slice(input).map(Some)
    };
    let Some(value) = parsed.map_err(|e| {
        TokenFoldError::InvalidInput(format!("invalid JSON for TOON encoding: {e}"))
    })?
    else {
        return Ok(None);
    };
    let encoded = toon_format::encode_default(&value);
    if expired.as_mut().is_some_and(|check| check()) {
        return Ok(None);
    }
    let encoded =
        encoded.map_err(|e| TokenFoldError::InternalError(format!("TOON encoding failed: {e}")))?;
    if max_bytes.is_some_and(|max| encoded.len() > max) {
        return Err(TokenFoldError::InvalidInput(
            "TOON output would increase byte size over the input; use JSON".into(),
        ));
    }
    let decoded: Result<Value, _> = toon_format::decode_default(&encoded);
    if expired.as_mut().is_some_and(|check| check()) {
        return Ok(None);
    }
    let decoded = decoded
        .map_err(|e| TokenFoldError::InternalError(format!("TOON verification failed: {e}")))?;
    let matches = match &mut expired {
        Some(check) => crate::safety::json_values_equal_checked(&decoded, &value, check),
        None => decoded == value,
    };
    if expired.as_mut().is_some_and(|check| check()) {
        return Ok(None);
    }
    if !matches {
        return Err(TokenFoldError::InternalError(
            "TOON round-trip verification mismatch".to_string(),
        ));
    }
    Ok(Some((encoded.into_bytes(), decoded)))
}

/// The fidelity gate compares what public TOON decoding would yield, without decoding TOON twice.
pub(crate) fn toon_literal_json(
    value: &Value,
    mut expired: Option<&mut dyn FnMut() -> bool>,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let framed = match &mut expired {
        Some(check) => contains_folded_frame_checked(value, check),
        None => Some(contains_folded_frame(value)),
    };
    let Some(framed) = framed else {
        return Ok(None);
    };
    if framed && let Some(check) = &mut expired {
        // Match the public decoder's order without restarting verification on an unchecked clock.
        let invalid_frame =
            |e| TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}"));
        let Some(bounded) = json_fold::contains_bounded_frames_checked(value, &mut **check) else {
            return Ok(None);
        };
        let limit = if bounded {
            crate::sdk::MAX_RESTORE_BYTES
        } else {
            usize::MAX
        };
        let Some(undicted) = json_dict::undict_json_limited_checked(value, limit, &mut **check)
            .map_err(invalid_frame)?
        else {
            return if bounded && !check() {
                Err(bounded_json_too_large())
            } else {
                Ok(None)
            };
        };
        let result = json_fold::unfold_json_limited_checked(&undicted, limit, &mut **check);
        if check() {
            return Ok(None);
        }
        let result = result.map_err(invalid_frame)?;
        return if bounded && result.is_none() {
            Err(bounded_json_too_large())
        } else {
            Ok(result)
        };
    }
    let bytes = match &mut expired {
        Some(check) => crate::transforms::json::write_json_checked(value, check),
        None => serde_json::to_vec(value).map(Some),
    }
    .map_err(|e| TokenFoldError::InternalError(format!("failed to serialize decoded TOON: {e}")))?;
    if framed && let Some(bytes) = &bytes {
        return decode_json(bytes).map(Some);
    }
    Ok(bytes)
}

pub fn decode(input: &[u8], from: DecodeFormat) -> Result<Vec<u8>, TokenFoldError> {
    let from = match from {
        DecodeFormat::Auto => detect_decode_format(input)?,
        explicit => explicit,
    };
    match from {
        DecodeFormat::Json => decode_json(input),
        DecodeFormat::Toon => {
            let text = std::str::from_utf8(input).map_err(|e| {
                TokenFoldError::InvalidInput(format!("TOON is not valid UTF-8: {e}"))
            })?;
            let value: Value = toon_format::decode_default(text)
                .map_err(|e| TokenFoldError::InvalidInput(format!("invalid TOON: {e}")))?;
            decode_json(&serde_json::to_vec(&value).map_err(|e| {
                TokenFoldError::InternalError(format!("failed to serialize decoded TOON: {e}"))
            })?)
        }
        DecodeFormat::Text => {
            let text = std::str::from_utf8(input).map_err(|e| {
                TokenFoldError::InvalidInput(format!("text is not valid UTF-8: {e}"))
            })?;
            if is_native_text_frame(input) {
                return unfold_native_text_checked(text, crate::sdk::MAX_RESTORE_BYTES, || false)?
                    .ok_or_else(|| {
                        TokenFoldError::InvalidInput(if text.starts_with(search::HEADER) {
                            "search frame exceeds the restore limit".into()
                        } else {
                            "native text frame exceeds the restore limit".into()
                        })
                    });
            }
            Ok(log_fold::unfold_log(text).into_bytes())
        }
        DecodeFormat::Auto => unreachable!("auto is resolved above"),
    }
}

pub(crate) fn is_native_text_frame(input: &[u8]) -> bool {
    input.starts_with(runs::HEADER.as_bytes())
        || input.starts_with(search::HEADER.as_bytes())
        || input.starts_with(mixed::HEADER.as_bytes())
}

pub(crate) fn unfold_native_text_checked(
    text: &str,
    limit: usize,
    expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    if text.starts_with(runs::HEADER) {
        runs::unfold_checked(text, limit, expired)
    } else if text.starts_with(mixed::HEADER) {
        mixed::unfold_checked(text, limit, expired)
    } else {
        search::unfold_checked(text, limit, expired)
    }
}

#[doc(hidden)]
pub fn text_roundtrip_checked(
    original: &[u8],
    replacement: &str,
    expired: impl Fn() -> bool,
) -> bool {
    if is_native_text_frame(replacement.as_bytes()) {
        return unfold_native_text_checked(replacement, original.len(), expired)
            .is_ok_and(|result| result.as_deref() == Some(original));
    }
    log_fold::round_trips_text_checked(original, replacement, expired)
}

fn decode_json(input: &[u8]) -> Result<Vec<u8>, TokenFoldError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_slice(input)
        .map_err(|e| TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}")))?;
    if !contains_folded_frame(&value) {
        // A no-op fold may return ordinary JSON. Do not round its numbers by reserializing Value.
        return crate::transforms::json::minify_json(input)
            .map_err(|e| TokenFoldError::InvalidInput(format!("invalid JSON: {e}")));
    }
    if json_fold::contains_bounded_frames(&value) {
        let value = crate::safety::parse_unambiguous_json(input).map_err(|e| {
            TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}"))
        })?;
        let limit = crate::sdk::MAX_RESTORE_BYTES;
        let undicted = json_dict::undict_json_limited(&value, limit)
            .map_err(|e| {
                TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}"))
            })?
            .ok_or_else(bounded_json_too_large)?;
        return json_fold::unfold_json_limited(&undicted, limit)
            .map_err(|e| {
                TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}"))
            })?
            .ok_or_else(bounded_json_too_large);
    }
    drop(value);
    let undicted = json_dict::undict_json(input)
        .map_err(|e| TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}")))?;
    json_fold::unfold_json(&undicted)
        .map_err(|e| TokenFoldError::InvalidInput(format!("invalid Tokenfold JSON frame: {e}")))
}

fn bounded_json_too_large() -> TokenFoldError {
    TokenFoldError::InvalidInput("folded JSON exceeds the restore limit".into())
}

/// Prove the JSON wire inverse without expanding past the supplied original or deadline.
#[doc(hidden)]
pub fn json_roundtrip_checked(
    original: &[u8],
    replacement: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    if replacement.len() > original.len() {
        return false;
    }
    let Ok(Some(value)) = crate::safety::parse_unambiguous_json_checked(replacement, &mut expired)
    else {
        return false;
    };
    let decoded = match contains_folded_frame_checked(&value, &mut expired) {
        Some(false) => crate::transforms::json::strip_whitespace(replacement, &mut expired),
        Some(true) => {
            // The public decoder removes dictionary framing before unfolding columns.
            let Some(bounded) = json_fold::contains_bounded_frames_checked(&value, &mut expired)
            else {
                return false;
            };
            let limit = if bounded {
                original.len().min(crate::sdk::MAX_RESTORE_BYTES)
            } else {
                original.len()
            };
            let Ok(Some(undicted)) =
                json_dict::undict_json_limited_checked(&value, limit, &mut expired)
            else {
                return false;
            };
            drop(value);
            json_fold::unfold_json_limited_checked(&undicted, limit, &mut expired)
                .ok()
                .flatten()
        }
        None => return false,
    };
    decoded.is_some_and(|bytes| {
        crate::safety::json_matches_minified_checked(original, &bytes, expired)
    })
}

/// Detect input that already uses our framing before trying to verify a new fold.
pub(crate) fn contains_folded_frame(value: &Value) -> bool {
    contains_folded_frame_checked(value, &mut || false).expect("unbounded scan cannot expire")
}

pub(crate) fn contains_folded_frame_checked(
    value: &Value,
    expired: &mut impl FnMut() -> bool,
) -> Option<bool> {
    if expired() {
        return None;
    }
    match value {
        Value::Object(map) => {
            let dictionary = map.len() == 2
                && map.get("__tf_dict__").is_some_and(Value::is_array)
                && map.contains_key("__tf_data__");
            // Legacy unfolding can expand early rows before discovering a malformed later row.
            let columns = map.len() == 2
                && map
                    .get("__tf_cols__")
                    .and_then(Value::as_array)
                    .is_some_and(|cols| {
                        cols.iter().all(|col| !expired() && col.is_string())
                            && map.get("__tf_rows__").is_some_and(Value::is_array)
                    });
            if dictionary
                || columns
                || json_fold::is_sparse_frame(map)
                || scalar_array::is_frame(map)
            {
                return Some(true);
            }
            for child in map.values() {
                if contains_folded_frame_checked(child, expired)? {
                    return Some(true);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                if contains_folded_frame_checked(child, expired)? {
                    return Some(true);
                }
            }
        }
        _ => {}
    }
    (!expired()).then_some(false)
}

fn detect_decode_format(input: &[u8]) -> Result<DecodeFormat, TokenFoldError> {
    let text = std::str::from_utf8(input).map_err(|e| {
        TokenFoldError::InvalidInput(format!("encoded input is not valid UTF-8: {e}"))
    })?;
    if text.starts_with("__tf_logfold1__\n") || is_native_text_frame(input) {
        return Ok(DecodeFormat::Text);
    }
    let json = serde_json::from_slice::<Value>(input).is_ok();
    let toon = toon_format::decode_default::<Value>(text).is_ok();
    match (json, toon) {
        (true, false) => Ok(DecodeFormat::Json),
        (false, true) => Ok(DecodeFormat::Toon),
        (true, true) => Err(TokenFoldError::InvalidInput(
            "encoded input is ambiguous; pass --from json or --from toon".to_string(),
        )),
        (false, false) => Err(TokenFoldError::InvalidInput(
            "cannot detect encoded input; pass --from json, toon, or text".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_json_inverse_matches_public_decode_for_composed_frames() {
        let rows = (0..30)
            .map(|i| {
                serde_json::json!({
                    "record_identifier": u64::MAX - i,
                    "repeated_context_field": "protected field contents keep digits and case".repeat(4)
                })
            })
            .collect::<Vec<_>>();
        let original = serde_json::to_vec_pretty(&rows).unwrap();
        let expected = serde_json::to_vec(&rows).unwrap();
        let folded = json_fold::fold_json(&original).unwrap();
        let composed = json_dict::dict_json(&folded).unwrap();
        assert!(folded.windows(11).any(|part| part == b"__tf_cols__"));
        assert!(composed.windows(11).any(|part| part == b"__tf_dict__"));
        for candidate in [&expected, &folded, &composed] {
            assert_eq!(decode(candidate, DecodeFormat::Json).unwrap(), expected);
            assert!(json_roundtrip_checked(&original, candidate, || false));
            assert!(!json_roundtrip_checked(b"[]", candidate, || false));
        }
        let mut checks = 0;
        assert!(!json_roundtrip_checked(&original, &composed, || {
            checks += 1;
            checks >= 50
        }));
        assert!(checks >= 50);
    }

    #[test]
    fn bounded_json_inverse_never_relabels_changed_literals_as_lossless() {
        assert!(json_roundtrip_checked(
            br#"{ "s" : "\u0061", "n": 1e+03 }"#,
            br#"{"s":"\u0061","n":1e+03}"#,
            || false
        ));
        for modified in [
            br#"{"s":"a","n":1e+03}"#.as_slice(),
            br#"{"s":"\u0061","n":1000}"#,
            br#"{"s":"\u0061","n":1e+03,"n":1e+03}"#,
            br#"{"s":"\u0061","n":1e+03"#,
        ] {
            assert!(!json_roundtrip_checked(
                br#"{ "s" : "\u0061", "n": 1e+03 }"#,
                modified,
                || false
            ));
        }
    }

    #[test]
    fn scalar_array_inverse_polls_during_a_single_long_run() {
        let frame =
            br#"{"__tf_scalar_groups__":{"string":[[4096,"x"]]},"__tf_scalar_order__":[[3,4096]]}"#;
        let mut polls = 0;
        let limit = 32 * 1024;
        assert!(
            json_fold::unfold_json_limited(frame, limit)
                .unwrap()
                .is_some()
        );
        assert!(
            json_fold::unfold_json_limited_checked(frame, limit, || {
                polls += 1;
                polls >= 1000
            })
            .unwrap()
            .is_none()
        );
        assert!(polls >= 1000);
    }

    #[test]
    fn growing_toon_is_refused_without_starting_decode() {
        let mut polls = 0;
        let mut expired = || {
            polls += 1;
            polls > 3 // A check after decoding would already have spent the budget.
        };
        assert!(matches!(
            encode_toon_verified(b"[]", Some(2), Some(&mut expired)),
            Err(TokenFoldError::InvalidInput(message)) if message.contains("byte size")
        ));
        assert_eq!(polls, 3);
    }

    #[test]
    fn timed_toon_checks_for_expiry_while_comparing_decoded_values() {
        let input =
            serde_json::to_vec(&serde_json::json!({"body": "x".repeat(128 * 1024)})).unwrap();
        let mut parse_checks = 0;
        assert!(
            crate::transforms::json::parse_json_checked(&input, || {
                parse_checks += 1;
                false
            })
            .unwrap()
            .is_some()
        );
        let mut checks = 0;
        let refused = encode_toon_verified(
            &input,
            None,
            Some(&mut || {
                checks += 1;
                // This expires inside the comparison, not before encoding or decoding.
                checks >= parse_checks + 8
            }),
        )
        .unwrap();
        assert!(refused.is_none(), "semantic proof ignored expiry");
    }

    #[test]
    #[ignore = "manual release probe for the mandatory TOON byte-growth refusal"]
    fn growing_toon_refusal_cost() {
        use std::time::Instant;

        for (name, row) in [
            ("heterogeneous", "[[],{}]"),
            ("nested", r#"{"a":{"b":{"c":{"d":[]}}}}"#),
        ] {
            let text = format!("[{row}{}]", format!(",{row}").repeat(16_383));
            let raw = text.as_bytes();
            for _ in 0..3 {
                let start = Instant::now();
                let encoded = encode_toon(raw).unwrap();
                let verified = start.elapsed();
                assert!(encoded.len() > raw.len());
                let start = Instant::now();
                let refusal = encode_toon_verified(raw, Some(raw.len()), None);
                let refused = start.elapsed();
                assert!(matches!(
                    refusal, Err(TokenFoldError::InvalidInput(message)) if message.contains("byte size")
                ));
                println!(
                    "{name} input_bytes={} encoded_bytes={} verify_us={} refuse_us={}",
                    raw.len(),
                    encoded.len(),
                    verified.as_micros(),
                    refused.as_micros()
                );
            }
        }
    }

    #[test]
    fn shared_toon_proof_matches_public_decode() {
        for source in [
            br#"{ "outer": [{"id":1,"name":"Ada"},{"id":2,"name":"Lin"}] }"#.as_slice(),
            br#"{"escaped":"quoted \"value\"","id":18446744073709551615}"#,
            br#"{"__tf_cols__":["id"],"__tf_rows__":[[1],[2]]}"#,
        ] {
            let (encoded, value) = encode_toon_verified(source, None, None).unwrap().unwrap();
            assert_eq!(
                toon_literal_json(&value, None).unwrap().unwrap(),
                decode(&encoded, DecodeFormat::Toon).unwrap()
            );
        }
    }

    fn repeated_toon_dictionary(references: usize) -> Value {
        serde_json::json!({
            "__tf_dict__": ["x".repeat(1024)],
            "__tf_data__": (0..references).map(|_| serde_json::json!({"__tf_ref__": 0})).collect::<Vec<_>>()
        })
    }

    #[test]
    fn timed_toon_proof_polls_during_frame_expansion() {
        let value = repeated_toon_dictionary(2048);
        let mut polls = 0;
        let decoded = toon_literal_json(
            &value,
            Some(&mut || {
                polls += 1;
                polls >= 64
            }),
        )
        .unwrap();
        assert!(decoded.is_none(), "expansion did not honor cancellation");
        assert!(polls >= 64);
    }

    #[test]
    fn timed_toon_frame_proof_preserves_legacy_decoding() {
        for frame in [
            br#"{"__tf_dict__":[{"__tf_ref__":1},"other"],"__tf_data__":[{"__tf_ref__":0},{"__tf_ref__":9}]}"#.as_slice(),
            br#"{"__tf_cols__":["id","name","id"],"__tf_rows__":[[1,"Ada",2]]}"#,
            br#"{"__tf_cols__":["id"],"__tf_rows__":[[1],[]]}"#,
            br#"{"outer":{"__tf_cols__":["id"],"__tf_rows__":[[18446744073709551615]]}}"#,
            br#"{"__tf_dict__":["Ada"],"__tf_data__":{"__tf_cols__":["name"],"__tf_rows__":[[{"__tf_ref__":0}]]}}"#,
        ] {
            let value = serde_json::from_slice(frame).unwrap();
            assert_eq!(
                toon_literal_json(&value, Some(&mut || false)).unwrap().unwrap(),
                decode(frame, DecodeFormat::Json).unwrap()
            );
        }
    }

    #[test]
    #[ignore = "manual optimized timing of TOON framed proof after the codec"]
    fn timed_toon_frame_proof_probe() {
        let value = repeated_toon_dictionary(16_384);
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let mut first_expiry = None;
            let decoded = toon_literal_json(
                &value,
                Some(&mut || {
                    let elapsed = started.elapsed();
                    if elapsed >= std::time::Duration::from_millis(2) {
                        first_expiry.get_or_insert(elapsed);
                        true
                    } else {
                        false
                    }
                }),
            )
            .unwrap();
            let returned = started.elapsed();
            println!(
                "frame proof: decoded={}, returned_us={}, after_expiry_us={:?}",
                decoded.is_some(),
                returned.as_micros(),
                first_expiry.map(|when| (returned - when).as_micros())
            );
        }
    }

    #[test]
    fn toon_round_trip_then_reverses_tokenfold_frames() {
        let source = br#"[{"id":1,"name":"Ada"},{"id":2,"name":"Lin"}]"#;
        let folded = json_fold::fold_json(source).unwrap();
        let toon = encode_toon(&folded).unwrap();
        let decoded = decode(&toon, DecodeFormat::Toon).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&decoded).unwrap(),
            serde_json::from_slice::<Value>(source).unwrap()
        );
    }

    #[test]
    fn auto_rejects_unknown_input() {
        assert!(decode(b"not valid {", DecodeFormat::Auto).is_err());
    }
}
