use serde::Deserialize;
use serde::de::{MapAccess, SeqAccess, Visitor};

use crate::{CompressionInput, InputFormat};

mod sections;
pub(crate) use sections::diff_run;
pub use sections::{Section, SectionKind, has_mixed_sections_checked, split_sections_checked};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Json,
    JsonMessages,
    Search,
    BuildLog,
    Diff,
    Html,
    Table,
    Config,
    Code(&'static str),
    Prose,
    GitStatus,
    Binary,
}

impl ContentKind {
    pub(crate) fn from_label(label: &str) -> Option<Self> {
        Some(match label {
            "json" => Self::Json,
            "json_messages" => Self::JsonMessages,
            "search" => Self::Search,
            "build_log" => Self::BuildLog,
            "diff" => Self::Diff,
            "html" => Self::Html,
            "table" => Self::Table,
            "config" => Self::Config,
            "prose" => Self::Prose,
            "git_status" => Self::GitStatus,
            "binary" => Self::Binary,
            _ => {
                let language = label.strip_prefix("code:")?;
                let known = canonical_code_language(language);
                if known != language {
                    return None;
                }
                Self::Code(known)
            }
        })
    }
}

impl std::fmt::Display for ContentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Json => "json",
            Self::JsonMessages => "json_messages",
            Self::Search => "search",
            Self::BuildLog => "build_log",
            Self::Diff => "diff",
            Self::Html => "html",
            Self::Table => "table",
            Self::Config => "config",
            Self::Code(language) => return write!(f, "code:{language}"),
            Self::Prose => "prose",
            Self::GitStatus => "git_status",
            Self::Binary => "binary",
        })
    }
}

/// Classifies input without rewriting it or running a compressor.
pub fn detect(bytes: &[u8]) -> ContentKind {
    classify(bytes).0
}

/// Detects a compression input format from the content, not the surface that read it.
/// Unstructured command output is a caller hint; the content-only fallback is plain text.
pub fn detect_format(bytes: &[u8]) -> InputFormat {
    classify(bytes).1
}

pub(crate) fn resolve_format(
    format: InputFormat,
    bytes: &[u8],
    fallback: InputFormat,
) -> InputFormat {
    if format != InputFormat::Auto {
        return format;
    }
    match detect_format(bytes) {
        InputFormat::PlainText => fallback,
        detected => detected,
    }
}

/// Timed automatic TOON only needs to admit strict generic JSON containers.
/// Provider envelopes and all other formats are ineligible, not fallback data.
pub(crate) fn is_generic_json_container_checked(
    bytes: &[u8],
    mut expired: impl FnMut() -> bool,
) -> Option<bool> {
    for chunk in bytes.chunks(4096) {
        if expired() {
            return None;
        }
        if let Some(first) = chunk.iter().find(|byte| !byte.is_ascii_whitespace()) {
            if !matches!(first, b'{' | b'[') {
                return Some(false);
            }
            return match crate::transforms::json::read_json_checked::<JsonShape>(bytes, expired) {
                Ok(shape) => shape.map(|shape| !matches!(shape, JsonShape::Chat { .. })),
                Err(_) => Some(false),
            };
        }
    }
    (!expired()).then_some(false)
}

/// Preflight supplied content or captured output before any optional transform.
/// Explicit JSON is always checked. Auto only checks plausible JSON containers;
/// bracketed progress or severity prefixes are ordinary command output.
pub fn json_is_invalid(format: InputFormat, bytes: &[u8]) -> bool {
    let is_candidate = match format {
        InputFormat::Json | InputFormat::OpenAiJson | InputFormat::AnthropicJson => true,
        InputFormat::Auto => plausible_json_container(bytes),
        _ => false,
    };
    is_candidate && validate_json(bytes).is_err()
}

#[doc(hidden)]
pub fn plausible_json_container(bytes: &[u8]) -> bool {
    match bytes.trim_ascii_start() {
        [b'{', rest @ ..] => matches!(rest.trim_ascii_start().first(), None | Some(b'"' | b'}')),
        [b'[', rest @ ..] => {
            let rest = rest.trim_ascii_start();
            matches!(rest.first(), None | Some(b'{' | b'[' | b'"' | b']'))
                || (rest.contains(&b',') || !rest.contains(&b']'))
                    && rest
                        .split(|b| b.is_ascii_whitespace() || matches!(b, b',' | b']'))
                        .next()
                        .is_some_and(|value| serde_json::from_slice::<JsonShape>(value).is_ok())
        }
        _ => false,
    }
}

pub(crate) fn validate_json(bytes: &[u8]) -> Result<(), serde_json::Error> {
    serde_json::from_slice::<JsonShape>(bytes).map(drop)
}

pub(crate) fn validate_json_checked(
    bytes: &[u8],
    expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<()>> {
    crate::transforms::json::read_json_checked::<JsonShape>(bytes, expired)
        .map(|shape| shape.map(drop))
}

/// Protect workflow markers without classifying ordinary HTML or XML as workflow content.
pub fn has_workflow_tags(bytes: &[u8]) -> bool {
    has_literals_or_decoded_workflow_tags(bytes, None, None)
        .expect("unbounded workflow screening cannot expire")
}

const WORKFLOW_SCAN_BYTES: usize = 4096;

pub(crate) fn has_literals_or_decoded_workflow_tags(
    bytes: &[u8],
    parsed: Option<&serde_json::Value>,
    mut expired: Option<&mut dyn FnMut() -> bool>,
) -> Option<bool> {
    let timed = expired.is_some();
    let mut check = || expired.as_mut().is_some_and(|check| check());
    if has_literal_workflow_tag(bytes, &mut check)? {
        return Some(true);
    }
    if !may_decode_workflow_tag(bytes, &mut check)? {
        return Some(false);
    }
    let owned;
    let value = if let Some(value) = parsed {
        value
    } else {
        let mut json_start = false;
        for chunk in bytes.chunks(WORKFLOW_SCAN_BYTES) {
            if check() {
                return None;
            }
            if let Some(first) = chunk.trim_ascii_start().first() {
                json_start = matches!(first, b'{' | b'[' | b'"');
                break;
            }
        }
        if !json_start {
            return Some(false);
        }
        owned = if timed {
            crate::transforms::json::parse_json_checked(bytes, &mut check)
                .ok()
                .flatten()?
        } else {
            let Ok(value) = serde_json::from_slice(bytes) else {
                return Some(false);
            };
            value
        };
        &owned
    };
    let tagged = has_workflow_tag_in_value(value, &mut check)?;
    (!check()).then_some(tagged)
}

fn may_decode_workflow_tag(bytes: &[u8], expired: &mut impl FnMut() -> bool) -> Option<bool> {
    let mut escape = false;
    let mut opener = false;
    for (block, chunk) in bytes.chunks(WORKFLOW_SCAN_BYTES).enumerate() {
        if expired() {
            return None;
        }
        opener |= chunk.contains(&b'<');
        if chunk.contains(&b'\\') {
            escape = true;
            if !opener {
                opener = chunk.iter().enumerate().any(|(offset, &byte)| {
                    byte == b'\\'
                        && bytes[block * WORKFLOW_SCAN_BYTES + offset..]
                            .get(..6)
                            .is_some_and(|code| code.eq_ignore_ascii_case(b"\\u003c"))
                });
            }
        }
        if escape && opener {
            return (!expired()).then_some(true);
        }
    }
    (!expired()).then_some(false)
}

fn has_workflow_tag_in_value(
    value: &serde_json::Value,
    expired: &mut impl FnMut() -> bool,
) -> Option<bool> {
    if expired() {
        return None;
    }
    match value {
        serde_json::Value::String(text) => {
            return has_literal_workflow_tag(text.as_bytes(), expired);
        }
        serde_json::Value::Array(items) => {
            for value in items {
                if has_workflow_tag_in_value(value, expired)? {
                    return Some(true);
                }
            }
        }
        serde_json::Value::Object(entries) => {
            for (key, value) in entries {
                if has_literal_workflow_tag(key.as_bytes(), expired)?
                    || has_workflow_tag_in_value(value, expired)?
                {
                    return Some(true);
                }
            }
        }
        _ => {}
    }
    Some(false)
}

fn has_literal_workflow_tag(bytes: &[u8], expired: &mut impl FnMut() -> bool) -> Option<bool> {
    let mut after = bytes;
    while !after.is_empty() {
        if expired() {
            return None;
        }
        let chunk = &after[..after.len().min(WORKFLOW_SCAN_BYTES)];
        if !chunk.contains(&b'<') {
            after = &after[chunk.len()..];
            continue;
        }
        let offset = chunk.iter().position(|&byte| byte == b'<').unwrap();
        after = &after[offset + 1..];
        let tag = after.strip_prefix(b"/").unwrap_or(after);
        if ![
            b"workflow".as_slice(),
            b"system-reminder",
            b"task-notification",
        ]
        .iter()
        .any(|prefix| tag.starts_with(prefix))
        {
            continue;
        }
        let mut length = 0;
        for chunk in tag.chunks(WORKFLOW_SCAN_BYTES) {
            if expired() {
                return None;
            }
            let name_bytes = chunk
                .iter()
                .take_while(|&&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                .count();
            length += name_bytes;
            if name_bytes != chunk.len() {
                break;
            }
        }
        let (name, rest) = tag.split_at(length);
        let reserved = matches!(
            name,
            b"workflow" | b"system-reminder" | b"task-notification"
        ) || name
            .strip_prefix(b"workflow-")
            .is_some_and(|suffix| !suffix.is_empty());
        if reserved
            && rest
                .first()
                .is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/'))
        {
            return (!expired()).then_some(true);
        }
    }
    (!expired()).then_some(false)
}

/// Check only the git-status signature when enforcing text passthrough.
pub(crate) fn is_git_status_input(input: &CompressionInput) -> bool {
    if !matches!(
        input.format,
        InputFormat::Auto
            | InputFormat::PlainText
            | InputFormat::CommandOutput
            | InputFormat::GitDiff
    ) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&input.bytes) else {
        return false;
    };
    let mut lines = sample_lines(text);
    lines.next().is_some_and(|first| git_status(first, lines))
        && !input.bytes.contains(&0)
        && !is_diff(&input.bytes)
}

// Dense numeric arrays spend most of detection dispatching one visitor per scalar.
// Only accept bounded decimal literals here; everything else goes through JsonShape.
fn simple_numeric_array(text: &str) -> bool {
    let [b'[', body @ .., b']'] = text.trim_end_matches([' ', '\t', '\r', '\n']).as_bytes() else {
        return false;
    };
    let mut rest = body;
    loop {
        if let [b'-', tail @ ..] = rest {
            rest = tail;
        }
        let start = rest;
        while let [b'0'..=b'9', tail @ ..] = rest {
            rest = tail;
        }
        let digits = start.len() - rest.len();
        if digits == 0 || digits > 18 || (digits > 1 && start[0] == b'0') {
            return false;
        }
        if let [b'.', tail @ ..] = rest {
            rest = tail;
            while let [b'0'..=b'9', tail @ ..] = rest {
                rest = tail;
            }
            if rest.len() == tail.len() || start.len() - rest.len() > 19 {
                return false;
            }
        }
        match rest {
            [] => return true,
            [b',', tail @ ..] => rest = tail,
            _ => return false,
        }
    }
}

fn classify(bytes: &[u8]) -> (ContentKind, InputFormat) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return diff_or_binary(bytes);
    };
    if bytes.contains(&0) {
        return diff_or_binary(bytes);
    }
    if text.starts_with('[') && simple_numeric_array(text) {
        return (ContentKind::Json, InputFormat::Json);
    }
    if text.trim_ascii_start().starts_with(['{', '['])
        && let Ok(shape) = serde_json::from_slice::<JsonShape>(bytes)
    {
        return match shape {
            JsonShape::Chat { system } => (
                ContentKind::JsonMessages,
                if system {
                    InputFormat::AnthropicJson
                } else {
                    InputFormat::OpenAiJson
                },
            ),
            _ => (ContentKind::Json, InputFormat::Json),
        };
    }

    let lines = sample_lines(text);
    let first = lines.clone().next().unwrap_or("");
    let trimmed = first.trim_start();
    // An explicit source opener outranks diagnostic-looking text inside the source.
    let fence = fenced_language(trimmed);
    if let Some(language) = fence
        .filter(|language| *language != "unknown")
        .or_else(|| code_line(trimmed))
    {
        return (ContentKind::Code(language), InputFormat::PlainText);
    }
    if is_diff(bytes) {
        return (ContentKind::Diff, InputFormat::GitDiff);
    }
    let kind = if let Some(language) = fence {
        ContentKind::Code(language)
    } else if legacy_diff_start(first, lines.clone().skip(1)) {
        ContentKind::Diff
    } else if git_status(first, lines.clone().skip(1)) {
        ContentKind::GitStatus
    } else if html_start(text[..text.floor_char_boundary(16 * 1024)].trim_start()) {
        ContentKind::Html
    } else if build_log(trimmed, lines.clone().map(str::trim)) {
        ContentKind::BuildLog
    } else if lines.clone().any(search_line)
        || line_hit(first) && lines.clone().skip(1).any(line_hit)
        || looks_like_path(first) && lines.clone().nth(1).is_some_and(line_hit)
    {
        ContentKind::Search
    } else if let Some(language) = code_language(trimmed, lines.clone().skip(1)) {
        ContentKind::Code(language)
    } else if table_start(first, lines.clone().skip(1)) {
        ContentKind::Table
    } else if config_start(first, lines.skip(1)) {
        ContentKind::Config
    } else {
        ContentKind::Prose
    };
    (kind, InputFormat::PlainText)
}

enum JsonShape {
    Other,
    NonemptyArray,
    Chat { system: bool },
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum ChatField {
    Messages,
    System,
    #[serde(other)]
    Other,
}

impl<'de> Deserialize<'de> for JsonShape {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(JsonShapeVisitor)
    }
}

// Validate each JSON token using serde_json, but retain only dispatch metadata.
// IgnoredAny would also discard validation of e.g. surrogate pairs and number ranges.
struct JsonShapeVisitor;

impl<'de> Visitor<'de> for JsonShapeVisitor {
    type Value = JsonShape;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_unit<E>(self) -> Result<JsonShape, E> {
        Ok(JsonShape::Other)
    }
    fn visit_bool<E>(self, _: bool) -> Result<JsonShape, E> {
        Ok(JsonShape::Other)
    }
    fn visit_i64<E>(self, _: i64) -> Result<JsonShape, E> {
        Ok(JsonShape::Other)
    }
    fn visit_u64<E>(self, _: u64) -> Result<JsonShape, E> {
        Ok(JsonShape::Other)
    }
    fn visit_f64<E>(self, _: f64) -> Result<JsonShape, E> {
        Ok(JsonShape::Other)
    }
    fn visit_str<E>(self, _: &str) -> Result<JsonShape, E> {
        Ok(JsonShape::Other)
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<JsonShape, S::Error> {
        if seq.next_element::<JsonShape>()?.is_none() {
            return Ok(JsonShape::Other);
        }
        while seq.next_element::<JsonShape>()?.is_some() {}
        Ok(JsonShape::NonemptyArray)
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<JsonShape, M::Error> {
        let mut messages = false;
        let mut system = false;
        while let Some(key) = map.next_key::<ChatField>()? {
            let value = map.next_value::<JsonShape>()?;
            match key {
                ChatField::Messages => messages = matches!(value, JsonShape::NonemptyArray),
                ChatField::System => system = true,
                ChatField::Other => {}
            }
        }
        Ok(if messages {
            JsonShape::Chat { system }
        } else {
            JsonShape::Other
        })
    }
}

fn sample_lines(text: &str) -> impl Iterator<Item = &str> + Clone {
    // Other text formats have prefix signatures. Limit their line inspection.
    text[..text.floor_char_boundary(16 * 1024)]
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(32)
}

fn diff_or_binary(bytes: &[u8]) -> (ContentKind, InputFormat) {
    if is_diff(bytes) {
        (ContentKind::Diff, InputFormat::GitDiff)
    } else {
        (ContentKind::Binary, InputFormat::PlainText)
    }
}

fn is_diff(bytes: &[u8]) -> bool {
    let mut lines = bytes.split(|byte| *byte == b'\n');
    let first = lines.next().unwrap_or_default();
    if first.starts_with(b"diff --git ")
        || first.starts_with(b"diff --cc ")
        || first.starts_with(b"diff --combined ")
    {
        return true;
    }
    if let Some(ranges) = first.strip_prefix(b"@@ -")
        && let Some(close) = ranges.windows(3).position(|part| part == b" @@")
        && ranges[..close].windows(2).any(|part| part == b" +")
        && ranges.get(close + 3).is_none_or(u8::is_ascii_whitespace)
    {
        return true;
    }
    // A long commit message can precede file headers; filenames can be non-UTF-8.
    let mut old_header = first.starts_with(b"--- ");
    for line in lines {
        if old_header && line.starts_with(b"+++ ") {
            return true;
        }
        old_header = line.starts_with(b"--- ");
    }
    false
}

fn legacy_diff_start<'a>(first: &str, mut rest: impl Iterator<Item = &'a str>) -> bool {
    if first.starts_with("*** ") {
        return rest.next().is_some_and(|line| line.starts_with("--- "))
            && rest.next() == Some("***************");
    }
    let ranges = |line: &str| {
        !line.is_empty()
            && line.split(',').count() <= 2
            && line
                .split(',')
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    first
        .split_once(['a', 'c', 'd'])
        .is_some_and(|(before, after)| ranges(before) && ranges(after))
        && rest
            .next()
            .is_some_and(|line| line.starts_with("< ") || line.starts_with("> "))
}

fn git_status<'a>(first: &str, mut rest: impl Iterator<Item = &'a str> + Clone) -> bool {
    let stash_header = |line: &str| {
        line.strip_prefix("# stash ")
            .is_some_and(|count| !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()))
    };
    if let Some(oid) = first.strip_prefix("# branch.oid ") {
        return (oid == "(initial)" || is_git_oid(oid))
            && rest.next().is_some_and(|line| {
                line.strip_prefix("# branch.head ")
                    .is_some_and(|head| !head.is_empty())
            })
            && rest.all(|line| {
                line.starts_with("# branch.upstream ")
                    || line.starts_with("# branch.ab ")
                    || stash_header(line)
                    || status_v2_entry(line)
            });
    }
    if stash_header(first) {
        // A stash-like heading and free-form question or ignored paths are ambiguous.
        return rest
            .clone()
            .any(|line| matches!(line.split_ascii_whitespace().next(), Some("1" | "2" | "u")))
            && rest.all(status_v2_entry);
    }
    if first.starts_with("On branch ") || first.starts_with("HEAD detached ") {
        return rest.any(|line| {
            let line = line.trim_start();
            line.starts_with("nothing to commit")
                || line == "Changes to be committed:"
                || line == "Changes not staged for commit:"
                || line == "Untracked files:"
                || line == "Unmerged paths:"
        });
    }
    if let Some(branch) = first.strip_prefix("## ") {
        return if let Some(entry) = rest.next() {
            status_entry(entry) && rest.all(status_entry)
        } else {
            branch.contains("...")
                || branch.starts_with("HEAD (")
                || branch.starts_with("No commits yet on ")
        };
    }
    status_entry(first) && rest.clone().all(status_entry)
        || status_v2_entry(first) && rest.all(status_v2_entry)
}

fn is_git_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn status_v2_entry(line: &str) -> bool {
    let mut fields = line.split_ascii_whitespace();
    let kind = fields.next();
    if matches!(kind, Some("?" | "!")) {
        return fields.next().is_some();
    }
    let (modes, hashes) = match kind {
        Some("1" | "2") => (3, 2),
        Some("u") => (4, 3),
        _ => return false,
    };
    fields
        .next()
        .is_some_and(|xy| xy.len() == 2 && xy.bytes().all(|byte| b".MADRCUT".contains(&byte)))
        && fields.next().is_some_and(|submodule| {
            submodule == "N..." || submodule.len() == 4 && submodule.starts_with('S')
        })
        && (0..modes).all(|_| {
            fields.next().is_some_and(|mode| {
                mode.len() == 6 && mode.bytes().all(|byte| matches!(byte, b'0'..=b'7'))
            })
        })
        && (0..hashes).all(|_| fields.next().is_some_and(is_git_oid))
        && fields.next().is_some()
}

fn status_entry(line: &str) -> bool {
    let [x, y, b' ', tail @ ..] = line.as_bytes() else {
        return false;
    };
    const CODES: &[u8] = b" MADRCUT";
    !tail.is_empty()
        && ((x != &b' ' || y != &b' ') && CODES.contains(x) && CODES.contains(y)
            || matches!((x, y), (b'?', b'?') | (b'!', b'!')))
}

fn fenced_language(line: &str) -> Option<&'static str> {
    let info = line
        .strip_prefix("```")
        .or_else(|| line.strip_prefix("~~~"))?;
    Some(canonical_code_language(
        info.split_whitespace().next().unwrap_or(""),
    ))
}

fn canonical_code_language(label: &str) -> &'static str {
    match label {
        "rs" | "rust" => "rust",
        "py" | "python" => "python",
        "js" | "javascript" => "javascript",
        "ts" | "typescript" => "typescript",
        "sh" | "bash" | "shell" => "shell",
        "go" => "go",
        "c" => "c",
        "cpp" | "c++" => "cpp",
        "java" => "java",
        "cs" | "csharp" => "csharp",
        _ => "unknown",
    }
}

fn code_language<'a>(line: &str, mut rest: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    if line.starts_with("#!") && line.contains("python") {
        Some("python")
    } else if line.starts_with("#!")
        && ["bash", "/sh", " sh", "zsh"]
            .iter()
            .any(|shell| line.ends_with(shell))
    {
        Some("shell")
    } else if line.starts_with("package ") && line.split_whitespace().count() == 2 {
        if line.ends_with(';') {
            rest.any(|line| line.contains("class ") && line.contains('{'))
                .then_some("java")
        } else {
            rest.any(|line| line.starts_with("func ") || line.starts_with("import "))
                .then_some("go")
        }
    } else {
        // A diagnostic or a paragraph may quote an indented source line.
        rest.filter(|line| !line.starts_with([' ', '\t']))
            .find_map(code_line)
    }
}

fn code_line(line: &str) -> Option<&'static str> {
    let line = line.trim_start();
    if ((line.starts_with("fn ") || line.starts_with("pub fn ")) && line.contains('('))
        || line.starts_with("use std::")
        || (line.starts_with("#[derive(") && line.ends_with(")]"))
    {
        Some("rust")
    } else if ((line.starts_with("def ") || line.starts_with("async def "))
        && line.contains('(')
        && line.ends_with(':'))
        || (line.starts_with("from ") && line.contains(" import "))
        || (line.starts_with("class ") && line.ends_with(':'))
    {
        Some("python")
    } else if let Some(header) = line.strip_prefix("#include ") {
        header
            .strip_prefix('<')
            .and_then(|name| name.split_once('>'))
            .map(|(name, _)| if name.ends_with(".h") { "c" } else { "cpp" })
    } else if line.starts_with("using System") && line.ends_with(';') {
        Some("csharp")
    } else {
        let line = line.strip_prefix("export ").unwrap_or(line);
        if (line.starts_with("interface ") && line.contains('{'))
            || (line.starts_with("type ") && line.contains(" = "))
        {
            Some("typescript")
        } else if (line.starts_with("function ") && line.contains('('))
            || (line.starts_with("const ") && line.contains(" = ") && line.contains("=>"))
        {
            Some("javascript")
        } else {
            None
        }
    }
}

fn html_start(mut text: &str) -> bool {
    while let Some(comment) = text.strip_prefix("<!--") {
        let Some((_, tail)) = comment.split_once("-->") else {
            return false;
        };
        text = tail.trim_start();
    }
    let first = text.lines().next().unwrap_or("");
    let tag = first
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
        .next()
        .unwrap_or("");
    if tag.eq_ignore_ascii_case("<!doctype") {
        return first.split_ascii_whitespace().nth(1).is_some_and(|name| {
            name.split('>')
                .next()
                .is_some_and(|root| root.eq_ignore_ascii_case("html"))
        });
    }
    first.contains('>')
        && [
            "<a",
            "<article",
            "<aside",
            "<blockquote",
            "<body",
            "<br",
            "<button",
            "<code",
            "<details",
            "<div",
            "<em",
            "<footer",
            "<form",
            "<h1",
            "<h2",
            "<h3",
            "<h4",
            "<h5",
            "<h6",
            "<head",
            "<header",
            "<html",
            "<iframe",
            "<img",
            "<input",
            "<li",
            "<link",
            "<main",
            "<meta",
            "<nav",
            "<ol",
            "<p",
            "<picture",
            "<pre",
            "<script",
            "<section",
            "<span",
            "<strong",
            "<style",
            "<table",
            "<template",
            "<title",
            "<ul",
        ]
        .iter()
        .any(|candidate| tag.eq_ignore_ascii_case(candidate))
}

fn build_log<'a>(first: &str, lines: impl Iterator<Item = &'a str> + Clone) -> bool {
    lines.clone().any(build_log_line)
        || (first == "Build succeeded." && lines.clone().any(|line| line.ends_with(" Error(s)")))
        || (first.starts_with("warning:") && lines.clone().any(|line| line.starts_with("--> ")))
        || ((first.split_ascii_whitespace().take(2).eq(["$", "jest"])
            || lines.clone().any(|line| {
                line == "Determining test suites to run..."
                    || line.starts_with("Determining test suites to run across ")
            }))
            && lines.clone().any(|line| {
                crate::transforms::signals::jest_suite(line, "PASS ")
                    || crate::transforms::signals::jest_suite(line, "FAIL ")
            }))
        || (first.starts_with("> ")
            && first
                .split_whitespace()
                .nth(1)
                .is_some_and(|name| name.contains('@'))
            && lines.skip(1).any(|line| line.starts_with("> ")))
}

fn build_log_line(line: &str) -> bool {
    ((line.starts_with("Compiling ") || line.starts_with("Checking ")) && line.contains(" v"))
        || line.starts_with("test result: ")
        || (line.starts_with("Finished ") && line.contains("profile"))
        || [
            "npm ERR! ",
            "npm error ",
            "-- Configuring done",
            "make: *** ",
            "make[",
            "[INFO] BUILD ",
            "[ERROR] Failed to execute goal ",
            "> Task :",
            "--- FAIL: ",
            "FAILURE: Build failed with an exception.",
            "Building for debugging...",
            "Traceback (most recent call last):",
            "INFO: Build completed successfully, ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        || line.starts_with('[')
            && line.split_once(']').is_some_and(|(progress, action)| {
                progress[1..].contains(['/', '%'])
                    && progress[1..]
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b' ' | b'/' | b'%'))
                    && [" Building ", " Linking ", " Built "]
                        .iter()
                        .any(|p| action.starts_with(p))
            })
        || (line.starts_with('=')
            && line.ends_with('=')
            && (line.contains(" test session starts ") || line.contains(" FAILURES ")))
        || (line.starts_with("ok ") && line.contains('\t') && line.ends_with('s'))
        || [": error ", ": error:", ": warning:"]
            .iter()
            .any(|separator| {
                line.split_once(separator).is_some_and(|(location, _)| {
                    location.rsplit_once(':').is_some_and(|(_, n)| {
                        !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())
                    }) || location
                        .strip_suffix(')')
                        .and_then(|location| location.rsplit_once('('))
                        .is_some_and(|(path, n)| {
                            path.contains('.') && n.starts_with(|c: char| c.is_ascii_digit())
                        })
                })
            })
}

fn search_line(line: &str) -> bool {
    search_parts(line).is_some()
}

pub(crate) fn search_parts(line: &str) -> Option<(&str, &str)> {
    let drive = match line.as_bytes() {
        [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic() => 2,
        _ => 0,
    };
    let (path, rest) = line[drive..].split_once(':')?;
    (looks_like_path(path) && line_hit(rest)).then(|| line.split_at(drive + path.len()))
}

fn looks_like_path(path: &str) -> bool {
    path.trim() == path
        && (path.contains(['/', '\\'])
            || path
                .rsplit_once('.')
                .is_some_and(|(_, ext)| config_key(ext))
            || matches!(path, "Makefile" | "Dockerfile"))
}

fn line_hit(line: &str) -> bool {
    line.split_once(':').is_some_and(|(number, _)| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn table_start<'a>(first: &str, mut rest: impl Iterator<Item = &'a str>) -> bool {
    let Some(next) = rest.next() else {
        return false;
    };
    if first.contains('|')
        && next.contains('|')
        && next.contains("---")
        && next
            .bytes()
            .all(|byte| matches!(byte, b'|' | b'-' | b':' | b' ' | b'\t'))
    {
        return true;
    }
    if (first.starts_with('+')
        && first.ends_with('+')
        && first.contains('-')
        && first.bytes().all(|b| matches!(b, b'+' | b'-'))
        && next.starts_with('|')
        && next.ends_with('|'))
        || (first.starts_with('┌')
            && first.ends_with('┐')
            && first.contains('┬')
            && next.starts_with('│')
            && next.ends_with('│'))
        || (first.split_ascii_whitespace().count() >= 2
            && next.split_ascii_whitespace().count() >= 2
            && next.bytes().all(|b| matches!(b, b' ' | b'\t' | b'-')))
    {
        return true;
    }
    let tabs = first.split('\t').count();
    if tabs > 1 && next.split('\t').count() == tabs {
        return true;
    }
    // Require a plausible header when using a comma heuristic, rather than reading
    // any two prose sentences that happen to contain the same number of commas as a table.
    let columns = csv_columns(first);
    columns > 1
        && first.split(',').all(|cell| {
            let cell = cell.trim();
            let label = cell.trim_matches('"');
            !label.is_empty()
                && (cell.starts_with('"') || !label.ends_with('.'))
                && label.split_whitespace().all(config_key)
        })
        && (csv_columns(next) == columns
            || next.matches('"').count() % 2 == 1 && rest.any(|line| csv_columns(line) == columns))
}

fn csv_columns(line: &str) -> usize {
    let mut columns = 1;
    let mut quoted = false;
    for byte in line.bytes() {
        match byte {
            b'"' => quoted = !quoted,
            b',' if !quoted => columns += 1,
            _ => {}
        }
    }
    if quoted { 0 } else { columns }
}

pub(crate) fn config_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn config_start<'a>(first: &str, mut rest: impl Iterator<Item = &'a str>) -> bool {
    let assignment = |line: &str| {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
        line.split_once('=')
            .is_some_and(|(key, _)| config_key(key.trim()))
            || line.split_once(':').is_some_and(|(key, value)| {
                config_key(key) && (value.is_empty() || value.starts_with([' ', '\t']))
            })
    };
    let mut first = first.trim();
    while first.starts_with(['#', ';']) {
        let Some(line) = rest.next() else {
            return false;
        };
        first = line.trim();
    }
    if first == "---"
        || first
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
            .is_some_and(|section| {
                !section.is_empty()
                    && section
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.% []\"'".contains(c))
            })
    {
        return rest.any(assignment);
    }
    if first.starts_with("Host ") {
        return rest
            .any(|line| line.starts_with([' ', '\t']) && line.trim().starts_with("HostName "));
    }
    if first == "server {" {
        return rest.any(|line| line.trim().starts_with("listen ") && line.ends_with(';'));
    }
    if first.split_once('=').is_some_and(|(key, _)| {
        !key.is_empty() && key.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')
    }) || (assignment(first) && first.ends_with(['|', '>']))
    {
        return true;
    }
    assignment(first) && rest.any(assignment)
}

#[cfg(test)]
mod tests {
    #[test]
    fn numeric_shortcut_only_accepts_valid_json_arrays() {
        for s in ["[0,-1,0.3,-0.4]", "[123456789012345678]\r\n", "[1,2,3] "] {
            assert!(simple_numeric_array(s));
            assert!(serde_json::from_str::<JsonShape>(s).is_ok());
            assert_eq!(detect(s.as_bytes()), ContentKind::Json);
        }
        for s in [
            "[]", "[01]", "[1,]", "[,1]", "[1,,2]", "[-]", "[.1]", "[0.]", "[+1]", "[--1]",
            "[1e999]", "[1]\x0c", "[1]x", "[1.2.3]",
        ] {
            assert!(!simple_numeric_array(s), "{s}");
        }
        for s in ["[1e3]", "[1, 2]", "[1234567890123456789]", "[[1]]"] {
            assert!(!simple_numeric_array(s));
            assert_eq!(detect(s.as_bytes()), ContentKind::Json);
        }
    }

    #[test]
    fn checked_workflow_screening_polls_inside_raw_bytes_and_tag_names() {
        let mut late = vec![b'x'; 128 * 1024];
        late.extend_from_slice(b"<workflow>");
        let mut long_name = b"<workflow-".to_vec();
        long_name.extend(std::iter::repeat_n(b'x', 128 * 1024));
        long_name.push(b'>');
        let mut escaped = br#"["\n"#.to_vec();
        escaped.extend(std::iter::repeat_n(b'x', 128 * 1024));
        escaped.extend_from_slice(br#""]"#);

        for (bytes, expected) in [(&late, true), (&long_name, true), (&escaped, false)] {
            assert_eq!(has_workflow_tags(bytes), expected);
            let mut polls = 0;
            assert_eq!(
                has_literals_or_decoded_workflow_tags(
                    bytes,
                    None,
                    Some(&mut || {
                        polls += 1;
                        polls >= 4
                    }),
                ),
                None
            );
        }
    }

    #[test]
    fn checked_workflow_screening_recognizes_opener_across_a_chunk_boundary() {
        let padding = "x".repeat(WORKFLOW_SCAN_BYTES - 4);
        for opening in [r"\u003Cworkflow-review/>", "<workflow-review/>"] {
            let bytes = format!(r#"["{padding}{opening}"]"#);
            assert_eq!(
                has_literals_or_decoded_workflow_tags(bytes.as_bytes(), None, Some(&mut || false),),
                Some(true)
            );
        }
    }

    #[test]
    fn checked_workflow_screening_polls_inside_decoded_strings_and_keys() {
        let tagged = format!("{}<workflow>", "x".repeat(128 * 1024));
        let string = serde_json::Value::String(tagged.clone());
        let object =
            serde_json::Value::Object([(tagged, serde_json::Value::Null)].into_iter().collect());
        for value in [&string, &object] {
            assert_eq!(has_workflow_tag_in_value(value, &mut || false), Some(true));
            let mut polls = 0;
            assert_eq!(
                has_workflow_tag_in_value(value, &mut || {
                    polls += 1;
                    polls >= 4
                }),
                None
            );
        }
    }

    #[test]
    #[ignore = "manual optimized timing of the workflow screening stage"]
    fn workflow_raw_screen_deadline_probe() {
        let mut bytes = vec![b'x'; 16 * 1024 * 1024];
        bytes.extend_from_slice(b"<workflow>");
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let found = has_literals_or_decoded_workflow_tags(
                &bytes,
                None,
                Some(&mut || started.elapsed() >= std::time::Duration::from_millis(1)),
            );
            println!(
                "late literal: found={found:?}, us={}",
                started.elapsed().as_micros()
            );
        }
    }

    #[test]
    fn checked_workflow_screening_preserves_decoded_tags_and_duplicates() {
        use super::{has_literals_or_decoded_workflow_tags, has_workflow_tags};

        for (bytes, expected) in [
            (br#"{"text":"<\/workflow>"}"#.as_slice(), true),
            (br#"{"<\/system-reminder>":"text"}"#, true),
            (br#"["\u003cworkflow-review/>"]"#, true),
            (br#"{"text":"<\/workflow>","text":"replaced"}"#, false),
            (br#"{"text":"<\/section>"}"#, false),
        ] {
            let parsed = serde_json::from_slice(bytes).unwrap();
            assert_eq!(has_workflow_tags(bytes), expected);
            for tree in [None, Some(&parsed)] {
                assert_eq!(
                    has_literals_or_decoded_workflow_tags(bytes, tree, Some(&mut || false)),
                    Some(expected)
                );
            }
        }

        let bytes = br#"{"text":["other","another","<\/workflow>"]}"#;
        let parsed = serde_json::from_slice(bytes).unwrap();
        let mut polls = 0;
        assert_eq!(
            has_literals_or_decoded_workflow_tags(
                bytes,
                Some(&parsed),
                Some(&mut || {
                    polls += 1;
                    polls > 4
                }),
            ),
            None
        );
    }
    use super::*;

    #[test]
    fn detection_keeps_chat_json_and_diff_apart_from_plain_text() {
        use InputFormat::*;
        let cases: &[(&[u8], InputFormat)] = &[
            (
                br#" {"messages":[{"role":"user","content":"hello"}]}"#,
                OpenAiJson,
            ),
            (
                br#"{"system":"be brief","messages":[{"role":"user","content":"hello"}]}"#,
                AnthropicJson,
            ),
            (br#"{"messages":[]}"#, Json),
            (b"\t[1, 2]", Json),
            (b"42", PlainText),
            (br#""text""#, PlainText),
            (b"{unfinished", PlainText),
            (b"diff --git a/a b/a\n", GitDiff),
            (b"@@ -1 +1 @@\n", GitDiff),
            (b"--- a/a\n+++ b/a\n", GitDiff),
            (b"--- ordinary divider ---", PlainText),
            (b"\xff\xfe", PlainText),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_format(input), *expected, "{input:?}");
        }
    }

    #[test]
    fn preflight_distinguishes_malformed_json_from_bracketed_logs() {
        for broken in [
            b"{\"key\":".as_slice(),
            b"[{\"key\":false},",
            b"[1,2",
            b"\t[\"unfinished",
        ] {
            assert!(json_is_invalid(InputFormat::Auto, broken), "{broken:?}");
        }
        for other in [
            b"[INFO] ready".as_slice(),
            b"[1/4] compile",
            b"[1] task started",
            b"[1,2]",
            b"[{\"key\":false}]",
            b"plain output",
        ] {
            assert!(!json_is_invalid(InputFormat::Auto, other), "{other:?}");
        }
        assert!(json_is_invalid(InputFormat::Json, b"not JSON"));
        assert!(!json_is_invalid(InputFormat::PlainText, b"{\"key\":"));
    }

    #[test]
    fn json_routing_validates_the_whole_document_and_only_uses_top_level_keys() {
        use InputFormat::*;
        let cases: &[(&[u8], InputFormat)] = &[
            (
                br#"{"m\u0065ssages":[null],"syst\u0065m":null}"#,
                AnthropicJson,
            ),
            (
                br#"{"messages":[{"system":[]}],"nested":{"system":true}}"#,
                OpenAiJson,
            ),
            (br#"{"nested":{"messages":[null],"system":true}}"#, Json),
            (br#"{"messages":[1],"messages":null}"#, Json),
            (br#"{"messages":null,"messages":[false]}"#, OpenAiJson),
            (br#"[{"messages":[null],"system":true}]"#, Json),
            (br#"{"messages":[null],"amount":1e308}"#, OpenAiJson),
            (br#"{"messages":[null],"amount":1e309}"#, PlainText),
            (br#"{"messages":[null],"content":"\uD800"}"#, PlainText),
            (
                br#"{"messages":[null],"content":"\uD83D\uDE03"}"#,
                OpenAiJson,
            ),
            (br#"{"messages":[null],"list":[1,]}"#, PlainText),
            (br#"{"messages":[null]} trailing"#, PlainText),
        ];
        for (input, expected) in cases {
            assert_eq!(detect_format(input), *expected, "{input:?}");
        }
        let excessive_depth = format!("[{}0{}]", "[".repeat(130), "]".repeat(130));
        assert_eq!(detect_format(excessive_depth.as_bytes()), PlainText);
    }

    #[test]
    fn detection_requires_real_syntax_not_just_a_leading_word() {
        assert_eq!(detect(b"package delivery"), ContentKind::Prose);
        assert_eq!(detect(b"@@ message excerpt"), ContentKind::Prose);
        assert_eq!(detect(b"<!DOCTYPE svg><svg/>"), ContentKind::Prose);
        assert_eq!(detect(b"## project heading"), ContentKind::Prose);
        assert_eq!(
            detect(b"package main\n\nfunc main() {}\n"),
            ContentKind::Code("go")
        );
        assert_eq!(detect(b"## main...origin/main\n"), ContentKind::GitStatus);
    }

    #[test]
    fn diff_routing_preserves_headings_late_headers_and_non_utf8_paths() {
        let non_utf8 = b"--- a/\xff\n+++ b/\xff\n-old\n+new\n";
        let mut late = b"commit message\n".repeat(2_000);
        late.extend_from_slice(b"--- a/file\n+++ b/file\n-old\n+new\n");
        for input in [b"@@ -1 +1 @@ fn apply()\n".as_slice(), non_utf8, &late] {
            assert_eq!(detect(input), ContentKind::Diff);
            assert_eq!(detect_format(input), InputFormat::GitDiff);
        }
    }

    #[test]
    fn new_text_kinds_keep_the_existing_compression_format() {
        for input in [
            b"src/router.rs:12:fn detect() {}\n".as_slice(),
            b"fn main() {\n}\n",
            b"[retrieval]\nttl_seconds = 60\n",
            b"## main...origin/main\n M src/router.rs\n",
        ] {
            assert_ne!(detect(input), ContentKind::Prose);
            assert_eq!(detect_format(input), InputFormat::PlainText);
        }
    }
}
