//! Reversible evidence store and retrieval: content-addressed storage of pre-transform
//! originals, plus the `[retrieval]` `tokenfold.toml` schema block that configures it.
//!
//! Whole-payload storage is optional; recoverable JSON pruning additionally stores each
//! omitted item through `store_batch()` before emitting an inline `$tf_ref` marker.
//! Batches fail closed on ordinary I/O errors. Filesystem operations share an OS file lock;
//! process termination can leave staged/orphan entries, never a successfully returned partial
//! payload. Original bytes containing detected secrets are rejected at the store boundary.
//!
//! Hash algorithm is SHA-256 only in this pass; `blake3` is a documented, rejected scope cut
//! (see [`RetrievalStore::open`]). Backends are `memory` (in-process, used in tests) and
//! `filesystem` (the default persistent backend); `sqlite` is likewise a documented, rejected
//! scope cut.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::errors::TokenFoldError;
use crate::transforms::redaction;

pub(crate) mod handoff;
mod query;
mod restore;
pub use query::RetrievalQuery;
pub(crate) use restore::is_scoped_json_reference;
pub use restore::{MarkerKind, ResolvedMarkers, contains_inline_marker_checked, resolve_markers};

pub(crate) const TEXT_FRAME_KEY: &str = "$tf_text_v1";

/// `tokenfold.toml`'s documented `[retrieval].ttl_seconds` default (7 days).
pub const DEFAULT_TTL_SECONDS: u64 = 604_800;
/// How long GC keeps only a hash/namespace and an expiry timestamp after deleting the original.
pub const EXPIRY_RECORD_TTL_SECONDS: u64 = 604_800;
const STORE_LOCK: &str = ".tokenfold.lock";
const PROBE_META_LIMIT: u64 = 64 * 1024;

/// One retrieval marker's worth of metadata, in the documented marker grammar:
/// `[tokenfold:retrieve hash=<hex> alg=sha256 namespace=<ns> bytes=<n> ttl=<seconds>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievalMarker {
    pub hash: String,
    pub alg: &'static str,
    pub namespace: String,
    pub bytes: usize,
    pub ttl_seconds: Option<u64>,
}

/// A validated reference to one stored original. Accepted inputs are a raw SHA-256 hash,
/// the legacy `[tokenfold:retrieve ...]` marker, or the JSON `{"$tf_ref": ...}` marker
/// emitted by lossy JSON pruning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievalReference {
    pub hash: String,
    pub namespace: Option<String>,
}

pub fn parse_retrieval_reference(reference: &str) -> Result<RetrievalReference, TokenFoldError> {
    let reference = reference.trim();
    if reference.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(reference).map_err(|error| {
            TokenFoldError::InvalidInput(format!("invalid retrieval JSON marker: {error}"))
        })?;
        let marker = value.get("$tf_ref").unwrap_or(&value);
        let hash = marker
            .get("hash")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                TokenFoldError::InvalidInput(
                    "retrieval JSON marker has no string hash field".into(),
                )
            })?;
        let alg = marker
            .get("alg")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("sha256");
        let namespace = marker
            .get("namespace")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        return validate_reference(hash, alg, namespace);
    }
    if reference.starts_with("[tokenfold:retrieve ") && reference.ends_with(']') {
        // The producer's namespace may contain spaces or field-like text.
        return restore::legacy_reference(reference.as_bytes(), false).map(|(parsed, _)| parsed);
    }
    if reference.contains("tokenfold:retrieve") {
        let hash = extract_marker_field(reference, "hash").ok_or_else(|| {
            TokenFoldError::InvalidInput("retrieval marker has no hash=<hex> field".into())
        })?;
        let alg = extract_marker_field(reference, "alg").unwrap_or_else(|| "sha256".into());
        return validate_reference(&hash, &alg, extract_marker_field(reference, "namespace"));
    }
    validate_reference(reference, "sha256", None)
}

fn validate_reference(
    hash: &str,
    alg: &str,
    namespace: Option<String>,
) -> Result<RetrievalReference, TokenFoldError> {
    if alg != "sha256" {
        return Err(TokenFoldError::InvalidInput(format!(
            "unsupported retrieval hash algorithm {alg:?}; expected \"sha256\""
        )));
    }
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(TokenFoldError::InvalidInput(format!(
            "{hash:?} is not a valid SHA-256 hex hash"
        )));
    }
    if namespace
        .as_deref()
        .is_some_and(|value| !is_safe_path_component(value))
    {
        return Err(TokenFoldError::InvalidInput(format!(
            "invalid retrieval namespace: {:?}",
            namespace.as_deref().unwrap_or_default()
        )));
    }
    Ok(RetrievalReference {
        hash: hash.to_ascii_lowercase(),
        namespace,
    })
}

fn extract_marker_field(marker: &str, field: &str) -> Option<String> {
    let needle = format!("{field}=");
    let start = marker.find(&needle)? + needle.len();
    let rest = &marker[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == ']')
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// The producer recorded by a trusted writer, never inferred from reference text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalStrategy {
    pub id: String,
    pub version: String,
}

impl RetrievalStrategy {
    pub fn new(id: &str, version: &str) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievedOriginal {
    pub bytes: Vec<u8>,
    /// Known producers of these bytes; empty for legacy or untyped writes.
    pub strategies: Vec<RetrievalStrategy>,
}

/// Result of a retrieval lookup. Deliberately has no "partial" variant: a caller either gets
/// the exact original bytes back, or an explicit reason it did not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetrievalOutcome<T = Vec<u8>> {
    Found(T),
    Missing,
    Expired,
    /// The caller asked for a namespace it is not authorized to read.
    ///
    /// Reported instead of `Missing` so a host can tell "I may not look here" from "it is not
    /// there". It never reveals whether the hash exists: an unauthorized read must not become an
    /// existence oracle for another namespace.
    Unauthorized,
    /// The entry exists, but restoring it would exceed the caller's restored-context budget.
    ///
    /// The original is returned whole or not at all. A truncated JSON row handed back as if it
    /// were the original would silently corrupt the recovered context, so the budget is enforced
    /// by refusing, never by cutting.
    OverBudget {
        /// Size of the whole entry, which is what restoring it would cost.
        bytes: usize,
        /// The budget that was exceeded.
        limit_bytes: usize,
    },
}

impl<T> RetrievalOutcome<T> {
    fn map<U>(self, transform: impl FnOnce(T) -> U) -> RetrievalOutcome<U> {
        match self {
            Self::Found(value) => RetrievalOutcome::Found(transform(value)),
            Self::Missing => RetrievalOutcome::Missing,
            Self::Expired => RetrievalOutcome::Expired,
            Self::Unauthorized => RetrievalOutcome::Unauthorized,
            Self::OverBudget { bytes, limit_bytes } => {
                RetrievalOutcome::OverBudget { bytes, limit_bytes }
            }
        }
    }
}

fn restore_size_refusal<T>(bytes: usize, limit: Option<usize>) -> Option<RetrievalOutcome<T>> {
    let limit_bytes = limit?;
    (bytes > limit_bytes).then_some(RetrievalOutcome::OverBudget { bytes, limit_bytes })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct GcOutcome {
    pub expired_removed: usize,
    pub evicted_removed: usize,
    /// Entries past their TTL that were kept because an unexpired lease still promised them.
    pub retained_protected: usize,
    /// Eviction candidates skipped because they were leased or legacy.
    pub eviction_skipped_protected: usize,
}

/// One outstanding promise that an entry stays retrievable until `retain_until_unix`,
/// regardless of the entry's own TTL.
///
/// A lease is what makes a reference durable: the process that created the entry may exit,
/// and its TTL may elapse, but a lease keeps the original recoverable for the holder. Leases
/// are released explicitly and independently of their promised expiry — a holder that no
/// longer needs the original gives it back before the clock runs out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    /// Opaque, caller-supplied holder identity (a session id, a request id). It is never
    /// logged and never interpreted; it only lets a holder release its own lease.
    pub holder: String,
    /// The retention floor. While `now < retain_until_unix`, this entry is not removable,
    /// even if `stored_at_unix + ttl_seconds` has already passed.
    pub retain_until_unix: u64,
}

/// The current retention-metadata schema version written by this build.
///
/// Version 0 is reserved for entries written before versioned metadata existed: they carry no
/// leases and no quota history, so this build treats them conservatively (see
/// `EntryMeta::is_legacy`) rather than guessing.
pub const META_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntryMeta {
    /// Absent in entries written before versioned metadata; `#[serde(default)]` maps those
    /// to 0 so an old store directory loads without a migration step.
    #[serde(default)]
    version: u32,
    stored_at_unix: u64,
    ttl_seconds: Option<u64>,
    bytes: usize,
    /// Absent in pre-versioned entries, which is exactly why those are treated conservatively.
    #[serde(default)]
    leases: Vec<Lease>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    strategies: Vec<RetrievalStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expired_removed_at: Option<u64>,
}

impl EntryMeta {
    fn expiry_record(now: u64) -> Self {
        Self {
            version: META_VERSION,
            stored_at_unix: now,
            ttl_seconds: Some(0),
            bytes: 0,
            leases: Vec::new(),
            strategies: Vec::new(),
            expired_removed_at: Some(now),
        }
    }

    /// True for entries written before versioned metadata existed.
    ///
    /// A legacy entry cannot be known to be unleased, because the field that records leases did
    /// not exist when it was written. Deleting one on quota pressure could break a reference
    /// this build has no record of, so legacy entries are only ever removed by their own TTL —
    /// and only after that TTL has actually elapsed.
    fn is_legacy(&self) -> bool {
        self.version < META_VERSION
    }

    /// True while an unexpired lease still promises this entry.
    fn has_active_lease(&self, now: u64) -> bool {
        self.leases
            .iter()
            .any(|lease| lease.retain_until_unix > now)
    }

    /// True when this entry must not be deleted: an unexpired lease promised it.
    fn is_leased(&self, now: u64) -> bool {
        self.has_active_lease(now)
    }
}

// `pub` only because it's the type of a field inside the public `RetrievalStore::Memory`
// variant (tuple-variant fields of a `pub enum` are implicitly public); its own fields stay
// private; nothing outside this module ever constructs or reads one directly.
pub struct MemoryEntry {
    bytes: Vec<u8>,
    meta: EntryMeta,
}

/// A content-addressed, namespaced store for reversible originals. Backend-dispatching enum
/// rather than a trait object: only two live variants exist in this pass, so a trait would add
/// indirection without buying any real polymorphism.
pub enum RetrievalStore {
    Memory(Mutex<HashMap<(String, String), MemoryEntry>>),
    Filesystem { root: PathBuf },
}

impl RetrievalStore {
    pub fn memory() -> Self {
        RetrievalStore::Memory(Mutex::new(HashMap::new()))
    }

    pub fn filesystem(root: impl Into<PathBuf>) -> Self {
        RetrievalStore::Filesystem { root: root.into() }
    }

    /// The default persistent store used when nothing overrides it: a `filesystem` backend
    /// rooted at [`default_store_path`].
    pub fn default_filesystem() -> Self {
        Self::filesystem(default_store_path())
    }

    /// Builds a store from `tokenfold.toml`'s `[retrieval]` schema values. `hash_algorithm` and
    /// `backend` are validated here so that selecting an unimplemented option (`blake3`,
    /// `sqlite`) fails clearly instead of silently behaving like `sha256`/`filesystem`.
    pub fn open(
        backend: &str,
        hash_algorithm: &str,
        store_path_override: Option<PathBuf>,
    ) -> Result<Self, TokenFoldError> {
        if hash_algorithm != "sha256" {
            return Err(TokenFoldError::ConfigError(format!(
                "retrieval hash_algorithm {hash_algorithm:?} is not implemented yet in v0.2; only \"sha256\" is supported"
            )));
        }
        match backend {
            "memory" => Ok(Self::memory()),
            "filesystem" => Ok(Self::filesystem(
                store_path_override.unwrap_or_else(default_store_path),
            )),
            "sqlite" => Err(TokenFoldError::ConfigError(
                "retrieval backend \"sqlite\" is not implemented yet in v0.2; use \"memory\" or \"filesystem\"".to_string(),
            )),
            other => Err(TokenFoldError::ConfigError(format!(
                "unknown retrieval backend {other:?}; expected \"memory\" or \"filesystem\" (\"sqlite\" is a documented v0.2 scope cut)"
            ))),
        }
    }

    /// Persists `bytes` under their SHA-256 hex hash, namespaced by `namespace`. Refuses to
    /// store a batch if the raw bytes or a decoded JSON string literal in any entry
    /// match a known secret pattern. This check precedes all writes.
    pub fn store(
        &self,
        bytes: &[u8],
        namespace: &str,
        ttl_seconds: Option<u64>,
    ) -> Result<RetrievalMarker, TokenFoldError> {
        self.store_batch(&[(bytes, namespace, ttl_seconds)])
            .map(|mut markers| markers.remove(0))
    }

    /// Stores a set as one publication unit, subject to an optional admission quota.
    ///
    /// Admission runs **before** publication: if admitting this batch would push live stored
    /// bytes past `max_store_bytes`, the whole batch is rejected with
    /// [`TokenFoldError::QuotaExceeded`] and nothing is written. Admission never evicts to make
    /// room — evicting here would destroy a reference some other holder still depends on, which
    /// is exactly the failure a quota is supposed to prevent. Running GC first, or raising the
    /// quota, is the caller's deliberate choice.
    ///
    /// Bytes for entries already present under the same hash are not counted twice: re-storing
    /// identical content is idempotent and must not be charged against the quota twice.
    pub fn store_batch_within(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
    ) -> Result<Vec<RetrievalMarker>, TokenFoldError> {
        self.store_batch_within_until(entries, max_store_bytes, || false)
            .map(|markers| markers.expect("unlimited storage cannot expire"))
    }

    /// Cooperatively checks expiry between preparation entries and before publishing under the lock.
    /// A started atomic publication must finish as a unit. `None` means no originals
    /// were published because the deadline elapsed.
    pub fn store_batch_within_until(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
        expired: impl FnMut() -> bool,
    ) -> Result<Option<Vec<RetrievalMarker>>, TokenFoldError> {
        self.store_batch_with_strategy_until(entries, max_store_bytes, None, expired)
    }

    /// Publish provenance under the same lock and admission checks as the original bytes.
    pub fn store_batch_with_strategy_until(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
        strategy: Option<&RetrievalStrategy>,
        expired: impl FnMut() -> bool,
    ) -> Result<Option<Vec<RetrievalMarker>>, TokenFoldError> {
        self.store_batch_with_entry_strategies_until(
            entries,
            max_store_bytes,
            |_| strategy.cloned(),
            expired,
        )
    }

    /// Publish a mixed-strategy batch atomically. Provenance comes from the planner, not marker text.
    #[doc(hidden)]
    pub fn store_batch_with_entry_strategies_until(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
        strategy: impl Fn(usize) -> Option<RetrievalStrategy>,
        expired: impl FnMut() -> bool,
    ) -> Result<Option<Vec<RetrievalMarker>>, TokenFoldError> {
        self.store_batch_with_commit_until(entries, max_store_bytes, strategy, expired, || true)
    }

    // The commit gate runs once, under the backend lock, just before atomic publication.
    pub(crate) fn store_batch_with_commit_until(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
        strategy: impl Fn(usize) -> Option<RetrievalStrategy>,
        expired: impl FnMut() -> bool,
        commit: impl FnOnce() -> bool,
    ) -> Result<Option<Vec<RetrievalMarker>>, TokenFoldError> {
        self.store_batch_transaction(
            entries,
            max_store_bytes,
            strategy,
            expired,
            commit,
            None::<fn() -> bool>,
        )
    }

    /// Finalize a dependent write only after the originals are staged under the store lock.
    /// The finalizer must not access the same store. Refusal rolls back this batch.
    pub(crate) fn store_batch_with_finalizer_until(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
        strategy: impl Fn(usize) -> Option<RetrievalStrategy>,
        expired: impl FnMut() -> bool,
        finalize: impl FnOnce() -> bool,
    ) -> Result<Option<Vec<RetrievalMarker>>, TokenFoldError> {
        self.store_batch_transaction(
            entries,
            max_store_bytes,
            strategy,
            expired,
            || true,
            Some(finalize),
        )
    }

    fn store_batch_transaction(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
        max_store_bytes: Option<u64>,
        strategy: impl Fn(usize) -> Option<RetrievalStrategy>,
        mut expired: impl FnMut() -> bool,
        commit: impl FnOnce() -> bool,
        finalize: Option<impl FnOnce() -> bool>,
    ) -> Result<Option<Vec<RetrievalMarker>>, TokenFoldError> {
        if expired() {
            return Ok(None);
        }
        let mut prepared = Vec::new();
        for (index, (bytes, namespace, ttl_seconds)) in entries.iter().enumerate() {
            if index != 0 && expired() {
                return Ok(None);
            }
            validate_store_input(bytes, namespace)?;
            let producer = strategy(index);
            if let Some(producer) = &producer {
                screen_storage_bytes(producer.id.as_bytes())?;
                screen_storage_bytes(producer.version.as_bytes())?;
            }
            let hash = hex_sha256(bytes);
            let meta = EntryMeta {
                version: META_VERSION,
                stored_at_unix: now_unix(),
                ttl_seconds: *ttl_seconds,
                bytes: bytes.len(),
                leases: Vec::new(),
                strategies: producer.into_iter().collect(),
                expired_removed_at: None,
            };
            let marker = RetrievalMarker {
                hash,
                alg: "sha256",
                namespace: (*namespace).to_string(),
                bytes: bytes.len(),
                ttl_seconds: *ttl_seconds,
            };
            prepared.push((bytes.to_vec(), meta, marker));
        }
        if expired() {
            return Ok(None);
        }

        match self {
            RetrievalStore::Memory(map) => {
                let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
                check_admission(
                    &prepared,
                    max_store_bytes,
                    guard.values().map(|entry| entry.meta.bytes as u64).sum(),
                    |marker| {
                        guard
                            .get(&(marker.namespace.clone(), marker.hash.clone()))
                            .is_some_and(|entry| entry.meta.expired_removed_at.is_none())
                    },
                )?;
                if expired() || !commit() || !finalize.is_none_or(|finalize| finalize()) {
                    return Ok(None);
                }
                for (bytes, meta, marker) in &prepared {
                    let mut meta = meta.clone();
                    if let Some(existing) =
                        guard.get(&(marker.namespace.clone(), marker.hash.clone()))
                    {
                        merge_metadata(&mut meta, &existing.meta);
                    }
                    guard.insert(
                        (marker.namespace.clone(), marker.hash.clone()),
                        MemoryEntry {
                            bytes: bytes.clone(),
                            meta,
                        },
                    );
                }
            }
            RetrievalStore::Filesystem { root } => {
                std::fs::create_dir_all(root)?;
                let _lock = lock_store(root)?;
                if max_store_bytes.is_some() {
                    let Some(metadata) = read_all_metadata(root, &mut expired)? else {
                        return Ok(None);
                    };
                    let existing = stored_payload_bytes(&metadata);
                    check_admission(&prepared, max_store_bytes, existing, |marker| {
                        let dir = root.join(&marker.namespace);
                        dir.join(format!("{}.bin", marker.hash)).is_file()
                            && std::fs::read(dir.join(format!("{}.meta.json", marker.hash)))
                                .ok()
                                .and_then(|bytes| serde_json::from_slice::<EntryMeta>(&bytes).ok())
                                .is_some_and(|meta| meta.expired_removed_at.is_none())
                    })?;
                }
                if expired() || !commit() {
                    return Ok(None);
                }
                let mut published = vec![None; prepared.len()];
                let writes = write_filesystem_batch(root, &prepared, &mut published);
                if writes.is_err() || !finalize.is_none_or(|finalize| !expired() && finalize()) {
                    // Unwind every successful write, including workers beyond a failed chunk.
                    for ((_, _, marker), state) in prepared.iter().zip(published).rev() {
                        let Some((previous, had_data)) = state else {
                            continue;
                        };
                        let dir = root.join(&marker.namespace);
                        let path = dir.join(format!("{}.meta.json", marker.hash));
                        if !had_data {
                            std::fs::remove_file(dir.join(format!("{}.bin", marker.hash))).ok();
                        }
                        if let Some(previous) = previous {
                            if let Ok(temp) = stage_file(&path, &previous) {
                                publish_file(&temp, &path).ok();
                            }
                        } else {
                            std::fs::remove_file(path).ok();
                        }
                    }
                    return writes.map(|()| None);
                }
            }
        }

        Ok(Some(
            prepared.into_iter().map(|(_, _, marker)| marker).collect(),
        ))
    }

    /// The unlimited-quota form of [`RetrievalStore::store_batch_within`], kept byte-for-byte
    /// compatible with the pre-EP-05 signature and behavior.
    ///
    /// Stores a set as one publication unit. On failure, no newly-created entry remains.
    pub fn store_batch(
        &self,
        entries: &[(&[u8], &str, Option<u64>)],
    ) -> Result<Vec<RetrievalMarker>, TokenFoldError> {
        self.store_batch_within(entries, None)
    }

    /// Looks up `hash` in `namespace`, returning a whole entry or an explicit absence.
    pub fn retrieve(&self, hash: &str, namespace: &str) -> RetrievalOutcome {
        self.retrieve_original(hash, namespace, None, false)
            .map(|entry| entry.bytes)
    }

    /// Confirm a reversible projection can reuse exact, live originals under the same
    /// quota as generation. Never create the lock, renew retention or modify stored data.
    #[doc(hidden)]
    pub fn confirms_published_batch_until<'a>(
        &self,
        namespace: &str,
        entries: impl IntoIterator<Item = (&'a str, &'a [u8])>,
        max_store_bytes: Option<u64>,
        mut expired: impl FnMut() -> bool,
    ) -> Option<bool> {
        let Self::Filesystem { root } = self else {
            return Some(false);
        };
        if expired() || !is_safe_path_component(namespace) {
            return None;
        }
        let lock = File::open(root.join(STORE_LOCK)).ok()?;
        lock.try_lock_shared().ok()?;
        if !has_exact_namespace_entry(root, namespace) {
            return Some(false);
        }
        let dir = root.join(namespace);
        let mut buffer = [0; 4096];
        for (hash, expected) in entries {
            if expired() || !is_safe_path_component(hash) {
                return None;
            }
            let path = dir.join(format!("{hash}.meta.json"));
            let Some(meta) = probe_metadata(&path).ok()? else {
                return Some(false);
            };
            if !meta.is_file() || meta.len() > PROBE_META_LIMIT {
                return Some(false);
            }
            let mut raw = Vec::new();
            File::open(path)
                .ok()?
                .take(PROBE_META_LIMIT + 1)
                .read_to_end(&mut raw)
                .ok()?;
            if raw.len() as u64 > PROBE_META_LIMIT {
                return Some(false);
            }
            let meta: EntryMeta = serde_json::from_slice(&raw).ok()?;
            if meta.expired_removed_at.is_some()
                || is_removable(&meta, now_unix())
                || meta.bytes != expected.len()
            {
                return Some(false);
            }
            let path = dir.join(format!("{hash}.bin"));
            if !probe_metadata(&path)
                .ok()?
                .is_some_and(|file| file.is_file() && file.len() == expected.len() as u64)
            {
                return Some(false);
            }
            if !matches_bytes(
                &mut File::open(path).ok()?,
                expected,
                &mut buffer,
                &mut expired,
            )? {
                return Some(false);
            }
        }
        if let Some(cap) = max_store_bytes {
            let metadata = read_all_metadata(root, &mut expired).ok()??;
            // All candidate originals already exist; no new payload bytes would be charged.
            if stored_payload_bytes(&metadata) > cap {
                return Some(false);
            }
        }
        (!expired()).then_some(true)
    }

    /// Check an exact content match in a trusted namespace, without reading any original bytes.
    /// `None` means the result was inconclusive; the caller should leave the candidate inline.
    pub(crate) fn contains_live_original(
        &self,
        namespace: &str,
        bytes: &[u8],
        mut expired: impl FnMut() -> bool,
    ) -> Option<bool> {
        if !is_safe_path_component(namespace) || expired() {
            return None;
        }
        let mut hash = || {
            let mut digest = Sha256::new();
            for chunk in bytes.chunks(16 * 1024) {
                if expired() {
                    return None;
                }
                digest.update(chunk);
            }
            Some(format!("{:x}", digest.finalize()))
        };
        match self {
            Self::Memory(map) => {
                let guard = map.try_lock().ok()?;
                if guard.is_empty() {
                    return Some(false);
                }
                let key = (namespace.to_owned(), hash()?);
                Some(guard.get(&key).is_some_and(|entry| {
                    entry.meta.expired_removed_at.is_none()
                        && !is_removable(&entry.meta, now_unix())
                        && entry.bytes.len() == bytes.len()
                }))
            }
            Self::Filesystem { root } => {
                let dir = root.join(namespace);
                if !probe_metadata(&dir).ok()?.is_some_and(|meta| meta.is_dir()) {
                    return Some(false);
                }
                let hash = hash()?;
                let meta_path = dir.join(format!("{hash}.meta.json"));
                let Some(metadata) = probe_metadata(&meta_path).ok()? else {
                    return Some(false);
                };
                if !has_exact_namespace_entry(root, namespace) {
                    return Some(false);
                }
                if !metadata.is_file() || metadata.len() > PROBE_META_LIMIT {
                    return None;
                }
                let _lock = match File::open(root.join(STORE_LOCK)) {
                    Ok(lock) => {
                        lock.try_lock_shared().ok()?;
                        Some(lock)
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(_) => return None,
                };
                if expired() {
                    return None;
                }
                let mut encoded = Vec::new();
                File::open(meta_path)
                    .ok()?
                    .take(PROBE_META_LIMIT + 1)
                    .read_to_end(&mut encoded)
                    .ok()?;
                if encoded.len() as u64 > PROBE_META_LIMIT {
                    return None;
                }
                let meta: EntryMeta = serde_json::from_slice(&encoded).ok()?;
                if meta.expired_removed_at.is_some() || is_removable(&meta, now_unix()) {
                    return Some(false);
                }
                let data = probe_metadata(&dir.join(format!("{hash}.bin"))).ok()?;
                Some(
                    meta.bytes == bytes.len()
                        && data
                            .is_some_and(|file| file.is_file() && file.len() == bytes.len() as u64),
                )
            }
        }
    }

    fn retrieve_original(
        &self,
        hash: &str,
        namespace: &str,
        limit: Option<usize>,
        require_exact_namespace: bool,
    ) -> RetrievalOutcome<RetrievedOriginal> {
        if !is_safe_path_component(namespace) || !is_safe_path_component(hash) {
            return RetrievalOutcome::Missing;
        }

        match self {
            RetrievalStore::Memory(map) => {
                let guard = map.lock().unwrap_or_else(|e| e.into_inner());
                match guard.get(&(namespace.to_string(), hash.to_string())) {
                    None => RetrievalOutcome::Missing,
                    Some(entry) if let Some(removed_at) = entry.meta.expired_removed_at => {
                        expiry_record_outcome(removed_at, now_unix())
                    }
                    // A lease is a promise that the original stays retrievable, so an entry that
                    // is past its TTL but still leased is served, not reported as gone. GC keeps
                    // the bytes for exactly this reason; refusing them here would make the
                    // promise unkeepable.
                    Some(entry) if is_expired(&entry.meta) && !entry.meta.is_leased(now_unix()) => {
                        RetrievalOutcome::Expired
                    }
                    Some(entry) => {
                        restore_size_refusal(entry.bytes.len(), limit).unwrap_or_else(|| {
                            RetrievalOutcome::Found(RetrievedOriginal {
                                bytes: entry.bytes.clone(),
                                strategies: entry.meta.strategies.clone(),
                            })
                        })
                    }
                }
            }
            RetrievalStore::Filesystem { root } => {
                if !root.is_dir() {
                    return RetrievalOutcome::Missing;
                }
                let Ok(_lock) = lock_store(root) else {
                    return RetrievalOutcome::Missing;
                };
                let dir = root.join(namespace);
                // Authorization is for the literal namespace, not the aliases a filesystem
                // may resolve for it (for example an NTFS case alias or a symlink).
                if require_exact_namespace && !has_exact_namespace_entry(root, namespace) {
                    return RetrievalOutcome::Missing;
                }
                let meta_path = dir.join(format!("{hash}.meta.json"));
                let data_path = dir.join(format!("{hash}.bin"));
                let Ok(meta_bytes) = std::fs::read(&meta_path) else {
                    return RetrievalOutcome::Missing;
                };
                let Ok(meta) = serde_json::from_slice::<EntryMeta>(&meta_bytes) else {
                    return RetrievalOutcome::Missing;
                };
                if let Some(removed_at) = meta.expired_removed_at {
                    return expiry_record_outcome(removed_at, now_unix());
                }
                if is_expired(&meta) && !meta.is_leased(now_unix()) {
                    return RetrievalOutcome::Expired;
                }
                let Ok(mut file) = File::open(data_path) else {
                    return RetrievalOutcome::Missing;
                };
                let mut bytes = Vec::new();
                let read = if let Some(cap) = limit {
                    let Ok(metadata) = file.metadata() else {
                        return RetrievalOutcome::Missing;
                    };
                    let len = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
                    if let Some(refusal) = restore_size_refusal(len, limit) {
                        return refusal;
                    }
                    // Bound the read even if an external writer grows the file after stat.
                    file.take((cap as u64).saturating_add(1))
                        .read_to_end(&mut bytes)
                } else {
                    file.read_to_end(&mut bytes)
                };
                if read.is_err() {
                    return RetrievalOutcome::Missing;
                }
                restore_size_refusal(bytes.len(), limit).unwrap_or(RetrievalOutcome::Found(
                    RetrievedOriginal {
                        bytes,
                        strategies: meta.strategies,
                    },
                ))
            }
        }
    }

    /// Promises that `hash` stays retrievable in `namespace` until `retain_for_seconds` from now,
    /// for `holder`.
    ///
    /// This is the durability primitive: the entry survives its own TTL, and survives the exit of
    /// whichever process stored it, because the promise lives in the entry's metadata rather than
    /// in a caller's memory. Acquiring a lease for an entry that does not exist is
    /// [`TokenFoldError::InvalidInput`] — a lease cannot conjure content, it can only protect
    /// content that is really there.
    ///
    /// Re-acquiring for the same holder and hash is idempotent and extends the existing promise
    /// to the later of the two expiry times, so a retrying holder never shortens its own window.
    pub fn acquire_lease(
        &self,
        hash: &str,
        namespace: &str,
        holder: &str,
        retain_for_seconds: u64,
    ) -> Result<Lease, TokenFoldError> {
        screen_storage_bytes(holder.as_bytes())?;
        if !is_safe_path_component(hash) || !is_safe_path_component(namespace) {
            return Err(TokenFoldError::InvalidInput(format!(
                "invalid retrieval lease target: hash {hash:?} namespace {namespace:?}"
            )));
        }
        if holder.is_empty() {
            return Err(TokenFoldError::InvalidInput(
                "retrieval lease holder must not be empty".into(),
            ));
        }
        let lease = || Lease {
            holder: holder.to_string(),
            retain_until_unix: now_unix().saturating_add(retain_for_seconds),
        };

        match self {
            RetrievalStore::Memory(map) => {
                let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
                let entry = guard
                    .get_mut(&(namespace.to_string(), hash.to_string()))
                    .filter(|entry| entry.meta.expired_removed_at.is_none())
                    .ok_or_else(|| missing_lease_target(hash, namespace))?;
                merge_lease(&mut entry.meta, lease());
                Ok(entry
                    .meta
                    .leases
                    .iter()
                    .find(|held| held.holder == holder)
                    .cloned()
                    .expect("merge_lease always leaves this holder's lease present"))
            }
            RetrievalStore::Filesystem { root } => {
                let _lock = lock_store(root)?;
                if !exact_namespace_entry(root, namespace)? {
                    return Err(missing_lease_target(hash, namespace));
                }
                let meta_path = root.join(namespace).join(format!("{hash}.meta.json"));
                let Some(mut meta) = read_lease_metadata(&meta_path)? else {
                    return Err(missing_lease_target(hash, namespace));
                };
                if meta.expired_removed_at.is_some()
                    || !std::fs::symlink_metadata(root.join(namespace).join(format!("{hash}.bin")))
                        .is_ok_and(|metadata| metadata.is_file())
                {
                    return Err(missing_lease_target(hash, namespace));
                }
                let effective = merge_lease(&mut meta, lease());
                write_metadata_atomically(&meta_path, &meta)?;
                Ok(effective)
            }
        }
    }

    /// Releases `holder`'s lease on `hash`, independently of whether the promise has expired.
    ///
    /// Releasing early is the normal way to give an entry back: the holder no longer needs the
    /// original, so it becomes subject to its own TTL and to GC again immediately. Returns
    /// `true` if a lease was actually removed, `false` if that holder held none — releasing is
    /// idempotent from the caller's point of view either way.
    pub fn release_lease(
        &self,
        hash: &str,
        namespace: &str,
        holder: &str,
    ) -> Result<bool, TokenFoldError> {
        if !is_safe_path_component(hash) || !is_safe_path_component(namespace) {
            return Ok(false);
        }

        match self {
            RetrievalStore::Memory(map) => {
                let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = guard.get_mut(&(namespace.to_string(), hash.to_string())) else {
                    return Ok(false);
                };
                let before = entry.meta.leases.len();
                entry.meta.leases.retain(|lease| lease.holder != holder);
                Ok(entry.meta.leases.len() != before)
            }
            RetrievalStore::Filesystem { root } => {
                let _lock = lock_store(root)?;
                if !exact_namespace_entry(root, namespace)? {
                    return Ok(false);
                }
                let meta_path = root.join(namespace).join(format!("{hash}.meta.json"));
                let Some(mut meta) = read_lease_metadata(&meta_path)? else {
                    return Ok(false);
                };
                let before = meta.leases.len();
                meta.leases.retain(|lease| lease.holder != holder);
                if meta.leases.len() == before {
                    return Ok(false);
                }
                write_metadata_atomically(&meta_path, &meta)?;
                Ok(true)
            }
        }
    }

    /// [`RetrievalStore::retrieve`] under an explicit authorization and restored-context budget.
    ///
    /// This is the host-facing retrieval path, and it adds two refusals the plain `retrieve` does
    /// not have:
    ///
    /// * `authorized_namespaces` — when it is non-empty, only those namespaces may be read. An
    ///   unauthorized request returns [`RetrievalOutcome::Unauthorized`] without revealing
    ///   whether the hash exists, so a host cannot probe another namespace's contents.
    /// * `max_restore_bytes` — a bound on how much one retrieval may restore. Exceeding it returns
    ///   [`RetrievalOutcome::OverBudget`]; the entry is never truncated, because a partial JSON
    ///   row presented as the original is worse than no answer at all.
    ///
    /// An empty `authorized_namespaces` means unrestricted, preserving the pre-EP-05 behavior for
    /// every existing caller.
    pub fn retrieve_authorized(
        &self,
        hash: &str,
        namespace: &str,
        authorized_namespaces: &[String],
        max_restore_bytes: Option<usize>,
    ) -> RetrievalOutcome {
        self.retrieve_with_metadata_authorized(
            hash,
            namespace,
            authorized_namespaces,
            max_restore_bytes,
        )
        .map(|entry| entry.bytes)
    }

    /// Like `retrieve_authorized`, including known producer metadata on success only.
    pub fn retrieve_with_metadata_authorized(
        &self,
        hash: &str,
        namespace: &str,
        authorized_namespaces: &[String],
        max_restore_bytes: Option<usize>,
    ) -> RetrievalOutcome<RetrievedOriginal> {
        if !authorized_namespaces.is_empty()
            && !authorized_namespaces
                .iter()
                .any(|allowed| allowed == namespace)
        {
            // Checked before the lookup on purpose: refusing first means an unauthorized caller
            // cannot distinguish "exists" from "does not exist" from the returned variant.
            return RetrievalOutcome::Unauthorized;
        }
        self.retrieve_original(
            hash,
            namespace,
            max_restore_bytes,
            !authorized_namespaces.is_empty(),
        )
    }

    /// Deletes entries whose `ttl_seconds` has elapsed *and* that no unexpired lease still promises
    /// (entries stored with `ttl_seconds: None` never expire), then — if `max_store_bytes` is given
    /// and total remaining stored bytes still exceed it — evicts the oldest-`stored_at` entries first
    /// until under the cap.
    ///
    /// A leased entry survives both phases: a lease is a promise that outlives the process which
    /// made it, so a second process running GC cannot take away a reference an active session is
    /// still relying on. Legacy (unversioned) entries survive the eviction phase but not the
    /// expiry phase, because they cannot be shown to be unleased.
    /// Expiry leaves a short-lived metadata-only record; eviction does not.
    pub fn gc(&self, max_store_bytes: Option<u64>) -> Result<GcOutcome, TokenFoldError> {
        self.gc_inner(max_store_bytes, false, || false)
            .map(Option::unwrap_or_default)
    }

    /// Run background GC only if the store is idle. A started sweep checks cancellation
    /// between entries; shutdown does not have to wait for another process's lock.
    pub fn try_gc(
        &self,
        max_store_bytes: Option<u64>,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<GcOutcome>, TokenFoldError> {
        self.gc_inner(max_store_bytes, true, cancelled)
    }

    fn gc_inner(
        &self,
        max_store_bytes: Option<u64>,
        skip_busy: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<GcOutcome>, TokenFoldError> {
        if cancelled() {
            return Ok(None);
        }
        match self {
            RetrievalStore::Memory(map) => {
                let mut guard = if skip_busy {
                    match map.try_lock() {
                        Ok(lock) => lock,
                        Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
                        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
                    }
                } else {
                    map.lock().unwrap_or_else(|e| e.into_inner())
                };
                let now = now_unix();
                let mut outcome = GcOutcome::default();

                guard.retain(|_, entry| {
                    if cancelled() {
                        return true;
                    }
                    if let Some(removed_at) = entry.meta.expired_removed_at {
                        return expiry_record_is_live(removed_at, now);
                    }
                    if is_expired(&entry.meta) {
                        if entry.meta.is_leased(now) {
                            outcome.retained_protected += 1;
                        } else {
                            entry.meta = EntryMeta::expiry_record(now_unix());
                            entry.bytes = Vec::new();
                            outcome.expired_removed += 1;
                        }
                    }
                    true
                });

                if let Some(cap) = max_store_bytes
                    && !cancelled()
                {
                    let mut total: u64 = guard.values().map(|e| e.meta.bytes as u64).sum();
                    if total > cap {
                        let mut remaining: Vec<_> = guard
                            .iter()
                            .filter(|(_, entry)| entry.meta.expired_removed_at.is_none())
                            .map(|(key, e)| {
                                (key.clone(), e.meta.stored_at_unix, e.meta.bytes as u64)
                            })
                            .collect();
                        remaining.sort_by_key(|(_, stored_at, _)| *stored_at);
                        for (key, _, bytes) in remaining {
                            if total <= cap || cancelled() {
                                break;
                            }
                            // Skip protected entries without giving up: an older protected entry
                            // must not stop a younger evictable one from being reclaimed.
                            let Some(entry) = guard.get(&key) else {
                                continue;
                            };
                            if !is_evictable(&entry.meta, now) {
                                outcome.eviction_skipped_protected += 1;
                                continue;
                            }
                            guard.remove(&key);
                            total = total.saturating_sub(bytes);
                            outcome.evicted_removed += 1;
                        }
                    }
                }
                Ok(Some(outcome))
            }
            RetrievalStore::Filesystem { root } => {
                let mut outcome = GcOutcome::default();
                if !root.is_dir() {
                    return Ok(Some(outcome));
                }
                let _lock = if skip_busy {
                    let lock = open_store_lock(root)?;
                    match lock.try_lock() {
                        Ok(()) => lock,
                        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
                    }
                } else {
                    lock_store(root)?
                };
                let now = now_unix();

                let mut live: Vec<(PathBuf, PathBuf, EntryMeta)> = Vec::new();
                for ns_entry in std::fs::read_dir(root)? {
                    if cancelled() {
                        return Ok(Some(outcome));
                    }
                    let ns_entry = ns_entry?;
                    if !ns_entry.file_type()?.is_dir() {
                        continue;
                    }
                    let ns_dir = ns_entry.path();
                    let mut aged_records = Vec::new();
                    for file_entry in std::fs::read_dir(&ns_dir)? {
                        if cancelled() {
                            return Ok(Some(outcome));
                        }
                        let file_entry = file_entry?;
                        let meta_path = file_entry.path();
                        let Some(name) = meta_path.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        if file_entry.file_type()?.is_file()
                            && is_collectable_sidecar(&ns_dir, name, now)
                        {
                            remove_file_if_present(&meta_path)?;
                            continue;
                        }
                        let Some(hash) = name.strip_suffix(".meta.json") else {
                            continue;
                        };
                        let Ok(meta_bytes) = std::fs::read(&meta_path) else {
                            continue;
                        };
                        let Ok(meta) = serde_json::from_slice::<EntryMeta>(&meta_bytes) else {
                            continue;
                        };
                        let data_path = ns_dir.join(format!("{hash}.bin"));
                        if let Some(removed_at) = meta.expired_removed_at {
                            // A process stopped during publication can leave a new blob
                            // next to the old record without ever publishing its metadata.
                            remove_file_if_present(&data_path)?;
                            if !expiry_record_is_live(removed_at, now) {
                                aged_records.push(meta_path);
                            }
                            continue;
                        }
                        if is_expired(&meta) {
                            // Expired but still promised: keep the bytes so the holder's reference
                            // survives, and say so in the outcome rather than deleting silently.
                            if !is_removable(&meta, now) {
                                outcome.retained_protected += 1;
                                live.push((meta_path, data_path, meta));
                                continue;
                            }
                            // If stopped between these calls, the old expired metadata
                            // still reports expiry and the next GC can finish the job.
                            remove_file_if_present(&data_path)?;
                            write_metadata_atomically(
                                &meta_path,
                                &EntryMeta::expiry_record(now_unix()),
                            )?;
                            outcome.expired_removed += 1;
                            continue;
                        }
                        live.push((meta_path, data_path, meta));
                    }
                    for aged in aged_records {
                        if cancelled() {
                            return Ok(Some(outcome));
                        }
                        remove_file_if_present(&aged)?;
                    }
                }

                if let Some(cap) = max_store_bytes
                    && !cancelled()
                {
                    let mut total: u64 = live.iter().map(|(_, _, m)| m.bytes as u64).sum();
                    if total > cap {
                        live.sort_by_key(|(_, _, m)| m.stored_at_unix);
                        for (meta_path, data_path, meta) in live {
                            if total <= cap || cancelled() {
                                break;
                            }
                            // Same rule as the memory backend: a protected entry is skipped, and
                            // the sweep continues to the next candidate rather than stopping.
                            if !is_evictable(&meta, now) {
                                outcome.eviction_skipped_protected += 1;
                                continue;
                            }
                            remove_file_if_present(&data_path)?;
                            remove_file_if_present(&meta_path)?;
                            total = total.saturating_sub(meta.bytes as u64);
                            outcome.evicted_removed += 1;
                        }
                    }
                }
                Ok(Some(outcome))
            }
        }
    }
}

/// Enumerates metadata for admission. Unreadable or corrupt metadata fails closed:
/// skipping it would undercount occupied space and admit against an invented quota.
fn stored_payload_bytes(metadata: &[(PathBuf, EntryMeta)]) -> u64 {
    metadata
        .iter()
        .filter(|(_, meta)| meta.expired_removed_at.is_none())
        .fold(0_u64, |total, (_, meta)| {
            total.saturating_add(meta.bytes as u64)
        })
}

fn read_all_metadata(
    root: &Path,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<(PathBuf, EntryMeta)>>, TokenFoldError> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return Ok(Some(out));
    }
    for ns_entry in std::fs::read_dir(root)? {
        if expired() {
            return Ok(None);
        }
        let ns_entry = ns_entry?;
        if !ns_entry.file_type()?.is_dir() {
            continue;
        }
        let ns_dir = ns_entry.path();
        for file_entry in std::fs::read_dir(&ns_dir)? {
            if expired() {
                return Ok(None);
            }
            let file_entry = file_entry?;
            let meta_path = file_entry.path();
            let Some(name) = meta_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.strip_suffix(".meta.json").is_none() {
                continue;
            }
            let raw = std::fs::read(&meta_path)?;
            let meta = serde_json::from_slice::<EntryMeta>(&raw).map_err(|e| {
                TokenFoldError::InternalError(format!("invalid admission metadata: {e}"))
            })?;
            out.push((meta_path, meta));
        }
    }
    Ok(Some(out))
}

fn screen_storage_bytes(bytes: &[u8]) -> Result<(), TokenFoldError> {
    if redaction::contains_storage_secret(bytes) {
        return Err(TokenFoldError::SafetyViolation(
            "refusing to persist bytes that match a secret-redaction pattern".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_store_input(bytes: &[u8], namespace: &str) -> Result<(), TokenFoldError> {
    screen_storage_bytes(bytes)?;
    screen_storage_bytes(namespace.as_bytes())?;
    if !is_safe_path_component(namespace) {
        return Err(TokenFoldError::InvalidInput(format!(
            "invalid retrieval namespace: {namespace:?}"
        )));
    }
    Ok(())
}

fn lock_store(root: &Path) -> Result<File, TokenFoldError> {
    let file = open_store_lock(root)?;
    file.lock()?;
    Ok(file)
}

fn open_store_lock(root: &Path) -> Result<File, TokenFoldError> {
    std::fs::create_dir_all(root)?;
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(STORE_LOCK))?)
}

fn probe_metadata(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_sidecar(path: &Path, label: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("entry");
    path.with_file_name(format!(".{name}.{}.{}.{label}", std::process::id(), id))
}

fn stage_file(path: &Path, bytes: &[u8]) -> Result<PathBuf, TokenFoldError> {
    let temp = unique_sidecar(path, "tmp");
    write_stage(&temp, bytes, OpenOptions::new())?;
    Ok(temp)
}

fn write_stage(path: &Path, bytes: &[u8], mut options: OpenOptions) -> Result<(), TokenFoldError> {
    let mut file = options.write(true).create_new(true).open(path)?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        std::fs::remove_file(path).ok();
        return Err(error.into());
    }
    Ok(())
}

fn publish_file(temp: &Path, destination: &Path) -> Result<(), TokenFoldError> {
    // Replace in one operation so an interrupted write cannot hide the authoritative metadata.
    if let Err(error) = std::fs::rename(temp, destination) {
        std::fs::remove_file(temp).ok();
        return Err(error.into());
    }
    Ok(())
}

// Called only while holding the backend's publication lock: admission and the write are
// one critical section, including across separate filesystem-store processes.
fn check_admission(
    prepared: &[(Vec<u8>, EntryMeta, RetrievalMarker)],
    cap: Option<u64>,
    existing: u64,
    present: impl Fn(&RetrievalMarker) -> bool,
) -> Result<(), TokenFoldError> {
    let Some(cap) = cap else {
        return Ok(());
    };
    let mut seen = std::collections::HashSet::new();
    let increment = prepared.iter().fold(0u64, |total, (_, meta, marker)| {
        if seen.insert((&marker.namespace, &marker.hash)) && !present(marker) {
            total.saturating_add(meta.bytes as u64)
        } else {
            total
        }
    });
    let requested = existing.saturating_add(increment);
    if requested > cap {
        return Err(TokenFoldError::QuotaExceeded {
            limit_bytes: cap,
            requested_bytes: requested,
        });
    }
    Ok(())
}

// A repeated publication cannot erase another session's promise or provenance.
fn merge_metadata(meta: &mut EntryMeta, existing: &EntryMeta) {
    if existing.expired_removed_at.is_some() {
        return;
    }
    meta.version = meta.version.min(existing.version);
    meta.leases = existing.leases.clone();
    meta.ttl_seconds = match (meta.ttl_seconds, existing.ttl_seconds) {
        (Some(new), Some(old)) => Some(
            new.max(
                existing
                    .stored_at_unix
                    .saturating_add(old)
                    .saturating_sub(meta.stored_at_unix),
            ),
        ),
        _ => None,
    };
    let mut strategies = existing.strategies.clone();
    for strategy in std::mem::take(&mut meta.strategies) {
        if !strategies.contains(&strategy) {
            strategies.push(strategy);
        }
    }
    meta.strategies = strategies;
}

type PreviousEntry = (Option<Vec<u8>>, bool);

fn write_filesystem_batch(
    root: &Path,
    prepared: &[(Vec<u8>, EntryMeta, RetrievalMarker)],
    published: &mut [Option<PreviousEntry>],
) -> Result<(), TokenFoldError> {
    // Independent originals in the same namespace share one directory check under the store lock.
    let shared_dir = if let Some((_, _, first)) = prepared.first()
        && prepared
            .iter()
            .all(|(_, _, marker)| marker.namespace == first.namespace)
    {
        Some(prepare_directory(
            root,
            &first.namespace,
            prepared
                .iter()
                .any(|(_, meta, _)| !meta.strategies.is_empty()),
        )?)
    } else {
        None
    };
    let write = |entries: &[(Vec<u8>, EntryMeta, RetrievalMarker)],
                 states: &mut [Option<PreviousEntry>]| {
        for ((bytes, meta, marker), state) in entries.iter().zip(states) {
            let local;
            let dir = if let Some(dir) = &shared_dir {
                dir
            } else {
                local = prepare_directory(root, &marker.namespace, !meta.strategies.is_empty())?;
                &local
            };
            *state = store_filesystem_entry(dir, bytes, meta, marker)?;
        }
        Ok::<_, TokenFoldError>(())
    };
    // Overlap durable syncs under the same store lock. Aliased keys must merge in input order.
    let mut seen = std::collections::HashSet::new();
    if prepared.len() < 64
        || shared_dir.is_none()
        || !prepared
            .iter()
            .all(|(_, _, marker)| seen.insert(&marker.hash))
    {
        return write(prepared, published);
    }
    let size = prepared.len().div_ceil(8);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        let mut result = Ok(());
        for (entries, states) in prepared.chunks(size).zip(published.chunks_mut(size)) {
            match std::thread::Builder::new().spawn_scoped(scope, move || write(entries, states)) {
                Ok(worker) => workers.push(worker),
                Err(error) => {
                    result = Err(error.into());
                    break;
                }
            }
        }
        for worker in workers {
            result = result.and(worker.join().unwrap_or_else(|_| {
                Err(TokenFoldError::InternalError(
                    "retrieval writer panicked".into(),
                ))
            }));
        }
        result
    })
}

fn prepare_directory(root: &Path, namespace: &str, exact: bool) -> Result<PathBuf, TokenFoldError> {
    let dir = root.join(namespace);
    std::fs::create_dir_all(&dir)?;
    if exact && !has_exact_namespace_entry(root, namespace) {
        return Err(TokenFoldError::ConfigError(
            "retrieval namespace does not match its on-disk spelling".into(),
        ));
    }
    Ok(dir)
}

fn matches_bytes(
    file: &mut File,
    expected: &[u8],
    buffer: &mut [u8; 4096],
    mut expired: impl FnMut() -> bool,
) -> Option<bool> {
    for chunk in expected.chunks(buffer.len()) {
        if expired() {
            return None;
        }
        let actual = &mut buffer[..chunk.len()];
        if file.read_exact(actual).is_err() || actual != chunk {
            return Some(false);
        }
    }
    Some(file.read(&mut buffer[..1]).ok()? == 0)
}

// Only reuse a prior publication after comparing all bytes. Links must be detached by rename.
fn unchanged_file(path: &Path, expected: &[u8]) -> bool {
    #[cfg(not(any(unix, all(windows, feature = "proxy-config"))))]
    {
        let _ = (path, expected);
        false
    }
    #[cfg(any(unix, all(windows, feature = "proxy-config")))]
    {
        if !std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_file() && m.len() == expected.len() as u64)
        {
            return false;
        }
        let Ok(mut file) = File::open(path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !file.metadata().is_ok_and(|m| m.is_file() && m.nlink() == 1) {
                return false;
            }
        }
        #[cfg(windows)]
        if crate::private_file::verify_single_file(&file).is_err() {
            return false;
        }
        matches_bytes(&mut file, expected, &mut [0; 4096], || false) == Some(true)
    }
}

fn store_filesystem_entry(
    dir: &Path,
    bytes: &[u8],
    meta: &EntryMeta,
    marker: &RetrievalMarker,
) -> Result<Option<PreviousEntry>, TokenFoldError> {
    let data_path = dir.join(format!("{}.bin", marker.hash));
    let meta_path = dir.join(format!("{}.meta.json", marker.hash));
    let previous = match std::fs::read(&meta_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let had_data = data_path.is_file() && previous.is_some();
    let mut meta = meta.clone();
    if let Some(previous) = previous.as_deref().filter(|_| had_data) {
        let existing: EntryMeta = serde_json::from_slice(previous).map_err(|e| {
            TokenFoldError::InternalError(format!("invalid retrieval metadata: {e}"))
        })?;
        merge_metadata(&mut meta, &existing);
    }
    let meta_json = serde_json::to_vec_pretty(&meta).map_err(|e| {
        TokenFoldError::InternalError(format!("failed to encode retrieval metadata: {e}"))
    })?;
    if had_data && unchanged_file(&data_path, bytes) {
        if previous.as_deref() == Some(&meta_json) && unchanged_file(&meta_path, &meta_json) {
            return Ok(None);
        }
        let temp = stage_file(&meta_path, &meta_json)?;
        publish_file(&temp, &meta_path)?;
        return Ok(Some((previous, true)));
    }
    let data_temp = stage_file(&data_path, bytes)?;
    let meta_temp = match stage_file(&meta_path, &meta_json) {
        Ok(path) => path,
        Err(error) => {
            std::fs::remove_file(data_temp).ok();
            return Err(error);
        }
    };
    if let Err(error) = publish_file(&data_temp, &data_path) {
        std::fs::remove_file(meta_temp).ok();
        return Err(error);
    }
    if let Err(error) = publish_file(&meta_temp, &meta_path) {
        if !had_data {
            std::fs::remove_file(data_path).ok();
        }
        return Err(error);
    }
    Ok(Some((previous, had_data)))
}

fn has_exact_namespace_entry(root: &Path, namespace: &str) -> bool {
    exact_namespace_entry(root, namespace).unwrap_or(false)
}

fn exact_namespace_entry(root: &Path, namespace: &str) -> std::io::Result<bool> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name() == namespace {
            return Ok(entry.file_type()?.is_dir());
        }
    }
    Ok(false)
}

fn expiry_record_is_live(removed_at: u64, now: u64) -> bool {
    now.saturating_sub(removed_at) < EXPIRY_RECORD_TTL_SECONDS
}

fn expiry_record_outcome<T>(removed_at: u64, now: u64) -> RetrievalOutcome<T> {
    if expiry_record_is_live(removed_at, now) {
        RetrievalOutcome::Expired
    } else {
        RetrievalOutcome::Missing
    }
}

fn remove_file_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn is_collectable_sidecar(namespace: &Path, name: &str, now: u64) -> bool {
    let Some((body, kind)) = name
        .strip_prefix('.')
        .and_then(|name| name.rsplit_once('.'))
    else {
        return false;
    };
    let Some((body, sequence)) = body.rsplit_once('.') else {
        return false;
    };
    let Some((file, pid)) = body.rsplit_once('.') else {
        return false;
    };
    let Some(hash) = file
        .strip_suffix(".bin")
        .or_else(|| file.strip_suffix(".meta.json"))
    else {
        return false;
    };
    if hash.len() != 64
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        || pid.parse::<u32>().is_err()
        || sequence.parse::<u64>().is_err()
    {
        return false;
    }
    match kind {
        // Under the store lock, no other process can still be publishing this staging file.
        "tmp" => true,
        // Older publishers made backups. Without authoritative expiry, leave them alone:
        // a backup can be the only remaining copy of a live, interrupted entry.
        "bak" => std::fs::read(namespace.join(format!("{hash}.meta.json")))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<EntryMeta>(&bytes).ok())
            .is_some_and(|meta| meta.expired_removed_at.is_some() || is_removable(&meta, now)),
        _ => false,
    }
}

/// True when this entry's own TTL has elapsed.
///
/// Deliberately ignores leases: an expired-but-leased entry is still *retained* (see
/// [`is_removable`]), it just is no longer fresh. Callers decide between "expired" and
/// "retained because promised" explicitly rather than conflating the two here.
fn is_expired(meta: &EntryMeta) -> bool {
    match meta.ttl_seconds {
        None => false,
        Some(ttl) => now_unix().saturating_sub(meta.stored_at_unix) >= ttl,
    }
}

/// True when GC is allowed to delete this entry.
///
/// An entry is protected from expiry-driven deletion when an unexpired lease still promises it:
/// the lease is a floor under the TTL, not an alternative to it. The entry is served as
/// `Found` to a reader — it is genuinely past its TTL — but it is not thrown away.
fn is_removable(meta: &EntryMeta, now: u64) -> bool {
    is_expired(meta) && !meta.is_leased(now)
}

/// True when size-pressure eviction may delete this entry.
///
/// Protection is broader than for expiry: a leased entry is protected, and so is a legacy
/// (unversioned) entry, because a legacy entry predates the lease field and cannot be shown to be
/// unleased. Deleting one would break a reference this build has no record of.
fn is_evictable(meta: &EntryMeta, now: u64) -> bool {
    !meta.is_leased(now) && !meta.is_legacy() && (meta.ttl_seconds.is_none() || is_expired(meta))
}

/// Adds `lease` to `meta`, keeping the longer promise if the holder already has one, and returns
/// the lease that is actually in force afterwards.
///
/// Idempotent per (holder, hash): a retried acquire must never *shorten* a window the holder
/// already holds, because doing so would silently expire a reference the caller still believes is
/// safe. The returned value is therefore the effective promise, which may be longer than the one
/// requested — never shorter.
fn merge_lease(meta: &mut EntryMeta, lease: Lease) -> Lease {
    if let Some(existing) = meta
        .leases
        .iter_mut()
        .find(|held| held.holder == lease.holder)
    {
        existing.retain_until_unix = existing.retain_until_unix.max(lease.retain_until_unix);
        return existing.clone();
    }
    meta.leases.push(lease.clone());
    lease
}

fn missing_lease_target(hash: &str, namespace: &str) -> TokenFoldError {
    TokenFoldError::InvalidInput(format!(
        "cannot lease hash {hash} in namespace {namespace:?}: no such stored entry"
    ))
}

fn read_lease_metadata(path: &Path) -> Result<Option<EntryMeta>, TokenFoldError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) if !metadata.is_file() => {
            return Err(TokenFoldError::ConfigError(
                "retrieval lease metadata must be a regular file".into(),
            ));
        }
        Ok(_) => {}
    }
    let raw = std::fs::read(path)?;
    serde_json::from_slice(&raw).map(Some).map_err(|_| {
        TokenFoldError::InternalError("could not decode retrieval lease metadata".into())
    })
}

/// Rewrites a `*.meta.json` in place using the same stage-and-publish path as a store, so a lease
/// update is never observable as a half-written file by a concurrent reader or GC.
fn write_metadata_atomically(meta_path: &Path, meta: &EntryMeta) -> Result<(), TokenFoldError> {
    let json = serde_json::to_vec_pretty(meta)
        .map_err(|e| TokenFoldError::InternalError(format!("failed to encode metadata: {e}")))?;
    let temp = stage_file(meta_path, &json)?;
    if let Err(error) = publish_file(&temp, meta_path) {
        std::fs::remove_file(&temp).ok();
        return Err(error);
    }
    Ok(())
}

/// Rejects values that would let a namespace or hash escape the store root via path
/// traversal (`..`, embedded separators) when used as a directory/file name component.
pub(crate) fn is_safe_path_component(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('/')
        && !value.contains('\\')
        && value != "."
        && value != ".."
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn hex_sha256(bytes: &[u8]) -> String {
    hex_digest(Sha256::digest(bytes))
}

#[doc(hidden)]
pub fn hex_sha256_checked(bytes: &[u8], mut expired: impl FnMut() -> bool) -> Option<String> {
    let mut digest = Sha256::new();
    for chunk in bytes.chunks(4096) {
        if expired() {
            return None;
        }
        digest.update(chunk);
    }
    (!expired()).then(|| hex_digest(digest.finalize()))
}

fn hex_digest(digest: impl IntoIterator<Item = u8>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    hex
}

/// `retrieve` under the shared [`crate::paths::data_dir`] root.
pub fn default_store_path() -> PathBuf {
    crate::paths::data_dir().join("retrieve")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_probe_checks_exact_bytes_namespace_expiry_and_leases() {
        let root = temp_root("original_probe");
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            let original = b"row with exact trailing space ";
            let marker = store.store(original, "sdk", Some(0)).unwrap();
            let probe = |namespace, bytes| store.contains_live_original(namespace, bytes, || false);
            assert_eq!(probe("sdk", original), Some(false));
            store
                .acquire_lease(&marker.hash, "sdk", "test", 60)
                .unwrap();
            assert_eq!(probe("sdk", original), Some(true));
            assert_eq!(probe("other", original), Some(false));
            assert_eq!(probe("SDK", original), Some(false));
            assert_eq!(probe("sdk", b"row with exact trailing space"), Some(false));
            assert_eq!(store.contains_live_original("sdk", original, || true), None);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filesystem_original_probe_handles_contention_and_never_creates_a_lock() {
        let root = temp_root("original_probe_readonly");
        let store = RetrievalStore::filesystem(&root);
        let bytes = b"recover this exact original";
        let probe = || store.contains_live_original("sdk", bytes, || false);
        assert_eq!(probe(), Some(false));
        assert!(!root.exists());

        let marker = store.store(bytes, "sdk", None).unwrap();
        let lock = lock_store(&root).unwrap();
        assert_eq!(probe(), None);
        drop(lock);
        assert_eq!(probe(), Some(true));

        let legacy = root.join("sdk").join(format!("{}.meta.json", marker.hash));
        std::fs::write(
            &legacy,
            serde_json::json!({
                "stored_at_unix": now_unix(), "ttl_seconds": null, "bytes": bytes.len()
            })
            .to_string(),
        )
        .unwrap();
        let lock = root.join(STORE_LOCK);
        std::fs::remove_file(&lock).unwrap();
        assert_eq!(probe(), Some(true));
        assert!(!lock.exists());

        std::fs::write(legacy, b"bad metadata").unwrap();
        assert_eq!(probe(), None);
        assert!(!lock.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn json_marker(hash: &str, namespace: &str) -> serde_json::Value {
        serde_json::json!({"$tf_ref":{"hash":hash,"alg":"sha256","namespace":namespace}})
    }

    #[test]
    fn read_only_batch_requires_live_bytes_and_matching_quota_without_creating_a_lock() {
        let root = temp_root("confirmed_published_batch");
        let store = RetrievalStore::filesystem(&root);
        let original = b"original payload";
        let hash = hex_sha256(original);
        let check = |namespace, cap| {
            store.confirms_published_batch_until(
                namespace,
                [(hash.as_str(), original.as_slice())],
                cap,
                || false,
            )
        };
        assert_eq!(check("own", None), None);
        assert!(!root.exists());
        store.store(original, "own", Some(3600)).unwrap();
        assert_eq!(check("own", Some(original.len() as u64)), Some(true));
        assert_eq!(check("own", Some(original.len() as u64 - 1)), Some(false));
        assert_eq!(check("OWN", None), Some(false));
        store.store(original, "expired", Some(0)).unwrap();
        assert_eq!(check("expired", None), Some(false));
        let lock = lock_store(&root).unwrap();
        assert_eq!(check("own", None), None);
        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inline_marker_scan_handles_escaped_keys_without_treating_text_as_a_reference() {
        for bytes in [
            br#"{ "\u0024\u0074\u0066\u005f\u0072\u0065\u0066" : null }"#.as_slice(),
            b"tail\n[tokenfold:retrieve hash=preview]",
        ] {
            assert_eq!(contains_inline_marker_checked(bytes, || false), Some(true));
        }
        assert_eq!(
            contains_inline_marker_checked(br#"{"log":"\"$tf_ref\": literal"}"#, || false),
            Some(false)
        );
        let input = format!("[\"{}\", {{\"$tf_ref\":null}}]", "x".repeat(20_000));
        let mut polls = 0;
        assert_eq!(
            contains_inline_marker_checked(input.as_bytes(), || {
                polls += 1;
                polls >= 3
            }),
            None
        );
    }

    #[test]
    fn resolver_restores_every_row_in_a_real_reversible_payload() {
        let root = temp_root("resolve_reversible_payload");
        let original = serde_json::to_vec(&serde_json::json!({"rows":(0..24).map(|i|
            serde_json::json!({"id":u64::MAX-i,"detail":"recover this row exactly ".repeat(22)})
        ).collect::<Vec<_>>()}))
        .unwrap();
        let policy = crate::CompressionPolicy::builder()
            .fidelity(crate::Fidelity::Reversible)
            .representation(crate::Representation::Json)
            .pruning(crate::PruningPolicy {
                keep_ratio: Some(0.4),
                preserve_paths: Vec::new(),
                retrieval_store: Some(root.clone()),
                retrieval_namespace: None,
            })
            .build()
            .unwrap();
        let compressed = crate::compress(
            crate::CompressionInput {
                format: crate::InputFormat::Json,
                bytes: original.clone(),
            },
            &policy,
        )
        .unwrap();
        let expected_count = compressed.report.pruning.unwrap().evidence_refs;
        assert!(expected_count > 1);
        let store = RetrievalStore::filesystem(&root);
        let result =
            resolve_markers(&compressed.bytes, Some(&store), "default", &[], None).unwrap();
        let RetrievalOutcome::Found(result) = result else {
            panic!("{result:?}")
        };
        assert_eq!(result.bytes, original);
        assert_eq!(result.kind, Some(MarkerKind::Json));
        assert_eq!(result.marker_count, expected_count);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolver_restores_exact_alpha1_wrap_capture_and_standalone_reference() {
        let store = RetrievalStore::memory();
        let original = b"head\n\xFFomitted content\ntail\n";
        let entry = store.store(original, "legacy", Some(3600)).unwrap();
        let marker = format!(
            "[tokenfold:retrieve hash={} alg=sha256 namespace=legacy bytes={} ttl=3600]",
            entry.hash,
            original.len(),
        );
        let capture = format!("head\n[16 lines omitted]\ntail\n{marker}\n");
        for input in [capture.as_bytes(), marker.as_bytes()] {
            let result =
                resolve_markers(input, Some(&store), "legacy", &["legacy".into()], None).unwrap();
            assert_eq!(
                result,
                RetrievalOutcome::Found(ResolvedMarkers {
                    bytes: original.to_vec(),
                    marker_count: 1,
                    kind: Some(MarkerKind::LegacyText),
                })
            );
        }
        let wrong_size = marker.replace(&format!("bytes={}", original.len()), "bytes=1");
        assert!(resolve_markers(wrong_size.as_bytes(), Some(&store), "legacy", &[], None).is_err());
        let partial_capture = format!(
            "not a wrap capture\n[tokenfold:retrieve hash={} bytes={}]",
            entry.hash,
            original.len(),
        );
        assert!(
            resolve_markers(
                partial_capture.as_bytes(),
                Some(&store),
                "legacy",
                &[],
                None
            )
            .is_err()
        );
        let spaced = store
            .store(original, "team alpha bytes=draft", Some(3600))
            .unwrap();
        let spaced_marker = format!(
            "head\ntail\n[tokenfold:retrieve hash={} alg=sha256 namespace=team alpha bytes=draft bytes={} ttl=3600]\n",
            spaced.hash,
            original.len(),
        );
        let resolved = resolve_markers(
            spaced_marker.as_bytes(),
            Some(&store),
            "legacy",
            &["team alpha bytes=draft".into()],
            None,
        )
        .unwrap();
        assert_eq!(
            resolved,
            RetrievalOutcome::Found(ResolvedMarkers {
                bytes: original.to_vec(),
                marker_count: 1,
                kind: Some(MarkerKind::LegacyText),
            })
        );
        for plain in [
            format!("look at {marker}"),
            format!("{marker}\nfollowed by prose"),
        ] {
            let result =
                resolve_markers(plain.as_bytes(), Some(&store), "legacy", &[], None).unwrap();
            assert_eq!(
                result,
                RetrievalOutcome::Found(ResolvedMarkers {
                    bytes: plain.into_bytes(),
                    marker_count: 0,
                    kind: None,
                })
            );
        }
        let result =
            resolve_markers(entry.hash.as_bytes(), Some(&store), "legacy", &[], None).unwrap();
        assert_eq!(
            result,
            RetrievalOutcome::Found(ResolvedMarkers {
                bytes: original.to_vec(),
                marker_count: 1,
                kind: Some(MarkerKind::Hash),
            })
        );
    }

    #[test]
    fn restores_the_real_alpha1_wrap_capture_from_its_legacy_filesystem_entry() {
        const CAPTURE: &[u8] = include_bytes!("../tests/fixtures/alpha1-wrap/capture.bin");
        const ORIGINAL: &[u8] = include_bytes!("../tests/fixtures/alpha1-wrap/original.bin");
        const ENTRY: &[u8] = include_bytes!("../tests/fixtures/alpha1-wrap/entry.json");
        const NAMESPACE: &str = "team alpha bytes=draft";
        let marker = CAPTURE
            .trim_ascii_end()
            .rsplit(|&b| b == b'\n')
            .next()
            .unwrap();
        let hash = hex_sha256(ORIGINAL);
        let root = temp_root("genuine_alpha1_wrap");
        let entry_dir = root.join(NAMESPACE);
        std::fs::create_dir_all(&entry_dir).unwrap();
        let original_path = entry_dir.join(format!("{hash}.bin"));
        let metadata_path = entry_dir.join(format!("{hash}.meta.json"));
        std::fs::write(&original_path, ORIGINAL).unwrap();
        let mut metadata: serde_json::Value = serde_json::from_slice(ENTRY).unwrap();
        assert_eq!(metadata["version"], 1);
        assert_eq!(metadata["ttl_seconds"], 86_400);
        assert_eq!(metadata["bytes"], ORIGINAL.len());
        // Replay the archived entry at creation time, without waiting for its recorded TTL or
        // using today's writer. Only the storage clock is mutable in this scratch directory.
        metadata["stored_at_unix"] = serde_json::json!(now_unix());
        std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        let store = RetrievalStore::filesystem(&root);
        let allowed = [NAMESPACE.to_string()];
        let restore = |input, namespaces: &[String], limit| {
            resolve_markers(input, Some(&store), "wrong-default", namespaces, limit)
        };
        let expected = RetrievalOutcome::Found(ResolvedMarkers {
            bytes: ORIGINAL.to_vec(),
            marker_count: 1,
            kind: Some(MarkerKind::LegacyText),
        });
        for input in [CAPTURE, marker] {
            assert_eq!(
                restore(input, &allowed, Some(ORIGINAL.len())).unwrap(),
                expected
            );
        }
        assert_eq!(
            parse_retrieval_reference(std::str::from_utf8(marker).unwrap()).unwrap(),
            RetrievalReference {
                hash,
                namespace: Some(NAMESPACE.into())
            },
        );
        let unsafe_marker = std::str::from_utf8(marker)
            .unwrap()
            .replace(NAMESPACE, "team alpha/invalid");
        assert!(parse_retrieval_reference(&unsafe_marker).is_err());
        assert_eq!(
            restore(CAPTURE, &["another-tenant".into()], None).unwrap(),
            RetrievalOutcome::Unauthorized
        );
        let limit = ORIGINAL.len() - 1;
        assert_eq!(
            restore(CAPTURE, &allowed, Some(limit)).unwrap(),
            RetrievalOutcome::OverBudget {
                bytes: ORIGINAL.len(),
                limit_bytes: limit
            }
        );
        let mut corrupt = ORIGINAL.to_vec();
        corrupt[0] ^= 1;
        std::fs::write(&original_path, corrupt).unwrap();
        assert!(matches!(
            restore(CAPTURE, &allowed, None),
            Err(TokenFoldError::SafetyViolation(_))
        ));
        std::fs::write(original_path, ORIGINAL).unwrap();
        metadata["stored_at_unix"] = serde_json::json!(now_unix().saturating_sub(86_400));
        std::fs::write(metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert_eq!(
            restore(CAPTURE, &allowed, None).unwrap(),
            RetrievalOutcome::Expired
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolver_returns_no_partial_output_on_any_failed_marker() {
        let store = RetrievalStore::memory();
        let first = store.store(br#"{"id":1}"#, "mine", None).unwrap();
        let expired = store.store(b"0", "mine", Some(0)).unwrap();
        let other = store.store(b"1", "other", None).unwrap();
        let missing = "a".repeat(64);
        for (hash, namespace, expected) in [
            (expired.hash.as_str(), "mine", RetrievalOutcome::Expired),
            (&missing, "mine", RetrievalOutcome::Missing),
            (other.hash.as_str(), "other", RetrievalOutcome::Unauthorized),
            (&missing, "other", RetrievalOutcome::Unauthorized),
        ] {
            let bytes = serde_json::to_vec(&[
                json_marker(&first.hash, "mine"),
                json_marker(hash, namespace),
            ])
            .unwrap();
            assert_eq!(
                resolve_markers(&bytes, Some(&store), "mine", &["mine".into()], None).unwrap(),
                expected
            );
        }
        let marker = json_marker(&first.hash, "mine");
        let repeated = serde_json::to_vec(&[&marker, &marker]).unwrap();
        assert_eq!(
            resolve_markers(&repeated, Some(&store), "mine", &["mine".into()], Some(12)).unwrap(),
            RetrievalOutcome::OverBudget {
                bytes: 16,
                limit_bytes: 12
            },
        );
        assert_eq!(
            resolve_markers(&repeated, Some(&store), "mine", &["mine".into()], Some(16)).unwrap(),
            RetrievalOutcome::OverBudget {
                bytes: 19,
                limit_bytes: 16
            },
        );
        assert_eq!(
            resolve_markers(&repeated, None, "mine", &[], None).unwrap(),
            RetrievalOutcome::Missing
        );
    }

    #[test]
    fn resolver_refuses_ambiguous_json_and_does_not_follow_nested_originals() {
        let store = RetrievalStore::memory();
        let nested = json_marker(&"f".repeat(64), "other");
        let stored = store
            .store(nested.to_string().as_bytes(), "mine", None)
            .unwrap();
        let marker = json_marker(&stored.hash, "mine");
        let input = format!("[{marker}]");
        let result = resolve_markers(
            input.as_bytes(),
            Some(&store),
            "mine",
            &["mine".into()],
            None,
        )
        .unwrap();
        assert_eq!(
            result,
            RetrievalOutcome::Found(ResolvedMarkers {
                bytes: format!("[{nested}]").into_bytes(),
                marker_count: 1,
                kind: Some(MarkerKind::Json),
            })
        );
        for malformed in [
            format!(r#"{{"rows":[{marker}],"rows":[]}}"#),
            format!(
                r#"{{"rows":[{}],"rows":[]}}"#,
                marker.to_string().replace("$tf_ref", "\\u0024tf_ref")
            ),
            format!(r#"[18446744073709551617,{marker}]"#),
            format!(
                r#"[{{"$tf_ref":{{"hash":"{}","alg":false,"namespace":"mine"}}}}]"#,
                stored.hash
            ),
            format!(r#"[{{"$tf_ref":{},"keep":true}}]"#, marker["$tf_ref"]),
        ] {
            assert!(
                resolve_markers(malformed.as_bytes(), Some(&store), "mine", &[], None).is_err(),
                "{malformed}"
            );
        }
        for inline in [
            br#"{"number": 18446744073709551617, "literal":"$tf_ref"}"#.as_slice(),
            br#"{"a":1,"a":2}"#,
            br#"[log] prints "$tf_ref" but no key"#,
        ] {
            assert_eq!(
                resolve_markers(inline, None, "mine", &[], None).unwrap(),
                RetrievalOutcome::Found(ResolvedMarkers {
                    bytes: inline.to_vec(),
                    marker_count: 0,
                    kind: None,
                })
            );
        }
        let binary = store.store(b"\xFEtext", "mine", None).unwrap();
        let wrapper = json_marker(&binary.hash, "mine");
        for reference in [&wrapper, &wrapper["$tf_ref"]] {
            let result = resolve_markers(
                reference.to_string().as_bytes(),
                Some(&store),
                "mine",
                &[],
                None,
            )
            .unwrap();
            assert_eq!(
                result,
                RetrievalOutcome::Found(ResolvedMarkers {
                    bytes: b"\xFEtext".to_vec(),
                    marker_count: 1,
                    kind: Some(MarkerKind::Json),
                })
            );
        }
    }

    #[test]
    fn resolver_rejects_corrupt_store_bytes_even_when_they_are_valid_json() {
        let root = temp_root("resolve_corrupt_original");
        let store = RetrievalStore::filesystem(&root);
        let marker = store.store(b"[1]", "mine", None).unwrap();
        let path = root.join("mine").join(format!("{}.bin", marker.hash));
        std::fs::write(path, b"[2]").unwrap();
        let reference = json_marker(&marker.hash, "mine").to_string();
        assert!(matches!(
            resolve_markers(reference.as_bytes(), Some(&store), "mine", &[], None),
            Err(TokenFoldError::SafetyViolation(_))
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn known_strategies_survive_reopen_dedup_and_untyped_writes() {
        let root = temp_root("retrieval_strategies");
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            let original = b"same bytes, different strategies";
            let entries = [(original.as_slice(), "work", None)];
            let legacy = store.store(original, "work", None).unwrap();
            let read = |store: &RetrievalStore, allowed: &[String], max_bytes| {
                store.retrieve_with_metadata_authorized(&legacy.hash, "work", allowed, max_bytes)
            };
            let RetrievalOutcome::Found(entry) = read(&store, &[], None) else {
                panic!("untyped original should remain readable");
            };
            assert!(entry.strategies.is_empty());
            let strategies = [
                RetrievalStrategy::new("strategy_a", "1.0.0"),
                RetrievalStrategy::new("strategy_b", "2.0.0"),
            ];
            for strategy in [&strategies[0], &strategies[0], &strategies[1]] {
                store
                    .store_batch_with_strategy_until(&entries, None, Some(strategy), || false)
                    .unwrap();
            }
            store.store(original, "work", None).unwrap();
            let reopened;
            let store = if matches!(store, RetrievalStore::Filesystem { .. }) {
                reopened = RetrievalStore::filesystem(&root);
                &reopened
            } else {
                &store
            };
            assert_eq!(
                read(store, &["work".into()], None),
                RetrievalOutcome::Found(RetrievedOriginal {
                    bytes: original.to_vec(),
                    strategies: strategies.to_vec(),
                })
            );
            assert_eq!(
                read(store, &["other".into()], None),
                RetrievalOutcome::Unauthorized
            );
            assert_eq!(
                read(store, &[], Some(1)),
                RetrievalOutcome::OverBudget {
                    bytes: original.len(),
                    limit_bytes: 1
                }
            );
            let expired = store
                .store_batch_with_strategy_until(
                    &[(b"expired", "work", Some(0))],
                    None,
                    Some(&strategies[0]),
                    || false,
                )
                .unwrap()
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(
                store.retrieve_with_metadata_authorized(&expired.hash, "work", &[], None),
                RetrievalOutcome::Expired
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_batch_does_not_attach_unpublished_strategy_to_existing_original() {
        let root = temp_root("retrieval_strategy_batch_rollback");
        let store = RetrievalStore::filesystem(&root);
        let first = store.store(b"before batch", "work", None).unwrap();
        let second = store.store(b"corrupt metadata", "work", None).unwrap();
        let first_path = root.join("work").join(format!("{}.meta.json", first.hash));
        let before = std::fs::read(&first_path).unwrap();
        std::fs::write(
            root.join("work").join(format!("{}.meta.json", second.hash)),
            b"not metadata",
        )
        .unwrap();
        let entries = [
            (b"before batch".as_slice(), "work", None),
            (b"new in batch".as_slice(), "work", None),
            (b"corrupt metadata".as_slice(), "work", None),
        ];
        assert!(
            store
                .store_batch_with_strategy_until(
                    &entries,
                    None,
                    Some(&RetrievalStrategy::new("json_prune", "1.0.0")),
                    || false
                )
                .is_err()
        );
        assert_eq!(std::fs::read(first_path).unwrap(), before);
        assert_eq!(
            store.retrieve(&hex_sha256(b"new in batch"), "work"),
            RetrievalOutcome::Missing
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn admission_process_worker() {
        let Some(root) = std::env::var_os("TOKENFOLD_TEST_ADMISSION_ROOT") else {
            return;
        };
        let payload = std::env::var("TOKENFOLD_TEST_ADMISSION_PAYLOAD").unwrap();
        let store = RetrievalStore::filesystem(root);
        match store.store_batch_within(&[(payload.as_bytes(), "default", Some(3600))], Some(8)) {
            Ok(_) | Err(TokenFoldError::QuotaExceeded { .. }) => {}
            Err(error) => panic!("unexpected admission failure: {error}"),
        }
    }

    #[test]
    fn corrupt_metadata_cannot_be_skipped_by_quota_admission() {
        let root = temp_root("corrupt_admission");
        let store = RetrievalStore::filesystem(&root);
        let marker = store
            .store(b"already occupying space", "default", None)
            .unwrap();
        std::fs::write(
            root.join("default")
                .join(format!("{}.meta.json", marker.hash)),
            b"not metadata",
        )
        .unwrap();
        assert!(
            store
                .store_batch_within(&[(b"new entry", "default", None)], Some(100))
                .is_err()
        );
        assert_eq!(
            store.retrieve(&hex_sha256(b"new entry"), "default"),
            RetrievalOutcome::Missing
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn admission_is_serialized_across_processes() {
        let root = temp_root("concurrent_admission");
        let mut children: Vec<_> = (0..8)
            .map(|index| {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "retrieval_store::tests::admission_process_worker",
                    ])
                    .env("TOKENFOLD_TEST_ADMISSION_ROOT", &root)
                    .env(
                        "TOKENFOLD_TEST_ADMISSION_PAYLOAD",
                        format!("entry-{index:02}"),
                    )
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let metadata = read_all_metadata(&root, || false).unwrap().unwrap();
        assert_eq!(
            metadata.len(),
            1,
            "parallel writers exceeded the one-entry quota"
        );
        let hash = metadata[0]
            .0
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_suffix(".meta.json")
            .unwrap();
        let store = RetrievalStore::filesystem(&root);
        store.gc(Some(0)).unwrap();
        assert!(matches!(
            store.retrieve(hash, "default"),
            RetrievalOutcome::Found(_)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn admission_counts_each_new_key_once_per_batch() {
        for store in [
            RetrievalStore::memory(),
            RetrievalStore::filesystem(temp_root("batch_duplicates")),
        ] {
            let content = b"one physical copy";
            let entries = [(content.as_slice(), "default", None); 2];
            assert!(
                store
                    .store_batch_within(&entries, Some(content.len() as u64))
                    .is_ok()
            );
        }
    }

    #[test]
    fn restoring_content_preserves_other_holders_leases() {
        for store in [
            RetrievalStore::memory(),
            RetrievalStore::filesystem(temp_root("restore_lease")),
        ] {
            let content = b"promised to another session";
            let marker = store.store(content, "default", Some(0)).unwrap();
            store
                .acquire_lease(&marker.hash, "default", "first", 3600)
                .unwrap();
            store.store(content, "default", Some(0)).unwrap();
            store.gc(Some(0)).unwrap();
            assert_eq!(
                store.retrieve(&marker.hash, "default"),
                RetrievalOutcome::Found(content.to_vec())
            );
        }
    }

    #[test]
    fn promised_ttl_survives_size_pressure_and_a_shorter_restore() {
        let root = temp_root("ttl_promise");
        let store = RetrievalStore::filesystem(&root);
        let content = b"needed by a resumed session";
        let marker = store.store(content, "default", Some(3600)).unwrap();
        store.store(content, "default", Some(0)).unwrap();
        // A separately opened store represents a later GC owner.
        RetrievalStore::filesystem(&root).gc(Some(0)).unwrap();
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Found(content.to_vec())
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_root(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "tokenfold_retrieval_store_test_{tag}_{}_{n}",
            std::process::id()
        ))
    }

    #[test]
    fn deadline_under_store_lock_does_not_publish() {
        let root = temp_root("deadline_before_publish");
        let bytes = b"public example";
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            let mut checks = 0;
            let result = store
                .store_batch_within_until(&[(bytes, "default", None)], Some(1000), || {
                    checks += 1;
                    checks >= 3
                })
                .unwrap();
            assert_eq!(checks, 3);
            assert!(result.is_none());
            assert_eq!(
                store.retrieve(&hex_sha256(bytes), "default"),
                RetrievalOutcome::Missing
            );
        }
        if root.exists() {
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn deadline_during_batch_preparation_stops_before_the_next_entry() {
        let root = temp_root("deadline_during_batch_preparation");
        let entries = [
            (b"first public row".as_slice(), "default", None),
            (b"second public row".as_slice(), "default", None),
        ];
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            let prepared = std::cell::Cell::new(0);
            let result = store
                .store_batch_with_entry_strategies_until(
                    &entries,
                    None,
                    |_| {
                        prepared.set(prepared.get() + 1);
                        None
                    },
                    || prepared.get() != 0,
                )
                .unwrap();
            assert!(result.is_none());
            assert_eq!(prepared.get(), 1, "worked on another entry after expiry");
            for (row, namespace, _) in entries {
                assert_eq!(
                    store.retrieve(&hex_sha256(row), namespace),
                    RetrievalOutcome::Missing
                );
            }
        }
        assert!(!root.exists(), "preparation must not create the store");
    }

    #[test]
    fn unexpired_batch_preparation_still_refuses_invalid_or_secret_entries() {
        let root = temp_root("batch_preparation_refusal");
        let first = b"a public row".as_slice();
        let secret = b"AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE".as_slice();
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            let invalid = [(first, "default", None), (first, "bad/name", None)];
            assert!(matches!(
                store.store_batch_within_until(&invalid, None, || false),
                Err(TokenFoldError::InvalidInput(_))
            ));
            let unsafe_batch = [(first, "default", None), (secret, "default", None)];
            assert!(matches!(
                store.store_batch_within_until(&unsafe_batch, None, || false),
                Err(TokenFoldError::SafetyViolation(_))
            ));
            assert_eq!(
                store.retrieve(&hex_sha256(first), "default"),
                RetrievalOutcome::Missing
            );
        }
        assert!(!root.exists(), "refused batches must not create the store");
    }

    #[test]
    fn publication_gate_can_decline_the_entire_batch() {
        let root = temp_root("decline_before_publish");
        let bytes = b"public example";
        let entries = [(bytes.as_slice(), "default", None)];
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            assert!(
                store
                    .store_batch_with_commit_until(&entries, None, |_| None, || false, || false)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                store.retrieve(&hex_sha256(bytes), "default"),
                RetrievalOutcome::Missing
            );

            let markers = store
                .store_batch_with_commit_until(&entries, None, |_| None, || false, || true)
                .unwrap()
                .unwrap();
            assert_eq!(
                store.retrieve(&markers[0].hash, "default"),
                RetrievalOutcome::Found(bytes.to_vec())
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn declined_finalizer_rolls_back_every_parallel_write() {
        let root = temp_root("declined_parallel");
        let store = RetrievalStore::filesystem(&root);
        let rows: Vec<_> = (0..128).map(|i| format!("row {i}")).collect();
        let batch: Vec<_> = rows
            .iter()
            .map(|row| (row.as_bytes(), "default", None))
            .collect();
        let dir = root.join("default");
        let result = store
            .store_batch_with_finalizer_until(
                &batch,
                None,
                |_| None,
                || false,
                || {
                    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2 * rows.len());
                    false
                },
            )
            .unwrap();
        assert!(result.is_none());
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refused_finalizer_restores_existing_metadata_and_removes_new_entries() {
        let root = temp_root("refused_finalizer");
        let store = RetrievalStore::filesystem(&root);
        let existing = b"already stored";
        let fresh = b"new original";
        let marker = store.store(existing, "default", Some(60)).unwrap();
        let metadata = root
            .join("default")
            .join(format!("{}.meta.json", marker.hash));
        let before = std::fs::read(&metadata).unwrap();
        let batch = [
            (existing.as_slice(), "default", Some(3600)),
            (fresh.as_slice(), "default", Some(3600)),
            (fresh.as_slice(), "default", Some(3600)),
        ];
        let fresh_data = root
            .join("default")
            .join(format!("{}.bin", hex_sha256(fresh)));
        assert!(
            store
                .store_batch_with_finalizer_until(
                    &batch,
                    None,
                    |_| None,
                    || false,
                    || {
                        assert!(
                            fresh_data.is_file(),
                            "finalized before the original was written"
                        );
                        false
                    }
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read(&metadata).unwrap(), before);
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Found(existing.to_vec())
        );
        assert!(!fresh_data.exists());
        assert_eq!(
            store.retrieve(&hex_sha256(fresh), "default"),
            RetrievalOutcome::Missing
        );

        // A failed physical write must not commit the dependent ledger.
        std::fs::create_dir(fresh_data.with_extension("meta.json")).unwrap();
        assert!(
            store
                .store_batch_with_finalizer_until(
                    &batch,
                    None,
                    |_| None,
                    || false,
                    || { panic!("finalized an unwritable row") }
                )
                .is_err()
        );
        assert_eq!(std::fs::read(metadata).unwrap(), before);
        assert!(!fresh_data.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hex_sha256_matches_known_test_vector() {
        // sha256("") is a widely published test vector.
        assert_eq!(
            hex_sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hex_digest_preserves_every_byte_in_lowercase() {
        let bytes = 0..=u8::MAX;
        assert_eq!(
            hex_digest(bytes.clone()),
            bytes.map(|byte| format!("{byte:02x}")).collect::<String>()
        );
    }

    #[test]
    fn stores_by_content_hash_and_namespace_independently() {
        let store = RetrievalStore::memory();
        let marker_a = store.store(b"hello world", "project-a", None).unwrap();
        let marker_b = store.store(b"hello world", "project-b", None).unwrap();
        assert_eq!(marker_a.hash, marker_b.hash, "same bytes hash identically");

        assert_eq!(
            store.retrieve(&marker_a.hash, "project-a"),
            RetrievalOutcome::Found(b"hello world".to_vec())
        );
        // Same hash, wrong namespace: not found (namespaces are independent).
        assert_eq!(
            store.retrieve(&marker_a.hash, "project-nope"),
            RetrievalOutcome::Missing
        );
        assert_eq!(
            store.retrieve(&marker_b.hash, "project-b"),
            RetrievalOutcome::Found(b"hello world".to_vec())
        );
    }

    #[test]
    fn memory_retrieve_restores_exact_bytes_including_non_utf8() {
        let store = RetrievalStore::memory();
        let original: Vec<u8> = vec![0, 159, 146, 150, 1, 2, 3, 255, 0, 254];
        let marker = store.store(&original, "default", None).unwrap();
        match store.retrieve(&marker.hash, "default") {
            RetrievalOutcome::Found(bytes) => assert_eq!(bytes, original),
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn filesystem_retrieve_restores_exact_bytes() {
        let root = temp_root("roundtrip");
        let store = RetrievalStore::filesystem(&root);
        let original = b"the quick brown fox jumps over the lazy dog";
        let marker = store.store(original, "default", None).unwrap();

        match store.retrieve(&marker.hash, "default") {
            RetrievalOutcome::Found(bytes) => assert_eq!(bytes, original),
            other => panic!("expected Found, got {other:?}"),
        }

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_hash_returns_missing_with_no_partial_output() {
        let store = RetrievalStore::memory();
        store.store(b"stored content", "default", None).unwrap();
        assert_eq!(
            store.retrieve(
                "0000000000000000000000000000000000000000000000000000000000000000",
                "default"
            ),
            RetrievalOutcome::Missing
        );
    }

    #[test]
    fn expired_entry_returns_expired_with_no_partial_output() {
        let store = RetrievalStore::memory();
        // ttl_seconds: Some(0) means "already elapsed" the instant it's stored.
        let marker = store
            .store(b"will expire immediately", "default", Some(0))
            .unwrap();
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Expired
        );
    }

    #[test]
    fn none_ttl_never_expires() {
        let store = RetrievalStore::memory();
        let marker = store.store(b"never expires", "default", None).unwrap();
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Found(b"never expires".to_vec())
        );
    }

    #[test]
    fn background_gc_skips_a_busy_store_and_can_be_cancelled() {
        let root = temp_root("idle_retrieval_gc");
        let store = RetrievalStore::filesystem(&root);
        let entry = store.store(b"background expiry", "mine", Some(0)).unwrap();
        let lock = lock_store(&root).unwrap();
        assert!(store.try_gc(None, || false).unwrap().is_none());
        // A concurrent fork can briefly retain the open file description after drop.
        lock.unlock().unwrap();
        drop(lock);
        assert!(store.try_gc(None, || true).unwrap().is_none());
        let running = std::cell::Cell::new(false);
        let cancelled = store
            .try_gc(None, || running.replace(true))
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.expired_removed, 0);
        let original = root.join("mine").join(format!("{}.bin", entry.hash));
        assert!(original.is_file());
        // A concurrent fork can also retain the cancelled sweep's lock until exec.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let sweep = loop {
            if let Some(outcome) = store.try_gc(None, || false).unwrap() {
                break outcome;
            }
            assert!(std::time::Instant::now() < deadline, "store remained busy");
            std::thread::yield_now();
        };
        assert_eq!(sweep.expired_removed, 1);
        assert!(!original.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_keeps_expiry_status_without_retaining_or_reserving_original_bytes() {
        let root = temp_root("post_gc_expiry");
        let original = b"short-lived original";
        for store in [RetrievalStore::memory(), RetrievalStore::filesystem(&root)] {
            let marker = store.store(original, "mine", Some(0)).unwrap();
            assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 1);
            assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 0);
            let reopened;
            let store = if matches!(store, RetrievalStore::Filesystem { .. }) {
                assert!(
                    !root
                        .join("mine")
                        .join(format!("{}.bin", marker.hash))
                        .exists()
                );
                reopened = RetrievalStore::filesystem(&root);
                &reopened
            } else {
                &store
            };
            assert_eq!(
                store.retrieve_with_metadata_authorized(
                    &marker.hash,
                    "mine",
                    &["mine".into()],
                    Some(0)
                ),
                RetrievalOutcome::Expired,
            );
            assert_eq!(
                store.retrieve_authorized(&marker.hash, "mine", &["other".into()], None),
                RetrievalOutcome::Unauthorized,
            );
            assert!(
                store
                    .acquire_lease(&marker.hash, "mine", "late-holder", 60)
                    .is_err()
            );
            assert!(
                store
                    .store_batch_within(&[(original.as_slice(), "mine", None)], Some(0))
                    .is_err()
            );
            assert_eq!(
                store.retrieve(&marker.hash, "mine"),
                RetrievalOutcome::Expired
            );
            store
                .store_batch_within(
                    &[(original.as_slice(), "mine", None)],
                    Some(original.len() as u64),
                )
                .unwrap();
            assert_eq!(
                store.retrieve(&marker.hash, "mine"),
                RetrievalOutcome::Found(original.to_vec())
            );
            assert_eq!(store.gc(Some(0)).unwrap().evicted_removed, 1);
            assert_eq!(
                store.retrieve(&marker.hash, "mine"),
                RetrievalOutcome::Missing
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_purges_aged_expiry_records_and_rolls_back_failed_republication() {
        let root = temp_root("old_expiry_record");
        let store = RetrievalStore::filesystem(&root);
        let bytes = b"short-lived bytes";
        let marker = store.store(bytes, "mine", Some(0)).unwrap();
        let corrupt = store.store(b"corrupt metadata", "mine", None).unwrap();
        assert_eq!(store.gc(None).unwrap().expired_removed, 1);
        let namespace = root.join("mine");
        let meta_path = namespace.join(format!("{}.meta.json", marker.hash));
        let old = std::fs::read(&meta_path).unwrap();
        std::fs::write(
            namespace.join(format!("{}.meta.json", corrupt.hash)),
            b"broken",
        )
        .unwrap();
        assert!(
            store
                .store_batch(&[
                    (bytes.as_slice(), "mine", None),
                    (b"corrupt metadata".as_slice(), "mine", None),
                ])
                .is_err()
        );
        assert_eq!(std::fs::read(&meta_path).unwrap(), old);
        assert!(!namespace.join(format!("{}.bin", marker.hash)).exists());
        assert_eq!(
            store.retrieve(&marker.hash, "mine"),
            RetrievalOutcome::Expired
        );

        let stale = EntryMeta::expiry_record(now_unix().saturating_sub(EXPIRY_RECORD_TTL_SECONDS));
        write_metadata_atomically(&meta_path, &stale).unwrap();
        assert_eq!(
            store.retrieve(&marker.hash, "mine"),
            RetrievalOutcome::Missing
        );
        assert_eq!(store.gc(None).unwrap().expired_removed, 0);
        assert!(!meta_path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_expiry_does_not_reveal_a_differently_spelled_namespace() {
        let root = temp_root("expiry_namespace_case");
        let store = RetrievalStore::filesystem(&root);
        let marker = store
            .store(b"protected case-sensitive namespace", "Work", Some(0))
            .unwrap();
        store.gc(None).unwrap();
        assert_eq!(
            store.retrieve_authorized(&marker.hash, "work", &["work".into()], None),
            RetrievalOutcome::Missing
        );
        assert_eq!(
            store.retrieve_authorized(&marker.hash, "Work", &["work".into()], None),
            RetrievalOutcome::Unauthorized
        );
        assert_eq!(
            store.retrieve_authorized(&marker.hash, "Work", &["Work".into()], None),
            RetrievalOutcome::Expired
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_reclaims_abandoned_expired_payload_sidecars_not_live_backups() {
        let root = temp_root("abandoned_expiry_sidecars");
        let store = RetrievalStore::filesystem(&root);
        let old = store.store(b"expired copy", "mine", Some(0)).unwrap();
        let live = store
            .store(b"live backup copy", "mine", Some(3600))
            .unwrap();
        let dir = root.join("mine");
        let expired_stage =
            stage_file(&dir.join(format!("{}.bin", old.hash)), b"expired copy").unwrap();
        let expired_backup = unique_sidecar(&dir.join(format!("{}.bin", old.hash)), "bak");
        std::fs::rename(dir.join(format!("{}.bin", old.hash)), &expired_backup).unwrap();
        let live_backup = unique_sidecar(&dir.join(format!("{}.bin", live.hash)), "bak");
        std::fs::rename(dir.join(format!("{}.bin", live.hash)), &live_backup).unwrap();
        store.gc(None).unwrap();
        assert!(!expired_stage.exists());
        assert!(!expired_backup.exists());
        assert!(live_backup.exists());
        assert_eq!(store.retrieve(&old.hash, "mine"), RetrievalOutcome::Expired);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quota_deduplication_follows_the_filesystems_namespace_identity() {
        let root = temp_root("namespace_case_identity");
        let store = RetrievalStore::filesystem(&root);
        let original = b"same namespace directory on some platforms";
        store.store(original, "Work", None).unwrap();
        let same_directory = root.join("work").is_dir();
        let result = store.store_batch_within(
            &[(original.as_slice(), "work", None)],
            Some(original.len() as u64),
        );
        assert_eq!(result.is_ok(), same_directory, "{result:?}");
        let known_producer = RetrievalStrategy::new("json_prune", "1.0.0");
        let typed = store.store_batch_with_strategy_until(
            &[(original.as_slice(), "work", Some(3600))],
            None,
            Some(&known_producer),
            || false,
        );
        assert_eq!(
            typed.is_err(),
            same_directory,
            "never publish evidence under a spelling authorized lookup cannot resolve"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filesystem_gc_does_not_report_a_failed_eviction_as_removed() {
        let root = temp_root("failed_gc_eviction");
        let store = RetrievalStore::filesystem(&root);
        let marker = store
            .store(b"do not count a failed deletion", "mine", None)
            .unwrap();
        let base = root.join("mine");
        let data = base.join(format!("{}.bin", marker.hash));
        let meta = base.join(format!("{}.meta.json", marker.hash));
        std::fs::remove_file(&data).unwrap();
        std::fs::create_dir(&data).unwrap();
        assert!(store.gc(Some(0)).is_err());
        assert!(meta.is_file(), "retry must still be able to find the entry");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_removes_only_expired_entries() {
        let store = RetrievalStore::memory();
        let expired = store.store(b"expired entry", "default", Some(0)).unwrap();
        let alive = store.store(b"alive entry", "default", None).unwrap();

        let outcome = store.gc(None).unwrap();
        assert_eq!(outcome.expired_removed, 1);
        assert_eq!(outcome.evicted_removed, 0);
        assert_eq!(
            store.retrieve(&expired.hash, "default"),
            RetrievalOutcome::Expired
        );
        assert_eq!(
            store.retrieve(&alive.hash, "default"),
            RetrievalOutcome::Found(b"alive entry".to_vec())
        );
    }

    #[test]
    fn gc_evicts_oldest_entries_first_when_over_size_cap() {
        let store = RetrievalStore::memory();
        // Each entry is stored with a slightly later `stored_at_unix` via a manual meta
        // override isn't available on the public API, so rely on filesystem gc's stable
        // ordering test below for eviction-order coverage, and just prove the cap is enforced
        // here (all entries share the same instant, so ties are broken by iteration order).
        store.store(b"aaaaaaaaaa", "default", None).unwrap();
        store.store(b"bbbbbbbbbb", "default", None).unwrap();
        store.store(b"cccccccccc", "default", None).unwrap();

        let outcome = store.gc(Some(15)).unwrap();
        assert!(
            outcome.evicted_removed >= 1,
            "at least one entry must be evicted over cap"
        );
        assert_eq!(outcome.expired_removed, 0);
    }

    #[test]
    fn filesystem_gc_evicts_oldest_stored_at_first() {
        let root = temp_root("gc_order");
        let store = RetrievalStore::filesystem(&root);
        let old = store.store(b"oldest-entry-here", "default", None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let newer = store.store(b"newest-entry", "default", None).unwrap();

        // Force the older entry's stored_at further into the past so ordering is unambiguous
        // regardless of clock resolution, then cap tight enough to evict exactly one entry.
        let meta_path = root.join("default").join(format!("{}.meta.json", old.hash));
        let mut meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
        meta["stored_at_unix"] = serde_json::json!(1);
        std::fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();

        let outcome = store.gc(Some(newer.bytes as u64)).unwrap();
        assert_eq!(outcome.evicted_removed, 1);
        assert_eq!(
            store.retrieve(&old.hash, "default"),
            RetrievalOutcome::Missing,
            "the older entry must be the one evicted"
        );
        assert!(matches!(
            store.retrieve(&newer.hash, "default"),
            RetrievalOutcome::Found(_)
        ));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_refuses_bytes_containing_a_known_secret_pattern() {
        let store = RetrievalStore::memory();
        let err = store
            .store(b"AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE", "default", None)
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::SafetyViolation(_)));
    }

    #[test]
    fn filesystem_backend_also_refuses_secret_bearing_bytes() {
        let root = temp_root("secret_gate");
        let store = RetrievalStore::filesystem(&root);
        let err = store
            .store(
                b"Authorization: Bearer abcDEF123.token-value",
                "default",
                None,
            )
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::SafetyViolation(_)));
        // Nothing should have been written to disk.
        assert!(!root.join("default").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn filesystem_store_refuses_alpha1_secret_families_before_writing() {
        let root = temp_root("secret_families");
        let store = RetrievalStore::filesystem(&root);
        for (family, sample) in [
            ("legacy", "sk-TESTONLY0123456789abcdefghijkl"),
            ("Anthropic", "sk-ant-api03-synthetic_store_never_a_key"),
            ("project", "sk-proj-synthetic_store_never_a_key"),
            ("GitHub classic", "ghp_synthetic_store_never_a_key"),
            (
                "GitHub fine-grained",
                "github_pat_synthetic_store_never_a_key",
            ),
            (
                "PEM",
                "-----BEGIN EC PRIVATE KEY-----\nU1lOVEhFVElD\n-----END EC PRIVATE KEY-----",
            ),
        ] {
            let error = store
                .store(sample.as_bytes(), "default", None)
                .expect_err(family);
            assert!(
                matches!(error, TokenFoldError::SafetyViolation(_)),
                "{family}"
            );
            assert!(!root.exists(), "{family} caused a filesystem write");
        }
    }

    #[test]
    fn secret_metadata_never_reaches_disk() {
        let root = temp_root("secret_metadata");
        let store = RetrievalStore::filesystem(&root);
        let secret = "ghp_synthetic_store_never_a_key";
        assert!(matches!(
            store.store(b"safe", secret, None),
            Err(TokenFoldError::SafetyViolation(_))
        ));
        for strategy in [
            RetrievalStrategy::new(secret, "1"),
            RetrievalStrategy::new("safe", secret),
        ] {
            let entries = [
                (b"first".as_slice(), "default", None),
                (b"last".as_slice(), "default", None),
            ];
            let result = store.store_batch_with_entry_strategies_until(
                &entries,
                None,
                |i| (i == 1).then(|| strategy.clone()),
                || false,
            );
            assert!(matches!(result, Err(TokenFoldError::SafetyViolation(_))));
        }
        assert!(!root.exists());
        let marker = store.store(b"safe", "default", None).unwrap();
        let meta = root
            .join("default")
            .join(format!("{}.meta.json", marker.hash));
        let before = std::fs::read(&meta).unwrap();
        assert!(matches!(
            store.acquire_lease(&marker.hash, "default", secret, 60),
            Err(TokenFoldError::SafetyViolation(_))
        ));
        assert_eq!(std::fs::read(meta).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn escaped_json_secrets_reject_the_entire_batch_before_writing() {
        let root = temp_root("escaped_secrets");
        let store = RetrievalStore::filesystem(&root);
        for bytes in [
            r#"{"key":"\u0067hp_synthetic_store_never_a_key","key":"safe"}"#,
            r#"{"nested":[{"sk\u002dproj-synthetic_store_never_a_key":0}]}"#,
            r#""Authorization: Bearer\u0020abcDEF123.token-value""#,
        ] {
            let entries = [
                (b"safe".as_slice(), "default", None),
                (bytes.as_bytes(), "default", None),
            ];
            assert!(matches!(
                store.store_batch(&entries),
                Err(TokenFoldError::SafetyViolation(_))
            ));
            assert!(!root.exists());
        }
        let safe = br#"{"path":"C:\\work\\file","escaped":"\u0067ood"}"#;
        assert!(validate_store_input(safe, "default").is_ok());
    }

    #[test]
    fn filesystem_batch_failure_commits_no_new_entries() {
        let root = temp_root("batch_rollback");
        let store = RetrievalStore::filesystem(&root);
        let entries = [
            (b"safe first".as_slice(), "default", None),
            (
                b"Authorization: Bearer abcDEF123.token-value".as_slice(),
                "default",
                None,
            ),
        ];
        assert!(store.store_batch(&entries).is_err());
        assert_eq!(
            store.retrieve(&hex_sha256(b"safe first"), "default"),
            RetrievalOutcome::Missing
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // --- EP-05 Part A: durable references, admission, and lifetime --------------
    //
    // The scenarios below are the EP-05 admission/GC matrix: an active reference outliving the
    // creating process, an exhausted quota, a second process running GC, and a session resuming
    // afterwards. Each asserts the *reference property* the plan asks for -- an unexpired promised
    // reference stays retrievable, or the original simply stayed inline.

    /// Stores `content` with its TTL already elapsed, returning the marker. Used to prove that
    /// only a lease -- not the TTL -- is what keeps a promised reference alive.
    fn store_expired_then_lease(root: &Path, content: &[u8], namespace: &str) -> RetrievalMarker {
        RetrievalStore::filesystem(root)
            .store(content, namespace, Some(0))
            .unwrap()
    }

    /// Rewrites an entry's metadata exactly as a pre-EP-05 build wrote it: no `version`, no
    /// `leases`.
    fn downgrade_to_legacy_metadata(
        root: &Path,
        hash: &str,
        ttl_seconds: Option<u64>,
        bytes: usize,
    ) {
        let meta_path = root.join("default").join(format!("{hash}.meta.json"));
        std::fs::write(
            &meta_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "stored_at_unix": now_unix(),
                "ttl_seconds": ttl_seconds,
                "bytes": bytes,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn an_unexpired_lease_survives_expiry_and_a_second_process_running_gc() {
        // The core durability property: process A stores and leases an entry, then goes away.
        // Process B opens the same store root and runs GC. The reference A was promised must
        // still be there, because the promise was written to disk, not kept in A's memory.
        let root = temp_root("lease_survives_gc");
        let content = b"promised original";
        let marker = store_expired_then_lease(&root, content, "default");

        // Process A: lease it, then drop the store handle entirely.
        {
            let process_a = RetrievalStore::filesystem(&root);
            process_a
                .acquire_lease(&marker.hash, "default", "session-a", 3600)
                .unwrap();
        }

        // Process B: an independent store over the same root, as a second process would have.
        let process_b = RetrievalStore::filesystem(&root);
        let outcome = process_b.gc(Some(0)).unwrap();
        assert_eq!(
            outcome.retained_protected, 1,
            "GC should report the promised entry as protected, not silently keep it"
        );
        assert_eq!(outcome.expired_removed, 0);

        // The original is byte-exact, and the session that was promised it can resume.
        assert_eq!(
            process_b.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Found(content.to_vec()),
            "a promised reference must outlive the creating process and a foreign GC"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_released_lease_returns_the_entry_to_its_own_ttl() {
        // Releasing is independent of the promised expiry: the holder gives the entry back
        // early and it becomes collectable again immediately.
        let root = temp_root("lease_release");
        let marker = store_expired_then_lease(&root, b"released original", "default");

        let store = RetrievalStore::filesystem(&root);
        store
            .acquire_lease(&marker.hash, "default", "session-a", 3600)
            .unwrap();
        assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 0);

        assert!(
            store
                .release_lease(&marker.hash, "default", "session-a")
                .unwrap()
        );
        // Releasing twice is not an error, it just reports that nothing was held.
        assert!(
            !store
                .release_lease(&marker.hash, "default", "session-a")
                .unwrap()
        );

        assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 1);
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Expired
        );
        std::fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn filesystem_store_and_gc_do_not_expose_partial_entries() {
        let root = temp_root("store_gc_race");
        let store = std::sync::Arc::new(RetrievalStore::filesystem(&root));
        let writer = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || {
                for i in 0..50 {
                    let bytes = format!("entry-{i}-{}", "x".repeat(256));
                    let marker = store.store(bytes.as_bytes(), "default", None).unwrap();
                    assert_eq!(
                        store.retrieve(&marker.hash, "default"),
                        RetrievalOutcome::Found(bytes.into_bytes())
                    );
                }
            })
        };
        let collector = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || {
                for _ in 0..50 {
                    store.gc(None).unwrap();
                }
            })
        };
        writer.join().unwrap();
        collector.join().unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn one_holders_lease_does_not_survive_another_holders_release() {
        // Leases are per holder: session B giving its own lease back must not un-promise the
        // entry for session A.
        let root = temp_root("lease_per_holder");
        let content = b"two holders";
        let marker = store_expired_then_lease(&root, content, "default");
        let store = RetrievalStore::filesystem(&root);
        store
            .acquire_lease(&marker.hash, "default", "session-a", 3600)
            .unwrap();
        store
            .acquire_lease(&marker.hash, "default", "session-b", 3600)
            .unwrap();

        assert!(
            store
                .release_lease(&marker.hash, "default", "session-b")
                .unwrap()
        );
        assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 0);
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Found(content.to_vec())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_expired_lease_no_longer_protects_the_entry() {
        // A lease is a floor under the TTL, not a waiver of it: once the promise itself elapses,
        // the entry is collectable again with no further action.
        let store = RetrievalStore::memory();
        let marker = store
            .store(b"promise already elapsed", "default", Some(0))
            .unwrap();
        store
            .acquire_lease(&marker.hash, "default", "session-a", 0)
            .unwrap();

        assert_eq!(store.gc(None).unwrap().expired_removed, 1);
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Expired
        );
    }

    #[test]
    fn reacquiring_a_lease_never_shortens_an_existing_promise() {
        // A retrying holder must not be able to shrink its own window by re-acquiring with a
        // shorter retention, which would silently expire a reference it still believes is safe.
        let root = temp_root("lease_extend");
        let marker = store_expired_then_lease(&root, b"long promise", "default");
        let store = RetrievalStore::filesystem(&root);

        let long = store
            .acquire_lease(&marker.hash, "default", "session-a", 3600)
            .unwrap();
        let short = store
            .acquire_lease(&marker.hash, "default", "session-a", 1)
            .unwrap();
        assert!(
            short.retain_until_unix >= long.retain_until_unix,
            "re-acquiring shortened the promise from {} to {}",
            long.retain_until_unix,
            short.retain_until_unix
        );
        assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn gc_never_evicts_a_leased_entry_but_still_reclaims_others() {
        // Protection must not become a blanket refusal: with an over-cap store, the unprotected
        // entries are still reclaimed while the promised one is kept and reported.
        let store = RetrievalStore::memory();
        let leased_content = b"leased payload";
        let leased = store.store(leased_content, "default", None).unwrap();
        store
            .acquire_lease(&leased.hash, "default", "session-a", 3600)
            .unwrap();
        store
            .store(b"unprotected payload one", "default", None)
            .unwrap();
        store
            .store(b"unprotected payload two", "default", None)
            .unwrap();

        // A cap of 1 byte forces maximum pressure.
        let outcome = store.gc(Some(1)).unwrap();
        assert_eq!(
            outcome.evicted_removed, 2,
            "both unprotected entries should be reclaimed"
        );
        assert_eq!(outcome.eviction_skipped_protected, 1);
        assert_eq!(
            store.retrieve(&leased.hash, "default"),
            RetrievalOutcome::Found(leased_content.to_vec())
        );
    }

    #[test]
    fn an_over_quota_write_is_rejected_without_evicting_protected_data() {
        // Admission-before-publication: the quota refuses the write, and refusing must not cost
        // anyone else's reference. The existing entry survives and nothing new lands.
        let root = temp_root("quota_reject");
        let store = RetrievalStore::filesystem(&root);
        let existing = b"already stored";
        store.store(existing, "default", None).unwrap();

        let cap = (existing.len() as u64) + 4;
        let err = store
            .store_batch_within(
                &[(b"a much larger payload".as_slice(), "default", None)],
                Some(cap),
            )
            .unwrap_err();
        match err {
            TokenFoldError::QuotaExceeded {
                limit_bytes,
                requested_bytes,
            } => {
                assert_eq!(limit_bytes, cap);
                assert!(requested_bytes > cap);
            }
            other => panic!("expected a quota rejection, got {other:?}"),
        }

        // The pre-existing entry is untouched, and the refused payload is absent.
        assert_eq!(
            store.retrieve(&hex_sha256(existing), "default"),
            RetrievalOutcome::Found(existing.to_vec())
        );
        assert_eq!(
            store.retrieve(&hex_sha256(b"a much larger payload"), "default"),
            RetrievalOutcome::Missing
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_quota_exhaustion_mid_batch_rejects_the_whole_batch() {
        // store_batch is one publication unit: a batch that does not fit must not land
        // partially, or the caller is left with an unknown half-published set of references.
        let store = RetrievalStore::memory();
        let entries = [
            (b"first entry bytes".as_slice(), "default", None),
            (b"second entry bytes".as_slice(), "default", None),
        ];
        assert!(matches!(
            store.store_batch_within(&entries, Some(10)),
            Err(TokenFoldError::QuotaExceeded { .. })
        ));
        assert_eq!(
            store.retrieve(&hex_sha256(b"first entry bytes"), "default"),
            RetrievalOutcome::Missing
        );
        assert_eq!(
            store.retrieve(&hex_sha256(b"second entry bytes"), "default"),
            RetrievalOutcome::Missing
        );
    }

    #[test]
    fn restoring_identical_content_is_not_charged_twice_against_the_quota() {
        // Storage is content-addressed and idempotent. Charging an already-present entry again
        // would make a legitimate re-store look like quota growth and spuriously reject writes.
        let store = RetrievalStore::memory();
        let content = b"idempotent content";
        let size = content.len() as u64;
        store.store(content, "default", None).unwrap();

        // Exactly enough room for one copy, not two.
        assert!(
            store
                .store_batch_within(&[(content, "default", None)], Some(size))
                .is_ok()
        );
        assert_eq!(
            store.retrieve(&hex_sha256(content), "default"),
            RetrievalOutcome::Found(content.to_vec())
        );
    }

    #[test]
    fn a_legacy_unversioned_entry_is_never_evicted_before_its_ttl() {
        // An entry written before versioned metadata existed carries no lease field, so it
        // cannot be shown to be unleased. Under size pressure it must be kept until its own TTL
        // actually elapses, rather than deleted on the assumption that nobody needs it.
        let root = temp_root("legacy_conservative");
        let content = b"written before versioned metadata";
        let marker = store_expired_then_lease(&root, content, "default");
        downgrade_to_legacy_metadata(&root, &marker.hash, None, content.len());

        let store = RetrievalStore::filesystem(&root);
        let outcome = store.gc(Some(0)).unwrap();
        assert_eq!(outcome.evicted_removed, 0);
        assert_eq!(outcome.eviction_skipped_protected, 1);
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Found(content.to_vec()),
            "a legacy entry must survive size pressure until its own TTL elapses"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_legacy_entry_is_still_removed_once_its_own_ttl_elapses() {
        // "Conservative until expiry" is not "kept forever": once the TTL has genuinely passed,
        // a legacy entry is collectable like any other.
        let root = temp_root("legacy_expiry");
        let content = b"legacy and expired";
        let marker = store_expired_then_lease(&root, content, "default");
        downgrade_to_legacy_metadata(&root, &marker.hash, Some(0), content.len());

        let store = RetrievalStore::filesystem(&root);
        assert_eq!(store.gc(None).unwrap().expired_removed, 1);
        assert_eq!(
            store.retrieve(&marker.hash, "default"),
            RetrievalOutcome::Expired
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn memory_and_filesystem_agree_on_the_lease_lifetime_matrix() {
        // The same contract on both backends, so a caller cannot get different durability
        // depending on which one is configured.
        for store in [
            RetrievalStore::memory(),
            RetrievalStore::filesystem(temp_root("parity")),
        ] {
            let content = b"backend parity payload";
            let marker = store.store(content, "default", Some(0)).unwrap();
            store
                .acquire_lease(&marker.hash, "default", "holder", 3600)
                .unwrap();
            assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 0);
            assert_eq!(
                store.retrieve(&marker.hash, "default"),
                RetrievalOutcome::Found(content.to_vec())
            );
            assert!(
                store
                    .release_lease(&marker.hash, "default", "holder")
                    .unwrap()
            );
            assert_eq!(store.gc(Some(0)).unwrap().expired_removed, 1);
            if let RetrievalStore::Filesystem { root } = store {
                std::fs::remove_dir_all(&root).ok();
            }
        }
    }

    #[test]
    fn leasing_an_entry_that_is_not_there_is_refused() {
        // A lease protects content; it cannot invent it. Silently "succeeding" here would let a
        // caller believe a reference is durable when nothing was ever stored.
        let store = RetrievalStore::memory();
        let err = store
            .acquire_lease(&hex_sha256(b"never stored"), "default", "session-a", 60)
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::InvalidInput(_)));
    }

    #[test]
    fn an_unsafe_namespace_cannot_be_leased_or_traversed() {
        let store = RetrievalStore::memory();
        let marker = store.store(b"safe content", "default", None).unwrap();
        assert!(
            store
                .acquire_lease(&marker.hash, "../escape", "session-a", 60)
                .is_err()
        );
        assert!(
            !store
                .release_lease(&marker.hash, "../escape", "session-a")
                .unwrap()
        );
    }

    #[test]
    fn an_empty_lease_holder_is_refused() {
        // An anonymous lease could never be released by anyone, so it would pin an entry for its
        // whole promised window with no way to give it back.
        let store = RetrievalStore::memory();
        let marker = store.store(b"some content", "default", None).unwrap();
        assert!(
            store
                .acquire_lease(&marker.hash, "default", "", 60)
                .is_err()
        );
    }

    #[test]
    fn an_unauthorized_namespace_is_refused_without_revealing_existence() {
        // A host must not be able to use retrieval to probe another namespace. Both a hash that
        // exists and one that does not must produce the *same* answer, or the variant itself
        // becomes an existence oracle.
        let store = RetrievalStore::memory();
        let present = store
            .store(b"someone else's data", "other-tenant", None)
            .unwrap();
        let absent_hash = hex_sha256(b"never stored anywhere");
        let allowed = vec!["my-tenant".to_string()];

        let for_present = store.retrieve_authorized(&present.hash, "other-tenant", &allowed, None);
        let for_absent = store.retrieve_authorized(&absent_hash, "other-tenant", &allowed, None);

        assert_eq!(for_present, RetrievalOutcome::Unauthorized);
        assert_eq!(
            for_absent,
            RetrievalOutcome::Unauthorized,
            "an unauthorized lookup must not distinguish existing from absent"
        );
    }

    #[test]
    fn an_authorized_namespace_still_retrieves_normally() {
        // Authorization is an addition to the contract, not a replacement: an allowed namespace
        // keeps working exactly as before, including the missing/expired distinctions.
        let store = RetrievalStore::memory();
        let marker = store.store(b"my own data", "my-tenant", None).unwrap();
        let allowed = vec!["my-tenant".to_string()];

        assert_eq!(
            store.retrieve_authorized(&marker.hash, "my-tenant", &allowed, None),
            RetrievalOutcome::Found(b"my own data".to_vec())
        );
        assert_eq!(
            store.retrieve_authorized(&hex_sha256(b"nope"), "my-tenant", &allowed, None),
            RetrievalOutcome::Missing
        );
    }

    #[test]
    fn an_empty_authorization_list_preserves_the_pre_ep05_behavior() {
        // Backward compatibility: an unconfigured host must not suddenly start refusing
        // retrievals it used to be able to perform.
        let store = RetrievalStore::memory();
        let marker = store.store(b"unrestricted", "any-namespace", None).unwrap();
        assert_eq!(
            store.retrieve_authorized(&marker.hash, "any-namespace", &[], None),
            RetrievalOutcome::Found(b"unrestricted".to_vec())
        );
    }

    #[test]
    fn an_oversized_restore_is_refused_and_never_truncated() {
        // Bounded retrieval returns the original whole or not at all. A truncated JSON row handed
        // back as the original would corrupt the recovered context silently.
        let store = RetrievalStore::memory();
        let original = b"{\"row\":1,\"payload\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}";
        let marker = store.store(original, "default", None).unwrap();

        let outcome = store.retrieve_authorized(&marker.hash, "default", &[], Some(10));
        assert_eq!(
            outcome,
            RetrievalOutcome::OverBudget {
                bytes: original.len(),
                limit_bytes: 10,
            },
            "an over-budget restore must refuse, not return a prefix"
        );

        // Exactly at the limit is allowed: the bound is inclusive.
        assert_eq!(
            store.retrieve_authorized(&marker.hash, "default", &[], Some(original.len())),
            RetrievalOutcome::Found(original.to_vec())
        );
    }

    #[test]
    fn a_budget_applies_after_authorization_not_before() {
        // Order matters for what leaks: an unauthorized caller must get `Unauthorized` even when
        // the entry would also have blown the budget, so the budget never discloses size to a
        // caller who has no right to read the entry.
        let store = RetrievalStore::memory();
        let marker = store
            .store(b"a fairly large private payload", "other", None)
            .unwrap();
        let allowed = vec!["mine".to_string()];
        assert_eq!(
            store.retrieve_authorized(&marker.hash, "other", &allowed, Some(1)),
            RetrievalOutcome::Unauthorized
        );
    }

    #[test]
    fn open_rejects_sqlite_backend_as_a_clear_config_error() {
        // `RetrievalStore` isn't `Debug` (it holds a `Mutex`), so assert via `Result::err`
        // rather than `unwrap_err`.
        let err = RetrievalStore::open("sqlite", "sha256", None)
            .err()
            .unwrap();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
    }

    #[test]
    fn open_rejects_blake3_hash_algorithm_as_a_clear_config_error() {
        let err = RetrievalStore::open("filesystem", "blake3", None)
            .err()
            .unwrap();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
    }

    #[test]
    fn open_accepts_memory_and_filesystem_with_sha256() {
        assert!(RetrievalStore::open("memory", "sha256", None).is_ok());
        assert!(RetrievalStore::open("filesystem", "sha256", Some(temp_root("open_ok"))).is_ok());
    }

    #[test]
    fn unsafe_namespace_is_rejected_by_store_and_missing_from_retrieve() {
        let store = RetrievalStore::memory();
        assert!(store.store(b"data", "../escape", None).is_err());
        assert_eq!(
            store.retrieve("deadbeef", "../escape"),
            RetrievalOutcome::Missing
        );
    }

    #[test]
    fn parses_all_supported_retrieval_reference_forms() {
        let hash = "A".repeat(64);
        let raw = parse_retrieval_reference(&hash).unwrap();
        assert_eq!(raw.hash, "a".repeat(64));
        assert_eq!(raw.namespace, None);

        let legacy = parse_retrieval_reference(&format!(
            "[tokenfold:retrieve hash={hash} alg=sha256 namespace=project bytes=1]"
        ))
        .unwrap();
        assert_eq!(legacy.namespace.as_deref(), Some("project"));

        let json = parse_retrieval_reference(&format!(
            r#"{{"$tf_ref":{{"hash":"{hash}","alg":"sha256","namespace":"project"}}}}"#
        ))
        .unwrap();
        assert_eq!(json, legacy);
    }

    #[test]
    fn rejects_malformed_retrieval_references() {
        assert!(parse_retrieval_reference("deadbeef").is_err());
        assert!(
            parse_retrieval_reference(&format!(
                "[tokenfold:retrieve hash={} alg=blake3]",
                "a".repeat(64)
            ))
            .is_err()
        );
        assert!(
            parse_retrieval_reference(&format!(
                r#"{{"$tf_ref":{{"hash":"{}","namespace":"../escape"}}}}"#,
                "a".repeat(64)
            ))
            .is_err()
        );
    }
}
