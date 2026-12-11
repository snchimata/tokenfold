use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{ClientStore, Code, ErrorData, effective_mode, resolve_store, serialize_reply};
use crate::codec::{contains_folded_frame, is_native_text_frame, unfold_native_text_checked};
use crate::report::SupportMode;
use crate::retrieval_store::{RetrievalOutcome, RetrievalQuery, RetrievalStore, resolve_markers};
use crate::stats::{RetrievalActivity, RetrievalEvent};
use crate::transforms::{json_dict, json_fold, log_fold};

// Bound compressed input, cumulative store reads, and each representation on restore.
pub const MAX_RESTORE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[doc(hidden)]
pub enum RestoreProtocol {
    #[serde(rename = "openai_chat")]
    OpenAiChat,
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
    AnthropicMessages,
}

#[doc(hidden)]
pub enum ProviderRestoreError {
    BadOption,
    TooLarge,
}

#[doc(hidden)]
pub type ProviderRestore = fn(RestoreProtocol, &str) -> Result<String, ProviderRestoreError>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    text: String,
    store: Option<StoreOptions>,
    query: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    protocol: Option<RestoreProtocol>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoreOptions {
    pub(super) namespace: Option<String>,
    pub(super) data_dir: Option<PathBuf>,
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
pub(super) struct Restored {
    output: String,
}

/// Restore native SDK text or resolve a marker in an explicitly enabled local store.
pub fn restore_json(wire: &str) -> serde_json::Result<String> {
    restore_with_activity(wire, None, None)
}

/// Decode an explicitly selected provider transcript without using retrieval state.
#[doc(hidden)]
pub fn restore_json_with_provider(
    wire: &str,
    provider: ProviderRestore,
) -> serde_json::Result<String> {
    restore_with_activity(wire, None, Some(provider))
}

/// Independent retrieval accounting for a native SDK client.
#[derive(Default)]
pub struct RestoreClient(RetrievalActivity);

#[derive(Serialize)]
pub(super) struct RetrievalSnapshot {
    hit: usize,
    miss: usize,
    expired: usize,
}

impl RestoreClient {
    pub fn restore_json(&self, wire: &str) -> serde_json::Result<String> {
        restore_with_activity(wire, Some(&self.0), None)
    }

    pub fn stats_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(&serde_json::json!({"retrieval": self.snapshot()}))
    }

    pub(super) fn snapshot(&self) -> RetrievalSnapshot {
        let totals = self.0.snapshot();
        RetrievalSnapshot {
            hit: totals.hits,
            miss: totals.misses,
            expired: totals.expired,
        }
    }

    pub(super) fn restore_scoped(
        &self,
        call: Call,
        store: Option<&ClientStore>,
        provider: Option<ProviderRestore>,
    ) -> Result<Restored, Code> {
        restore(call, Some(&self.0), store, provider)
    }
}

fn restore_with_activity(
    wire: &str,
    activity: Option<&RetrievalActivity>,
    provider: Option<ProviderRestore>,
) -> serde_json::Result<String> {
    serialize_reply(
        serde_json::from_str(wire)
            .map_err(|_| ErrorData::new(Code::BadOption))
            .and_then(|call| restore(call, activity, None, provider).map_err(ErrorData::new)),
    )
}

fn restore(
    Call {
        text,
        store,
        query,
        protocol,
    }: Call,
    activity: Option<&RetrievalActivity>,
    bound: Option<&ClientStore>,
    provider: Option<ProviderRestore>,
) -> Result<Restored, Code> {
    let record = |event| {
        if let Some(activity) = activity {
            activity.record(event);
        }
    };
    if protocol.is_some() && (provider.is_none() || query.is_some() || store.is_some()) {
        return Err(Code::BadOption);
    }
    if effective_mode(SupportMode::Optimize).1 {
        return Ok(Restored { output: text });
    }
    if text.len() > MAX_RESTORE_BYTES {
        return Err(Code::TooLarge);
    }
    if let (Some(protocol), Some(provider)) = (protocol, provider) {
        let output = provider(protocol, &text).map_err(|error| match error {
            ProviderRestoreError::BadOption => Code::BadOption,
            ProviderRestoreError::TooLarge => Code::TooLarge,
        })?;
        if output.len() > MAX_RESTORE_BYTES {
            return Err(Code::TooLarge);
        }
        return Ok(Restored { output });
    }
    let query = query
        .as_deref()
        .map(RetrievalQuery::new)
        .transpose()
        .map_err(|_| Code::BadOption)?;
    let local = if bound.is_none() {
        resolve_store(store).map_err(|error| error.code)?
    } else {
        None
    };
    let default_namespace = "default".to_owned();
    let (namespace, store) = match bound.or(local.as_ref()) {
        Some((namespace, store)) => (namespace, Some(store.as_ref())),
        None => (&default_namespace, None),
    };
    let result = resolve_markers(
        text.as_bytes(),
        store,
        namespace,
        std::slice::from_ref(namespace),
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
    if is_native_text_frame(&bytes) {
        let text = std::str::from_utf8(&bytes).map_err(|_| Code::BadOption)?;
        return unfold_native_text_checked(text, MAX_RESTORE_BYTES, || false)
            .map_err(|_| Code::BadOption)?
            .ok_or(Code::TooLarge);
    }
    if bytes.starts_with(b"__tf_logfold1__\n") {
        let text = std::str::from_utf8(&bytes).map_err(|_| Code::BadOption)?;
        return log_fold::unfold_log_limited(text, MAX_RESTORE_BYTES)
            .map(String::into_bytes)
            .ok_or(Code::TooLarge);
    }
    if matches!(bytes.trim_ascii_start().first(), Some(b'{' | b'[')) {
        let value = match crate::safety::parse_unambiguous_json(&bytes) {
            Ok(value) if contains_folded_frame(&value) => value,
            Err(_)
                if serde_json::from_slice(&bytes)
                    .is_ok_and(|value| json_fold::contains_bounded_frames(&value)) =>
            {
                return Err(Code::BadOption);
            }
            _ => return Ok(bytes),
        };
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
