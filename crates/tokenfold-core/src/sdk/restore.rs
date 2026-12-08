use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Code, ErrorData, effective_mode, serialize_reply};
use crate::codec::contains_folded_frame;
use crate::report::SupportMode;
use crate::retrieval_store::{RetrievalOutcome, RetrievalQuery, RetrievalStore, resolve_markers};
use crate::stats::{RetrievalActivity, RetrievalEvent};
use crate::transforms::{json_dict, json_fold, log_fold};

// Bound compressed input, cumulative store reads, and each representation on restore.
pub const MAX_RESTORE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    text: String,
    store: Option<StoreOptions>,
    query: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoreOptions {
    namespace: Option<String>,
    data_dir: Option<PathBuf>,
}

impl StoreOptions {
    pub(super) fn resolve(self) -> Result<(String, RetrievalStore), Code> {
        let namespace = self.namespace.unwrap_or_else(|| "default".to_owned());
        if !matches!(Path::new(&namespace).components().next(),
            Some(Component::Normal(name)) if name == namespace.as_str())
            || namespace.contains(['/', '\\', '\0', ':'])
        {
            return Err(Code::BadOption);
        }
        let store = match self.data_dir {
            Some(dir) if dir.is_absolute() => RetrievalStore::filesystem(dir.join("retrieve")),
            Some(_) => return Err(Code::BadOption),
            None => RetrievalStore::default_filesystem(),
        };
        Ok((namespace, store))
    }
}

#[derive(Serialize)]
struct Restored {
    output: String,
}

/// Restore native SDK text or resolve a marker in an explicitly enabled local store.
pub fn restore_json(wire: &str) -> serde_json::Result<String> {
    restore_with_activity(wire, None)
}

/// Independent retrieval accounting for a native SDK client.
#[derive(Default)]
pub struct RestoreClient(RetrievalActivity);

impl RestoreClient {
    pub fn restore_json(&self, wire: &str) -> serde_json::Result<String> {
        restore_with_activity(wire, Some(&self.0))
    }

    pub fn stats_json(&self) -> serde_json::Result<String> {
        let totals = self.0.snapshot();
        serde_json::to_string(&serde_json::json!({"retrieval": {
            "hit": totals.hits, "miss": totals.misses, "expired": totals.expired
        }}))
    }
}

fn restore_with_activity(
    wire: &str,
    activity: Option<&RetrievalActivity>,
) -> serde_json::Result<String> {
    serialize_reply(
        serde_json::from_str(wire)
            .map_err(|_| ErrorData::new(Code::BadOption))
            .and_then(|call| restore(call, activity).map_err(ErrorData::new)),
    )
}

fn restore(
    Call { text, store, query }: Call,
    activity: Option<&RetrievalActivity>,
) -> Result<Restored, Code> {
    let record = |event| {
        if let Some(activity) = activity {
            activity.record(event);
        }
    };
    if effective_mode(SupportMode::Optimize).1 {
        return Ok(Restored { output: text });
    }
    if text.len() > MAX_RESTORE_BYTES {
        return Err(Code::TooLarge);
    }
    let query = query
        .as_deref()
        .map(RetrievalQuery::new)
        .transpose()
        .map_err(|_| Code::BadOption)?;
    let (namespace, store) = match store {
        Some(config) => {
            let (namespace, store) = config.resolve()?;
            (namespace, Some(store))
        }
        None => ("default".to_owned(), None),
    };
    let result = resolve_markers(
        text.as_bytes(),
        store.as_ref(),
        &namespace,
        std::slice::from_ref(&namespace),
        Some(MAX_RESTORE_BYTES),
    )
    .map_err(|error| match error {
        crate::TokenFoldError::InvalidInput(_) => Code::BadOption,
        _ => Code::Internal,
    })?;
    let (bytes, from_store) = match result {
        // Originals are data, not another instruction to decode or open the store.
        RetrievalOutcome::Found(found) if found.marker_count != 0 => (found.bytes, true),
        RetrievalOutcome::Found(found) => (restore_inline(found.bytes)?, false),
        RetrievalOutcome::Missing if store.is_none() => return Err(Code::NeedsStore),
        RetrievalOutcome::Missing => {
            record(RetrievalEvent::Miss);
            return Err(Code::NotFound);
        }
        RetrievalOutcome::Expired => {
            record(RetrievalEvent::Expired);
            return Err(Code::Expired);
        }
        RetrievalOutcome::Unauthorized => return Err(Code::NamespaceDenied),
        RetrievalOutcome::OverBudget { .. } => return Err(Code::TooLarge),
    };
    let output = String::from_utf8(bytes).map_err(|_| Code::NotJson)?;
    if query.is_some_and(|query| !query.matches_text(&output)) {
        if from_store {
            record(RetrievalEvent::Miss);
        }
        return Err(Code::NotFound);
    }
    if from_store {
        record(RetrievalEvent::Hit);
    }
    Ok(Restored { output })
}

fn restore_inline(bytes: Vec<u8>) -> Result<Vec<u8>, Code> {
    if bytes.starts_with(b"__tf_logfold1__\n") {
        let text = std::str::from_utf8(&bytes).map_err(|_| Code::BadOption)?;
        return log_fold::unfold_log_limited(text, MAX_RESTORE_BYTES)
            .map(String::into_bytes)
            .ok_or(Code::TooLarge);
    }
    if matches!(bytes.trim_ascii_start().first(), Some(b'{' | b'['))
        && let Ok(value) = crate::safety::parse_unambiguous_json(&bytes)
        && contains_folded_frame(&value)
    {
        let undicted = json_dict::undict_json_limited(&value, MAX_RESTORE_BYTES)
            .map_err(|_| Code::BadOption)?
            .ok_or(Code::TooLarge)?;
        drop(value);
        return json_fold::unfold_json_limited(&undicted, MAX_RESTORE_BYTES)
            .map_err(|_| Code::BadOption)?
            .ok_or(Code::TooLarge);
    }
    Ok(bytes)
}
