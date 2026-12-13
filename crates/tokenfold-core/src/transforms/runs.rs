//! Shared exact text frame for path listings, runs, and terminal presentation controls.

use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::{TokenFoldError, modes::TransformId};

pub(crate) const HEADER: &str = "__tf_nativefold1__\n";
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
    expired: impl Fn() -> bool,
) -> Option<String> {
    if input.len() > crate::sdk::MAX_RESTORE_BYTES
        || input.starts_with("__tf_")
        || input.contains('\0')
    {
        return Some(input.into());
    }
    match kind {
        TransformId::TerminalCleanup => fold_controls(input, &expired),
        TransformId::TableFold => fold_table(input, &expired),
        TransformId::PathFold => fold_paths(input, &expired),
        TransformId::LineRuns => fold_runs(input, input.split_inclusive('\n'), &expired),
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
            fold_runs(input, stanzas, &expired)
        }
        _ => unreachable!("not a native text fold"),
    }
}

fn fold_controls(input: &str, expired: &impl Fn() -> bool) -> Option<String> {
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
    if super::terminal::visit_controls(input, expired, |span| {
        first.get_or_insert(span.start);
        if let Some(previous) = pending.take() {
            if previous.end == span.start {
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
    encode(input, dictionary, parts, expired)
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
    encode(input, dictionary, parts, expired)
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
        return Some(input.into());
    }
    encode(input, dictionary, parts, expired)
}

fn fold_runs<'a>(
    input: &'a str,
    units: impl Iterator<Item = &'a str>,
    expired: &impl Fn() -> bool,
) -> Option<String> {
    let mut parts = Vec::new();
    let mut dictionary = Vec::new();
    let mut indices = HashMap::new();
    let mut offset = 0;
    let mut inline_from = 0;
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
    if dictionary.is_empty() {
        return Some(input.into());
    }
    if inline_from < input.len() {
        parts.push(Part::Literal(&input[inline_from..]));
    }
    encode(input, dictionary, parts, expired)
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
    dictionary: Vec<&str>,
    parts: Vec<Part<'_>>,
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
    let body = frame.strip_prefix(HEADER).ok_or_else(invalid)?;
    if frame.len() > limit || expired() {
        return Ok(None);
    }
    let Some((dictionary, parts)): Option<(Vec<String>, Vec<DecodedPart>)> =
        super::json::read_json_checked(body.as_bytes(), &mut expired).map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    if dictionary.is_empty() || parts.is_empty() || dictionary.iter().any(|entry| entry.is_empty())
    {
        return Err(invalid());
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
