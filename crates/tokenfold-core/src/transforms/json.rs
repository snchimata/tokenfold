//! `json_minify` transform (canonical id `"json_minify"`, v1.0.0).
//!
//! Strips insignificant JSON whitespace (spaces, tabs, `\n`, `\r` that fall *outside*
//! string literals) without ever:
//! - reordering object keys,
//! - changing string content or escape sequences, or
//! - renormalizing number spelling (`1.0` must stay `1.0`, `1e10` must stay `1e10`).
//!
//! This is deliberately **not** implemented as parse-then-reserialize through
//! `serde_json::Value`. Re-serializing a `Value` would risk exactly the failure modes
//! above: `serde_json`'s number type does not remember whether `1.0` was spelled with a
//! trailing `.0` or an exponent, and losing that spelling would change the byte identity
//! of prompts that providers may cache on. Key order is only preserved through
//! `Value` if the `preserve_order` feature is enabled crate-wide, which is a global,
//! easy-to-silently-break invariant; recovering that in a `Value` layer would be nice, but the
//! two problems above (numbers, and depending on a global feature flag for correctness)
//! are still true.
//!
//! Instead, this transform:
//! 1. Validates UTF-8 and JSON grammar with the router's streaming visitor, without
//!    building a value tree.
//! 2. Performs a single lexical pass over the original bytes, tracking whether the
//!    cursor is inside a string literal (so whitespace inside strings is never touched)
//!    and whether the current byte is escaped (so an escaped quote `\"` does not
//!    prematurely end the string).

use std::io::{self, Read, Write};

/// Canonical transform id, as registered with the pipeline.
pub const TRANSFORM_ID: &str = "json_minify";

/// Semantic version of this transform's output behavior.
pub const TRANSFORM_VERSION: &str = "1.0.0";

/// Strips insignificant JSON whitespace from `input`, preserving key order, string
/// content/escapes, and number spelling exactly.
///
/// Empty input is a special case: `serde_json` treats `b""` as invalid JSON, but this
/// transform must be a no-op (not an error) on empty input, so it short-circuits before
/// validation.
pub fn minify_json(input: &[u8]) -> Result<Vec<u8>, JsonMinifyError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }

    crate::router::validate_json(input)?;
    Ok(strip_whitespace(input, || false).unwrap_or_default())
}

/// With a budget, abandon a long scan before starting validation. A completed
/// scan is not a valid candidate until the original bytes pass the strict parser.
#[doc(hidden)]
pub fn minify_json_checked(
    input: &[u8],
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, JsonMinifyError> {
    let Some(out) = strip_whitespace(input, &mut expired) else {
        return Ok(None);
    };
    if !input.is_empty() && crate::router::validate_json_checked(input, expired)?.is_none() {
        return Ok(None);
    }
    Ok(Some(out))
}

const SCAN_CHUNK_BYTES: usize = 4096;

/// Identify a decimal integer the JSON value decoder cannot represent as a signed or unsigned
/// 64-bit integer. Check spelling before parsing can round it, ignoring strings and floats.
/// An overflow is only reported for valid JSON syntax; the caller owns any stricter validation.
#[doc(hidden)]
pub fn has_out_of_range_integer(input: &[u8], mut expired: impl FnMut() -> bool) -> Option<bool> {
    fn too_large(number: &[u8]) -> bool {
        let (digits, limit): (&[u8], &[u8]) = if let Some(digits) = number.strip_prefix(b"-") {
            (digits, b"9223372036854775808")
        } else {
            (number, b"18446744073709551615")
        };
        digits.len() > limit.len() || (digits.len() == limit.len() && digits > limit)
    }

    let mut start = None;
    let mut float = false;
    let mut in_string = false;
    let mut escaped = false;
    let mut found = false;
    for (index, &byte) in input.iter().enumerate() {
        if index % SCAN_CHUNK_BYTES == 0 && expired() {
            return None;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        if let Some(begin) = start {
            match byte {
                b'0'..=b'9' => continue,
                b'.' | b'e' | b'E' | b'+' | b'-' => {
                    float = true;
                    continue;
                }
                _ => {}
            }
            if !float && too_large(&input[begin..index]) {
                found = true;
                break;
            }
            start = None;
        }
        match byte {
            b'"' => in_string = true,
            b'-' | b'0'..=b'9' => {
                start = Some(index);
                float = false;
            }
            _ => {}
        }
    }
    found |= !float && start.is_some_and(|begin| too_large(&input[begin..]));
    if !found {
        return (!expired()).then_some(false);
    }
    // IgnoredAny checks the number grammar without converting an arbitrarily long integer to f64.
    match read_json_checked::<serde::de::IgnoredAny>(input, expired) {
        Ok(value) => value.map(|_| true),
        Err(_) => Some(false),
    }
}

#[doc(hidden)]
pub fn parse_json_checked(
    input: &[u8],
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<serde_json::Value>> {
    read_json_checked(input, expired)
}

#[doc(hidden)]
pub fn read_json_checked<T: serde::de::DeserializeOwned>(
    input: &[u8],
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<T>> {
    read_json_document_checked(input, expired, None)
}

pub(crate) fn read_json_document_checked<T: serde::de::DeserializeOwned>(
    input: &[u8],
    mut expired: impl FnMut() -> bool,
    invalid_body: Option<&mut bool>,
) -> serde_json::Result<Option<T>> {
    if expired() {
        return Ok(None);
    }
    // Keep the slice parser for small units. The reader lets serde stop between
    // chunks in larger units, including inside one long string or number.
    let parsed = if input.len() <= SCAN_CHUNK_BYTES {
        match invalid_body {
            Some(invalid) => {
                parse_json_document(serde_json::Deserializer::from_slice(input), invalid)
            }
            None => serde_json::from_slice(input),
        }
    } else {
        let reader = CheckedReader {
            input,
            until_poll: SCAN_CHUNK_BYTES,
            expired: &mut expired,
        };
        match invalid_body {
            Some(invalid) => {
                parse_json_document(serde_json::Deserializer::from_reader(reader), invalid)
            }
            None => serde_json::from_reader(reader),
        }
    };
    if expired()
        || parsed
            .as_ref()
            .is_err_and(|error| error.io_error_kind() == Some(io::ErrorKind::TimedOut))
    {
        return Ok(None);
    }
    parsed.map(Some)
}

fn parse_json_document<'de, R: serde_json::de::Read<'de>, T: serde::Deserialize<'de>>(
    mut deserializer: serde_json::Deserializer<R>,
    invalid_body: &mut bool,
) -> serde_json::Result<T> {
    let value = T::deserialize(&mut deserializer).inspect_err(|error| {
        *invalid_body = error.is_eof() || error.is_syntax();
    })?;
    // A complete first value with trailing text can be NDJSON or mixed output.
    deserializer.end()?;
    Ok(value)
}

pub(crate) fn write_json_checked(
    value: &serde_json::Value,
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    write_json_limited_checked(value, usize::MAX, expired)
}

pub(crate) fn write_json_limited_checked(
    value: &impl serde::Serialize,
    max_bytes: usize,
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    write_json_to_limited_checked(value, max_bytes, &mut bytes, expired)
        .map(|complete| complete.then_some(bytes))
}

pub(crate) fn write_json_pretty_limited_checked(
    value: &serde_json::Value,
    indent: &[u8],
    max_bytes: usize,
    mut expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    let mut writer = CheckedWriter {
        output: Vec::new(),
        until_poll: 0,
        remaining: max_bytes,
        stopped: false,
        expired: &mut expired,
    };
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent);
    let result = serde::Serialize::serialize(
        value,
        &mut serde_json::Serializer::with_formatter(&mut writer, formatter),
    );
    if writer.stopped || (writer.expired)() {
        return Ok(None);
    }
    result.map(|()| Some(writer.output))
}

/// Return false at the size or time limit. The caller must discard partial output.
#[doc(hidden)]
pub fn write_json_to_limited_checked(
    value: &impl serde::Serialize,
    max_bytes: usize,
    output: impl Write,
    mut expired: impl FnMut() -> bool,
) -> serde_json::Result<bool> {
    let mut writer = CheckedWriter {
        output,
        until_poll: 0,
        remaining: max_bytes,
        stopped: false,
        expired: &mut expired,
    };
    let result = serde_json::to_writer(&mut writer, value);
    if writer.stopped {
        return Ok(false);
    }
    result.map(|()| !(writer.expired)())
}

/// Serialize without retaining data past the byte limit.
pub(crate) fn write_json_limited(
    value: &impl serde::Serialize,
    max_bytes: usize,
) -> serde_json::Result<Option<Vec<u8>>> {
    write_json_limited_checked(value, max_bytes, || false)
}

struct CheckedReader<'a, F> {
    input: &'a [u8],
    until_poll: usize,
    expired: F,
}

impl<F: FnMut() -> bool> Read for CheckedReader<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.until_poll == 0 {
            if (self.expired)() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.until_poll = SCAN_CHUNK_BYTES;
        }
        let len = buf.len().min(self.until_poll);
        let count = self.input.read(&mut buf[..len])?;
        self.until_poll -= count;
        Ok(count)
    }
}

struct CheckedWriter<W, F> {
    output: W,
    until_poll: usize,
    remaining: usize,
    stopped: bool,
    expired: F,
}

impl<W: Write, F: FnMut() -> bool> Write for CheckedWriter<W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            self.stopped = true;
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if self.until_poll == 0 {
            if (self.expired)() {
                self.stopped = true;
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.until_poll = SCAN_CHUNK_BYTES;
        }
        let count = self.output.write(&buf[..buf.len().min(self.until_poll)])?;
        self.until_poll -= count;
        self.remaining -= count;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

pub(crate) fn strip_whitespace(input: &[u8], mut expired: impl FnMut() -> bool) -> Option<Vec<u8>> {
    if expired() {
        return None;
    }
    let mut out = Vec::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;

    for chunk in input.chunks(SCAN_CHUNK_BYTES) {
        if expired() {
            return None;
        }
        for &byte in chunk {
            if in_string {
                out.push(byte);
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
            } else {
                match byte {
                    b'"' => {
                        in_string = true;
                        out.push(byte);
                    }
                    b' ' | b'\n' | b'\r' | b'\t' => {}
                    _ => out.push(byte),
                }
            }
        }
    }

    Some(out)
}

#[derive(Debug, thiserror::Error)]
pub enum JsonMinifyError {
    #[error("invalid json: {0}")]
    Invalid(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_json_sink_bounds_staged_data_and_propagates_storage_errors() {
        let value = "x".repeat(3 * SCAN_CHUNK_BYTES);
        let exact = serde_json::to_vec(&value).unwrap();
        let mut output = Vec::new();
        assert!(write_json_to_limited_checked(&value, exact.len(), &mut output, || false).unwrap());
        assert_eq!(output, exact);

        output.clear();
        let mut polls = 0;
        assert!(
            !write_json_to_limited_checked(&value, exact.len(), &mut output, || {
                polls += 1;
                polls > 1
            })
            .unwrap()
        );
        assert_eq!(output, exact[..SCAN_CHUNK_BYTES]);

        output.clear();
        assert!(
            !write_json_to_limited_checked(&value, exact.len() - 1, &mut output, || false).unwrap()
        );
        assert!(output.len() < exact.len());

        struct FailingDisk;
        impl Write for FailingDisk {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::TimedOut.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            write_json_to_limited_checked(&value, exact.len(), FailingDisk, || false)
                .unwrap_err()
                .io_error_kind(),
            Some(io::ErrorKind::TimedOut)
        );
    }

    #[test]
    fn checked_writer_does_not_finish_a_single_large_literal_after_cancellation() {
        let long = vec![b'x'; 3 * SCAN_CHUNK_BYTES];
        let mut polls = 0;
        let mut writer = CheckedWriter {
            output: Vec::new(),
            until_poll: 0,
            remaining: usize::MAX,
            stopped: false,
            expired: || {
                polls += 1;
                polls > 1
            },
        };
        let result = writer.write_all(&long);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(writer.output, long[..SCAN_CHUNK_BYTES]);
    }

    #[test]
    fn budgeted_minification_keeps_literal_bytes_across_scan_chunks() {
        let prefix = br#"{ "s" : ""#;
        let padding = vec![b'x'; SCAN_CHUNK_BYTES - prefix.len() - 1];
        let input = [
            prefix.as_slice(),
            &padding,
            br#"\" inside", "n": -0.0, "n": 1e3 }"#,
        ]
        .concat();
        let expected = [
            br#"{"s":""#.as_slice(),
            &padding,
            br#"\" inside","n":-0.0,"n":1e3}"#,
        ]
        .concat();
        assert_eq!(
            minify_json_checked(&input, || false).unwrap().unwrap(),
            expected
        );
    }

    #[test]
    fn minification_never_repairs_invalid_input() {
        for invalid in [
            b"1 2".as_slice(),
            b"{\"s\":\"\xff\"}",
            br#"{"s":""#,
            br#"{"s":"\uD800"}"#,
            br#"{"\uD800":0}"#,
            br#"{"n":1e999}"#,
            b"[1,]",
        ] {
            assert!(matches!(
                minify_json(invalid),
                Err(JsonMinifyError::Invalid(_))
            ));
            for spaces in [0, SCAN_CHUNK_BYTES + 1] {
                let mut input = vec![b' '; spaces];
                input.extend_from_slice(invalid);
                assert!(matches!(
                    minify_json_checked(&input, || false),
                    Err(JsonMinifyError::Invalid(_))
                ));
            }
        }
    }

    #[test]
    fn cancelled_json_scan_never_returns_partial_bytes() {
        let input = format!(r#"{{ "value" : "{}" }}"#, "x".repeat(4 * SCAN_CHUNK_BYTES));
        let mut checks = 0;
        assert!(
            minify_json_checked(input.as_bytes(), || {
                checks += 1;
                checks >= 4
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn cancelled_json_validation_does_not_return_a_value() {
        let input = format!(r#"{{ "value" : "{}" }}"#, "x".repeat(4 * SCAN_CHUNK_BYTES));
        let mut checks = 0;
        assert!(
            parse_json_checked(input.as_bytes(), || {
                checks += 1;
                checks == 3
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn minified_output_is_still_valid_json() {
        let input = br#"{ "a" : [1, 2, 3], "b" : { "c" : null } }"#;
        let out = minify_json(input).unwrap();

        let original: serde_json::Value = serde_json::from_slice(input).unwrap();
        let minified: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(original, minified);
    }

    #[test]
    fn key_order_is_preserved_byte_for_byte() {
        let input = b"{\"b\": 1, \"a\": 2}";
        let out = minify_json(input).unwrap();
        // Must be exactly this - NOT reordered to {"a":2,"b":1}.
        assert_eq!(out, b"{\"b\":1,\"a\":2}");
    }

    #[test]
    fn duplicate_keys_are_not_deduplicated() {
        // `minify_json` is a lexical whitespace strip, not a parser: it does not
        // deduplicate repeated keys. Collapsing duplicate keys into a single entry is
        // the responsibility of whoever later parses these bytes into a map.
        let input = b"{\"a\": 1, \"a\": 2}";
        let out = minify_json(input).unwrap();
        assert_eq!(out, b"{\"a\":1,\"a\":2}");
    }

    #[test]
    fn string_content_and_escapes_survive_byte_for_byte() {
        // `br#"..."#` is a raw byte string literal: every backslash below is a literal
        // source byte (a JSON newline escape, an escaped quote, an escaped backslash,
        // and a six-character JSON unicode escape sequence), not a Rust string escape.
        // They must reach the output completely unchanged - the transform never
        // decodes or re-encodes them.
        let input: &[u8] = br#"{"s": "line1\nline2 \"quoted\" back\\slash unicode\u00e9"}"#;
        let out = minify_json(input).unwrap();
        assert_eq!(
            out,
            br#"{"s":"line1\nline2 \"quoted\" back\\slash unicode\u00e9"}"#.to_vec()
        );
    }

    #[test]
    fn number_spelling_is_never_renormalized() {
        let input = b"{ \"x\" : 1.0 , \"y\" : 1e10 }";
        let out = minify_json(input).unwrap();
        let out_str = std::str::from_utf8(&out).unwrap();
        assert_eq!(out_str, "{\"x\":1.0,\"y\":1e10}");
        assert!(out_str.contains("1.0"));
        assert!(out_str.contains("1e10"));
        assert!(!out_str.contains("10000000000"));
    }

    #[test]
    fn non_utf8_input_is_rejected() {
        let input: &[u8] = &[0xFF, 0xFE, 0x00];
        let err = minify_json(input).unwrap_err();
        assert!(matches!(err, JsonMinifyError::Invalid(_)));
    }

    #[test]
    fn empty_input_returns_empty_output_not_an_error() {
        let out = minify_json(b"").unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn unterminated_string_is_rejected() {
        let input = b"{\"a\": \"b";
        let err = minify_json(input).unwrap_err();
        assert!(matches!(err, JsonMinifyError::Invalid(_)));
    }

    #[test]
    fn minify_is_idempotent_on_whitespace_heavy_nested_input() {
        let input =
            b"{\n  \"outer\" : {\n    \"list\" : [ 1,  2,\t3 ],\n    \"s\" : \"a\\tb\"\n  }\n}\n";
        let once = minify_json(input).unwrap();
        let twice = minify_json(&once).unwrap();
        assert_eq!(once, twice);
    }
}
