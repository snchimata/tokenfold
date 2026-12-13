//! Reversible whole-line comment and blank elision after lossless folds.

use super::json_prune::EvidenceProducer;
use super::text_select::{ReversibleTextPlan, SelectionSpan, plan_with_checked};

pub(crate) const TRANSFORM_ID: &str = "config_compact";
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
        EvidenceProducer::ConfigCompact,
        &expired,
        |text, _, budget| select(text, budget, max_items.unwrap_or(usize::MAX), &expired),
    )
}

// Accept only single-line assignments. In a multiline scalar even a blank can be data.
fn assignment(line: &str) -> Option<char> {
    let split = line.find(['=', ':'])?;
    let separator = line.as_bytes()[split] as char;
    let (key, value) = (&line[..split], &line[split + 1..]);
    if !crate::router::config_key(key.trim_end_matches([' ', '\t']))
        || (separator == ':' && !value.is_empty() && !value.starts_with([' ', '\t']))
    {
        return None;
    }
    let value = value.trim_start_matches([' ', '\t']);
    if value.starts_with(['"', '\'']) {
        let quote = value.as_bytes()[0] as char;
        let (body, after) = value[1..].split_once(quote)?;
        let after = after.trim_start();
        if body.contains('\\') || (!after.is_empty() && !after.starts_with(['#', ';'])) {
            return None;
        }
    } else if value.starts_with(['|', '>', '!', '&', '{', '[']) || value.ends_with('\\') {
        return None;
    }
    Some(separator)
}

fn select(
    text: &str,
    mut budget: usize,
    mut items: usize,
    expired: &impl Fn() -> bool,
) -> Option<Vec<SelectionSpan>> {
    let mut spans: Vec<SelectionSpan> = Vec::new();
    let mut offset = 0;
    let mut dialect = None;
    let mut assigned = false;
    let mut wire_room = text.len();
    for raw in text.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if expired() || line.contains('\r') {
            return None;
        }
        let trimmed = line.trim_matches([' ', '\t']);
        let keep = !trimmed.is_empty() && !trimmed.starts_with(['#', ';']);
        let separator =
            if trimmed.starts_with(';') || (trimmed.starts_with('[') && trimmed.ends_with(']')) {
                Some('=')
            } else if trimmed == "---" {
                Some(':')
            } else if keep {
                assigned = true;
                Some(assignment(trimmed)?)
            } else {
                None
            };
        if let Some(separator) = separator
            && *dialect.get_or_insert(separator) != separator
        {
            return None;
        }
        // Indentation can introduce INI continuation values.
        if dialect == Some('=') && !trimmed.is_empty() && line.starts_with([' ', '\t']) {
            return None;
        }
        if keep {
            budget = budget.checked_sub(raw.len())?;
            items = items.checked_sub(1)?;
            wire_room = wire_room.checked_sub(raw.len())?;
        }
        let end = offset + raw.len();
        if let Some(last) = spans.last_mut().filter(|span| span.keep == keep) {
            last.range.end = end;
        } else {
            if !keep {
                // Each elided run must fit at least its SHA-256 hex digest on the wire.
                wire_room = wire_room.checked_sub(64)?;
            }
            spans.push(SelectionSpan {
                range: offset..end,
                keep,
            });
        }
        offset = end;
    }
    (assigned && spans.len() > 1 && !expired()).then_some(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

    #[test]
    fn only_comments_and_blanks_leave_the_visible_document() {
        for (prefix, marker, suffix) in [
            (
                "service:\r\n  host: localhost\r\n",
                "  #",
                "  port: 5800 # keep me",
            ),
            (
                "[service]\r\nhost = \"a#b\"\r\n",
                "#",
                "port = 5800 # keep me",
            ),
            (
                "[service]\r\nhost=localhost\r\n",
                ";",
                "port=5800 ; keep me",
            ),
        ] {
            let notes = format!("{marker} deployment notes 東京\r\n \t\r\n").repeat(32);
            let input = format!("{prefix}{notes}{suffix}");
            let budget = prefix.len() + suffix.len();
            let plan = plan_selection(&input, "", budget, "mine", Some(3), || false).unwrap();
            assert_eq!(plan.originals.len(), 1);
            assert_eq!(plan.originals[0].bytes, notes.as_bytes());
            assert_eq!(plan.originals[0].producer, EvidenceProducer::ConfigCompact);
            let store = RetrievalStore::memory();
            store.store(notes.as_bytes(), "mine", None).unwrap();
            let RetrievalOutcome::Found(restored) =
                resolve_markers(&plan.wire, Some(&store), "mine", &["mine".into()], None).unwrap()
            else {
                panic!("config restore failed");
            };
            assert_eq!(restored.bytes, input.as_bytes());
            assert!(select(&input, budget - 1, 3, &|| false).is_none());
            assert!(select(&input, budget, 2, &|| false).is_none());
            assert!(select(&input, budget, 3, &|| true).is_none());
        }
    }

    #[test]
    fn ambiguous_or_multiline_values_are_not_elided() {
        assert!(select("a: 1\nb: 2\n", 10, 2, &|| false).is_none());
        for input in [
            "key: |-\n  # literal\n  more: data\n",
            "key: &block >\n  # literal\n",
            "key: \"continued\n# literal\nend: value\"\n",
            "key = '''\n# literal\nother = '''\n",
            "[section]\nkey=value\\\n# continuation\n",
            "[section]\nkey=value\n  # continuation\n",
            "a: 1\n;not: a YAML comment\nb: 2\n",
            "# only comments\n\n",
        ] {
            let input = format!("{}{}", "# discardable note\n".repeat(20), input);
            assert!(
                select(&input, input.len(), 10, &|| false).is_none(),
                "{input}"
            );
        }
    }
}
