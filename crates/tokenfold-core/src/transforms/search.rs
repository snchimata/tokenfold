//! Exact path folding and reversible ranking for `path:line[:column]:excerpt` search output.

use std::collections::HashMap;

use crate::TokenFoldError;
use crate::relevance::score_prose_checked;
use crate::transforms::json_prune::EvidenceProducer;
use crate::transforms::text_select::{
    ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with_checked,
};

pub const TRANSFORM_ID: &str = "search_fold";
pub const TRANSFORM_VERSION: &str = "1.0.0";
pub const SELECT_ID: &str = "search_select";
pub const SELECT_VERSION: &str = "1.1.0";
pub(crate) const HEADER: &str = "__tf_searchfold1__\n";
const MAX_KEPT_PER_PATH: usize = 8;
const MAX_KEPT: usize = 30;

pub(crate) fn plan_selection(
    text: &str,
    query: &str,
    budget: usize,
    namespace: &str,
    max_items: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    let exact_query = query.trim();
    if exact_query.is_empty()
        || text.len() > crate::sdk::MAX_RESTORE_BYTES
        || text.contains('\0')
        || expired()
    {
        return None;
    }
    let limit = max_items.unwrap_or(MAX_KEPT).min(MAX_KEPT);
    plan_with_checked(
        text,
        query,
        budget,
        namespace,
        EvidenceProducer::SearchSelect,
        &expired,
        |text, query, budget| {
            let mut offset = 0;
            let mut remaining = budget;
            let mut available = limit;
            let mut by_path = HashMap::new();
            let mut spans = Vec::new();
            let mut paths = Vec::new();
            let mut chunks = Vec::new();
            let mut has_literal = false;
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
                let literal = line.contains(exact_query);
                has_literal |= literal;
                let error = excerpt
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(super::signals::is_error_word);
                let keep = literal || error;
                if keep {
                    let (count, errors) = by_path.entry(path).or_insert((0, 0));
                    *errors += usize::from(error);
                    if *errors > MAX_KEPT_PER_PATH {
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
                chunks.push(format!("{path} {excerpt}"));
                offset += line.len();
            }
            let scores = score_prose_checked(chunks.iter().map(String::as_str), query, &expired)?;
            if expired() || (!has_literal && !scores.iter().any(|&score| score > 0.0)) {
                return None;
            }
            let mut ranked: Vec<_> = scores
                .iter()
                .enumerate()
                .filter_map(|(i, &score)| (!spans[i].keep && score > 0.0).then_some(i))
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
                let (count, _) = by_path.entry(paths[index]).or_insert((0, 0));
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
            if !has_literal
                && !spans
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

    fn thousand_hits(literal_count: usize) -> (String, Vec<String>) {
        let mut input = String::new();
        let mut exact = Vec::new();
        for index in 0..1000 {
            let hit = if index < literal_count {
                let line = format!("src/crowded.rs:{index}:needle key at marker {index}\r\n");
                exact.push(line.clone());
                line
            } else {
                format!(
                    "src/search/folder_{:03}.rs:{index}:the needle points toward the recorded key\r\n",
                    index / 7
                )
            };
            input.push_str(&hit);
        }
        (input, exact)
    }

    fn assert_exact_search_selection(input: &str, literals: &[String], plan: &ReversibleTextPlan) {
        use crate::retrieval_store::{
            RetrievalOutcome, RetrievalStore, TEXT_FRAME_KEY, resolve_markers,
        };

        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        let visible = frame[TEXT_FRAME_KEY]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<String>();
        for literal in literals {
            assert!(
                visible.contains(literal.as_str()),
                "missing literal row {literal:?}"
            );
        }
        assert!(visible.lines().count() <= 30);
        let store = RetrievalStore::memory();
        for item in &plan.originals {
            assert_eq!(
                store.store(&item.bytes, "mine", None).unwrap().hash,
                item.hash
            );
        }
        let RetrievalOutcome::Found(restored) =
            resolve_markers(&plan.wire, Some(&store), "mine", &["mine".into()], None).unwrap()
        else {
            panic!("expected exact search restore");
        };
        assert_eq!(restored.bytes, input.as_bytes());
    }

    #[test]
    fn thousand_search_hits_keep_all_literals_within_thirty_lines_and_restore() {
        let (input, literals) = thousand_hits(12);
        let plan = plan_selection(&input, "needle key", input.len() / 4, "mine", None, || {
            false
        })
        .expect("feasible exact matches should compress");
        assert_exact_search_selection(&input, &literals, &plan);
    }

    #[test]
    fn exact_search_hits_over_the_global_cap_or_budget_do_not_get_dropped() {
        let (input, _) = thousand_hits(31);
        assert!(
            plan_selection(&input, "needle key", input.len() / 4, "mine", None, || {
                false
            })
            .is_none()
        );
        let (input, _) = thousand_hits(12);
        assert!(
            plan_selection(&input, "needle key", input.len(), "mine", Some(8), || false).is_none()
        );
        assert!(plan_selection(&input, "needle key", 120, "mine", None, || false).is_none());
    }

    #[test]
    fn exact_search_matches_include_the_location_prefix() {
        let input: String = (0..40)
            .map(|i| format!("src/crowded.rs:{i}:a routine inventory note\r\n"))
            .collect();
        let plan = plan_selection(
            &input,
            "src/crowded.rs:31:",
            input.len(),
            "mine",
            None,
            || false,
        )
        .expect("exact full-row match should compress");
        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        assert!(
            frame[crate::retrieval_store::TEXT_FRAME_KEY]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_str)
                .any(|part| part.contains("src/crowded.rs:31:a routine inventory note\r\n"))
        );
    }

    #[test]
    #[ignore = "wall-clock qualification; run the release test on a quiet runner"]
    fn search_selection_latency_for_thousand_hits() {
        use std::time::{Duration, Instant};

        let (input, literals) = thousand_hits(12);
        let run = || {
            plan_selection(&input, "needle key", input.len() / 4, "mine", None, || {
                false
            })
            .expect("feasible exact matches should compress")
        };
        let expected = run();
        assert_exact_search_selection(&input, &literals, &expected);
        for _ in 0..2 {
            std::hint::black_box(run());
        }
        let mut samples = [Duration::ZERO; 21];
        for elapsed in &mut samples {
            let start = Instant::now();
            let output = run();
            *elapsed = start.elapsed();
            assert_eq!(output.wire, expected.wire, "C16 rendered frame drifted");
            std::hint::black_box(output);
        }
        samples.sort_unstable();
        let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
        println!("C16: 1,000 hits, 21 samples, planner including reversible frame p95={p95:?}");
        assert!(p95 < Duration::from_millis(5), "C16 planner exceeded 5 ms");
    }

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
