//! Reversible selection for recognized build/test logs, after lossless folding.

use crate::relevance::{Bm25Index, Chunk};
use crate::transforms::json_prune::EvidenceProducer;
use crate::transforms::text_select::{
    ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with,
};

use super::signals::{LogSignal, diagnostic_continuation, log_signal};

pub(crate) const TRANSFORM_ID: &str = "log_select";
pub(crate) const TRANSFORM_VERSION: &str = "1.1.0";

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
            select_spans(text, query, budget, max_items, &expired).map(|(spans, _)| spans)
        },
    )
}

pub(crate) fn select_spans(
    text: &str,
    query: &str,
    budget: usize,
    max_items: Option<usize>,
    expired: &impl Fn() -> bool,
) -> Option<(Vec<SelectionSpan>, usize)> {
    let mut spans = Vec::new();
    let mut offset = 0;
    let mut remaining = budget;
    let limit = max_items.unwrap_or(usize::MAX);
    let mut available = limit;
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
                            && lines.peek().is_some_and(|next| {
                                diagnostic_continuation(next)
                                    || log_signal(next) == LogSignal::TraceStart
                            }))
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
    coalesce_spans(spans).map(|spans| (spans, limit - available))
}

#[cfg(all(test, feature = "tiktoken"))]
mod tests {
    use super::*;
    use crate::retrieval_store::{
        RetrievalOutcome, RetrievalStore, TEXT_FRAME_KEY, resolve_markers,
    };
    use std::fmt::Write;

    #[test]
    fn keeps_the_complete_chained_traceback_on_line_67() {
        let traceback = concat!(
            "Traceback (most recent call last):\r\n",
            "  File \"inventory.py\", line 41, in reserve\r\n",
            "    ledger.fetch(batch)\r\n",
            "OSError: inventory ledger unavailable\r\n",
            "\r\n",
            "During handling of the above exception, another exception occurred:\r\n",
            "\r\n",
            "Traceback (most recent call last):\r\n",
            "  File \"tests/test_inventory.py\", line 83, in test_reserve_batch\r\n",
            "    reserve(batch)\r\n",
            "RuntimeError: failed to reserve batch 4821\r\n",
        );
        let mut input = String::from(
            "============================= test session starts ==============================\r\n",
        );
        let append_filler = |input: &mut String, rows: std::ops::Range<usize>| {
            for row in rows {
                writeln!(
                    input,
                    "tests/test_inventory.py::test_reserve_batch_{row:04} PASSED [worker gw{}] in {} ms\r",
                    row % 8,
                    10 + row % 67
                )
                .unwrap();
            }
        };
        append_filler(&mut input, 1..66);
        input.push_str(traceback);
        append_filler(&mut input, 66 + traceback.lines().count()..999);
        input.push_str("================== 1 failed, 987 passed in 42.37s ==================\r\n");
        assert_eq!(input.lines().count(), 1000);
        assert_eq!(input.lines().nth(66), traceback.lines().next());
        assert_eq!(
            crate::router::detect(input.as_bytes()),
            crate::router::ContentKind::BuildLog
        );

        let plan = plan_selection(&input, "", input.len() * 3 / 10, "sdk", None, || false)
            .expect("the build log can be selected");
        let frame: serde_json::Value = serde_json::from_slice(&plan.wire).unwrap();
        assert!(
            frame[TEXT_FRAME_KEY]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_str)
                .any(|kept| kept.contains(traceback)),
            "the entire chained traceback, including both blank separators, must stay inline"
        );

        let estimator = crate::token_estimator::configured_estimator();
        assert!(estimator.info().is_exact);
        let original = estimator.count_bytes(input.as_bytes());
        let compressed = estimator.count_bytes(&plan.wire);
        assert!(
            compressed * 100 <= original * 15,
            "{original} → {compressed} tokens"
        );

        let store = RetrievalStore::memory();
        for item in &plan.originals {
            assert_eq!(
                store.store(&item.bytes, "sdk", None).unwrap().hash,
                item.hash
            );
        }
        let RetrievalOutcome::Found(restored) =
            resolve_markers(&plan.wire, Some(&store), "sdk", &["sdk".into()], None).unwrap()
        else {
            panic!("the original log must restore");
        };
        assert_eq!(restored.bytes, input.as_bytes());
    }
}
