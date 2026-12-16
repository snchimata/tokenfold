//! Extract verbatim text nodes, not rendered DOM text: never run scripts, apply CSS,
//! decode entities or resolve links. Decline markup requiring browser error recovery.

use std::ops::Range;

use super::json_prune::EvidenceProducer;
use super::text_select::{ReversibleTextPlan, SelectionSpan, plan_with_checked};

pub(crate) const TRANSFORM_ID: &str = "html_extract";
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
        EvidenceProducer::HtmlExtract,
        &expired,
        |text, _, mut budget| {
            let nodes = extract(text, &expired)?;
            if nodes.len() > max_items.unwrap_or(usize::MAX) {
                return None;
            }
            let mut spans = Vec::with_capacity(2 * nodes.len() + 1);
            let mut offset = 0;
            for range in nodes {
                budget = budget.checked_sub(range.len())?;
                spans.push(SelectionSpan {
                    range: offset..range.start,
                    keep: false,
                });
                offset = range.end;
                spans.push(SelectionSpan { range, keep: true });
            }
            spans.push(SelectionSpan {
                range: offset..text.len(),
                keep: false,
            });
            Some(spans)
        },
    )
}

fn extract(input: &str, expired: &impl Fn() -> bool) -> Option<Vec<Range<usize>>> {
    // ASCII folding preserves byte offsets into the original UTF-8.
    let folded = input.to_ascii_lowercase();
    let mut rest = folded.as_str();
    let mut stack = Vec::new();
    let mut nodes = Vec::new();
    let (mut active, mut hidden, mut found) = (false, false, false);
    while !rest.is_empty() {
        if expired() {
            return None;
        }
        let n = rest.find('<').unwrap_or(rest.len());
        if active && !hidden && !rest[..n].trim_ascii().is_empty() {
            if nodes.len() >= 512 {
                return None;
            }
            let start = input.len() - rest.len();
            nodes.push(start..start + n);
        }
        rest = &rest[n..];
        if rest.is_empty() {
            break;
        }
        if let Some(comment) = rest.strip_prefix("<!--") {
            let (body, tail) = comment.split_once("-->")?;
            if body.contains("--") || body.starts_with('>') {
                return None;
            }
            rest = tail;
            continue;
        }
        let (tag, tail) = rest[1..].split_once('>')?;
        rest = tail;
        if tag.trim_ascii_end() == "!doctype html" && stack.is_empty() && !found {
            continue;
        }
        if let Some(close) = tag.strip_prefix('/') {
            let (name, parent_active, parent_hidden) = stack.pop()?;
            if close.trim_ascii_end() != name {
                return None;
            }
            active = parent_active;
            hidden = parent_hidden;
            continue;
        }
        let end = tag
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag.len());
        let name = &tag[..end];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        let suppressed = suppressed_attributes(&tag[end..])?;
        match name {
            "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr" => continue,
            "script" | "style" | "title" | "textarea" | "iframe" => {
                let (body, tail) = rest.split_once(&format!("</{name}>"))?;
                if name == "script" && body.contains("<!--") {
                    return None;
                }
                rest = tail;
                continue;
            }
            "svg" | "math" | "plaintext" | "xmp" | "noembed" | "noframes" | "noscript" => {
                return None;
            }
            _ => {}
        }
        if stack.len() >= 128 || tag.ends_with('/') {
            return None;
        }
        stack.push((name, active, hidden));
        hidden |= suppressed || matches!(name, "head" | "nav" | "aside" | "footer" | "template");
        if !hidden && matches!(name, "main" | "article") {
            if active && name == "article" {
                continue;
            }
            if found {
                return None;
            }
            found = true;
            active = true;
        }
    }
    (stack.is_empty() && !nodes.is_empty()).then_some(nodes)
}

fn suppressed_attributes(mut attrs: &str) -> Option<bool> {
    let mut hidden = false;
    loop {
        attrs = attrs.trim_ascii_start();
        if attrs.is_empty() || attrs == "/" {
            return Some(hidden);
        }
        let end = attrs
            .find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '/')
            .unwrap_or(attrs.len());
        let key = &attrs[..end];
        if key.is_empty() || key.contains(['<', '"', '\'']) {
            return None;
        }
        hidden |= matches!(key, "hidden" | "inert");
        attrs = attrs[end..].trim_ascii_start();
        let Some(val) = attrs.strip_prefix('=') else {
            continue;
        };
        let val = val.trim_ascii_start();
        let first = val.chars().next()?;
        let value;
        if matches!(first, '"' | '\'') {
            (value, attrs) = val[1..].split_once(first)?;
            if !attrs.is_empty()
                && !attrs.starts_with(|c: char| c.is_ascii_whitespace() || c == '/')
            {
                return None;
            }
        } else {
            (value, attrs) = val.split_at(
                val.find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(val.len()),
            );
            if value.contains(['<', '"', '\'', '=', '\x60']) {
                return None;
            }
        }
        hidden |= matches!(
            (key, value.trim_ascii()),
            ("aria-hidden", "true") | ("role", "navigation")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Range, plan_selection};

    fn extract(input: &str) -> Option<Vec<Range<usize>>> {
        super::extract(input, &|| false)
    }

    #[test]
    fn budgets_and_exact_skipped_runs() {
        let prefix = format!("<nav>{}</nav><main><p>", "menu ".repeat(300));
        let page = format!("{prefix}one</p><p>two</p></main>");
        let plan = |budget, count| plan_selection(&page, "", budget, "mine", Some(count), || false);
        assert!(plan(5, 2).is_none());
        assert!(plan(6, 1).is_none());
        let frame = plan(6, 2).unwrap();
        let runs: Vec<_> = frame.originals.iter().map(|r| r.bytes.as_slice()).collect();
        assert_eq!(runs, [prefix.as_bytes(), b"</p><p>", b"</p></main>"]);
    }

    #[test]
    fn exact_nodes_in_document_order() {
        let html = r#"<!DOCTYPE html><html><head><title>Site</title></head><body>
            <nav>Menu</nav><MAIN id="content"><article><h1>Héllo &amp; 世界</h1>
            <script>if (x < 5) s = "</main>";</script><style>.hide{}</style>
            <!--ignore--><aside>Ad</aside><div hidden><b>Hide</b></div>
            <span aria-hidden = 'TRUE'>Hide</span><div role=navigation>Menu</div>
            <p>Read <br/>this.</p></article></MAIN><footer>Links</footer></body></html>"#;
        let nodes: Vec<_> = extract(html)
            .unwrap()
            .into_iter()
            .map(|r| &html[r])
            .collect();
        assert_eq!(nodes, ["Héllo &amp; 世界", "Read ", "this."]);
        assert_eq!(extract("<article>x</article>").unwrap(), vec![9..10]);
    }

    #[test]
    fn declines_ambiguous_incomplete_and_excessive_pages() {
        for html in [
            "<div>no target</div>",
            "<main><p>x</main>",
            "<main>x",
            "<main>x</main><article>y</article>",
            "<main><main>x</main></main>",
            "<main><script>x</main>",
            "<main a='>x</main>",
            "<main hidden>x</main>",
            "<main><svg>x</svg></main>",
            "<main>x</main><!--",
        ] {
            assert_eq!(extract(html), None, "{html}");
        }
        assert!(extract(&format!("<main>{}</main>", "<p>x</p>".repeat(513))).is_none());
        assert!(
            extract(&format!(
                "<main>{}x{}</main>",
                "<b>".repeat(128),
                "</b>".repeat(128)
            ))
            .is_none()
        );
    }
}
