//! Preserve source offsets while letting serde validate JSON syntax and values.
use std::ops::Range;

use serde_json::value::RawValue;
use tokenfold_core::TokenFoldError;
use tokenfold_core::safety::parse_unambiguous_json;

use super::{MANAGED, config_error};

const SERENA: &[u8] = br#""serena":{"command":"serena","args":["start-mcp-server","--context","claude-code","--project-from-cwd"],"env":{}}"#;

pub(super) struct Config<'a> {
    source: &'a [u8],
    insertion: usize,
    wrap_servers: bool,
    nonempty: bool,
    pub(super) entry: Option<Entry>,
    pub(super) serena: Option<Entry>,
}

pub(super) struct Entry {
    member: Range<usize>,
    value: Range<usize>,
    comma: Option<usize>,
}

impl<'a> Config<'a> {
    pub(super) fn parse(source: &'a [u8]) -> Result<Self, TokenFoldError> {
        let (normalized, trailing) = normalize(source)?;
        let root = space(&normalized, 0);
        if normalized.get(root) != Some(&b'{') {
            return Err(config_error(
                "invalid MCP config: root must be a JSON object",
            ));
        }
        serde_json::from_slice::<&RawValue>(&normalized)
            .map_err(|_| config_error("invalid MCP config JSON/JSONC"))?;
        let servers = member(&normalized, &trailing, root, "mcpServers")?;
        let wrap_servers = servers.is_none();
        let object = servers.map_or(root, |entry| entry.value.start);
        if normalized[object] != b'{' {
            return Err(config_error(
                "invalid MCP config: mcpServers must be a JSON object",
            ));
        }
        let server = |name| {
            if wrap_servers {
                Ok(None)
            } else {
                member(&normalized, &trailing, object, name)
            }
        };
        Ok(Self {
            source,
            insertion: object + 1,
            wrap_servers,
            nonempty: normalized[space(&normalized, object + 1)] != b'}',
            entry: server("tokenfold")?,
            serena: server("serena")?,
        })
    }

    pub(super) fn exact_entry(&self) -> bool {
        self.entry.as_ref().is_some_and(|entry| {
            &self.source[entry.member.start..entry.value.start] == b"\"tokenfold\":"
                && &self.source[entry.value.clone()] == MANAGED
        })
    }

    pub(super) fn exact_serena(&self) -> bool {
        self.serena
            .as_ref()
            .is_some_and(|entry| &self.source[entry.member.clone()] == SERENA)
    }

    pub(super) fn installed(&self, serena: bool) -> Vec<u8> {
        let mut edit = Vec::new();
        if self.wrap_servers {
            edit.extend_from_slice(b"\"mcpServers\":{");
        }
        edit.extend_from_slice(b"\"tokenfold\":");
        edit.extend_from_slice(MANAGED);
        if serena {
            edit.push(b',');
            edit.extend_from_slice(SERENA);
        }
        if self.wrap_servers {
            edit.push(b'}');
        }
        if self.nonempty {
            edit.push(b',');
        }
        let mut output = self.source.to_vec();
        output.splice(self.insertion..self.insertion, edit);
        output
    }

    pub(super) fn removed(&self) -> Option<Vec<u8>> {
        Some(self.without(self.entry.as_ref()?))
    }

    pub(super) fn removed_with_serena(&self) -> Result<Vec<u8>, TokenFoldError> {
        if !self.exact_entry() || !self.exact_serena() {
            return Err(config_error("owned MCP entries changed; not removing them"));
        }
        // Adjacent entries can share a comma, so recompute offsets after the first edit.
        let bytes = self.removed().expect("checked Tokenfold entry");
        let doc = Config::parse(&bytes)?;
        Ok(doc.without(
            doc.serena
                .as_ref()
                .ok_or_else(|| config_error("missing Serena entry"))?,
        ))
    }

    fn without(&self, entry: &Entry) -> Vec<u8> {
        let mut output = self.source.to_vec();
        if let Some(comma) = entry.comma.filter(|&comma| comma >= entry.member.end) {
            output.remove(comma);
        }
        output.drain(entry.member.clone());
        if let Some(comma) = entry.comma.filter(|&comma| comma < entry.member.start) {
            output.remove(comma);
        }
        output
    }
}

pub(super) fn insert_server(
    source: &[u8],
    section: &str,
    server: serde_json::Value,
) -> Result<Vec<u8>, TokenFoldError> {
    let (normalized, trailing) = normalize(source)?;
    let document = parse_unambiguous_json(&normalized)
        .map_err(|_| config_error("invalid or ambiguous MCP settings JSON/JSONC"))?;
    if !document.is_object() || !server.is_object() {
        return Err(config_error("MCP settings and server must be JSON objects"));
    }
    let root = space(&normalized, 0);
    let mut edit = Vec::new();
    let container = match member(&normalized, &trailing, root, section)? {
        Some(entry) => {
            let servers = document[section]
                .as_object()
                .ok_or_else(|| config_error("MCP server map must be a JSON object"))?;
            if servers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("tokenfold"))
            {
                return Err(config_error(
                    "existing tokenfold MCP entry; not replacing it",
                ));
            }
            entry.value.start
        }
        None => {
            edit.extend_from_slice(serde_json::Value::from(section).to_string().as_bytes());
            edit.extend_from_slice(b":{");
            root
        }
    };
    edit.extend_from_slice(br#""tokenfold":"#);
    edit.extend_from_slice(server.to_string().as_bytes());
    if container == root {
        edit.push(b'}');
    }
    prepend(source, &normalized, container, b'}', edit)
}

pub(super) fn insert_route(source: &[u8], base: &str) -> Result<Vec<u8>, TokenFoldError> {
    insert_claude_env(source, base, false, None)
}

pub(super) fn insert_claude_env(
    source: &[u8],
    base: &str,
    one_million: bool,
    tool_search: Option<&str>,
) -> Result<Vec<u8>, TokenFoldError> {
    let (normalized, trailing) = normalize(source)?;
    let document = parse_unambiguous_json(&normalized)
        .map_err(|_| config_error("invalid or ambiguous Claude settings JSON/JSONC"))?;
    if !document.is_object() {
        return Err(config_error("Claude settings must be a JSON object"));
    }
    let root = space(&normalized, 0);
    let mut edit = Vec::new();
    if one_million && document.get("model").is_some() {
        return Err(config_error("Claude settings already select a model"));
    }
    let container = match member(&normalized, &trailing, root, "env")? {
        Some(entry) => {
            let env = document["env"]
                .as_object()
                .ok_or_else(|| config_error("Claude settings env must be an object"))?;
            if env
                .keys()
                .any(|key| key.eq_ignore_ascii_case("ANTHROPIC_BASE_URL"))
            {
                return Err(config_error(
                    "Claude settings already define ANTHROPIC_BASE_URL",
                ));
            }
            if env.keys().any(|key| {
                one_million && key.eq_ignore_ascii_case("ANTHROPIC_MODEL")
                    || tool_search.is_some() && key.eq_ignore_ascii_case("ENABLE_TOOL_SEARCH")
            }) {
                return Err(config_error(
                    "Claude settings already define a requested environment option",
                ));
            }
            if env.values().any(|value| !value.is_string()) {
                return Err(config_error("Claude settings env values must be strings"));
            }
            entry.value.start
        }
        None => {
            edit.extend_from_slice(br#""env":{"#);
            root
        }
    };
    edit.extend_from_slice(br#""ANTHROPIC_BASE_URL":"#);
    serde_json::to_writer(&mut edit, base)
        .map_err(|_| config_error("could not encode the Claude project route"))?;
    if one_million {
        edit.extend_from_slice(br#","ANTHROPIC_MODEL":"sonnet[1m]""#);
    }
    if let Some(value) = tool_search {
        edit.extend_from_slice(br#","ENABLE_TOOL_SEARCH":"#);
        serde_json::to_writer(&mut edit, value)
            .map_err(|_| config_error("could not encode tool search"))?;
    }
    if container == root {
        edit.push(b'}');
    }
    prepend(source, &normalized, container, b'}', edit)
}

pub(super) fn insert_hook(source: &[u8], command: &str) -> Result<Vec<u8>, TokenFoldError> {
    let (normalized, trailing) = normalize(source)?;
    let document = parse_unambiguous_json(&normalized)
        .map_err(|_| config_error("invalid or ambiguous Claude hook settings JSON/JSONC"))?;
    if !document.is_object() {
        return Err(config_error("Claude hook settings must be a JSON object"));
    }
    let root = space(&normalized, 0);
    let (container, prefix, suffix, end): (usize, &[u8], &[u8], u8) =
        match member(&normalized, &trailing, root, "hooks")? {
            None => (root, b"\"hooks\":{\"PostToolUse\":[", b"]}", b'}'),
            Some(_) if !document["hooks"].is_object() => {
                return Err(config_error("Claude hook settings hooks must be an object"));
            }
            Some(hooks) => {
                match member(&normalized, &trailing, hooks.value.start, "PostToolUse")? {
                    None => (hooks.value.start, b"\"PostToolUse\":[", b"]", b'}'),
                    Some(post) => {
                        let Some(groups) = document["hooks"]["PostToolUse"].as_array() else {
                            return Err(config_error("Claude PostToolUse hooks must be an array"));
                        };
                        let args = serde_json::json!(["hook", "claude-posttool"]);
                        if groups.iter().any(|group| {
                            group["hooks"].as_array().is_some_and(|hooks| {
                                hooks
                                    .iter()
                                    .any(|hook| hook["type"] == "command" && hook["args"] == args)
                            })
                        }) {
                            return Err(config_error(
                                "an existing Claude output hook is not owned by this installation",
                            ));
                        }
                        (post.value.start, b"", b"", b']')
                    }
                }
            }
        };
    let group = serde_json::json!({
        "matcher": "Bash",
        "hooks": [{"type":"command", "command": command, "args":["hook","claude-posttool"], "timeout":2}],
    });
    let mut edit = prefix.to_vec();
    serde_json::to_writer(&mut edit, &group)
        .map_err(|_| config_error("could not encode the Claude output hook"))?;
    edit.extend_from_slice(suffix);
    prepend(source, &normalized, container, end, edit)
}

fn prepend(
    source: &[u8],
    normalized: &[u8],
    container: usize,
    end: u8,
    mut edit: Vec<u8>,
) -> Result<Vec<u8>, TokenFoldError> {
    let start = container + 1;
    if normalized[space(normalized, start)] != end {
        edit.push(b',');
    }
    let mut installed = source.to_vec();
    installed.splice(start..start, edit);
    let (normalized, _) = normalize(&installed)?;
    parse_unambiguous_json(&normalized)
        .map_err(|_| config_error("could not verify installed agent settings"))?;
    Ok(installed)
}

fn member(
    json: &[u8],
    trailing: &[usize],
    object: usize,
    key: &str,
) -> Result<Option<Entry>, TokenFoldError> {
    let mut at = space(json, object + 1);
    let mut previous = None;
    let mut found = None;
    while json[at] != b'}' {
        let key_end = quoted_end(json, at).ok_or_else(|| config_error("invalid MCP config key"))?;
        let name = serde_json::from_slice::<String>(&json[at..key_end])
            .map_err(|_| config_error("invalid MCP config key"))?;
        let value_start = space(json, space(json, key_end) + 1);
        let mut value =
            serde_json::Deserializer::from_slice(&json[value_start..]).into_iter::<&RawValue>();
        let raw = value
            .next()
            .transpose()
            .map_err(|_| config_error("invalid MCP config value"))?
            .ok_or_else(|| config_error("missing MCP config value"))?;
        let value_end = value_start + raw.get().len();
        let next = space(json, value_end);
        let following = (json[next] == b',').then_some(next);
        if name == key {
            let tail = trailing.partition_point(|&comma| comma < value_end);
            let trailing_comma = trailing.get(tail).copied().filter(|&comma| comma < next);
            if found
                .replace(Entry {
                    member: at..value_end,
                    value: value_start..value_end,
                    comma: following.or(previous).or(trailing_comma),
                })
                .is_some()
            {
                return Err(config_error("ambiguous MCP config: duplicate managed key"));
            }
        }
        previous = following;
        at = following.map_or(next, |comma| space(json, comma + 1));
    }
    Ok(found)
}

fn space(input: &[u8], mut at: usize) -> usize {
    while input
        .get(at)
        .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        at += 1;
    }
    at
}

fn quoted_end(input: &[u8], mut at: usize) -> Option<usize> {
    at += 1;
    while let Some(byte) = input.get(at) {
        match byte {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
    None
}

fn normalize(input: &[u8]) -> Result<(Vec<u8>, Vec<usize>), TokenFoldError> {
    let mut json = input.to_vec();
    let mut at = 0;
    if input.starts_with(&[0xef, 0xbb, 0xbf]) {
        json[..3].fill(b' ');
        at = 3;
    }
    while at < input.len() {
        match input[at..] {
            [b'"', ..] => {
                at = quoted_end(input, at)
                    .ok_or_else(|| config_error("unterminated MCP config string"))?
            }
            [b'/', b'/', ..] => {
                let start = at;
                while input.get(at).is_some_and(|b| !matches!(b, b'\r' | b'\n')) {
                    at += 1;
                }
                json[start..at].fill(b' ');
            }
            [b'/', b'*', ..] => {
                let start = at;
                at += 2;
                while !input[at..].starts_with(b"*/") {
                    if at == input.len() {
                        return Err(config_error("unterminated MCP config comment"));
                    }
                    at += 1;
                }
                at += 2;
                for byte in &mut json[start..at] {
                    if !matches!(byte, b'\r' | b'\n') {
                        *byte = b' ';
                    }
                }
            }
            _ => at += 1,
        }
    }
    let mut trailing = Vec::new();
    at = 0;
    let mut previous = None;
    let mut comma_has_value = false;
    while at < json.len() {
        match json[at] {
            b' ' | b'\t' | b'\r' | b'\n' => {
                at += 1;
                continue;
            }
            b'"' => {
                at = quoted_end(&json, at).expect("strings were checked while masking comments") - 1
            }
            b',' => {
                comma_has_value =
                    previous.is_some_and(|i| !matches!(json[i], b'{' | b'[' | b',' | b':'))
            }
            b'}' | b']' => {
                if let Some(comma) = previous.filter(|&i| comma_has_value && json[i] == b',') {
                    json[comma] = b' ';
                    trailing.push(comma);
                }
            }
            _ => {}
        }
        previous = Some(at);
        at += 1;
    }
    Ok((json, trailing))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://127.0.0.1:9876";

    #[test]
    fn insert_server_preserves_jsonc_and_uses_the_requested_section() {
        let server = serde_json::json!({"command":"tokenfold"});
        for (section, before, after) in [
            (
                "servers",
                r#"{/*keep*/"x":42,}"#,
                r#"{"servers":{"tokenfold":{"command":"tokenfold"}},/*keep*/"x":42,}"#,
            ),
            (
                "mcp",
                r#"{"mcp":{/*a*/"existing":{},}}"#,
                r#"{"mcp":{"tokenfold":{"command":"tokenfold"},/*a*/"existing":{},}}"#,
            ),
            (
                "context_servers",
                r#"{"context_servers":{/*keep*/}}"#,
                r#"{"context_servers":{"tokenfold":{"command":"tokenfold"}/*keep*/}}"#,
            ),
        ] {
            let bytes = insert_server(before.as_bytes(), section, server.clone()).unwrap();
            assert_eq!(bytes, after.as_bytes());
            assert!(insert_server(&bytes, section, server.clone()).is_err());
        }
    }

    #[test]
    fn insert_server_refuses_ambiguous_or_unowned_entries() {
        for source in [
            "[]",
            "{bad}",
            r#"{"servers":[]}"#,
            r#"{"servers":{},"ser\u0076ers":{}}"#,
            r#"{"servers":{"t\u006fkenfold":null}}"#,
            r#"{"servers":{"TokenFold":{}}}"#,
            r#"{"other":{"x":1,"x":2}}"#,
        ] {
            assert!(
                insert_server(source.as_bytes(), "servers", serde_json::json!({})).is_err(),
                "{source}"
            );
        }
    }

    #[test]
    fn companion_removal_keeps_unrelated_jsonc_edits() {
        let original = r#"{"mcpServers":{/*keep*/"other":{},},"setting":1,}"#;
        let bytes = Config::parse(original.as_bytes()).unwrap().installed(true);
        let changed = String::from_utf8(bytes)
            .unwrap()
            .replace("other", "renamed");
        let doc = Config::parse(changed.as_bytes()).unwrap();
        assert_eq!(
            doc.removed_with_serena().unwrap(),
            original.replace("other", "renamed").as_bytes()
        );

        let changed = changed.replace("--context", "--different");
        assert!(
            Config::parse(changed.as_bytes())
                .unwrap()
                .removed_with_serena()
                .is_err()
        );

        let bytes = Config::parse(b"{}").unwrap().installed(true);
        assert_eq!(
            Config::parse(&bytes)
                .unwrap()
                .removed_with_serena()
                .unwrap(),
            br#"{"mcpServers":{}}"#
        );
    }

    #[test]
    fn companion_detects_escaped_names_and_refuses_duplicates() {
        let doc = Config::parse(br#"{"mcpServers":{"s\u0065rena":{}}}"#).unwrap();
        assert!(doc.serena.is_some() && !doc.exact_serena());
        assert!(Config::parse(br#"{"mcpServers":{"serena":{},"s\u0065rena":{}}}"#).is_err());
        assert!(Config::parse(br#"{"serena":{}}"#).unwrap().serena.is_none());
    }

    #[test]
    fn route_only_inserts_the_missing_member_in_jsonc() {
        for (before, after) in [
            (
                "{}",
                r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9876"}}"#,
            ),
            (
                r#"{"env":{/*empty*/}}"#,
                r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9876"/*empty*/}}"#,
            ),
            (
                r#"{"hooks":{},}"#,
                r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9876"},"hooks":{},}"#,
            ),
            (
                r#"{"\u0065nv":{/*keep*/"X":"1",},}"#,
                r#"{"\u0065nv":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9876",/*keep*/"X":"1",},}"#,
            ),
        ] {
            let original = format!("\u{feff}// settings\r\n{before}\r\n");
            let installed = insert_route(original.as_bytes(), BASE).unwrap();
            assert_eq!(
                installed,
                format!("\u{feff}// settings\r\n{after}\r\n").as_bytes()
            );
            assert!(insert_route(&installed, BASE).is_err());
        }
    }

    #[test]
    fn route_refuses_ambiguous_or_conflicting_settings() {
        for source in [
            "[]",
            r#"{"env":null}"#,
            r#"{"env":[]}"#,
            r#"{"env":{"X":{}}}"#,
            r#"{"env":{},"\u0065nv":{}}"#,
            r#"{"env":{"X":"1","X":"2"}}"#,
            r#"{"env":{"anthropic_base_url":"elsewhere"}}"#,
            r#"{"env":{"\u0041NTHROPIC_BASE_URL":"elsewhere"}}"#,
        ] {
            assert!(insert_route(source.as_bytes(), BASE).is_err(), "{source}");
        }
    }
}
