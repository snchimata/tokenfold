//! `secret_redaction` (canonical transform id: `"secret_redaction"`): a mandatory safety
//! preprocessor that scans text for common enterprise secret shapes (JWTs, API keys, AWS
//! access key IDs, basic-auth-in-URL credentials, bearer tokens, and PEM private keys) and replaces
//! each match with a fixed marker without echoing the secret's actual value.
//!
//! This module implements only the pure scan-and-replace behavior. The policy wiring that
//! makes `secret_redaction` non-disableable lives elsewhere (see `CompressionPolicyBuilder`
//! in `budget.rs`).
//!
//! All patterns run on Rust's `regex` crate, whose matching engine is provably linear-time in
//! the length of the input (no backtracking), which is why it is the only regex engine
//! permitted in this file's problem space — see `deny.toml` at the workspace root.

use regex::Regex;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::OnceLock;

/// Result of running [`redact`] over a byte buffer.
pub struct RedactionOutcome {
    /// The redacted text, re-encoded as bytes.
    pub bytes: Vec<u8>,
    /// Total number of secret matches replaced across all patterns.
    pub redacted_count: usize,
}

fn jwt_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+")
            .expect("jwt_pattern regex is a fixed valid literal")
    })
}

fn api_key_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Keep matching legacy sk- keys anywhere, but require a boundary for the wider shapes.
        Regex::new(concat!(
            r"(?:(?-u:\b)(?:sk-|ghp_|github_pat_)[A-Za-z0-9][A-Za-z0-9_-]{19}",
            r"|sk-[A-Za-z0-9]{20})[A-Za-z0-9_-]*",
        ))
        .expect("api_key_pattern regex is a fixed valid literal")
    })
}

fn private_key_matches(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Match raw or JSON-escaped lines, but never cross a JSON string boundary.
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"-----BEGIN ((?:[A-Z0-9]+(?:[ -][A-Z0-9]+)* )?PRIVATE KEY)-----[ \t]*(?:\r?\n|\\r\\n|\\n)",
            r"(?:(?:(?:[A-Za-z0-9+/= \t]|\\[/t])*|(?:Proc-Type|DEK-Info):[A-Za-z0-9, \t-]*)(?:\r?\n|\\r\\n|\\n))*",
            r"(?:[ \t]|\\t)*-----END ((?:[A-Z0-9]+(?:[ -][A-Z0-9]+)* )?PRIVATE KEY)-----",
        ))
        .expect("private key regex is a fixed valid literal")
    })
    .captures_iter(text)
    .filter_map(|capture| {
        let (_, [begin, end]) = capture.extract();
        if begin == end { capture.get(0) } else { None }
    })
}

fn aws_key_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:AKIA|ASIA)[0-9A-Z]{16}")
            .expect("aws_key_pattern regex is a fixed valid literal")
    })
}

fn basic_auth_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(https?://)[^:/\s@]+:[^@/\s]+@")
            .expect("basic_auth_pattern regex is a fixed valid literal")
    })
}

fn bearer_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)Bearer\s+[A-Za-z0-9\-._~+/]+=*")
            .expect("bearer_pattern regex is a fixed valid literal")
    })
}

/// Cheaply tests whether any known secret pattern matches `input`, without allocating a
/// redacted copy. Used by `retrieval_store` to gate what may ever be persisted: nothing that
/// would be redacted by [`redact`] is eligible for storage.
pub fn contains_secret(input: &[u8]) -> bool {
    let text = String::from_utf8_lossy(input);
    jwt_pattern().is_match(&text)
        || api_key_pattern().is_match(&text)
        || aws_key_pattern().is_match(&text)
        || basic_auth_pattern().is_match(&text)
        || bearer_pattern().is_match(&text)
        || private_key_matches(&text).next().is_some()
}

/// Screen escaped keys and values separately, including duplicate keys that a map would discard.
pub(crate) fn contains_storage_secret(input: &[u8]) -> bool {
    if contains_secret(input) {
        return true;
    }
    if !input.contains(&b'\\') || !input.contains(&b'"') {
        return false;
    }
    static QUOTED: OnceLock<Regex> = OnceLock::new();
    let quoted = QUOTED
        .get_or_init(|| Regex::new(r#""(?:[^"\\]|\\.)*""#).expect("fixed JSON string pattern"));
    quoted.find_iter(&String::from_utf8_lossy(input)).any(|m| {
        let literal = m.as_str();
        literal.contains('\\')
            && serde_json::from_str::<String>(literal)
                .is_ok_and(|decoded| contains_secret(decoded.as_bytes()))
    })
}

/// Scans `input` (treated as best-effort UTF-8 via lossy conversion) for known secret shapes
/// and replaces each match with a marker identifying the kind of secret found. Returns the
/// redacted bytes plus a count of total replacements made.
///
/// This is a best-effort safety net, not a strict parser: invalid UTF-8 in `input` is handled
/// via `String::from_utf8_lossy`, which substitutes the standard replacement character for any
/// invalid byte sequences before the patterns below are applied.
pub fn redact(input: &[u8]) -> RedactionOutcome {
    redact_inner(input, false, MaskStyle::Typed)
}

/// Scan with the same rules as `redact`, but keep invalid UTF-8 outside masked spans.
pub fn redact_preserving_bytes(input: &[u8]) -> RedactionOutcome {
    redact_inner(input, true, MaskStyle::Typed)
}

#[derive(Clone, Copy)]
enum MaskStyle {
    Typed,
    ByteBounded,
    Compact,
}

/// The output pipeline cannot expand a match merely to label its credential type.
pub(crate) fn redact_payload(input: &[u8], compact: bool) -> RedactionOutcome {
    let style = if compact {
        MaskStyle::Compact
    } else {
        MaskStyle::ByteBounded
    };
    redact_inner(input, true, style)
}

fn redact_inner(input: &[u8], preserve_bytes: bool, style: MaskStyle) -> RedactionOutcome {
    let mut text = String::from_utf8_lossy(input).into_owned();
    let mut redacted_count = 0usize;
    let mut original = (preserve_bytes && text.as_bytes() != input).then_some(Cow::Borrowed(input));
    macro_rules! replace {
        ($ranges:expr, $marker:literal, $compact:literal) => {
            if let Some((masked, count)) = replace_masks(
                original.as_deref().unwrap_or(text.as_bytes()),
                original.is_some(),
                $ranges,
                |len| match style {
                    MaskStyle::Typed => $marker,
                    MaskStyle::ByteBounded if $marker.len() <= len => $marker,
                    MaskStyle::ByteBounded | MaskStyle::Compact => $compact,
                },
            ) {
                drop(text);
                match String::from_utf8(masked) {
                    Ok(masked) => {
                        text = masked;
                        original = None;
                    }
                    Err(error) => {
                        let bytes = error.into_bytes();
                        text = String::from_utf8_lossy(&bytes).into_owned();
                        original = Some(Cow::Owned(bytes));
                    }
                }
                redacted_count += count;
            }
        };
    }
    replace!(
        private_key_matches(&text).map(|m| m.range()),
        "[REDACTED:private_key]",
        "*"
    );
    replace!(
        jwt_pattern().find_iter(&text).map(|m| m.range()),
        "[REDACTED:jwt]",
        "*"
    );
    replace!(
        api_key_pattern().find_iter(&text).map(|m| m.range()),
        "[REDACTED:api_key]",
        "*"
    );
    replace!(
        aws_key_pattern().find_iter(&text).map(|m| m.range()),
        "[REDACTED:aws_key]",
        "*"
    );
    // Retain the scheme. A colon in the mask would match basic auth again.
    replace!(
        basic_auth_pattern()
            .captures_iter(&text)
            .map(|c| c.get(1).unwrap().end()..c.get(0).unwrap().end()),
        "[REDACTED-BASIC-AUTH]@",
        "*@"
    );
    replace!(
        bearer_pattern().find_iter(&text).map(|m| m.range()),
        "Bearer [REDACTED:bearer_token]",
        "Bearer *"
    );

    RedactionOutcome {
        bytes: original.map_or_else(|| text.into_bytes(), Cow::into_owned),
        redacted_count,
    }
}

// Match boundaries are monotonically increasing UTF-8 offsets into the lossy
// view. Project them back with one cursor, not a table proportional to bad bytes.
fn original_offsets(input: &[u8]) -> impl FnMut(usize) -> usize + '_ {
    let mut chunks = input
        .utf8_chunks()
        .scan((0, 0), |(raw, lossy), chunk| {
            *raw += chunk.valid().len() + chunk.invalid().len();
            *lossy += chunk.valid().len();
            if !chunk.invalid().is_empty() {
                *lossy += char::REPLACEMENT_CHARACTER.len_utf8();
            }
            Some((*lossy, *lossy - *raw))
        })
        .peekable();
    let mut extra = 0;
    move |offset| {
        while let Some((_, delta)) = chunks.next_if(|(end, _)| *end <= offset) {
            extra = delta;
        }
        offset - extra
    }
}

fn replace_masks(
    bytes: &[u8],
    project_offsets: bool,
    ranges: impl Iterator<Item = Range<usize>>,
    marker: impl Fn(usize) -> &'static str,
) -> Option<(Vec<u8>, usize)> {
    let mut ranges = ranges.peekable();
    ranges.peek()?;
    let mut original_offset = project_offsets.then(|| original_offsets(bytes));
    let mut masked = Vec::with_capacity(bytes.len());
    let mut end = 0;
    let mut count = 0;
    for range in ranges {
        let start = original_offset
            .as_mut()
            .map_or(range.start, |offset| offset(range.start));
        masked.extend_from_slice(&bytes[end..start]);
        end = original_offset
            .as_mut()
            .map_or(range.end, |offset| offset(range.end));
        masked.extend_from_slice(marker(end - start).as_bytes());
        count += 1;
    }
    masked.extend_from_slice(&bytes[end..]);
    Some((masked, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_preserving_redaction_keeps_only_unmatched_invalid_sequences() {
        let input = b"\xff real \xef\xbf\xbd sk-TESTONLY0123456789abcdefghijkl and https://user:\xfe@example.test \xf0\x9f";
        let expected = b"\xff real \xef\xbf\xbd [REDACTED:api_key] and https://[REDACTED-BASIC-AUTH]@example.test \xf0\x9f";
        let redaction = redact_preserving_bytes(input);
        assert_eq!(redaction.bytes, expected);
        assert_eq!(redaction.redacted_count, 2);
        assert_eq!(redact_preserving_bytes(expected).bytes, expected);
        assert_eq!(redact_preserving_bytes(b"x\xffy").bytes, b"x\xffy");
    }

    #[test]
    fn byte_preserving_redaction_scans_a_long_invalid_prefix_before_a_match() {
        let mut input = vec![0xff; 64 * 1024];
        input.extend_from_slice(b" sk-TESTONLY0123456789abcdefghijkl");
        let redaction = redact_preserving_bytes(&input);
        assert_eq!(redaction.redacted_count, 1);
        assert_eq!(&redaction.bytes[..64 * 1024], &input[..64 * 1024]);
        assert_eq!(&redaction.bytes[64 * 1024..], b" [REDACTED:api_key]");
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack.len() >= needle.len()
            && haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn jwt_token_is_redacted() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dQw4w9WgXcQ";
        let input = format!("Authorization header carried: {jwt} in the clear");
        let outcome = redact(input.as_bytes());
        let output = String::from_utf8(outcome.bytes).unwrap();

        assert!(!output.contains(jwt));
        assert!(output.contains("[REDACTED:jwt]"));
        assert!(outcome.redacted_count > 0);
    }

    #[test]
    fn openai_api_key_is_redacted() {
        let key = "sk-ABCDEFGHIJ1234567890abcdefgh";
        let input = format!("OPENAI_API_KEY={key}");
        let outcome = redact(input.as_bytes());
        let output = String::from_utf8(outcome.bytes).unwrap();

        assert!(!output.contains(key));
        assert!(output.contains("[REDACTED:api_key]"));
        assert!(outcome.redacted_count > 0);
    }

    #[test]
    fn credentials_are_screened_and_fully_redacted() {
        for key in [
            "sk-abcdefghijklmnopqrstuv-test",
            "sk-ant-api03-synthetic_example-ant-key",
            "sk-proj-synthetic_example-project-key",
            "ghp_synthetic_example_personal_access_token",
            "github_pat_synthetic_example_fine_grained_token",
        ] {
            let input = format!("key={key}; done");
            assert!(contains_secret(input.as_bytes()), "missed {key}");
            let outcome = redact(input.as_bytes());
            assert_eq!(outcome.bytes, b"key=[REDACTED:api_key]; done", "{key}");
            assert_eq!(outcome.redacted_count, 1);
            assert!(!contains_secret(&outcome.bytes));
        }
    }

    #[test]
    fn hyphenated_task_slug_is_not_an_api_key() {
        let input = b"task-enable-background-indexing";
        assert!(!contains_secret(input));
        assert_eq!(redact(input).bytes, input);
    }

    #[test]
    fn pem_private_keys_are_screened_and_redacted_without_changing_surrounding_text() {
        let input =
            b"before\n-----BEGIN PRIVATE KEY-----\nU1lOVEhFVElD\n-----END PRIVATE KEY-----\n\
                      -----BEGIN RSA PRIVATE KEY-----\r\nProc-Type: 4,ENCRYPTED\r\n\
                      DEK-Info: AES-256-CBC,0123456789ABCDEF\r\n\r\n\
                      U1lOVEhFVElD\r\n-----END RSA PRIVATE KEY-----\r\nafter";
        assert!(contains_secret(input));
        let outcome = redact(input);
        assert_eq!(
            outcome.bytes,
            b"before\n[REDACTED:private_key]\n[REDACTED:private_key]\r\nafter"
        );
        assert_eq!(outcome.redacted_count, 2);
        assert!(!contains_secret(&outcome.bytes));
    }

    #[test]
    fn pem_screen_preserves_json_string_boundaries() {
        let input = br#"{"key":"-----BEGIN OPENSSH PRIVATE KEY-----\nU1lO\/EhFVElD\n-----END OPENSSH PRIVATE KEY-----","status":"ok"}"#;
        assert!(contains_secret(input));
        let outcome = redact(input);
        assert_eq!(
            outcome.bytes,
            br#"{"key":"[REDACTED:private_key]","status":"ok"}"#
        );
        assert_eq!(outcome.redacted_count, 1);

        let separate_fields =
            br#"{"a":"-----BEGIN PRIVATE KEY-----\n","b":"\n-----END PRIVATE KEY-----"}"#;
        assert!(!contains_secret(separate_fields));
        assert_eq!(redact(separate_fields).bytes, separate_fields);
    }

    #[test]
    fn indented_pem_private_key_is_screened_and_redacted() {
        let input = b"key: |\n  -----BEGIN PRIVATE KEY-----\n  U1lOVEhFVElD\n  -----END PRIVATE KEY-----\nstatus: ok";
        assert!(contains_secret(input));
        assert_eq!(
            redact(input).bytes,
            b"key: |\n  [REDACTED:private_key]\nstatus: ok"
        );
    }

    #[test]
    fn pem_screen_leaves_public_keys_and_mismatched_boundaries_alone() {
        for input in [
            "-----BEGIN PUBLIC KEY-----\nU1lOVEhFVElD\n-----END PUBLIC KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----\nU1lOVEhFVElD\n-----END EC PRIVATE KEY-----",
            "key=sk-example token=ghp_example note=github_pat_example",
        ] {
            assert!(!contains_secret(input.as_bytes()));
            assert_eq!(redact(input.as_bytes()).bytes, input.as_bytes());
        }
    }

    #[test]
    fn aws_access_key_is_redacted() {
        // AKIAIOSFODNN7EXAMPLE is AWS's own published documentation placeholder key, not a
        // real credential: https://docs.aws.amazon.com/IAM/latest/UserGuide/id_credentials_access-keys.html
        let key = "AKIAIOSFODNN7EXAMPLE";
        let input = format!("AWS_ACCESS_KEY_ID={key}");
        let outcome = redact(input.as_bytes());
        let output = String::from_utf8(outcome.bytes).unwrap();

        assert!(!output.contains(key));
        assert!(output.contains("[REDACTED:aws_key]"));
        assert!(outcome.redacted_count > 0);
    }

    #[test]
    fn temporary_aws_access_key_is_redacted() {
        // ASIA is AWS's prefix for temporary (STS) access key IDs, AKIA for
        // long-term ones; both are the same secret shape to this scanner.
        let key = "ASIAIOSFODNN7EXAMPLE";
        let input = format!("AWS_ACCESS_KEY_ID={key}");
        assert!(contains_secret(input.as_bytes()));
        let outcome = redact(input.as_bytes());
        let output = String::from_utf8(outcome.bytes).unwrap();

        assert_eq!(output, "AWS_ACCESS_KEY_ID=[REDACTED:aws_key]");
        assert_eq!(outcome.redacted_count, 1);
    }

    #[test]
    fn basic_auth_in_url_is_redacted() {
        let input = "see https://alice:hunter2@example.com/path for details";
        let outcome = redact(input.as_bytes());
        let output = String::from_utf8(outcome.bytes).unwrap();

        assert!(!output.contains("alice:hunter2"));
        assert!(output.contains("example.com/path"));
        assert!(output.contains("[REDACTED-BASIC-AUTH]"));
        assert!(outcome.redacted_count > 0);
    }

    #[test]
    fn redacting_already_redacted_basic_auth_output_finds_no_further_matches() {
        // Regression test for the marker self-match bug: the basic-auth marker must not
        // contain a colon, or "scheme://MARKER@" would look like another credential to the
        // same pattern on a second pass.
        let input = "see https://alice:hunter2@example.com/path for details";
        let once = redact(input.as_bytes());
        let twice = redact(&once.bytes);
        assert_eq!(twice.redacted_count, 0);
        assert_eq!(once.bytes, twice.bytes);
    }

    #[test]
    fn bearer_token_is_redacted() {
        let input = "Authorization: Bearer abcDEF123.token-value";
        let outcome = redact(input.as_bytes());
        let output = String::from_utf8(outcome.bytes).unwrap();

        assert!(!output.contains("abcDEF123.token-value"));
        assert!(output.contains("Bearer [REDACTED:bearer_token]"));
        assert!(outcome.redacted_count > 0);
    }

    /// Regression canary: this input is the kind of string that pathologically stalls a
    /// backtracking regex engine (e.g. `(a+)+` / naive nested-quantifier patterns) because it
    /// almost-but-never-quite matches, forcing exponential blowup. It is not a real
    /// vulnerability test — Rust's `regex` crate guarantees linear-time matching regardless of
    /// pattern shape — but it proves the redaction path stays on that guaranteed-linear-time
    /// engine and never regresses onto a backtracking one.
    #[test]
    fn redos_canary_completes_within_time_budget() {
        let long_run_of_a = "a".repeat(40_000);
        let start = std::time::Instant::now();
        let outcome = redact(long_run_of_a.as_bytes());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(outcome.redacted_count, 0);

        let nested_quantifier_bait = "a".repeat(20_000) + "!";
        let start = std::time::Instant::now();
        let outcome = redact(nested_quantifier_bait.as_bytes());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(outcome.redacted_count, 0);
    }

    #[test]
    fn contains_secret_matches_the_same_inputs_redact_would_change() {
        assert!(contains_secret(b"AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE"));
        assert!(contains_secret(
            b"Authorization: Bearer abcDEF123.token-value"
        ));
        assert!(!contains_secret(
            b"just a normal log line, nothing sensitive"
        ));
    }

    #[test]
    fn text_with_no_secrets_is_returned_unchanged() {
        let input = b"just a normal log line with nothing sensitive in it at all.";
        let outcome = redact(input);

        assert_eq!(outcome.bytes, input.to_vec());
        assert_eq!(outcome.redacted_count, 0);
    }

    #[test]
    fn redacted_output_never_contains_literal_secret_bytes() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dQw4w9WgXcQ";
        let api_key = "sk-ABCDEFGHIJ1234567890abcdefgh";
        let input = format!("jwt={jwt} key={api_key}");
        let outcome = redact(input.as_bytes());

        assert!(!contains_subslice(&outcome.bytes, jwt.as_bytes()));
        assert!(!contains_subslice(&outcome.bytes, api_key.as_bytes()));
    }
}
