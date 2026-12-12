use serde_json::{Number, Value};

use super::{
    RetrievalOutcome, RetrievalReference, RetrievalStore, TEXT_FRAME_KEY, hex_sha256,
    restore_size_refusal, validate_reference,
};
use crate::errors::TokenFoldError;
use crate::safety::parse_unambiguous_json;
use crate::transforms::json::minify_json;
use crate::transforms::json_numeric_summary::{KEY as NUMERIC_KEY, extrema};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerKind {
    Hash,
    Json,
    LegacyText,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMarkers {
    pub bytes: Vec<u8>,
    pub marker_count: usize,
    pub kind: Option<MarkerKind>,
}

/// Restore a standalone reference, all JSON row markers, a text frame, or a legacy wrap capture.
///
/// Plain input is returned unchanged. A marker in an original is data: this function resolves
/// only markers present in the supplied input. A failed lookup returns no bytes. The optional
/// limit bounds both the cumulative bytes read from the store and the complete returned payload.
/// Representation codecs (such as column folding) are handled separately by `decode`.
pub fn resolve_markers(
    input: &[u8],
    store: Option<&RetrievalStore>,
    default_namespace: &str,
    authorized_namespaces: &[String],
    max_restore_bytes: Option<usize>,
) -> Result<RetrievalOutcome<ResolvedMarkers>, TokenFoldError> {
    let literal = || {
        restore_size_refusal(input.len(), max_restore_bytes).unwrap_or_else(|| {
            RetrievalOutcome::Found(ResolvedMarkers {
                bytes: input.to_vec(),
                marker_count: 0,
                kind: None,
            })
        })
    };
    // A mixed frame's visible body can end with marker-like text that is not a reference.
    if input.starts_with(crate::transforms::mixed::HEADER.as_bytes()) {
        return Ok(literal());
    }
    let mut resolver = Resolver {
        store,
        default_namespace,
        authorized_namespaces,
        limit: max_restore_bytes,
        read_bytes: 0,
    };
    let trimmed = input.trim_ascii();
    if trimmed.len() == 64 && trimmed.iter().all(u8::is_ascii_hexdigit) {
        let hash = std::str::from_utf8(trimmed).expect("ASCII hash");
        let reference = checked_reference(hash, "sha256", None)?;
        return resolver.single(reference, MarkerKind::Hash, None);
    }

    let last_line = trimmed
        .rsplit(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    if last_line.starts_with(b"[tokenfold:retrieve ") {
        let (reference, expected_bytes) =
            legacy_reference(last_line, last_line.len() != trimmed.len())?;
        return resolver.single(reference, MarkerKind::LegacyText, expected_bytes);
    }

    if matches!(trimmed.first(), Some(b'[' | b'{')) {
        match parse_unambiguous_json(trimmed) {
            Ok(value) => {
                if let Some(parts) = value.get(TEXT_FRAME_KEY) {
                    if value.as_object().is_none_or(|fields| fields.len() != 1) {
                        return Err(invalid_marker());
                    }
                    return resolver.text(parts.as_array().ok_or_else(invalid_marker)?);
                }
                if let Some(reference) = wrapped_json_reference(&value)? {
                    return resolver.single(reference, MarkerKind::Json, None);
                }
                if is_inner_reference(&value) {
                    return resolver.single(json_reference(&value)?, MarkerKind::Json, None);
                }
                if contains_json_marker(&value) {
                    return resolver.json(trimmed, value);
                }
            }
            // Reject ambiguous markers, not ordinary text or plain JSON.
            Err(_)
                if contains_marker_key(trimmed, || false) == Some(true)
                    || serde_json::from_slice::<Value>(trimmed)
                        .is_ok_and(|value| is_inner_reference(&value)) =>
            {
                return Err(TokenFoldError::InvalidInput(
                    "invalid or ambiguous JSON for restore".into(),
                ));
            }
            _ => {}
        }
    }
    Ok(literal())
}

fn contains_json_marker(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.contains_key("$tf_ref")
                || fields.contains_key(TEXT_FRAME_KEY)
                || fields.contains_key(NUMERIC_KEY)
                || fields.values().any(contains_json_marker)
        }
        Value::Array(items) => items.iter().any(contains_json_marker),
        _ => false,
    }
}

/// Recognize inline retrieval data without looking it up or changing its wire representation.
/// A reserved marker key is protected even if its value is malformed or unresolvable.
#[doc(hidden)]
pub fn contains_inline_marker_checked(
    input: &[u8],
    mut expired: impl FnMut() -> bool,
) -> Option<bool> {
    if expired() {
        return None;
    }
    let input = input.trim_ascii();
    if matches!(input.first(), Some(b'[' | b'{'))
        && (input.contains(&b'$') || input.contains(&b'\\'))
        && contains_marker_key(input, &mut expired)?
    {
        return Some(true);
    }
    let last = input
        .rsplit(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    (!expired()).then(|| last.starts_with(b"[tokenfold:retrieve "))
}

// Don't use last-key-wins parsing to decide whether a duplicate object hid a marker.
fn contains_marker_key(input: &[u8], mut expired: impl FnMut() -> bool) -> Option<bool> {
    let mut start = None;
    let mut escaped = false;
    for (end, &byte) in input.iter().enumerate() {
        if end % 4096 == 0 && expired() {
            return None;
        }
        if let Some(open) = start {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                start = None;
                // A quoted key contains at most six bytes per escaped ASCII character.
                if end - open <= 6 * NUMERIC_KEY.len() + 1 {
                    let key = &input[open..=end];
                    if (key == br#""$tf_ref""#
                        || key == br#""$tf_text_v1""#
                        || key == br#""$tf_numeric_summary_v1""#
                        || (key.contains(&b'\\')
                            && serde_json::from_slice::<String>(key).is_ok_and(|key| {
                                matches!(key.as_str(), "$tf_ref" | TEXT_FRAME_KEY | NUMERIC_KEY)
                            })))
                        && input[end + 1..].trim_ascii_start().starts_with(b":")
                    {
                        return (!expired()).then_some(true);
                    }
                }
            }
        } else if byte == b'"' {
            start = Some(end);
        }
    }
    (!expired()).then_some(false)
}

struct Resolver<'a> {
    store: Option<&'a RetrievalStore>,
    default_namespace: &'a str,
    authorized_namespaces: &'a [String],
    limit: Option<usize>,
    read_bytes: usize,
}

impl Resolver<'_> {
    fn text(
        &mut self,
        parts: &[Value],
    ) -> Result<RetrievalOutcome<ResolvedMarkers>, TokenFoldError> {
        let references = parts
            .iter()
            .map(|part| {
                if part.is_string() {
                    Ok(None)
                } else {
                    wrapped_json_reference(part)?
                        .map(Some)
                        .ok_or_else(invalid_marker)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let marker_count = references.iter().flatten().count();
        if marker_count == 0 {
            return Err(invalid_marker());
        }
        let mut bytes = Vec::new();
        for (part, reference) in parts.iter().zip(references) {
            let original = if let Some(reference) = reference {
                match self.read(&reference)? {
                    RetrievalOutcome::Found(original) => Some(original),
                    other => return Ok(other.map(|_| unreachable!("found handled above"))),
                }
            } else {
                None
            };
            let span = if let Some(original) = original.as_deref() {
                std::str::from_utf8(original)
                    .map_err(|_| invalid_marker())?
                    .as_bytes()
            } else {
                part.as_str().ok_or_else(invalid_marker)?.as_bytes()
            };
            if let Some(refused) =
                restore_size_refusal(bytes.len().saturating_add(span.len()), self.limit)
            {
                return Ok(refused);
            }
            bytes.extend_from_slice(span);
        }
        Ok(RetrievalOutcome::Found(ResolvedMarkers {
            bytes,
            marker_count,
            kind: Some(MarkerKind::Text),
        }))
    }

    fn read(&mut self, reference: &RetrievalReference) -> Result<RetrievalOutcome, TokenFoldError> {
        let namespace = reference
            .namespace
            .as_deref()
            .unwrap_or(self.default_namespace);
        let Some(store) = self.store else {
            return Ok(
                if self.authorized_namespaces.is_empty()
                    || self
                        .authorized_namespaces
                        .iter()
                        .any(|allowed| allowed == namespace)
                {
                    RetrievalOutcome::Missing
                } else {
                    RetrievalOutcome::Unauthorized
                },
            );
        };
        let remaining = self
            .limit
            .map(|limit| limit.saturating_sub(self.read_bytes));
        let outcome = store.retrieve_authorized(
            &reference.hash,
            namespace,
            self.authorized_namespaces,
            remaining,
        );
        Ok(match outcome {
            RetrievalOutcome::Found(bytes) => {
                if hex_sha256(&bytes) != reference.hash {
                    return Err(TokenFoldError::SafetyViolation(
                        "stored original did not match its hash".into(),
                    ));
                }
                self.read_bytes = self.read_bytes.saturating_add(bytes.len());
                RetrievalOutcome::Found(bytes)
            }
            RetrievalOutcome::OverBudget { bytes, limit_bytes } => RetrievalOutcome::OverBudget {
                bytes: self.read_bytes.saturating_add(bytes),
                limit_bytes: self.limit.unwrap_or(limit_bytes),
            },
            status => status,
        })
    }

    fn single(
        &mut self,
        reference: RetrievalReference,
        kind: MarkerKind,
        expected_bytes: Option<usize>,
    ) -> Result<RetrievalOutcome<ResolvedMarkers>, TokenFoldError> {
        let outcome = self.read(&reference)?;
        if let RetrievalOutcome::Found(bytes) = &outcome
            && expected_bytes.is_some_and(|len| len != bytes.len())
        {
            return Err(invalid_marker());
        }
        Ok(outcome.map(|bytes| ResolvedMarkers {
            bytes,
            marker_count: 1,
            kind: Some(kind),
        }))
    }

    fn json(
        &mut self,
        input: &[u8],
        mut value: Value,
    ) -> Result<RetrievalOutcome<ResolvedMarkers>, TokenFoldError> {
        require_exact_literals(input, &value)?;
        let mut pending = Vec::new();
        collect_markers(&mut value, &mut pending)?;
        let mut count = 0;
        for (node, marker) in pending {
            match marker {
                NestedMarker::Reference(reference, summary) => {
                    let result = self.read(&reference)?;
                    let RetrievalOutcome::Found(bytes) = result else {
                        return Ok(result.map(|_| unreachable!("found handled above")));
                    };
                    let original = parse_unambiguous_json(&bytes).map_err(|_| {
                        TokenFoldError::InvalidInput(
                            "stored JSON original is not unambiguous JSON".into(),
                        )
                    })?;
                    require_exact_literals(&bytes, &original)?;
                    if let Some((count, min, max)) = summary
                        && !original.as_array().is_some_and(|items| {
                            items.len() == count && extrema(items, &|| false) == Some((&min, &max))
                        })
                    {
                        return Err(invalid_marker());
                    }
                    *node = original;
                    count += 1;
                }
                NestedMarker::Text => {
                    let parts = node[TEXT_FRAME_KEY].as_array().ok_or_else(invalid_marker)?;
                    let result = self.text(parts)?;
                    let RetrievalOutcome::Found(text) = result else {
                        return Ok(result);
                    };
                    *node =
                        Value::String(String::from_utf8(text.bytes).map_err(|_| invalid_marker())?);
                    count += text.marker_count;
                }
            }
        }
        let bytes = encode_json(&value)?;
        Ok(
            restore_size_refusal(bytes.len(), self.limit).unwrap_or(RetrievalOutcome::Found(
                ResolvedMarkers {
                    bytes,
                    marker_count: count,
                    kind: Some(MarkerKind::Json),
                },
            )),
        )
    }
}

enum NestedMarker {
    Reference(RetrievalReference, Option<(usize, Number, Number)>),
    Text,
}

fn collect_markers<'a>(
    value: &'a mut Value,
    refs: &mut Vec<(&'a mut Value, NestedMarker)>,
) -> Result<(), TokenFoldError> {
    if let Some(reference) = wrapped_json_reference(value)? {
        refs.push((value, NestedMarker::Reference(reference, None)));
    } else if let Some(summary) = value.get(NUMERIC_KEY) {
        let fields = summary
            .as_object()
            .filter(|fields| fields.len() == 4)
            .ok_or_else(invalid_marker)?;
        if value.as_object().is_none_or(|fields| fields.len() != 1) {
            return Err(invalid_marker());
        }
        let count = fields
            .get("count")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 2)
            .ok_or_else(invalid_marker)?;
        let min = fields
            .get("min")
            .and_then(Value::as_number)
            .cloned()
            .ok_or_else(invalid_marker)?;
        let max = fields
            .get("max")
            .and_then(Value::as_number)
            .cloned()
            .ok_or_else(invalid_marker)?;
        let source = fields.get("source").ok_or_else(invalid_marker)?;
        let reference = wrapped_json_reference(source)?.ok_or_else(invalid_marker)?;
        refs.push((
            value,
            NestedMarker::Reference(reference, Some((count, min, max))),
        ));
    } else if let Some(parts) = value.get(TEXT_FRAME_KEY) {
        if !parts.is_array() || value.as_object().is_none_or(|fields| fields.len() != 1) {
            return Err(invalid_marker());
        }
        refs.push((value, NestedMarker::Text));
    } else {
        match value {
            Value::Array(items) => {
                for item in items {
                    collect_markers(item, refs)?;
                }
            }
            Value::Object(fields) => {
                for item in fields.values_mut() {
                    collect_markers(item, refs)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn wrapped_json_reference(value: &Value) -> Result<Option<RetrievalReference>, TokenFoldError> {
    let Some(marker) = value.get("$tf_ref") else {
        return Ok(None);
    };
    if value.as_object().is_none_or(|object| object.len() != 1) {
        return Err(invalid_marker());
    }
    json_reference(marker).map(Some)
}

// A slot occupied by a pure in-scope marker is not inline data. This checks
// wire shape only; it never authorizes resolution or checks whether a blob exists.
pub(crate) fn is_scoped_json_reference(value: &Value, namespace: &str) -> bool {
    let Some(marker) = value
        .get("$tf_ref")
        .filter(|marker| is_inner_reference(marker))
    else {
        return false;
    };
    marker["namespace"].as_str() == Some(namespace)
        && marker["hash"].as_str().is_some_and(|hash| hash.len() == 64)
        && matches!(wrapped_json_reference(value), Ok(Some(_)))
}

fn is_inner_reference(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == 3
            && object.contains_key("hash")
            && object.contains_key("namespace")
            && object.get("alg").and_then(Value::as_str) == Some("sha256")
    })
}

fn json_reference(marker: &Value) -> Result<RetrievalReference, TokenFoldError> {
    let fields = marker.as_object().ok_or_else(invalid_marker)?;
    if !fields
        .keys()
        .all(|name| matches!(name.as_str(), "hash" | "alg" | "namespace"))
    {
        return Err(invalid_marker());
    }
    let string_field = |key| {
        fields
            .get(key)
            .map(|field| field.as_str().ok_or_else(invalid_marker))
            .transpose()
    };
    checked_reference(
        string_field("hash")?.ok_or_else(invalid_marker)?,
        string_field("alg")?.unwrap_or("sha256"),
        string_field("namespace")?,
    )
}

pub(super) fn legacy_reference(
    line: &[u8],
    capture: bool,
) -> Result<(RetrievalReference, Option<usize>), TokenFoldError> {
    let fields = std::str::from_utf8(line)
        .ok()
        .and_then(|line| line.strip_prefix("[tokenfold:retrieve "))
        .and_then(|line| line.strip_suffix(']'))
        .ok_or_else(invalid_marker)?;
    // Captures have the producer's full trailer; parse its tail from the right so
    // an existing namespace with spaces or a field-like substring is not truncated.
    if let Some((hash, rest)) = fields
        .strip_prefix("hash=")
        .and_then(|tail| tail.split_once(" alg=sha256 namespace="))
        && let Some((rest, ttl)) = rest.rsplit_once(" ttl=")
        && let Some((namespace, bytes)) = rest.rsplit_once(" bytes=")
    {
        let size = bytes.parse::<usize>().map_err(|_| invalid_marker())?;
        let ttl_seconds = ttl.parse::<u64>().map_err(|_| invalid_marker())?;
        if size.to_string() != bytes || ttl_seconds.to_string() != ttl {
            return Err(invalid_marker());
        }
        return Ok((
            checked_reference(hash, "sha256", Some(namespace))?,
            Some(size),
        ));
    }
    if capture {
        return Err(invalid_marker());
    }
    let [mut hash, mut alg, mut namespace, mut bytes, mut ttl] = [None; 5];
    for field in fields.split_ascii_whitespace() {
        let (key, value) = field.split_once('=').ok_or_else(invalid_marker)?;
        let slot = match key {
            "hash" => &mut hash,
            "alg" => &mut alg,
            "namespace" => &mut namespace,
            "bytes" => &mut bytes,
            "ttl" => &mut ttl,
            _ => return Err(invalid_marker()),
        };
        if value.is_empty() || slot.replace(value).is_some() {
            return Err(invalid_marker());
        }
    }
    if ttl.is_some_and(|value| value.parse::<u64>().is_err()) {
        return Err(invalid_marker());
    }
    let size = bytes
        .map(str::parse::<usize>)
        .transpose()
        .map_err(|_| invalid_marker())?;
    Ok((
        checked_reference(
            hash.ok_or_else(invalid_marker)?,
            alg.unwrap_or("sha256"),
            namespace,
        )?,
        size,
    ))
}

fn checked_reference(
    hash: &str,
    alg: &str,
    namespace: Option<&str>,
) -> Result<RetrievalReference, TokenFoldError> {
    validate_reference(hash, alg, namespace.map(str::to_owned)).map_err(|_| invalid_marker())
}

fn invalid_marker() -> TokenFoldError {
    TokenFoldError::InvalidInput("invalid retrieval marker".into())
}

fn encode_json(value: &Value) -> Result<Vec<u8>, TokenFoldError> {
    serde_json::to_vec(value)
        .map_err(|_| TokenFoldError::InternalError("could not serialize restored JSON".into()))
}

fn require_exact_literals(input: &[u8], value: &Value) -> Result<(), TokenFoldError> {
    let encoded = encode_json(value)?;
    if input == encoded || minify_json(input).is_ok_and(|minified| minified == encoded) {
        Ok(())
    } else {
        Err(TokenFoldError::InvalidInput(
            "restore would change JSON literals".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_text_frames_respect_authority_and_total_restore_budget() {
        let store = RetrievalStore::memory();
        let drop = store.store("雪\r\n".as_bytes(), "mine", None).unwrap();
        let frame = json!({"leaf":{(TEXT_FRAME_KEY):["lead ", {"$tf_ref":{"hash":drop.hash,"alg":"sha256","namespace":"mine"}}, "tail"]}});
        let wire = serde_json::to_vec(&frame).unwrap();
        let expected = serde_json::to_vec(&json!({"leaf":"lead 雪\r\ntail"})).unwrap();
        let restore = |allowed: &str, limit| {
            resolve_markers(&wire, Some(&store), "mine", &[allowed.into()], limit).unwrap()
        };
        assert_eq!(restore("other", None), RetrievalOutcome::Unauthorized);
        assert!(matches!(
            restore("mine", Some(expected.len() - 1)),
            RetrievalOutcome::OverBudget { .. }
        ));
        assert_eq!(
            restore("mine", Some(expected.len())),
            RetrievalOutcome::Found(ResolvedMarkers {
                bytes: expected,
                marker_count: 1,
                kind: Some(MarkerKind::Json),
            })
        );
        assert!(
            resolve_markers(
                br#"{"leaf":{"$tf_text_v1":["fake frame"]}}"#,
                None,
                "mine",
                &[],
                None
            )
            .is_err()
        );
    }
}
