//! Fold repeated cells or rank rows with json_prune; publish only original text spans.

use std::{collections::HashMap, ops::Range};

use serde_json::{Map, Value};

use super::json_prune::{
    EvidenceProducer, LossyOptions, PruneAttempt, PruneCounter, PruneInput, QueryRanking,
    prune_with_counts,
};
use super::text_select::{ReversibleTextPlan, SelectionSpan, coalesce_spans, plan_with_checked};
use crate::relevance::PruningQuery;
use crate::token_estimator::ByteHeuristicEstimator;

pub(crate) const TRANSFORM_ID: &str = "table_select";
pub(crate) const TRANSFORM_VERSION: &str = "1.0.0";

pub(crate) fn plan_selection(
    text: &str,
    query: &str,
    budget: usize,
    namespace: &str,
    max_items: Option<usize>,
    expired: impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    if expired() || text.len() > crate::sdk::MAX_RESTORE_BYTES || text.contains('\0') {
        return None;
    }
    plan_with_checked(
        text,
        query,
        budget,
        namespace,
        EvidenceProducer::TableSelect,
        &expired,
        |text, query, budget| select_rows(text, query, budget, max_items, &expired),
    )
}

enum Layout {
    Delimited(char),
    Markdown,
    Fixed(Vec<usize>),
}

impl Layout {
    fn detect(header: &str, second: &str) -> Option<Self> {
        if header.contains('|') && second.contains('|') && second.contains("---") {
            let rule = Self::Markdown.cells(second)?;
            if rule.len() == Self::Markdown.cells(header)?.len()
                && rule.iter().all(|cell| {
                    let dashes = cell.trim_matches(':');
                    dashes.len() >= 3 && dashes.bytes().all(|b| b == b'-')
                })
            {
                return Some(Self::Markdown);
            }
            return None;
        }
        if header.contains('\t') {
            return Some(Self::Delimited('\t'));
        }
        if header.contains(',') {
            return Some(Self::Delimited(','));
        }
        if !second.bytes().all(|b| matches!(b, b' ' | b'-')) {
            return None;
        }
        let starts: Vec<_> = second
            .match_indices(" -")
            .take(64)
            .map(|(i, _)| i + 1)
            .collect();
        (second.starts_with('-') && !starts.is_empty()).then_some(Self::Fixed(starts))
    }

    fn cells<'a>(&self, line: &'a str) -> Option<Vec<&'a str>> {
        if line.is_empty() || line.len() > 64 * 1024 || line.contains('\r') {
            return None;
        }
        let mut cells = Vec::new();
        match self {
            Self::Delimited(delimiter) => {
                // Quotes must close on this physical line. Never split a multiline record.
                let mut quoted = false;
                for field in line.split(|c| {
                    if c == '"' {
                        quoted = !quoted;
                    }
                    c == *delimiter && !quoted
                }) {
                    if cells.len() == 64 {
                        return None;
                    }
                    let field = field.trim();
                    let value = if field.contains('"') {
                        let inner = field.strip_prefix('"')?.strip_suffix('"')?;
                        if inner.replace("\"\"", "").contains('"') {
                            return None;
                        }
                        inner.trim()
                    } else {
                        field
                    };
                    cells.push(value);
                }
                if quoted {
                    return None;
                }
            }
            Self::Markdown => {
                if line.contains("\\|") || line.contains('\x60') {
                    return None;
                }
                let line = line.trim();
                let line = line.strip_prefix('|').unwrap_or(line);
                let line = line.strip_suffix('|').unwrap_or(line);
                cells.extend(line.split('|').take(65).map(str::trim));
            }
            Self::Fixed(starts) => {
                if !line.is_ascii() || line.contains('\t') {
                    return None;
                }
                let mut offset = 0;
                for &end in starts {
                    let field = line.get(offset..end)?;
                    if !field.ends_with(' ') {
                        return None;
                    }
                    cells.push(field.trim());
                    offset = end;
                }
                cells.push(line[offset..].trim());
            }
        }
        (2..=64).contains(&cells.len()).then_some(cells)
    }
}

fn visit_rows<'a>(
    text: &'a str,
    expired: &impl Fn() -> bool,
    mut visit: impl FnMut(&[&str], Vec<&'a str>, Range<usize>),
) -> Option<usize> {
    if expired() || text.len() > crate::sdk::MAX_RESTORE_BYTES || text.contains('\0') {
        return None;
    }
    let mut lines = text.lines();
    let header = lines.next()?;
    let layout = Layout::detect(header, lines.next()?)?;
    let keys = layout.cells(header)?;
    for (i, key) in keys.iter().enumerate() {
        if key.is_empty() || key.len() > 128 || keys[..i].contains(key) {
            return None;
        }
    }
    let mut lines = text.split_inclusive('\n');
    let mut offset = lines.next()?.len();
    if !matches!(layout, Layout::Delimited(_)) {
        offset += lines.next()?.len();
    }
    let header_end = offset;
    for (index, line) in lines.enumerate() {
        if expired() || index >= 8192 || index >= 65536 / keys.len() {
            return None;
        }
        let fields = layout.cells(line.lines().next()?)?;
        if fields.len() != keys.len() {
            return None;
        }
        visit(&keys, fields, offset..offset + line.len());
        offset += line.len();
    }
    (!expired()).then_some(header_end)
}

pub(super) fn repeated_cells(
    input: &str,
    expired: &impl Fn() -> bool,
) -> Option<Vec<Range<usize>>> {
    let mut seen = HashMap::new();
    let mut ranges = Vec::new();
    visit_rows(input, expired, |_, fields, _| {
        for cell in fields.into_iter().filter(|cell| cell.len() >= 16) {
            seen.entry(cell)
                .and_modify(|repeated| *repeated = true)
                .or_insert(false);
            // Layout returns slices of input, excluding padding and enclosing quotes.
            let start = cell.as_ptr().addr() - input.as_ptr().addr();
            ranges.push(start..start + cell.len());
        }
    })?;
    ranges.retain(|range| !expired() && seen[&input[range.clone()]]);
    (!expired()).then_some(ranges)
}

fn select_rows(
    text: &str,
    query: &str,
    budget: usize,
    max_items: Option<usize>,
    mut expired: &impl Fn() -> bool,
) -> Option<Vec<SelectionSpan>> {
    let mut spans = vec![SelectionSpan {
        range: 0..0,
        keep: true,
    }];
    let mut rows = Vec::new();
    let header_end = visit_rows(text, expired, |keys, fields, range| {
        let mut row = Map::new();
        for (&key, field) in keys.iter().zip(fields) {
            let value = match field {
                "true" | "false" => Value::Bool(field == "true"),
                _ => field
                    .parse::<serde_json::Number>()
                    .map(Value::Number)
                    .unwrap_or_else(|_| Value::from(field)),
            };
            row.insert(key.into(), value);
        }
        // The empty header is reserved for source identity, even for duplicate rows.
        row.insert(String::new(), Value::from(spans.len()));
        rows.push(Value::Object(row));
        spans.push(SelectionSpan { range, keep: false });
    })?;
    spans[0].range.end = header_end;
    let query = PruningQuery::new(query);
    let mut ranking = query.as_ref().map(QueryRanking::new);
    // Only the row selector uses the estimate. The pipeline counts the complete frame.
    let PruneAttempt::Selected(selected, _) = prune_with_counts(
        PruneInput::Admitted(Value::Array(rows)),
        &LossyOptions {
            preserve_paths: Vec::new(),
            ratio: budget as f64 / text.len() as f64,
            namespace: String::new(),
        },
        (2, max_items),
        true,
        ranking.as_mut(),
        None,
        PruneCounter::Bounded(&ByteHeuristicEstimator, &mut expired),
    )
    .ok()?
    else {
        return None;
    };
    let kept = selected.json.as_array()?;
    if kept.is_empty() || expired() {
        return None;
    }
    for row in kept {
        spans.get_mut(row.get("")?.as_u64()? as usize)?.keep = true;
    }
    coalesce_spans(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

    #[test]
    fn reversible_rows_keep_header_failure_and_query_match_exactly() {
        let header = "name,status,detail\r\n";
        let failure = "other,503,\"service, down\"\r\n";
        let hit = "priority,200,\"a \"\"quoted\"\" value\"";
        let filler = "ordinary,200,unchanged\r\n".repeat(100);
        let text = format!("{header}{filler}{failure}{filler}{hit}");
        let plan = plan_selection(&text, "priority", text.len() / 2, "sdk", Some(2), || false)
            .expect("two retained rows");
        assert_eq!(plan.originals.len(), 2);
        let store = RetrievalStore::memory();
        for item in &plan.originals {
            assert_eq!(item.bytes, filler.as_bytes());
            assert_eq!(item.producer, EvidenceProducer::TableSelect);
            store.store(&item.bytes, "sdk", None).unwrap();
        }
        let RetrievalOutcome::Found(restored) =
            resolve_markers(&plan.wire, Some(&store), "sdk", &["sdk".into()], None).unwrap()
        else {
            panic!("table should restore");
        };
        assert_eq!(restored.bytes, text.as_bytes());
    }

    #[test]
    fn headers_and_rows_are_never_split() {
        for (header, ordinary, hit) in [
            ("name\tage\n", "bob\t42\n", "priority\t30\n"),
            (
                "| name | age |\n| --- | --- |\n",
                "| bob | 42 |\n",
                "| priority | 30 |\n",
            ),
            (
                "Name      Age\n--------  ---\n",
                "Bob       42\n",
                "priority  30\n",
            ),
        ] {
            let text = format!("{header}{}{hit}", ordinary.repeat(32));
            let spans = select_rows(&text, "priority", text.len(), Some(1), &|| false).unwrap();
            let kept: String = spans
                .iter()
                .filter(|s| s.keep)
                .map(|s| &text[s.range.clone()])
                .collect();
            assert_eq!(kept, format!("{header}{hit}"));
        }
    }

    #[test]
    fn repeated_cell_offsets_preserve_source_order_and_exclude_headers() {
        for (header, row) in [
            ("id,description\r\n", "1,\"unchanged, café 1234\"\r\n"),
            ("id\tdescription\n", "1\tunchanged, café 1234\n"),
            (
                "| id | description |\n| --- | --- |\n",
                "| 1 | unchanged, café 1234 |\n",
            ),
            (
                "id  description\n--  ----------------------\n",
                "1   unchanged text 1234  \n",
            ),
        ] {
            let text = format!("{header}{row}{row}");
            let ranges = repeated_cells(&text, &|| false).unwrap();
            assert_eq!(ranges.len(), 2);
            assert!(ranges[0].start >= header.len() && ranges[0].end <= ranges[1].start);
            let expected = if row.is_ascii() {
                "unchanged text 1234"
            } else {
                "unchanged, café 1234"
            };
            for range in ranges {
                assert_eq!(&text[range], expected);
            }
        }
        let text = "abcdefghijklmnop,id\nabcdefghijklmnop,1\nshort,1\n";
        assert!(repeated_cells(text, &|| false).unwrap().is_empty());
    }

    #[test]
    fn ambiguous_records_or_expiry_decline_selection() {
        for input in [
            "name,name\none,1\ntwo,2\n",
            "name,age\none,1\ntwo,2,3\n",
            "name,age\none,1\n\"multi,\nline\",2\n",
            "name,age\none,1\nx\"y\",2\n",
            "name|age\n---|---\none|1\nx\\|y|2\n",
            "name  age\n----  ---\none   1\ntoolong 2\n",
        ] {
            assert!(repeated_cells(input, &|| false).is_none());
            assert!(select_rows(input, "", input.len(), Some(1), &|| false).is_none());
        }
        let text = "name,age\none,1\ntwo,2\n";
        assert!(repeated_cells(text, &|| true).is_none());
        assert!(select_rows(text, "", text.len(), Some(1), &|| true).is_none());
    }
}
