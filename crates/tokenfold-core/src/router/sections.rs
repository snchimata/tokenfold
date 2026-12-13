//! Byte ranges in mixed tool output. Classification never rewrites the input.

use std::ops::Range;

use crate::safety::parse_unambiguous_json_checked;
use crate::transforms::diff::hunk_counts;

const MAX_SECTIONS: usize = 4096;
const POLL_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Text,
    Fence,
    Json,
    Log,
    Diff,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub kind: SectionKind,
    pub bytes: Range<usize>,
}

/// Detect structure in text that whole-input sniffing would route as code or a diff.
pub fn has_mixed_sections_checked(text: &str, expired: impl Fn() -> bool) -> Option<bool> {
    split_sections_checked(text, expired).map(|sections| {
        sections.len() > 1
            && sections.iter().any(|section| {
                matches!(
                    section.kind,
                    SectionKind::Json | SectionKind::Log | SectionKind::Diff
                )
            })
    })
}

/// Partition tool text into ordered, nonoverlapping UTF-8 byte ranges.
/// `None` means the deadline or a resource bound stopped classification.
pub fn split_sections_checked(text: &str, expired: impl Fn() -> bool) -> Option<Vec<Section>> {
    if text.len() > crate::sdk::MAX_RESTORE_BYTES || expired() {
        return None;
    }
    let mut sections = Vec::new();
    let mut offset = 0;
    let mut plain = 0;
    while offset < text.len() {
        if expired() {
            return None;
        }
        let rest = &text[offset..];
        let mut lines = rest.split_inclusive('\n');
        let line = lines.next()?;
        if let Some((marker, width, label)) = fence(line) {
            split_plain(&text[plain..offset], plain, &expired, &mut sections)?;
            let mut body_end = offset + line.len();
            let mut close = None;
            for candidate in lines {
                if expired() {
                    return None;
                }
                if fence(candidate).is_some_and(|(byte, len, info)| {
                    byte == marker && len >= width && info.is_empty()
                }) {
                    close = Some(body_end + candidate.len());
                    break;
                }
                body_end += candidate.len();
            }
            let end = close.unwrap_or(text.len());
            let body = &text[offset + line.len()..body_end];
            let trimmed = body.trim_ascii();
            if close.is_some()
                && label
                    .split_ascii_whitespace()
                    .next()
                    .is_some_and(|lang| lang.eq_ignore_ascii_case("json"))
                && valid_json_container(trimmed, &expired)?
            {
                let start = offset + line.len() + body.len() - body.trim_ascii_start().len();
                let json_end = start + trimmed.len();
                push(&mut sections, SectionKind::Fence, offset..start)?;
                push(&mut sections, SectionKind::Json, start..json_end)?;
                push(&mut sections, SectionKind::Fence, json_end..end)?;
            } else {
                push(&mut sections, SectionKind::Fence, offset..end)?;
            }
            offset = end;
            plain = end;
        } else if ["diff --git ", "diff --cc ", "diff --combined ", "@@ -"]
            .iter()
            .any(|prefix| line.starts_with(prefix))
            || (line.starts_with("--- ")
                && lines.next().is_some_and(|next| next.starts_with("+++ ")))
        {
            split_plain(&text[plain..offset], plain, &expired, &mut sections)?;
            if let Some(len) = diff_run(rest, &expired) {
                push(&mut sections, SectionKind::Diff, offset..offset + len)?;
                offset += len;
            } else {
                // A malformed patch might contain JSON-looking lines; keep it opaque.
                push(&mut sections, SectionKind::Text, offset..text.len())?;
                offset = text.len();
            }
            plain = offset;
        } else {
            offset += line.len();
        }
    }
    split_plain(&text[plain..], plain, &expired, &mut sections)?;
    (!expired()).then_some(sections)
}

fn fence(line: &str) -> Option<(u8, usize, &str)> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let marker = *rest.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let width = rest.bytes().take_while(|&byte| byte == marker).count();
    let info = rest[width..].trim_ascii();
    if width < 3 || (marker == b'`' && info.contains('`')) {
        return None;
    }
    Some((marker, width, info))
}

pub(crate) fn diff_run(text: &str, mut expired: impl FnMut() -> bool) -> Option<usize> {
    let mut lines = text.split_inclusive('\n').peekable();
    let mut end = 0;
    if lines.peek()?.starts_with("diff --git ") {
        end += lines.next()?.len();
        let metadata = [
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
        ];
        while lines
            .peek()
            .is_some_and(|line| metadata.iter().any(|p| line.starts_with(p)))
        {
            if expired() {
                return None;
            }
            end += lines.next()?.len();
        }
    }
    if lines.peek()?.starts_with("--- ") {
        end += lines.next()?.len();
        let new = lines.next()?;
        if !new.starts_with("+++ ") {
            return None;
        }
        end += new.len();
    } else if end != 0 {
        return None;
    }
    let hunks_start = end;
    while let Some(header) = lines.next_if(|line| line.starts_with("@@ ")) {
        let (mut old, mut new) = hunk_counts(header.trim_ascii_end())?;
        end += header.len();
        while old != 0 || new != 0 {
            if expired() {
                return None;
            }
            let row = lines.next()?;
            match row.as_bytes().first()? {
                b' ' => {
                    old = old.checked_sub(1)?;
                    new = new.checked_sub(1)?;
                }
                b'-' => old = old.checked_sub(1)?,
                b'+' => new = new.checked_sub(1)?,
                _ => return None,
            }
            end += row.len();
            if let Some(marker) =
                lines.next_if(|line| line.trim_ascii_end() == r"\ No newline at end of file")
            {
                end += marker.len();
            }
        }
    }
    (end > hunks_start).then_some(end)
}

fn split_plain(
    text: &str,
    base: usize,
    expired: &impl Fn() -> bool,
    sections: &mut Vec<Section>,
) -> Option<()> {
    let bytes = text.as_bytes();
    let mut offset = 0;
    let mut plain = 0;
    let mut poll = 0;
    while offset < bytes.len() {
        if offset >= poll {
            if expired() {
                return None;
            }
            poll = offset + POLL_BYTES;
        }
        let byte = bytes[offset];
        if matches!(byte, b'{' | b'[')
            && (offset == 0
                || !matches!(bytes[offset - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b']'))
            && plausible_json(byte, &bytes[offset + 1..])
        {
            let end = offset + balanced_end(&bytes[offset..], expired)?;
            if valid_json_container(&text[offset..end], expired)? {
                log_runs(&text[plain..offset], base + plain, expired, sections)?;
                push(sections, SectionKind::Json, base + offset..base + end)?;
                plain = end;
            }
            offset = end;
        } else {
            offset += 1;
        }
    }
    log_runs(&text[plain..], base + plain, expired, sections)
}

fn plausible_json(open: u8, rest: &[u8]) -> bool {
    let next = rest.trim_ascii_start().first();
    match open {
        b'{' => matches!(next, Some(b'"' | b'}')),
        b'[' => matches!(
            next,
            Some(b'"' | b'{' | b'[' | b']' | b't' | b'f' | b'n' | b'-' | b'0'..=b'9')
        ),
        _ => false,
    }
}

fn balanced_end(bytes: &[u8], expired: &impl Fn() -> bool) -> Option<usize> {
    let mut stack = [0; 128];
    let mut depth = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, &byte) in bytes.iter().enumerate() {
        if offset.is_multiple_of(POLL_BYTES) && expired() {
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
        match byte {
            b'{' | b'[' => {
                let Some(slot) = stack.get_mut(depth) else {
                    return Some(bytes.len());
                };
                *slot = if byte == b'{' { b'}' } else { b']' };
                depth += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 || stack[depth] != byte {
                    return Some(offset + 1);
                }
            }
            b'"' => in_string = true,
            _ => {}
        }
    }
    Some(bytes.len())
}

fn valid_json_container(text: &str, expired: &impl Fn() -> bool) -> Option<bool> {
    if !matches!(text.as_bytes().first(), Some(b'{' | b'[')) {
        return Some(false);
    }
    match parse_unambiguous_json_checked(text.as_bytes(), expired) {
        Ok(Some(_)) => Some(true),
        Ok(None) => None,
        Err(_) => Some(false),
    }
}

fn log_runs(
    text: &str,
    mut offset: usize,
    expired: &impl Fn() -> bool,
    sections: &mut Vec<Section>,
) -> Option<()> {
    use crate::transforms::signals::{LogSignal, diagnostic_continuation, log_signal};

    let mut in_diagnostic = false;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if expired() {
            return None;
        }
        let trimmed = line.trim_ascii();
        let signal = log_signal(line);
        let continuation = in_diagnostic
            && (diagnostic_continuation(line)
                || (trimmed.is_empty()
                    && lines
                        .peek()
                        .is_some_and(|line| diagnostic_continuation(line))));
        in_diagnostic =
            matches!(signal, LogSignal::Diagnostic | LogSignal::TraceStart) || continuation;
        let kind = if continuation
            || signal != LogSignal::Other
            || super::build_log_line(trimmed)
            || [
                "INFO:", "DEBUG:", "TRACE:", "[INFO] ", "[DEBUG] ", "[TRACE] ",
            ]
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
        {
            SectionKind::Log
        } else {
            SectionKind::Text
        };
        let end = offset + line.len();
        push(sections, kind, offset..end)?;
        offset = end;
    }
    Some(())
}

fn push(sections: &mut Vec<Section>, kind: SectionKind, bytes: Range<usize>) -> Option<()> {
    if bytes.is_empty() {
        return Some(());
    }
    if let Some(last) = sections
        .last_mut()
        .filter(|last| last.kind == kind && kind != SectionKind::Json)
    {
        last.bytes.end = bytes.end;
    } else {
        if sections.len() >= MAX_SECTIONS {
            return None;
        }
        sections.push(Section { kind, bytes });
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(text: &str) -> Vec<(SectionKind, &str)> {
        let sections = split_sections_checked(text, || false).unwrap();
        let mut offset = 0;
        for section in &sections {
            assert_eq!(section.bytes.start, offset);
            assert!(!section.bytes.is_empty());
            offset = section.bytes.end;
        }
        assert_eq!(offset, text.len());
        sections
            .into_iter()
            .map(|part| (part.kind, &text[part.bytes]))
            .collect()
    }

    #[test]
    fn partitions_mixed_utf8_crlf_without_rewriting_delimiters() {
        let embedded = r#"{"path":"C:\\東京\\source","str":"escaped \" braces } [ still quoted","tree":[{"n":18446744073709551615}]}"#;
        let inside = "[\r\n  { \"text\": \"} brackets ]\" }\r\n]";
        let opaque = "```python\r\nbody = {\"not\":\"a JSON section\"}\r\n````\r\n";
        let logs = "Compiling queue v1.2.3\r\ntest result: FAILED. 1 failed\r\n";
        let diff = "diff --git a/run b/run\r\nindex a111..b222 100644\r\n--- a/run\r\n+++ b/run\r\n@@ -1 +1 @@ check\r\n-old {\"hidden\":true}\r\n+new\r\n\\ No newline at end of file\r\n";
        let input = format!(
            "結果 = {embedded} done\r\n{opaque}~~~JSON\r\n  {inside}\r\n~~~\r\n{logs}{diff} after the diff\r\n"
        );
        assert_eq!(
            parts(&input),
            vec![
                (SectionKind::Text, "結果 = "),
                (SectionKind::Json, embedded),
                (SectionKind::Text, " done\r\n"),
                (
                    SectionKind::Fence,
                    "```python\r\nbody = {\"not\":\"a JSON section\"}\r\n````\r\n~~~JSON\r\n  "
                ),
                (SectionKind::Json, inside),
                (SectionKind::Fence, "\r\n~~~\r\n"),
                (SectionKind::Log, logs),
                (SectionKind::Diff, diff),
                (SectionKind::Text, " after the diff\r\n"),
            ]
        );
    }

    #[test]
    fn abstains_on_ambiguous_json_and_unclosed_fences() {
        let valid = r#"{"id":[1,{"ok":true}]}"#;
        let before = r#"[INFO] duplicate={"x": 1,"\u0078": 2} malformed=[{"x": true},] then "#;
        let fence = "```text\n{\"hidden\":true}\n";
        let input = format!("{before}{valid}\n{fence}");
        assert_eq!(
            parts(&input),
            vec![
                (SectionKind::Log, before),
                (SectionKind::Json, valid),
                (SectionKind::Text, "\n"),
                (SectionKind::Fence, fence),
            ]
        );
        let incomplete = r#"text {"unclosed": [{"not standalone":true}]"#;
        assert_eq!(parts(incomplete), vec![(SectionKind::Text, incomplete)]);
    }

    #[test]
    fn cancellation_discards_partial_classification() {
        let text = format!("prefix {{\"value\":\"{}\"}} suffix", "z".repeat(9000));
        let polls = std::cell::Cell::new(0);
        assert!(
            split_sections_checked(&text, || {
                polls.set(polls.get() + 1);
                polls.get() >= 4
            })
            .is_none()
        );
    }

    #[test]
    fn malformed_diff_is_not_scanned_for_json_and_section_count_is_bounded() {
        let malformed =
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\nunprefixed {\"ambiguous\":true}\n";
        assert_eq!(parts(malformed), vec![(SectionKind::Text, malformed)]);

        let many = "x {[ not JSON ]} value={\"a\":1}\n".repeat(MAX_SECTIONS);
        assert!(split_sections_checked(&many, || false).is_none());
        assert!(split_sections_checked("", || false).unwrap().is_empty());
    }
}
