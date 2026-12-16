//! Deterministic extractive prose selection and reversible frame proposals.

use std::ops::Range;

use crate::relevance::score_prose_checked;
use crate::retrieval_store::{
    TEXT_FRAME_KEY, contains_inline_marker_checked, hex_sha256_checked, is_safe_path_component,
};
use crate::transforms::json_prune::{DroppedItem, EvidenceProducer, marker_json};

pub const TRANSFORM_ID: &str = "text_select";
pub const TRANSFORM_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionSpan {
    pub range: Range<usize>,
    pub keep: bool,
}

/// A screened frame that is not yet publishable. Its originals must be committed
/// atomically, and the complete wire representation must pass the caller's budget.
#[derive(Debug)]
pub struct ReversibleTextPlan {
    pub wire: Vec<u8>,
    pub originals: Vec<DroppedItem>,
}

/// Frame one superseded tool result with the same exact-text inverse as prose.
pub fn plan_superseded_read(
    text: &str,
    policy: &crate::CompressionPolicy,
    expired: &dyn Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if !policy.read_lifecycle
        || !policy.lossy_preserve.is_empty()
        || policy.preserve_patterns.is_some()
        || text.len() > crate::sdk::MAX_RESTORE_BYTES
        || policy
            .original_rewrite_guard(text.as_bytes(), expired)
            .is_some()
    {
        return None;
    }
    plan_with_checked(
        text,
        "",
        0,
        &policy.retrieval_namespace,
        EvidenceProducer::ReadLifecycle,
        expired,
        |text, _, _| {
            Some(vec![SelectionSpan {
                range: 0..text.len(),
                keep: false,
            }])
        },
    )
}

/// Encode one existing SHA-256 reference per dropped run. Does not open the store.
pub fn plan_reversible(
    text: &str,
    query: &str,
    visible_budget: usize,
    namespace: &str,
) -> Option<ReversibleTextPlan> {
    plan_reversible_checked(text, query, visible_budget, namespace, &|| false)
}

pub(crate) fn plan_reversible_checked(
    text: &str,
    query: &str,
    visible_budget: usize,
    namespace: &str,
    expired: &(impl Fn() -> bool + ?Sized),
) -> Option<ReversibleTextPlan> {
    plan_with_checked(
        text,
        query,
        visible_budget,
        namespace,
        EvidenceProducer::TextSelect,
        expired,
        |text, query, budget| select_units(text, query, budget, true, expired),
    )
}

pub(crate) fn plan_ranked_checked(
    text: &str,
    query: &str,
    visible_budget: usize,
    namespace: &str,
    expired: &(impl Fn() -> bool + ?Sized),
    scorer: &dyn crate::budget::ProseScorer,
) -> Option<ReversibleTextPlan> {
    plan_with_checked(
        text,
        query,
        visible_budget,
        namespace,
        EvidenceProducer::TextSelect,
        expired,
        |text, query, budget| rank_units(text, query, budget, true, expired, Some(scorer)),
    )
}

pub(crate) fn plan_with_checked(
    text: &str,
    query: &str,
    visible_budget: usize,
    namespace: &str,
    producer: EvidenceProducer,
    expired: &(impl Fn() -> bool + ?Sized),
    select: impl FnOnce(&str, &str, usize) -> Option<Vec<SelectionSpan>>,
) -> Option<ReversibleTextPlan> {
    if expired()
        || !is_safe_path_component(namespace)
        || crate::transforms::redaction::contains_secret(text.as_bytes())
        || contains_inline_marker_checked(text.as_bytes(), expired) != Some(false)
    {
        return None;
    }
    let spans = select(text, query, visible_budget)?;
    let mut originals = Vec::new();
    let mut parts = Vec::with_capacity(spans.len());
    for (index, span) in spans.into_iter().enumerate() {
        if expired() {
            return None;
        }
        let exact = &text[span.range];
        let part = if span.keep {
            serde_json::Value::String(exact.to_owned())
        } else {
            let hash = hex_sha256_checked(exact.as_bytes(), expired)?;
            let marker = marker_json(&hash, namespace);
            originals.push(DroppedItem {
                hash,
                bytes: exact.as_bytes().to_vec(),
                pointer: format!("/{TEXT_FRAME_KEY}/{index}"),
                producer,
            });
            marker
        };
        parts.push(part);
    }
    let wire = super::json::write_json_limited_checked(
        &serde_json::json!({ (TEXT_FRAME_KEY): parts }),
        text.len().checked_sub(1)?,
        expired,
    )
    .ok()??;
    Some(ReversibleTextPlan { wire, originals })
}

/// Rank intact text spans by BM25 against the caller's query. Preserve headings,
/// the first and last spans, and fenced blocks. The output partitions every source
/// byte in order; adjacent decisions coalesce into one span. The budget counts
/// visible UTF-8 bytes, not token or marker overhead. With no query signal, no
/// possible savings, or a budget below the protected floor, leave the input intact.
pub fn select(text: &str, query: &str, budget: usize) -> Option<Vec<SelectionSpan>> {
    select_units(text, query, budget, true, &|| false)
}

pub(crate) fn select_units(
    text: &str,
    query: &str,
    budget: usize,
    split_sentences: bool,
    expired: &(impl Fn() -> bool + ?Sized),
) -> Option<Vec<SelectionSpan>> {
    rank_units(text, query, budget, split_sentences, expired, None)
}

fn rank_units(
    text: &str,
    query: &str,
    budget: usize,
    split_sentences: bool,
    expired: &(impl Fn() -> bool + ?Sized),
    scorer: Option<&dyn crate::budget::ProseScorer>,
) -> Option<Vec<SelectionSpan>> {
    if budget >= text.len() || !query.chars().any(char::is_alphanumeric) {
        return None;
    }
    let mut spans = segments(text, split_sentences, expired)?;
    if scorer.is_some() && !(2..=24).contains(&spans.len()) {
        return None;
    }
    spans.first_mut()?.keep = true;
    spans.last_mut()?.keep = true;
    let protected = spans
        .iter()
        .filter(|span| span.keep)
        .map(|span| span.range.len())
        .sum::<usize>();
    let mut remaining = budget.checked_sub(protected)?;
    let scores = score_prose_checked(
        spans.iter().map(|span| &text[span.range.clone()]),
        query,
        expired,
    )?;
    if !scores.iter().any(|&score| score > 0.0) {
        return None;
    }
    let model_scores = if let Some(scorer) = scorer {
        // Keep the strongest lexical evidence even if the model ranks it last.
        let best = scores.iter().copied().reduce(f64::max)?;
        let anchor = spans.get_mut(scores.iter().position(|&score| score == best)?)?;
        if !anchor.keep {
            remaining = remaining.checked_sub(anchor.range.len())?;
            anchor.keep = true;
        }
        if expired() || spans.iter().all(|span| span.keep) {
            return None;
        }
        let groups = spans
            .iter()
            .map(|span| text[span.range.clone()].to_owned())
            .collect::<Vec<_>>();
        let values = scorer.scores(query, &groups)?;
        if expired() || values.len() != spans.len() || !values.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(values)
    } else {
        None
    };
    let mut ranked: Vec<_> = (0..spans.len())
        .filter(|&index| !spans[index].keep)
        .collect();
    let priority = model_scores.as_ref().unwrap_or(&scores);
    ranked.sort_unstable_by(|&left, &right| {
        // Only compare ranks: model scores and lexical scores have different scales.
        priority[right]
            .total_cmp(&priority[left])
            .then_with(|| scores[right].total_cmp(&scores[left]))
            .then_with(|| left.cmp(&right))
    });
    // The visible budget is a ceiling. Avoid filling it with low-ranked
    // spans and extra recovery markers. Keep ties at the quartile boundary.
    if let Some(values) = &model_scores {
        let mut order = values.clone();
        order.sort_unstable_by(|a, b| b.total_cmp(a));
        let cutoff = order[order.len().div_ceil(4) - 1];
        ranked.retain(|&i| values[i] >= cutoff);
    }
    for index in ranked {
        if expired() {
            return None;
        }
        let span = &mut spans[index];
        if let Some(rest) = remaining.checked_sub(span.range.len()) {
            span.keep = true;
            remaining = rest;
        }
    }
    // A relevant span that cannot fit must not turn an unrelated remainder into a selection.
    if !spans
        .iter()
        .zip(scores)
        .any(|(span, score)| span.keep && score > 0.0)
    {
        return None;
    }
    let merged = coalesce_spans(spans)?;
    (!expired()).then_some(merged)
}

pub(crate) fn coalesce_spans(spans: Vec<SelectionSpan>) -> Option<Vec<SelectionSpan>> {
    let mut merged: Vec<SelectionSpan> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut().filter(|last| last.keep == span.keep) {
            last.range.end = span.range.end;
        } else {
            merged.push(span);
        }
    }
    merged.iter().any(|span| !span.keep).then_some(merged)
}

fn segments(
    text: &str,
    split_sentences: bool,
    expired: &(impl Fn() -> bool + ?Sized),
) -> Option<Vec<SelectionSpan>> {
    let mut spans: Vec<SelectionSpan> = Vec::new();
    let mut offset = 0;
    let mut fence: Option<(u8, usize)> = None;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if expired() {
            return None;
        }
        let end = offset + line.len();
        let trimmed = line.trim();
        if trimmed.is_empty() && fence.is_none() {
            if let Some(last) = spans.last_mut() {
                last.range.end = end;
            }
        } else {
            let first = trimmed.as_bytes().first().copied();
            let marker = first
                .filter(|&byte| matches!(byte, b'~' | b'\x60'))
                .and_then(|byte| {
                    let count = trimmed.bytes().take_while(|&other| other == byte).count();
                    (count >= 3).then_some((byte, count))
                });
            let in_block = fence.is_some() || marker.is_some();
            if let Some((byte, count)) = marker {
                match fence {
                    Some((open, width))
                        if byte == open && count >= width && trimmed[count..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    None => fence = Some((byte, count)),
                    _ => {}
                }
            }
            let heading =
                is_heading(trimmed) || lines.peek().is_some_and(|line| is_underline(line.trim()));
            let mut start = spans.last().map_or(0, |previous| previous.range.end);
            if split_sentences && !in_block && !heading {
                let mut next_check = 4096;
                for (index, character) in line.char_indices() {
                    if index >= next_check {
                        if expired() {
                            return None;
                        }
                        next_check = index.saturating_add(4096);
                    }
                    if offset + index < start
                        || !matches!(character, '.' | '!' | '?' | '。' | '！' | '？')
                    {
                        continue;
                    }
                    let tail = &line[index + character.len_utf8()..];
                    let next = tail.trim_start_matches([
                        '”', '’', '"', '\'', '」', '』', '）', ')', '。', '！', '？',
                    ]);
                    let boundary = matches!(character, '。' | '！' | '？')
                        || next.starts_with(char::is_whitespace);
                    if boundary {
                        let next = next.trim_start();
                        if next.is_empty() {
                            break;
                        }
                        let stop = end - next.len();
                        if stop > start {
                            spans.push(SelectionSpan {
                                range: start..stop,
                                keep: false,
                            });
                            start = stop;
                        }
                    }
                }
            }
            spans.push(SelectionSpan {
                range: start..end,
                keep: in_block || heading,
            });
        }
        offset = end;
    }
    Some(spans)
}

fn is_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&byte| byte == b'#').count();
    ((1..=6).contains(&hashes) && line[hashes..].starts_with(char::is_whitespace))
        || is_underline(line)
}

fn is_underline(line: &str) -> bool {
    line.len() >= 3
        && matches!(line.as_bytes()[0], b'=' | b'-')
        && line.bytes().all(|byte| byte == line.as_bytes()[0])
}

#[cfg(test)]
mod tests {
    use super::select;
    use crate::retrieval_store::{MarkerKind, RetrievalOutcome, RetrievalStore, resolve_markers};

    #[test]
    fn reversible_frame_restores_every_byte_and_fails_closed_without_all_originals() {
        let filler = "The port staff checks the inventory before dispatch. ";
        let answer = "線路的重試延遲是七秒。";
        let input = format!(
            "Intro.\r\n{}{}{}\r\nEnd.\r\n",
            filler.repeat(10),
            answer,
            filler.repeat(10)
        );
        let plan = super::plan_reversible(&input, "線路重試延遲是多少？", input.len() / 4, "mine")
            .unwrap();
        assert!(plan.wire.len() < input.len());
        assert!(
            crate::retrieval_store::contains_inline_marker_checked(&plan.wire, || false).unwrap()
        );
        assert!(std::str::from_utf8(&plan.wire).unwrap().contains(answer));
        assert!(plan.originals.len() >= 2);
        let store = RetrievalStore::memory();
        for item in &plan.originals[..plan.originals.len() - 1] {
            assert_eq!(
                store.store(&item.bytes, "mine", None).unwrap().hash,
                item.hash
            );
        }
        let allowed = ["mine".to_owned()];
        let restore =
            |budget| resolve_markers(&plan.wire, Some(&store), "mine", &allowed, budget).unwrap();
        assert_eq!(restore(None), RetrievalOutcome::Missing);
        let final_run = plan.originals.last().unwrap();
        store.store(&final_run.bytes, "mine", None).unwrap();
        let RetrievalOutcome::Found(restored) = restore(None) else {
            panic!("text restore failed")
        };
        assert_eq!(restored.kind, Some(MarkerKind::Text));
        assert_eq!(restored.marker_count, plan.originals.len());
        assert_eq!(restored.bytes, input.as_bytes());
        assert!(matches!(
            restore(Some(input.len() - 1)),
            RetrievalOutcome::OverBudget { .. }
        ));
        assert_eq!(
            resolve_markers(&plan.wire, Some(&store), "other", &["other".into()], None).unwrap(),
            RetrievalOutcome::Unauthorized
        );
    }

    #[test]
    fn malformed_versioned_text_frames_are_not_plain_passthrough() {
        for malformed in [
            br#"{"$tf_text_v1":[],"$tf_text_v1":[]}"#.as_slice(),
            br#"{"$tf_text_v1":["inline only"]}"#,
            br#"{"$tf_text_v1":["inline",17]}"#,
            br#"{"$tf_text_v1":{}}"#,
        ] {
            assert!(resolve_markers(malformed, None, "default", &[], None).is_err());
        }
    }

    #[test]
    fn keeps_buried_answer_headings_and_edges_within_byte_budget() {
        let answer = "The escalation port is 4821.";
        let filler = "The contractor files the same routine paperwork for the daily delivery. ";
        let input = format!(
            "Intro.\r\nOverview\r\n--------\r\n{}{} {}\r\n## Operations\r\n{}\r\nEnd.\r\n",
            filler.repeat(6),
            answer,
            filler.repeat(6),
            filler.repeat(4),
        );
        let budget = input.len() * 3 / 10;
        let spans = select(&input, "What is the escalation port?", budget).unwrap();
        let mut offset = 0;
        let mut visible = String::new();
        for span in spans {
            assert_eq!(offset, span.range.start);
            offset = span.range.end;
            if span.keep {
                visible.push_str(&input[span.range]);
            }
        }
        assert_eq!(offset, input.len());
        assert!(visible.len() <= budget);
        for exact in [
            "Intro.\r\n",
            "Overview\r\n--------\r\n",
            answer,
            "## Operations\r\n",
            "End.\r\n",
        ] {
            assert!(visible.contains(exact), "{visible:?}");
        }
        assert!(!visible.contains(&filler.repeat(6)));
    }

    #[test]
    fn cjk_matching_does_not_require_whitespace_between_words_or_sentences() {
        let answer = "工單的重試延遲為七秒。";
        let filler = "今天在港口有許多貨船。";
        let source = format!(
            "導言。{}{}{}完結。",
            filler.repeat(12),
            answer,
            filler.repeat(12)
        );
        let budget = source.len() * 3 / 10;
        let plans = select(&source, "工單重試延遲多久？", budget).unwrap();
        assert_eq!(
            plans,
            select(&source, "工單重試延遲多久？", budget).unwrap()
        );
        let visible: String = plans
            .iter()
            .filter(|span| span.keep)
            .map(|span| &source[span.range.clone()])
            .collect();
        assert!(visible.starts_with("導言。"));
        assert!(visible.ends_with("完結。"));
        assert!(visible.contains(answer));
        assert!(visible.len() <= budget);
    }

    struct Fixed(Option<Vec<f64>>);

    impl crate::budget::ProseScorer for Fixed {
        fn scores(&self, _: &str, _: &[String]) -> Option<Vec<f64>> {
            self.0.clone()
        }
    }

    #[test]
    fn ranked_plan_keeps_lexical_evidence_and_recovers_the_exact_omission() {
        let filler = "The harbor crew reviewed the cargo manifest ".repeat(12) + ".\n";
        let input = format!(
            "Start.\nRetry delay is seven seconds.\n{filler}Pause before trying again.\nEnd."
        );
        let plan = super::plan_ranked_checked(
            &input,
            "retry delay",
            input.len() - filler.len(),
            "mine",
            &|| false,
            &Fixed(Some(vec![0., -100., 1., 2., 0.])),
        )
        .unwrap();
        assert_eq!(plan.originals.len(), 1);
        assert_eq!(plan.originals[0].bytes, filler.as_bytes());
        let wire = std::str::from_utf8(&plan.wire).unwrap();
        assert!(wire.contains("Retry delay is seven seconds."));
        assert!(wire.contains("Pause before trying again."));
    }

    #[test]
    fn ranked_selection_leaves_room_unused_and_keeps_tied_evidence() {
        let text = "Start. Retry tomorrow. North. South. Noise. More. Extra. End.";
        let spans = super::rank_units(
            text,
            "retry",
            text.len() - 1,
            true,
            &|| false,
            Some(&Fixed(Some(vec![0., 0., 5., 5., 1., 1., 1., 0.]))),
        )
        .unwrap();
        let kept: String = spans
            .iter()
            .filter(|s| s.keep)
            .map(|s| &text[s.range.clone()])
            .collect();
        assert_eq!(kept, "Start. Retry tomorrow. North. South. End.");
    }

    #[test]
    fn ranked_selection_rejects_missing_signal_invalid_scores_and_large_batches() {
        let input = "Start. Retry tomorrow. Pause briefly. End.";
        let run = |text, query, scores| {
            super::rank_units(text, query, 30, true, &|| false, Some(&Fixed(scores)))
        };
        assert!(run(input, "retry", Some(vec![1.; 4])).is_some());
        for invalid in [None, Some(vec![1.; 3]), Some(vec![f64::NAN; 4])] {
            assert!(run(input, "retry", invalid).is_none());
        }
        assert!(run(input, "unrelated", Some(vec![1.; 4])).is_none());
        let large = "Retry. ".repeat(25);
        assert!(run(&large, "retry", Some(vec![1.; 25])).is_none());
    }

    #[test]
    fn missing_signal_and_impossible_budgets_leave_prose_inline() {
        let source = "Intro. This document describes an escalation port. Finish.";
        assert!(select(source, "🦀", 24).is_none());
        assert!(select(source, "quokka", 24).is_none());
        assert!(select(source, "escalation", 10).is_none());
        assert!(select(source, "escalation", source.len()).is_none());
    }
}
