//! Deterministic extractive prose selection. This planner does not publish or encode markers.

use std::ops::Range;

use crate::relevance::{Bm25Index, Chunk};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionSpan {
    pub range: Range<usize>,
    pub keep: bool,
}

/// Rank intact text spans by BM25 against the caller's query. Preserve headings,
/// the first and last spans, and fenced blocks. The output partitions every source
/// byte in order; adjacent decisions coalesce into one span. The budget counts
/// visible UTF-8 bytes, not token or marker overhead. With no query signal, no
/// possible savings, or a budget below the protected floor, leave the input intact.
pub fn select(text: &str, query: &str, budget: usize) -> Option<Vec<SelectionSpan>> {
    if budget >= text.len() || !query.chars().any(char::is_alphanumeric) {
        return None;
    }
    let mut spans = segments(text);
    spans.first_mut()?.keep = true;
    spans.last_mut()?.keep = true;
    let protected = spans
        .iter()
        .filter(|span| span.keep)
        .map(|span| span.range.len())
        .sum::<usize>();
    let mut remaining = budget.checked_sub(protected)?;
    let chunks: Vec<_> = spans
        .iter()
        .enumerate()
        .map(|(index, span)| Chunk {
            id: index.to_string(),
            text: text[span.range.clone()].to_owned(),
        })
        .collect();
    let scores = Bm25Index::build_for_prose(&chunks).scores(query);
    if !scores.iter().any(|&score| score > 0.0) {
        return None;
    }
    let mut ranked: Vec<_> = (0..spans.len())
        .filter(|&index| !spans[index].keep)
        .collect();
    ranked.sort_unstable_by(|&left, &right| {
        scores[right]
            .total_cmp(&scores[left])
            .then_with(|| left.cmp(&right))
    });
    for index in ranked {
        let span = &mut spans[index];
        if let Some(rest) = remaining.checked_sub(span.range.len()) {
            span.keep = true;
            remaining = rest;
        }
    }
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

fn segments(text: &str) -> Vec<SelectionSpan> {
    let mut spans: Vec<SelectionSpan> = Vec::new();
    let mut offset = 0;
    let mut fence: Option<(u8, usize)> = None;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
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
            if !in_block && !heading {
                for (index, character) in line.char_indices() {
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
    spans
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

    #[test]
    fn missing_signal_and_impossible_budgets_leave_prose_inline() {
        let source = "Intro. This document describes an escalation port. Finish.";
        assert!(select(source, "🦀", 24).is_none());
        assert!(select(source, "quokka", 24).is_none());
        assert!(select(source, "escalation", 10).is_none());
        assert!(select(source, "escalation", source.len()).is_none());
    }
}
