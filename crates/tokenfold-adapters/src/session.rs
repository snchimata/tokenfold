//! A trusted session ledger for append-only observation commits.
//!
//! # Why this exists
//!
//! The observation path is stateless: on every request it sees the host's whole
//! transcript and rewrites whatever tool results are still eligible. That is enough
//! to save tokens, but it is *not* enough to promise cross-turn prefix stability,
//! because the proxy cannot tell these three situations apart:
//!
//! 1. the host replayed the original result (safe to fold again), or
//! 2. the host committed the transformed observation and is replaying the proxy's
//!    own output back (folding that again would fold a frame inside a frame), or
//! 3. the host rewrote history on its own (out of contract entirely).
//!
//! A ledger that remembers which observation bodies *this session* already emitted
//! turns (1) and (2) apart, so the proxy can refuse to re-fold committed work and
//! can say, from evidence, that a later turn re-emitted byte-identical
//! observations. Situation (3) is still refused: the ledger only ever recognizes
//! content this proxy itself produced.
//!
//! # Trust boundary
//!
//! A session id is *supplied by the host* and is therefore untrusted input. It is
//! only ever used as an opaque key and never logged verbatim. By default commitments are
//! process-local. `open_persistent` opts into an exclusively locked, bounded snapshot of
//! SHA-256 session/content fingerprints: no raw transcript or session id is written.
//! Corrupt, future-dated or incompatible snapshots refuse startup. A failed snapshot write
//! clears trust and stops new commitments rather than claiming durability.
//! This is observation idempotence, not history compaction or provider cache qualification.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokenfold_core::retrieval_store::{hex_sha256, hex_sha256_checked};
use tokenfold_core::transforms::json::write_json_to_limited_checked;
use tokenfold_core::{
    Preset, Representation,
    budget::{RolePolicy, SizeThresholds},
};

use crate::AdapterFormat;
use serde_json::Value;

const MAX_COMMITMENTS: usize = 256;
const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
const SNAPSHOT_SYNC_HEADROOM: Duration = Duration::from_millis(10);

/// Only use a provider conversation ID or the first visible tool call, never display text
/// or a previous-response ID (which changes from one turn to the next).
#[doc(hidden)]
pub fn provider_lineage_anchor<'a>(
    format: AdapterFormat,
    request: &'a Value,
    expired: &dyn Fn() -> bool,
) -> Option<(&'static str, &'a str)> {
    let usable = |id: &'a Value| {
        id.as_str().filter(|id| {
            (16..=256).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    };
    if expired() {
        return None;
    }
    if format == AdapterFormat::OpenAiResponses
        && let Some(conversation) = request.get("conversation")
    {
        let id = if conversation.is_object() {
            &conversation["id"]
        } else {
            conversation
        };
        return usable(id).map(|id| ("conversation", id));
    }
    let items = match format {
        AdapterFormat::OpenAiResponses => request["input"].as_array()?,
        AdapterFormat::OpenAiChat | AdapterFormat::AnthropicMessages => {
            request["messages"].as_array()?
        }
        _ => return None,
    };
    for item in items {
        if expired() {
            return None;
        }
        if format == AdapterFormat::OpenAiResponses {
            if crate::responses_output_type_for_call(item).is_some() {
                return usable(&item["call_id"]).map(|id| ("call", id));
            }
        } else if item["role"] == "assistant" {
            if format == AdapterFormat::OpenAiChat {
                if let Some(call) = item["tool_calls"]
                    .as_array()
                    .and_then(|calls| calls.first())
                {
                    return usable(&call["id"]).map(|id| ("call", id));
                }
            } else if let Some(parts) = item["content"].as_array() {
                for part in parts {
                    if expired() {
                        return None;
                    }
                    if part["type"] == "tool_use" {
                        return usable(&part["id"]).map(|id| ("call", id));
                    }
                }
            }
        }
    }
    None
}

/// FNV-1a 64. A stable, dependency-free content fingerprint.
///
/// Kept for API compatibility. Actual commitments now use full SHA-256 fingerprints.
pub fn digest(content: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// Whether this request may be told anything about cross-turn stability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTrust {
    /// No usable session id, or the session is unknown or expired. The caller must not
    /// claim prefix stability and must not treat anything as committed.
    Untrusted,
    /// A live session this proxy has folded for before.
    Trusted,
}

/// Portable lossless observation settings, never caller IDs, request bodies, secrets or paths.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ObservationPin {
    pub(crate) preset: Preset,
    pub(crate) representation: Option<Representation>,
    pub(crate) target_tokens: Option<usize>,
    pub(crate) reserve_output_tokens: usize,
    pub(crate) thresholds: SizeThresholds,
    pub(crate) roles: RolePolicy,
    pub(crate) disabled: Vec<String>,
    pub(crate) min_content_bytes: usize,
}

enum CommitMode<'a> {
    Ordinary,
    Required,
    Pinned(&'a ObservationPin),
    Replay {
        expected: &'a BTreeSet<String>,
        replacement: &'a BTreeSet<String>,
        pin: &'a ObservationPin,
    },
}

#[derive(Debug, Default)]
struct State {
    /// SHA-256 session key -> the digests this session has already been sent.
    committed: HashMap<String, BTreeSet<String>>,
    /// SHA-256 session key -> when it was last written, for the TTL sweep.
    last_seen: HashMap<String, Instant>,
    pins: HashMap<String, ObservationPin>,
    persistence_failed: bool,
}

/// Remembers which observation bodies each session has already been sent.
#[derive(Debug)]
pub struct SessionLedger {
    ttl: Duration,
    max_sessions: usize,
    state: Mutex<State>,
    persistence: Option<Persistence>,
    pub(crate) recompression_cache: crate::recompression_cache::RecompressionCache,
}

impl SessionLedger {
    /// A ledger that forgets a session after `ttl` and holds at most `max_sessions`.
    ///
    /// Both bounds are fail-closed: an unbounded map keyed by a host-supplied id is a
    /// memory-growth lever, and a commitment outliving its session would be a claim
    /// about a conversation this proxy no longer has.
    pub fn new(ttl: Duration, max_sessions: usize) -> Self {
        Self {
            ttl,
            max_sessions,
            state: Mutex::new(State::default()),
            persistence: None,
            recompression_cache: crate::recompression_cache::RecompressionCache::new(ttl),
        }
    }

    /// Host opt-in persistence. One process owns the file; shared writers are refused.
    pub fn open_persistent(
        path: impl Into<PathBuf>,
        ttl: Duration,
        max_sessions: usize,
    ) -> Result<Self, String> {
        let persistence = Persistence::open(path.into())?;
        let state = persistence.load(ttl, max_sessions)?;
        Ok(Self {
            ttl,
            max_sessions,
            state: Mutex::new(state),
            persistence: Some(persistence),
            recompression_cache: crate::recompression_cache::RecompressionCache::new(ttl),
        })
    }

    /// Opt in to a private on-disk cache of lossless unit results. It is not the ledger.
    pub fn with_recompression_cache_dir(
        mut self,
        directory: &std::path::Path,
    ) -> std::io::Result<Self> {
        self.recompression_cache = self.recompression_cache.with_disk(directory)?;
        Ok(self)
    }

    pub(crate) fn recompression_scope(&self, id: Option<&str>) -> Option<String> {
        if self.ttl.is_zero() || self.max_sessions == 0 {
            return None;
        }
        session_key(id)
    }

    /// The trust level for `session_id`, sweeping expired sessions first.
    pub fn trust(&self, session_id: Option<&str>, now: Instant) -> SessionTrust {
        let Some(id) = session_key(session_id) else {
            return SessionTrust::Untrusted;
        };
        let mut state = self.state.lock().expect("session ledger mutex poisoned");
        self.sweep(&mut state, now);
        if state.committed.contains_key(&id) {
            SessionTrust::Trusted
        } else {
            SessionTrust::Untrusted
        }
    }

    /// True when this exact content was already emitted for this session.
    ///
    /// An expired or unknown session is `false`. This read does not refresh or sweep sessions.
    pub fn is_committed(&self, session_id: Option<&str>, content: &str, now: Instant) -> bool {
        let Some(id) = session_key(session_id) else {
            return false;
        };
        let state = self.state.lock().expect("session ledger mutex poisoned");
        self.live_digests(&state, &id, now)
            .is_some_and(|set| set.contains(&hex_sha256(content.as_bytes())))
    }

    // A missed deadline or busy ledger is not proof that a previous body was uncommitted.
    pub(crate) fn is_committed_until(
        &self,
        session_id: Option<&str>,
        content: &str,
        now: Instant,
        expired: &dyn Fn() -> bool,
    ) -> Option<bool> {
        if expired() {
            return None;
        }
        let Some(id) = session_key(session_id) else {
            return Some(false);
        };
        let state = self.state.try_lock().ok()?;
        let Some(digests) = self.live_digests(&state, &id, now) else {
            return (!expired()).then_some(false);
        };
        Some(digests.contains(&hex_sha256_checked(content.as_bytes(), expired)?))
    }

    /// Record the observation bodies this session has just been sent.
    ///
    /// Call this only with content the proxy itself emitted and verified. A session
    /// that has never been seen is created here; that is what makes the *next*
    /// request `Trusted`.
    pub fn commit(&self, session_id: Option<&str>, emitted: &[String], now: Instant) {
        self.commit_inner(session_id, emitted, now, None, CommitMode::Ordinary);
    }

    // Checks the deadline before publication. Individual filesystem calls are synchronous.
    pub(crate) fn commit_until(
        &self,
        session_id: Option<&str>,
        emitted: &[String],
        now: Instant,
        expires_with_headroom: &dyn Fn(Duration) -> bool,
    ) -> bool {
        self.commit_inner(
            session_id,
            emitted,
            now,
            Some(expires_with_headroom),
            CommitMode::Ordinary,
        )
    }

    pub(crate) fn commit_required_until(
        &self,
        session_id: &str,
        emitted: &[String],
        now: Instant,
        deadline: Option<&dyn Fn(Duration) -> bool>,
    ) -> bool {
        self.commit_inner(
            Some(session_id),
            emitted,
            now,
            deadline,
            CommitMode::Required,
        )
    }

    /// Read a live pin without renewing its lifetime. None is an unavailable read,
    /// distinct from an available ledger that has not pinned this session yet.
    pub(crate) fn observation_pin(
        &self,
        id: &str,
        now: Instant,
        expired: Option<&dyn Fn() -> bool>,
    ) -> Option<Option<ObservationPin>> {
        let Some(id) = session_key(Some(id)) else {
            return Some(None);
        };
        let state = if let Some(expired) = expired {
            if expired() {
                return None;
            }
            self.state.try_lock().ok()?
        } else {
            self.state.lock().ok()?
        };
        if state.persistence_failed || expired.is_some_and(|expired| expired()) {
            return None;
        }
        Some(
            self.live_digests(&state, &id, now)
                .and_then(|_| state.pins.get(&id))
                .cloned(),
        )
    }

    pub(crate) fn commit_pinned(
        &self,
        session_id: Option<&str>,
        emitted: &[String],
        pin: &ObservationPin,
        now: Instant,
        deadline: Option<&dyn Fn(Duration) -> bool>,
    ) -> bool {
        self.commit_inner(session_id, emitted, now, deadline, CommitMode::Pinned(pin))
    }

    pub(crate) fn replay_snapshot(
        &self,
        session_id: &str,
        now: Instant,
        expired: &dyn Fn() -> bool,
    ) -> Option<(BTreeSet<String>, Option<ObservationPin>)> {
        if self.ttl.is_zero() {
            return None;
        }
        let id = session_key(Some(session_id))?;
        let state = self.state.try_lock().ok()?;
        if state.persistence_failed || expired() {
            return None;
        }
        Some(self.live_digests(&state, &id, now).map_or_else(
            || (BTreeSet::new(), None),
            |digests| (digests.clone(), state.pins.get(&id).cloned()),
        ))
    }

    #[doc(hidden)]
    pub fn replay_has_live_commitment(&self, session_id: &str, now: Instant) -> Option<bool> {
        let id = session_key(Some(session_id))?;
        let state = self.state.try_lock().ok()?;
        if state.persistence_failed {
            return None;
        }
        Some(
            self.live_digests(&state, &id, now)
                .is_some_and(|digests| !digests.is_empty()),
        )
    }

    pub(crate) fn replay_snapshot_matches(
        &self,
        session_id: &str,
        expected: &BTreeSet<String>,
        now: Instant,
    ) -> bool {
        let Some(id) = session_key(Some(session_id)) else {
            return false;
        };
        self.state.try_lock().is_ok_and(|state| {
            !state.persistence_failed && self.live_digests(&state, &id, now) == Some(expected)
        })
    }

    pub(crate) fn commit_replay(
        &self,
        session_id: &str,
        expected: &BTreeSet<String>,
        replacement: &BTreeSet<String>,
        pin: &ObservationPin,
        now: Instant,
        deadline: Option<&dyn Fn(Duration) -> bool>,
    ) -> bool {
        self.commit_inner(
            Some(session_id),
            &[],
            now,
            deadline,
            CommitMode::Replay {
                expected,
                replacement,
                pin,
            },
        )
    }

    fn commit_inner(
        &self,
        session_id: Option<&str>,
        emitted: &[String],
        now: Instant,
        deadline: Option<&dyn Fn(Duration) -> bool>,
        mode: CommitMode<'_>,
    ) -> bool {
        let (proposal, required, replay) = match mode {
            CommitMode::Ordinary => (None, false, None),
            CommitMode::Required => (None, true, None),
            CommitMode::Pinned(pin) => (Some(pin), false, None),
            CommitMode::Replay {
                expected,
                replacement,
                pin,
            } => {
                if self.ttl.is_zero()
                    || replacement.is_empty()
                    || replacement.len() > MAX_COMMITMENTS
                {
                    return false;
                }
                (Some(pin), true, Some((expected, replacement)))
            }
        };
        let expires_with_headroom = |headroom| deadline.is_some_and(|check| check(headroom));
        let expired = || expires_with_headroom(Duration::ZERO);
        if expired() {
            return false;
        }
        let Some(id) = session_key(session_id) else {
            return !required;
        };
        let mut state = if deadline.is_some() {
            let Ok(state) = self.state.try_lock() else {
                return false;
            };
            state
        } else {
            self.state.lock().expect("session ledger mutex poisoned")
        };
        let mut stale = Vec::new();
        let mut oldest: Option<(&String, Instant)> = None;
        for (key, &time) in &state.last_seen {
            if expired() {
                return false;
            }
            if now.saturating_duration_since(time) > self.ttl {
                stale.push(key.clone());
            } else if oldest.is_none_or(|(_, oldest)| time < oldest) {
                oldest = Some((key, time));
            }
        }
        if (state.persistence_failed && (proposal.is_some() || required))
            || (required && (self.max_sessions == 0 || (emitted.is_empty() && replay.is_none())))
        {
            return false;
        }
        if state.persistence_failed
            || (emitted.is_empty() && proposal.is_none())
            || self.max_sessions == 0
        {
            if expired() {
                return false;
            }
            Self::forget(&mut state, stale);
            return true;
        }
        let existing = self.live_digests(&state, &id, now);
        if let Some((expected, _)) = replay
            && !existing.map_or_else(|| expected.is_empty(), |current| current == expected)
        {
            return false;
        }
        let live_pin = existing.and_then(|_| state.pins.get(&id));
        if let (Some(current), Some(proposed)) = (live_pin, proposal)
            && current != proposed
        {
            // Another request established the policy after this request read its pin.
            return false;
        }
        // A no-op replay of a known digest-only session must not migrate its
        // snapshot or refresh its TTL. It can pin on its next actual rewrite.
        if replay.is_none() && emitted.is_empty() && existing.is_some() {
            return true;
        }
        let pin = live_pin.or(proposal).cloned();
        let mut digests = match replay {
            Some((_, replacement)) => replacement.clone(),
            None => existing.cloned().unwrap_or_default(),
        };
        let evicted = if existing.is_none()
            && state.committed.len().saturating_sub(stale.len()) >= self.max_sessions
        {
            oldest.map(|(key, _)| key.clone())
        } else {
            None
        };
        for content in emitted {
            if !required && digests.len() >= MAX_COMMITMENTS {
                break;
            }
            let hash = if deadline.is_some() {
                let Some(hash) = hex_sha256_checked(content.as_bytes(), &expired) else {
                    return false;
                };
                hash
            } else {
                hex_sha256(content.as_bytes())
            };
            digests.insert(hash);
            if digests.len() > MAX_COMMITMENTS {
                return false;
            }
        }
        if expired() {
            return false;
        }
        if let Some(persistence) = &self.persistence {
            let update = SnapshotUpdate {
                id: &id,
                digests: &digests,
                evicted: evicted.as_deref(),
                pin: pin.as_ref(),
            };
            match persistence.save(&state, self.ttl, now, Some(update), &expires_with_headroom) {
                Ok(true) => {}
                Ok(false) => return false,
                Err(_) => {
                    state.committed.clear();
                    state.last_seen.clear();
                    state.pins.clear();
                    state.persistence_failed = true;
                    return !required && proposal.is_none() && !expired();
                }
            }
        }
        if let Some(evicted) = evicted {
            stale.push(evicted);
        }
        Self::forget(&mut state, stale);
        if let Some(pin) = pin {
            state.pins.insert(id.clone(), pin);
        }
        state.committed.insert(id.clone(), digests);
        state.last_seen.insert(id, now);
        true
    }

    fn live_digests<'a>(
        &self,
        state: &'a State,
        id: &str,
        now: Instant,
    ) -> Option<&'a BTreeSet<String>> {
        let last = *state.last_seen.get(id)?;
        if now.saturating_duration_since(last) > self.ttl {
            return None;
        }
        state.committed.get(id)
    }

    /// Drops sessions idle for longer than the TTL, and drops a session's contents
    /// once it goes, so an expired id can never come back trusted.
    fn sweep(&self, state: &mut State, now: Instant) {
        let ttl = self.ttl;
        let expired: Vec<String> = state
            .last_seen
            .iter()
            .filter(|(_, at)| now.saturating_duration_since(**at) > ttl)
            .map(|(id, _)| id.clone())
            .collect();
        Self::forget(state, expired);
    }

    fn forget(state: &mut State, ids: Vec<String>) {
        for id in ids {
            state.committed.remove(&id);
            state.last_seen.remove(&id);
            state.pins.remove(&id);
        }
    }

    /// The number of live sessions.
    pub fn len(&self) -> usize {
        self.state
            .lock()
            .expect("session ledger mutex poisoned")
            .committed
            .len()
    }

    /// True when no session is live.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn session_key(id: Option<&str>) -> Option<String> {
    id.map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 4096)
        .map(|id| hex_sha256(id.as_bytes()))
}

#[derive(Debug)]
struct Persistence {
    path: PathBuf,
    _lock: File,
}

impl Drop for Persistence {
    fn drop(&mut self) {
        // A concurrent fork can retain the open-file description until exec.
        // Ownership ends with this ledger, not the last inherited descriptor.
        let _ = self._lock.unlock();
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<D = BTreeSet<String>, P = ObservationPin> {
    schema_version: u32,
    written_at_ms: u64,
    sessions: BTreeMap<String, PersistedSession<D, P>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedSession<D, P> {
    committed_at_ms: u64,
    expires_at_ms: u64,
    digests: D,
    #[serde(skip_serializing_if = "Option::is_none")]
    pin: Option<P>,
}

#[derive(Clone, Copy)]
struct SnapshotUpdate<'a> {
    id: &'a str,
    digests: &'a BTreeSet<String>,
    evicted: Option<&'a str>,
    pin: Option<&'a ObservationPin>,
}

fn snapshot_session<'a>(
    digests: &'a BTreeSet<String>,
    pin: Option<&'a ObservationPin>,
    ttl: Duration,
    age: Duration,
    wall: u64,
) -> PersistedSession<&'a BTreeSet<String>, &'a ObservationPin> {
    PersistedSession {
        committed_at_ms: wall.saturating_sub(age.as_millis().min(u64::MAX as u128) as u64),
        expires_at_ms: wall
            .saturating_add(ttl.saturating_sub(age).as_millis().min(u64::MAX as u128) as u64),
        digests,
        pin,
    }
}

fn unix_ms() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .map_err(|e| e.to_string())
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Persistence {
    fn open(path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let lock_path = path.with_extension("ledger-lock");
        if lock_path == path {
            return Err("snapshot path conflicts with lock path".into());
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)
            .map_err(|e| e.to_string())?;
        lock.try_lock()
            .map_err(|_| "observation ledger already owned by another process".to_string())?;
        Ok(Self { path, _lock: lock })
    }

    fn load(&self, ttl: Duration, max_sessions: usize) -> Result<State, String> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
            Err(e) => return Err(e.to_string()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_SNAPSHOT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_SNAPSHOT_BYTES {
            return Err("observation snapshot too large".into());
        }
        let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let wall = unix_ms()?;
        if !matches!(snapshot.schema_version, 1 | 2)
            || snapshot.written_at_ms > wall
            || snapshot.sessions.len() > max_sessions
        {
            return Err("incompatible, future-dated or over-capacity observation snapshot".into());
        }
        let now = Instant::now();
        let mut state = State::default();
        for (id, session) in snapshot.sessions {
            if !valid_hash(&id)
                || (session.digests.is_empty() && session.pin.is_none())
                || session.digests.len() > MAX_COMMITMENTS
                || session.digests.iter().any(|hash| !valid_hash(hash))
            {
                return Err("invalid observation snapshot fingerprints".into());
            }
            if session.pin.as_ref().is_some_and(|pin| {
                snapshot.schema_version != 2
                    || pin.disabled.len() > 256
                    || pin
                        .disabled
                        .iter()
                        .any(|id| tokenfold_core::modes::validate_compressor_id(id, true).is_err())
            }) {
                return Err("invalid observation policy pin".into());
            }
            if session.committed_at_ms > snapshot.written_at_ms
                || session.expires_at_ms < session.committed_at_ms
            {
                return Err("invalid observation snapshot lifetime".into());
            }
            if session.expires_at_ms <= wall {
                continue;
            }
            let remaining = Duration::from_millis(session.expires_at_ms - wall)
                .min(ttl.saturating_sub(Duration::from_millis(wall - session.committed_at_ms)));
            if remaining.is_zero() {
                continue;
            }
            let last = now
                .checked_sub(ttl.saturating_sub(remaining))
                .ok_or("invalid snapshot lifetime")?;
            state.last_seen.insert(id.clone(), last);
            if let Some(pin) = session.pin {
                state.pins.insert(id.clone(), pin);
            }
            state.committed.insert(id, session.digests);
        }
        Ok(state)
    }

    // Prepare the prospective snapshot without changing either authoritative state.
    fn save(
        &self,
        state: &State,
        ttl: Duration,
        now: Instant,
        update: Option<SnapshotUpdate<'_>>,
        expires_with_headroom: &dyn Fn(Duration) -> bool,
    ) -> Result<bool, String> {
        // Budget for blocking sync; this is not a filesystem latency guarantee.
        let staging_expired = || expires_with_headroom(SNAPSHOT_SYNC_HEADROOM);
        let expired = || expires_with_headroom(Duration::ZERO);
        let wall = unix_ms()?;
        let mut sessions = BTreeMap::new();
        for (id, digests) in &state.committed {
            if staging_expired() {
                return Ok(false);
            }
            let age = now.saturating_duration_since(state.last_seen[id]);
            if age <= ttl
                && !update.is_some_and(|new| new.id == id || new.evicted == Some(id.as_str()))
            {
                sessions.insert(
                    id.clone(),
                    snapshot_session(digests, state.pins.get(id), ttl, age, wall),
                );
            }
        }
        if let Some(new) = update {
            sessions.insert(
                new.id.into(),
                snapshot_session(new.digests, new.pin, ttl, Duration::ZERO, wall),
            );
        }
        let snapshot = Snapshot {
            schema_version: if sessions.values().any(|session| session.pin.is_some()) {
                2
            } else {
                1
            },
            written_at_ms: wall,
            sessions,
        };
        if staging_expired() {
            return Ok(false);
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temporary = self.path.with_extension(format!(
            "ledger-next-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        let mut staged = BufWriter::with_capacity(64 * 1024, file);
        let written = (|| -> Result<bool, String> {
            if !write_json_to_limited_checked(
                &snapshot,
                MAX_SNAPSHOT_BYTES as usize,
                &mut staged,
                staging_expired,
            )
            .map_err(|e| e.to_string())?
            {
                if staging_expired() {
                    return Ok(false);
                }
                return Err("observation snapshot too large".into());
            }
            staged.flush().map_err(|e| e.to_string())?;
            if staging_expired() {
                return Ok(false);
            }
            staged.get_ref().sync_all().map_err(|e| e.to_string())?;
            Ok(!expired())
        })();
        // Don't flush pending bytes from Drop if the deadline or size limit refused them.
        let (file, _) = staged.into_parts();
        drop(file);
        let result = written.and_then(|ready| {
            if !ready || expired() {
                return Ok(false);
            }
            std::fs::rename(&temporary, &self.path)
                .map(|()| true)
                .map_err(|e| e.to_string())
        });
        if !matches!(result, Ok(true)) {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contextual_replay_commit_has_one_concurrent_winner_and_does_not_partially_fill_capacity() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 2);
        let pin = ObservationPin {
            preset: Preset::Balanced,
            representation: Some(Representation::Json),
            target_tokens: None,
            reserve_output_tokens: 0,
            thresholds: SizeThresholds::default(),
            roles: RolePolicy::default(),
            disabled: Vec::new(),
            min_content_bytes: 0,
        };
        let now = Instant::now();
        let scope = "gemini-test";
        let baseline = BTreeSet::from([hex_sha256(b"frontier-1")]);
        let disabled = SessionLedger::new(Duration::ZERO, 2);
        assert!(disabled.replay_snapshot(scope, now, &|| false).is_none());
        assert!(!disabled.commit_replay(scope, &BTreeSet::new(), &baseline, &pin, now, None));
        assert!(ledger.commit_replay(scope, &BTreeSet::new(), &baseline, &pin, now, None));
        let over_capacity = (0..=MAX_COMMITMENTS)
            .map(|slot| hex_sha256(slot.to_string().as_bytes()))
            .collect();
        assert!(!ledger.commit_replay(scope, &baseline, &over_capacity, &pin, now, None));
        assert_eq!(
            ledger.replay_snapshot(scope, now, &|| false).unwrap().0,
            baseline
        );

        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            let (ledger, pin, barrier, expected) = (&ledger, &pin, &barrier, &baseline);
            let contender = |label: &'static [u8]| {
                threads.spawn(move || {
                    barrier.wait();
                    let next = BTreeSet::from([hex_sha256(label)]);
                    (
                        ledger.commit_replay(scope, expected, &next, pin, now, None),
                        next,
                    )
                })
            };
            let one = contender(b"frontier-a");
            let two = contender(b"frontier-b");
            let [(won_a, a), (won_b, b)] = [one.join().unwrap(), two.join().unwrap()];
            assert_ne!(won_a, won_b);
            let winner = if won_a { a } else { b };
            assert_eq!(
                ledger.replay_snapshot(scope, now, &|| false).unwrap().0,
                winner
            );
            assert!(!ledger.replay_snapshot_matches(scope, expected, now));
            assert!(ledger.replay_snapshot_matches(scope, &winner, now));
        });
    }

    #[test]
    fn first_observation_pin_wins_and_is_evicted_with_its_commitments() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 1);
        let now = Instant::now();
        let pin = ObservationPin {
            preset: Preset::Balanced,
            representation: Some(Representation::Json),
            target_tokens: None,
            reserve_output_tokens: 0,
            thresholds: SizeThresholds::default(),
            roles: RolePolicy::default(),
            disabled: Vec::new(),
            min_content_bytes: 0,
        };
        let competitor = ObservationPin {
            representation: Some(Representation::Folded),
            ..pin.clone()
        };
        assert_eq!(ledger.observation_pin("one", now, None), Some(None));
        assert!(!ledger.commit_pinned(Some("one"), &[], &competitor, now, Some(&|_| true)));
        assert_eq!(ledger.observation_pin("one", now, None), Some(None));
        assert!(ledger.commit_pinned(Some("one"), &["verified".into()], &pin, now, None));
        assert!(!ledger.commit_pinned(Some("one"), &["loser".into()], &competitor, now, None));
        assert_eq!(ledger.observation_pin("one", now, None), Some(Some(pin)));
        assert!(ledger.is_committed(Some("one"), "verified", now));
        assert!(!ledger.is_committed(Some("one"), "loser", now));
        assert!(ledger.commit_pinned(Some("two"), &[], &competitor, now, None));
        assert_eq!(ledger.observation_pin("one", now, None), Some(None));
        assert_eq!(
            ledger.observation_pin("two", now, None),
            Some(Some(competitor))
        );
        assert!(!ledger.is_committed(Some("one"), "verified", now));
    }

    #[test]
    fn provider_lineage_uses_conversation_or_the_first_visible_tool_call() {
        use serde_json::json;

        let anchor = "tool_0123456789abcdef";
        let later = "tool_fedcba9876543210";
        for (format, value) in [
            (
                AdapterFormat::OpenAiChat,
                json!({"messages":[
                {"role":"user","content":anchor},
                {"role":"assistant","tool_calls":[{"id":anchor}]},
                {"role":"assistant","tool_calls":[{"id":later}]}]}),
            ),
            (
                AdapterFormat::AnthropicMessages,
                json!({"messages":[
                {"role":"user","content":[{"type":"tool_result","tool_use_id":later}]},
                {"role":"assistant","content":[{"type":"tool_use","id":anchor}]}]}),
            ),
            (
                AdapterFormat::OpenAiResponses,
                json!({"previous_response_id":later,"input":[
                {"type":"function_call","call_id":anchor},{"type":"function_call","call_id":later}]}),
            ),
            (
                AdapterFormat::OpenAiResponses,
                json!({"previous_response_id":later,"input":[
                {"type":"custom_tool_call","call_id":anchor},{"type":"function_call","call_id":later}]}),
            ),
        ] {
            assert_eq!(
                provider_lineage_anchor(format, &value, &|| false),
                Some(("call", anchor))
            );
            assert!(provider_lineage_anchor(format, &value, &|| true).is_none());
        }
        let responses =
            json!({"conversation":{"id":anchor},"previous_response_id":later,"input":[]});
        assert_eq!(
            provider_lineage_anchor(AdapterFormat::OpenAiResponses, &responses, &|| false),
            Some(("conversation", anchor))
        );
        let previous =
            json!({"previous_response_id":anchor,"input":[{"role":"user","content":anchor}]});
        assert!(
            provider_lineage_anchor(AdapterFormat::OpenAiResponses, &previous, &|| false).is_none()
        );
        let short = json!({"messages":[{"role":"assistant","tool_calls":[{"id":"call_1"}]}]});
        assert!(provider_lineage_anchor(AdapterFormat::OpenAiChat, &short, &|| false).is_none());
    }

    #[test]
    #[ignore = "manual snapshot and disk latency probe; run alone in release mode"]
    fn persistent_commit_deadline_probe() {
        let root = std::env::temp_dir().join(format!(
            "tf-ledger-timing-{}-{}",
            std::process::id(),
            unix_ms().unwrap()
        ));
        let path = root.join("session.json");
        let scratch = root.join("disk-probe.json");
        let ttl = Duration::from_secs(60);
        for (sessions, per_session) in [(8, 8), (128, 32), (512, 64), (1024, 64), (1024, 256)] {
            let ledger = SessionLedger::open_persistent(&path, ttl, sessions + 1).unwrap();
            let now = Instant::now();
            {
                let mut state = ledger.state.lock().unwrap();
                state.committed.clear();
                state.last_seen.clear();
                for i in 0..sessions {
                    let id = hex_sha256(format!("synthetic-{i}").as_bytes());
                    let digests = (0..per_session)
                        .map(|j| format!("{:064x}", i * per_session + j))
                        .collect();
                    state.committed.insert(id.clone(), digests);
                    state.last_seen.insert(id, now);
                }
                assert!(
                    ledger
                        .persistence
                        .as_ref()
                        .unwrap()
                        .save(&state, ttl, now, None, &|_| false)
                        .unwrap()
                );
            }
            let mut elapsed_us = [0; 3];
            let mut accepted = 0;
            for elapsed in &mut elapsed_us {
                let started = Instant::now();
                accepted += usize::from(ledger.commit_until(
                    Some("probe"),
                    &["synthetic outgoing text".into()],
                    started,
                    &|headroom| started.elapsed() >= Duration::from_millis(25) - headroom,
                ));
                *elapsed = started.elapsed().as_micros();
            }
            let bytes = std::fs::read(&path).unwrap();
            let file = File::create(&scratch).unwrap();
            (&file).write_all(&bytes).unwrap();
            let started = Instant::now();
            file.sync_all().unwrap();
            let sync_us = started.elapsed().as_micros();
            drop(file);
            drop(ledger);
            let reopened = SessionLedger::open_persistent(&path, ttl, sessions + 1).unwrap();
            assert_eq!(
                reopened.is_committed(Some("probe"), "synthetic outgoing text", Instant::now()),
                accepted > 0
            );
            println!(
                "sessions={sessions}, fingerprints_per_session={per_session}, snapshot_bytes={}, commit_us={elapsed_us:?}, accepted={accepted}/3, independent_sync_us={sync_us}",
                bytes.len()
            );
            drop(reopened);
        }
        std::fs::remove_file(scratch).unwrap();
        std::fs::remove_file(path.with_extension("ledger-lock")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn persistent_commit_refuses_insufficient_sync_headroom_without_losing_trust() {
        let root = std::env::temp_dir().join(format!(
            "tf-ledger-headroom-{}-{}",
            std::process::id(),
            unix_ms().unwrap()
        ));
        let path = root.join("session.json");
        let ttl = Duration::from_secs(60);
        let ledger = SessionLedger::open_persistent(&path, ttl, 1).unwrap();
        ledger.commit(Some("prior"), &["sent".into()], now());
        let prior = std::fs::read(&path).unwrap();
        let accepted = ledger.commit_until(Some("next"), &["not sent".into()], now(), &|margin| {
            // The request's hard deadline is still live, but the file has no sync budget.
            !margin.is_zero()
        });
        let same_snapshot = std::fs::read(&path).unwrap() == prior;
        let prior_trusted = ledger.is_committed(Some("prior"), "sent", now());
        let staging_clean = std::fs::read_dir(&root).unwrap().count() == 2;
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
        assert!(!accepted);
        assert!(same_snapshot && prior_trusted && staging_clean);
    }

    #[test]
    fn expired_disk_stage_does_not_publish_a_snapshot_or_evict() {
        let root = std::env::temp_dir().join(format!(
            "tf-ledger-cancel-{}-{}",
            std::process::id(),
            unix_ms().unwrap()
        ));
        let path = root.join("session.json");
        let ledger = SessionLedger::open_persistent(&path, Duration::from_secs(60), 1).unwrap();
        ledger.commit(Some("prior"), &["sent".into()], Instant::now());
        let original = std::fs::read(&path).unwrap();
        let staging_len = || {
            std::fs::read_dir(&root)
                .unwrap()
                .flatten()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .contains(".ledger-next-")
                })
                .map(|entry| entry.metadata().unwrap().len())
        };
        let disk_polls = std::cell::Cell::new(0);
        let accepted =
            ledger.commit_until(Some("next"), &["not sent".into()], Instant::now(), &|_| {
                if !staging_len().is_some_and(|len| len > 0) {
                    return false;
                }
                disk_polls.set(disk_polls.get() + 1);
                // Expire after the second checkpoint: the buffer and file have both flushed.
                disk_polls.get() >= 2
            });
        let same_snapshot = std::fs::read(&path).unwrap() == original;
        let still_trusted = ledger.is_committed(Some("prior"), "sent", Instant::now());
        let stage_cleaned = staging_len().is_none();
        assert!(
            ledger.commit_until(Some("next"), &["now sent".into()], Instant::now(), &|_| {
                false
            })
        );
        drop(ledger);
        let reopened = SessionLedger::open_persistent(&path, Duration::from_secs(60), 1).unwrap();
        assert!(!reopened.is_committed(Some("prior"), "sent", Instant::now()));
        assert!(reopened.is_committed(Some("next"), "now sent", Instant::now()));
        drop(reopened);
        std::fs::remove_file(path.with_extension("ledger-lock")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
        assert!(
            !accepted,
            "a staged disk write cannot authorize expired output"
        );
        assert!(
            disk_polls.get() >= 2,
            "did not reach the disk-flush checkpoint"
        );
        assert!(same_snapshot && still_trusted && stage_cleaned);
    }

    #[cfg(unix)]
    #[test]
    fn dropping_ledger_releases_lock_with_an_inherited_descriptor() {
        let root = std::env::temp_dir().join(format!(
            "tf-ledger-inherited-{}-{}",
            std::process::id(),
            unix_ms().unwrap()
        ));
        let path = root.join("session.json");
        let ttl = Duration::from_secs(60);
        let ledger = SessionLedger::open_persistent(&path, ttl, 8).unwrap();
        // Model the shared open-file description inherited between fork and exec.
        let inherited = ledger
            .persistence
            .as_ref()
            .unwrap()
            ._lock
            .try_clone()
            .unwrap();
        assert!(SessionLedger::open_persistent(&path, ttl, 8).is_err());
        drop(ledger);
        let reopened = SessionLedger::open_persistent(&path, ttl, 8).unwrap();
        drop(inherited);
        assert!(SessionLedger::open_persistent(&path, ttl, 8).is_err());
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persistent_commitments_survive_restart_without_storing_raw_values() {
        let root = std::env::temp_dir().join(format!(
            "tf-ledger-{}-{}",
            std::process::id(),
            unix_ms().unwrap()
        ));
        let path = root.join("session.json");
        let ttl = Duration::from_secs(60);
        let ledger = SessionLedger::open_persistent(&path, ttl, 8).unwrap();
        assert!(ledger.commit_until(
            Some("private-host-session"),
            &["private-tool-body".into()],
            Instant::now(),
            &|_| false,
        ));
        ledger.commit(
            Some("private-host-session"),
            &["second-body".into()],
            Instant::now(),
        );
        assert!(SessionLedger::open_persistent(&path, ttl, 8).is_err());
        let bytes = std::fs::read_to_string(&path).unwrap();
        assert!(!ledger.commit_until(
            Some("late-session"),
            &["unpublished-body".into()],
            Instant::now(),
            &|_| true,
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        assert!(!bytes.contains("private-host-session"));
        assert!(!bytes.contains("private-tool-body"));
        drop(ledger);
        let loaded = SessionLedger::open_persistent(&path, ttl, 8).unwrap();
        assert_eq!(
            loaded.trust(Some("private-host-session"), Instant::now()),
            SessionTrust::Trusted
        );
        assert!(loaded.is_committed(
            Some("private-host-session"),
            "private-tool-body",
            Instant::now()
        ));
        assert!(loaded.is_committed(Some("private-host-session"), "second-body", Instant::now()));
        assert!(!loaded.is_committed(Some("other-session"), "private-tool-body", Instant::now()));
        drop(loaded);
        let expired = SessionLedger::open_persistent(&path, Duration::ZERO, 8).unwrap();
        assert!(expired.is_empty());
        drop(expired);
        std::fs::write(&path, "corrupt").unwrap();
        assert!(SessionLedger::open_persistent(&path, ttl, 8).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persistence_failure_clears_trust_and_stops_new_commitments() {
        let root = std::env::temp_dir().join(format!(
            "tf-ledger-failure-{}-{}",
            std::process::id(),
            unix_ms().unwrap()
        ));
        let path = root.join("ledger.json");
        let ledger = SessionLedger::open_persistent(&path, Duration::from_secs(60), 8).unwrap();
        std::fs::create_dir(&path).unwrap();
        ledger.commit(Some("s"), &["x".into()], Instant::now());
        assert!(ledger.is_empty());
        assert_eq!(
            ledger.trust(Some("s"), Instant::now()),
            SessionTrust::Untrusted
        );
        std::fs::remove_dir(&path).unwrap();
        ledger.commit(Some("s"), &["y".into()], Instant::now());
        assert!(ledger.is_empty());
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn zero_capacity_and_per_session_limit_are_enforced() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 0);
        ledger.commit(Some("s"), &["x".into()], Instant::now());
        assert!(ledger.is_empty());
        let ledger = SessionLedger::new(Duration::from_secs(60), 1);
        let contents = (0..MAX_COMMITMENTS + 4)
            .map(|i| i.to_string())
            .collect::<Vec<_>>();
        ledger.commit(Some("s"), &contents, Instant::now());
        let state = ledger.state.lock().unwrap();
        assert_eq!(
            state.committed.values().next().unwrap().len(),
            MAX_COMMITMENTS
        );
    }

    fn now() -> Instant {
        Instant::now()
    }

    #[test]
    fn an_absent_or_blank_session_id_is_untrusted_and_commits_nothing() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 8);
        for id in [None, Some(""), Some("   ")] {
            assert_eq!(ledger.trust(id, now()), SessionTrust::Untrusted);
            ledger.commit(id, &["x".to_string()], now());
            assert!(!ledger.is_committed(id, "x", now()));
        }
        assert!(ledger.is_empty(), "a blank id must not create a session");
    }

    #[test]
    fn committing_makes_the_next_request_trusted_and_idempotent() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 8);
        let emitted = vec!["{\"__tf_cols__\":[\"a\"]}".to_string()];
        assert_eq!(ledger.trust(Some("s1"), now()), SessionTrust::Untrusted);
        ledger.commit(Some("s1"), &emitted, now());
        assert_eq!(ledger.trust(Some("s1"), now()), SessionTrust::Trusted);
        assert!(ledger.is_committed(Some("s1"), &emitted[0], now()));
        // A different result in the same session is still uncommitted.
        assert!(!ledger.is_committed(Some("s1"), "{\"a\":1}", now()));
        // And a different session never sees another session's commitments.
        assert!(!ledger.is_committed(Some("s2"), &emitted[0], now()));
    }

    #[test]
    fn timed_commitment_lookup_does_not_wait_on_a_busy_ledger() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 8);
        ledger.commit(Some("s"), &["sent".into()], now());
        let held = ledger.state.lock().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let lookup = ledger.is_committed_until(Some("s"), "sent", now(), &|| false);
                let publication =
                    ledger.commit_until(Some("s"), &["new".into()], now(), &|_| false);
                send.send((lookup, publication)).unwrap();
            });
            let result = receive.recv_timeout(Duration::from_secs(1));
            drop(held);
            assert_eq!(
                result,
                Ok((None, false)),
                "busy is unknown, and must not publish"
            );
        });
        assert_eq!(
            ledger.is_committed_until(Some("s"), "sent", now(), &|| false),
            Some(true)
        );
        assert!(!ledger.is_committed(Some("s"), "new", now()));
    }

    #[test]
    fn timed_observation_keeps_the_baseline_when_session_trust_is_unavailable() {
        use crate::AdapterFormat;
        use crate::observation::{
            Disposition, ObservationPolicy, compress_observations_in_session,
        };
        use tokenfold_core::CompressionPolicy;

        let ledger = SessionLedger::new(Duration::from_secs(60), 8);
        let input = br#"{"model":"gpt-4o","messages":[{"role":"assistant","tool_calls":[{"id":"a","type":"function","function":{"name":"test","arguments":"{}"}}]},{"role":"tool","tool_call_id":"a","content":"{ \"a\" : [ 1, 2, 3 ] }"}]}"#;
        let policy = CompressionPolicy::builder()
            .deadline_ms(5000)
            .build()
            .unwrap();
        let active = ObservationPolicy {
            enabled: true,
            min_content_tokens: 0,
        };
        let held = ledger.state.lock().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let outcome = compress_observations_in_session(
                    AdapterFormat::OpenAiChat,
                    input,
                    &active,
                    &policy,
                    Some((&ledger, Some("s"))),
                )
                .unwrap();
                send.send(outcome).unwrap();
            });
            let result = receive.recv_timeout(Duration::from_secs(1));
            drop(held);
            let outcome = result.expect("observation waited for a busy session ledger");
            assert!(matches!(
                outcome.disposition,
                Disposition::KeptBaseline { .. }
            ));
            assert_eq!(outcome.bytes, input);
        });
        assert!(ledger.is_empty());
    }

    #[test]
    fn interrupted_commitment_hashing_does_not_publish_or_evict() {
        let ledger = SessionLedger::new(Duration::from_secs(60), 1);
        let start = now();
        ledger.commit(Some("live"), &["sent".into()], start);
        let body = "x".repeat(128 * 1024);
        let polls = std::cell::Cell::new(0);
        assert!(
            !ledger.commit_until(Some("new"), std::slice::from_ref(&body), start, &|_| {
                polls.set(polls.get() + 1);
                polls.get() >= 8
            })
        );
        assert_eq!(polls.get(), 8);
        assert!(ledger.is_committed(Some("live"), "sent", start));
        assert_eq!(ledger.trust(Some("new"), start), SessionTrust::Untrusted);
        assert!(ledger.commit_until(Some("new"), std::slice::from_ref(&body), start, &|_| false));
        assert!(ledger.is_committed(Some("new"), &body, start));
        assert_eq!(ledger.trust(Some("live"), start), SessionTrust::Untrusted);
    }

    #[test]
    fn an_expired_session_loses_both_its_trust_and_its_contents() {
        let ledger = SessionLedger::new(Duration::from_millis(1), 8);
        let start = now();
        ledger.commit(Some("s1"), &["committed".to_string()], start);
        let later = start + Duration::from_millis(50);
        assert_eq!(ledger.trust(Some("s1"), later), SessionTrust::Untrusted);
        assert!(!ledger.is_committed(Some("s1"), "committed", later));
        assert!(
            ledger.is_empty(),
            "an expired session must not linger in the map"
        );
    }

    #[test]
    fn sessions_are_bounded_so_a_host_supplied_id_cannot_grow_the_map_forever() {
        let ledger = SessionLedger::new(Duration::from_secs(600), 2);
        for index in 0..10 {
            ledger.commit(Some(&format!("s{index}")), &["x".to_string()], now());
            assert!(
                ledger.len() <= 2,
                "ledger grew past its bound: {}",
                ledger.len()
            );
        }
    }

    #[test]
    fn the_digest_is_stable_and_distinguishes_content() {
        assert_eq!(digest("abc"), digest("abc"));
        assert_ne!(digest("abc"), digest("abd"));
        assert_ne!(digest(""), digest(" "));
    }
}
