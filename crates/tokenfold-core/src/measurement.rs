//! Versioned per-attempt measurement events for provider round trips.
//!
//! One attempt (one forwarded provider request) produces exactly one terminal
//! [`MeasurementEvent`], whether it completed, timed out, was cancelled, or failed, and whether
//! the provider reported usage or not. Two rules make the shape worth parsing:
//!
//! - **Absent is `null`, never `0`.** Every field with no honest data source is `None`, so a
//!   reader can tell "the provider reported no usage" from "the provider reported zero tokens".
//! - **Usage is last-wins, not summed.** Providers publish cumulative snapshots (OpenAI sends one
//!   final `usage` object; Anthropic stages `input_tokens` in `message_start` and
//!   `output_tokens` in `message_delta`). Snapshots merge field-by-field, so a repeated snapshot
//!   can never be double-counted.
//!
//! [`MeasurementReader`] reads the streamed response body *without buffering or rewriting it*: it
//! keeps at most [`MAX_SCAN_BYTES`] of an unterminated line, forwards every byte untouched, and
//! stops accounting entirely if the body is malformed or exceeds that bound. Three framing shapes
//! are handled — server-sent events, a single JSON document, and newline-delimited JSON (one
//! object per line, e.g. Ollama's streaming chat) — chosen so an event stream is never line-split
//! out of a JSON document and vice versa. Accounting failures disable measurement for that
//! attempt only — never forwarding.
//!
//! Local Ollama endpoints are measured on the same basis: a non-streaming chat response reports
//! `prompt_eval_count`/`eval_count` at the top level instead of a nested `usage` object, and
//! those are accepted as the prompt/completion equivalent.
//!
//! Local counts use the provider-independent estimators in [`crate::token_estimator`]; provider
//! usage is compared against them as a *signed*, input-side delta
//! ([`MeasurementEvent::provider_delta_tokens`]): provider prompt count minus local after count,
//! which is why a local count that over-counts the provider yields a negative number.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::TokenFoldError;
use crate::report::{EstimatorInfo, SimulationBlock};
use crate::safety::parse_unambiguous_json;

/// Version written for the [`MeasurementEvent`] contract. Minor versions may add fields;
/// readers reject unsupported major versions.
pub const MEASUREMENT_SCHEMA_VERSION: &str = "1.1";

/// Prefix a writer puts in front of the serialized event, and [`parse_event_line`] looks for.
pub const EVENT_LOG_PREFIX: &str = "tokenfold.measurement";

/// Upper bound on the bytes held while looking for an event boundary. A body that exceeds it
/// without a newline is treated as unmeasurable rather than buffered.
pub const MAX_SCAN_BYTES: usize = 64 * 1024;

/// How an attempt ended. `TimedOut` and `Cancelled` are deliberately distinct: a deadline is the
/// proxy's own configured bound, a cancellation is the peer going away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionState {
    Completed,
    TimedOut,
    Cancelled,
    Failed,
}

/// Provider credential headers observed on an attempt, not an authentication result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    None,
    Bearer,
    Basic,
    ApiKey,
    Multiple,
    #[serde(other)]
    Other,
}

impl CompletionState {
    /// Maps a transport read error onto the attempt's terminal state.
    fn from_read_error(error: &std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => CompletionState::TimedOut,
            ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof => CompletionState::Cancelled,
            _ => CompletionState::Failed,
        }
    }
}

/// What happened to provider usage for this attempt. A non-`Reported` disposition is always
/// paired with `provider_usage: null`: an untrustworthy number is worse than no number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageDisposition {
    /// At least one usage snapshot was seen and the whole body was scanned cleanly.
    Reported,
    /// No readable usage (e.g. no usage in the response, or scanning disabled for encoded bytes).
    Absent,
    /// A payload was unparseable, or its `usage` was present but unusable.
    Malformed,
    /// The body exceeded [`MAX_SCAN_BYTES`] without an event boundary, so scanning stopped early.
    Oversized,
}

/// Which tokenizer family, if any, this codebase can count a model's text with exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelResolution {
    /// The model maps onto a tokenizer this crate implements, so local counts can claim
    /// exactness for it.
    Known { model: String, tokenizer: String },
    /// No tokenizer mapping exists; local counts for it must stay labeled estimates.
    Unknown { requested: String },
}

/// Maps a provider model name onto a tokenizer family this crate can reproduce exactly.
///
/// Only documented `tiktoken` families are claimed. Anything else — including every Anthropic and
/// every locally served model name — resolves to [`ModelResolution::Unknown`] rather than
/// borrowing another family's exactness.
pub fn resolve_model(model: &str) -> ModelResolution {
    // Test specific GPT-4 families before the shorter `gpt-4` prefix.
    const O200K_PREFIXES: &[&str] = &[
        "gpt-4o",
        "gpt-4.1",
        "gpt-4.5",
        "chatgpt-4o",
        "o1",
        "o3",
        "o4",
    ];
    const CL100K_PREFIXES: &[&str] = &[
        "gpt-4-turbo",
        "gpt-4",
        "gpt-3.5",
        "gpt-35",
        "text-embedding-ada-002",
        "text-embedding-3",
    ];
    let normalized = model.trim().to_ascii_lowercase();
    for (prefixes, tokenizer) in [
        (O200K_PREFIXES, "o200k_base"),
        (CL100K_PREFIXES, "cl100k_base"),
    ] {
        if prefixes.iter().any(|p| normalized.starts_with(p)) {
            return ModelResolution::Known {
                model: model.trim().to_string(),
                tokenizer: tokenizer.to_string(),
            };
        }
    }
    ModelResolution::Unknown {
        requested: model.trim().to_string(),
    }
}

/// Token counts as reported by the provider. OpenAI field names, with Anthropic's
/// `input_tokens`/`output_tokens` accepted as the prompt/completion equivalent. Nothing is
/// derived: a provider that reports only a total gets `total_tokens` and two `None`s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub prompt_tokens: Option<usize>,
    pub completion_tokens: Option<usize>,
    pub total_tokens: Option<usize>,
    /// Input tokens read from a cache when the provider reports them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<usize>,
    /// All input tokens written to a cache, including any one-hour writes below.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_tokens: Option<usize>,
    /// Reasoning tokens reported separately; not additional output tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<usize>,
}

impl ProviderUsage {
    /// The provider's own total, or prompt plus completion when it reported both. This fallback
    /// preserves the source counts; it excludes separate cache components for Anthropic.
    pub fn total(&self) -> Option<usize> {
        self.total_tokens
            .or_else(|| Some(self.prompt_tokens? + self.completion_tokens?))
    }

    /// Folds a later cumulative snapshot over an earlier one, field by field. Overwriting (rather
    /// than accumulating) is what stops a repeated snapshot from being counted twice.
    fn merge(&mut self, later: ProviderUsage) {
        self.prompt_tokens = later.prompt_tokens.or(self.prompt_tokens);
        self.completion_tokens = later.completion_tokens.or(self.completion_tokens);
        self.total_tokens = later.total_tokens.or(self.total_tokens);
        self.cache_read_tokens = later.cache_read_tokens.or(self.cache_read_tokens);
        self.cache_write_tokens = later.cache_write_tokens.or(self.cache_write_tokens);
        self.cache_write_1h_tokens = later.cache_write_1h_tokens.or(self.cache_write_1h_tokens);
        self.reasoning_tokens = later.reasoning_tokens.or(self.reasoning_tokens);
    }
}

/// The per-attempt facts known before the response body is read. Kept separate from
/// [`MeasurementEvent`] so a reader still being constructed cannot be mistaken for a finished one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementSpec {
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_saved_tokens: Option<usize>,
    /// Opaque, privacy-safe session key — see [`opaque_id`]. Absent when the caller supplied none.
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_hash: Option<String>,
    /// Isolated source spans by role, not a partition of the whole request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<BTreeMap<String, SimulationBlock>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_prefix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_alignment: Option<f64>,
    /// 1-based attempt number within `request_id` (retries and agent steps increment it).
    pub attempt: u32,
    pub model: Option<ModelResolution>,
    /// Identity of the local policy applied to this attempt (e.g. the applied transform
    /// versions); `null` when no local transform ran.
    pub policy_revision: Option<String>,
    /// Requested feature policy, even when no transform ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature_digest: Option<String>,
    pub estimator: Option<EstimatorInfo>,
    pub local_before_tokens: Option<usize>,
    pub local_after_tokens: Option<usize>,
    pub local_transform_micros: Option<u64>,
    pub upstream_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_kind: Option<AuthKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_label: Option<String>,
}

impl MeasurementSpec {
    pub fn new(request_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            status: None,
            projected_saved_tokens: None,
            session_id: None,
            agent_label: None,
            project_hash: None,
            blocks: None,
            stable_prefix_sha256: None,
            prefix_alignment: None,
            attempt: 1,
            model: None,
            policy_revision: None,
            feature_digest: None,
            estimator: None,
            local_before_tokens: None,
            local_after_tokens: None,
            local_transform_micros: None,
            upstream_status: None,
            auth_kind: None,
            provider_label: None,
        }
    }

    /// Closes the attempt into its terminal event. Public because a caller that never received a
    /// body (a connection failure) still owes the attempt exactly one event.
    pub fn finish(
        &self,
        completion: CompletionState,
        provider_usage: Option<ProviderUsage>,
        usage_disposition: UsageDisposition,
    ) -> MeasurementEvent {
        let provider_delta_tokens = provider_usage
            .and_then(|usage| usage.prompt_tokens)
            .zip(self.local_after_tokens)
            .map(|(prompt, local)| prompt as i64 - local as i64);
        MeasurementEvent {
            schema_version: MEASUREMENT_SCHEMA_VERSION.to_string(),
            request_id: self.request_id.clone(),
            status: self.status.clone(),
            projected_saved_tokens: self.projected_saved_tokens,
            session_id: self.session_id.clone(),
            agent_label: self.agent_label.clone(),
            project_hash: self.project_hash.clone(),
            blocks: self.blocks.clone(),
            stable_prefix_sha256: self.stable_prefix_sha256.clone(),
            prefix_alignment: self.prefix_alignment,
            attempt: self.attempt,
            model: self.model.clone(),
            policy_revision: self.policy_revision.clone(),
            feature_digest: self.feature_digest.clone(),
            estimator: self.estimator.clone(),
            local_before_tokens: self.local_before_tokens,
            local_after_tokens: self.local_after_tokens,
            local_transform_micros: self.local_transform_micros,
            provider_usage,
            usage_disposition,
            provider_delta_tokens,
            completion,
            upstream_status: self.upstream_status,
            auth_kind: self.auth_kind,
            provider_label: self.provider_label.clone(),
        }
    }
}

/// One terminal measurement event, serialized as a single JSON object. See the module docs for
/// the `null`-over-`0` and last-wins rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasurementEvent {
    pub schema_version: String,
    pub request_id: String,
    /// Local processing mode when it differs from ordinary forwarding; not the transport outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Observe-mode estimate, never part of actual local-after or provider accounting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_saved_tokens: Option<usize>,
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_hash: Option<String>,
    /// Isolated source spans by role, not a partition of the whole request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<BTreeMap<String, SimulationBlock>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_prefix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_alignment: Option<f64>,
    pub attempt: u32,
    pub model: Option<ModelResolution>,
    pub policy_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature_digest: Option<String>,
    pub estimator: Option<EstimatorInfo>,
    pub local_before_tokens: Option<usize>,
    pub local_after_tokens: Option<usize>,
    pub local_transform_micros: Option<u64>,
    pub provider_usage: Option<ProviderUsage>,
    pub usage_disposition: UsageDisposition,
    /// `provider prompt count - local after count`, deliberately signed: the local estimate can be
    /// either side of the provider's. Both sides are input-side, so this is a request-side
    /// calibration figure — it includes whatever prompt-template overhead the provider adds around
    /// the body it received, and it is `null` unless the provider reported a prompt count and a
    /// local after-count exists.
    pub provider_delta_tokens: Option<i64>,
    pub completion: CompletionState,
    /// Original HTTP response status. Omitted if the attempt never received a response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<u16>,
    /// Fixed label only; absent for older events and surfaces without provider header metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_kind: Option<AuthKind>,
    /// Optional operator-selected backend label; not a model or usage estimate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_label: Option<String>,
}

/// Derives an opaque, stable session key from a caller-supplied identifier: 16 hex characters of
/// its SHA-256, so a session stays correlation-stable across attempts while the raw value never
/// reaches a log line. Same intent as the retrieval store's hashed storage keys.
pub fn opaque_id(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(raw.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses one log line into a [`MeasurementEvent`].
///
/// Returns `None` for any line that is not an event (so a reader can scan a mixed log), and an
/// error for a line that claims to be an event but cannot be read — including an unknown
/// major `schema_version`, which is never guessed at.
pub fn parse_event_line(line: &str) -> Option<Result<MeasurementEvent, TokenFoldError>> {
    let payload = line.trim().strip_prefix(EVENT_LOG_PREFIX)?;
    Some(parse_event(payload.trim()))
}

/// Parses the JSON body of an event (what [`parse_event_line`] strips the prefix from).
pub fn parse_event(json: &str) -> Result<MeasurementEvent, TokenFoldError> {
    let event: MeasurementEvent = serde_json::from_str(json)
        .map_err(|e| TokenFoldError::InvalidInput(format!("unreadable measurement event: {e}")))?;
    if !event
        .schema_version
        .strip_prefix("1.")
        .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(TokenFoldError::InvalidInput(format!(
            "unsupported measurement event schema_version {} (this build reads 1.x)",
            event.schema_version
        )));
    }
    if !event
        .feature_digest
        .as_deref()
        .is_none_or(crate::features::is_digest)
    {
        return Err(TokenFoldError::InvalidInput(
            "invalid measurement feature digest".into(),
        ));
    }
    if !crate::report::valid_prefix(
        event.stable_prefix_sha256.as_deref(),
        event.prefix_alignment,
    ) {
        return Err(TokenFoldError::InvalidInput(
            "invalid measurement prefix diagnostics".into(),
        ));
    }
    Ok(event)
}

/// Destination for the one terminal event per attempt. A closure rather than a logger so this
/// module owns no output policy and callers can assert on the events directly.
pub type EventSink = Box<dyn Fn(MeasurementEvent) + Send + Sync>;

/// Serializes an event the way a writer puts it on a log line.
pub fn format_event_line(event: &MeasurementEvent) -> Result<String, TokenFoldError> {
    let json = serde_json::to_string(event).map_err(|e| {
        TokenFoldError::InvalidInput(format!("unserializable measurement event: {e}"))
    })?;
    Ok(format!("{EVENT_LOG_PREFIX} {json}"))
}

/// Tracks provider usage found in a byte stream while that stream is being forwarded.
#[derive(Debug, Default)]
struct UsageScanner {
    /// Bytes since the last event boundary; never exceeds [`MAX_SCAN_BYTES`].
    pending: Vec<u8>,
    mode: ScanMode,
    usage: ProviderUsage,
    gemini: bool,
    gemini_data_line: bool,
    saw_usage: bool,
    malformed: bool,
    stopped: bool,
}

/// A response body is framed as server-sent events, one JSON document, or newline-delimited
/// JSON (one object per line, e.g. Ollama's streaming chat). The first non-whitespace byte
/// decides between SSE and JSON; the trailing bytes decide between a single document and one
/// object per line, so neither framing is ever mistaken for another.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    #[default]
    Undecided,
    Events,
    /// A single document, plus a trailing-newline-tolerant variant: when the whole body fails to
    /// parse as one document, each line is retried as its own object (the Ollama NDJSON shape).
    /// A pretty-printed document spans lines that are not objects on their own, so a body with no
    /// per-line object is still malformed rather than silently absent.
    Document,
}

impl UsageScanner {
    /// Feeds bytes as they pass through. Retains at most one unterminated line, or one bounded
    /// JSON document.
    fn push(&mut self, chunk: &[u8]) {
        if self.stopped || chunk.is_empty() {
            return;
        }
        if self.gemini {
            self.push_gemini(chunk);
            return;
        }
        self.pending.extend_from_slice(chunk);
        if self.mode == ScanMode::Undecided {
            match self.pending.iter().find(|b| !b.is_ascii_whitespace()) {
                Some(b'{') | Some(b'[') => self.mode = ScanMode::Document,
                Some(_) => self.mode = ScanMode::Events,
                // Nothing but whitespace so far; the next chunk decides.
                None => return,
            }
        }
        if self.mode == ScanMode::Document {
            self.enforce_bound();
            return;
        }
        while let Some(newline) = self.pending.iter().position(|b| *b == b'\n') {
            let remainder = self.pending.split_off(newline + 1);
            let line = std::mem::replace(&mut self.pending, remainder);
            self.read_line(&line);
            if self.stopped {
                self.pending.clear();
                return;
            }
        }
        self.enforce_bound();
    }

    fn push_gemini(&mut self, chunk: &[u8]) {
        if self.mode == ScanMode::Document {
            self.append_gemini(chunk);
            return;
        }
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            let complete = part.strip_suffix(b"\n");
            if !self.append_gemini(complete.unwrap_or(part)) {
                return;
            }
            if complete.is_some() {
                let mut line = std::mem::take(&mut self.pending);
                self.read_line(&line);
                line.clear();
                self.pending = line;
            }
        }
    }

    fn append_gemini(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > MAX_SCAN_BYTES - self.pending.len() {
            self.stopped = true;
            self.pending.clear();
            return false;
        }
        self.pending.extend_from_slice(bytes);
        true
    }

    /// ponytail: bounded scan, not a bounded stream — the body is still forwarded in full; only
    /// this attempt's accounting is abandoned. Providers publish usage last, so a body past the
    /// bound could not be read with a bigger window either.
    fn enforce_bound(&mut self) {
        if self.pending.len() > MAX_SCAN_BYTES {
            self.stopped = true;
            self.pending.clear();
        }
    }

    /// Reads the last line of a body that never got a trailing newline — a plain JSON response,
    /// or a provider that closed mid-event.
    fn finish(&mut self) {
        if self.stopped || self.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        match self.mode {
            ScanMode::Document => self.read_document(&pending),
            ScanMode::Events if self.gemini => {
                // EOF cannot complete a pending data field or close the event.
                let pending = pending.strip_suffix(b"\r").unwrap_or(&pending);
                self.malformed |= pending == b"data" || pending.starts_with(b"data:");
            }
            ScanMode::Events | ScanMode::Undecided => self.read_line(&pending),
        }
    }

    /// One JSON document, or — when the whole body is not one document — one JSON object per line
    /// (the Ollama NDJSON shape). A body where no line parses as an object is malformed: a broken
    /// document must never read as a clean "absent".
    fn read_document(&mut self, pending: &[u8]) {
        match parse_unambiguous_json(pending) {
            Ok(value) => self.read_usage(&value),
            Err(_) if self.gemini => self.malformed = true,
            Err(_) => {
                let mut saw_object = false;
                for line in pending.split(|b| *b == b'\n') {
                    let line = trim_ascii(line);
                    if line.is_empty() {
                        continue;
                    }
                    match parse_unambiguous_json(line) {
                        Ok(value) => {
                            saw_object = true;
                            self.read_usage(&value);
                        }
                        Err(_) => self.malformed = true,
                    }
                }
                if !saw_object {
                    self.malformed = true;
                }
            }
        }
    }

    /// One server-sent event line. `data:` lines carry the JSON; comments, `event:`/`id:` fields
    /// and the terminal `[DONE]` sentinel carry none.
    fn read_line(&mut self, line: &[u8]) {
        let line = if self.gemini {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                self.gemini_data_line = false;
                return;
            }
            line
        } else {
            trim_ascii(line)
        };
        let Some(payload) = line
            .strip_prefix(b"data:")
            .or_else(|| (self.gemini && line == b"data").then_some(&[][..]))
        else {
            return;
        };
        // A second data field belongs to this event, not to an independent JSON snapshot.
        if self.gemini && std::mem::replace(&mut self.gemini_data_line, true) {
            self.malformed = true;
            return;
        }
        let payload = trim_ascii(payload);
        if payload == b"[DONE]" || (self.gemini && payload.is_empty()) {
            return;
        }
        match parse_unambiguous_json(payload) {
            Ok(value) => self.read_usage(&value),
            Err(_) => self.malformed = true,
        }
    }

    fn read_usage(&mut self, value: &Value) {
        if self.gemini {
            if let Some(raw) = value.get("usageMetadata").filter(|raw| !raw.is_null()) {
                if let Some(usage) = gemini_usage_from_json(raw) {
                    self.usage.merge(usage);
                    // The newest usage-bearing snapshot must attest the total itself.
                    self.usage.total_tokens = usage.total_tokens;
                    self.saw_usage = true;
                } else {
                    self.malformed = true;
                }
            }
            return;
        }
        let raw = [
            value.get("usage"),
            value.pointer("/message/usage"),
            value.pointer("/response/usage"),
        ]
        .into_iter()
        .flatten()
        .find(|usage| !usage.is_null());
        // Ollama reports counters directly on the chunk. Unrelated chunks can
        // lack counters, but a non-null usage object must contain a known count.
        if raw.is_none() && !value.is_object() {
            return;
        }
        match usage_from_json(raw.unwrap_or(value)) {
            Some(usage) if usage != ProviderUsage::default() => {
                self.usage.merge(usage);
                self.saw_usage = true;
            }
            Some(_) if raw.is_none() => {}
            _ => self.malformed = true,
        }
    }

    /// The terminal disposition, and the usage that is honest to publish with it. Oversized and
    /// malformed both suppress the numbers: a partially-scanned or corrupt body cannot support a
    /// trustworthy count, even when an earlier snapshot looked fine.
    fn outcome(&self) -> (UsageDisposition, Option<ProviderUsage>) {
        if self.stopped {
            (UsageDisposition::Oversized, None)
        } else if self.malformed
            || (self.gemini
                && (self.gemini_data_line || (self.saw_usage && !self.gemini_total_is_valid())))
        {
            (UsageDisposition::Malformed, None)
        } else if self.saw_usage {
            (UsageDisposition::Reported, Some(self.usage))
        } else {
            (UsageDisposition::Absent, None)
        }
    }

    fn gemini_total_is_valid(&self) -> bool {
        let Some(total) = self.usage.total_tokens else {
            return false;
        };
        let known = [
            self.usage.prompt_tokens.or(self.usage.cache_read_tokens),
            self.usage.completion_tokens,
            self.usage.reasoning_tokens,
        ]
        .into_iter()
        .flatten()
        .try_fold(0_usize, usize::checked_add);
        // Cache reads bound an unknown prompt from below, but never get counted twice.
        known.is_some_and(|sum| sum <= total)
            && self
                .usage
                .cache_read_tokens
                .zip(self.usage.prompt_tokens)
                .is_none_or(|(cached, prompt)| cached <= prompt)
    }
}

/// A missing or null counter is unreported. A malformed counter or contradictory
/// aliases invalidate the entire snapshot, not just the field that failed to parse.
fn usage_from_json(raw: &Value) -> Option<ProviderUsage> {
    raw.as_object()?;
    let details = |key: &str| match raw.get(key) {
        None | Some(Value::Null) => Some(&Value::Null),
        Some(group) => group.is_object().then_some(group),
    };
    let prompt = details("prompt_tokens_details")?;
    let input = details("input_tokens_details")?;
    let counter = |values: &[Option<&Value>]| {
        let mut count = None;
        for value in values.iter().flatten().filter(|v| !v.is_null()) {
            let n = usize::try_from(value.as_u64()?).ok()?;
            if count.replace(n).is_some_and(|previous| previous != n) {
                return None;
            }
        }
        Some(count)
    };
    Some(ProviderUsage {
        prompt_tokens: counter(&[
            raw.get("prompt_tokens"),
            raw.get("input_tokens"),
            raw.get("prompt_eval_count"),
        ])?,
        completion_tokens: counter(&[
            raw.get("completion_tokens"),
            raw.get("output_tokens"),
            raw.get("eval_count"),
        ])?,
        total_tokens: counter(&[raw.get("total_tokens")])?,
        cache_read_tokens: counter(&[
            raw.get("cache_read_input_tokens"),
            prompt.get("cached_tokens"),
            input.get("cached_tokens"),
        ])?,
        cache_write_tokens: counter(&[
            raw.get("cache_creation_input_tokens"),
            prompt.get("cache_write_tokens"),
            input.get("cache_write_tokens"),
        ])?,
        cache_write_1h_tokens: counter(&[
            details("cache_creation")?.get("ephemeral_1h_input_tokens")
        ])?,
        reasoning_tokens: counter(&[
            details("completion_tokens_details")?.get("reasoning_tokens"),
            details("output_tokens_details")?.get("reasoning_tokens"),
        ])?,
    })
}

fn gemini_usage_from_json(raw: &Value) -> Option<ProviderUsage> {
    let fields = raw.as_object()?;
    let counter = |key| match fields.get(key) {
        Some(value) => Some(Some(usize::try_from(value.as_u64()?).ok()?)),
        None => Some(None),
    };
    let usage = ProviderUsage {
        prompt_tokens: counter("promptTokenCount")?,
        completion_tokens: counter("candidatesTokenCount")?,
        // Gemini's total includes tool-use inputs and thoughts. Never reconstruct it.
        total_tokens: counter("totalTokenCount")?,
        cache_read_tokens: counter("cachedContentTokenCount")?,
        reasoning_tokens: counter("thoughtsTokenCount")?,
        ..ProviderUsage::default()
    };
    (usage != ProviderUsage::default()).then_some(usage)
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

/// Streams a response body through unchanged while measuring it, then emits exactly one
/// [`MeasurementEvent`].
///
/// Exactly-once is structural: the event is emitted at end of body, on a read error, or when the
/// reader is dropped without reaching either (a cancellation), and the first of those wins.
pub struct MeasurementReader<R: Read> {
    inner: R,
    spec: MeasurementSpec,
    sink: EventSink,
    scanner: Option<UsageScanner>,
    emitted: bool,
}

impl<R: Read> MeasurementReader<R> {
    pub fn new(inner: R, spec: MeasurementSpec, sink: EventSink) -> Self {
        Self {
            inner,
            spec,
            sink,
            scanner: Some(UsageScanner::default()),
            emitted: false,
        }
    }

    /// Keep transfer telemetry and forward bytes, but do not interpret them as usage data.
    pub fn without_usage_scan(mut self) -> Self {
        self.scanner = None;
        self
    }

    /// On an explicitly selected Gemini generation route, scan only native usage metadata.
    #[doc(hidden)]
    pub fn with_gemini_usage(mut self, stream: bool) -> Self {
        if let Some(scanner) = self.scanner.as_mut() {
            scanner.gemini = true;
            scanner.mode = if stream {
                ScanMode::Events
            } else {
                ScanMode::Document
            };
        }
        self
    }

    fn emit(&mut self, completion: CompletionState) {
        if self.emitted {
            return;
        }
        self.emitted = true;
        let (disposition, usage) =
            self.scanner
                .as_mut()
                .map_or((UsageDisposition::Absent, None), |scanner| {
                    scanner.finish();
                    scanner.outcome()
                });
        (self.sink)(self.spec.finish(completion, usage, disposition));
    }
}

impl<R: Read> Read for MeasurementReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.inner.read(buf) {
            Ok(0) => {
                self.emit(CompletionState::Completed);
                Ok(0)
            }
            Ok(read) => {
                if let Some(scanner) = &mut self.scanner {
                    scanner.push(&buf[..read]);
                }
                Ok(read)
            }
            Err(error) => {
                self.emit(CompletionState::from_read_error(&error));
                Err(error)
            }
        }
    }
}

impl<R: Read> Drop for MeasurementReader<R> {
    fn drop(&mut self) {
        // Only reached without an end of body or a read error: the body was abandoned, which for
        // a forwarding proxy means the peer went away mid-response.
        self.emit(CompletionState::Cancelled);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    fn collector() -> (Arc<Mutex<Vec<MeasurementEvent>>>, EventSink) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let handle = Arc::clone(&events);
        let sink: EventSink = Box::new(move |event| handle.lock().unwrap().push(event));
        (events, sink)
    }

    /// Reads a body through the measuring reader the way a forwarding proxy does, returning the
    /// bytes that were passed through and the events that were emitted.
    fn forward(body: &[u8], spec: MeasurementSpec) -> (Vec<u8>, Vec<MeasurementEvent>) {
        let (events, sink) = collector();
        let mut reader = MeasurementReader::new(Cursor::new(body.to_vec()), spec, sink);
        let mut forwarded = Vec::new();
        reader.read_to_end(&mut forwarded).unwrap();
        drop(reader);
        let emitted = events.lock().unwrap().clone();
        (forwarded, emitted)
    }

    #[test]
    fn gemini_usage_bounds_document_whitespace_and_complete_sse_lines() {
        let whitespace = vec![b' '; MAX_SCAN_BYTES + 1];
        let (events, sink) = collector();
        let mut reader =
            MeasurementReader::new(Cursor::new(&whitespace), spec(), sink).with_gemini_usage(false);
        let mut forwarded = Vec::new();
        reader.read_to_end(&mut forwarded).unwrap();
        assert_eq!(forwarded, whitespace);
        assert_eq!(
            events.lock().unwrap()[0].usage_disposition,
            UsageDisposition::Oversized
        );
        drop(reader);

        let mut scanner = UsageScanner {
            gemini: true,
            mode: ScanMode::Events,
            ..UsageScanner::default()
        };
        let mut chunk = whitespace;
        chunk.extend_from_slice(b"\ndata: {\"usageMetadata\":{\"totalTokenCount\":26}}\n\n");
        scanner.push(&chunk);
        assert_eq!(scanner.outcome(), (UsageDisposition::Oversized, None));
        assert!(scanner.pending.is_empty());
    }

    /// Yields one byte per `read` call: the worst-case fragmentation a streaming body can have.
    struct OneByte<R: Read>(R);

    impl<R: Read> Read for OneByte<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let mut one = [0u8; 1];
            let read = self.0.read(&mut one)?;
            buf[..read].copy_from_slice(&one[..read]);
            Ok(read)
        }
    }

    /// Serves its whole body, then fails with `kind` — a stalled or reset upstream.
    struct FailsAfter<R: Read> {
        inner: R,
        buffered: Vec<u8>,
        kind: ErrorKind,
    }

    impl<R: Read> FailsAfter<R> {
        fn new(inner: R, kind: ErrorKind) -> Self {
            Self {
                inner,
                buffered: Vec::new(),
                kind,
            }
        }
    }

    impl<R: Read> Read for FailsAfter<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.buffered.is_empty() {
                let mut rest = Vec::new();
                self.inner.read_to_end(&mut rest)?;
                self.buffered = rest;
            }
            if self.buffered.is_empty() {
                return Err(std::io::Error::new(self.kind, "upstream went away"));
            }
            let read = buf.len().min(self.buffered.len());
            buf[..read].copy_from_slice(&self.buffered[..read]);
            self.buffered.drain(..read);
            Ok(read)
        }
    }

    fn spec() -> MeasurementSpec {
        MeasurementSpec::new("tc-test")
    }

    #[test]
    fn measurement_readers_accept_additive_fields_in_any_1_x_version() {
        let fixtures = [
            (
                include_str!("../../../tests/fixtures/measurement_event_v1.json"),
                "1.0",
                118,
            ),
            (
                include_str!("../../../tests/fixtures/measurement_event_v1_1.json"),
                "1.1",
                11,
            ),
            (
                include_str!("../../../tests/fixtures/measurement_event_v1_9.json"),
                "1.9",
                9,
            ),
        ];
        for (data, version, tokens) in fixtures {
            let event = parse_event(data).unwrap();
            assert_eq!(event.schema_version, version);
            assert_eq!(event.provider_usage.unwrap().prompt_tokens, Some(tokens));
        }
        let legacy = r#"{"schema_version":"1.0","request_id":"old","attempt":1,"usage_disposition":"absent","completion":"failed"}"#;
        let event = parse_event(legacy).unwrap();
        assert_eq!(event.request_id, "old");
        assert_eq!(event.auth_kind, None);
        assert_eq!(event.provider_label, None);
        assert!(serde_json::to_value(event).unwrap()["upstream_status"].is_null());

        let future = include_str!("../../../tests/fixtures/measurement_event_v1_9.json");
        let event = parse_event(future).unwrap();
        let usage = event.provider_usage.unwrap();
        assert_eq!(usage.prompt_tokens, Some(9));
        assert_eq!(usage.cache_read_tokens, Some(2));
        assert_eq!(event.upstream_status, Some(200));
        assert_eq!(event.auth_kind, Some(AuthKind::Other));

        for version in ["1.", "1.9.0", "2.0"] {
            assert!(parse_event(&legacy.replace("1.0", version)).is_err());
        }
    }

    #[test]
    fn measurement_reader_rejects_noncanonical_feature_digests_without_echoing_them() {
        let fixture = include_str!("../../../tests/fixtures/measurement_event_v1_1.json");
        let mut wire: Value = serde_json::from_str(fixture).unwrap();
        for invalid in ["a".repeat(63), "A".repeat(64), "g".repeat(64)] {
            wire["feature_digest"] = invalid.clone().into();
            let error = parse_event(&wire.to_string()).unwrap_err().to_string();
            assert!(error.contains("feature digest"));
            assert!(!error.contains(&invalid));
        }
    }

    #[test]
    fn measurement_prefix_is_optional_and_round_trips() {
        let mut spec = spec();
        let wire = serde_json::to_value(&spec).unwrap();
        assert!(wire.get("stable_prefix_sha256").is_none());
        assert!(wire.get("prefix_alignment").is_none());
        spec.stable_prefix_sha256 = Some("a".repeat(64));
        spec.prefix_alignment = Some(0.75);
        let (_, events) = forward(b"{}", spec);
        let wire = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(wire["stable_prefix_sha256"], "a".repeat(64));
        assert_eq!(wire["prefix_alignment"], 0.75);
        assert_eq!(parse_event(&wire.to_string()).unwrap(), events[0]);
        let mut invalid = wire;
        invalid["prefix_alignment"] = (-0.1).into();
        assert!(parse_event(&invalid.to_string()).is_err());
        invalid["prefix_alignment"] = 1.0.into();
        invalid["stable_prefix_sha256"] = "invalid".into();
        assert!(parse_event(&invalid.to_string()).is_err());
    }

    #[test]
    fn measurement_blocks_are_optional_and_round_trip() {
        let mut spec = spec();
        assert!(serde_json::to_value(&spec).unwrap().get("blocks").is_none());
        spec.blocks = Some(BTreeMap::from([(
            "user".into(),
            SimulationBlock {
                tokens: 12,
                exact: false,
            },
        )]));
        let (_, events) = forward(b"{}", spec);
        let wire = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(
            wire["blocks"],
            serde_json::json!({"user":{"tokens":12,"exact":false}})
        );
        assert_eq!(parse_event(&wire.to_string()).unwrap(), events[0]);
    }

    #[test]
    fn writes_only_documented_measurement_fields() {
        let mut spec = spec();
        spec.upstream_status = Some(200);
        spec.auth_kind = Some(AuthKind::Bearer);
        spec.provider_label = Some("ollama".into());
        let digest = "01".repeat(32);
        spec.feature_digest = Some(digest.clone());
        let body = br#"{"usage":{"input_tokens":11,"output_tokens":7,"cache_read_input_tokens":5,"cache_creation_input_tokens":10,"cache_creation":{"ephemeral_1h_input_tokens":7}}}"#;
        let (_, events) = forward(body, spec);
        let line = format_event_line(&events[0]).unwrap();
        let json = line.strip_prefix("tokenfold.measurement ").unwrap();
        let fixture = include_str!("../../../tests/fixtures/measurement_event_v1_1.json");
        assert_eq!(parse_event(fixture).unwrap().feature_digest, None);
        assert_eq!(parse_event(json).unwrap(), events[0]);
        let mut expected: Value = serde_json::from_str(fixture).unwrap();
        expected["feature_digest"] = digest.into();
        expected["provider_label"] = "ollama".into();
        assert_eq!(serde_json::from_str::<Value>(json).unwrap(), expected);
        let schema: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/measurement_event_v1_1.schema.json"
        ))
        .unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["schema_version"]["const"], "1.1");
        for key in expected.as_object().unwrap().keys() {
            assert!(
                !schema["properties"][key].is_null(),
                "undocumented field {key}"
            );
        }
    }

    #[test]
    fn a_pretty_printed_json_body_is_read_as_one_document() {
        let body = b"{\n  \"choices\": [{\"message\": {\"content\": \"hi\"}}],\n  \"usage\": {\n    \"prompt_tokens\": 12,\n    \"completion_tokens\": 3,\n    \"total_tokens\": 15\n  }\n}\n";
        let (forwarded, events) = forward(body, spec());
        assert_eq!(forwarded, body);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
        assert_eq!(events[0].provider_usage.unwrap().total(), Some(15));
    }

    #[test]
    fn a_json_document_over_the_scan_bound_stops_accounting_but_still_forwards() {
        let mut body = Vec::from(&b"{\"choices\":[{\"message\":{\"content\":\""[..]);
        body.extend(std::iter::repeat_n(b'x', MAX_SCAN_BYTES));
        body.extend_from_slice(b"\"}}],\"usage\":{\"total_tokens\":9}}");
        let (forwarded, events) = forward(&body, spec());
        assert_eq!(forwarded, body);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Oversized);
        assert_eq!(events[0].provider_usage, None);
    }

    #[test]
    fn resolve_model_maps_known_families_and_never_infers_the_rest() {
        assert_eq!(
            resolve_model("gpt-4o-mini"),
            ModelResolution::Known {
                model: "gpt-4o-mini".to_string(),
                tokenizer: "o200k_base".to_string()
            }
        );
        // The longer family prefix must win over `gpt-4`.
        assert_eq!(
            resolve_model("gpt-4.1-2025-04-14"),
            ModelResolution::Known {
                model: "gpt-4.1-2025-04-14".to_string(),
                tokenizer: "o200k_base".to_string()
            }
        );
        assert_eq!(
            resolve_model("gpt-4.5-preview"),
            ModelResolution::Known {
                model: "gpt-4.5-preview".to_string(),
                tokenizer: "o200k_base".to_string()
            }
        );
        assert_eq!(
            resolve_model("gpt-4-turbo"),
            ModelResolution::Known {
                model: "gpt-4-turbo".to_string(),
                tokenizer: "cl100k_base".to_string()
            }
        );
        assert_eq!(
            resolve_model("CLAUDE-3-5-SONNET"),
            ModelResolution::Unknown {
                requested: "CLAUDE-3-5-SONNET".to_string()
            }
        );
        // A locally served model gets no tokenizer claim either.
        assert_eq!(
            resolve_model("qwen2.5:7b"),
            ModelResolution::Unknown {
                requested: "qwen2.5:7b".to_string()
            }
        );
    }

    #[test]
    fn provider_delta_is_signed_in_both_directions() {
        let body = br#"{"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120}}"#;
        // Local count larger than the provider's prompt count: a negative delta.
        let mut under = spec();
        under.local_after_tokens = Some(150);
        let (_, events) = forward(body, under);
        assert_eq!(events[0].provider_delta_tokens, Some(-50));

        // Local count smaller: positive. The provider's completion tokens never enter the delta,
        // which is why this is 100 - 60 rather than 120 - 60.
        let mut over = spec();
        over.local_after_tokens = Some(60);
        let (_, events) = forward(body, over);
        assert_eq!(events[0].provider_delta_tokens, Some(40));

        // Without a local count there is no delta to publish — not zero.
        let (_, events) = forward(body, spec());
        assert_eq!(events[0].provider_delta_tokens, None);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
        assert_eq!(events[0].provider_usage.unwrap().total(), Some(120));
    }

    #[test]
    fn a_provider_that_reports_only_a_total_publishes_usage_but_no_delta() {
        let mut template = spec();
        template.local_after_tokens = Some(30);
        let (_, events) = forward(b"{\"usage\":{\"total_tokens\":42}}", template);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
        assert_eq!(events[0].provider_usage.unwrap().total(), Some(42));
        assert_eq!(events[0].provider_delta_tokens, None);
    }

    #[test]
    fn fragmented_sse_usage_is_found_and_every_byte_is_forwarded() {
        let body = concat!(
            "event: message_start\r\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":11,\"output_tokens\":1,\"cache_read_input_tokens\":5,\"cache_creation_input_tokens\":10,\"cache_creation\":{\"ephemeral_1h_input_tokens\":7,\"ephemeral_5m_input_tokens\":3}}}}\r\n\r\n",
            ": keep-alive\n\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n",
            "data: [DONE]\n\n"
        );
        let (events, sink) = collector();
        let mut reader =
            MeasurementReader::new(OneByte(Cursor::new(body.as_bytes().to_vec())), spec(), sink);
        let mut forwarded = Vec::new();
        reader.read_to_end(&mut forwarded).unwrap();
        drop(reader);

        assert_eq!(String::from_utf8(forwarded).unwrap(), body);
        let events = events.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].completion, CompletionState::Completed);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
        assert_eq!(
            serde_json::to_value(events[0].provider_usage.unwrap()).unwrap(),
            serde_json::json!({"prompt_tokens":11,"completion_tokens":7,"total_tokens":null,"cache_read_tokens":5,"cache_write_tokens":10,"cache_write_1h_tokens":7})
        );
    }

    #[test]
    fn responses_usage_reports_cache_and_reasoning_without_changing_totals() {
        let body = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"usage\":null}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":18,\"output_tokens\":7,\"total_tokens\":25,\"input_tokens_details\":{\"cached_tokens\":10,\"cache_write_tokens\":2},\"output_tokens_details\":{\"reasoning_tokens\":4}}}}\n\n",
        );
        let (forwarded, events) = forward(body.as_bytes(), spec());
        assert_eq!(forwarded, body.as_bytes());
        let usage = events[0].provider_usage.unwrap();
        assert_eq!(usage.total(), Some(25));
        assert_eq!(
            serde_json::to_value(usage).unwrap(),
            serde_json::json!({
                "prompt_tokens":18,"completion_tokens":7,"total_tokens":25,"cache_read_tokens":10,"cache_write_tokens":2,"reasoning_tokens":4
            })
        );
    }

    #[test]
    fn chat_usage_preserves_reported_zero_and_omits_unreported_fields() {
        let body = br#"{"usage":{"prompt_tokens":13,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens_details":{"reasoning_tokens":2}}}"#;
        let (_, events) = forward(body, spec());
        assert_eq!(
            serde_json::to_value(events[0].provider_usage.unwrap()).unwrap(),
            serde_json::json!({
                "prompt_tokens":13,"completion_tokens":5,"total_tokens":null,"cache_read_tokens":0,"reasoning_tokens":2
            })
        );
    }

    #[test]
    fn repeated_cumulative_snapshots_are_not_double_counted() {
        let snapshot = "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n";
        let body = format!("{snapshot}{snapshot}{snapshot}");
        let (_, events) = forward(body.as_bytes(), spec());
        assert_eq!(events.len(), 1);
        let usage = events[0].provider_usage.unwrap();
        assert_eq!(usage.prompt_tokens, Some(10));
        assert_eq!(usage.completion_tokens, Some(5));
        assert_eq!(usage.total(), Some(15));
    }

    #[test]
    fn staged_snapshots_merge_instead_of_overwriting_with_nulls() {
        let body = concat!(
            "data: {\"usage\":{\"prompt_tokens\":9,\"total_tokens\":9}}\n\n",
            "data: {\"usage\":{\"completion_tokens\":4,\"total_tokens\":13}}\n\n"
        );
        let (_, events) = forward(body.as_bytes(), spec());
        let usage = events[0].provider_usage.unwrap();
        assert_eq!(usage.prompt_tokens, Some(9));
        assert_eq!(usage.completion_tokens, Some(4));
        assert_eq!(usage.total(), Some(13));
    }

    #[test]
    fn missing_usage_stays_absent_rather_than_zero() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
        let (forwarded, events) = forward(body.as_bytes(), spec());
        assert_eq!(String::from_utf8(forwarded).unwrap(), body);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Absent);
        assert_eq!(events[0].provider_usage, None);
        assert_eq!(events[0].provider_delta_tokens, None);
    }

    #[test]
    fn malformed_usage_disables_accounting_without_touching_the_body() {
        // A valid snapshot followed by a corrupt event: the corrupt event wins, because a
        // partially readable body cannot support a trustworthy count.
        let body = concat!(
            "data: {\"usage\":{\"total_tokens\":42}}\n\n",
            "data: {not json at all\n\n",
            "data: [DONE]\n\n"
        );
        let (forwarded, events) = forward(body.as_bytes(), spec());
        assert_eq!(String::from_utf8(forwarded).unwrap(), body);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Malformed);
        assert_eq!(events[0].provider_usage, None);
        assert_eq!(events[0].completion, CompletionState::Completed);
    }

    #[test]
    fn malformed_counter_suppresses_partial_usage_even_after_valid_snapshots() {
        for invalid in [
            r#"{"usage":{"prompt_tokens":7,"completion_tokens":-1}}"#,
            r#"{"usage":{"input_tokens":7,"prompt_tokens":8}}"#,
            r#"{"message":{"usage":{"input_tokens":7,"cache_read_input_tokens":"4"}}}"#,
            r#"{"message":{"usage":{"input_tokens":7,"cache_creation":{"ephemeral_1h_input_tokens":false}}}}"#,
            r#"{"response":{"usage":{"input_tokens":7,"input_tokens_details":{"cached_tokens":0.5}}}}"#,
            r#"{"usage":{"output_tokens":7,"output_tokens_details":[]}}"#,
            r#"{"usage":{"completion_tokens":7,"completion_tokens_details":{"reasoning_tokens":-1}}}"#,
            r#"{"prompt_eval_count":7,"eval_count":"1"}"#,
        ] {
            let body =
                format!("data: {{\"usage\":{{\"total_tokens\":42}}}}\n\ndata: {invalid}\n\n");
            let (forwarded, events) = forward(body.as_bytes(), spec());
            assert_eq!(forwarded, body.as_bytes());
            assert_eq!(
                events[0].usage_disposition,
                UsageDisposition::Malformed,
                "{invalid}"
            );
            assert_eq!(events[0].provider_usage, None);
        }
    }

    #[test]
    fn duplicate_usage_keys_do_not_survive_document_or_line_fallback() {
        for body in [
            r#"{"usage":{"total_tokens":8,"total\u005ftokens":7}}"#,
            "{\"eval_count\":1}\n{\"eval_count\":2,\"eval_count\":3}\n",
            "data: {\"usage\":null,\"usage\":{\"total_tokens\":8}}\n\n",
        ] {
            let (forwarded, events) = forward(body.as_bytes(), spec());
            assert_eq!(forwarded, body.as_bytes());
            assert_eq!(events[0].usage_disposition, UsageDisposition::Malformed);
            assert_eq!(events[0].provider_usage, None);
        }
    }

    #[test]
    fn consistent_aliases_nullable_details_and_extensions_are_accepted() {
        let body = br#"{"usage":{"prompt_tokens":7,"input_tokens":7,"output_tokens":null,"input_tokens_details":null,"prompt_tokens_details":{"cached_tokens":0},"future":"unknown"}}"#;
        let (forwarded, events) = forward(body, spec());
        assert_eq!(forwarded, body);
        let usage = events[0].provider_usage.unwrap();
        assert_eq!(usage.prompt_tokens, Some(7));
        assert_eq!(usage.completion_tokens, None);
        assert_eq!(usage.cache_read_tokens, Some(0));
    }

    #[test]
    fn usage_with_no_known_counter_counts_as_malformed() {
        let body = "data: {\"usage\":{\"prompt_tokens\":\"many\"}}\n\n";
        let (_, events) = forward(body.as_bytes(), spec());
        assert_eq!(events[0].usage_disposition, UsageDisposition::Malformed);
        assert_eq!(events[0].provider_usage, None);
    }

    #[test]
    fn null_usage_is_absent_not_malformed() {
        // Several providers emit `"usage": null` on every chunk but the last.
        let body = "data: {\"usage\":null}\n\ndata: {\"usage\":null}\n\n";
        let (_, events) = forward(body.as_bytes(), spec());
        assert_eq!(events[0].usage_disposition, UsageDisposition::Absent);
    }

    #[test]
    fn newline_delimited_json_is_read_as_one_object_per_line() {
        // Ollama's streaming chat: every byte is an object, the whole body is not a document.
        // Regression for a body that previously failed to parse as one document and was reported
        // as `malformed`, suppressing the counts the final object does carry.
        let body = concat!(
            "{\"model\":\"qwen2.5:7b\",\"message\":{\"content\":\"TO\"},\"done\":false}\n",
            "{\"model\":\"qwen2.5:7b\",\"message\":{\"content\":\"KEN\"},\"done\":false}\n",
            "{\"model\":\"qwen2.5:7b\",\"done\":true,\"done_reason\":\"stop\",",
            "\"prompt_eval_count\":26,\"eval_count\":3,\"total_duration\":100}\n"
        );
        let mut template = spec();
        template.local_after_tokens = Some(21);
        template.model = Some(resolve_model("qwen2.5:7b"));
        let (forwarded, events) = forward(body.as_bytes(), template);
        assert_eq!(String::from_utf8(forwarded).unwrap(), body);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
        let usage = events[0].provider_usage.unwrap();
        // `prompt_eval_count`/`eval_count` are accepted as the prompt/completion equivalent.
        assert_eq!(usage.prompt_tokens, Some(26));
        assert_eq!(usage.completion_tokens, Some(3));
        assert_eq!(usage.total(), Some(29));
        assert_eq!(events[0].provider_delta_tokens, Some(5));
    }

    #[test]
    fn newline_delimited_json_without_counters_stays_absent_not_malformed() {
        // The early chunks of the same stream carry no counters; a chunk that is simply a chunk
        // must not be mistaken for a corrupt one.
        let body = concat!(
            "{\"message\":{\"content\":\"a\"},\"done\":false}\n",
            "{\"message\":{\"content\":\"b\"},\"done\":true,\"done_reason\":\"stop\"}\n"
        );
        let (_, events) = forward(body.as_bytes(), spec());
        assert_eq!(events[0].usage_disposition, UsageDisposition::Absent);
        assert_eq!(events[0].provider_usage, None);
    }

    #[test]
    fn a_document_with_no_line_that_is_an_object_is_still_malformed() {
        // The per-line retry must not rescue a genuinely broken document into a clean "absent".
        let body = b"{\"choices\": [{\"message\": {\"content\": \"hi\"}}],\n  \"usage\": {\n";
        let (_, events) = forward(body, spec());
        assert_eq!(events[0].usage_disposition, UsageDisposition::Malformed);
        assert_eq!(events[0].provider_usage, None);
    }

    #[test]
    fn an_unterminated_body_over_the_scan_bound_stops_accounting_but_still_forwards() {
        let body = vec![b'x'; MAX_SCAN_BYTES + 2_048];
        let (forwarded, events) = forward(&body, spec());
        assert_eq!(forwarded, body);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Oversized);
        assert_eq!(events[0].provider_usage, None);
    }

    #[test]
    fn a_deadline_read_error_yields_one_timed_out_event() {
        let body = b"data: {\"usage\":{\"total_tokens\":5}}\n\n";
        let (events, sink) = collector();
        let mut reader = MeasurementReader::new(
            FailsAfter::new(Cursor::new(body.to_vec()), ErrorKind::TimedOut),
            spec(),
            sink,
        );
        let mut forwarded = Vec::new();
        let error = reader.read_to_end(&mut forwarded).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        drop(reader);

        let events = events.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "a terminal state must be reported once");
        assert_eq!(events[0].completion, CompletionState::TimedOut);
        assert_eq!(events[0].usage_disposition, UsageDisposition::Reported);
    }

    #[test]
    fn an_empty_read_does_not_complete_an_inflight_body() {
        let (events, sink) = collector();
        let mut reader = MeasurementReader::new(
            FailsAfter::new(Cursor::new(b"partial"), ErrorKind::UnexpectedEof),
            spec(),
            sink,
        );
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        assert!(events.lock().unwrap().is_empty());

        let mut forwarded = Vec::new();
        assert_eq!(
            reader.read_to_end(&mut forwarded).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        assert_eq!(forwarded, b"partial");
        drop(reader);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].completion, CompletionState::Cancelled);
    }

    #[test]
    fn abandoning_a_body_yields_one_cancelled_event() {
        let body = b"data: {\"usage\":{\"total_tokens\":5}}\n\ndata: still going\n\n";
        let (events, sink) = collector();
        {
            let mut reader = MeasurementReader::new(Cursor::new(body.to_vec()), spec(), sink);
            let mut first = [0u8; 8];
            reader.read_exact(&mut first).unwrap();
            // Drop without reaching the end of the body: the peer went away.
        }
        let events = events.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].completion, CompletionState::Cancelled);
    }

    #[test]
    fn an_event_line_round_trips_and_an_unknown_version_is_refused() {
        let mut template = spec();
        template.session_id = Some(opaque_id("session-42"));
        template.model = Some(resolve_model("gpt-4o-mini"));
        template.estimator = Some(EstimatorInfo {
            backend: "tiktoken".to_string(),
            model: Some("o200k_base".to_string()),
            is_exact: true,
        });
        template.local_before_tokens = Some(120);
        template.local_after_tokens = Some(90);
        template.local_transform_micros = Some(410);
        let (_, events) = forward(
            b"data: {\"usage\":{\"total_tokens\":102}}\n\n",
            template.clone(),
        );
        let line = format_event_line(&events[0]).unwrap();
        assert!(line.starts_with(EVENT_LOG_PREFIX));
        assert_eq!(parse_event_line(&line).unwrap().unwrap(), events[0]);
        assert!(parse_event_line("GET /v1/chat/completions -> 200 (3ms)").is_none());

        let mut future = serde_json::to_value(&events[0]).unwrap();
        future["schema_version"] = "2.0".into();
        let future = format!("{EVENT_LOG_PREFIX} {future}");
        assert!(parse_event_line(&future).unwrap().is_err());
    }

    #[test]
    fn opaque_ids_are_stable_across_attempts_and_do_not_echo_the_raw_value() {
        assert_eq!(opaque_id("session-42"), opaque_id("session-42"));
        assert_ne!(opaque_id("session-42"), opaque_id("session-43"));
        assert_eq!(opaque_id("session-42").len(), 16);
        assert!(!opaque_id("sk-super-secret-session").contains("secret"));
    }

    #[test]
    fn local_counts_serialize_unavailable_fields_as_null_not_zero() {
        let mut template = spec();
        template.local_before_tokens = Some(40);
        let (_, events) = forward(b"data: [DONE]\n\n", template);
        let json = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(json["local_before_tokens"], 40);
        assert!(json["local_after_tokens"].is_null());
        assert!(json["provider_usage"].is_null());
        assert!(json["provider_delta_tokens"].is_null());
        assert!(json["local_transform_micros"].is_null());
        assert_eq!(json["usage_disposition"], "absent");
        assert_eq!(json["completion"], "completed");
    }

    #[test]
    fn canonical_v1_measurement_event_fixture_round_trips_without_schema_drift() {
        let expected: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/measurement_event_v1.json"
        ))
        .unwrap();
        let event: MeasurementEvent = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(serde_json::to_value(event).unwrap(), expected);

        let schema: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/measurement_event_v1.schema.json"
        ))
        .unwrap();
        let expected_keys = expected.as_object().unwrap().keys().collect::<Vec<_>>();
        let schema_keys = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| !matches!(key.as_str(), "stable_prefix_sha256" | "prefix_alignment"))
            .collect::<Vec<_>>();
        assert_eq!(schema_keys, expected_keys);
        assert_eq!(
            schema["required"].as_array().unwrap().len(),
            expected_keys.len()
        );
    }

    #[test]
    fn a_synthetic_session_reconciles_its_usage_aggregates_exactly() {
        // One session, three attempts: usage reported, usage absent, usage unusable. Only the
        // reported attempt contributes a provider number, and the deltas sum to exactly
        // (provider total - local total) because every delta is computed from the same two sides.
        let session = opaque_id("synthetic-session");
        let build = |attempt: u32, local_after: Option<usize>, body: &[u8]| {
            let mut template = spec();
            template.session_id = Some(session.clone());
            template.attempt = attempt;
            template.local_after_tokens = local_after;
            forward(body, template).1.remove(0)
        };
        let events = [
            build(
                1,
                Some(40),
                b"data: {\"usage\":{\"prompt_tokens\":90,\"completion_tokens\":12}}\n\n",
            ),
            build(
                2,
                Some(50),
                b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            ),
            build(3, Some(7), b"data: {not json\n\n"),
        ];

        assert!(
            events
                .iter()
                .all(|event| event.session_id == events[0].session_id)
        );
        assert_eq!(
            events
                .iter()
                .map(|event| (event.attempt, event.usage_disposition))
                .collect::<Vec<_>>(),
            vec![
                (1, UsageDisposition::Reported),
                (2, UsageDisposition::Absent),
                (3, UsageDisposition::Malformed),
            ]
        );

        let provider_prompt_total: usize = events
            .iter()
            .filter_map(|event| event.provider_usage.and_then(|usage| usage.prompt_tokens))
            .sum();
        let provider_total_tokens: usize = events
            .iter()
            .filter_map(|event| event.provider_usage.and_then(|usage| usage.total()))
            .sum();
        let local_total: usize = events
            .iter()
            .filter_map(|event| event.local_after_tokens)
            .sum();
        let delta_total: i64 = events
            .iter()
            .filter_map(|event| event.provider_delta_tokens)
            .sum();
        // A delta exists only where both sides are known, so the reconciliation has to use that
        // same subset: folding the two usage-less attempts' local counts into the right-hand side
        // would show a discrepancy that is really just absence, not drift.
        let local_total_where_usage_reported: usize = events
            .iter()
            .filter(|event| event.provider_delta_tokens.is_some())
            .filter_map(|event| event.local_after_tokens)
            .sum();

        assert_eq!(provider_total_tokens, 102);
        assert_eq!(provider_prompt_total, 90);
        assert_eq!(local_total, 97);
        assert_eq!(local_total_where_usage_reported, 40);
        assert_eq!(
            delta_total,
            provider_prompt_total as i64 - local_total_where_usage_reported as i64
        );
    }
}
