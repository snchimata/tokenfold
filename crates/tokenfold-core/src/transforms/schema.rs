//! `schema_compaction` (canonical transform id: `"schema_compaction"`, version `1.0.0`): a
//! semantics-preserving transform for JSON payloads containing JSON-Schema-shaped fragments
//! and/or OpenAI-style tool/function definitions.
//!
//! It never drops required semantic information — `description`, `required`, `enum`, `type`,
//! `default`, and `name` fields (and every other field) retain their parsed values. The only thing
//! this transform ever shortens is illustrative `"examples"` arrays, which are truncated down
//! to a configured maximum length wherever they appear in the document.

use serde_json::Value;

/// Canonical stable id for this transform, as used in reports and `--disable`.
pub const TRANSFORM_ID: &str = "schema_compaction";
/// Semantic version of this transform's behavior (see `crate::modes` for the pipeline-wide
/// version table this must stay in sync with).
pub const TRANSFORM_VERSION: &str = "1.0.0";

/// Errors produced while compacting a schema/tool-definition payload.
#[derive(Debug, thiserror::Error)]
pub enum SchemaCompactionError {
    #[error("invalid json: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// Parses `input` as JSON, truncates every `"examples"` array found anywhere in the document
/// (object or array nesting, at any depth) down to at most `max_examples` elements — keeping
/// the first `max_examples` elements in their original order — and re-serializes the result in
/// compact form.
///
/// Every other key and value in the document (including `description`, `required`, `enum`,
/// `type`, `default`, and tool/function `name` fields) is left exactly as parsed: this function
/// never renames, removes, or reorders anything other than shortening `"examples"` arrays.
///
/// Returns [`SchemaCompactionError::Invalid`] if `input` is not valid JSON.
pub fn compact_schema(input: &[u8], max_examples: usize) -> Result<Vec<u8>, SchemaCompactionError> {
    let mut value: Value = serde_json::from_slice(input)?;
    shorten_examples(&mut value, max_examples, &mut || false);
    let bytes = serde_json::to_vec(&value)?;
    Ok(bytes)
}

pub(crate) fn compact_schema_checked(
    input: &[u8],
    max_examples: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, SchemaCompactionError> {
    let Some(mut value) = super::json::parse_json_checked(input, &mut expired)? else {
        return Ok(None);
    };
    if !shorten_examples(&mut value, max_examples, &mut expired) {
        return Ok(None);
    }
    Ok(super::json::write_json_checked(&value, expired)?)
}

/// Recursively walks `value`, truncating any `"examples"` array (on any object, at any depth)
/// to `max_examples` elements. Objects without an `"examples"` key, and every scalar
/// (string/number/bool/null), are left untouched.
fn shorten_examples(
    value: &mut Value,
    max_examples: usize,
    expired: &mut impl FnMut() -> bool,
) -> bool {
    if expired() {
        return false;
    }
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(examples)) = map.get_mut("examples") {
                while examples.len() > max_examples {
                    if expired() {
                        return false;
                    }
                    examples.pop();
                }
            }
            map.values_mut()
                .all(|child| shorten_examples(child, max_examples, expired))
        }
        Value::Array(arr) => arr
            .iter_mut()
            .all(|child| shorten_examples(child, max_examples, expired)),
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => true,
    }
}

/// Remove optional metadata from one tool input schema, not an arbitrary request.
/// Returns the removed key count. Unsupported schemas are unchanged. On timeout
/// (`None`), discard this candidate: the second pass may have edited it.
pub fn compact_tool_annotations(
    schema: &mut Value,
    expired: &mut impl FnMut() -> bool,
) -> Option<usize> {
    let declared = schema.get("$schema").is_some();
    // A reference in the last branch could point at data removed in the first.
    match visit_schema(schema, 0, declared, false, expired) {
        Ok(0) | Err(Stop::Unsupported) => Some(0),
        Err(Stop::Expired) => None,
        Ok(_) => visit_schema(schema, 0, declared, true, expired).ok(),
    }
}

enum Stop {
    Expired,
    Unsupported,
}

fn visit_schema(
    schema: &mut Value,
    depth: usize,
    declared: bool,
    remove: bool,
    expired: &mut impl FnMut() -> bool,
) -> Result<usize, Stop> {
    if expired() {
        return Err(Stop::Expired);
    }
    if depth >= 128 {
        return Err(Stop::Unsupported);
    }
    let Value::Object(map) = schema else {
        return Ok(0);
    };
    let mut count = 0;
    for (key, value) in map.iter_mut() {
        if expired() {
            return Err(Stop::Expired);
        }
        // Dropping a dialect selector must not reinterpret tuple or other draft-specific rules.
        if declared
            && matches!(
                key.as_str(),
                "prefixItems"
                    | "additionalItems"
                    | "dependencies"
                    | "dependentSchemas"
                    | "dependentRequired"
                    | "unevaluatedItems"
                    | "unevaluatedProperties"
                    | "minContains"
                    | "maxContains"
                    | "contentSchema"
            )
        {
            return Err(Stop::Unsupported);
        }
        let mut child = |v: &mut Value| visit_schema(v, depth + 1, declared, remove, expired);
        match (key.as_str(), value) {
            ("$schema", Value::String(uri))
                if depth == 0
                    && matches!(
                        uri.as_str(),
                        "http://json-schema.org/draft-07/schema#"
                            | "https://json-schema.org/draft/2019-09/schema"
                            | "https://json-schema.org/draft/2020-12/schema"
                    ) =>
            {
                count += 1
            }
            ("title" | "$comment", Value::String(_)) | ("examples", Value::Array(_)) => count += 1,
            (
                "$schema" | "$ref" | "$recursiveRef" | "$dynamicRef" | "$vocabulary" | "title"
                | "$comment" | "examples",
                _,
            ) => return Err(Stop::Unsupported),
            (
                "properties" | "patternProperties" | "definitions" | "$defs" | "dependencies"
                | "dependentSchemas",
                Value::Object(entries),
            ) => {
                for sub in entries.values_mut() {
                    count += child(sub)?;
                }
            }
            ("items", Value::Array(_)) if declared => return Err(Stop::Unsupported),
            ("allOf" | "anyOf" | "oneOf" | "prefixItems" | "items", Value::Array(entries)) => {
                for sub in entries {
                    count += child(sub)?;
                }
            }
            (
                "items"
                | "additionalItems"
                | "additionalProperties"
                | "contains"
                | "propertyNames"
                | "unevaluatedItems"
                | "unevaluatedProperties"
                | "contentSchema"
                | "not"
                | "if"
                | "then"
                | "else",
                sub,
            ) => count += child(sub)?,
            _ => {}
        }
    }
    if remove {
        map.retain(|key, _| !matches!(key.as_str(), "$schema" | "$comment" | "title" | "examples"));
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_annotations_preserve_property_names_data_order_and_constraints() {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object", "title": "omit", "$comment": "omit",
            "properties": {
                "title": {"type": "string", "title": "omit", "description": "keep"},
                "examples": {"anyOf": [{"examples": [1], "const": {"title": "keep"}}, false]},
                "$comment": {"items": {"$comment": "omit", "enum": [{"examples": [1]}]}},
                "$schema": {"default": {"$schema": "keep"}}
            },
            "required": ["title", "examples"], "x-extension": {"title": "keep"}
        });
        let mut polls = 0;
        let original = schema.clone();
        assert_eq!(
            compact_tool_annotations(&mut schema, &mut || {
                polls += 1;
                false
            }),
            Some(6)
        );
        let expected = json!({
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "keep"},
                "examples": {"anyOf": [{"const": {"title": "keep"}}, false]},
                "$comment": {"items": {"enum": [{"examples": [1]}]}},
                "$schema": {"default": {"$schema": "keep"}}
            },
            "required": ["title", "examples"], "x-extension": {"title": "keep"}
        });
        assert_eq!(schema.to_string(), expected.to_string());
        assert_eq!(
            compact_tool_annotations(&mut schema, &mut || false),
            Some(0)
        );
        for cutoff in 1..=polls {
            let mut left = cutoff;
            assert_eq!(
                compact_tool_annotations(&mut original.clone(), &mut || {
                    left -= 1;
                    left == 0
                }),
                None
            );
        }
    }

    #[test]
    fn tool_annotations_skip_references_dialect_switches_and_malformed_metadata() {
        for mut schema in [
            json!({"examples":[{}], "allOf":[{"title":"first"},{"$ref":"#/examples/0"}]}),
            json!({"title":"keep", "properties":{"a":{"$dynamicRef":"#anchor"}}}),
            json!({"title":"keep", "$schema":"https://example.org/custom"}),
            json!({"title":"keep", "items":{"$schema":"https://json-schema.org/draft/2020-12/schema"}}),
            json!({"title":"keep", "$schema":"http://json-schema.org/draft-07/schema#", "items":[true]}),
            json!({"title":"keep", "examples":{"not":"an array"}}),
        ] {
            let before = schema.clone();
            assert_eq!(
                compact_tool_annotations(&mut schema, &mut || false),
                Some(0)
            );
            assert_eq!(schema, before);
        }
    }

    #[test]
    fn checked_compaction_matches_the_unbounded_cap_or_returns_no_bytes() {
        let input = br#"{"examples":[{"examples":["keep","drop"]},{"name":"also dropped"}],"required":["preserve"]}"#;
        let mut polls = 0usize;
        let compact = compact_schema_checked(input, 1, || {
            polls += 1;
            false
        })
        .unwrap()
        .unwrap();
        assert_eq!(compact, compact_schema(input, 1).unwrap());
        assert_eq!(
            compact,
            br#"{"examples":[{"examples":["keep"]}],"required":["preserve"]}"#
        );
        for cutoff in 1..=polls {
            let mut remaining = cutoff;
            assert!(
                compact_schema_checked(input, 1, || {
                    remaining = remaining.saturating_sub(1);
                    remaining == 0
                })
                .unwrap()
                .is_none()
            );
        }
    }

    #[test]
    fn description_field_preserved_byte_for_byte() {
        let input = json!({
            "name": "get_weather",
            "description": "Fetches the current weather conditions for a named city or postal code.",
            "parameters": {
                "type": "object",
                "properties": {
                    "location": { "type": "string" }
                }
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 3).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(
            parsed["description"],
            json!("Fetches the current weather conditions for a named city or postal code.")
        );
    }

    #[test]
    fn required_array_preserved() {
        let input = json!({
            "parameters": {
                "type": "object",
                "properties": {
                    "a": { "type": "string" },
                    "b": { "type": "number" }
                }
            },
            "required": ["a", "b"]
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 2).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(parsed["required"], json!(["a", "b"]));
    }

    #[test]
    fn enum_array_preserved() {
        let input = json!({
            "parameters": {
                "properties": {
                    "unit": { "type": "string", "enum": ["celsius", "fahrenheit"] }
                }
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 1).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(
            parsed["parameters"]["properties"]["unit"]["enum"],
            json!(["celsius", "fahrenheit"])
        );
    }

    #[test]
    fn type_field_preserved() {
        let input = json!({
            "parameters": {
                "type": "object",
                "properties": {}
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 1).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(parsed["parameters"]["type"], json!("object"));
    }

    #[test]
    fn default_field_preserved() {
        let input = json!({
            "parameters": {
                "properties": {
                    "count": { "type": "integer", "default": 10 }
                }
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 1).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(
            parsed["parameters"]["properties"]["count"]["default"],
            json!(10)
        );
    }

    #[test]
    fn examples_array_shortened_to_max_examples_keeping_first_elements() {
        let input = json!({
            "parameters": {
                "examples": ["one", "two", "three", "four", "five"]
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 1).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(parsed["parameters"]["examples"], json!(["one"]));
    }

    #[test]
    fn examples_array_shorter_than_max_is_left_unchanged() {
        let input = json!({
            "examples": ["only-one"]
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 5).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(parsed["examples"], json!(["only-one"]));
    }

    #[test]
    fn tool_name_field_preserved() {
        let input = json!({
            "name": "search_flights",
            "parameters": {
                "type": "object",
                "properties": {}
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 1).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(parsed["name"], json!("search_flights"));
    }

    #[test]
    fn invalid_json_input_returns_error() {
        let result = compact_schema(b"{not json", 1);

        assert!(matches!(result, Err(SchemaCompactionError::Invalid(_))));
    }

    #[test]
    fn document_with_no_examples_key_round_trips_without_panic() {
        let input = json!({
            "name": "lookup_stock_price",
            "description": "Looks up the latest known stock price for a given ticker symbol.",
            "parameters": {
                "type": "object",
                "properties": {
                    "ticker": { "type": "string" }
                },
                "required": ["ticker"]
            }
        });
        let bytes = serde_json::to_vec(&input).unwrap();

        let out = compact_schema(&bytes, 3).unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(parsed, input);
    }
}
