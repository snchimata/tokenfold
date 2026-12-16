//! Shared exact text frame for path listings, runs, and terminal presentation controls.

use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::{TokenFoldError, modes::TransformId};

pub(crate) const HEADER: &str = "__tf_nativefold1__\n";
const PATHS: &str = "Paths (brace expansion v1):\n";
const LINES: &str = "__tf_lines1__\nLine counts:\n";
const SHORT_SGR: &str = "__tf_sgr2__\n";
const SGR: &str = "__tf_sgr1__\n";

pub(crate) fn is_frame(input: &[u8]) -> bool {
    input.starts_with(HEADER.as_bytes())
        || super::rust_diagnostics::is_frame(input)
        || input.starts_with(super::pip::HEADER.as_bytes())
        || input.starts_with(b"Progress v1\nPackages: +")
        || input.starts_with(super::dense_paths::HEADER.as_bytes())
        || input.starts_with(super::dense_paths::PREVIOUS_HEADER.as_bytes())
        || input.starts_with(PATHS.as_bytes())
        || input.starts_with(LINES.as_bytes())
        || input.starts_with(SGR.as_bytes())
        || input.starts_with(SHORT_SGR.as_bytes())
}

pub(crate) const VERSION: &str = "1.0.0";

// Ordered segments: literal, dictionary prefix plus suffix, or repeat a dictionary block.
#[derive(Serialize)]
#[serde(untagged)]
enum Part<'a> {
    Literal(&'a str),
    Prefix(usize, &'a str),
    Repeat(usize, usize),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DecodedPart {
    Literal(String),
    Prefix(usize, String),
    Repeat(usize, usize),
}

pub(crate) fn fold_checked(
    input: &str,
    kind: TransformId,
    experimental: bool,
    expired: impl Fn() -> bool,
) -> Option<String> {
    if input.len() > crate::sdk::MAX_RESTORE_BYTES
        || input.starts_with("__tf_")
        || input.contains('\0')
    {
        return Some(input.into());
    }
    match kind {
        TransformId::TerminalCleanup => fold_controls(input, &expired, experimental),
        TransformId::TableFold => fold_table(input, &expired),
        // Dictionary fallback can consume log lines containing paths before line_runs.
        TransformId::PathFold if experimental => {
            brace_paths(input, &expired).or_else(|| (!expired()).then(|| input.into()))
        }
        TransformId::PathFold => fold_paths(input, &expired),
        TransformId::LineRuns => fold_runs(
            input,
            input.split_inclusive('\n'),
            experimental && input.ends_with('\n'),
            &expired,
        ),
        TransformId::StanzaRuns => {
            let mut lines = input.split_inclusive('\n').peekable();
            let mut end = 0;
            let stanzas = std::iter::from_fn(|| {
                let start = end;
                while let Some(line) = lines.next() {
                    if expired() {
                        return None;
                    }
                    end += line.len();
                    if line.trim_ascii().is_empty() {
                        while let Some(blank) = lines.next_if(|line| line.trim_ascii().is_empty()) {
                            if expired() {
                                return None;
                            }
                            end += blank.len();
                        }
                        break;
                    }
                }
                (end > start).then(|| &input[start..end])
            });
            fold_runs(input, stanzas, false, &expired)
        }
        _ => unreachable!("not a native text fold"),
    }
}

fn fold_controls(input: &str, expired: &impl Fn() -> bool, experimental: bool) -> Option<String> {
    if !input.contains('\x1b') {
        return Some(input.into());
    }
    let mut parts = Vec::new();
    let mut dictionary = Vec::new();
    let mut indices = HashMap::new();
    let mut pending: Option<Range<usize>> = None;
    let mut flush = |range: Range<usize>, to: usize| {
        let index = intern(&input[range.clone()], &mut dictionary, &mut indices);
        parts.push(Part::Prefix(index, &input[range.end..to]));
    };
    let mut first = None;
    let redraw = input.contains("\r\x1b[2K");
    if super::terminal::visit_controls(input, redraw, expired, |span| {
        first.get_or_insert(span.start);
        if let Some(previous) = pending.take() {
            let gap = &input[previous.end..span.start];
            let show_cursor = matches!(gap, "\n" | "\r\n") && &input[span.clone()] == "\x1b[?25h";
            if gap.is_empty()
                || redraw && (show_cursor || gap.chars().all(|c| matches!(c, ' ' | '━' | '█')))
            {
                pending = Some(previous.start..span.end);
                return;
            }
            flush(previous, span.start);
        }
        pending = Some(span);
    })
    .is_none()
    {
        return (!expired()).then(|| input.into());
    }
    if let Some(last) = pending {
        flush(last, input.len());
    }
    if dictionary.len() == parts.len() {
        return Some(input.into());
    }
    if let Some(start) = first.filter(|&start| start != 0) {
        parts.insert(0, Part::Literal(&input[..start]));
    }
    // Preserve existing frames. Short color codes often cost more to quote than they save.
    let original = encode(input, &dictionary, &parts, expired)?;
    if original.len() < input.len() {
        return Some(original);
    }
    let compact = pack_sgr(input, &dictionary, &parts, expired, experimental).or_else(|| {
        if experimental {
            pack_sgr(input, &dictionary, &parts, expired, false)
        } else {
            None
        }
    });
    (!expired()).then(|| compact.unwrap_or(original))
}

fn only_sgr(control: &str) -> bool {
    if control.is_empty() || control.len() > 96 {
        return false;
    }
    let mut end = 0;
    super::terminal::visit_controls(
        control,
        false,
        || false,
        |span| {
            let code = &control[span.clone()];
            if span.start == end && code.starts_with("\x1b[") && code.ends_with('m') {
                end = span.end;
            }
        },
    )
    .is_some()
        && end == control.len()
}

// Two or three decimal digits of visible UTF-8 byte distance, then one dictionary digit.
// Keep diagnostics contiguous instead of interleaving them with styling metadata.
fn pack_sgr(
    input: &str,
    dictionary: &[&str],
    parts: &[Part<'_>],
    expired: &impl Fn() -> bool,
    short: bool,
) -> Option<String> {
    use std::fmt::Write;
    if expired()
        || parts.len() > 4096
        || dictionary.len() > 10
        || !dictionary.iter().all(|s| only_sgr(s))
    {
        return None;
    }
    let (header, width, max_gap) = if short {
        (SHORT_SGR, 2, 99)
    } else {
        (SGR, 3, 999)
    };
    let mut frame = format!("{header}{}\n", serde_json::to_string(dictionary).ok()?);
    let mut gap = 0;
    for part in parts {
        if expired() || gap > max_gap {
            return None;
        }
        match part {
            Part::Literal(text) => gap = text.len(),
            Part::Prefix(id, text) => {
                write!(frame, "{gap:0width$}{id}").ok()?;
                gap = text.len();
            }
            Part::Repeat(..) => return None,
        }
    }
    frame.push('\n');
    for part in parts {
        let (Part::Literal(text) | Part::Prefix(_, text)) = part else {
            return None;
        };
        if expired() || frame.len() + text.len() >= input.len() {
            return None;
        }
        frame.push_str(text);
    }
    Some(frame)
}

fn unfold_sgr<const WIDTH: usize>(
    frame: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid Tokenfold SGR frame".into());
    let end = frame
        .as_bytes()
        .iter()
        .take(4096)
        .position(|&b| b == b'\n')
        .ok_or_else(invalid)?;
    let (table, rest) = (&frame[..end], &frame[end + 1..]);
    let dictionary: Vec<String> = serde_json::from_str(table).map_err(|_| invalid())?;
    if dictionary.is_empty() || dictionary.len() > 10 || !dictionary.iter().all(|s| only_sgr(s)) {
        return Err(invalid());
    }
    let end = rest
        .as_bytes()
        .iter()
        .take(WIDTH * 4096 + 1)
        .position(|&b| b == b'\n')
        .ok_or_else(invalid)?;
    let (codes, mut text) = (&rest.as_bytes()[..end], &rest[end + 1..]);
    if codes.is_empty()
        || !codes.len().is_multiple_of(WIDTH)
        || !codes.iter().all(u8::is_ascii_digit)
    {
        return Err(invalid());
    }
    let mut active = false;
    let mut cancelled = false;
    let valid = super::terminal::visit_controls(
        text,
        false,
        || {
            cancelled = expired();
            cancelled
        },
        |_| active = true,
    );
    if cancelled {
        return Ok(None);
    }
    if valid.is_none() || active {
        return Err(invalid());
    }
    let mut out = Vec::new();
    for code in codes.as_chunks::<WIDTH>().0 {
        if expired() {
            return Ok(None);
        }
        let gap = code[..WIDTH - 1]
            .iter()
            .fold(0usize, |n, b| n * 10 + usize::from(b - b'0'));
        let style = dictionary
            .get(usize::from(code[WIDTH - 1] - b'0'))
            .ok_or_else(invalid)?;
        let (before, after) = text.split_at_checked(gap).ok_or_else(invalid)?;
        if out.len() + gap + style.len() > limit {
            return Ok(None);
        }
        out.extend_from_slice(before.as_bytes());
        out.extend_from_slice(style.as_bytes());
        text = after;
    }
    if text.len() > limit - out.len() {
        return Ok(None);
    }
    for chunk in text.as_bytes().chunks(4096) {
        if expired() {
            return Ok(None);
        }
        out.extend_from_slice(chunk);
    }
    Ok((!expired()).then_some(out))
}

fn fold_table(input: &str, expired: &impl Fn() -> bool) -> Option<String> {
    let Some(cells) = super::table::repeated_cells(input, expired) else {
        return (!expired()).then(|| input.into());
    };
    let Some(first) = cells.first() else {
        return Some(input.into());
    };
    let mut parts = vec![Part::Literal(&input[..first.start])];
    let mut dictionary = Vec::new();
    let mut indices = HashMap::new();
    for (i, range) in cells.iter().enumerate() {
        if expired() {
            return None;
        }
        let index = intern(&input[range.clone()], &mut dictionary, &mut indices);
        // Keep quoting, spacing and row terminators verbatim between dictionary entries.
        let end = cells.get(i + 1).map_or(input.len(), |next| next.start);
        parts.push(Part::Prefix(index, &input[range.end..end]));
    }
    encode(input, &dictionary, &parts, expired)
}

pub(super) fn path_component(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

// Preserve order, duplicates and singleton paths. No shell or glob evaluation.
fn brace_paths(input: &str, expired: &impl Fn() -> bool) -> Option<String> {
    let mut rows = input.strip_suffix('\n')?.split('\n').peekable();
    let mut out = String::from(PATHS);
    while let Some(row) = rows.next() {
        if expired() {
            return None;
        }
        let (dir, name) = row.rsplit_once('/')?;
        if !dir.split('/').all(path_component) || !path_component(name) {
            return None;
        }
        out.push_str(dir);
        out.push('/');
        let mut grouped = false;
        while let Some(next) =
            rows.next_if(|s| s.rsplit_once('/').is_some_and(|(parent, _)| parent == dir))
        {
            if expired() {
                return None;
            }
            let sibling = &next[dir.len() + 1..];
            if !path_component(sibling) {
                return None;
            }
            if !grouped {
                out.push('{');
                out.push_str(name);
                grouped = true;
            }
            out.push(',');
            out.push_str(sibling);
        }
        if grouped {
            out.push('}');
        } else {
            out.push_str(name);
        }
        out.push('\n');
    }
    (out.len() < input.len()).then_some(out)
}

fn fold_paths(input: &str, expired: &impl Fn() -> bool) -> Option<String> {
    let mut parts = Vec::new();
    let mut dictionary = Vec::new();
    let mut indices = HashMap::new();
    for line in input.split_inclusive('\n') {
        if expired() {
            return None;
        }
        let path = line.trim_end_matches(['\r', '\n']);
        let Some(separator) = path.rfind(['/', '\\']) else {
            return Some(input.into());
        };
        let (prefix, suffix) = line.split_at(separator + 1);
        let drive_len = match path.as_bytes() {
            [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic() => 2,
            _ => 0,
        };
        if path.starts_with([' ', '\t'])
            || path[drive_len..].contains(':')
            || suffix.trim_end_matches(['\r', '\n']).is_empty()
        {
            return Some(input.into());
        }
        let index = intern(prefix, &mut dictionary, &mut indices);
        parts.push(Part::Prefix(index, suffix));
    }
    if dictionary.len() == parts.len() {
        // Unique leaf directories can still share a long workspace root.
        let Some((&first, rest)) = dictionary.split_first() else {
            return Some(input.into());
        };
        let mut shared = first.as_bytes();
        for prefix in rest {
            if expired() {
                return None;
            }
            let n = shared
                .iter()
                .zip(prefix.as_bytes())
                .take_while(|(a, b)| a == b)
                .count();
            shared = &shared[..n];
        }
        let Some(end) = shared.iter().rposition(|b| matches!(b, b'/' | b'\\')) else {
            return Some(input.into());
        };
        parts.clear();
        for line in input.split_inclusive('\n') {
            if expired() {
                return None;
            }
            parts.push(Part::Prefix(0, &line[end + 1..]));
        }
        return encode(input, &[&first[..=end]], &parts, expired);
    }
    encode(input, &dictionary, &parts, expired)
}

fn fold_runs<'a>(
    input: &'a str,
    units: impl Iterator<Item = &'a str>,
    counted: bool,
    expired: &impl Fn() -> bool,
) -> Option<String> {
    let mut parts = Vec::new();
    let mut dictionary = Vec::new();
    let mut indices = HashMap::new();
    let mut offset = 0;
    let mut inline_from = 0;
    let mut lines = counted.then(|| String::from(LINES));
    let mut units = units.peekable();
    while let Some(unit) = units.next() {
        if expired() {
            return None;
        }
        let mut count = 1;
        while units.peek() == Some(&unit) {
            if expired() {
                return None;
            }
            units.next();
            count += 1;
        }
        if let Some(frame) = &mut lines {
            use std::fmt::Write;
            write!(frame, "{count}x {unit}").unwrap();
            if frame.len() >= input.len() {
                lines = None;
            }
        }
        let next = offset + unit.len() * count;
        if count > 1 {
            if inline_from < offset {
                parts.push(Part::Literal(&input[inline_from..offset]));
            }
            let index = intern(unit, &mut dictionary, &mut indices);
            parts.push(Part::Repeat(index, count));
            inline_from = next;
        }
        offset = next;
    }
    if expired() {
        return None;
    }
    if let Some(frame) = lines {
        return Some(frame);
    }
    if dictionary.is_empty() {
        return Some(input.into());
    }
    if inline_from < input.len() {
        parts.push(Part::Literal(&input[inline_from..]));
    }
    encode(input, &dictionary, &parts, expired)
}

fn intern<'a>(
    value: &'a str,
    dictionary: &mut Vec<&'a str>,
    indices: &mut HashMap<&'a str, usize>,
) -> usize {
    *indices.entry(value).or_insert_with(|| {
        dictionary.push(value);
        dictionary.len() - 1
    })
}

fn encode(
    input: &str,
    dictionary: &[&str],
    parts: &[Part<'_>],
    expired: &impl Fn() -> bool,
) -> Option<String> {
    let Some(limit) = input.len().checked_sub(HEADER.len() + 1) else {
        return Some(input.into());
    };
    let mut wire = HEADER.as_bytes().to_vec();
    if super::json::write_json_to_limited_checked(&(dictionary, parts), limit, &mut wire, expired)
        .ok()?
    {
        String::from_utf8(wire).ok()
    } else if expired() {
        None
    } else {
        Some(input.into())
    }
}

/// `None` means the inverse reached the byte or time limit.
pub(crate) fn unfold_checked(
    frame: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid Tokenfold native text frame".into());
    if frame.len() > limit || expired() {
        return Ok(None);
    }
    if super::rust_diagnostics::is_frame(frame.as_bytes())
        && let Some(body) = frame.strip_suffix(super::rust_diagnostics::FOOTER)
    {
        return super::rust_diagnostics::unfold(body, limit, expired);
    }
    if let Some(body) = frame.strip_prefix(super::progress::HEADER) {
        return super::progress::unfold(body, limit, expired);
    }
    if let Some(body) = frame.strip_prefix(super::pip::HEADER) {
        return super::pip::unfold(body, limit, expired);
    }
    if let Some(body) = frame.strip_prefix(SGR) {
        return unfold_sgr::<4>(body, limit, expired);
    }
    if let Some(body) = frame.strip_prefix(SHORT_SGR) {
        return unfold_sgr::<3>(body, limit, expired);
    }
    let mut bytes = Vec::new();
    let fits = |before: usize, additional: usize| {
        before
            .checked_add(additional)
            .is_some_and(|len| len <= limit)
    };
    let mut until_poll = 0;
    let mut append = |out: &mut Vec<u8>, mut source: &[u8], expired: &mut dyn FnMut() -> bool| {
        while !source.is_empty() {
            if until_poll == 0 {
                if expired() {
                    return false;
                }
                until_poll = 4096;
            }
            let (chunk, rest) = source.split_at(source.len().min(until_poll));
            out.extend_from_slice(chunk);
            until_poll -= chunk.len();
            source = rest;
        }
        true
    };
    for header in [
        super::dense_paths::HEADER,
        super::dense_paths::PREVIOUS_HEADER,
    ] {
        if let Some(body) = frame.strip_prefix(header) {
            return super::dense_paths::unfold(header, body, limit, expired);
        }
    }
    if let Some(body) = frame.strip_prefix(PATHS) {
        let mut previous = None;
        for row in body.strip_suffix('\n').ok_or_else(invalid)?.split('\n') {
            if expired() {
                return Ok(None);
            }
            let (dir, leaf) = row.rsplit_once('/').ok_or_else(invalid)?;
            if previous == Some(dir) || !dir.split('/').all(path_component) {
                return Err(invalid());
            }
            previous = Some(dir);
            let names = if leaf.contains(',') {
                leaf.strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .ok_or_else(invalid)?
            } else {
                leaf
            };
            for name in names.split(',') {
                if !path_component(name) {
                    return Err(invalid());
                }
                if !fits(bytes.len(), dir.len() + name.len() + 2)
                    || !append(&mut bytes, dir.as_bytes(), &mut expired)
                    || !append(&mut bytes, b"/", &mut expired)
                    || !append(&mut bytes, name.as_bytes(), &mut expired)
                    || !append(&mut bytes, b"\n", &mut expired)
                {
                    return Ok(None);
                }
            }
        }
        if bytes.len() <= frame.len() {
            return Err(invalid());
        }
        return Ok((!expired()).then_some(bytes));
    }
    if let Some(body) = frame.strip_prefix(LINES) {
        if !body.ends_with('\n') || body.contains('\0') {
            return Err(invalid());
        }
        for row in body.split_inclusive('\n') {
            let (n, line) = row.split_once("x ").ok_or_else(invalid)?;
            if n.starts_with('0') || !n.bytes().all(|c| c.is_ascii_digit()) {
                return Err(invalid());
            }
            let count = n.parse::<usize>().map_err(|_| invalid())?;
            if count > (limit - bytes.len()) / line.len() {
                return Ok(None);
            }
            for _ in 0..count {
                if !append(&mut bytes, line.as_bytes(), &mut expired) {
                    return Ok(None);
                }
            }
        }
        return Ok((!expired()).then_some(bytes));
    }
    let body = frame.strip_prefix(HEADER).ok_or_else(invalid)?;
    let Some((dictionary, parts)): Option<(Vec<String>, Vec<DecodedPart>)> =
        super::json::read_json_checked(body.as_bytes(), &mut expired).map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    if dictionary.is_empty() || parts.is_empty() || dictionary.iter().any(|entry| entry.is_empty())
    {
        return Err(invalid());
    }
    for part in parts {
        if expired() {
            return Ok(None);
        }
        match part {
            DecodedPart::Literal(text) => {
                if !fits(bytes.len(), text.len())
                    || !append(&mut bytes, text.as_bytes(), &mut expired)
                {
                    return Ok(None);
                }
            }
            DecodedPart::Prefix(index, suffix) => {
                let prefix = dictionary.get(index).ok_or_else(invalid)?;
                if !fits(bytes.len(), prefix.len().saturating_add(suffix.len()))
                    || !append(&mut bytes, prefix.as_bytes(), &mut expired)
                    || !append(&mut bytes, suffix.as_bytes(), &mut expired)
                {
                    return Ok(None);
                }
            }
            DecodedPart::Repeat(index, count) => {
                let text = dictionary.get(index).ok_or_else(invalid)?;
                if count < 2 {
                    return Err(invalid());
                }
                if !text
                    .len()
                    .checked_mul(count)
                    .is_some_and(|len| fits(bytes.len(), len))
                {
                    return Ok(None);
                }
                for _ in 0..count {
                    if !append(&mut bytes, text.as_bytes(), &mut expired) {
                        return Ok(None);
                    }
                }
            }
        }
    }
    Ok((!expired()).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brace_paths_preserve_order_and_reject_ambiguous_entries() {
        let dir = "workspace/packages/components/widgets";
        let input = format!("{dir}/one.rs\n{dir}/two.rs\n{dir}/two.rs\nother/q\n{dir}/last\n");
        let frame = fold_checked(&input, TransformId::PathFold, true, || false).unwrap();
        assert_eq!(
            frame,
            format!("{PATHS}{dir}/{{one.rs,two.rs,two.rs}}\nother/q\n{dir}/last\n")
        );
        assert_eq!(
            unfold_checked(&frame, input.len(), || false)
                .unwrap()
                .unwrap(),
            input.as_bytes()
        );
        assert!(
            unfold_checked(&frame, input.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        assert!(
            !fold_checked(&input, TransformId::PathFold, false, || false)
                .unwrap()
                .starts_with(PATHS)
        );
        for bad in ["a,b", "a}", "a b", "..", "a\\b", "x\r", "λ"] {
            assert!(brace_paths(&format!("{input}{dir}/{bad}\n"), &|| false).is_none());
        }
        for bad in [
            "a,b",
            "{a}",
            "{a,}",
            "{../a,b}",
            "{a,..}",
            "{a,{b}}",
            "{a,b}\n../dir/q",
        ] {
            assert!(unfold_checked(&format!("{PATHS}{dir}/{bad}\n"), 4096, || false).is_err());
        }
        let large = format!("{PATHS}{dir}/{{{}z}}\n", "a,".repeat(500));
        let mut polls = 0;
        assert!(
            unfold_checked(&large, 65536, || {
                polls += 1;
                polls > 3
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn counted_lines_are_opt_in_and_bounded() {
        let line = "λ/src/main.rs:18: retry\r\n";
        let raw = format!("{}ok\n{}", line.repeat(12), line.repeat(4));
        let fold = |s: &str, exp| fold_checked(s, TransformId::LineRuns, exp, || false).unwrap();
        let frame = fold(&raw, true);
        assert_eq!(frame, format!("{LINES}12x {line}1x ok\n4x {line}"));
        assert!(!fold(&raw, false).starts_with(LINES));
        assert!(!fold(raw.trim_end(), true).starts_with(LINES));
        assert_eq!(
            unfold_checked(&frame, raw.len(), || false)
                .unwrap()
                .unwrap(),
            raw.as_bytes()
        );
        assert!(
            unfold_checked(&frame, raw.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        for bad in [
            "", "0x a\n", "01x a\n", "+1x a\n", "2x a", "x \n", "2x \0\n",
        ] {
            assert!(unfold_checked(&format!("{LINES}{bad}"), 4096, || false).is_err());
        }
        let mut polls = 0;
        assert!(
            unfold_checked(&format!("{LINES}9999x \n"), 10000, || {
                polls += 1;
                polls > 2
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn sibling_paths_share_only_complete_directories() {
        let root = "/workspace/repeated-directory/".repeat(5);
        let input = format!("{root}é/a\r\n{root}ê/b\n{root}ë/c");
        let frame = fold_paths(&input, &|| false).unwrap();
        assert!(frame.len() < input.len());
        assert_eq!(
            unfold_checked(&frame, input.len(), || false)
                .unwrap()
                .unwrap(),
            input.as_bytes()
        );
        let unrelated = "foo/a\nbar/b";
        assert_eq!(fold_paths(unrelated, &|| false).unwrap(), unrelated);
    }

    #[test]
    fn short_style_distances_preserve_diagnostics_and_check_boundaries() {
        let input = "\x1b[1mλ:42\x1b[0m failed\n".repeat(64);
        let frame = fold_controls(&input, &|| false, true).unwrap();
        assert!(frame.starts_with(SHORT_SGR));
        assert!(is_frame(frame.as_bytes()));
        assert!(frame.ends_with(&"λ:42 failed\n".repeat(64)));
        assert_eq!(
            unfold_checked(&frame, input.len(), || false)
                .unwrap()
                .unwrap(),
            input.as_bytes()
        );
        assert!(
            unfold_checked(&frame, input.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        for code in ["010", "001", "0000", "0x0", "990"] {
            let bad = format!("{SHORT_SGR}[\"\\u001b[0m\"]\n{code}\nλ");
            assert!(unfold_checked(&bad, 4096, || false).is_err());
        }
        let wide = format!("\x1b[1m{}\x1b[0m", "x".repeat(100)).repeat(64);
        let old = fold_controls(&wide, &|| false, true).unwrap();
        assert!(old.starts_with(SGR));
        assert_eq!(
            unfold_checked(&old, wide.len(), || false).unwrap().unwrap(),
            wide.as_bytes()
        );
        let too_far = format!("\x1b[1m{}\x1b[0m\n", "x".repeat(100)).repeat(64);
        assert_eq!(fold_controls(&too_far, &|| false, true).unwrap(), too_far);
    }

    #[test]
    fn compact_styles_preserve_visible_text_and_bound_the_inverse() {
        let input = "α\x1b[1m\x1b[91merror\x1b[0m: invalid input\r\n".repeat(80);
        let frame = fold_controls(&input, &|| false, false).unwrap();
        let short = fold_controls(&input, &|| false, true).unwrap();
        assert!(short.starts_with(SHORT_SGR));
        assert!(short.len() < frame.len());
        assert_eq!(
            unfold_checked(&short, input.len(), || false)
                .unwrap()
                .unwrap(),
            input.as_bytes()
        );
        assert!(frame.starts_with(SGR));
        assert!(frame.ends_with(&"αerror: invalid input\r\n".repeat(80)));
        assert!(!frame.contains('\x1b'));
        assert_eq!(
            unfold_checked(&frame, input.len(), || false)
                .unwrap()
                .unwrap(),
            input.as_bytes()
        );
        assert!(
            unfold_checked(&frame, input.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        let mut polls = 0;
        assert!(
            unfold_checked(&frame, input.len(), || {
                polls += 1;
                polls == 15
            })
            .unwrap()
            .is_none()
        );
        for body in [
            "[\"\\u001b[0m\"]\n0010\nα",
            "[\"\\u001b[0m\"]\n0001\ntext",
            "[\"\\u001b[0m\"]\n0x00\ntext",
            "[\"\\u001b[0m\"]\n000\ntext",
            "[\"\\u001b[0m\"]\n0000\n\x1b[0m",
            "[\"\\u001b[?25h\"]\n0000\ntext",
            "[\"hidden\\u001b[31m\"]\n0000\ntext",
        ] {
            assert!(unfold_checked(&format!("{SGR}{body}"), 4096, || false).is_err());
        }
    }

    #[test]
    fn inverse_rejects_bad_parts_and_bounds_repeat_expansion() {
        for body in [
            r#"[["block"],[[1,10]]]"#,
            r#"[[""],[[0,12]]]"#,
            r#"[["block"],[[0,1]]]"#,
        ] {
            assert!(unfold_checked(&format!("{HEADER}{body}"), 1024, || false).is_err());
        }
        let frame = format!(r#"{HEADER}[["block"],[[0,{}]]]"#, usize::MAX);
        assert_eq!(unfold_checked(&frame, 1024, || false).unwrap(), None);
        assert_eq!(unfold_checked(&frame, 1024, || true).unwrap(), None);
    }

    #[test]
    fn inverse_polls_during_byte_expansion_not_just_between_parts() {
        let frame = format!(r#"{HEADER}[["{}"],[[0,128]]]"#, "a".repeat(512));
        let mut polls = 0;
        let output = unfold_checked(&frame, 128 * 512, || {
            polls += 1;
            polls >= 10
        });
        assert!(output.unwrap().is_none());
    }
}
