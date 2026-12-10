//! Exact path folding and reversible ranking for `path:line[:column]:excerpt` search output.

use std::collections::HashMap;

use crate::TokenFoldError;
use crate::relevance::{Bm25Index, Chunk};
use crate::transforms::json_prune::EvidenceProducer;
use crate::transforms::text_select::{
    ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with,
};

pub const TRANSFORM_ID: &str = "search_fold";
pub const TRANSFORM_VERSION: &str = "1.0.0";
pub const SELECT_ID: &str = "search_select";
pub const SELECT_VERSION: &str = "1.0.0";
pub(crate) const HEADER: &str = "__tf_searchfold1__\n";
const MAX_KEPT_PER_PATH: usize = 8;
const MAX_KEPT: usize = 64;

pub(crate) fn plan_selection(
    text: &str,
    query: &str,
    budget: usize,
    namespace: &str,
    max_items: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if text.len() > crate::sdk::MAX_RESTORE_BYTES || text.contains('\0') || expired() {
        return None;
    }
    let limit = max_items.unwrap_or(MAX_KEPT).min(MAX_KEPT);
    plan_with(
        text,
        query,
        budget,
        namespace,
        EvidenceProducer::SearchSelect,
        |text, query, budget| {
            let mut offset = 0;
            let mut remaining = budget;
            let mut available = limit;
            let mut by_path = HashMap::new();
            let mut spans = Vec::new();
            let mut paths = Vec::new();
            let mut chunks = Vec::new();
            for line in text.split_inclusive('\n') {
                if expired() {
                    return None;
                }
                let (path, suffix) = crate::router::search_parts(line)?;
                let (_, excerpt) = suffix[1..].split_once(':')?;
                let excerpt = excerpt
                    .split_once(':')
                    .filter(|(column, _)| {
                        !column.is_empty() && column.bytes().all(|byte| byte.is_ascii_digit())
                    })
                    .map_or(excerpt, |(_, excerpt)| excerpt);
                let keep = excerpt
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|word| {
                        ["error", "fatal", "panic"]
                            .iter()
                            .any(|level| word.eq_ignore_ascii_case(level))
                    });
                if keep {
                    let count = by_path.entry(path).or_insert(0);
                    if *count >= MAX_KEPT_PER_PATH {
                        return None;
                    }
                    remaining = remaining.checked_sub(line.len())?;
                    available = available.checked_sub(1)?;
                    *count += 1;
                }
                spans.push(SelectionSpan {
                    range: offset..offset + line.len(),
                    keep,
                });
                paths.push(path);
                chunks.push(Chunk {
                    id: spans.len().to_string(),
                    text: format!("{path} {excerpt}"),
                });
                offset += line.len();
            }
            let scores = Bm25Index::build_for_prose(&chunks).scores(query);
            if expired() || !scores.iter().any(|&score| score > 0.0) {
                return None;
            }
            let mut ranked: Vec<_> = (0..spans.len())
                .filter(|&i| !spans[i].keep && scores[i] > 0.0)
                .collect();
            ranked.sort_unstable_by(|&left, &right| {
                scores[right]
                    .total_cmp(&scores[left])
                    .then_with(|| left.cmp(&right))
            });
            for index in ranked {
                if expired() {
                    return None;
                }
                if available == 0 {
                    break;
                }
                let count = by_path.entry(paths[index]).or_insert(0);
                let span = &mut spans[index];
                if *count < MAX_KEPT_PER_PATH
                    && let Some(rest) = remaining.checked_sub(span.range.len())
                {
                    span.keep = true;
                    remaining = rest;
                    available -= 1;
                    *count += 1;
                }
            }
            if !spans
                .iter()
                .zip(scores)
                .any(|(span, score)| span.keep && score > 0.0)
            {
                return None;
            }
            coalesce_spans(spans)
        },
    )
}

pub(crate) fn fold_checked(input: &str, mut expired: impl FnMut() -> bool) -> Option<String> {
    if input.len() > crate::sdk::MAX_RESTORE_BYTES
        || input.starts_with(HEADER)
        || input.contains('\0')
    {
        return Some(input.into());
    }
    let mut paths = Vec::new();
    let mut by_path = HashMap::new();
    let mut hits = Vec::new();
    for line in input.split_inclusive('\n') {
        if expired() {
            return None;
        }
        let Some((path, suffix)) = crate::router::search_parts(line) else {
            return Some(input.into());
        };
        let index = *by_path.entry(path).or_insert_with(|| {
            paths.push(path);
            paths.len() - 1
        });
        hits.push((index, suffix));
    }
    if paths.len() == hits.len() {
        return Some(input.into());
    }
    let payload = serde_json::to_string(&(paths, hits)).ok()?;
    if expired() {
        return None;
    }
    if HEADER.len() + payload.len() >= input.len() {
        return Some(input.into());
    }
    Some(format!("{HEADER}{payload}"))
}

/// `None` means the bounded inverse exceeded its byte or time allowance.
pub(crate) fn unfold_checked(
    input: &str,
    max_bytes: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid Tokenfold search frame".into());
    let payload = input.strip_prefix(HEADER).ok_or_else(invalid)?;
    if input.len() > max_bytes || expired() {
        return Ok(None);
    }
    let (paths, hits): (Vec<String>, Vec<(usize, String)>) =
        serde_json::from_str(payload).map_err(|_| invalid())?;
    if hits.is_empty()
        || paths
            .iter()
            .any(|path| path.is_empty() || path.contains(['\r', '\n', '\0']))
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    let hit_count = hits.len();
    for (position, (index, suffix)) in hits.into_iter().enumerate() {
        if expired() {
            return Ok(None);
        }
        let path = paths.get(index).ok_or_else(invalid)?;
        let valid_line = suffix
            .strip_prefix(':')
            .and_then(|rest| rest.split_once(':'))
            .is_some_and(|(number, _)| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            });
        if !valid_line
            || suffix.contains('\0')
            || suffix.strip_suffix('\n').unwrap_or(&suffix).contains('\n')
            || (position + 1 < hit_count && !suffix.ends_with('\n'))
        {
            return Err(invalid());
        }
        if bytes
            .len()
            .saturating_add(path.len())
            .saturating_add(suffix.len())
            > max_bytes
        {
            return Ok(None);
        }
        bytes.extend_from_slice(path.as_bytes());
        bytes.extend_from_slice(suffix.as_bytes());
    }
    Ok((!expired()).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_lines_and_unshared_paths_stay_inline() {
        for input in [
            "src/a.rs:1:needle\nwarning: no continuation permitted\n",
            "src/a.rs:1:needle\nsrc/b.rs:2:other hit\n",
        ] {
            assert_eq!(fold_checked(input, || false).unwrap(), input);
        }
    }

    #[test]
    fn inverse_rejects_invalid_indices_and_obeys_budget() {
        let invalid = format!("{HEADER}[[\"src/a.rs\"],[[1,\":1:hit\"]]]");
        assert!(unfold_checked(&invalid, 4096, || false).is_err());
        let input =
            "src/toolchain/compilation/reporting/known-issues/target/configuration.txt:006:hit\r\n"
                .repeat(10);
        let frame = fold_checked(&input, || false).unwrap();
        assert!(frame.starts_with(HEADER));
        assert_eq!(
            unfold_checked(&frame, input.len() - 1, || false).unwrap(),
            None
        );
        assert_eq!(
            unfold_checked(&frame, input.len(), || false).unwrap(),
            Some(input.into_bytes())
        );
    }
}
