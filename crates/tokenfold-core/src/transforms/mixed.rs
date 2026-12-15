//! Lossless mixed text: byte ranges describe the spliced replacements in the visible body.

use serde::{Deserialize, Serialize};

use crate::TokenFoldError;
use crate::router::{SectionKind, split_sections_checked};
use crate::safety::parse_unambiguous_json_checked;

use super::json_prune::EvidenceProducer;
use super::text_select::{ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with_checked};
use super::{json, json_fold, log_fold};

pub(crate) const ID: &str = "mixed_sections";
pub(crate) const VERSION: &str = "1.2.0";
pub(crate) const HEADER: &str = "__tf_mixed1__\n";
const MAX_PATCHES: usize = 4096;
const CHUNK_BYTES: usize = 4096;

#[derive(Serialize, Deserialize)]
enum Encoding {
    #[serde(rename = "json")]
    Json {
        indent: i8,
        crlf: bool,
        columns: bool,
    },
    #[serde(rename = "log")]
    Log,
}

#[derive(Serialize, Deserialize)]
struct Patch(usize, usize, Encoding);

pub(crate) fn plan_selection(
    text: &str,
    query: &str,
    budget: usize,
    namespace: &str,
    max_items: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if text.starts_with("__tf_") || text.contains('\0') || budget >= text.len() {
        return None;
    }
    plan_with_checked(
        text,
        query,
        budget,
        namespace,
        EvidenceProducer::MixedSections,
        &expired,
        |text, query, budget| {
            let sections = split_sections_checked(text, &expired)?;
            if sections.len() < 2 {
                return None; // Pure logs and patches retain their dedicated selectors.
            }
            let mut spans = Vec::new();
            let mut available = max_items;
            for section in sections {
                if expired() {
                    return None;
                }
                let exact = &text[section.bytes.clone()];
                // Preserved prose/JSON/fences aren't eligible; give each candidate its share of
                // the visible budget, then let the caller admit the entire wire result.
                let local_budget =
                    (budget as u64 * exact.len() as u64 / text.len() as u64) as usize;
                let selected = match section.kind {
                    SectionKind::Log => super::log_select::select_spans(
                        exact,
                        query,
                        local_budget,
                        available,
                        false, // A mixed fragment may contain prose that resembles framework output.
                        &expired,
                    ),
                    SectionKind::Diff => {
                        super::diff::select_spans(exact, local_budget, available, &expired)
                    }
                    _ => None,
                };
                if let Some((local, used)) = selected {
                    if let Some(remaining) = &mut available {
                        *remaining = remaining.checked_sub(used)?;
                    }
                    spans.extend(local.into_iter().map(|span| SelectionSpan {
                        range: section.bytes.start + span.range.start
                            ..section.bytes.start + span.range.end,
                        keep: span.keep,
                    }));
                } else {
                    spans.push(SelectionSpan {
                        range: section.bytes,
                        keep: true,
                    });
                }
            }
            if expired() {
                return None;
            }
            coalesce_spans(spans)
        },
    )
}

pub(crate) fn fold_checked(
    text: &str,
    fold_columns: bool,
    log_min_lines: usize,
    expired: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    let unchanged = || text.as_bytes().to_vec();
    if text.starts_with("__tf_") || text.contains('\0') {
        return Some(unchanged());
    }
    let Some(sections) = split_sections_checked(text, &expired) else {
        return (!expired()).then(unchanged);
    };
    if sections.len() == 1 && sections[0].kind == SectionKind::Log {
        return Some(unchanged());
    }
    let mut body = Vec::new();
    let mut patches = Vec::new();
    let mut copied = 0;
    for section in sections {
        if expired() {
            return None;
        }
        let mut exact = &text[section.bytes.clone()];
        if section.kind == SectionKind::Log {
            // The nested log frame has its own line grammar; keep the outer separator literal.
            exact = exact
                .strip_suffix("\r\n")
                .or_else(|| exact.strip_suffix('\n'))
                .unwrap_or(exact);
        }
        let replacement = match section.kind {
            SectionKind::Json => fold_json(exact, fold_columns, &expired),
            SectionKind::Log => log_fold::fold_log_checked(exact, log_min_lines, &expired)
                .filter(|folded| {
                    folded.len() < exact.len()
                        && log_fold::round_trips_text_checked(exact.as_bytes(), folded, &expired)
                })
                .map(|folded| (folded.into_bytes(), Encoding::Log)),
            _ => None,
        };
        let Some((replacement, encoding)) = replacement else {
            continue;
        };
        append(
            &mut body,
            &text.as_bytes()[copied..section.bytes.start],
            text.len(),
            &expired,
        )?;
        patches.push(Patch(body.len(), replacement.len(), encoding));
        append(&mut body, &replacement, text.len(), &expired)?;
        copied = section.bytes.start + exact.len();
    }
    if expired() {
        return None;
    }
    if patches.is_empty() {
        return Some(unchanged());
    }
    append(&mut body, &text.as_bytes()[copied..], text.len(), &expired)?;
    let Some(headroom) = text.len().checked_sub(body.len() + HEADER.len() + 2) else {
        return Some(unchanged());
    };
    let mut wire = HEADER.as_bytes().to_vec();
    if !json::write_json_to_limited_checked(&patches, headroom, &mut wire, &expired).ok()? {
        return (!expired()).then(unchanged);
    }
    wire.push(b'\n');
    append(&mut wire, &body, text.len(), &expired)?;
    Some(wire)
}

fn fold_json(
    text: &str,
    fold_columns: bool,
    expired: &impl Fn() -> bool,
) -> Option<(Vec<u8>, Encoding)> {
    let compact = json::strip_whitespace(text.as_bytes(), expired)?;
    let (indent, crlf) = if compact == text.as_bytes() {
        (0, false)
    } else {
        let (first_line, next) = text.split_once('\n')?;
        let crlf = first_line.ends_with('\r');
        let indent = if next.starts_with('\t') {
            -1
        } else {
            i8::try_from(
                next.bytes()
                    .take(9)
                    .take_while(|&byte| byte == b' ')
                    .count(),
            )
            .ok()?
        };
        if indent == 0
            || render_json(&compact, indent, crlf, text.len(), expired).ok()?? != text.as_bytes()
        {
            return None;
        }
        (indent, crlf)
    };
    if fold_columns
        && let Some(value) = parse_unambiguous_json_checked(&compact, expired).ok()?
        && crate::codec::contains_folded_frame_checked(&value, &mut { expired }) == Some(false)
        && let Some(folded) =
            json_fold::fold_columns_checked(&compact, json_fold::Columns::Ordered, expired).ok()?
        && folded.len() < compact.len()
        && json_fold::unfold_json_limited_checked(&folded, compact.len(), expired)
            .ok()
            .flatten()
            .as_deref()
            == Some(&compact)
    {
        return Some((
            folded,
            Encoding::Json {
                indent,
                crlf,
                columns: true,
            },
        ));
    }
    (compact.len() < text.len()).then_some((
        compact,
        Encoding::Json {
            indent,
            crlf,
            columns: false,
        },
    ))
}

fn render_json(
    compact: &[u8],
    indent: i8,
    crlf: bool,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let indent = match indent {
        0 if !crlf => return Ok((compact.len() <= limit && !expired()).then(|| compact.to_vec())),
        -1 => b"\t",
        1..=8 => &b"        "[..indent as usize],
        _ => return Err(invalid()),
    };
    let Some(value) =
        parse_unambiguous_json_checked(compact, &mut expired).map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    let Some(pretty) = json::write_json_pretty_limited_checked(&value, indent, limit, &mut expired)
        .map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    if !crlf {
        return Ok(Some(pretty));
    }
    let mut output = Vec::new();
    for line in pretty.split_inclusive(|&byte| byte == b'\n') {
        let complete = if let Some(line) = line.strip_suffix(b"\n") {
            append(&mut output, line, limit, &mut expired)
                .and_then(|()| append(&mut output, b"\r\n", limit, &mut expired))
        } else {
            append(&mut output, line, limit, &mut expired)
        };
        if complete.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(output))
}

fn invalid() -> TokenFoldError {
    TokenFoldError::InvalidInput("invalid Tokenfold mixed text frame".into())
}

pub(crate) fn unfold_checked(
    frame: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    if frame.len() > limit || expired() {
        return Ok(None);
    }
    let (header, body) = frame
        .strip_prefix(HEADER)
        .and_then(|text| text.split_once('\n'))
        .ok_or_else(invalid)?;
    let Some(patches): Option<Vec<Patch>> =
        json::read_json_checked(header.as_bytes(), &mut expired).map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    if patches.is_empty() || patches.len() > MAX_PATCHES {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    let mut offset = 0;
    for Patch(start, len, encoding) in patches {
        if expired() {
            return Ok(None);
        }
        let end = start.checked_add(len).ok_or_else(invalid)?;
        let skipped = body.get(offset..start).ok_or_else(invalid)?;
        let span = body
            .get(start..end)
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        if append(&mut bytes, skipped.as_bytes(), limit, &mut expired).is_none() {
            return Ok(None);
        }
        let remaining = limit - bytes.len();
        let restored = match encoding {
            Encoding::Log => log_fold::unfold_log_frame_checked(span, remaining, &mut expired)?,
            Encoding::Json {
                indent,
                crlf,
                columns,
            } => {
                let Some(value) = parse_unambiguous_json_checked(span.as_bytes(), &mut expired)
                    .map_err(|_| invalid())?
                else {
                    return Ok(None);
                };
                if !value.is_array() && !value.is_object() {
                    return Err(invalid());
                }
                let compact = if columns {
                    match json_fold::checked_column_frames(&value, &mut expired) {
                        Some(true) => {}
                        Some(false) => return Err(invalid()),
                        None => return Ok(None),
                    }
                    let Some(compact) = json_fold::unfold_json_limited_checked(
                        span.as_bytes(),
                        remaining,
                        &mut expired,
                    )
                    .map_err(|_| invalid())?
                    else {
                        return Ok(None);
                    };
                    compact
                } else {
                    let Some(compact) = json::strip_whitespace(span.as_bytes(), &mut expired)
                    else {
                        return Ok(None);
                    };
                    compact
                };
                render_json(&compact, indent, crlf, remaining, &mut expired)?
            }
        };
        let Some(restored) = restored else {
            return Ok(None);
        };
        if append(&mut bytes, &restored, limit, &mut expired).is_none() {
            return Ok(None);
        }
        offset = end;
    }
    if append(&mut bytes, &body.as_bytes()[offset..], limit, &mut expired).is_none() || expired() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn append(
    out: &mut Vec<u8>,
    bytes: &[u8],
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Option<()> {
    if bytes.len() > limit.checked_sub(out.len())? {
        return None;
    }
    for chunk in bytes.chunks(CHUNK_BYTES) {
        if expired() {
            return None;
        }
        out.extend_from_slice(chunk);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_inverse_refuses_invalid_ranges_and_bounded_layout_expansion() {
        let kind = r#"{"json":{"indent":0,"crlf":false,"columns":false}}"#;
        for ranges in [
            format!("[[1,2,{kind}]]"),
            format!("[[2,2,{kind}],[2,2,{kind}]]"),
            format!("[[2,{},{}]]", usize::MAX, kind),
        ] {
            let frame = format!("{HEADER}{ranges}\né[]");
            assert!(unfold_checked(&frame, 2048, || false).is_err());
        }

        let body = format!("[{}0]", "0,".repeat(60));
        let layout = r#"{"json":{"indent":8,"crlf":true,"columns":false}}"#;
        let frame = format!("{HEADER}[[0,{},{}]]\n{body}", body.len(), layout);
        assert_eq!(unfold_checked(&frame, frame.len(), || false).unwrap(), None);
        assert_eq!(unfold_checked(&frame, 2048, || true).unwrap(), None);
    }

    #[test]
    fn exact_layout_declines_noncanonical_number_spelling() {
        let original = "first\r\n[\r\n  1e+10,\r\n  2.0\r\n]\r\nlast";
        assert_eq!(
            fold_checked(original, true, 3, || false).unwrap(),
            original.as_bytes()
        );
    }

    #[test]
    fn inverse_rejects_duplicate_columns_in_nested_patch() {
        let data = r#"{"child":{"__tf_cols__":["id","id"],"__tf_rows__":[[1,2]]}}"#;
        let kind = r#"{"json":{"indent":0,"crlf":false,"columns":true}}"#;
        let frame = format!("{HEADER}[[0,{},{}]]\n{data}", data.len(), kind);
        assert!(unfold_checked(&frame, 2048, || false).is_err());
    }
}
