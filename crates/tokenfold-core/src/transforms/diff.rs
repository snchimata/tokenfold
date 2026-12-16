//! `diff_compaction` (canonical id: `"diff_compaction"`, v1.1.0).
//!
//! Lossy-with-evidence transform operating on unified-diff text such as the output of
//! `git diff`. Ships behind `--experimental` until the eval harness's fidelity gate is green
//! for this transform (see `crate::modes::ALL_ENTRIES`).
//!
//! This module implements the mechanical line-classification behavior only. The policy
//! decision of *when* the header-only form (`keep_line_bodies = false`) is allowed to run
//! (only for `TaskScope::ChangeSummary`) is made by the caller, not by this module.

use super::json_prune::EvidenceProducer;
use super::text_select::{ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with_checked};

/// Stable canonical transform id, for future `TransformReport.id` wiring.
pub const TRANSFORM_ID: &str = "diff_compaction";
/// Semantic version of this transform's behavior, for future `TransformReport.version` wiring.
pub const TRANSFORM_VERSION: &str = "1.1.0";
pub(crate) const SELECT_ID: &str = "diff_select";
pub(crate) const SELECT_VERSION: &str = "1.1.0";
const CONTEXT_LINES: usize = 2;
const MAX_VISIBLE_HUNKS: usize = 16;

/// How a single line of unified-diff input is classified by [`compact_diff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    /// Git file metadata, EOF markers, `--- `, `+++ `, or `@@...` hunk header lines.
    /// Always kept verbatim, in order, regardless of `keep_line_bodies`.
    Structural,
    /// A changed line body: starts with `+` or `-` (but not the structural `--- `/`+++ `
    /// forms). Kept verbatim, in order, only when `keep_line_bodies` is `true`.
    ChangeBody,
    /// Everything else: an unchanged context line. Never kept in the output.
    Context,
}

pub(crate) fn is_git_metadata(line: &str) -> bool {
    [
        "index ",
        "old mode ",
        "new mode ",
        "new file mode ",
        "deleted file mode ",
        "similarity index ",
        "dissimilarity index ",
        "rename from ",
        "rename to ",
        "copy from ",
        "copy to ",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

/// Classifies a single line of unified-diff text. See [`LineKind`] for the rules.
fn classify_line(line: &str) -> LineKind {
    if line.starts_with("diff --git")
        || is_git_metadata(line)
        || line.trim_ascii_end() == r"\ No newline at end of file"
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
        || line.starts_with("@@")
    {
        LineKind::Structural
    } else if line.starts_with('+') || line.starts_with('-') {
        LineKind::ChangeBody
    } else {
        LineKind::Context
    }
}

/// A diff view, not an applyable patch. Its inline spans keep the exact headers;
/// each run of omitted bytes must be restored before handing it to patch tools.
pub(crate) fn plan_selection(
    text: &str,
    budget: usize,
    namespace: &str,
    max_hunks: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if text.len() > crate::sdk::MAX_RESTORE_BYTES || text.contains('\0') || expired() {
        return None;
    }
    plan_with_checked(
        text,
        "",
        budget,
        namespace,
        EvidenceProducer::DiffSelect,
        &expired,
        |text, _, budget| select_spans(text, budget, max_hunks, &expired).map(|(spans, _)| spans),
    )
}

pub(crate) fn select_spans(
    text: &str,
    budget: usize,
    max_hunks: Option<usize>,
    expired: &impl Fn() -> bool,
) -> Option<(Vec<SelectionSpan>, usize)> {
    let limit = max_hunks
        .unwrap_or(MAX_VISIBLE_HUNKS)
        .min(MAX_VISIBLE_HUNKS);
    let mut spans = Vec::new();
    let mut lines = text.split_inclusive('\n').peekable();
    let mut offset = 0;
    let mut git_headers = false;
    let mut have_path = false;
    let mut lockfile = false;
    let mut did_parse_hunk = false;
    let mut available = limit;
    while let Some(line) = lines.next() {
        if expired() {
            return None;
        }
        if line.starts_with("diff --git ") {
            git_headers = true;
            have_path = false;
            lockfile = false;
            spans.push(source_span(&mut offset, line, true));
        } else if let Some(old) = line.strip_prefix("--- ") {
            let new_line = lines.next()?;
            let new = new_line.strip_prefix("+++ ")?;
            lockfile = (lock_path(old) && (lock_path(new) || is_dev_null(new)))
                || (is_dev_null(old) && lock_path(new));
            have_path = true;
            git_headers = false;
            spans.push(source_span(&mut offset, line, true));
            spans.push(source_span(&mut offset, new_line, true));
        } else if git_headers && is_git_metadata(line) {
            spans.push(source_span(&mut offset, line, true));
        } else if line.starts_with("@@ ") && !git_headers && (have_path || offset == 0) {
            let (mut old, mut new) = hunk_counts(line)?;
            spans.push(source_span(&mut offset, line, true));
            let start = spans.len();
            let mut removed = Vec::new();
            let mut added = Vec::new();
            while old != 0 || new != 0 {
                if expired() {
                    return None;
                }
                let line = lines.next()?;
                match line.as_bytes().first()? {
                    b' ' => {
                        old = old.checked_sub(1)?;
                        new = new.checked_sub(1)?;
                    }
                    b'-' => {
                        old = old.checked_sub(1)?;
                        removed.push(&line[1..]);
                    }
                    b'+' => {
                        new = new.checked_sub(1)?;
                        added.push(&line[1..]);
                    }
                    _ => return None,
                }
                // Even a changed line resembling a header remains inline, as the generic
                // diff protection policy also recognizes those byte prefixes.
                spans.push(source_span(
                    &mut offset,
                    line,
                    classify_line(line) == LineKind::Structural,
                ));
                if lines.peek().is_some_and(|next| {
                    next.trim_end_matches(['\r', '\n']) == "\\ No newline at end of file"
                }) {
                    spans.push(source_span(&mut offset, lines.next()?, false));
                }
            }
            let nonblank = |line: &&str| !line.trim_ascii().is_empty();
            let removed = removed.into_iter().filter(nonblank);
            let added = added.into_iter().filter(nonblank);
            let whitespace_only = removed.clone().count() == added.clone().count()
                && removed.zip(added).all(|(left, right)| {
                    left.bytes()
                        .filter(|byte| !byte.is_ascii_whitespace())
                        .eq(right.bytes().filter(|byte| !byte.is_ascii_whitespace()))
                });
            if available > 0 && !lockfile && !whitespace_only {
                available -= 1;
                let body = &mut spans[start..];
                keep_context(text, body.iter_mut());
                keep_context(text, body.iter_mut().rev());
            }
            did_parse_hunk = true;
            have_path = true;
        } else {
            return None;
        }
    }
    if !did_parse_hunk
        || expired()
        || spans
            .iter()
            .filter(|span| span.keep)
            .map(|span| span.range.len())
            .sum::<usize>()
            > budget
    {
        return None;
    }
    coalesce_spans(spans).map(|spans| (spans, limit - available))
}

fn source_span(offset: &mut usize, line: &str, keep: bool) -> SelectionSpan {
    let start = *offset;
    *offset += line.len();
    SelectionSpan {
        range: start..*offset,
        keep,
    }
}

fn keep_context<'a>(text: &str, spans: impl Iterator<Item = &'a mut SelectionSpan>) {
    let mut distance = CONTEXT_LINES + 1;
    for span in spans {
        match text.as_bytes()[span.range.start] {
            b'+' | b'-' => distance = 0,
            b' ' => distance = distance.saturating_add(1),
            _ => (),
        }
        span.keep |= distance <= CONTEXT_LINES;
    }
}

pub(crate) fn hunk_counts(line: &str) -> Option<(usize, usize)> {
    fn number(text: &str) -> Option<usize> {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    }
    fn count(range: &str) -> Option<usize> {
        if let Some((start, count)) = range.split_once(',') {
            number(start)?;
            number(count)
        } else {
            number(range)?;
            Some(1)
        }
    }
    let (old, new) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, tail) = new.split_once(" @@")?;
    if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
        return None;
    }
    let (old, new) = (count(old)?, count(new)?);
    (old > 0 || new > 0).then_some((old, new))
}

fn lock_path(line: &str) -> bool {
    let path = line
        .split('\t')
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\n']);
    let path = if let Some(quoted) = path.strip_prefix('"') {
        let Some(path) = quoted.strip_suffix('"') else {
            return false;
        };
        path
    } else {
        path
    };
    matches!(
        path.rsplit('/').next(),
        Some(
            "Cargo.lock"
                | "package-lock.json"
                | "npm-shrinkwrap.json"
                | "pnpm-lock.yaml"
                | "yarn.lock"
                | "uv.lock"
                | "poetry.lock"
                | "Pipfile.lock"
                | "Gemfile.lock"
                | "composer.lock"
                | "go.sum"
        )
    )
}

fn is_dev_null(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']) == "/dev/null"
}

/// Pushes a `[N <noun> dropped]` evidence marker onto `out` if any lines have been dropped
/// since the last flush, then resets the run counter. No-op when nothing was dropped.
fn flush_dropped_run(out: &mut Vec<String>, dropped_run: &mut usize, marker_noun: &str) {
    if *dropped_run > 0 {
        out.push(format!("[{dropped_run} {marker_noun} dropped]"));
        *dropped_run = 0;
    }
}

/// Compacts unified-diff text (e.g. `git diff` output) per the `diff_compaction` contract.
///
/// If the entire input cannot be verified as consecutive unified patches, return it
/// byte-for-byte. Never collapse prose or JSON to a removal marker.
///
/// Processes verified input line by line (via [`str::lines`]) and classifies each line:
///
/// - **Structural** lines — `diff --git ...`, the git blob-hash `index ...` line, `--- `,
///   `+++ `, or `@@` hunk headers (e.g. `@@ -12,5 +12,7 @@ optional context`) — are always
///   kept verbatim, in order, no matter what.
/// - **Change-body** lines — lines starting with `+` or `-` that are not one of the
///   structural `--- `/`+++ ` forms — are kept verbatim, in order, only when
///   `keep_line_bodies` is `true`.
/// - Every other line is a **context** line (typically starting with a leading space) and is
///   never kept.
///
/// Lines that are dropped (context lines always; change-body lines too when
/// `keep_line_bodies` is `false`) collapse consecutive runs into a single evidence marker
/// line, so the marker is emitted once per run of dropped lines rather than once per line:
///
/// - `keep_line_bodies == true`: only context lines can ever be dropped in this preset, so the
///   marker reads `"[N context lines dropped]"`.
/// - `keep_line_bodies == false` (the header-only form — valid only when the caller's
///   `TaskScope` is `ChangeSummary`; that policy decision is made by the caller, not here):
///   both context lines and change-body lines are dropped, so the marker reads
///   `"[N lines dropped]"` to make clear it covers both.
///
/// Relative order of everything that survives is preserved. Empty input produces empty
/// output. Output lines are joined with `"\n"` with no trailing newline.
pub fn compact_diff(input: &str, keep_line_bodies: bool) -> String {
    compact_diff_checked(input, keep_line_bodies, || false).unwrap_or_default()
}

/// Discard the entire candidate if its deadline expires during the scan.
pub(crate) fn compact_diff_checked(
    input: &str,
    keep_line_bodies: bool,
    mut expired: impl FnMut() -> bool,
) -> Option<String> {
    if expired() {
        return None;
    }
    // A format hint is not proof that discarding context is safe.
    let mut rest = input;
    while !rest.is_empty() {
        let mut cancelled = false;
        let Some(len) = crate::router::diff_run(rest, || {
            cancelled = expired();
            cancelled
        }) else {
            return (!cancelled).then(|| input.to_owned());
        };
        rest = &rest[len..];
    }
    let marker_noun = if keep_line_bodies {
        "context lines"
    } else {
        "lines"
    };

    let mut out: Vec<String> = Vec::new();
    let mut dropped_run: usize = 0;

    for (index, line) in input.lines().enumerate() {
        if index % 64 == 0 && expired() {
            return None;
        }
        match classify_line(line) {
            LineKind::Structural => {
                flush_dropped_run(&mut out, &mut dropped_run, marker_noun);
                out.push(line.to_string());
            }
            LineKind::ChangeBody => {
                if keep_line_bodies {
                    flush_dropped_run(&mut out, &mut dropped_run, marker_noun);
                    out.push(line.to_string());
                } else {
                    dropped_run += 1;
                }
            }
            LineKind::Context => {
                dropped_run += 1;
            }
        }
    }
    if expired() {
        return None;
    }
    flush_dropped_run(&mut out, &mut dropped_run, marker_noun);

    Some(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_mode_rename_and_eof_metadata_in_both_views() {
        let headers = concat!(
            "diff --git a/run b/start\nold mode 100644\nnew mode 100755\n",
            "similarity index 72%\nrename from run\nrename to start\n",
            "index 1234567..abcdef0\n--- a/run\n+++ b/start\n@@ -1,2 +1,2 @@\n",
        );
        let patch = format!("{headers} unchanged\n-old\n+new\n\\ No newline at end of file\n");
        for keep in [true, false] {
            let view = compact_diff(&patch, keep);
            assert!(view.starts_with(headers));
            assert!(view.ends_with(r"\ No newline at end of file"));
            assert!(!view.contains("unchanged"));
            assert_eq!(view.contains("-old\n+new"), keep);
        }
    }

    #[test]
    fn quoted_git_lockfile_headers_keep_body_behind_a_retrieval_reference() {
        use crate::retrieval_store::{
            RetrievalOutcome, RetrievalStore, TEXT_FRAME_KEY, resolve_markers,
        };

        let headers = concat!(
            r#"diff --git "a/\303\251/Cargo.lock" "b/\303\251/Cargo.lock""#,
            "\r\n",
            r#"--- "a/\303\251/Cargo.lock""#,
            "\r\n",
            r#"+++ "b/\303\251/Cargo.lock""#,
            "\r\n@@ -1 +1 @@\r\n",
        );
        let previous = "Original dependency metadata from the package archive. ".repeat(6);
        let updated = "New dependency metadata for the released package. ".repeat(6);
        let body = format!("-{previous}\r\n+{updated}\r\n");
        let input = format!("{headers}{body}");
        let plan = plan_selection(&input, input.len(), "test", None, || false)
            .expect("a quoted lockfile hunk should be referenced");
        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        let parts = frame[TEXT_FRAME_KEY].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].as_str(), Some(headers));
        let [omitted] = plan.originals.as_slice() else {
            panic!("expected one contiguous lockfile body");
        };
        assert_eq!(omitted.bytes, body.as_bytes());
        let store = RetrievalStore::memory();
        store.store(&omitted.bytes, "test", None).unwrap();
        let RetrievalOutcome::Found(restored) =
            resolve_markers(&plan.wire, Some(&store), "test", &["test".into()], None).unwrap()
        else {
            panic!("expected exact lockfile restore");
        };
        assert_eq!(restored.bytes, input.as_bytes());

        assert!(!lock_path("a/vendor/Cargo.lock\"\r\n"));
        assert!(!lock_path("\"a/vendor/Cargo.lock\r\n"));
    }

    #[test]
    fn reviewed_hunk_cap_keeps_all_headings_and_references_the_rest() {
        let context = " ordinary shared context around the dispatch queue handoff\n".repeat(10);
        let mut input = String::from("--- a/queue.rs\n+++ b/queue.rs\n");
        for i in 1..=MAX_VISIBLE_HUNKS + 1 {
            let start = i * 25;
            input.push_str(&format!(
                "@@ -{start},21 +{start},21 @@\n{context}-before({i});\n+after({i});\n{context}"
            ));
        }
        for (cap, expected) in [(None, MAX_VISIBLE_HUNKS), (Some(1), 1)] {
            let plan = plan_selection(&input, input.len(), "test", cap, || false).unwrap();
            let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
            let kept = frame["$tf_text_v1"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<String>();
            assert_eq!(kept.matches("@@ -").count(), MAX_VISIBLE_HUNKS + 1);
            assert_eq!(kept.matches("+after(").count(), expected);
            let first_hidden = format!("+after({});", expected + 1);
            assert!(
                plan.originals
                    .iter()
                    .filter_map(|item| std::str::from_utf8(&item.bytes).ok())
                    .any(|body| body.contains(&first_hidden))
            );
        }
    }

    #[test]
    fn cancelled_scan_never_returns_a_partial_diff() {
        let input = SAMPLE_DIFF.repeat(64);
        let mut calls = 0;
        assert!(
            compact_diff_checked(&input, true, || {
                calls += 1;
                calls == 4
            })
            .is_none()
        );
    }

    /// A small realistic unified diff for one file: header lines, 3 leading context lines,
    /// one removed line, one added line, then 3 trailing context lines. Matches
    /// `tests/golden/diff_compaction/small_diff.in.txt`.
    const SAMPLE_DIFF: &str = "diff --git a/f.rs b/f.rs\n\
        index 1234567..89abcde 100644\n\
        --- a/f.rs\n\
        +++ b/f.rs\n\
        @@ -1,7 +1,7 @@\n\
        \x20fn main() {\n\
        \x20    let x = 1;\n\
        \x20    let y = 2;\n\
        -    println!(\"{}\", x);\n\
        +    println!(\"{} {}\", x, y);\n\
        \x20    let z = 3;\n\
        \x20    let w = 4;\n\
        \x20    println!(\"done\");";

    #[test]
    fn hunk_headers_are_preserved() {
        let out = compact_diff(SAMPLE_DIFF, true);
        assert!(out.lines().any(|l| l == "@@ -1,7 +1,7 @@"));
    }

    #[test]
    fn change_body_lines_are_preserved_when_keep_line_bodies_true() {
        let out = compact_diff(SAMPLE_DIFF, true);
        assert!(out.lines().any(|l| l == "-    println!(\"{}\", x);"));
        assert!(out.lines().any(|l| l == "+    println!(\"{} {}\", x, y);"));
    }

    #[test]
    fn file_names_and_diff_git_header_are_preserved() {
        let out = compact_diff(SAMPLE_DIFF, true);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines.contains(&"diff --git a/f.rs b/f.rs"));
        assert!(lines.contains(&"index 1234567..89abcde 100644"));
        assert!(lines.contains(&"--- a/f.rs"));
        assert!(lines.contains(&"+++ b/f.rs"));
    }

    #[test]
    fn change_body_lines_are_dropped_when_keep_line_bodies_false_but_structural_survives() {
        let out = compact_diff(SAMPLE_DIFF, false);
        let lines: Vec<&str> = out.lines().collect();

        // Structural lines still survive.
        assert!(lines.contains(&"diff --git a/f.rs b/f.rs"));
        assert!(lines.contains(&"index 1234567..89abcde 100644"));
        assert!(lines.contains(&"--- a/f.rs"));
        assert!(lines.contains(&"+++ b/f.rs"));
        assert!(lines.contains(&"@@ -1,7 +1,7 @@"));

        // Change-body lines are gone, replaced by a "[N lines dropped]"-style marker.
        // (The structural "+++ b/f.rs" header also starts with '+' and must survive, so the
        // checks below exclude the structural "--- "/"+++ " forms explicitly.)
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with('+') && !l.starts_with("+++ "))
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with('-') && !l.starts_with("--- "))
        );
        assert!(lines.iter().any(|l| l.ends_with("lines dropped]")));
    }

    #[test]
    fn evidence_marker_counts_consecutive_dropped_context_lines() {
        let out = compact_diff(SAMPLE_DIFF, true);
        let lines: Vec<&str> = out.lines().collect();

        // Exactly two markers (one per 3-line context run), each reporting 3, not one
        // marker per dropped line.
        let markers: Vec<&&str> = lines.iter().filter(|l| l.ends_with("dropped]")).collect();
        assert_eq!(markers.len(), 2);
        for marker in markers {
            assert_eq!(*marker, "[3 context lines dropped]");
        }
    }

    #[test]
    fn relative_ordering_of_surviving_lines_matches_input() {
        let out = compact_diff(SAMPLE_DIFF, true);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            vec![
                "diff --git a/f.rs b/f.rs",
                "index 1234567..89abcde 100644",
                "--- a/f.rs",
                "+++ b/f.rs",
                "@@ -1,7 +1,7 @@",
                "[3 context lines dropped]",
                "-    println!(\"{}\", x);",
                "+    println!(\"{} {}\", x, y);",
                "[3 context lines dropped]",
            ]
        );
    }

    #[test]
    fn empty_input_returns_empty_output() {
        assert_eq!(compact_diff("", true), "");
        assert_eq!(compact_diff("", false), "");
    }

    #[test]
    fn unverified_diff_keeps_every_byte_in_both_modes() {
        for input in [
            " line one\n line two\n line three",
            "{\r\n  \"code\": \"RL_429\"\r\n}\r\n",
            "--- notes\n+++ prose\n- never discard this\n",
            "@@ -1,2 +1,2 @@\n-old\n+new\n",
            &format!("{SAMPLE_DIFF}\nimportant trailing instructions\n"),
            &format!("instructions\n{SAMPLE_DIFF}"),
        ] {
            for keep in [true, false] {
                assert_eq!(compact_diff(input, keep), input);
            }
        }
        let multi = format!("{SAMPLE_DIFF}\n{SAMPLE_DIFF}");
        assert_eq!(
            compact_diff(&multi, true)
                .matches("[3 context lines dropped]")
                .count(),
            4
        );
    }

    #[test]
    fn header_only_form_marker_wording_covers_dropped_bodies() {
        let out = compact_diff(SAMPLE_DIFF, false);
        // The two context runs (3 each) plus the one removed + one added change-body line
        // in between collapse into a single 8-line run once bodies are dropped too.
        assert_eq!(
            out,
            "diff --git a/f.rs b/f.rs\n\
             index 1234567..89abcde 100644\n\
             --- a/f.rs\n\
             +++ b/f.rs\n\
             @@ -1,7 +1,7 @@\n\
             [8 lines dropped]"
        );
    }
}
