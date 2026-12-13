//! `log_field_fold` transform (canonical id `"log_field_fold"`, v1.3.0).
//!
//! Content-aware, **losslessly reversible** structural compression for line-oriented text
//! (`InputFormat::PlainText` / `CommandOutput`). It is the log-line analogue of
//! [`json_field_fold`](super::json_fold): where that folds arrays of homogeneous *objects* by
//! emitting each repeated key once, this folds runs of *templated* log lines by emitting each
//! repeated line **template** once.
//!
//! Most log lines share a fixed skeleton and vary only in a few fields (timestamps, ids, counts):
//!
//! ```text
//! 2026-07-01T10:05:11Z req=req-0311 status=200 ms=41
//! 2026-07-01T10:05:12Z req=req-0312 status=200 ms=44
//! ```
//!
//! Replacing only the digit runs or `0x…` hex literals that vary within a shared skeleton
//! yields one shared template `2026-07-01T10:05:\x00Z req=req-\x00 status=200 ms=\x00`
//! plus a per-line tuple of the captured values. The fold emits every distinct template once and
//! a compact row per original line (`template_id` + its captured values), so the skeleton text is
//! paid for once instead of per line — a large win on repetitive logs, unlike
//! [`log_compaction`](super::logs) which only collapses *identical adjacent* lines.
//!
//! It is a pure structural rewrite: `unfold_log` reconstructs the original bytes exactly, and the
//! pipeline gates adoption on that round-trip ([`round_trips`]) — a fold that would ever lose data
//! (or a genuine input that happens to look like our framing) is rolled back rather than emitted.

/// Canonical transform id, as registered with the pipeline.
pub const TRANSFORM_ID: &str = "log_field_fold";

/// Semantic version of this transform's output behavior.
pub const TRANSFORM_VERSION: &str = "1.3.0";

/// First line of the folded blob. Collision-unlikely in real logs; any actual collision is caught
/// by the pipeline's round-trip safety gate, so it never corrupts data.
const HEADER: &str = "__tf_logfold1__";

/// Placeholder standing in for a captured variable token inside a template.
const PH: char = '\u{0}';

/// Keep the public transform's existing three-line minimum.
pub(crate) const MIN_LINES: usize = 3;

use regex::Regex;
use std::sync::OnceLock;

/// Matches a maximal variable token: a `0x…` hex literal or a run of decimal digits. Linear-time
/// (no backtracking); see `deny.toml`.
fn var_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"0x[0-9a-fA-F]+|[0-9]+").expect("var_pattern is a valid literal"))
}

/// Replaces each variable token in `segment` with [`PH`], returning the template and the captured
/// tokens in left-to-right order. `caps` never contain [`PH`], `\n`, or spaces (the pattern only
/// matches `[0-9a-fA-F]`/`x`), which keeps the row serialization below unambiguous.
fn templatize<'a>(
    segment: &'a str,
    expired: &mut impl FnMut() -> bool,
) -> Option<(String, Vec<&'a str>)> {
    let re = var_pattern();
    let mut template = String::with_capacity(segment.len());
    let mut caps = Vec::new();
    let mut last = 0;
    for (index, m) in re.find_iter(segment).enumerate() {
        if index % 64 == 0 && expired() {
            return None;
        }
        template.push_str(&segment[last..m.start()]);
        template.push(PH);
        caps.push(m.as_str());
        last = m.end();
    }
    template.push_str(&segment[last..]);
    Some((template, caps))
}

/// Folds runs of templated lines in `input` into a header + a JSON array of distinct templates +
/// one compact row (`template_id` then captured values) per original line. Returns `input`
/// unchanged when folding cannot help (too few lines, no shared templates, or a line contains the
/// placeholder char). Never panics.
pub fn fold_log(input: &str) -> String {
    fold_log_checked(input, MIN_LINES, || false).expect("unlimited log fold cannot expire")
}

/// Returns no candidate if the budget expires during a line or row checkpoint.
pub(crate) fn fold_log_checked(
    input: &str,
    min_lines: usize,
    mut expired: impl FnMut() -> bool,
) -> Option<String> {
    if expired() {
        return None;
    }
    if input.is_empty() || input.contains(PH) {
        return Some(input.to_string());
    }
    // split_inclusive keeps each line's trailing '\n' as part of the segment, so reassembly is
    // byte-exact (CRLF, blank lines, and a missing final newline are all preserved).
    let segments = input.split_inclusive('\n');
    if segments.clone().take(min_lines).count() < min_lines {
        return Some(input.to_string());
    }

    let mut templates: Vec<String> = Vec::new();
    let mut ids: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut columns: Vec<(usize, Vec<bool>)> = Vec::new();
    let mut rows: Vec<(usize, Vec<&str>)> = Vec::new();
    for seg in segments {
        if expired() {
            return None;
        }
        let (template, caps) = templatize(seg, &mut expired)?;
        let id = if let Some(&id) = ids.get(&template) {
            let (first, varying) = &mut columns[id];
            for (index, cap) in caps.iter().enumerate() {
                if index % 64 == 0 && expired() {
                    return None;
                }
                varying[index] |= *cap != rows[*first].1[index];
            }
            id
        } else {
            let id = templates.len();
            ids.insert(template.clone(), id);
            templates.push(template);
            columns.push((rows.len(), vec![false; caps.len()]));
            id
        };
        rows.push((id, caps));
    }

    // Only worth it if templates are actually shared (skeleton text amortizes). If every line is
    // its own template there is nothing to save; let the pipeline keep the original.
    if templates.len() >= rows.len() {
        return Some(input.to_string());
    }

    // Keep constant fields in the template, including all identifiers in a one-off diagnostic.
    for (template, (first, varying)) in templates.iter_mut().zip(&columns) {
        if expired() {
            return None;
        }
        if varying.iter().all(|&varies| varies) {
            continue;
        }
        let mut parts = template.split(PH);
        let mut shared = parts.next()?.to_owned();
        for (index, part) in parts.enumerate() {
            if index % 64 == 0 && expired() {
                return None;
            }
            if varying[index] {
                shared.push(PH);
            } else {
                shared.push_str(rows[*first].1[index]);
            }
            shared.push_str(part);
        }
        *template = shared;
    }

    let mut out = String::with_capacity(input.len() / 2);
    out.push_str(HEADER);
    out.push('\n');
    out.push_str(&serde_json::to_string(&templates).expect("Vec<String> always serializes"));
    for (id, caps) in &rows {
        if expired() {
            return None;
        }
        out.push('\n');
        out.push_str(&id.to_string());
        for (index, cap) in caps.iter().enumerate() {
            if index % 64 == 0 && expired() {
                return None;
            }
            if columns[*id].1[index] {
                out.push(' ');
                out.push_str(cap);
            }
        }
    }
    Some(out)
}

/// Inverse of [`fold_log`]: expands a folded blob back to the original text. Returns `input`
/// unchanged if it is not a well-formed folded blob (so a genuine log that merely starts with the
/// header is not mangled — the pipeline's [`round_trips`] gate makes that safe either way).
pub fn unfold_log(input: &str) -> String {
    match try_unfold(input, &mut || false) {
        Some(s) => s,
        None => input.to_string(),
    }
}

fn try_unfold(input: &str, expired: &mut impl FnMut() -> bool) -> Option<String> {
    let mut out = String::new();
    write_unfolded(input, expired, |part, _| {
        out.push_str(part);
        Some(())
    })?;
    Some(out)
}

pub(crate) fn unfold_log_limited(input: &str, max_bytes: usize) -> Option<String> {
    if input.len() > max_bytes {
        return None;
    }
    let mut out = String::new();
    let mut overflow = false;
    let result = write_unfolded(input, &mut || false, |part, _| {
        if part.len() > max_bytes - out.len() {
            overflow = true;
            return None;
        }
        out.push_str(part);
        Some(())
    });
    if overflow {
        None
    } else {
        Some(result.map_or_else(|| input.to_owned(), |()| out))
    }
}

pub(crate) fn unfold_log_frame_checked(
    input: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, crate::TokenFoldError> {
    let mut out = Vec::new();
    let mut overflow = false;
    let complete = write_unfolded(input, &mut expired, |part, check| {
        if part.len() > limit - out.len() {
            overflow = true;
            return None;
        }
        for chunk in part.as_bytes().chunks(INVERSE_CHUNK_BYTES) {
            if check() {
                return None;
            }
            out.extend_from_slice(chunk);
        }
        Some(())
    });
    if overflow || expired() {
        Ok(None)
    } else if complete.is_some() {
        Ok(Some(out))
    } else {
        Err(crate::TokenFoldError::InvalidInput(
            "invalid mixed log frame".into(),
        ))
    }
}

const INVERSE_CHUNK_BYTES: usize = 4096;

/// Like splitting on one ASCII delimiter, including an empty final part.
fn next_part<'a>(
    remaining: &mut Option<&'a str>,
    delimiter: u8,
    expired: &mut impl FnMut() -> bool,
) -> Option<&'a str> {
    let text = remaining.take()?;
    for (index, chunk) in text.as_bytes().chunks(INVERSE_CHUNK_BYTES).enumerate() {
        if expired() {
            return None;
        }
        if let Some(at) = chunk.iter().position(|&byte| byte == delimiter) {
            let at = index * INVERSE_CHUNK_BYTES + at;
            *remaining = Some(&text[at + 1..]);
            return Some(&text[..at]);
        }
    }
    Some(text)
}

fn row_id(value: &str, expired: &mut impl FnMut() -> bool) -> Option<usize> {
    // Accept the same unsigned decimal syntax as usize::from_str.
    let digits = value.strip_prefix('+').unwrap_or(value);
    if digits.is_empty() {
        return None;
    }
    let mut id = 0usize;
    for chunk in digits.as_bytes().chunks(INVERSE_CHUNK_BYTES) {
        if expired() {
            return None;
        }
        for &byte in chunk {
            let digit = byte.wrapping_sub(b'0');
            if digit > 9 {
                return None;
            }
            id = id.checked_mul(10)?.checked_add(usize::from(digit))?;
        }
    }
    Some(id)
}

fn write_unfolded<F: FnMut() -> bool>(
    input: &str,
    expired: &mut F,
    mut append: impl FnMut(&str, &mut F) -> Option<()>,
) -> Option<()> {
    let mut lines = Some(input.strip_prefix(HEADER)?.strip_prefix('\n')?);
    let header = next_part(&mut lines, b'\n', expired)?;
    let templates: Vec<String> =
        super::json::read_json_checked(header.as_bytes(), &mut *expired).ok()??;
    while lines.is_some() {
        let mut caps = Some(next_part(&mut lines, b'\n', expired)?);
        let id = row_id(next_part(&mut caps, b' ', expired)?, expired)?;
        let mut parts = Some(templates.get(id)?.as_str());
        // Interleave the template's constant segments with the captured values. The number of
        // placeholders must equal the number of captures, else this isn't our framing.
        while parts.is_some() {
            append(next_part(&mut parts, PH as u8, expired)?, expired)?;
            if parts.is_some() {
                append(next_part(&mut caps, b' ', expired)?, expired)?;
            }
        }
        if caps.is_some() {
            return None; // more captures than placeholders → malformed
        }
    }
    (!expired()).then_some(())
}

/// True iff unfolding `after` reproduces `before` exactly. The pipeline's safety gate for this
/// transform — folding is only adopted when this holds.
pub fn round_trips(before: &[u8], after: &[u8]) -> bool {
    round_trips_checked(before, after, || false)
}

pub(crate) fn round_trips_checked(
    before: &[u8],
    after: &[u8],
    mut expired: impl FnMut() -> bool,
) -> bool {
    if expired() {
        return false;
    }
    let Ok(after_s) = std::str::from_utf8(after) else {
        return false;
    };
    round_trips_text_checked(before, after_s, expired)
}

/// Stream the inverse proof when the candidate is already known to be UTF-8.
#[doc(hidden)]
pub fn round_trips_text_checked(
    before: &[u8],
    after: &str,
    mut expired: impl FnMut() -> bool,
) -> bool {
    // A cancelled scan must not be reinterpreted as malformed literal input.
    let mut cancelled = false;
    let mut check = || {
        cancelled = cancelled || expired();
        cancelled
    };
    let mut remaining = before;
    let mut matches = true;
    let result = write_unfolded(after, &mut check, |part, check| {
        if matches {
            matches = remaining
                .split_at_checked(part.len())
                .is_some_and(|(prefix, rest)| {
                    remaining = rest;
                    bytes_match(prefix, part.as_bytes(), check)
                });
        }
        // Even after a mismatch, finish checking the grammar: a genuinely malformed frame
        // decodes as literal text, whereas a well-formed frame never does.
        (!check()).then_some(())
    });
    !check()
        && match result {
            Some(()) => matches && remaining.is_empty(),
            None => bytes_match(before, after.as_bytes(), &mut check),
        }
}

fn bytes_match(a: &[u8], b: &[u8], expired: &mut impl FnMut() -> bool) -> bool {
    a.len() == b.len()
        && a.chunks(INVERSE_CHUNK_BYTES)
            .zip(b.chunks(INVERSE_CHUNK_BYTES))
            .all(|(a, b)| !expired() && a == b)
        && !expired()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_inverse_can_expire_while_reading_one_large_template() {
        let source = "constant".repeat(32_768);
        let frame = format!(
            "{HEADER}\n{}\n0",
            serde_json::to_string(&[&source]).unwrap()
        );
        assert_eq!(unfold_log(&frame), source);
        let mut checks = 0;
        assert!(!round_trips_checked(
            source.as_bytes(),
            frame.as_bytes(),
            || {
                checks += 1;
                checks >= 6
            }
        ));
        assert!(checks >= 6);
    }

    #[test]
    fn streaming_log_proof_preserves_valid_and_malformed_legacy_grammar() {
        let templates = serde_json::to_string(&["前\0後\r\n", "last"]).unwrap();
        let valid = format!("{HEADER}\n{templates}\n+0000 λ\n0 \n1");
        let expected = "前λ後\r\n前後\r\nlast";
        assert_eq!(unfold_log(&valid), expected);
        assert!(round_trips(expected.as_bytes(), valid.as_bytes()));
        assert!(!round_trips(valid.as_bytes(), valid.as_bytes()));
        assert!(!round_trips(
            expected.trim_end_matches("last").as_bytes(),
            valid.as_bytes()
        ));
        for row in [
            "-0 value",
            "+ value",
            "2 value",
            "0",
            "0 value extra",
            "",
            "99999999999999999999999999999 v",
        ] {
            let malformed = format!("{valid}\n{row}");
            assert_eq!(unfold_log(&malformed), malformed);
            // Even if early rows differ, the late framing failure makes this literal text.
            assert!(round_trips(malformed.as_bytes(), malformed.as_bytes()));
            assert!(!round_trips(expected.as_bytes(), malformed.as_bytes()));
        }
        assert!(!round_trips(&[0xff], &[0xff]));
    }

    #[test]
    fn expired_log_inverse_cannot_be_mistaken_for_literal_fallback() {
        let unfinished = format!("{HEADER}\n[\"{}", "long unfinished template ".repeat(4096));
        let mut polls = 0;
        assert!(!round_trips_text_checked(
            unfinished.as_bytes(),
            &unfinished,
            || {
                polls += 1;
                polls == 3
            }
        ));
    }

    #[test]
    fn a_checkpoint_cancels_folding_without_a_partial_frame() {
        let mut checks = 0;
        let input = "task=42 outcome=ready\n".repeat(20);
        let result = fold_log_checked(&input, MIN_LINES, || {
            checks += 1;
            checks == 5
        });
        assert!(result.is_none());
        assert_eq!(checks, 5);
    }

    #[test]
    #[ignore = "wall-clock qualification on a controlled runner"]
    fn slow_log_fold_yields_without_publishing_a_partial_frame() {
        use std::time::{Duration, Instant};
        let input = "task=42 outcome=ready\n".repeat(2_000);
        let budget = Duration::from_millis(500);
        let start = Instant::now();
        let result = fold_log_checked(&input, MIN_LINES, || {
            // Model a slow cooperative step without using CPU or leaving work running.
            std::thread::sleep(Duration::from_millis(2));
            start.elapsed() >= budget
        });
        let elapsed = start.elapsed();
        assert!(result.is_none());
        assert!(
            elapsed <= budget.mul_f64(1.10),
            "took {elapsed:?} with budget {budget:?}"
        );
        eprintln!("cooperative fold stopped after {elapsed:?} (budget {budget:?})");
    }

    fn assert_lossless(input: &str) {
        let folded = fold_log(input);
        assert!(
            round_trips(input.as_bytes(), folded.as_bytes()),
            "round_trips() rejected the fold of {input:?}"
        );
        assert_eq!(
            unfold_log(&folded),
            input,
            "unfold != original for {input:?}"
        );
    }

    #[test]
    fn folds_templated_log_and_emits_skeleton_once() {
        // A realistically-sized run of one skeleton, so the shared template amortizes: the header +
        // template JSON is paid once, the per-line skeleton text is not.
        let input: String = (0..40)
            .map(|i| format!("req=req-{i:04} status=200 ms={}\n", 30 + i % 20))
            .collect();
        let folded = fold_log(&input);
        assert!(
            folded.starts_with(HEADER),
            "expected folded form, got {folded:?}"
        );
        // the shared skeleton word "status" is emitted once (in the single template), not per line.
        assert_eq!(folded.matches("status").count(), 1);
        assert!(
            folded.len() < input.len(),
            "fold ({}) not smaller than input ({})",
            folded.len(),
            input.len()
        );
        assert_lossless(&input);
    }

    #[test]
    fn shared_numeric_columns_stay_literal_without_normalizing_the_others() {
        let input = "v2/a.rs:002:0xFF u32\r\nwarning 404\r\nv2/a.rs:002:0xFF u32\r\nv2/a.rs:2:0xFF u32\r\nlast 17";
        let folded = fold_log(input);
        assert!(folded.contains(r"v2/a.rs:\u0000:0xFF u32\r\n"));
        assert!(folded.ends_with("\n0 002\n1\n0 002\n0 2\n2"));
        assert_eq!(unfold_log(&folded), input);
    }

    #[test]
    fn one_off_diagnostic_keeps_identifiers_visible_in_a_shared_run() {
        let input = "worker=01 ready\nERROR E0425 trace=req-0091\nworker=02 ready\n";
        let folded = fold_log(input);
        assert!(folded.starts_with(HEADER));
        assert!(folded.contains("ERROR E0425 trace=req-0091"));
        assert_eq!(unfold_log(&folded), input);
    }

    #[test]
    fn preserves_crlf_blank_lines_and_missing_final_newline() {
        assert_lossless("a=1\r\na=2\r\na=3\r\n");
        assert_lossless("x=1\n\nx=2\n\nx=3\n");
        assert_lossless("x=1\nx=2\nx=3"); // no trailing newline
    }

    #[test]
    fn two_line_folds_preserve_windows_line_endings_and_refuse_nonshared_templates() {
        let line = "WARN retry has been scheduled in the deployment controller after reaching the regional health check threshold, attempt";
        let input = format!("{line} 14\r\n{line} 15\r\n");
        assert_eq!(fold_log(&input), input);
        let folded = fold_log_checked(&input, 2, || false).unwrap();
        assert!(folded.len() < input.len());
        assert_eq!(unfold_log(&folded), input);
        for different in [
            format!("{line} 14\r\n{line} 15"),
            format!("{line} 14\r\nrecord contains a NUL\0\r\n"),
        ] {
            assert_eq!(
                fold_log_checked(&different, 2, || false).as_deref(),
                Some(different.as_str())
            );
        }
    }

    #[test]
    fn no_shared_templates_is_left_unchanged() {
        // every line a distinct skeleton → nothing to fold.
        let input = "alpha\nbeta gamma\ndelta epsilon zeta\n";
        assert_eq!(fold_log(input), input);
    }

    #[test]
    fn fewer_than_min_lines_is_left_unchanged() {
        let input = "req=1 ok\nreq=2 ok\n";
        assert_eq!(fold_log(input), input);
    }

    #[test]
    fn empty_input_is_a_noop() {
        assert_eq!(fold_log(""), "");
        assert_eq!(unfold_log(""), "");
    }

    #[test]
    fn lines_with_no_variable_tokens_still_fold_when_identical() {
        // three identical constant lines share one (capture-less) template.
        let input = "heartbeat ok\nheartbeat ok\nheartbeat ok\n";
        assert_lossless(input);
    }

    #[test]
    fn hex_and_decimal_tokens_both_captured() {
        let input = "addr=0x1f val=10\naddr=0x2a val=20\naddr=0x3b val=30\n";
        assert_lossless(input);
        // the "addr=" / "val=" skeleton is shared → one template.
        assert!(fold_log(input).starts_with(HEADER));
    }

    #[test]
    fn input_containing_the_placeholder_char_is_not_folded() {
        let input = "a\u{0}b\na\u{0}c\na\u{0}d\n";
        assert_eq!(fold_log(input), input);
    }

    #[test]
    fn genuine_input_shaped_like_the_header_round_trips_safely() {
        // If real text starts with our header, unfold must not silently corrupt it: fold_log of a
        // 2-line input is a no-op (< MIN_LINES), and round_trips gates the pipeline regardless.
        let input = "__tf_logfold1__\n[\"x\"]\n0 boom";
        let folded = fold_log(input);
        // Either it wasn't folded (identity) or, if it were, the pipeline would only adopt it when
        // round_trips holds — so the original is always recoverable either way.
        assert_eq!(unfold_log(&folded), input);
    }

    use proptest::prelude::*;

    // Lines built from a small alphabet of skeletons + digit/hex fields, so templates recur (the
    // regime the fold targets) while still exercising CRLF, blanks, and missing final newlines.
    fn arb_log() -> impl Strategy<Value = String> {
        let line = prop_oneof![
            (0u32..999u32).prop_map(|n| format!("req={n} status=200")),
            (0u32..999u32).prop_map(|n| format!("addr=0x{n:x} ok")),
            Just("heartbeat".to_string()),
            "[a-z ]{0,8}".prop_map(|s| s),
        ];
        (prop::collection::vec(line, 0..40), any::<bool>()).prop_map(|(lines, trailing)| {
            let mut s = lines.join("\n");
            if trailing && !s.is_empty() {
                s.push('\n');
            }
            s
        })
    }

    proptest! {
        // Core safety guarantee: folding never loses data. For ANY log-ish input, unfolding the
        // folded form reproduces it exactly, and round_trips() (the pipeline's gate) agrees.
        #[test]
        fn fold_then_unfold_is_the_identity(input in arb_log()) {
            let folded = fold_log(&input);
            prop_assert!(round_trips(input.as_bytes(), folded.as_bytes()));
            prop_assert_eq!(unfold_log(&folded), input);
        }
    }
}
