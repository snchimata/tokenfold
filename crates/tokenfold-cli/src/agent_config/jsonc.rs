//! Preserve source offsets while letting serde validate JSON syntax and values.
use std::ops::Range;

use serde_json::value::RawValue;
use tokenfold_core::TokenFoldError;

use super::{MANAGED, config_error};

pub(super) struct Config<'a> {
    source: &'a [u8],
    insertion: usize,
    wrap_servers: bool,
    nonempty: bool,
    pub(super) entry: Option<Entry>,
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
        Ok(Self {
            source,
            insertion: object + 1,
            wrap_servers,
            nonempty: normalized[space(&normalized, object + 1)] != b'}',
            entry: if wrap_servers {
                None
            } else {
                member(&normalized, &trailing, object, "tokenfold")?
            },
        })
    }

    pub(super) fn exact_entry(&self) -> bool {
        self.entry.as_ref().is_some_and(|entry| {
            &self.source[entry.member.start..entry.value.start] == b"\"tokenfold\":"
                && &self.source[entry.value.clone()] == MANAGED
        })
    }

    pub(super) fn installed(&self) -> Vec<u8> {
        let mut edit = Vec::new();
        if self.wrap_servers {
            edit.extend_from_slice(b"\"mcpServers\":{");
        }
        edit.extend_from_slice(b"\"tokenfold\":");
        edit.extend_from_slice(MANAGED);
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
        let entry = self.entry.as_ref()?;
        let mut output = self.source.to_vec();
        if let Some(comma) = entry.comma.filter(|&comma| comma >= entry.member.end) {
            output.remove(comma);
        }
        output.drain(entry.member.clone());
        if let Some(comma) = entry.comma.filter(|&comma| comma < entry.member.start) {
            output.remove(comma);
        }
        Some(output)
    }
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
