//! Byte-preserving edits of Tokenfold's owned Markdown blocks.
//!
//! The caller supplies the payload it last wrote before replacing or removing a block.
//! The editor never claims an existing block solely because its marker matches.

use std::ops::Range;

use crate::TokenFoldError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Learn,
    Memory,
}

impl BlockKind {
    const ALL: [Self; 2] = [Self::Learn, Self::Memory];

    fn index(self) -> usize {
        match self {
            Self::Learn => 0,
            Self::Memory => 1,
        }
    }

    fn delimiters(self) -> (&'static str, &'static str) {
        match self {
            Self::Learn => (
                "<!-- tokenfold:learn:start -->",
                "<!-- tokenfold:learn:end -->",
            ),
            Self::Memory => (
                "<!-- tokenfold:memory:start -->",
                "<!-- tokenfold:memory:end -->",
            ),
        }
    }
}

struct Block<'a> {
    range: Range<usize>,
    payload: &'a str,
    newline: &'a str,
}

/// Read the original unescaped payload. Reject incomplete or ambiguous markers anywhere in the file.
pub fn read_block(document: &str, kind: BlockKind) -> Result<Option<String>, TokenFoldError> {
    Ok(blocks(document)?[kind.index()]
        .as_ref()
        .map(|block| unescape(block.payload)))
}

/// Build a replacement without writing to disk. `expected` is the exact previously installed
/// payload, or `None` to require an absent block; `replacement = None` removes an owned block.
pub fn edit_block(
    document: &str,
    kind: BlockKind,
    expected: Option<&str>,
    replacement: Option<&str>,
) -> Result<String, TokenFoldError> {
    let parsed = blocks(document)?;
    let block = parsed[kind.index()].as_ref();
    if block.map(|block| block.payload) != expected.map(escape).as_deref() {
        return Err(rejected("managed marker block changed or is not owned"));
    }
    let range = block.map_or(document.len()..document.len(), |block| block.range.clone());
    let mut edited = document.to_owned();
    if let Some(replacement) = replacement {
        let newline = block.map_or_else(
            || {
                if document
                    .split_once('\n')
                    .is_some_and(|(line, _)| line.ends_with('\r'))
                {
                    "\r\n"
                } else {
                    "\n"
                }
            },
            |block| block.newline,
        );
        let (start, end) = kind.delimiters();
        // A separate preceding newline belongs to the block so that append/undo preserves even
        // an original file with no final newline. A valid pre-existing block at byte zero has none.
        let prefix =
            if block.is_some_and(|block| block.range.start == 0 && document.starts_with(start)) {
                ""
            } else {
                newline
            };
        let payload = escape(replacement);
        let rendered = format!("{prefix}{start}{newline}{payload}{newline}{end}{newline}");
        edited.replace_range(range, &rendered);
    } else {
        edited.replace_range(range, "");
    }
    Ok(edited)
}

fn rejected(reason: &str) -> TokenFoldError {
    TokenFoldError::ConfigError(reason.into())
}

fn escape(body: &str) -> String {
    body.replace('&', "&amp;")
        .replace("<!--", "&lt;!--")
        .replace("-->", "--&gt;")
}

fn unescape(body: &str) -> String {
    body.replace("&lt;!--", "<!--")
        .replace("--&gt;", "-->")
        .replace("&amp;", "&")
}

fn blocks(document: &str) -> Result<[Option<Block<'_>>; 2], TokenFoldError> {
    let malformed = || rejected("unbalanced, duplicate, or malformed Tokenfold markers");
    let mut found: [Option<Block<'_>>; 2] = [None, None];
    let mut open: Option<(BlockKind, usize, usize, &str)> = None;
    let mut previous_end = 0;
    let mut offset = 0;
    for line in document.split_inclusive('\n') {
        let start_of_line = offset;
        offset += line.len();
        let (text, newline) = if let Some(text) = line.strip_suffix("\r\n") {
            (text, "\r\n")
        } else if let Some(text) = line.strip_suffix('\n') {
            (text, "\n")
        } else {
            (line, "")
        };
        if !text.trim_start().starts_with("<!-- tokenfold:") {
            continue;
        }
        let (kind, is_start) = BlockKind::ALL
            .into_iter()
            .find_map(|kind| {
                let (start, end) = kind.delimiters();
                if text == start {
                    Some((kind, true))
                } else if text == end {
                    Some((kind, false))
                } else {
                    None
                }
            })
            .ok_or_else(malformed)?;
        if newline.is_empty() {
            return Err(malformed());
        }
        if is_start {
            if open.is_some() || found[kind.index()].is_some() {
                return Err(malformed());
            }
            let start = if start_of_line == 0 {
                0
            } else if document[..start_of_line].ends_with(newline) {
                start_of_line - newline.len()
            } else {
                return Err(malformed());
            };
            if start < previous_end {
                return Err(malformed());
            }
            open = Some((kind, start, offset, newline));
        } else {
            let (opened, start, payload_start, opened_newline) =
                open.take().ok_or_else(malformed)?;
            if opened != kind || opened_newline != newline {
                return Err(malformed());
            }
            let payload = document[payload_start..start_of_line]
                .strip_suffix(newline)
                .ok_or_else(malformed)?;
            if escape(&unescape(payload)) != payload {
                return Err(malformed());
            }
            found[kind.index()] = Some(Block {
                range: start..offset,
                payload,
                newline,
            });
            previous_end = offset;
        }
    }
    if open.is_some() {
        return Err(malformed());
    }
    Ok(found)
}
