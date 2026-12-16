//! Recognize complete terminal presentation controls without emulating a terminal.

use std::ops::Range;

use super::json_prune::EvidenceProducer;
use super::text_select::{ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with_checked};

pub(crate) const ID: &str = "terminal_cleanup";
pub(crate) const VERSION: &str = "1.0.0";
pub(crate) const FOLD_VERSION: &str = "1.2.0";

pub(crate) fn plan_elision(
    text: &str,
    budget: usize,
    namespace: &str,
    max_lines: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if text.len() > crate::sdk::MAX_RESTORE_BYTES || !text.contains('\x1b') || expired() {
        return None;
    }
    plan_with_checked(
        text,
        "",
        budget,
        namespace,
        EvidenceProducer::TerminalCleanup,
        &expired,
        |text, _, budget| {
            let mut spans = Vec::new();
            let mut offset = 0;
            let mut visible = 0;
            let mut kept_lines = 0;
            for line in text.split_inclusive('\n') {
                let mut previous = 0;
                let mut controls = 0;
                let mut control_bytes = 0;
                let mut whitespace = true;
                visit_controls(line, false, &expired, |span| {
                    whitespace &= line.as_bytes()[previous..span.start]
                        .trim_ascii()
                        .is_empty();
                    controls += 1;
                    control_bytes += span.len();
                    previous = span.end;
                })?;
                // Drop only densely decorated lines with no visible content, never a log message.
                let keep = controls < 3
                    || control_bytes < line.len() / 2
                    || !whitespace
                    || !line.as_bytes()[previous..].trim_ascii().is_empty();
                if keep {
                    visible += line.len();
                    kept_lines += 1;
                }
                let end = offset + line.len();
                spans.push(SelectionSpan {
                    range: offset..end,
                    keep,
                });
                offset = end;
            }
            if kept_lines == 0 || visible > budget || max_lines.is_some_and(|max| kept_lines > max)
            {
                return None;
            }
            coalesce_spans(spans)
        },
    )
}

/// Unknown or incomplete controls make the whole input ineligible.
pub(crate) fn visit_controls(
    text: &str,
    allow_redraw: bool,
    mut expired: impl FnMut() -> bool,
    mut visit: impl FnMut(Range<usize>),
) -> Option<()> {
    let bytes = text.as_bytes();
    let mut offset = 0;
    let mut next_poll = 0;
    while offset < bytes.len() {
        if offset >= next_poll {
            if expired() {
                return None;
            }
            next_poll = offset + 256;
        }
        match bytes[offset] {
            0x1b => {
                let end = offset + sequence_len(&bytes[offset..])?;
                visit(offset..end);
                offset = end;
            }
            // Only the exact frame stores both sides of a progress-bar redraw.
            b'\r' if allow_redraw && bytes[offset..].starts_with(b"\r\x1b[2K") => {
                visit(offset..offset + 5);
                offset += 5;
            }
            b'\r' if bytes.get(offset + 1) == Some(&b'\n') => offset += 2,
            b'\n' | b'\t' => offset += 1,
            0..=31 | 127 => return None,
            0xc2 if matches!(bytes.get(offset + 1), Some(0x80..=0x9f)) => return None,
            _ => offset += 1,
        }
    }
    (!expired()).then_some(())
}

fn sequence_len(bytes: &[u8]) -> Option<usize> {
    match bytes {
        [0x1b, b'[', tail @ ..] => {
            let end = tail
                .iter()
                .take(64)
                .position(|byte| (0x40..=0x7e).contains(byte))?;
            let params = &tail[..end];
            let valid = match tail[end] {
                b'm' => params
                    .iter()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':')),
                b'h' | b'l' => params.strip_prefix(b"?").is_some_and(|modes| {
                    modes.split(|&byte| byte == b';').all(|mode| {
                        matches!(
                            mode,
                            b"25" | b"1000" | b"1002" | b"1003" | b"1004" | b"1006" | b"2004"
                        )
                    })
                }),
                _ => false,
            };
            valid.then_some(end + 3)
        }
        [
            0x1b,
            b']',
            command @ (b'0' | b'1' | b'2' | b'8'),
            b';',
            tail @ ..,
        ] => {
            let end = tail
                .iter()
                .take(4096)
                .position(|byte| byte.is_ascii_control())?;
            if tail[..end]
                .windows(2)
                .any(|pair| matches!(pair, [0xc2, 0x80..=0x9f]))
            {
                return None;
            }
            if *command == b'8' && !tail[..end].contains(&b';') {
                return None;
            }
            if tail[end] == 7 {
                Some(end + 5)
            } else if tail[end..].starts_with(b"\x1b\\") {
                Some(end + 6)
            } else {
                None
            }
        }
        _ => None,
    }
}
