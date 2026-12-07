use serde::Deserialize;
use serde::de::{MapAccess, SeqAccess, Visitor};

use crate::{CompressionInput, InputFormat};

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

/// Check only the git-status signature when enforcing text passthrough.
pub(crate) fn is_git_status_input(input: &CompressionInput) -> bool {
    if !matches!(
        input.format,
        InputFormat::Auto | InputFormat::PlainText | InputFormat::CommandOutput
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

fn classify(bytes: &[u8]) -> (ContentKind, InputFormat) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return diff_or_binary(bytes);
    };
    if bytes.contains(&0) {
        return diff_or_binary(bytes);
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

    if is_diff(bytes) {
        return (ContentKind::Diff, InputFormat::GitDiff);
    }

    let lines = sample_lines(text);
    let first = lines.clone().next().unwrap_or("");
    let trimmed = first.trim_start();
    let kind = if git_status(first, lines.clone().skip(1)) {
        ContentKind::GitStatus
    } else if let Some(language) = code_language(trimmed, lines.clone().skip(1)) {
        ContentKind::Code(language)
    } else if html_start(trimmed) {
        ContentKind::Html
    } else if lines.clone().map(str::trim).any(build_log_line) {
        ContentKind::BuildLog
    } else if lines.clone().any(search_line) {
        ContentKind::Search
    } else if table_start(first, lines.clone().nth(1)) {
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

fn git_status<'a>(first: &str, mut rest: impl Iterator<Item = &'a str>) -> bool {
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
    status_entry(first) && rest.all(status_entry)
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

fn code_language<'a>(line: &str, mut rest: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    if let Some(info) = line
        .strip_prefix("```")
        .or_else(|| line.strip_prefix("~~~"))
    {
        return Some(match info.split_whitespace().next().unwrap_or("") {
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
        });
    }
    if (line.starts_with("fn ") || line.starts_with("pub fn ")) && line.contains('(') {
        Some("rust")
    } else if (line.starts_with("def ") || line.starts_with("async def "))
        && line.contains('(')
        && line.ends_with(':')
    {
        Some("python")
    } else if line.starts_with("function ") && line.contains('(') {
        Some("javascript")
    } else if line.starts_with("package ")
        && line.split_whitespace().count() == 2
        && rest.any(|line| line.starts_with("func ") || line.starts_with("import "))
    {
        Some("go")
    } else if line.starts_with("#!") && line.contains("python") {
        Some("python")
    } else if line.starts_with("#!")
        && ["bash", "/sh", " sh", "zsh"]
            .iter()
            .any(|shell| line.ends_with(shell))
    {
        Some("shell")
    } else {
        None
    }
}

fn html_start(line: &str) -> bool {
    let tag = line.split([' ', '\t', '>', '/']).next().unwrap_or("");
    if tag.eq_ignore_ascii_case("<!doctype") {
        return line
            .split_ascii_whitespace()
            .nth(1)
            .is_some_and(|name| name.trim_end_matches('>').eq_ignore_ascii_case("html"));
    }
    ["<html", "<head", "<body", "<main", "<div", "<table", "<p"]
        .iter()
        .any(|candidate| tag.eq_ignore_ascii_case(candidate))
}

fn build_log_line(line: &str) -> bool {
    (line.starts_with("Compiling ") && line.contains(" v"))
        || line.starts_with("test result: ")
        || line.starts_with("npm ERR! ")
        || line.starts_with("npm error ")
        || (line.starts_with("Finished ") && line.contains("profile"))
}

fn search_line(line: &str) -> bool {
    let line = match line.as_bytes() {
        [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic() => &line[2..],
        _ => line,
    };
    let Some((path, rest)) = line.split_once(':') else {
        return false;
    };
    !path.chars().any(char::is_whitespace)
        && path.contains(['/', '\\', '.'])
        && rest.split_once(':').is_some_and(|(number, _)| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn table_start(first: &str, next: Option<&str>) -> bool {
    let Some(next) = next else { return false };
    if first.contains('|')
        && next.contains('|')
        && next.contains("---")
        && next
            .bytes()
            .all(|byte| matches!(byte, b'|' | b'-' | b':' | b' ' | b'\t'))
    {
        return true;
    }
    for separator in ['\t', ','] {
        let columns = first.split(separator).count();
        if columns > 1
            && next.split(separator).count() == columns
            && (separator == '\t' || first.split(separator).all(|field| config_key(field.trim())))
        {
            return true;
        }
    }
    false
}

fn config_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn config_start<'a>(first: &str, mut rest: impl Iterator<Item = &'a str>) -> bool {
    let assignment = |line: &str| {
        line.split_once('=')
            .is_some_and(|(key, _)| config_key(key.trim()))
            || line.split_once(':').is_some_and(|(key, value)| {
                config_key(key.trim()) && value.starts_with([' ', '\t'])
            })
    };
    let first = first.trim();
    if first == "---"
        || first
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(config_key)
    {
        return rest.any(assignment);
    }
    assignment(first) && rest.any(assignment)
}

#[cfg(test)]
mod tests {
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
