//! Explicit same-provider text model substitutions. Never change an origin or a credential.
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use serde_json::{Value, value::RawValue};
use tokenfold_core::models::{ModelProvider, cheaper_text_route};
use tokenfold_core::safety::parse_unambiguous_json;

pub(crate) struct ModelRoutes {
    rules: BTreeMap<String, (String, ModelProvider)>,
    enforce: bool,
}

impl ModelRoutes {
    pub(crate) fn load(path: &Path, enforce: bool) -> Option<Self> {
        const MAX: u64 = 64 * 1024;
        if !path.metadata().ok()?.is_file() {
            return None;
        }
        let mut raw = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX + 1)
            .read_to_end(&mut raw)
            .ok()?;
        if raw.len() as u64 > MAX {
            return None;
        }
        Self::parse(&raw, enforce)
    }

    fn parse(raw: &[u8], enforce: bool) -> Option<Self> {
        let Value::Object(map) = parse_unambiguous_json(raw).ok()? else {
            return None;
        };
        if map.is_empty() {
            return None;
        }
        let mut rules = BTreeMap::new();
        for (from, to) in map {
            let Value::String(to) = to else { return None };
            let provider = cheaper_text_route(&from, &to)?;
            if provider == ModelProvider::Gemini
                || tokenfold_core::models::configured_registry()
                    .ok()?
                    .cheaper_text_route(&from, &to)
                    != Some(provider)
            {
                return None;
            }
            rules.insert(from, (to, provider));
        }
        Some(Self { rules, enforce })
    }

    pub(crate) fn apply(&self, path: &str, body: &mut Vec<u8>, limit: usize) -> Option<&str> {
        #[derive(serde::Deserialize)]
        struct Request<'a> {
            #[serde(borrow)]
            model: &'a RawValue,
        }
        let provider = match path {
            "/v1/chat/completions" | "/v1/responses" => ModelProvider::OpenAi,
            "/v1/messages" => ModelProvider::Anthropic,
            _ => return None,
        };
        let value = parse_unambiguous_json(body).ok()?;
        let (from, (to, expected)) = self.rules.get_key_value(value.get("model")?.as_str()?)?;
        if provider != *expected || !text_request(path, &value) {
            return None;
        }

        if !self.enforce {
            eprintln!("model_route action=advise from={from} to={to}");
            return None;
        }
        // Splice the borrowed JSON value only; never reserialize prompt bytes or numbers.
        let raw = serde_json::from_slice::<Request>(body).ok()?.model.get();
        let offset = raw.as_ptr().addr().checked_sub(body.as_ptr().addr())?;
        let end = offset.checked_add(raw.len())?;
        let replacement = serde_json::to_vec(to).ok()?;
        if body
            .len()
            .checked_sub(raw.len())?
            .checked_add(replacement.len())?
            > limit
        {
            return None;
        }
        body.splice(offset..end, replacement);
        eprintln!("model_route action=enforce from={from} to={to}");
        Some(to)
    }
}

// Refuse unfamiliar options and stateful/tool/multimodal shapes rather than assuming parity.
fn text_request(path: &str, value: &Value) -> bool {
    let responses = path == "/v1/responses";
    let field = if responses { "input" } else { "messages" };
    let Some(object) = value.as_object() else {
        return false;
    };
    if !object.keys().all(|key| {
        key == field
            || matches!(
                key.as_str(),
                "model"
                    | "stream"
                    | "temperature"
                    | "top_p"
                    | "max_tokens"
                    | "max_output_tokens"
                    | "max_completion_tokens"
                    | "metadata"
            )
            || (key == "system" && path == "/v1/messages" && value[key].is_string())
            || (key == "instructions" && responses && value[key].is_string())
    }) {
        return false;
    }
    if responses && value[field].is_string() {
        return true;
    }
    value[field].as_array().is_some_and(|messages| {
        !messages.is_empty()
            && messages.iter().all(|message| {
                message.as_object().is_some_and(|m| m.len() == 2)
                    && matches!(
                        message["role"].as_str(),
                        Some("user" | "assistant" | "system" | "developer")
                    )
                    && message["content"].is_string()
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unknown_ambiguous_and_more_expensive_rules() {
        for raw in [
            r#"{}"#,
            r#"{"gpt-4o":"gpt-4.1","gpt-4o":"gpt-4.1"}"#,
            r#"{"custom":"gpt-4.1"}"#,
            r#"{"gpt-4.1":"gpt-4o"}"#,
            r#"{"gpt-4o":"claude-sonnet-5-5"}"#,
            r#"{"gpt-4o":1}"#,
        ] {
            assert!(ModelRoutes::parse(raw.as_bytes(), true).is_none());
        }
    }

    #[test]
    fn preserve_opaque_bytes_and_skip_unsupported_shapes() {
        let rules = ModelRoutes::parse(br#"{"gpt-4o":"gpt-4.1"}"#, true).unwrap();
        let path = "/v1/responses";
        for raw in [
            r#"{"model":"gpt-4o","input":"a","previous_response_id":"r"}"#,
            r#"{"model":"gpt-4o","input":"a","tools":[]}"#,
            r#"{"model":"gpt-4o","model":"gpt-4o","input":"a"}"#,
            r#"{"model":"gpt-4o","input":[{"role":"user","content":[]}]}"#,
        ] {
            let mut body = raw.as_bytes().to_vec();
            assert!(rules.apply(path, &mut body, 1000).is_none());
            assert_eq!(body, raw.as_bytes());
        }
        let mut body = br#"{ "input":"gpt-4o", "model":"gpt-4o", "temperature":1e-2 }"#.to_vec();
        let len = body.len();
        assert!(rules.apply(path, &mut body, len).is_none());
        assert_eq!(rules.apply(path, &mut body, len + 1), Some("gpt-4.1"));
        assert_eq!(
            body,
            br#"{ "input":"gpt-4o", "model":"gpt-4.1", "temperature":1e-2 }"#
        );
    }
}
