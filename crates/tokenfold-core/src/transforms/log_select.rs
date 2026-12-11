//! Reversible selection for recognized build/test logs, after lossless folding.

use crate::relevance::{Bm25Index, Chunk};
use crate::transforms::json_prune::EvidenceProducer;
use crate::transforms::text_select::{
    ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with,
};

use super::signals::{LogSignal, diagnostic_continuation, log_signal};

pub(crate) const TRANSFORM_ID: &str = "log_select";
pub(crate) const TRANSFORM_VERSION: &str = "1.0.0";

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
    plan_with(
        text,
        query,
        budget,
        namespace,
        EvidenceProducer::LogSelect,
        |text, query, budget| {
            let mut spans = Vec::new();
            let mut offset = 0;
            let mut remaining = budget;
            let mut available = max_items.unwrap_or(usize::MAX);
            let mut in_diagnostic = false;
            let mut lines = text.split_inclusive('\n').peekable();
            while let Some(line) = lines.next() {
                if expired() {
                    return None;
                }
                let signal = log_signal(line);
                let keep = match signal {
                    LogSignal::Diagnostic | LogSignal::TraceStart | LogSignal::Summary => true,
                    LogSignal::Other => {
                        in_diagnostic
                            && (diagnostic_continuation(line)
                                || line.trim().is_empty()
                                    && lines
                                        .peek()
                                        .is_some_and(|next| diagnostic_continuation(next)))
                    }
                };
                in_diagnostic = keep && signal != LogSignal::Summary;
                if keep {
                    remaining = remaining.checked_sub(line.len())?;
                    available = available.checked_sub(1)?;
                }
                spans.push(SelectionSpan {
                    range: offset..offset + line.len(),
                    keep,
                });
                offset += line.len();
            }
            if !spans.iter().any(|span| span.keep) {
                return None;
            }
            if available > 0 && query.chars().any(char::is_alphanumeric) {
                let chunks: Vec<_> = spans
                    .iter()
                    .enumerate()
                    .map(|(index, span)| Chunk {
                        id: index.to_string(),
                        text: text[span.range.clone()].to_owned(),
                    })
                    .collect();
                let scores = Bm25Index::build_for_prose(&chunks).scores(query);
                if expired() {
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
                    let span = &mut spans[index];
                    if let Some(rest) = remaining.checked_sub(span.range.len()) {
                        span.keep = true;
                        remaining = rest;
                        available -= 1;
                    }
                }
            }
            coalesce_spans(spans)
        },
    )
}
