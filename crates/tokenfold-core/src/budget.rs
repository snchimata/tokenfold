use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::codec::OutputEncoding;
use crate::errors::TokenFoldError;
use crate::input::{CompressionInput, InputFormat};
use crate::retrieval_store::RetrievalStore;
use crate::token_estimator::TokenEstimator;

/// Placeholder floor for `retrieval_ttl_seconds` whenever `lossy` is set — see
/// `CompressionPolicyBuilder::build`'s lossy validation. The exact retention policy is still an
/// open owner decision, not yet confirmed; this value only needs to be "clearly more than
/// instant," not final.
pub const MIN_LOSSY_TTL_SECONDS: u64 = 86_400;

/// Policy for the provider unit adapter. Role opt-ins never authorize changes to assistant text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct RolePolicy {
    pub compress_user_messages: bool,
    pub compress_system: bool,
    /// Optional rewrites may not alter the first N provider items, even in lossless mode.
    pub frozen_prefix_messages: usize,
}

/// Optional size gates. Zero leaves that gate disabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct SizeThresholds {
    pub min_unit_tokens: usize,
    pub min_lossy_tokens: usize,
    pub min_items: usize,
    pub shell_lossy_min_chars: usize,
}

impl SizeThresholds {
    pub fn shell_size_allowed(self, bytes: &[u8]) -> bool {
        self.shell_lossy_min_chars == 0
            || String::from_utf8_lossy(bytes)
                .chars()
                .take(self.shell_lossy_min_chars)
                .count()
                == self.shell_lossy_min_chars
    }
}

#[derive(Clone)]
struct SharedRetrievalStore(Arc<RetrievalStore>);

impl std::fmt::Debug for SharedRetrievalStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedRetrievalStore")
    }
}

impl PartialEq for SharedRetrievalStore {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Optional, request-scoped relevance scoring. Never grants permission to omit text.
pub trait ProseScorer: Send + Sync {
    fn scores(&self, query: &str, groups: &[String]) -> Option<Vec<f64>>;
}

#[derive(Clone)]
pub(crate) struct SharedScorer(pub Arc<dyn ProseScorer>);

impl std::fmt::Debug for SharedScorer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedScorer")
    }
}

impl PartialEq for SharedScorer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

// NOT Eq: `lossy_ratio` holds an f64 (same precedent as `CompressionOutput`/`CompressionReport`).
#[derive(Debug, Clone, PartialEq)]
pub struct CompressionPolicy {
    pub target_tokens: Option<usize>,
    /// Time budget for optional compression stages, in milliseconds.
    pub deadline_ms: Option<u64>,
    pub thresholds: SizeThresholds,
    pub role_policy: RolePolicy,
    /// Additional tool results that must stay inline; defaults are always enforced by the adapter.
    pub excluded_tools: BTreeSet<String>,
    /// Additive exclusions for provider tool results. No replacement code runs.
    pub protection_rules: BTreeSet<crate::config::ProtectionRule>,
    /// Keep recognized file reads protected from pruning unless the call identifies a data file.
    pub protect_reads: bool,
    /// Allow retrieval-backed replacement of superseded reads in reversible provider requests.
    pub read_lifecycle: bool,
    /// Number of most recent user-led turns to keep free of information-removing edits.
    pub protect_recent_turns: usize,
    pub tool_pruning: BTreeMap<String, ToolPruningLimits>,
    pub(crate) pruning_max_items: Option<usize>,
    pub reserve_output_tokens: usize,
    pub preset: Preset,
    pub task_scope: TaskScope,
    pub encoding: OutputEncoding,
    /// Explicit representation for 0.7 entrypoints. Archived low-level callers can still
    /// select their legacy compressor matrix by leaving this unset.
    pub representation: Option<Representation>,
    /// A 0.7 permission boundary. Unset only for legacy low-level callers.
    pub fidelity: Option<Fidelity>,
    allow_unrecoverable: bool,
    /// Do not publish evidence until the exact target is met; callers must gate the payload too.
    pub require_target: bool,
    pub pruning: Option<PruningPolicy>,
    pub preserve_latest_user_message: bool,
    pub disabled: Vec<String>,
    /// CLI `--experimental`: enables transforms with `ModeEntry.experimental == true`
    /// (currently `diff_compaction`; `log_compaction` was promoted out of `--experimental`
    /// after the Phase 5 fidelity gate, see `modes::ALL_ENTRIES`) at their validated ratio band.
    pub experimental: bool,
    proxy_tool_folds: bool,
    /// CLI `--enable <id>`: force-enable a specific transform ID even though its preset-matrix
    /// entry doesn't enable it for the current preset. Still requires `experimental` for any
    /// transform whose `ModeEntry.experimental == true` (see `modes::pipeline_for`).
    pub enable: Vec<String>,
    /// When true, and the full pre-transform input contains no secret-shaped content,
    /// `pipeline::compress_with_estimator` persists it to the reversible evidence store
    /// (`retrieval_backend`/`retrieval_store_path`) under its SHA-256 hash.
    pub store_originals: bool,
    /// The evidence-store namespace stored-original entries are keyed under (see
    /// `retrieval_store::RetrievalStore::store`).
    pub retrieval_namespace: String,
    /// TTL passed to `RetrievalStore::store` for newly stored originals. `None` means
    /// "use `retrieval_store::DEFAULT_TTL_SECONDS`" (this is a *default*, not "never expire" —
    /// that per-entry meaning belongs to `RetrievalStore::store`'s own `ttl_seconds` parameter).
    pub retrieval_ttl_seconds: Option<u64>,
    /// Admission limit for new originals; quota failure keeps source data inline.
    pub(crate) retrieval_max_store_bytes: Option<u64>,
    /// Backend name passed to `RetrievalStore::open` ("memory" | "filesystem" |
    /// "sqlite" — the latter fails clearly, handled as best-effort skip, see
    /// `pipeline::maybe_store_originals`).
    pub retrieval_backend: String,
    /// Filesystem backend root override. `None` means
    /// `retrieval_store::default_store_path()`.
    pub retrieval_store_path: Option<PathBuf>,
    retrieval_store_handle: Option<SharedRetrievalStore>,
    /// Opt-in lossy JSON array-item selection: array items are dropped and replaced by a
    /// recoverable `$tf_ref` marker. `None` (the default) means the lossless pipeline is
    /// untouched — this field is set only by an explicit CLI flag, never derived from
    /// `preset`/`experimental`, and is deliberately NOT part of `modes.rs`/`ALL_ENTRIES`: it is a
    /// fundamentally different category (data-lossy, not just structurally-lossy-but-reversible)
    /// from every other transform in this crate. See `pipeline::apply_lossy_reduction`.
    pub lossy: Option<LossyPath>,
    /// BEST-EFFORT selection hint, not an enforced budget: how aggressively to prune, as the
    /// fraction (0.0..=1.0) of the prunable pool's own estimated token cost to keep when `lossy`
    /// is set. It parameterizes `transforms::json_prune`'s selection walk and is deliberately
    /// never re-checked against the final serialized document — the achieved whole-document ratio
    /// will differ, since the pool excludes preserved arrays, all non-array content, and items
    /// cheaper than the `$tf_ref` marker that would replace them, and since
    /// `pipeline::apply_lossy_reduction` discards a whole prune that fails to beat the lossless
    /// pipeline. `target_tokens` is the enforced ceiling; this is not. Ignored when `lossy` is
    /// `None`.
    pub lossy_ratio: f64,
    /// Dot-separated paths (see `transforms::json_prune::LossyOptions::preserve_paths`) whose
    /// arrays must never be pruned. Ignored when `lossy` is `None`.
    pub lossy_preserve: Vec<String>,
    pub(crate) pruning_query: Option<crate::relevance::PruningQuery>,
    pub(crate) prose_scorer: Option<SharedScorer>,
    provider_prose_query: Option<crate::relevance::PruningQuery>,
    pub(crate) preserve_patterns: Option<crate::transforms::json_prune::PreservePatterns>,
    #[doc(hidden)]
    pub sdk_allowed_unit_paths: Option<BTreeSet<String>>,
    #[doc(hidden)]
    pub sdk_inspect_units: bool,
    pub(crate) sdk_input_rate_nanos: Option<u64>,
    pub(crate) sdk_model: Option<&'static crate::models::ModelSpec>,
    /// True for a side-effect-free preview (`tokenfold inspect` / `compress --dry-run`): the
    /// projected output/savings are computed exactly as a real run would, but
    /// `pipeline::maybe_store_originals`/`apply_lossy_reduction` must not perform any real
    /// `RetrievalStore` write.
    ///
    /// `pub(crate)`, settable only via [`CompressionPolicyBuilder::preview`]. It was a plain
    /// `pub` field, which made it a footgun for library callers: a preview run's output can carry
    /// `$tf_ref` markers whose targets were deliberately never persisted, so flipping this on an
    /// otherwise ordinary policy and feeding `CompressionOutput::bytes` to a model yields
    /// references that resolve to nothing. Callers who want the projection must ask for it by
    /// name and are told, right here, that the bytes are a projection to measure — not to ship.
    pub(crate) preview: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Conservative,
    Balanced,
    Aggressive,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Representation {
    #[default]
    Json,
    Folded,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fidelity {
    #[default]
    Lossless,
    Reversible,
    Lossy,
}

impl std::fmt::Display for Fidelity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Lossless => "lossless",
            Self::Reversible => "reversible",
            Self::Lossy => "lossy",
        })
    }
}

impl std::str::FromStr for Fidelity {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "lossless" => Ok(Self::Lossless),
            "reversible" => Ok(Self::Reversible),
            "lossy" => Ok(Self::Lossy),
            _ => Err("fidelity must be lossless, reversible, or lossy"),
        }
    }
}

impl std::str::FromStr for Representation {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "json" => Ok(Self::Json),
            "folded" => Ok(Self::Folded),
            _ => Err("representation must be json or folded"),
        }
    }
}

/// Selection backend for opt-in lossy JSON pruning. `Heuristic` is the only Phase 1
/// implementation; a future `Select` (Tokenfold Select as the scorer) is Phase 2 and not
/// implemented — deliberately a single-variant enum for now rather than a bare `bool`, since the
/// CLI already speaks of this as choosing an algorithm (`--lossy heuristic`), not toggling a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LossyPath {
    Heuristic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PruningPolicy {
    pub keep_ratio: Option<f64>,
    pub preserve_paths: Vec<String>,
    pub retrieval_store: Option<PathBuf>,
    pub retrieval_namespace: Option<String>,
}

/// Optional limits for a single matched provider tool result, not extra pruning permission.
#[derive(Debug, Default, Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolPruningLimits {
    pub max_items: Option<usize>,
    pub keep_ratio: Option<f64>,
}

impl ToolPruningLimits {
    pub(crate) fn validate(self) -> Result<(), TokenFoldError> {
        if self
            .max_items
            .is_some_and(|n| n == 0 || n as u64 > crate::fit::MAX_SAFE_INTEGER)
            || self
                .keep_ratio
                .is_some_and(|ratio| !(0.0 < ratio && ratio <= 1.0))
        {
            return Err(TokenFoldError::ConfigError(
                "tool max_items must be a positive safe integer and keep_ratio must be in (0, 1]"
                    .into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskScope {
    All,
    General,
    CodeReview,
    ChangeSummary,
    Debugging,
    Generation,
    ApiOverview,
    RetrievalQa,
    AgentHistory,
}

impl CompressionPolicy {
    /// Derive a preview policy for a matched tool, after the adapter has checked protections.
    #[doc(hidden)]
    pub fn for_tool_pruning(&self, name: &str, cap: Option<usize>) -> Option<Self> {
        let limits = self.tool_pruning.get(name)?;
        self.pruning.as_ref()?;
        let mut scoped = self.clone();
        if let Some(ratio) = limits.keep_ratio {
            scoped.pruning.as_mut()?.keep_ratio = Some(ratio);
            scoped.lossy_ratio = ratio;
        }
        scoped.pruning_max_items = cap.or(limits.max_items);
        Some(scoped)
    }

    #[doc(hidden)]
    pub fn proxy_tool_folds(&self) -> bool {
        self.proxy_tool_folds
            && self.fidelity == Some(Fidelity::Lossless)
            && !self.disabled.iter().any(|id| id == "native_folds")
    }

    #[doc(hidden)]
    pub fn sdk_model(&self) -> Option<&'static crate::models::ModelSpec> {
        self.sdk_model
    }

    /// Optional C43 guard: only an explicitly supplied, authorized store handle may be probed.
    pub fn original_rewrite_guard(
        &self,
        bytes: &[u8],
        expired: impl FnMut() -> bool,
    ) -> Option<&'static str> {
        let store = self.retrieval_store_handle.as_ref()?;
        match store
            .0
            .contains_live_original(&self.retrieval_namespace, bytes, expired)
        {
            Some(true) => Some("stored_original"),
            Some(false) => None,
            None => Some("retrieval_probe_unavailable"),
        }
    }

    pub(crate) fn open_retrieval_store(&self) -> Result<Arc<RetrievalStore>, TokenFoldError> {
        if let Some(store) = &self.retrieval_store_handle {
            return Ok(Arc::clone(&store.0));
        }
        RetrievalStore::open(
            &self.retrieval_backend,
            "sha256",
            self.retrieval_store_path.clone(),
        )
        .map(Arc::new)
    }

    pub fn retrieval_max_store_bytes(&self) -> Option<u64> {
        self.retrieval_max_store_bytes
    }

    /// Whether compression may compute a candidate but must not publish state.
    pub fn is_preview(&self) -> bool {
        self.preview
    }

    pub fn builder() -> CompressionPolicyBuilder {
        CompressionPolicyBuilder::default()
    }

    pub(crate) fn pruning_enabled(&self) -> bool {
        self.lossy.is_some()
            && !self
                .disabled
                .iter()
                .any(|id| id == crate::transforms::json_prune::TRANSFORM_ID)
    }

    pub fn with_prose_scorer(mut self, scorer: Arc<dyn ProseScorer>) -> Self {
        self.prose_scorer = Some(SharedScorer(scorer));
        self
    }

    pub(crate) fn text_selection_enabled(&self) -> bool {
        self.query_text_enabled(crate::transforms::text_select::TRANSFORM_ID)
    }

    pub(crate) fn record_selection_enabled(&self) -> bool {
        self.query_text_enabled(crate::transforms::record_select::TRANSFORM_ID)
    }

    pub(crate) fn search_selection_enabled(&self) -> bool {
        self.query_text_enabled(crate::transforms::search::SELECT_ID)
    }

    #[doc(hidden)]
    pub fn structured_text_enabled(&self) -> bool {
        self.table_selection_enabled()
            || self.config_compact_enabled()
            || self.html_extraction_enabled()
    }

    #[doc(hidden)]
    pub fn html_extraction_enabled(&self) -> bool {
        cfg!(feature = "html")
            && self.enable.iter().any(|value| value == "html_extract")
            && self.reversible_selection_enabled("html_extract")
    }

    pub(crate) fn table_selection_enabled(&self) -> bool {
        let id = crate::transforms::table::TRANSFORM_ID;
        self.enable.iter().any(|value| value == id) && self.reversible_selection_enabled(id)
    }

    pub(crate) fn config_compact_enabled(&self) -> bool {
        let id = crate::transforms::config::TRANSFORM_ID;
        self.enable.iter().any(|value| value == id) && self.reversible_selection_enabled(id)
    }

    #[doc(hidden)]
    pub fn log_selection_enabled(&self) -> bool {
        self.reversible_selection_enabled(crate::transforms::log_select::TRANSFORM_ID)
    }

    #[doc(hidden)]
    pub fn terminal_cleanup_enabled(&self) -> bool {
        let id = crate::transforms::terminal::ID;
        self.enable.iter().any(|value| value == id)
            && !self.disabled.iter().any(|value| value == id)
    }

    #[doc(hidden)]
    pub fn terminal_elision_enabled(&self) -> bool {
        self.terminal_cleanup_enabled()
            && self.reversible_selection_enabled(crate::transforms::terminal::ID)
    }

    #[doc(hidden)]
    pub fn mixed_sections_enabled(&self) -> bool {
        let id = crate::transforms::mixed::ID;
        self.enable.iter().any(|value| value == id)
            && !self.disabled.iter().any(|value| value == id)
    }

    #[doc(hidden)]
    pub fn mixed_selection_enabled(&self) -> bool {
        self.mixed_sections_enabled()
            && self.reversible_selection_enabled(crate::transforms::mixed::ID)
    }

    #[doc(hidden)]
    pub fn diff_selection_enabled(&self) -> bool {
        self.reversible_selection_enabled(crate::transforms::diff::SELECT_ID)
    }

    fn reversible_selection_enabled(&self, transform: &str) -> bool {
        self.fidelity == Some(Fidelity::Reversible)
            && self.pruning.is_some()
            && !self.disabled.iter().any(|id| id == transform)
    }

    fn query_text_enabled(&self, transform: &str) -> bool {
        self.fidelity == Some(Fidelity::Reversible)
            && self.prose_query().is_some()
            && !self.disabled.iter().any(|id| id == transform)
    }

    pub(crate) fn prose_query(&self) -> Option<&crate::relevance::PruningQuery> {
        self.provider_prose_query
            .as_ref()
            .or(self.pruning_query.as_ref())
    }

    pub(crate) fn large_string_offload_enabled(&self) -> bool {
        self.fidelity == Some(Fidelity::Reversible)
            && self.pruning.is_some()
            && self.lossy_ratio < 1.0
            && !self
                .disabled
                .iter()
                .any(|id| id == crate::transforms::json_string_offload::TRANSFORM_ID)
    }

    pub(crate) fn numeric_summary_enabled(&self) -> bool {
        let id = crate::transforms::json_numeric_summary::ID;
        self.enable.iter().any(|value| value == id)
            && self.reversible_selection_enabled(id)
            && self
                .retrieval_store_handle
                .as_ref()
                .map_or(self.retrieval_backend == "filesystem", |store| {
                    matches!(store.0.as_ref(), RetrievalStore::Filesystem { .. })
                })
    }

    #[doc(hidden)]
    pub fn cross_turn_dedup_enabled(&self) -> bool {
        let id = crate::modes::CROSS_TURN_DEDUP_ID;
        self.encoding == OutputEncoding::Json
            && self.enable.iter().any(|value| value == id)
            && !self.disabled.iter().any(|value| value == id)
    }

    /// Scope the latest user query to provider text results without changing JSON row ranking.
    #[doc(hidden)]
    pub fn for_prose_query(&self, query: &str) -> Option<Self> {
        let mut scoped = self.clone();
        scoped.provider_prose_query = Some(crate::relevance::PruningQuery::new(query)?);
        (scoped.text_selection_enabled()
            || scoped.record_selection_enabled()
            || scoped.search_selection_enabled()
            || scoped.log_selection_enabled()
            || scoped.table_selection_enabled()
            || scoped.mixed_selection_enabled())
        .then_some(scoped)
    }

    /// Re-checks the same invariants `CompressionPolicyBuilder::build` enforces, against the
    /// concrete built struct rather than the builder's `Option` fields. Every field here is
    /// `pub`, so a caller can construct or mutate a `CompressionPolicy` directly without ever
    /// going through the builder -- `pipeline::compress_with_estimator` calls this on every
    /// policy it receives so a hand-built policy can't silently skip the same fail-closed
    /// guarantees a builder-built one gets for free.
    pub fn validate(&self) -> Result<(), TokenFoldError> {
        for limits in self.tool_pruning.values() {
            limits.validate()?;
        }
        if self.require_target && self.target_tokens.is_none() {
            return Err(TokenFoldError::ConfigError(
                "a required target must specify target_tokens".into(),
            ));
        }
        match (self.fidelity, self.allow_unrecoverable) {
            (Some(Fidelity::Lossy), false) => {
                return Err(TokenFoldError::ConfigError(
                    "lossy fidelity requires explicit --allow-unrecoverable".into(),
                ));
            }
            (Some(Fidelity::Lossy), true) | (_, false) => {}
            (_, true) => {
                return Err(TokenFoldError::ConfigError(
                    "--allow-unrecoverable requires lossy fidelity".into(),
                ));
            }
        }
        if self.fidelity == Some(Fidelity::Lossless)
            && (self.pruning.is_some() || self.lossy.is_some())
        {
            return Err(TokenFoldError::ConfigError(
                "lossless fidelity cannot prune data".into(),
            ));
        }
        if self.representation == Some(Representation::Folded)
            && self.encoding == OutputEncoding::Toon
        {
            return Err(TokenFoldError::ConfigError(
                "folded representation cannot be combined with TOON encoding".into(),
            ));
        }
        if self.pruning_enabled() && self.encoding == OutputEncoding::Toon {
            return Err(TokenFoldError::ConfigError(
                "pruning cannot be combined with TOON encoding".into(),
            ));
        }
        if let Some(pruning) = &self.pruning {
            if pruning.keep_ratio.is_none() && self.target_tokens.is_none() {
                return Err(TokenFoldError::ConfigError(
                    "pruning requires target_tokens or keep_ratio".to_string(),
                ));
            }
            if pruning
                .keep_ratio
                .is_some_and(|ratio| !(0.0 < ratio && ratio <= 1.0))
            {
                return Err(TokenFoldError::ConfigError(
                    "keep_ratio must be greater than 0 and at most 1".to_string(),
                ));
            }
        }
        for id in &self.disabled {
            crate::modes::validate_compressor_id(id, true).map_err(TokenFoldError::ConfigError)?;
        }
        for id in &self.enable {
            crate::modes::validate_compressor_id(id, false).map_err(TokenFoldError::ConfigError)?;
        }
        if !(0.0..=1.0).contains(&self.lossy_ratio) {
            return Err(TokenFoldError::ConfigError(format!(
                "lossy_ratio must be between 0.0 and 1.0, got {}",
                self.lossy_ratio
            )));
        }
        let durable_operation = if self.pruning_enabled() && self.fidelity != Some(Fidelity::Lossy)
        {
            Some("lossy pruning")
        } else if self.numeric_summary_enabled() {
            Some("numeric summaries")
        } else {
            None
        };
        if let Some(operation) = durable_operation {
            // Design doc §4/§8: "must refuse to run when retrieval_backend == Memory or the TTL
            // is below a floor" -- a lossy run with no durable receipt is real data loss, not
            // "lossy but recoverable".
            let backend = match self
                .retrieval_store_handle
                .as_ref()
                .map(|store| store.0.as_ref())
            {
                Some(RetrievalStore::Memory(_)) => "memory",
                Some(RetrievalStore::Filesystem { .. }) => "filesystem",
                None => &self.retrieval_backend,
            };
            if backend != "filesystem" {
                return Err(TokenFoldError::ConfigError(format!(
                    "{operation} requires a durable retrieval backend (\"filesystem\"); \
                     {:?} would make dropped items unrecoverable",
                    backend
                )));
            }
            let effective_ttl = self
                .retrieval_ttl_seconds
                .unwrap_or(crate::retrieval_store::DEFAULT_TTL_SECONDS);
            if effective_ttl < MIN_LOSSY_TTL_SECONDS {
                return Err(TokenFoldError::ConfigError(format!(
                    "{operation} requires retrieval_ttl_seconds >= {MIN_LOSSY_TTL_SECONDS} \
                     (got {effective_ttl}); a near-immediate expiry has no real recoverability"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct CompressionPolicyBuilder {
    target_tokens: Option<usize>,
    deadline_ms: Option<u64>,
    thresholds: SizeThresholds,
    role_policy: RolePolicy,
    excluded_tools: BTreeSet<String>,
    protection_rules: BTreeSet<crate::config::ProtectionRule>,
    protect_reads: Option<bool>,
    read_lifecycle: bool,
    protect_recent_turns: usize,
    tool_pruning: BTreeMap<String, ToolPruningLimits>,
    reserve_output_tokens: Option<usize>,
    preset: Option<Preset>,
    task_scope: Option<TaskScope>,
    encoding: Option<OutputEncoding>,
    representation: Option<Representation>,
    fidelity: Option<Fidelity>,
    allow_unrecoverable: bool,
    require_target: bool,
    pruning: Option<PruningPolicy>,
    preserve_latest_user_message: Option<bool>,
    disabled: Vec<String>,
    experimental: bool,
    proxy_tool_folds: bool,
    enable: Vec<String>,
    store_originals: bool,
    retrieval_namespace: Option<String>,
    retrieval_ttl_seconds: Option<u64>,
    retrieval_max_store_bytes: Option<u64>,
    retrieval_backend: Option<String>,
    retrieval_store_path: Option<PathBuf>,
    retrieval_store_handle: Option<SharedRetrievalStore>,
    lossy: Option<LossyPath>,
    lossy_ratio: Option<f64>,
    lossy_preserve: Vec<String>,
    preserve_patterns: Option<crate::transforms::json_prune::PreservePatterns>,
    preview: bool,
}

impl CompressionPolicyBuilder {
    /// Host-owned shared store, taking precedence over the backend name and path.
    pub fn retrieval_store_handle(mut self, store: Arc<RetrievalStore>) -> Self {
        self.retrieval_store_handle = Some(SharedRetrievalStore(store));
        self
    }

    pub fn target_tokens(mut self, target_tokens: usize) -> Self {
        self.target_tokens = Some(target_tokens);
        self
    }

    pub fn require_target(mut self, required: bool) -> Self {
        self.require_target = required;
        self
    }

    pub fn deadline_ms(mut self, deadline_ms: u64) -> Self {
        self.deadline_ms = Some(deadline_ms);
        self
    }

    pub fn thresholds(mut self, thresholds: SizeThresholds) -> Self {
        self.thresholds = thresholds;
        self
    }

    pub fn role_policy(mut self, role_policy: RolePolicy) -> Self {
        self.role_policy = role_policy;
        self
    }

    pub fn protection_rules(mut self, rules: BTreeSet<crate::config::ProtectionRule>) -> Self {
        self.protection_rules = rules;
        self
    }

    pub fn excluded_tools(mut self, excluded_tools: BTreeSet<String>) -> Self {
        self.excluded_tools = excluded_tools;
        self
    }

    pub fn protect_reads(mut self, protect_reads: bool) -> Self {
        self.protect_reads = Some(protect_reads);
        self
    }

    pub fn read_lifecycle(mut self, enabled: bool) -> Self {
        self.read_lifecycle = enabled;
        self
    }

    pub fn protect_recent_turns(mut self, turns: usize) -> Self {
        self.protect_recent_turns = turns;
        self
    }
    pub fn tool_pruning(mut self, mut limits: BTreeMap<String, ToolPruningLimits>) -> Self {
        limits.retain(|_, rule| *rule != ToolPruningLimits::default());
        self.tool_pruning = limits;
        self
    }

    pub fn reserve_output_tokens(mut self, reserve_output_tokens: usize) -> Self {
        self.reserve_output_tokens = Some(reserve_output_tokens);
        self
    }

    pub fn preset(mut self, preset: Preset) -> Self {
        self.preset = Some(preset);
        self
    }

    pub fn task_scope(mut self, task_scope: TaskScope) -> Self {
        self.task_scope = Some(task_scope);
        self
    }

    pub fn encoding(mut self, encoding: OutputEncoding) -> Self {
        self.encoding = Some(encoding);
        self
    }

    pub fn representation(mut self, representation: Representation) -> Self {
        self.representation = Some(representation);
        self
    }

    pub fn fidelity(mut self, fidelity: Fidelity) -> Self {
        self.fidelity = Some(fidelity);
        self
    }

    /// This must be set only from trusted operator intent, not from client data or a preset.
    pub fn allow_unrecoverable(mut self, allow: bool) -> Self {
        self.allow_unrecoverable = allow;
        self
    }

    pub fn pruning(mut self, pruning: PruningPolicy) -> Self {
        self.lossy = Some(LossyPath::Heuristic);
        self.lossy_ratio = Some(pruning.keep_ratio.unwrap_or(0.0));
        self.lossy_preserve = pruning.preserve_paths.clone();
        if pruning.retrieval_store.is_some() {
            self.retrieval_store_path = pruning.retrieval_store.clone();
        }
        if pruning.retrieval_namespace.is_some() {
            self.retrieval_namespace = pruning.retrieval_namespace.clone();
        }
        self.pruning = Some(pruning);
        self
    }

    /// Protect rows matching any bounded pattern. This does not authorize pruning.
    pub fn preserve_patterns(mut self, patterns: &[String]) -> Result<Self, TokenFoldError> {
        self.preserve_patterns =
            crate::transforms::json_prune::PreservePatterns::compile(patterns)?;
        Ok(self)
    }

    pub fn preserve_latest_user_message(mut self, preserve: bool) -> Self {
        self.preserve_latest_user_message = Some(preserve);
        self
    }

    pub fn disable(mut self, transform_id: impl Into<String>) -> Self {
        self.disabled.push(transform_id.into());
        self
    }

    /// Narrows optional transforms, without enabling any transform that the
    /// preset or safety gates would otherwise exclude. Repeated calls intersect.
    pub fn restrict_compressors(mut self, allowed: &[String]) -> Result<Self, TokenFoldError> {
        for id in allowed {
            crate::modes::validate_compressor_id(id, false).map_err(TokenFoldError::ConfigError)?;
        }
        let ids = crate::modes::ALL_ENTRIES
            .iter()
            .map(|entry| entry.transform_id.as_str())
            .chain([
                crate::transforms::json_prune::TRANSFORM_ID,
                crate::transforms::json_string_offload::TRANSFORM_ID,
                crate::transforms::json_numeric_summary::ID,
                crate::transforms::json_fold::FIXED_ID,
                crate::modes::CROSS_TURN_DEDUP_ID,
                crate::transforms::text_select::TRANSFORM_ID,
                crate::transforms::record_select::TRANSFORM_ID,
                crate::transforms::search::SELECT_ID,
                crate::transforms::log_select::TRANSFORM_ID,
                crate::transforms::table::TRANSFORM_ID,
                #[cfg(feature = "html")]
                crate::transforms::html::TRANSFORM_ID,
                crate::transforms::config::TRANSFORM_ID,
                crate::transforms::diff::SELECT_ID,
            ]);
        for id in ids {
            if !allowed.iter().any(|value| value == id)
                && !self.disabled.iter().any(|value| value == id)
            {
                self.disabled.push(id.to_string());
            }
        }
        Ok(self)
    }

    #[doc(hidden)]
    pub fn proxy_tool_folds(mut self) -> Self {
        self.proxy_tool_folds = true;
        self.enable("line_runs")
            .enable("terminal_cleanup")
            .enable("path_fold")
    }

    pub fn experimental(mut self, experimental: bool) -> Self {
        self.experimental = experimental;
        self
    }

    pub fn enable(mut self, transform_id: impl Into<String>) -> Self {
        self.enable.push(transform_id.into());
        self
    }

    pub fn store_originals(mut self, store_originals: bool) -> Self {
        self.store_originals = store_originals;
        self
    }

    pub fn retrieval_namespace(mut self, namespace: impl Into<String>) -> Self {
        self.retrieval_namespace = Some(namespace.into());
        self
    }

    pub fn retrieval_max_store_bytes(mut self, limit: Option<u64>) -> Self {
        self.retrieval_max_store_bytes = limit;
        self
    }

    pub fn retrieval_ttl_seconds(mut self, ttl_seconds: Option<u64>) -> Self {
        self.retrieval_ttl_seconds = ttl_seconds;
        self
    }

    pub fn retrieval_backend(mut self, backend: impl Into<String>) -> Self {
        self.retrieval_backend = Some(backend.into());
        self
    }

    pub fn retrieval_store_path(mut self, store_path: Option<PathBuf>) -> Self {
        self.retrieval_store_path = store_path;
        self
    }

    pub fn lossy(mut self, lossy: LossyPath) -> Self {
        self.lossy = Some(lossy);
        self
    }

    pub fn lossy_ratio(mut self, ratio: f64) -> Self {
        self.lossy_ratio = Some(ratio);
        self
    }

    pub fn lossy_preserve(mut self, path: impl Into<String>) -> Self {
        self.lossy_preserve.push(path.into());
        self
    }

    /// Opt into a side-effect-free preview: no real `RetrievalStore` write happens anywhere in
    /// the pipeline. The returned `CompressionOutput::bytes` are a PROJECTION of what a real run
    /// would emit — with a lossy policy they can contain `$tf_ref` markers pointing at content
    /// that was deliberately never stored, so they are for measuring savings, never for sending
    /// to a model. See `CompressionPolicy::preview`.
    pub fn preview(mut self, preview: bool) -> Self {
        self.preview = preview;
        self
    }

    pub fn build(self) -> Result<CompressionPolicy, TokenFoldError> {
        let policy = CompressionPolicy {
            deadline_ms: self.deadline_ms,
            thresholds: self.thresholds,
            role_policy: self.role_policy,
            excluded_tools: self.excluded_tools,
            protection_rules: self.protection_rules,
            protect_reads: self.protect_reads.unwrap_or(true),
            read_lifecycle: self.read_lifecycle,
            protect_recent_turns: self.protect_recent_turns,
            tool_pruning: self.tool_pruning,
            pruning_max_items: None,
            target_tokens: self.target_tokens,
            reserve_output_tokens: self.reserve_output_tokens.unwrap_or(0),
            preset: self.preset.unwrap_or(Preset::Balanced),
            task_scope: self.task_scope.unwrap_or(TaskScope::All),
            encoding: self.encoding.unwrap_or_default(),
            representation: self.representation,
            fidelity: self.fidelity,
            allow_unrecoverable: self.allow_unrecoverable,
            require_target: self.require_target,
            pruning: self.pruning,
            preserve_latest_user_message: self.preserve_latest_user_message.unwrap_or(true),
            disabled: self.disabled,
            experimental: self.experimental,
            proxy_tool_folds: self.proxy_tool_folds,
            enable: self.enable,
            store_originals: self.store_originals,
            retrieval_namespace: self
                .retrieval_namespace
                .unwrap_or_else(|| "default".to_string()),
            retrieval_ttl_seconds: self.retrieval_ttl_seconds,
            retrieval_max_store_bytes: self.retrieval_max_store_bytes,
            retrieval_backend: self
                .retrieval_backend
                .unwrap_or_else(|| "filesystem".to_string()),
            retrieval_store_path: self.retrieval_store_path,
            retrieval_store_handle: self.retrieval_store_handle,
            lossy: self.lossy,
            lossy_ratio: self.lossy_ratio.unwrap_or(0.3),
            lossy_preserve: self.lossy_preserve,
            pruning_query: None,
            prose_scorer: None,
            provider_prose_query: None,
            preserve_patterns: self.preserve_patterns,
            sdk_allowed_unit_paths: None,
            sdk_inspect_units: false,
            sdk_input_rate_nanos: None,
            sdk_model: None,
            preview: self.preview,
        };
        policy.validate()?;
        Ok(policy)
    }
}

/// Estimate the protected token floor on the given input, before any mandatory redaction.
pub fn protected_floor(
    input: &CompressionInput,
    policy: &CompressionPolicy,
    estimator: &dyn TokenEstimator,
) -> usize {
    if crate::router::is_git_status_input(input) {
        return estimator.count_bytes(&input.bytes);
    }
    estimator.count_bytes(&protected_segments(input, policy).concat())
}

/// The individual protected-content segments (one per system message, the latest user
/// message, each diff header/hunk line, …) that must each survive byte-for-byte after any
/// transform. Kept as separate segments (rather than one flattened blob) so `safety.rs` can
/// check each one independently — concatenated messages are rarely contiguous in the
/// original document, so a single substring check across the whole blob would be meaningless.
pub fn protected_segments(input: &CompressionInput, policy: &CompressionPolicy) -> Vec<Vec<u8>> {
    protected_segments_for_format(
        &input.bytes,
        crate::router::resolve_format(input.format, &input.bytes, InputFormat::PlainText),
        policy,
    )
}

pub(crate) fn protected_segments_for_format(
    bytes: &[u8],
    format: InputFormat,
    policy: &CompressionPolicy,
) -> Vec<Vec<u8>> {
    protected_segments_for_provider(bytes, format, policy, false)
}

pub(crate) fn protected_segments_for_provider(
    bytes: &[u8],
    format: InputFormat,
    policy: &CompressionPolicy,
    unit_splicing: bool,
) -> Vec<Vec<u8>> {
    let protect_system = !unit_splicing || !policy.role_policy.compress_system;
    match format {
        InputFormat::OpenAiJson => extract_openai_protected(bytes, policy, protect_system),
        InputFormat::AnthropicJson => {
            extract_anthropic_protected(bytes, policy, protect_system, unit_splicing)
        }
        InputFormat::GitDiff => extract_diff_protected(bytes),
        // Git status bypasses the transform loop, so it needs no per-segment check.
        // Generic Json has no "protected" sub-segment either — json_field_fold's own
        // round-trip safety gate is what guarantees its data is preserved.
        InputFormat::PlainText
        | InputFormat::CommandOutput
        | InputFormat::Json
        | InputFormat::Auto => Vec::new(),
    }
}

fn extract_openai_protected(
    bytes: &[u8],
    policy: &CompressionPolicy,
    protect_system: bool,
) -> Vec<Vec<u8>> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let Some(messages) = value.get("messages").and_then(|m| m.as_array()) else {
        return Vec::new();
    };

    let mut segments = Vec::new();
    for message in messages {
        if protect_system
            && message.get("role").and_then(|r| r.as_str()) == Some("system")
            && let Some(bytes) = message_content_bytes(message)
        {
            segments.push(bytes);
        }
    }
    if policy.preserve_latest_user_message
        && let Some(last_user) = messages
            .iter()
            .rev()
            .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        && let Some(bytes) = message_content_bytes(last_user)
    {
        segments.push(bytes);
    }
    segments
}

fn extract_anthropic_protected(
    bytes: &[u8],
    policy: &CompressionPolicy,
    protect_system: bool,
    unit_splicing: bool,
) -> Vec<Vec<u8>> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };

    let mut segments = Vec::new();
    // Anthropic's `system` field is either a plain string OR a structured array of content
    // blocks (`[{"type":"text","text":"..."}, ...]`) -- the structured shape used to fall
    // through `.as_str()` as `None` and get zero protection. Mirrors `message_content_bytes`'s
    // existing string-or-structured handling for message `content`.
    match value.get("system").filter(|_| protect_system) {
        Some(serde_json::Value::String(text)) => segments.push(text.as_bytes().to_vec()),
        Some(structured @ serde_json::Value::Array(_)) => {
            if let Ok(bytes) = serde_json::to_vec(structured) {
                segments.push(bytes);
            }
        }
        _ => {}
    }
    if policy.preserve_latest_user_message
        && let Some(messages) = value["messages"].as_array()
    {
        for message in messages
            .iter()
            .rev()
            .filter(|message| message["role"] == "user")
        {
            if !unit_splicing {
                segments.extend(message_content_bytes(message));
                break;
            }
            // A tool-result-only turn is not a user instruction. A mixed turn protects
            // its ordinary text, not the independently authorized tool-result spans.
            if let Some(text) = message["content"].as_str() {
                segments.push(text.as_bytes().to_vec());
                break;
            }
            if let Some(parts) = message["content"].as_array() {
                let before = segments.len();
                segments.extend(
                    parts
                        .iter()
                        .filter(|part| part["type"] == "text")
                        .filter_map(|part| part["text"].as_str())
                        .map(|text| text.as_bytes().to_vec()),
                );
                if segments.len() != before {
                    break;
                }
            }
        }
    }
    segments
}

fn message_content_bytes(message: &serde_json::Value) -> Option<Vec<u8>> {
    match message.get("content") {
        Some(serde_json::Value::String(text)) => Some(text.as_bytes().to_vec()),
        Some(structured) => serde_json::to_vec(structured).ok(),
        None => None,
    }
}

/// Keeps file names and hunk headers, matching the `diff_compaction` contract of what must
/// survive compaction. Each kept line is its own segment.
fn extract_diff_protected(bytes: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(bytes);
    let mut segments = Vec::new();
    for line in text.lines() {
        if line.starts_with("diff --git")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("@@")
        {
            let mut segment = line.as_bytes().to_vec();
            segment.push(b'\n');
            segments.push(segment);
        }
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token_estimator::ByteHeuristicEstimator;

    #[test]
    fn default_mode_is_balanced() {
        let policy = CompressionPolicy::builder().build().unwrap();
        assert_eq!(policy.preset, Preset::Balanced);
    }

    #[test]
    fn store_originals_defaults_to_false_with_a_default_namespace() {
        let policy = CompressionPolicy::builder().build().unwrap();
        assert!(!policy.store_originals);
        assert_eq!(policy.retrieval_namespace, "default");
    }

    #[test]
    fn store_originals_and_namespace_are_settable_via_the_builder() {
        let policy = CompressionPolicy::builder()
            .store_originals(true)
            .retrieval_namespace("project-x")
            .retrieval_ttl_seconds(Some(60))
            .retrieval_backend("memory")
            .retrieval_store_path(Some(std::path::PathBuf::from("/tmp/custom")))
            .build()
            .unwrap();
        assert!(policy.store_originals);
        assert_eq!(policy.retrieval_namespace, "project-x");
        assert_eq!(policy.retrieval_ttl_seconds, Some(60));
        assert_eq!(policy.retrieval_backend, "memory");
        assert_eq!(
            policy.retrieval_store_path,
            Some(std::path::PathBuf::from("/tmp/custom"))
        );
    }

    #[test]
    fn retrieval_defaults_are_none_ttl_and_filesystem_backend() {
        let policy = CompressionPolicy::builder().build().unwrap();
        assert_eq!(policy.retrieval_ttl_seconds, None);
        assert_eq!(policy.retrieval_backend, "filesystem");
        assert_eq!(policy.retrieval_store_path, None);
    }

    #[test]
    fn secret_redaction_cannot_be_disabled_through_policy() {
        let err = CompressionPolicy::builder()
            .disable("secret_redaction")
            .build()
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
    }

    #[test]
    fn disabling_other_transforms_is_allowed() {
        let policy = CompressionPolicy::builder()
            .disable("json_minify")
            .build()
            .unwrap();
        assert_eq!(policy.disabled, vec!["json_minify".to_string()]);
    }

    #[test]
    fn floor_is_zero_for_plain_text() {
        let input = CompressionInput::plain_text(b"just some plain text".to_vec());
        let policy = CompressionPolicy::builder().build().unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);
        assert_eq!(floor, 0);
    }

    #[test]
    fn floor_covers_system_and_latest_user_message_for_openai_json() {
        let payload = serde_json::json!({
            "model": "gpt-4",
            "messages": [
                {"role": "system", "content": "You are a helpful assistant."},
                {"role": "user", "content": "first question"},
                {"role": "assistant", "content": "first answer"},
                {"role": "user", "content": "second question"},
            ]
        });
        let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
        let policy = CompressionPolicy::builder().build().unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);

        let expected_bytes = "You are a helpful assistant.".len() + "second question".len();
        assert_eq!(
            floor,
            ByteHeuristicEstimator.count_bytes(&vec![0u8; expected_bytes])
        );
        // The earlier "first question" turn must NOT be counted as protected.
        assert!(floor < ByteHeuristicEstimator.count_bytes(input.bytes.as_slice()));
    }

    #[test]
    fn floor_excludes_latest_user_message_when_policy_disables_preservation() {
        let payload = serde_json::json!({
            "messages": [
                {"role": "system", "content": "system prompt"},
                {"role": "user", "content": "question"},
            ]
        });
        let input = CompressionInput::openai_json(serde_json::to_vec(&payload).unwrap());
        let policy = CompressionPolicy::builder()
            .preserve_latest_user_message(false)
            .build()
            .unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);
        assert_eq!(floor, ByteHeuristicEstimator.count_bytes(b"system prompt"));
    }

    #[test]
    fn floor_covers_system_and_latest_user_message_for_anthropic_json() {
        let payload = serde_json::json!({
            "system": "system prompt",
            "messages": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "reply"},
                {"role": "user", "content": "second"},
            ]
        });
        let input = CompressionInput::anthropic_json(serde_json::to_vec(&payload).unwrap());
        let policy = CompressionPolicy::builder().build().unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);
        let expected_bytes = "system prompt".len() + "second".len();
        assert_eq!(
            floor,
            ByteHeuristicEstimator.count_bytes(&vec![0u8; expected_bytes])
        );
    }

    #[test]
    fn floor_covers_structured_anthropic_system_content_not_just_a_plain_string() {
        // Round-4 external review: Anthropic's `system` field can be a structured array of
        // content blocks (`[{"type":"text","text":"..."}]`), not just a plain string --
        // `.as_str()` alone returned `None` for that shape, so a structured system prompt got
        // ZERO protection (silently prunable/rewritable like any other content).
        let payload = serde_json::json!({
            "system": [{"type": "text", "text": "structured system prompt"}],
            "messages": [
                {"role": "user", "content": "first"},
            ]
        });
        let input = CompressionInput::anthropic_json(serde_json::to_vec(&payload).unwrap());
        let policy = CompressionPolicy::builder()
            .preserve_latest_user_message(false)
            .build()
            .unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);
        assert!(
            floor > 0,
            "a structured Anthropic `system` array must contribute to the protected floor"
        );
        let segments = protected_segments(&input, &policy);
        let system_bytes = serde_json::to_vec(
            &serde_json::json!([{"type": "text", "text": "structured system prompt"}]),
        )
        .unwrap();
        assert!(
            segments.contains(&system_bytes),
            "the structured system content must be a protected segment, byte-for-byte"
        );
    }

    #[test]
    fn floor_keeps_diff_headers_and_hunk_markers_only() {
        let diff =
            b"diff --git a/f.rs b/f.rs\n--- a/f.rs\n+++ b/f.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n";
        let input = CompressionInput::git_diff(diff.to_vec());
        let policy = CompressionPolicy::builder().build().unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);
        assert!(floor > 0);
        assert!(floor < ByteHeuristicEstimator.count_bytes(diff));
    }

    #[test]
    fn lossy_defaults_to_disabled_with_a_default_ratio() {
        let policy = CompressionPolicy::builder().build().unwrap();
        assert_eq!(policy.lossy, None);
        assert_eq!(policy.lossy_ratio, 0.3);
        assert!(policy.lossy_preserve.is_empty());
    }

    #[test]
    fn lossy_is_settable_via_the_builder() {
        let policy = CompressionPolicy::builder()
            .lossy(LossyPath::Heuristic)
            .lossy_ratio(0.5)
            .lossy_preserve("items")
            .lossy_preserve("data.results")
            .build()
            .unwrap();
        assert_eq!(policy.lossy, Some(LossyPath::Heuristic));
        assert_eq!(policy.lossy_ratio, 0.5);
        assert_eq!(policy.lossy_preserve, vec!["items", "data.results"]);
    }

    #[test]
    fn reversible_pruning_checks_the_shared_stores_actual_backend() {
        let result = CompressionPolicy::builder()
            .fidelity(Fidelity::Reversible)
            .retrieval_backend("filesystem")
            .retrieval_store_handle(Arc::new(RetrievalStore::memory()))
            .pruning(PruningPolicy {
                keep_ratio: Some(0.5),
                preserve_paths: Vec::new(),
                retrieval_store: None,
                retrieval_namespace: None,
            })
            .build();
        assert!(
            matches!(result, Err(TokenFoldError::ConfigError(message)) if message.contains("durable retrieval"))
        );
    }

    #[test]
    fn lossy_refuses_memory_retrieval_backend() {
        let err = CompressionPolicy::builder()
            .lossy(LossyPath::Heuristic)
            .retrieval_backend("memory")
            .build()
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
    }

    #[test]
    fn lossy_refuses_a_ttl_below_the_floor() {
        let err = CompressionPolicy::builder()
            .lossy(LossyPath::Heuristic)
            .retrieval_ttl_seconds(Some(60))
            .build()
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
    }

    #[test]
    fn lossy_with_default_retrieval_settings_is_accepted() {
        // Defaults (filesystem backend, 7-day TTL) already clear the floor -- a user shouldn't
        // need to configure retrieval explicitly just to use --lossy.
        let policy = CompressionPolicy::builder()
            .lossy(LossyPath::Heuristic)
            .build()
            .unwrap();
        assert_eq!(policy.lossy, Some(LossyPath::Heuristic));
    }

    #[test]
    fn lossy_ratio_outside_unit_interval_is_rejected() {
        let err = CompressionPolicy::builder()
            .lossy_ratio(1.5)
            .build()
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
        let err = CompressionPolicy::builder()
            .lossy_ratio(-0.1)
            .build()
            .unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
    }

    #[test]
    fn malformed_json_never_panics_and_yields_zero_floor() {
        let input = CompressionInput::openai_json(b"{not json".to_vec());
        let policy = CompressionPolicy::builder().build().unwrap();
        let floor = protected_floor(&input, &policy, &ByteHeuristicEstimator);
        assert_eq!(floor, 0);
    }
}
