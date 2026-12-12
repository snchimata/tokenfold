//! Request-local verbatim references to line blocks in earlier tool results.

use std::collections::HashMap;

const RESERVED: &str = "[tf-dedup:v=2";
pub(crate) const HEADER: &str = "[tf-dedup:v=2]\n";
const REFERENCE: &str = "[tf-dedup:v=2:ref=";
const MIN_UNIT_BYTES: usize = 64;
pub(crate) const MAX_UNIT_BYTES: usize = 256 * 1024;
const MAX_LINES: usize = 4096;
pub(crate) const MAX_SOURCES: usize = 128;
const MAX_ANCHORS: usize = 8192;
const MAX_OCCURRENCES: usize = 4;

/// Refusal reasons for the line-block inverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    InvalidFrame,
    OverLimit,
    Deadline,
}

#[derive(Default)]
pub(crate) struct Index<'a> {
    sources: Vec<Source<'a>>,
    anchors: HashMap<(&'a str, &'a str), Vec<(usize, usize)>>,
}

struct Source<'a> {
    path: &'a str,
    exchange: usize,
    lines: Vec<&'a str>,
}

impl<'a> Index<'a> {
    /// Return an exact saving or keep the original inline as a possible source.
    pub(crate) fn consider(
        &mut self,
        path: &'a str,
        exchange: usize,
        text: &'a str,
        expired: &dyn Fn() -> bool,
    ) -> Option<String> {
        if expired()
            || !valid_path(path)
            || text.len() < MIN_UNIT_BYTES
            || self.source(path).is_some()
        {
            return None;
        }
        let lines = inline_lines(text, expired)?;
        if lines.len() < 2 {
            return None;
        }
        if let Some(frame) = self.fold(&lines, exchange, text, expired) {
            return Some(frame);
        }
        if !expired() && self.sources.len() < MAX_SOURCES {
            let slot = self.sources.len();
            self.sources.push(Source {
                path,
                exchange,
                lines,
            });
            for (line, pair) in self.sources[slot].lines.windows(2).enumerate() {
                if expired() {
                    break;
                }
                let key = (pair[0], pair[1]);
                if self.anchors.len() < MAX_ANCHORS || self.anchors.contains_key(&key) {
                    let occurrences = self.anchors.entry(key).or_default();
                    if occurrences.len() < MAX_OCCURRENCES {
                        occurrences.push((slot, line));
                    }
                }
            }
        }
        None
    }

    pub(crate) fn source(&self, path: &str) -> Option<&[&str]> {
        self.sources
            .iter()
            .find(|source| source.path == path)
            .map(|source| source.lines.as_slice())
    }

    fn fold(
        &self,
        lines: &[&str],
        exchange: usize,
        text: &str,
        expired: &dyn Fn() -> bool,
    ) -> Option<String> {
        let mut frame = String::new();
        let (mut cursor, mut offset, mut emitted) = (0, 0, 0);
        while cursor + 1 < lines.len() {
            if expired() {
                return None;
            }
            if let Some((marker, count, bytes)) =
                self.replacement(&lines[cursor..], exchange, expired)
            {
                if frame.is_empty() {
                    frame.push_str(HEADER);
                }
                frame.push_str(&text[emitted..offset]);
                frame.push_str(&marker);
                cursor += count;
                offset += bytes;
                emitted = offset;
            } else {
                offset += lines[cursor].len();
                cursor += 1;
            }
        }
        if emitted == 0 || frame.len() >= emitted {
            return None;
        }
        frame.push_str(&text[emitted..]);
        (expand(&frame, text.len(), expired, |path| self.source(path))
            .ok()?
            .as_deref()
            == Some(text))
        .then_some(frame)
    }

    fn replacement(
        &self,
        lines: &[&str],
        exchange: usize,
        expired: &dyn Fn() -> bool,
    ) -> Option<(String, usize, usize)> {
        let mut best = None;
        let mut best_saving = 0;
        for &(slot, start) in self.anchors.get(&(lines[0], lines[1]))? {
            let source = &self.sources[slot];
            if source.exchange >= exchange {
                continue;
            }
            let (mut count, mut bytes) = (0, 0);
            for (line, prior) in lines.iter().zip(&source.lines[start..]) {
                if expired() {
                    return None;
                }
                if line != prior {
                    break;
                }
                count += 1;
                bytes += line.len();
            }
            let marker = format!("{REFERENCE}{}:line={start}:count={count}]\n", source.path);
            let savings = bytes.saturating_sub(marker.len());
            if savings > best_saving {
                best_saving = savings;
                best = Some((marker, count, bytes));
            }
        }
        best
    }
}

/// Collect untouched source lines; split_inclusive retains CRLF and an unterminated final line.
pub(crate) fn inline_lines<'a>(text: &'a str, expired: &dyn Fn() -> bool) -> Option<Vec<&'a str>> {
    if expired() || text.len() > MAX_UNIT_BYTES || text.contains(RESERVED) {
        return None;
    }
    let mut lines = Vec::new();
    for line in text.split_inclusive('\n') {
        if lines.len() == MAX_LINES || expired() {
            return None;
        }
        lines.push(line);
    }
    Some(lines)
}

/// Expand version-2 text against inline units already seen in the same request.
pub(crate) fn expand<'a>(
    text: &str,
    limit: usize,
    expired: &dyn Fn() -> bool,
    mut source: impl FnMut(&str) -> Option<&'a [&'a str]>,
) -> Result<Option<String>, BlockError> {
    let Some(body) = text.strip_prefix(HEADER) else {
        return Ok(None);
    };
    if text.len() > MAX_UNIT_BYTES {
        return Err(BlockError::OverLimit);
    }
    let mut original = String::new();
    let mut references = 0;
    let limit = limit.min(MAX_UNIT_BYTES);
    let mut append = |line: &str| {
        if expired() {
            return Err(BlockError::Deadline);
        }
        if original.len().saturating_add(line.len()) > limit {
            return Err(BlockError::OverLimit);
        }
        original.push_str(line);
        Ok(())
    };
    for (index, line) in body.split_inclusive('\n').enumerate() {
        if expired() {
            return Err(BlockError::Deadline);
        }
        if index >= MAX_LINES {
            return Err(BlockError::OverLimit);
        }
        if let Some((path, range)) = parse_reference(line) {
            let prior = source(path).ok_or(BlockError::InvalidFrame)?;
            if prior.first().is_some_and(|line| line.starts_with(HEADER)) {
                return Err(BlockError::InvalidFrame);
            }
            for line in prior.get(range).ok_or(BlockError::InvalidFrame)? {
                if line.contains(RESERVED) {
                    return Err(BlockError::InvalidFrame);
                }
                append(line)?;
            }
            references += 1;
        } else if line.contains(RESERVED) {
            return Err(BlockError::InvalidFrame);
        } else {
            append(line)?;
        }
    }
    if references == 0 {
        return Err(BlockError::InvalidFrame);
    }
    Ok(Some(original))
}

pub(crate) fn parse_reference(line: &str) -> Option<(&str, std::ops::Range<usize>)> {
    let (path, rest) = line
        .strip_prefix(REFERENCE)?
        .strip_suffix("]\n")?
        .split_once(":line=")?;
    let (start, count) = rest.split_once(":count=")?;
    let integer = |s: &str| -> Option<usize> {
        if s.is_empty() || !s.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    let (start, count) = (integer(start)?, integer(count)?);
    let end = start.checked_add(count)?;
    (valid_path(path) && count >= 2 && end <= MAX_LINES).then_some((path, start..end))
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && (2..=128).contains(&path.len())
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE_PATH: &str = "/messages/2/content";
    const NEXT_PATH: &str = "/messages/6/content";

    fn shared() -> &'static str {
        "worker: retry inventory reconciliation while the dispatch queues close\r\n\
         warehouse: 検証 for the last delivery and the inventory counts\r\n\
         scheduler: mark the completed manifest as ready for pickup\r\n"
    }

    #[test]
    fn block_dedup_keeps_changed_lines_and_reuses_only_an_earlier_exchange() {
        let source = format!("old header\r\n{}old tail\r\n", shared());
        let target = format!("new header\n{}new tail without newline", shared());
        let same_exchange = format!("parallel result\n{}parallel tail", shared());
        let mut index = Index::default();
        assert!(index.consider(SOURCE_PATH, 1, &source, &|| false).is_none());
        assert!(
            index
                .consider("/messages/3/content", 1, &same_exchange, &|| false)
                .is_none()
        );
        let folded = index.consider(NEXT_PATH, 2, &target, &|| false).unwrap();
        assert!(folded.contains("new header\n"));
        assert!(folded.contains("new tail without newline"));
        assert!(folded.contains(":ref=/messages/2/content:line=1:count=3]"));
        assert!(folded.len() < target.len());
        let inverse = expand(&folded, target.len(), &|| false, |path| index.source(path));
        assert_eq!(inverse.unwrap().as_deref(), Some(target.as_str()));
    }

    #[test]
    fn block_dedup_inverse_rejects_bad_ranges_missing_sources_and_chains() {
        let frame = format!("[tf-dedup:v=2]\n[tf-dedup:v=2:ref={SOURCE_PATH}:line=0:count=2]\n");
        let lines = shared().split_inclusive('\n').collect::<Vec<_>>();
        assert_eq!(
            expand(&frame, 4096, &|| false, |_| None),
            Err(BlockError::InvalidFrame)
        );
        assert_eq!(
            expand(
                &frame.replace("count=2", "count=99"),
                4096,
                &|| false,
                |_| Some(&lines)
            ),
            Err(BlockError::InvalidFrame)
        );
        assert_eq!(
            expand(
                &frame.replace("count=2", "count=+2"),
                4096,
                &|| false,
                |_| Some(&lines)
            ),
            Err(BlockError::InvalidFrame)
        );
        assert_eq!(
            expand(&frame, 12, &|| false, |_| Some(&lines)),
            Err(BlockError::OverLimit)
        );
        assert_eq!(
            expand(&frame, 4096, &|| true, |_| Some(&lines)),
            Err(BlockError::Deadline)
        );
        let chained = frame.split_inclusive('\n').collect::<Vec<_>>();
        assert_eq!(
            expand(&frame, 4096, &|| false, |_| Some(&chained)),
            Err(BlockError::InvalidFrame)
        );
        assert_eq!(expand("plain text", 4096, &|| false, |_| None), Ok(None));
    }

    #[test]
    fn block_dedup_does_not_index_reserved_literals_or_expand_after_the_deadline() {
        let source = format!("{}[tf-dedup:v=2:literal]\r\n", shared());
        let target = format!("{}fresh additional text", shared());
        let mut index = Index::default();
        assert!(index.consider(SOURCE_PATH, 1, &source, &|| false).is_none());
        assert!(index.source(SOURCE_PATH).is_none());
        assert!(index.consider(NEXT_PATH, 2, &target, &|| true).is_none());
        assert!(index.source(NEXT_PATH).is_none());
        assert!(index.consider(NEXT_PATH, 2, &target, &|| false).is_none());
    }
}
