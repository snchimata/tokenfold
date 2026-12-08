use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Code, ErrorData, effective_mode, serialize_reply};
use crate::codec::{DecodeFormat, contains_folded_frame, decode};
use crate::report::SupportMode;
use crate::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    text: String,
    store: Option<StoreOptions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreOptions {
    namespace: Option<String>,
    data_dir: Option<PathBuf>,
}

#[derive(Serialize)]
struct Restored {
    output: String,
}

/// Restore native SDK text or resolve a marker in an explicitly enabled local store.
pub fn restore_json(wire: &str) -> serde_json::Result<String> {
    serialize_reply(
        serde_json::from_str(wire)
            .map_err(|_| ErrorData::new(Code::BadOption))
            .and_then(|call| restore(call).map_err(ErrorData::new)),
    )
}

fn restore(Call { text, store }: Call) -> Result<Restored, Code> {
    if effective_mode(SupportMode::Optimize).1 {
        return Ok(Restored { output: text });
    }
    let namespace = store
        .as_ref()
        .and_then(|config| config.namespace.as_deref())
        .unwrap_or("default");
    if !matches!(Path::new(namespace).components().next(),
        Some(Component::Normal(name)) if name == namespace)
        || namespace.contains(['/', '\\', '\0', ':'])
    {
        return Err(Code::BadOption);
    }
    let store = match &store {
        None => None,
        Some(config) => Some(match &config.data_dir {
            Some(dir) if dir.is_absolute() => RetrievalStore::filesystem(dir.join("retrieve")),
            Some(_) => return Err(Code::BadOption),
            None => RetrievalStore::default_filesystem(),
        }),
    };
    let authorized = [namespace.to_owned()];
    let result = resolve_markers(
        text.as_bytes(),
        store.as_ref(),
        namespace,
        &authorized,
        None,
    )
    .map_err(|error| match error {
        crate::TokenFoldError::InvalidInput(_) => Code::BadOption,
        _ => Code::Internal,
    })?;
    let bytes = match result {
        // Originals are data, not another instruction to decode or open the store.
        RetrievalOutcome::Found(found) if found.marker_count != 0 => found.bytes,
        RetrievalOutcome::Found(found) => restore_inline(found.bytes)?,
        RetrievalOutcome::Missing if store.is_none() => return Err(Code::NeedsStore),
        RetrievalOutcome::Missing => return Err(Code::NotFound),
        RetrievalOutcome::Expired => return Err(Code::Expired),
        RetrievalOutcome::Unauthorized => return Err(Code::NamespaceDenied),
        RetrievalOutcome::OverBudget { .. } => return Err(Code::TooLarge),
    };
    String::from_utf8(bytes)
        .map(|output| Restored { output })
        .map_err(|_| Code::NotJson)
}

fn restore_inline(bytes: Vec<u8>) -> Result<Vec<u8>, Code> {
    let format = if bytes.starts_with(b"__tf_logfold1__\n") {
        DecodeFormat::Text
    } else if matches!(bytes.trim_ascii_start().first(), Some(b'{' | b'['))
        && crate::safety::parse_unambiguous_json(&bytes)
            .is_ok_and(|value| contains_folded_frame(&value))
    {
        DecodeFormat::Json
    } else {
        return Ok(bytes);
    };
    decode(&bytes, format).map_err(|_| Code::BadOption)
}
