//! `json_prune` — Phase 1 opt-in **lossy** JSON array-item selection (canonical id
//! `"json_prune"`). Unlike every other transform in this module, this one is NOT lossless: it
//! drops array items to hit a token budget, replacing each with a recoverable `{"$tf_ref":...}`
//! marker. It is never part of the default lossless pipeline (`modes.rs`/`apply_transforms`) —
//! see `pipeline::apply_lossy_reduction`, which only runs it when `policy.lossy.is_some()`, as a
//! terminal stage strictly after the normal lossless transform loop.
//!
//! The algorithm implemented here:
//!
//! - **Mandatory retention**: typed structural failures stay inline regardless of budget. Explicit
//!   preserve paths and the regex audit can independently keep whole arrays intact.
//! - **Per-item rank for optional rows**: opt-in BM25 relevance > sustained numeric change
//!   point > per-array-field median-absolute-deviation outlier > edge position > original index.
//!   Compared lexicographically, with no weighted sum.
//! - **Diversity as a separate allocator step**: candidates are grouped by a coarse structural
//!   fingerprint and walked round-robin across groups (in each group's own static-rank order),
//!   not folded into the static rank tuple — diversity is set-dependent, the rank tuple isn't.
//! - **One global, shared budget** over every eligible array's items combined (not an
//!   independent ratio per array), spent via a deterministic greedy walk mirroring
//!   `eval/run_baselines.py::allocate()`'s three-tier fit check (proven-safe byte bound →
//!   tested-safe heuristic-plus-margin bound → exact re-tokenize fallback) — never summed
//!   independent per-item token estimates, which are not additive across tokenizer boundaries.
//! - **Deterministic**: no randomness anywhere; the same input always produces the same output.
//!
//! This module never touches `RetrievalStore` — per `transforms/mod.rs`'s convention ("the
//! pipeline owns all bookkeeping"), [`prune`] only decides *which* items to drop and returns
//! their original bytes; `pipeline::apply_lossy_reduction` does the actual (fail-closed) storing
//! and marker substitution.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use regex::{RegexSet, RegexSetBuilder};
use serde_json::{Map, Value};

use crate::relevance::{Bm25Index, Chunk, PruningQuery};
use crate::retrieval_store::hex_sha256;
use crate::token_estimator::TokenEstimator;

pub const TRANSFORM_ID: &str = "json_prune";
pub const TRANSFORM_VERSION: &str = "1.3.0";

/// Bounded regexes over decoded JSON keys or scalar values, never encoded wire fragments.
#[derive(Clone)]
pub(crate) struct PreservePatterns(RegexSet);

impl PreservePatterns {
    pub(crate) fn compile(patterns: &[String]) -> Result<Option<Self>, crate::TokenFoldError> {
        let invalid = || crate::TokenFoldError::ConfigError("invalid preserve patterns".into());
        if patterns.is_empty() {
            return Ok(None);
        }
        if patterns.len() > 32
            || patterns.iter().any(|p| p.is_empty() || p.len() > 4096)
            || patterns.iter().map(String::len).sum::<usize>() > 4096
        {
            return Err(invalid());
        }
        RegexSetBuilder::new(patterns)
            .size_limit(1 << 20)
            .build()
            .map(|compiled| Some(Self(compiled)))
            .map_err(|_| invalid())
    }

    fn matches(&self, value: &Value, expired: &mut impl FnMut() -> bool) -> Option<bool> {
        if expired() {
            return None;
        }
        let matched = match value {
            Value::String(text) => self.0.is_match(text),
            Value::Array(items) => {
                for item in items {
                    if self.matches(item, expired)? {
                        return Some(true);
                    }
                }
                false
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    if expired() {
                        return None;
                    }
                    if self.0.is_match(key) {
                        return (!expired()).then_some(true);
                    }
                    if self.matches(item, expired)? {
                        return Some(true);
                    }
                }
                false
            }
            value => self.0.is_match(&value.to_string()),
        };
        (!expired()).then_some(matched)
    }
}

impl fmt::Debug for PreservePatterns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreservePatterns").finish_non_exhaustive()
    }
}

impl PartialEq for PreservePatterns {
    fn eq(&self, other: &Self) -> bool {
        self.0.patterns() == other.0.patterns()
    }
}

/// Arrays with fewer items than this are never worth pruning — same threshold `json_field_fold`
/// uses for its own "worth folding" early-out (`json_fold::MIN_ROWS`).
const MIN_ARRAY_LEN: usize = 2;

/// Sentinel field key representing "the array item's own scalar value" (used for arrays of bare
/// numbers, as opposed to arrays of objects, in the per-field numeric-outlier stats map).
const SELF_FIELD: &str = "$self";

/// A discrete-outlier score assigned when `MAD == 0` and a value differs from the shared modal
/// value anyway (design doc §4B item 2: deviating from a value the majority of a field's
/// observations share is itself rare, and must not be scored as "no signal"). Any realistic
/// modified z-score stays well under this, so it reliably outranks continuous outliers too.
const DISCRETE_OUTLIER_SCORE: f64 = 1_000.0;

/// Mirrors `eval/run_baselines.py::allocate()`'s empirically-calibrated tested-safe margin
/// constants (design doc §4, "Selection mechanism").
const MARGIN_FLOOR: i64 = 32;
const MARGIN_PER_ITEM: f64 = 0.5;

#[derive(Debug, thiserror::Error)]
pub enum JsonPruneError {
    #[error("invalid json: {0}")]
    Invalid(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct LossyOptions {
    /// Dot-separated object-key paths (e.g. `"items"`, `"data.results"`) whose arrays must never
    /// be pruned. Deliberately a minimal path syntax, not full JSONPath — see `is_preserved`.
    pub preserve_paths: Vec<String>,
    /// BEST-EFFORT selection hint, not an enforced budget (see `CompressionPolicy::lossy_ratio`):
    /// the fraction (0.0..=1.0, clamped) of the prunable pool's own estimated token cost to keep.
    /// It sets `budget_tokens` for the walk below and is never re-checked against the final
    /// document — the pool is only the droppable candidates, so the achieved whole-document ratio
    /// differs by design. `>= 1.0` is treated as "nothing to prune" and short-circuits to
    /// `Ok(None)`.
    pub ratio: f64,
    /// Retrieval namespace `pipeline::apply_lossy_reduction` will store dropped items under —
    /// only used here to size the marker template for cost accounting, never for storage itself.
    pub namespace: String,
}

/// One dropped item's original bytes, keyed by its content hash (== the hash the marker
/// substituted in its place points at). `pipeline::apply_lossy_reduction` persists these
/// fail-closed: an item is only actually removed from the output if `RetrievalStore::store`
/// returns `Ok` for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedItem {
    pub hash: String,
    pub bytes: Vec<u8>,
    /// RFC 6901 pointer to the exact marker generated for this item.
    pub pointer: String,
    pub producer: EvidenceProducer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceProducer {
    #[cfg(feature = "html")]
    HtmlExtract,
    ReadLifecycle,
    ConfigCompact,
    TableSelect,
    DiffSelect,
    JsonNumericSummary,
    JsonPrune,
    JsonStringOffload,
    LogSelect,
    MixedSections,
    RecordSelect,
    SearchSelect,
    TerminalCleanup,
    TextSelect,
}

impl EvidenceProducer {
    pub fn strategy(self) -> crate::retrieval_store::RetrievalStrategy {
        let (id, version) = match self {
            Self::DiffSelect => (super::diff::SELECT_ID, super::diff::SELECT_VERSION),
            Self::JsonNumericSummary => (
                super::json_numeric_summary::ID,
                super::json_numeric_summary::VERSION,
            ),
            Self::JsonPrune => (TRANSFORM_ID, TRANSFORM_VERSION),
            Self::JsonStringOffload => (
                super::json_string_offload::TRANSFORM_ID,
                super::json_string_offload::TRANSFORM_VERSION,
            ),
            #[cfg(feature = "html")]
            Self::HtmlExtract => (super::html::TRANSFORM_ID, super::html::TRANSFORM_VERSION),
            Self::ReadLifecycle => ("read_lifecycle", "1.0.0"),
            Self::ConfigCompact => (
                super::config::TRANSFORM_ID,
                super::config::TRANSFORM_VERSION,
            ),
            Self::TableSelect => (super::table::TRANSFORM_ID, super::table::TRANSFORM_VERSION),
            Self::LogSelect => (
                super::log_select::TRANSFORM_ID,
                super::log_select::TRANSFORM_VERSION,
            ),
            Self::MixedSections => (super::mixed::ID, super::mixed::VERSION),
            Self::RecordSelect => (
                super::record_select::TRANSFORM_ID,
                super::record_select::TRANSFORM_VERSION,
            ),
            Self::SearchSelect => (super::search::SELECT_ID, super::search::SELECT_VERSION),
            Self::TerminalCleanup => (super::terminal::ID, super::terminal::VERSION),
            Self::TextSelect => (
                super::text_select::TRANSFORM_ID,
                super::text_select::TRANSFORM_VERSION,
            ),
        };
        crate::retrieval_store::RetrievalStrategy::new(id, version)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub eligible_arrays: usize,
    pub total_candidates: usize,
    pub preserved_candidates: usize,
    pub kept_candidates: usize,
    pub dropped_candidates: usize,
}

#[derive(Debug, Clone)]
pub struct PruneOutcome {
    /// The document with every proposed-drop item replaced by a `{"$tf_ref":...}` marker.
    /// `pipeline::apply_lossy_reduction` may still put some items back (fail-closed) if storing
    /// them fails — this is the *proposal*, not the final output.
    pub json: Value,
    pub dropped: Vec<DroppedItem>,
    pub report: PruneReport,
}

/// Runs tiered lossy selection over `input`. Returns `Ok(None)` when there's nothing eligible to
/// prune (no arrays of length >= `MIN_ARRAY_LEN` outside preserved paths, or `ratio >= 1.0`) —
/// callers should treat that as a clean no-op, not force an empty transform report.
pub fn prune(
    input: &[u8],
    options: &LossyOptions,
    estimator: &dyn TokenEstimator,
) -> Result<Option<PruneOutcome>, JsonPruneError> {
    prune_with_min_items(input, options, estimator, 0)
}

fn prune_with_min_items(
    input: &[u8],
    options: &LossyOptions,
    estimator: &dyn TokenEstimator,
    min_items: usize,
) -> Result<Option<PruneOutcome>, JsonPruneError> {
    Ok(
        match prune_with_counts(
            PruneInput::Raw(input),
            options,
            (min_items, None),
            false,
            None,
            None,
            PruneCounter::Unbounded(estimator),
        )? {
            PruneAttempt::Selected(outcome, _) => Some(outcome),
            PruneAttempt::Unchanged | PruneAttempt::ProtectedRows | PruneAttempt::Uncounted => None,
        },
    )
}

pub(crate) enum PruneCounter<'a> {
    Unbounded(&'a dyn TokenEstimator),
    Bounded(&'a dyn TokenEstimator, &'a mut dyn FnMut() -> bool),
}

impl PruneCounter<'_> {
    fn expired(&mut self) -> bool {
        match self {
            Self::Unbounded(_) => false,
            Self::Bounded(_, expired) => expired(),
        }
    }

    fn count(&mut self, bytes: &[u8], baseline: Option<(&[u8], usize)>) -> Option<usize> {
        match self {
            Self::Unbounded(estimator) => Some(match baseline {
                Some((before, tokens)) => {
                    estimator.count_bytes_after_replacement(before, bytes, tokens)
                }
                None => estimator.count_bytes(bytes),
            }),
            Self::Bounded(estimator, expired) => estimator
                .count_bytes_until(bytes, *expired)
                .filter(|_| !expired()),
        }
    }

    fn units(&mut self, units: &[&[u8]]) -> Option<Vec<i64>> {
        let counts = match self {
            Self::Unbounded(estimator) => estimator.count_json_units(units),
            Self::Bounded(estimator, expired) => estimator
                .count_json_units_until(units, *expired)
                .filter(|_| !expired())?,
        };
        (counts.len() == units.len()).then(|| counts.into_iter().map(|n| n as i64).collect())
    }

    fn delta(
        &mut self,
        before: &[u8],
        after: &[u8],
        baseline: &mut Option<usize>,
    ) -> Option<(i64, Option<usize>)> {
        let localized = match self {
            Self::Unbounded(estimator) => estimator.count_replacement_delta(before, after),
            Self::Bounded(estimator, expired) => estimator
                .count_replacement_delta_until(before, after, *expired)
                .filter(|_| !expired()),
        };
        if let Some(delta) = localized {
            return Some((delta, None));
        }
        let without = if let Some(tokens) = *baseline {
            tokens
        } else {
            *baseline.insert(self.count(before, None)?)
        };
        let with = self.count(after, Some((before, without)))?;
        Some((with as i64 - without as i64, Some(with)))
    }
}

pub(crate) enum PruneAttempt {
    Selected(PruneOutcome, bool),
    Unchanged,
    ProtectedRows,
    Uncounted,
}

/// Reuse scores while searching different ratios for one unchanged input.
pub(crate) struct QueryRanking<'a> {
    query: &'a PruningQuery,
    scores: Option<Vec<Vec<f64>>>,
}

impl<'a> QueryRanking<'a> {
    pub(crate) fn new(query: &'a PruningQuery) -> Self {
        Self {
            query,
            scores: None,
        }
    }

    fn scores(&mut self, arrays: &[EligibleArray<'_>], kept_mask: &[Vec<bool>]) -> &[Vec<f64>] {
        self.scores.get_or_insert_with(|| {
            arrays
                .iter()
                .zip(kept_mask)
                .map(|(array, kept)| {
                    if kept.iter().all(|&kept| kept) {
                        return vec![0.0; kept.len()];
                    }
                    // Mandatory rows still describe the original corpus. Removing them from the
                    // index would change which optional rows rank highest.
                    let rows: Vec<_> = array
                        .items
                        .iter()
                        .enumerate()
                        .map(|(index, row)| {
                            let mut text = String::new();
                            decoded_text(row, &mut text);
                            Chunk {
                                id: index.to_string(),
                                text,
                            }
                        })
                        .collect();
                    let mut scores = Bm25Index::build(&rows).scores(self.query.as_str());
                    scores.resize(kept.len(), 0.0);
                    scores
                })
                .collect()
        })
    }
}

fn decoded_text(value: &Value, out: &mut String) {
    match value {
        Value::String(text) => out.push_str(text),
        Value::Object(fields) => {
            for (key, item) in fields {
                out.push_str(key);
                out.push(' ');
                decoded_text(item, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| decoded_text(item, out)),
        value => out.push_str(&value.to_string()),
    }
    out.push(' ');
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static RAW_PRUNE_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) enum PruneInput<'a> {
    Raw(&'a [u8]),
    Admitted(Value),
}

pub(crate) fn prune_with_counts(
    input: PruneInput<'_>,
    options: &LossyOptions,
    (min_items, max_items): (usize, Option<usize>),
    remove: bool,
    query: Option<&mut QueryRanking<'_>>,
    patterns: Option<&PreservePatterns>,
    mut counter: PruneCounter<'_>,
) -> Result<PruneAttempt, JsonPruneError> {
    if options.ratio >= 1.0 && max_items.is_none() {
        return Ok(PruneAttempt::Unchanged);
    }
    let value = match input {
        PruneInput::Admitted(value) => value,
        PruneInput::Raw([]) => return Ok(PruneAttempt::Unchanged),
        PruneInput::Raw(bytes) => {
            #[cfg(test)]
            RAW_PRUNE_PARSES.with(|count| count.set(count.get() + 1));
            serde_json::from_slice(bytes)?
        }
    };
    let min_items = min_items.max(MIN_ARRAY_LEN);

    let mut arrays = Vec::new();
    if collect_eligible_arrays(
        &value,
        String::new(),
        String::new(),
        &mut arrays,
        min_items,
        &mut || counter.expired(),
    )
    .is_none()
    {
        return Ok(PruneAttempt::Uncounted);
    }
    if arrays.is_empty() {
        return Ok(PruneAttempt::Unchanged);
    }

    let mut preserved_array: Vec<bool> = arrays
        .iter()
        .map(|a| is_preserved(&a.path, &options.preserve_paths))
        .collect();
    let mut kept_mask = Vec::with_capacity(arrays.len());
    for (array, &preserved) in arrays.iter().zip(&preserved_array) {
        if preserved {
            kept_mask.push(vec![true; array.items.len()]);
            continue;
        }
        let mut kept = Vec::with_capacity(array.items.len());
        for item in array.items {
            let Some(failure) = structural_failure_signal_checked(item, || counter.expired())
            else {
                return Ok(PruneAttempt::Uncounted);
            };
            if failure {
                kept.push(true);
            } else {
                let Some(nested_failure) = nested_failure_signal(item, &mut counter) else {
                    return Ok(PruneAttempt::Uncounted);
                };
                kept.push(nested_failure);
            }
        }
        kept_mask.push(kept);
    }
    let query_scores = query.map(|ranking| ranking.scores(&arrays, &kept_mask));
    let mut markers: Vec<Vec<Option<Value>>> = arrays
        .iter()
        .map(|array| vec![None; array.items.len()])
        .collect();

    let total_candidates: usize = arrays.iter().map(|a| a.items.len()).sum();
    if options.ratio >= 1.0 && max_items.is_some_and(|cap| total_candidates <= cap) {
        return Ok(PruneAttempt::Unchanged);
    }
    let mut candidates = Vec::new();
    for (array_idx, array) in arrays.iter().enumerate() {
        if kept_mask[array_idx].iter().all(|&kept| kept) {
            continue;
        }
        let stats = numeric_field_stats(array.items);
        let n = array.items.len();
        for (item_idx, item) in array.items.iter().enumerate() {
            if kept_mask[array_idx][item_idx] {
                continue;
            }
            let bytes = serde_json::to_vec(item).unwrap_or_default();
            let hash = (!remove).then(|| hex_sha256(&bytes));
            let marker_bytes = if let Some(hash) = &hash {
                let marker = marker_json(hash, &options.namespace);
                let encoded = serde_json::to_vec(&marker).unwrap_or_default();
                markers[array_idx][item_idx] = Some(marker);
                encoded
            } else {
                Vec::new()
            };
            candidates.push(Candidate {
                array_idx,
                item_idx,
                bytes,
                hash,
                marker_bytes,
                rank: RankKey {
                    query_score: query_scores.map_or(0.0, |scores| scores[array_idx][item_idx]),
                    change_point: is_numeric_change_point(array.items, item_idx),
                    outlier_score: numeric_outlier_score(item, &stats),
                    edge_bonus: item_idx == 0 || item_idx + 1 == n,
                },
                fingerprint: structural_fingerprint(item),
            });
        }
    }

    if candidates.is_empty() {
        return Ok(PruneAttempt::Unchanged);
    }

    // Tier 2's running totals must use the SAME estimator as the exact tier 3 and the ceiling
    // below — mixing a cheap heuristic estimator into one side of the interpolation and the real
    // (e.g. tiktoken) estimator into the other would compare two different scales. Per
    // `eval/run_baselines.py::allocate()`'s own design, the "cheap" half of tier 2 comes from
    // tokenizing each unit INDEPENDENTLY once (fast: no growing joint string), not from a
    // different, less accurate estimator — the real estimator is used throughout, just applied
    // per-item instead of to a joint re-tokenize until tier 3.
    let marker_tokens_cache = if remove {
        vec![0; candidates.len()]
    } else {
        let markers: Vec<_> = candidates
            .iter()
            .map(|c| c.marker_bytes.as_slice())
            .collect();
        let Some(counts) = counter.units(&markers) else {
            return Ok(PruneAttempt::Uncounted);
        };
        counts
    };
    let rows: Vec<_> = candidates.iter().map(|c| c.bytes.as_slice()).collect();
    let Some(real_tokens_cache) = counter.units(&rows) else {
        return Ok(PruneAttempt::Uncounted);
    };

    // A `$tf_ref` marker has a real, fixed cost dominated by its 64-hex-char content hash, which
    // a real tokenizer (BPE has no repeated-pattern structure to exploit in near-random hex)
    // often encodes far LESS efficiently than ordinary text. So "start every candidate as a
    // marker and upgrade toward budget" — the framing everything below assumes — is only sound
    // for candidates where the marker is actually cheaper than the real item. For any candidate
    // where it ISN'T (real_tok <= marker_tok: dropping it can only make things worse or is a
    // wash), auto-keep it unconditionally, for free, with no budget spent — this is not an
    // optimization, it's a correctness requirement: without it, a document made mostly of
    // token-cheap real content and token-expensive markers gets a budget that undershoots even
    // the "drop everything" baseline, and the walk below "correctly" spends nothing while still
    // leaving every item dropped, which is a real regression the pipeline's own final safety
    // gate has to roll back wholesale.
    let mut droppable: Vec<usize> = Vec::new();
    for (idx, c) in candidates.iter().enumerate() {
        let marker_tok = marker_tokens_cache[idx];
        if real_tokens_cache[idx] > marker_tok {
            droppable.push(idx);
        } else {
            kept_mask[c.array_idx][c.item_idx] = true;
        }
    }

    let walk_order = diversity_walk_order(&candidates, &droppable);

    let mut pool_tokens: i64 = droppable.iter().map(|&idx| marker_tokens_cache[idx]).sum();
    // `pool_bytes`/`pool_tokens` start at the marker baseline for the droppable subset (auto-kept
    // candidates above already contribute their real cost, not a marker cost, since they're
    // never markers) and walk upward toward the droppable subset's all-real ceiling as items are
    // upgraded. The budget must live on that SAME scale — a naive `ratio * sum(real bytes)`
    // target would be dwarfed by the marker baseline whenever markers cost more than the items
    // they'd replace, making every candidate look unaffordable regardless of ratio. Interpolating
    // between the two baselines keeps "ratio" meaning what it says: 0.0 stays at all-markers
    // (for the droppable subset only), 1.0 would be all-real (short-circuited above for the
    // whole document, but the droppable subset itself can still be ratio-limited at any value
    // below that), values between move proportionally.
    let mut pool_bytes: i64 = droppable
        .iter()
        .map(|&idx| candidates[idx].marker_bytes.len() as i64)
        .sum();
    let real_total_tokens: i64 = droppable.iter().map(|&idx| real_tokens_cache[idx]).sum();
    let budget_tokens = pool_tokens
        + ((real_total_tokens - pool_tokens) as f64 * options.ratio.clamp(0.0, 1.0)).round() as i64;
    let mut accepted = 0usize;
    let max_upgrades = max_items.map_or(usize::MAX, |cap| {
        cap.saturating_sub(kept_mask.iter().flatten().filter(|&&kept| kept).count())
    });
    // A trial still serializes the full array and some estimators must recount it. Cap the
    // trials so uniform borderline rows cannot make Tier 3 quadratic in the array length.
    const MAX_EXACT_TRIALS_PER_ARRAY: usize = 16;
    let mut exact_trials_used = vec![0usize; arrays.len()];
    let mut exact_arrays = vec![None; arrays.len()];

    for &idx in &walk_order {
        if accepted == max_upgrades {
            break;
        }
        let c = &candidates[idx];
        let a = c.array_idx;
        let marker_len = c.marker_bytes.len() as i64;
        let marker_tok = marker_tokens_cache[idx];
        let real_len = c.bytes.len() as i64;
        let real_tok = real_tokens_cache[idx];

        let trial_bytes = pool_bytes - marker_len + real_len;
        let trial_tokens = pool_tokens - marker_tok + real_tok;
        let margin = MARGIN_FLOOR + (MARGIN_PER_ITEM * accepted as f64) as i64;
        // Set only when tier 3 actually ran: its joint re-tokenize is the exact cost of this
        // upgrade, so once it has been paid for it must also be what gets CHARGED to the running
        // pool. Charging the cheaper independent tier-2 estimate instead (the old behavior) threw
        // the exact number away and let per-item BPE-boundary error accumulate across every
        // tier-3 acceptance, so the running total drifted from what the same document really
        // costs -- exactly the drift tier 3 exists to eliminate.
        let mut exact_delta: Option<i64> = None;

        // Tier 1 (proven-safe): byte length is always >= token count, so if the byte-bound
        // trial already fits, the real token count fits too — free accept, no estimator call.
        let fits = options.ratio >= 1.0
            || trial_bytes <= budget_tokens
            // Tier 2 (tested-safe): each unit's own real token count (independently computed,
            // no joint re-tokenize) plus an empirically-calibrated margin — accept without the
            // expensive joint-assembly exact call.
            || trial_tokens + margin <= budget_tokens
            // Tier 3: count the exact array delta, including BPE effects across adjacent rows.
            || (exact_trials_used[a] < MAX_EXACT_TRIALS_PER_ARRAY && {
                exact_trials_used[a] += 1;
                if exact_arrays[a].is_none() {
                    let before = assemble(&arrays[a], a, &kept_mask[a], &candidates);
                    exact_arrays[a] = Some((before, None));
                }
                let (before, baseline) = exact_arrays[a].as_mut().unwrap();
                kept_mask[a][c.item_idx] = true;
                let after = assemble(&arrays[a], a, &kept_mask[a], &candidates);
                kept_mask[a][c.item_idx] = false;
                let Some((delta, tokens)) = counter.delta(before, &after, baseline) else {
                    return Ok(PruneAttempt::Uncounted);
                };
                if pool_tokens + delta <= budget_tokens {
                    exact_arrays[a] = Some((after, tokens));
                    exact_delta = Some(delta);
                    true
                } else {
                    false
                }
            });

        if fits {
            kept_mask[a][c.item_idx] = true;
            pool_bytes = trial_bytes;
            pool_tokens = match exact_delta {
                Some(delta) => pool_tokens + delta,
                None => {
                    exact_arrays[a] = None;
                    trial_tokens
                }
            };
            accepted += 1;
        }
    }

    // Audit every proposed drop before creating the output or handing originals to a store.
    let mut protected_rows = false;
    if let Some(patterns) = patterns {
        for ((array, kept), preserved) in arrays.iter().zip(&kept_mask).zip(&mut preserved_array) {
            if *preserved {
                continue;
            }
            for (row, &kept) in array.items.iter().zip(kept) {
                if counter.expired() {
                    return Ok(PruneAttempt::Uncounted);
                }
                if kept {
                    continue;
                }
                let Some(matched) = patterns.matches(row, &mut || counter.expired()) else {
                    // An unfinished protection proof cannot authorize any drop.
                    return Ok(PruneAttempt::Uncounted);
                };
                if matched {
                    *preserved = true;
                    protected_rows = true;
                    break;
                }
            }
        }
    }
    let preserved_candidates = arrays
        .iter()
        .zip(&preserved_array)
        .filter(|&(_, &kept)| kept)
        .map(|(array, _)| array.items.len())
        .sum::<usize>();
    let mut dropped = Vec::new();
    let mut dropped_candidates = 0;
    for Candidate {
        array_idx,
        item_idx,
        bytes,
        hash,
        ..
    } in candidates
    {
        // Path-protected and audit-rolled-back arrays must not contribute any store writes.
        if preserved_array[array_idx] || kept_mask[array_idx][item_idx] {
            continue;
        }
        dropped_candidates += 1;
        if let Some(hash) = hash {
            dropped.push(DroppedItem {
                hash,
                bytes,
                pointer: format!("{}/{}", arrays[array_idx].pointer, item_idx),
                producer: EvidenceProducer::JsonPrune,
            });
        }
    }

    if dropped_candidates == 0 {
        return Ok(if protected_rows {
            PruneAttempt::ProtectedRows
        } else {
            PruneAttempt::Unchanged
        });
    }

    let eligible_arrays = arrays.len();
    let pruned = rewrite_tree(
        value,
        &mut 0,
        &preserved_array,
        &kept_mask,
        &mut markers,
        min_items,
    );
    Ok(PruneAttempt::Selected(
        PruneOutcome {
            json: pruned,
            dropped,
            report: PruneReport {
                eligible_arrays,
                total_candidates,
                preserved_candidates,
                kept_candidates: total_candidates - preserved_candidates - dropped_candidates,
                dropped_candidates,
            },
        },
        protected_rows,
    ))
}

struct RankKey {
    query_score: f64,
    change_point: bool,
    outlier_score: f64,
    edge_bonus: bool,
}

impl RankKey {
    /// Higher is more important to keep. `Ordering::Greater` from this means `self` outranks
    /// `other`. Ties are NOT broken here (original index is the final tiebreak, applied by the
    /// stable sort that calls this, per candidate insertion order).
    fn cmp(&self, other: &RankKey) -> Ordering {
        self.query_score
            .total_cmp(&other.query_score)
            .then_with(|| self.change_point.cmp(&other.change_point))
            .then_with(|| {
                self.outlier_score
                    .partial_cmp(&other.outlier_score)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| self.edge_bonus.cmp(&other.edge_bonus))
    }
}

struct Candidate {
    array_idx: usize,
    item_idx: usize,
    bytes: Vec<u8>,
    hash: Option<String>,
    marker_bytes: Vec<u8>,
    rank: RankKey,
    fingerprint: String,
}

/// Design §4C: groups candidates by structural fingerprint, ranks within each group by the
/// static [`RankKey`] (highest first — a stable sort, so original insertion order = original
/// array-then-item order is the final tiebreak), then interleaves groups round-robin (groups
/// themselves ordered by their own best member's rank) so an early budget cutoff doesn't drain
/// one group before ever touching another. `BTreeMap` keeps fingerprint iteration
/// lexicographically deterministic — a `HashMap` here would make the walk order (and therefore
/// the output) nondeterministic between runs, since Rust's default hasher is randomized.
/// `eligible` restricts the walk to a subset of `candidates` (the ones actually worth
/// considering for dropping — see the auto-keep partition in `prune`); indices not in `eligible`
/// never appear in the returned order.
fn diversity_walk_order(candidates: &[Candidate], eligible: &[usize]) -> Vec<usize> {
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for &idx in eligible {
        groups
            .entry(&candidates[idx].fingerprint)
            .or_default()
            .push(idx);
    }
    let rank = |&a: &usize, &b: &usize| candidates[b].rank.cmp(&candidates[a].rank);
    for members in groups.values_mut() {
        members.sort_by(rank);
    }
    let mut active: Vec<_> = groups.into_values().collect();
    if active.len() == 1 {
        return active.pop().unwrap();
    }
    active.sort_by(|a, b| rank(&a[0], &b[0]));
    // Each round visits only live groups. The iterators are their own cursors.
    let mut active: Vec<_> = active.into_iter().map(Vec::into_iter).collect();
    let mut order = Vec::with_capacity(eligible.len());
    while !active.is_empty() {
        active.retain_mut(|members| {
            order.push(members.next().expect("nonempty group"));
            members.len() != 0
        });
    }
    order
}

fn assemble(
    array: &EligibleArray<'_>,
    array_idx: usize,
    kept_mask: &[bool],
    candidates: &[Candidate],
) -> Vec<u8> {
    let start = candidates.partition_point(|c| c.array_idx < array_idx);
    let mut optional = candidates[start..]
        .iter()
        .take_while(|c| c.array_idx == array_idx)
        .peekable();
    let mut bytes = vec![b'['];
    for (index, (item, &kept)) in array.items.iter().zip(kept_mask).enumerate() {
        let encoded = optional
            .next_if(|c| c.item_idx == index)
            .map(|c| if kept { &c.bytes } else { &c.marker_bytes })
            .filter(|bytes| !bytes.is_empty());
        if !kept && encoded.is_none() {
            continue;
        }
        if bytes.len() > 1 {
            bytes.push(b',');
        }
        if let Some(encoded) = encoded {
            bytes.extend_from_slice(encoded);
        } else if serde_json::to_writer(&mut bytes, item).is_err() {
            return Vec::new();
        }
    }
    bytes.push(b']');
    bytes
}

pub(crate) fn marker_json(hash: &str, namespace: &str) -> Value {
    let mut inner = Map::new();
    inner.insert("hash".to_string(), Value::String(hash.to_string()));
    inner.insert("alg".to_string(), Value::String("sha256".to_string()));
    inner.insert(
        "namespace".to_string(),
        Value::String(namespace.to_string()),
    );
    let mut outer = Map::new();
    outer.insert("$tf_ref".to_string(), Value::Object(inner));
    Value::Object(outer)
}

struct EligibleArray<'a> {
    path: String,
    pointer: String,
    items: &'a [Value],
}

pub(crate) fn has_prunable_array(value: &Value, minimum: usize, preserved: &[String]) -> bool {
    fn walk(value: &Value, path: &str, minimum: usize, preserved: &[String]) -> bool {
        match value {
            Value::Array(items) if items.len() >= minimum => !is_preserved(path, preserved),
            Value::Array(items) => items
                .iter()
                .any(|item| walk(item, path, minimum, preserved)),
            Value::Object(map) => map
                .iter()
                .any(|(key, item)| walk(item, &array_child_path(path, key), minimum, preserved)),
            _ => false,
        }
    }
    walk(value, "", minimum.max(MIN_ARRAY_LEN), preserved)
}

fn array_child_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_owned()
    } else {
        format!("{parent}.{key}")
    }
}

/// Recursively finds every array meeting the minimum in document order (objects
/// visited key-by-key, arrays visited index-by-index). Deliberately does NOT recurse into an
/// eligible array's own items to look for further nested eligible arrays inside them — doing so
/// would let a dropped parent item "orphan" child candidates that were independently scored,
/// which has no coherent selection semantics. Revisit only if real payloads need multi-level
/// nested pruning; sibling/independent eligible arrays elsewhere in the tree are unaffected by
/// this cut. Must stay traversal-identical to [`rewrite_tree`] — both increment their cursor in
/// lockstep over the same `Value`, which is how the two passes stay correlated without needing a
/// separate stable identity per array instance.
fn collect_eligible_arrays<'a>(
    value: &'a Value,
    path: String,
    pointer: String,
    out: &mut Vec<EligibleArray<'a>>,
    min_items: usize,
    expired: &mut impl FnMut() -> bool,
) -> Option<()> {
    if expired() {
        return None;
    }
    match value {
        Value::Array(items) if items.len() >= min_items => {
            out.push(EligibleArray {
                path,
                pointer,
                items,
            });
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_eligible_arrays(
                    item,
                    path.clone(),
                    format!("{pointer}/{index}"),
                    out,
                    min_items,
                    expired,
                )?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let child_path = array_child_path(&path, k);
                let escaped = k.replace('~', "~0").replace('/', "~1");
                collect_eligible_arrays(
                    v,
                    child_path,
                    format!("{pointer}/{escaped}"),
                    out,
                    min_items,
                    expired,
                )?;
            }
        }
        _ => {}
    }
    Some(())
}

pub(crate) fn eligible_item_count(
    value: &Value,
    minimum: usize,
    namespace: &str,
    expired: &mut impl FnMut() -> bool,
) -> Option<usize> {
    let mut arrays = Vec::new();
    collect_eligible_arrays(
        value,
        String::new(),
        String::new(),
        &mut arrays,
        minimum.max(MIN_ARRAY_LEN),
        expired,
    )?;
    let mut inline = 0;
    for item in arrays.iter().flat_map(|array| array.items) {
        if expired() {
            return None;
        }
        inline += usize::from(!crate::retrieval_store::is_scoped_json_reference(
            item, namespace,
        ));
    }
    Some(inline)
}

/// Mirror of [`collect_eligible_arrays`]'s traversal, consuming `preserved_array`/`kept_mask`/
/// `markers` (indexed by the same cursor order) to rebuild the document with dropped items
/// replaced by their markers.
fn rewrite_tree(
    value: Value,
    cursor: &mut usize,
    preserved_array: &[bool],
    kept_mask: &[Vec<bool>],
    markers: &mut [Vec<Option<Value>>],
    min_items: usize,
) -> Value {
    match value {
        Value::Array(items) if items.len() >= min_items => {
            let idx = *cursor;
            *cursor += 1;
            if preserved_array[idx] {
                return Value::Array(items);
            }
            let rebuilt: Vec<Value> = items
                .into_iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    if kept_mask[idx][i] {
                        Some(item)
                    } else {
                        markers[idx][i].take()
                    }
                })
                .collect();
            Value::Array(rebuilt)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| {
                    rewrite_tree(item, cursor, preserved_array, kept_mask, markers, min_items)
                })
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(
                    k,
                    rewrite_tree(v, cursor, preserved_array, kept_mask, markers, min_items),
                );
            }
            Value::Object(out)
        }
        _ => value,
    }
}

/// Puts specific dropped items back at their generated markers' JSON pointers — the fail-closed half of the
/// contract (`pipeline::apply_lossy_reduction`): an item whose `RetrievalStore::store` call
/// failed must not be silently lost, so the caller restores it here rather than leaving its
/// `$tf_ref` marker in place. Location identity keeps unrelated pre-existing markers untouched.
pub fn revert_markers(json: &Value, restore: &std::collections::HashMap<String, Value>) -> Value {
    let mut out = json.clone();
    for (pointer, original) in restore {
        if let Some(marker) = out.pointer_mut(pointer) {
            *marker = original.clone();
        }
    }
    out
}

/// Minimal dot-separated path match (exact equality, plus one fail-safe fallback) —
/// deliberately not full JSONPath (no `$`, `[*]`, filters, or recursive descent). A whole array
/// is preserved or it isn't; there's no field-level partial preservation in Phase 1.
///
/// `collect_eligible_arrays` never recurses into an array once it's deemed eligible, so a
/// preserve path naming something INSIDE an eligible array (e.g. `"groups.users"` when
/// `"groups"` itself is eligible) can never match its own array — nothing named `"groups.users"`
/// is ever registered as an `EligibleArray`. Silently matching nothing (the old behavior) means
/// `--lossy-preserve` can silently protect NOTHING, which is a safety promise a caller relied on
/// going unmet without any signal. Instead, treat any preserve path that is a strict
/// dot-separated prefix-extension of `array_path` as protecting the nearest enclosing eligible
/// array — the only array that path could possibly have meant, given Phase 1's no-recursion
/// scope cut.
///
/// The ROOT array is the degenerate case of that rule and must not be special-cased away: an
/// eligible root array has `array_path == ""`, and when the root itself is eligible it is the
/// ONLY eligible array in the document (`collect_eligible_arrays` stops there), so *every*
/// non-empty preserve path can only have meant something inside it. Building the prefix
/// conditionally — `""` at the root, `"{path}."` elsewhere — makes both cases the same
/// "strictly longer than the prefix, and starts with it" test; the earlier
/// `starts_with("{array_path}.")` form silently protected nothing at the root, since no path
/// starts with a bare `"."`.
fn is_preserved(array_path: &str, preserve_paths: &[String]) -> bool {
    let prefix = if array_path.is_empty() {
        String::new()
    } else {
        format!("{array_path}.")
    };
    preserve_paths.iter().any(|p| {
        p == array_path
            || (p.len() > prefix.len() && p.starts_with(&prefix))
            // A size gate can send the traversal into a previously eligible parent.
            // A protected ancestor must still cover that nested candidate.
            || (!p.is_empty() && array_path.strip_prefix(p)
                .is_some_and(|suffix| suffix.len() > 1 && suffix.starts_with('.')))
    })
}

#[derive(Debug, Clone, Copy)]
struct FieldStats {
    median: f64,
    mad: f64,
}

/// Per-array, per-field median and MAD, computed once over every item in the array (outlier-ness
/// is a property of the whole distribution, independent of which items are later chosen).
/// Object items contribute their numeric fields by key; bare-number items contribute under
/// [`SELF_FIELD`]. Uses a full sort for the exact median — `slice::select_nth_unstable` would be
/// the O(n) alternative; sort is simpler and plenty fast at realistic array sizes.
fn numeric_field_stats(items: &[Value]) -> BTreeMap<&str, FieldStats> {
    let mut values: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for item in items {
        match item {
            Value::Number(n) => {
                if let Some(f) = n.as_f64() {
                    values.entry(SELF_FIELD).or_default().push(f);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    if let Value::Number(n) = v
                        && let Some(f) = n.as_f64()
                    {
                        values.entry(k.as_str()).or_default().push(f);
                    }
                }
            }
            _ => {}
        }
    }
    values
        .into_iter()
        .filter(|(_, v)| v.len() >= MIN_ARRAY_LEN)
        .map(|(k, mut v)| {
            let median = exact_median(&mut v);
            let mut deviations: Vec<f64> = v.iter().map(|x| (x - median).abs()).collect();
            let mad = exact_median(&mut deviations);
            (k, FieldStats { median, mad })
        })
        .collect()
}

fn exact_median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let n = values.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

/// Design §4B item 2's corrected `MAD == 0` handling: `MAD > 0` uses the standard modified
/// z-score; `MAD == 0` (a value shared by the majority) means any *different* value is itself a
/// strong discrete-outlier signal, not "no signal" — the earlier draft had this backwards.
fn modified_z_score(value: f64, stats: &FieldStats) -> f64 {
    if stats.mad > 0.0 {
        (value - stats.median).abs() / (1.4826 * stats.mad)
    } else if value == stats.median {
        0.0
    } else {
        DISCRETE_OUTLIER_SCORE
    }
}

fn numeric_outlier_score(item: &Value, stats: &BTreeMap<&str, FieldStats>) -> f64 {
    match item {
        Value::Number(n) => n
            .as_f64()
            .and_then(|f| stats.get(SELF_FIELD).map(|s| modified_z_score(f, s)))
            .unwrap_or(0.0),
        Value::Object(map) => map
            .iter()
            .filter_map(|(k, v)| {
                let Value::Number(n) = v else { return None };
                let f = n.as_f64()?;
                let s = stats.get(k.as_str())?;
                Some(modified_z_score(f, s))
            })
            .fold(0.0, f64::max),
        _ => 0.0,
    }
}

fn is_numeric_change_point(items: &[Value], index: usize) -> bool {
    const WINDOW: usize = 3;
    let Some(start) = index.checked_sub(WINDOW) else {
        return false;
    };
    let Some(window) = items.get(start..index + WINDOW) else {
        return false;
    };
    let (before, after) = window.split_at(WINDOW);
    let sustained_shift = |field: Option<&str>, new: f64| {
        let sample = |row: &Value| field.map_or(Some(row), |key| row.get(key))?.as_f64();
        let Some(old) = sample(&before[WINDOW - 1]) else {
            return false;
        };
        let jump = (new - old).abs();
        if jump == 0.0 || !jump.is_finite() {
            return false;
        }
        // Support on both sides avoids rewarding a singleton spike or a uniform trend.
        let drift = jump / 4.0;
        before[..WINDOW - 1]
            .iter()
            .all(|row| sample(row).is_some_and(|value| (value - old).abs() <= drift))
            && after[1..]
                .iter()
                .all(|row| sample(row).is_some_and(|value| (value - new).abs() <= drift))
    };
    match &after[0] {
        Value::Number(value) => value
            .as_f64()
            .is_some_and(|value| sustained_shift(None, value)),
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            value
                .as_f64()
                .is_some_and(|value| sustained_shift(Some(key), value))
        }),
        _ => false,
    }
}

const STATUS_FALSE_KEYS: &[&str] = &["success", "ok", "healthy", "passed", "valid"];
const FAILURE_TRUE_KEYS: &[&str] = &["failed", "iserror", "is_error"];
const ERROR_COUNT_KEYS: &[&str] = &[
    "error_count",
    "errors",
    "failures",
    "failure_count",
    "retries",
    "retry_count",
];
const STATUS_CODE_KEYS: &[&str] = &["status", "status_code", "http_status", "code"];
const STATUS_LABEL_KEYS: &[&str] = &["status", "severity", "level"];
const FAILURE_LABELS: &[&str] = &["error", "failed", "failure", "fatal", "critical"];

#[cfg(test)]
fn has_structural_failure_signal(item: &Value) -> bool {
    structural_failure_signal_checked(item, || false).unwrap_or(false)
}

/// Match typed failure fields, not substrings in serialized text. None means expiry.
pub fn structural_failure_signal_checked(
    item: &Value,
    mut expired: impl FnMut() -> bool,
) -> Option<bool> {
    let Value::Object(map) = item else {
        return Some(false);
    };
    for (index, (key, value)) in map.iter().enumerate() {
        if index.is_multiple_of(64) && expired() {
            return None;
        }
        let key_is = |names: &[&str]| names.iter().any(|name| key.eq_ignore_ascii_case(name));
        if (value == &Value::Bool(false) && key_is(STATUS_FALSE_KEYS))
            || (value == &Value::Bool(true) && key_is(FAILURE_TRUE_KEYS))
        {
            return Some(true);
        }
        if key.eq_ignore_ascii_case("error")
            && match value {
                Value::Bool(error) => *error,
                Value::String(error) => !trim_failure_text(error, &mut expired)?.is_empty(),
                Value::Object(error) => !error.is_empty(),
                _ => false,
            }
        {
            return Some(true);
        }
        if (value.as_f64().is_some_and(|f| f > 0.0) && key_is(ERROR_COUNT_KEYS))
            || (value.as_array().is_some_and(|errors| !errors.is_empty())
                && key.eq_ignore_ascii_case("errors"))
        {
            return Some(true);
        }
        if value.as_i64().is_some_and(|n| (400..=599).contains(&n)) && key_is(STATUS_CODE_KEYS) {
            return Some(true);
        }
        if let Some(label) = value.as_str().filter(|_| key_is(STATUS_LABEL_KEYS)) {
            let label = trim_failure_text(label, &mut expired)?;
            if FAILURE_LABELS
                .iter()
                .any(|failure| label.eq_ignore_ascii_case(failure))
            {
                return Some(true);
            }
        }
    }
    Some(false)
}

fn trim_failure_text<'a>(text: &'a str, expired: &mut impl FnMut() -> bool) -> Option<&'a str> {
    if text.len() <= 4096 {
        return Some(text.trim());
    }
    let Some((start, _)) = first_non_whitespace(text.char_indices(), expired)? else {
        return Some("");
    };
    let (end, last) = first_non_whitespace(text.char_indices().rev(), expired)?
        .expect("a non-whitespace character exists");
    Some(&text[start..end + last.len_utf8()])
}

fn first_non_whitespace(
    chars: impl Iterator<Item = (usize, char)>,
    expired: &mut impl FnMut() -> bool,
) -> Option<Option<(usize, char)>> {
    for (index, item) in chars.enumerate() {
        // 1,024 Unicode scalar values span at most 4 KiB.
        if index.is_multiple_of(1024) && expired() {
            return None;
        }
        if !item.1.is_whitespace() {
            return Some(Some(item));
        }
    }
    Some(None)
}

// Inner array rows cannot be selected separately, so protect the enclosing selectable row.
fn nested_failure_signal(value: &Value, counter: &mut PruneCounter<'_>) -> Option<bool> {
    match value {
        Value::Array(items) => {
            for item in items {
                if counter.expired() {
                    return None;
                }
                if structural_failure_signal_checked(item, || counter.expired())?
                    || nested_failure_signal(item, counter)?
                {
                    return Some(true);
                }
            }
        }
        Value::Object(fields) => {
            for (index, child) in fields.values().enumerate() {
                if index.is_multiple_of(64) && counter.expired() {
                    return None;
                }
                // Traverse object wrappers without interpreting their metadata as row signals.
                if (child.is_array() || child.is_object()) && nested_failure_signal(child, counter)?
                {
                    return Some(true);
                }
            }
        }
        _ => {}
    }
    Some(false)
}

/// Coarse structural shape signature for the diversity allocator (design §4C): object items
/// group by their sorted key set, everything else groups by its JSON type name.
fn structural_fingerprint(item: &Value) -> String {
    match item {
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
            keys.sort_unstable();
            keys.join(",")
        }
        Value::Array(_) => "array".to_string(),
        Value::Number(_) => "number".to_string(),
        Value::String(_) => "string".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Null => "null".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token_estimator::ByteHeuristicEstimator;

    mod c13 {
        #[cfg(feature = "tiktoken")]
        use crate as core_under_test;
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/c13.rs"
        ));
    }
    use c13::{PRUNING_ERROR_IDS, thousand_pruning_rows};

    struct ObserveCount<F>(F);

    impl<F: Fn(&[u8]) -> usize> TokenEstimator for ObserveCount<F> {
        fn info(&self) -> crate::report::EstimatorInfo {
            ByteHeuristicEstimator.info()
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            (self.0)(bytes)
        }
    }

    fn opts(ratio: f64) -> LossyOptions {
        LossyOptions {
            preserve_paths: Vec::new(),
            ratio,
            namespace: "default".to_string(),
        }
    }

    /// A `$tf_ref` marker has real, fixed overhead (hash/alg/namespace scaffolding, ~120+
    /// bytes) — an item genuinely smaller than that can never be worth dropping (see the
    /// budget-scale comment in `prune`), so most tests need items padded comfortably past it to
    /// exercise actual dropping, not just the "too small to bother" free-keep path.
    fn padding() -> String {
        "x".repeat(150)
    }

    #[test]
    fn ratio_at_or_above_one_is_a_clean_noop() {
        let input = br#"{"items":[{"a":1},{"a":2},{"a":3}]}"#;
        assert!(
            prune(input, &opts(1.0), &ByteHeuristicEstimator)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn no_eligible_arrays_is_a_clean_noop() {
        let input = br#"{"a":1,"items":[1]}"#; // single-item array is below MIN_ARRAY_LEN
        assert!(
            prune(input, &opts(0.1), &ByteHeuristicEstimator)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn size_thresholds_keep_smaller_arrays_and_match_nested_rewrite_paths() {
        let padded = padding();
        let value = serde_json::json!({
            "small": [{"id":1,"pad":padded},{"id":2,"pad":padded}],
            "wrapper": [{"results":[{"id":1,"pad":padded},{"id":2,"pad":padded},
                                    {"id":3,"pad":padded},{"id":4,"pad":padded}]}],
        });
        let bytes = serde_json::to_vec(&value).unwrap();
        for minimum in [0, 3, 4] {
            let outcome =
                prune_with_min_items(&bytes, &opts(0.0), &ByteHeuristicEstimator, minimum)
                    .unwrap()
                    .unwrap();
            assert!(!outcome.dropped.is_empty());
            if minimum > 2 {
                assert_eq!(outcome.json["small"], value["small"]);
                assert!(
                    outcome
                        .dropped
                        .iter()
                        .all(|item| item.pointer.starts_with("/wrapper/0/results/"))
                );
            }
        }
        assert!(
            prune_with_min_items(&bytes, &opts(0.0), &ByteHeuristicEstimator, 5)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn preserved_array_is_never_touched_even_at_zero_ratio() {
        let input = serde_json::json!({"items": [{"a":1},{"a":2},{"a":3},{"a":4}]});
        let mut o = opts(0.0);
        o.preserve_paths = vec!["items".to_string()];
        let bytes = serde_json::to_vec(&input).unwrap();
        assert!(
            prune(&bytes, &o, &ByteHeuristicEstimator)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn preserved_array_alongside_a_prunable_one_never_leaks_into_dropped_or_the_report() {
        // Regression test: an adversarial review caught that the dropped-item collection loop
        // didn't skip preserved arrays, so every item of `keep_me` was wrongly pushed into
        // `outcome.dropped` (even though the output JSON correctly left it untouched) -- which
        // both persisted "preserved" content to the retrieval store one layer up, and caused
        // `total_candidates - preserved_candidates - dropped_candidates` to underflow whenever
        // preserved items outnumbered the real kept count among prunable arrays, exactly the
        // shape here (3 preserved vs. only a few of the 4 prune_me items surviving at ratio 0.1).
        let p = padding();
        // `keep_me` items carry a distinct marker field so byte-comparison below can never
        // coincidentally match a genuinely-dropped `prune_me` item -- a real leak vs. a
        // fixture content collision must not be ambiguous.
        let keep_items: Vec<Value> = (0..3)
            .map(|i| serde_json::json!({"a": i, "guard": "KEEP_ME", "pad": p}))
            .collect();
        let prune_items: Vec<Value> = (0..4)
            .map(|i| serde_json::json!({"a": i, "pad": p}))
            .collect();
        let input = serde_json::json!({"keep_me": keep_items, "prune_me": prune_items});
        let bytes = serde_json::to_vec(&input).unwrap();
        let mut o = opts(0.1);
        o.preserve_paths = vec!["keep_me".to_string()];

        let outcome = prune(&bytes, &o, &ByteHeuristicEstimator).unwrap().unwrap();

        // No dropped item's bytes may parse back as one of the preserved keep_me items.
        let keep_me_bytes: Vec<Vec<u8>> = keep_items
            .iter()
            .map(|v| serde_json::to_vec(v).unwrap())
            .collect();
        for d in &outcome.dropped {
            assert!(
                !keep_me_bytes.contains(&d.bytes),
                "a preserved item leaked into outcome.dropped: {:?}",
                String::from_utf8_lossy(&d.bytes)
            );
        }
        // The report's arithmetic must be internally consistent (this would have panicked with
        // an underflow before the fix).
        assert_eq!(
            outcome.report.total_candidates,
            outcome.report.preserved_candidates
                + outcome.report.kept_candidates
                + outcome.report.dropped_candidates
        );
        assert_eq!(outcome.report.preserved_candidates, 3);
        // keep_me's 3 items must all still be present, untouched, in the output.
        let out_keep_me = outcome.json["keep_me"].as_array().unwrap();
        assert_eq!(out_keep_me, &keep_items);
    }

    #[test]
    fn large_uniform_array_prunes_without_quadratic_blowup() {
        // Regression test for an adversarial review's O(n^2) finding: many candidates landing
        // right at the budget boundary (uniform item size) used to fall through to the
        // expensive exact-recount tier for nearly every item once the budget saturated, with no
        // cap -- turning the walk quadratic. This asserts it stays fast at a size where the old
        // behavior was measured taking multiple seconds (debug build, cheap heuristic
        // estimator): a real regression would make this test time out or take far longer than
        // this generous bound.
        let p = "x".repeat(150);
        let items: Vec<Value> = (0..3000)
            .map(|i| serde_json::json!({"n": i, "pad": p}))
            .collect();
        let input = serde_json::json!({"items": items});
        let bytes = serde_json::to_vec(&input).unwrap();

        let start = std::time::Instant::now();
        let outcome = prune(&bytes, &opts(0.3), &ByteHeuristicEstimator).unwrap();
        let elapsed = start.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "prune() on 3000 uniform items took {elapsed:?} -- likely a quadratic regression"
        );
        // Still does real work, not a no-op that trivially "passes" by doing nothing.
        assert!(outcome.is_some());
    }

    #[test]
    fn zero_ratio_drops_low_priority_items_from_an_unpreserved_array() {
        let p = padding();
        let input = serde_json::json!({"items": (0..6).map(|i| serde_json::json!({"a": i, "pad": p})).collect::<Vec<_>>()});
        let bytes = serde_json::to_vec(&input).unwrap();
        let outcome = prune(&bytes, &opts(0.0), &ByteHeuristicEstimator)
            .unwrap()
            .expect("some items should drop at ratio 0.0");
        assert!(outcome.report.dropped_candidates > 0);
        assert_eq!(
            outcome.report.dropped_candidates + outcome.report.kept_candidates,
            outcome.report.total_candidates
        );
        // Every dropped item's marker must actually be present in the rewritten document.
        let s = serde_json::to_string(&outcome.json).unwrap();
        assert_eq!(s.matches("$tf_ref").count(), outcome.dropped.len());
    }

    #[test]
    fn mad_zero_and_equal_to_median_has_no_outlier_signal() {
        let stats = FieldStats {
            median: 0.0,
            mad: 0.0,
        };
        assert_eq!(modified_z_score(0.0, &stats), 0.0);
    }

    #[test]
    fn mad_zero_and_different_from_median_is_a_strong_discrete_outlier() {
        // The [0,0,0,0,1]-shaped case: MAD collapses to 0, but the lone `1` must NOT be
        // suppressed as "no signal" -- it's exactly what MAD exists to catch.
        let stats = FieldStats {
            median: 0.0,
            mad: 0.0,
        };
        assert_eq!(modified_z_score(1.0, &stats), DISCRETE_OUTLIER_SCORE);
    }

    #[test]
    fn mad_positive_uses_the_standard_modified_z_score_formula() {
        let stats = FieldStats {
            median: 10.0,
            mad: 2.0,
        };
        let expected = (15.0_f64 - 10.0).abs() / (1.4826 * 2.0);
        assert!((modified_z_score(15.0, &stats) - expected).abs() < 1e-9);
    }

    #[test]
    fn structural_failure_signal_is_value_aware_not_substring_matched() {
        // These must NOT be flagged: the substring "error" appears, but the value is falsy/zero.
        assert!(!has_structural_failure_signal(
            &serde_json::json!({"error_count": 0})
        ));
        assert!(!has_structural_failure_signal(
            &serde_json::json!({"failed": false})
        ));
        // These MUST be flagged: real signal.
        assert!(has_structural_failure_signal(
            &serde_json::json!({"success": false})
        ));
        assert!(has_structural_failure_signal(
            &serde_json::json!({"error_count": 3})
        ));
        assert!(has_structural_failure_signal(
            &serde_json::json!({"status_code": 503})
        ));
        assert!(!has_structural_failure_signal(
            &serde_json::json!({"status_code": 200})
        ));
        assert!(!has_structural_failure_signal(
            &serde_json::json!({"error": "", "errors": [], "severity": "warning", "detail": "no errors"})
        ));
        assert!(has_structural_failure_signal(
            &serde_json::json!({"errors": [{"message":"failed to load item"}]})
        ));
        assert!(has_structural_failure_signal(
            &serde_json::json!({"error": {"message":"failed to load item"}})
        ));
        assert!(!has_structural_failure_signal(
            &serde_json::json!({"isError":false,"is_error":false})
        ));
    }

    #[test]
    fn structural_failure_signal_survives_the_full_pipeline_at_low_ratio() {
        // A planted mid-array anomaly with a value-aware failure signal, surrounded by bland
        // filler -- the exact "plant the answer mid-array" shape the design doc's eval plan
        // requires. Must survive even at an aggressive (low) ratio.
        let p = padding();
        let mut items: Vec<Value> = (0..20)
            .map(|i| serde_json::json!({"id": i, "success": true, "pad": p}))
            .collect();
        items[10] = serde_json::json!({"id": 10, "success": false, "pad": p});
        let input = serde_json::json!({"items": items});
        let bytes = serde_json::to_vec(&input).unwrap();
        let outcome = prune(&bytes, &opts(0.1), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        let arr = outcome.json["items"].as_array().unwrap();
        assert_eq!(arr[10]["success"], serde_json::json!(false));
    }

    #[test]
    fn nested_failure_keeps_only_its_enclosing_batch_mandatory() {
        use crate::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

        let mut batches = (0..6)
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "metadata": {"status": "error"},
                    "payload": {"records": [{"status": "ok", "detail": padding()}]}
                })
            })
            .collect::<Vec<_>>();
        batches[3]["payload"]["records"][0]["status"] = serde_json::json!("error");
        let input = serde_json::to_vec(&serde_json::json!({"batches": batches})).unwrap();
        let options = opts(0.0);
        for remove in [false, true] {
            let PruneAttempt::Selected(outcome, _) = prune_with_counts(
                PruneInput::Raw(&input),
                &options,
                (0, None),
                remove,
                None,
                None,
                PruneCounter::Unbounded(&ByteHeuristicEstimator),
            )
            .unwrap() else {
                panic!("healthy batches must remain droppable");
            };
            let live = outcome.json["batches"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|batch| batch.get("$tf_ref").is_none());
            assert!(
                live.eq(std::iter::once(&batches[3])),
                "the full nested failure must stay inline, but object metadata is not a row (remove={remove})"
            );
            assert_eq!(outcome.report.dropped_candidates, 5);
            if !remove {
                let store = RetrievalStore::memory();
                for item in &outcome.dropped {
                    store.store(&item.bytes, &options.namespace, None).unwrap();
                }
                let wire = serde_json::to_vec(&outcome.json).unwrap();
                let RetrievalOutcome::Found(restored) = resolve_markers(
                    &wire,
                    Some(&store),
                    &options.namespace,
                    std::slice::from_ref(&options.namespace),
                    None,
                )
                .unwrap() else {
                    panic!("the original batch envelope must restore");
                };
                assert_eq!(restored.bytes, input);
            }
        }
    }

    #[test]
    fn nested_failure_scan_honors_expiry_before_pricing_rows() {
        let children = vec![serde_json::json!({"status": "ok"}); 64];
        let mut batches = vec![serde_json::json!({"payload": {"records": children}})];
        batches.extend((0..5).map(|id| serde_json::json!({"id": id, "detail": padding()})));
        let priced = std::cell::Cell::new(0);
        let estimator = ObserveCount(|bytes: &[u8]| {
            priced.set(priced.get() + 1);
            ByteHeuristicEstimator.count_bytes(bytes)
        });
        let mut polls = 0;
        let outcome = prune_with_counts(
            PruneInput::Admitted(serde_json::json!({"batches": batches})),
            &opts(0.0),
            (0, None),
            true,
            None,
            None,
            PruneCounter::Bounded(&estimator, &mut || {
                polls += 1;
                polls >= 16
            }),
        )
        .unwrap();
        assert_eq!(
            priced.get(),
            0,
            "expiry inside the nested scan must beat pricing"
        );
        assert!(matches!(outcome, PruneAttempt::Uncounted));
    }

    #[test]
    fn typed_failure_scans_stop_on_deadline_inside_wide_rows_and_long_labels() {
        let mut wide: serde_json::Map<_, _> = (0..4096)
            .map(|index| (format!("annotation_{index}"), Value::Null))
            .collect();
        wide.insert("status".into(), serde_json::json!("critical"));
        let whitespace = " \t\u{3000}".repeat(50_000);
        for (case, row) in [
            ("wide row", Value::Object(wide)),
            (
                "trailing label space",
                serde_json::json!({"STATUS": format!("FaTaL{whitespace}")}),
            ),
            (
                "leading error space",
                serde_json::json!({"error": format!("{whitespace}the job failed")}),
            ),
        ] {
            assert!(has_structural_failure_signal(&row), "{case}");
            for nested in [false, true] {
                let first = if nested {
                    serde_json::json!({"payload": {"records": [row]}})
                } else {
                    row.clone()
                };
                let mut batches = vec![first];
                batches.extend(vec![serde_json::json!({"failed": true}); 5]);
                let mut polls = 0;
                let outcome = prune_with_counts(
                    PruneInput::Admitted(serde_json::json!({"batches": batches})),
                    &opts(0.0),
                    (0, None),
                    true,
                    None,
                    None,
                    PruneCounter::Bounded(&ByteHeuristicEstimator, &mut || {
                        polls += 1;
                        polls >= 32
                    }),
                )
                .unwrap();
                assert!(
                    matches!(outcome, PruneAttempt::Uncounted),
                    "{case}, nested={nested}: expiry must interrupt typed matching, got {polls} polls"
                );
            }
        }
    }

    #[test]
    fn pruning_keeps_every_error_row_before_allocating_the_optional_pool() {
        use crate::retrieval_store::{RetrievalOutcome, RetrievalStore, resolve_markers};

        let items = thousand_pruning_rows();
        let input = serde_json::to_vec(&serde_json::json!({"items":items})).unwrap();
        let options = opts(0.0);
        for remove in [false, true] {
            let PruneAttempt::Selected(outcome, false) = prune_with_counts(
                PruneInput::Raw(&input),
                &options,
                (0, None),
                remove,
                None,
                None,
                PruneCounter::Unbounded(&ByteHeuristicEstimator),
            )
            .unwrap() else {
                panic!("expected an admitted pruning proposal");
            };
            let output_rows = outcome.json["items"].as_array().unwrap();
            let live: Vec<_> = output_rows
                .iter()
                .filter(|row| row.get("$tf_ref").is_none())
                .collect();
            for id in PRUNING_ERROR_IDS {
                assert!(
                    live.contains(&&items[id]),
                    "removed failure {id} with remove={remove}"
                );
            }
            assert!(live.len() <= 20, "too many live rows: {}", live.len());
            assert_eq!(outcome.report.kept_candidates, live.len());
            assert_eq!(outcome.report.dropped_candidates + live.len(), items.len());
            if remove {
                assert!(outcome.dropped.is_empty());
                assert_eq!(output_rows.len(), live.len());
            } else {
                assert_eq!(output_rows.len(), items.len());
                let store = RetrievalStore::memory();
                let mut dropped = outcome.dropped.iter();
                for (index, row) in output_rows.iter().enumerate() {
                    if row.get("$tf_ref").is_none() {
                        assert_eq!(*row, items[index]);
                        continue;
                    }
                    let marker = &row["$tf_ref"];
                    let original = dropped.next().unwrap();
                    assert_eq!(original.pointer, format!("/items/{index}"));
                    let expected = serde_json::to_vec(&items[index]).unwrap();
                    assert_eq!(original.bytes, expected);
                    let stored = store
                        .store(&original.bytes, &options.namespace, None)
                        .unwrap();
                    assert_eq!(marker["hash"], stored.hash);
                    assert_eq!(
                        store.retrieve(&stored.hash, &options.namespace),
                        RetrievalOutcome::Found(expected)
                    );
                }
                assert!(dropped.next().is_none());
                let wire = serde_json::to_vec(&outcome.json).unwrap();
                let RetrievalOutcome::Found(restored) = resolve_markers(
                    &wire,
                    Some(&store),
                    &options.namespace,
                    std::slice::from_ref(&options.namespace),
                    None,
                )
                .unwrap() else {
                    panic!("the complete JSON envelope must restore");
                };
                assert_eq!(restored.bytes, input);
            }
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    #[ignore = "manual release-mode C13 selector latency qualification"]
    fn thousand_row_pruning_latency_with_exact_tokens() {
        measure_thousand_row_selector(false);
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    #[ignore = "manual release-mode C13 cooperative selector latency qualification"]
    fn thousand_row_pruning_latency_with_cooperative_counts() {
        measure_thousand_row_selector(true);
    }

    #[cfg(feature = "tiktoken")]
    fn measure_thousand_row_selector(bounded: bool) {
        use std::time::{Duration, Instant};

        let estimator = crate::token_estimator::TiktokenEstimator::o200k_base().unwrap();
        let items = thousand_pruning_rows();
        let input = serde_json::to_vec(&serde_json::json!({"items":items})).unwrap();
        let options = opts(0.0);
        let mut slowest = Duration::ZERO;
        for remove in [false, true] {
            let select = || {
                let started = Instant::now();
                let mut expired = || started.elapsed() >= Duration::from_secs(2);
                let counter = if bounded {
                    PruneCounter::Bounded(&estimator, &mut expired)
                } else {
                    PruneCounter::Unbounded(&estimator)
                };
                let PruneAttempt::Selected(outcome, false) = prune_with_counts(
                    PruneInput::Raw(&input),
                    &options,
                    (0, None),
                    remove,
                    None,
                    None,
                    counter,
                )
                .unwrap() else {
                    panic!("expected pruning with remove={remove}");
                };
                outcome
            };
            select(); // Warm the estimator's request path before collecting timings.
            let mut times = [Duration::ZERO; 9];
            for elapsed in &mut times {
                let start = Instant::now();
                let outcome = select();
                *elapsed = start.elapsed();
                let live: Vec<_> = outcome.json["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| row.get("$tf_ref").is_none())
                    .collect();
                assert!(live.len() <= 20);
                assert_eq!(outcome.report.kept_candidates, live.len());
                assert_eq!(outcome.report.dropped_candidates + live.len(), items.len());
                assert_eq!(
                    outcome.dropped.len(),
                    if remove { 0 } else { items.len() - live.len() }
                );
                for id in PRUNING_ERROR_IDS {
                    assert!(live.contains(&&items[id]), "removed failure {id}");
                }
            }
            times.sort_unstable();
            // With nine samples nearest-rank p95 is the maximum.
            let p95 = times[8];
            eprintln!(
                "C13: bounded={bounded}, remove={remove}, {} bytes, p50={:?}, p95={p95:?}",
                input.len(),
                times[4]
            );
            slowest = slowest.max(p95);
        }
        assert!(
            slowest < Duration::from_millis(20),
            "warmed selector p95: {slowest:?}"
        );
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    #[ignore = "manual release-mode C13 full Core request latency measurement"]
    fn thousand_row_pruning_end_to_end_with_exact_tokens() {
        use crate::Fidelity;

        let _ = c13::measure_request_modes(
            &[
                (Fidelity::Lossy, false),
                (Fidelity::Reversible, true),
                (Fidelity::Reversible, false),
            ],
            3,
        );
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    #[ignore = "manual release-mode C13 reversible preview latency qualification, no publication"]
    fn thousand_row_pruning_preview_latency_with_exact_tokens() {
        c13::assert_preview_gate();
    }

    #[test]
    fn exact_trials_do_not_recount_an_unchanged_array() {
        let p = padding();
        let input = serde_json::to_vec(&serde_json::json!({
            "items": (0..6).map(|i| serde_json::json!({"id": i, "pad": p})).collect::<Vec<_>>(),
        }))
        .unwrap();
        let empty_array_counts = std::cell::Cell::new(0);
        let single_row_trials = std::cell::Cell::new(0);
        let estimator = ObserveCount(|bytes: &[u8]| {
            if bytes == b"[]" {
                empty_array_counts.set(empty_array_counts.get() + 1);
            } else if bytes.starts_with(b"[{") {
                single_row_trials.set(single_row_trials.get() + 1);
            }
            ByteHeuristicEstimator.count_bytes(bytes)
        });
        let PruneAttempt::Selected(outcome, false) = prune_with_counts(
            PruneInput::Raw(&input),
            &opts(0.0),
            (0, None),
            true,
            None,
            None,
            PruneCounter::Bounded(&estimator, &mut || false),
        )
        .unwrap() else {
            panic!("expected all optional rows to be removed");
        };
        assert_eq!(outcome.json["items"], serde_json::json!([]));
        assert_eq!(single_row_trials.get(), 6);
        assert_eq!(empty_array_counts.get(), 1);
    }

    #[test]
    fn exact_trials_pass_the_unchanged_array_to_replacement_accounting() {
        use std::cell::Cell;

        struct CountReplacements(Cell<usize>);
        impl TokenEstimator for CountReplacements {
            fn info(&self) -> crate::report::EstimatorInfo {
                ByteHeuristicEstimator.info()
            }

            fn count_bytes(&self, bytes: &[u8]) -> usize {
                bytes.len()
            }

            fn count_bytes_after_replacement(
                &self,
                before: &[u8],
                after: &[u8],
                original_tokens: usize,
            ) -> usize {
                assert_eq!(original_tokens, before.len());
                let original: Vec<Value> = serde_json::from_slice(before).unwrap();
                let trial: Vec<Value> = serde_json::from_slice(after).unwrap();
                assert_eq!(serde_json::to_vec(&original).unwrap(), before);
                assert_eq!(serde_json::to_vec(&trial).unwrap(), after);
                assert_eq!(original.len(), trial.len());
                assert!(original.iter().all(|row| row.get("$tf_ref").is_some()));
                assert_eq!(
                    trial.iter().filter(|row| row.get("pad").is_some()).count(),
                    1
                );
                self.0.set(self.0.get() + 1);
                after.len()
            }
        }

        let p = format!("{}\n\"é🌲", padding());
        let input = serde_json::to_vec(&serde_json::json!({
            "items": (0..6).map(|i| serde_json::json!({"id": i, "pad": p})).collect::<Vec<_>>(),
        }))
        .unwrap();
        let estimator = CountReplacements(Cell::new(0));
        let outcome = prune(&input, &opts(0.0), &estimator).unwrap().unwrap();
        assert_eq!(outcome.dropped.len(), 6);
        assert_eq!(estimator.0.get(), 6);
    }

    #[test]
    fn preserve_pattern_audit_discards_the_proposal_on_mid_row_expiry() {
        use std::cell::Cell;

        let bytes = serde_json::to_vec(&serde_json::json!({
            "items": [
                {"id":1,"details":[{"note":"routine"}, {"key":"KEEP","pad":padding()}]},
                {"id":2,"details":[{"note":"routine"}, {"key":"ordinary","pad":padding()}]}
            ]
        }))
        .unwrap();
        let patterns = PreservePatterns::compile(&["^KEEP$".into()])
            .unwrap()
            .unwrap();
        let run = |patterns: Option<&PreservePatterns>, stop: Option<usize>| {
            let checks = Cell::new(0);
            let mut expired = || {
                checks.set(checks.get() + 1);
                stop.is_some_and(|limit| checks.get() >= limit)
            };
            let proposal = prune_with_counts(
                PruneInput::Raw(&bytes),
                &opts(0.0),
                (0, Some(0)),
                false,
                None,
                patterns,
                PruneCounter::Bounded(&ByteHeuristicEstimator, &mut expired),
            )
            .unwrap();
            (proposal, checks.get())
        };
        let (baseline, before_audit) = run(None, None);
        let PruneAttempt::Selected(baseline, false) = baseline else {
            panic!("control must select both optional rows");
        };
        assert_eq!(baseline.dropped.len(), 2);
        assert!(matches!(
            run(Some(&patterns), None).0,
            PruneAttempt::ProtectedRows
        ));

        let (interrupted, checks) = run(Some(&patterns), Some(before_audit + 4));
        assert!(matches!(interrupted, PruneAttempt::Uncounted));
        assert_eq!(checks, before_audit + 4);
    }

    #[test]
    fn a_batch_with_only_errors_needs_no_candidate_counts_or_evidence() {
        let bytes = br#"{"items":[{"failed":true},{"error_count":1},{"status":503}]}"#;
        for remove in [false, true] {
            let outcome = prune_with_counts(
                PruneInput::Raw(bytes),
                &opts(0.0),
                (0, None),
                remove,
                None,
                None,
                PruneCounter::Bounded(
                    &ObserveCount(|_: &[u8]| {
                        panic!("error-only input need not evaluate a candidate")
                    }),
                    &mut || false,
                ),
            )
            .unwrap();
            assert!(matches!(outcome, PruneAttempt::Unchanged));
        }
    }

    #[test]
    fn mandatory_rows_still_supply_bm25_corpus_statistics() {
        let items = vec![
            serde_json::json!({"detail":"alpha","failed":false}),
            serde_json::json!({"detail":"beta","failed":false}),
            serde_json::json!({"detail":"beta","failed":false}),
            serde_json::json!({"detail":"alpha","failed":true}),
            serde_json::json!({"detail":"alpha","failed":true}),
        ];
        let kept: Vec<_> = items.iter().map(has_structural_failure_signal).collect();
        let arrays = [EligibleArray {
            path: "rows".into(),
            pointer: "/rows".into(),
            items: &items,
        }];
        let query = PruningQuery::new("alpha beta").unwrap();
        let mut ranking = QueryRanking::new(&query);
        let scores = &ranking.scores(&arrays, &[kept])[0];
        assert!(scores[1] > scores[0], "beta is rarer in the original array");
    }

    #[test]
    fn is_deterministic_across_repeated_runs() {
        let p = padding();
        let input = serde_json::json!({"items": (0..15).map(|i| serde_json::json!({"n": i, "pad": p})).collect::<Vec<_>>()});
        let bytes = serde_json::to_vec(&input).unwrap();
        let a = prune(&bytes, &opts(0.3), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        let b = prune(&bytes, &opts(0.3), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        assert_eq!(a.json, b.json);
        assert_eq!(
            a.dropped.iter().map(|d| &d.hash).collect::<Vec<_>>(),
            b.dropped.iter().map(|d| &d.hash).collect::<Vec<_>>()
        );
    }

    #[test]
    fn change_point_requires_contiguous_support_on_both_sides() {
        for (rows, expected) in [
            (serde_json::json!([10, 11, 10, 30, 29, 31]), true),
            (serde_json::json!([30, 29, 31, 10, 10, 11]), true),
            (serde_json::json!([10, 10, 10, 30, 10, 10]), false),
            (serde_json::json!([10, 11, 12, 13, 14, 15]), false),
            (
                serde_json::json!([{"ms":10}, {}, {"ms":10}, {"ms":30}, {"ms":30}, {"ms":30}]),
                false,
            ),
        ] {
            let items = rows.as_array().unwrap();
            assert_eq!(is_numeric_change_point(items, 3), expected, "{rows}");
            assert!(!is_numeric_change_point(items, 2));
            assert!(!is_numeric_change_point(items, 4));
        }
    }

    #[test]
    fn a_tight_pruning_budget_keeps_the_start_of_a_sustained_numeric_shift() {
        let p = padding();
        let rows: Vec<_> = (0..12)
            .map(|i| {
                serde_json::json!({
                    "id": format!("{i:02}"),
                    "latency_ms": if i < 6 { 100 } else { 200 },
                    "note": if i == 3 { "urgent" } else { "steady" },
                    "pad": p,
                })
            })
            .collect();
        let input = serde_json::to_vec(&serde_json::json!({"items":rows})).unwrap();
        let query = PruningQuery::new("urgent").unwrap();
        for remove in [false, true] {
            // With one slot, an explicit query still outranks the detected boundary.
            for (mut ranking, expected) in [(None, "06"), (Some(QueryRanking::new(&query)), "03")] {
                let PruneAttempt::Selected(outcome, false) = prune_with_counts(
                    PruneInput::Raw(&input),
                    &opts(0.1),
                    (0, None),
                    remove,
                    ranking.as_mut(),
                    None,
                    PruneCounter::Unbounded(&ByteHeuristicEstimator),
                )
                .unwrap() else {
                    panic!("expected a pruning proposal with remove={remove}");
                };
                let output = outcome.json["items"].as_array().unwrap();
                let retained: Vec<_> = output.iter().filter_map(|row| row["id"].as_str()).collect();
                assert_eq!(retained, [expected], "remove={remove}");
            }
        }
    }

    #[test]
    fn diversity_walk_preserves_priority_and_ties_as_groups_drain() {
        let candidates = [("b", 1.), ("a", 1.), ("b", 1.), ("b", 2.), ("c", 2.)]
            .into_iter()
            .enumerate()
            .map(|(item_idx, (key, query_score))| Candidate {
                array_idx: 0,
                item_idx,
                bytes: vec![],
                hash: None,
                marker_bytes: vec![],
                rank: RankKey {
                    query_score,
                    change_point: false,
                    outlier_score: 0.,
                    edge_bonus: false,
                },
                fingerprint: key.into(),
            })
            .collect::<Vec<_>>();
        assert!(diversity_walk_order(&candidates, &[]).is_empty());
        assert_eq!(diversity_walk_order(&candidates, &[0, 2, 3]), [3, 0, 2]);
        assert_eq!(
            diversity_walk_order(&candidates, &[0, 1, 2, 3, 4]),
            [3, 4, 1, 0, 2]
        );
    }

    #[test]
    fn diversity_walk_spreads_across_fingerprint_groups_before_draining_one() {
        // Two structurally distinct groups (different key sets => different fingerprints), all
        // otherwise tied on rank. A pure "sort by rank, take top N" would happily drain one
        // group entirely before touching the other; round-robin must not.
        let p = padding();
        let mut items = Vec::new();
        for i in 0..6 {
            items.push(serde_json::json!({"kind_a": i, "pad": p}));
        }
        for i in 0..6 {
            items.push(serde_json::json!({"kind_b": i, "pad": p}));
        }
        let input = serde_json::json!({"items": items});
        let bytes = serde_json::to_vec(&input).unwrap();
        let outcome = prune(&bytes, &opts(0.4), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        let arr = outcome.json["items"].as_array().unwrap();
        let kind_a_kept = arr[0..6]
            .iter()
            .filter(|v| v.get("kind_a").is_some())
            .count();
        let kind_b_kept = arr[6..12]
            .iter()
            .filter(|v| v.get("kind_b").is_some())
            .count();
        assert!(
            kind_a_kept > 0,
            "round-robin should keep at least one kind_a item"
        );
        assert!(
            kind_b_kept > 0,
            "round-robin should keep at least one kind_b item"
        );
    }

    #[test]
    fn pruned_output_is_always_valid_json() {
        let p = padding();
        let input = serde_json::json!({"items": (0..10).map(|i| serde_json::json!({"n": i, "pad": p})).collect::<Vec<_>>()});
        let bytes = serde_json::to_vec(&input).unwrap();
        let outcome = prune(&bytes, &opts(0.5), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        let round_trip = serde_json::to_vec(&outcome.json).unwrap();
        assert!(serde_json::from_slice::<Value>(&round_trip).is_ok());
    }

    #[test]
    fn dropped_item_hashes_match_their_own_bytes() {
        let p = padding();
        let input = serde_json::json!({"items": (0..8).map(|i| serde_json::json!({"n": i, "pad": p})).collect::<Vec<_>>()});
        let bytes = serde_json::to_vec(&input).unwrap();
        let outcome = prune(&bytes, &opts(0.1), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        for d in &outcome.dropped {
            assert_eq!(hex_sha256(&d.bytes), d.hash);
        }
    }

    #[test]
    fn nested_arrays_are_found_but_not_recursed_into_when_the_parent_is_eligible() {
        // The outer "groups" array is eligible; its items' inner "users" arrays are deliberately
        // NOT separately recursed into (design's documented Phase 1 scope cut).
        let input = serde_json::json!({
            "groups": [
                {"users": [1,2,3]},
                {"users": [4,5,6]},
            ]
        });
        let bytes = serde_json::to_vec(&input).unwrap();
        let mut arrays = Vec::new();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        collect_eligible_arrays(
            &value,
            String::new(),
            String::new(),
            &mut arrays,
            MIN_ARRAY_LEN,
            &mut || false,
        )
        .unwrap();
        assert_eq!(
            arrays.len(),
            1,
            "only the outer array is eligible, not the nested ones"
        );
        assert_eq!(arrays[0].path, "groups");
    }

    #[test]
    fn revert_markers_restores_only_the_named_hash_and_leaves_everything_else_alone() {
        let p = padding();
        let input = serde_json::json!({"items": (0..10).map(|i| serde_json::json!({"n": i, "pad": p})).collect::<Vec<_>>()});
        let bytes = serde_json::to_vec(&input).unwrap();
        let outcome = prune(&bytes, &opts(0.1), &ByteHeuristicEstimator)
            .unwrap()
            .unwrap();
        assert!(!outcome.dropped.is_empty());

        let mut restore = std::collections::HashMap::new();
        let first = &outcome.dropped[0];
        let original: Value = serde_json::from_slice(&first.bytes).unwrap();
        restore.insert(first.pointer.clone(), original.clone());

        let reverted = revert_markers(&outcome.json, &restore);
        let s = serde_json::to_string(&reverted).unwrap();
        // The reverted item's marker is gone, but any remaining dropped items' markers survive.
        let remaining_markers = outcome.dropped.len() - 1;
        assert_eq!(s.matches("$tf_ref").count(), remaining_markers);
        let arr = reverted["items"].as_array().unwrap();
        assert!(arr.contains(&original));
    }

    #[test]
    fn revert_markers_does_not_replace_a_preexisting_matching_reference() {
        let item = serde_json::json!({"n": 1, "pad": padding()});
        let item_bytes = serde_json::to_vec(&item).unwrap();
        let hash = hex_sha256(&item_bytes);
        let existing = marker_json(&hash, "default");
        let input = serde_json::json!({"existing": existing, "items": vec![item; 10]});
        let outcome = prune(
            &serde_json::to_vec(&input).unwrap(),
            &opts(0.1),
            &ByteHeuristicEstimator,
        )
        .unwrap()
        .unwrap();
        let first = &outcome.dropped[0];
        let mut restore = std::collections::HashMap::new();
        restore.insert(
            first.pointer.clone(),
            serde_json::from_slice(&first.bytes).unwrap(),
        );

        let reverted = revert_markers(&outcome.json, &restore);
        assert_eq!(reverted["existing"], input["existing"]);
    }

    #[test]
    fn preserve_path_naming_something_inside_an_eligible_array_protects_that_array() {
        // Round-4 external review: `collect_eligible_arrays` never recurses into an array once
        // it's deemed eligible, so a preserve path naming something INSIDE that array (e.g.
        // "groups.users" when "groups" itself is eligible) could never match anything -- the
        // flag silently protected nothing, which is unacceptable for a caller relying on it as
        // a safety guarantee. It must now protect the nearest enclosing eligible array instead.
        let p = padding();
        let input = serde_json::json!({
            "groups": (0..6).map(|i| serde_json::json!({"users": [1,2,3], "a": i, "pad": p})).collect::<Vec<_>>()
        });
        let bytes = serde_json::to_vec(&input).unwrap();
        let mut o = opts(0.0); // maximum drop pressure
        o.preserve_paths = vec!["groups.users".to_string()];
        let outcome = prune(&bytes, &o, &ByteHeuristicEstimator).unwrap();
        assert!(
            outcome.is_none(),
            "\"groups.users\" must protect the whole \"groups\" array, leaving nothing to prune"
        );
    }

    #[test]
    fn preserve_path_protects_an_eligible_root_array_too() {
        // Round-5 external review: the nearest-eligible-ancestor rule above was implemented as
        // `p.starts_with("{array_path}.")`, which is unsatisfiable at the root (`array_path` is
        // "", and no path starts with a bare "."). A live repro confirmed a top-level array of
        // objects carrying a `users` field was pruned to 20 markers despite
        // `--lossy-preserve users`. An eligible root array is the ONLY eligible array in its
        // document, so any preserve path at all must protect it.
        let p = padding();
        let input = serde_json::json!(
            (0..6)
                .map(|i| serde_json::json!({"users": [1,2,3], "a": i, "pad": p}))
                .collect::<Vec<_>>()
        );
        let bytes = serde_json::to_vec(&input).unwrap();
        let mut o = opts(0.0); // maximum drop pressure
        o.preserve_paths = vec!["users".to_string()];
        assert!(
            prune(&bytes, &o, &ByteHeuristicEstimator)
                .unwrap()
                .is_none(),
            "a preserve path must protect the eligible ROOT array, leaving nothing to prune"
        );
        // Control: without the preserve path, the same document DOES prune -- otherwise the
        // assertion above would pass for the wrong reason (nothing prunable in the first place).
        assert!(
            prune(&bytes, &opts(0.0), &ByteHeuristicEstimator)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn an_unrelated_preserve_path_does_not_protect_a_named_sibling_array() {
        // The prefix rule must stay strict for non-root arrays: "other.thing" names nothing
        // inside "items", so "items" is still prunable. (At the root the rule is deliberately
        // total -- see the test above -- but that must not leak into named paths.)
        let p = padding();
        let input = serde_json::json!({"items": (0..6).map(|i| serde_json::json!({"a": i, "pad": p})).collect::<Vec<_>>()});
        let bytes = serde_json::to_vec(&input).unwrap();
        let mut o = opts(0.0);
        o.preserve_paths = vec!["other.thing".to_string(), "items_extra".to_string()];
        assert!(
            prune(&bytes, &o, &ByteHeuristicEstimator)
                .unwrap()
                .is_some(),
            "neither an unrelated path nor a non-dot prefix extension may protect \"items\""
        );
    }

    #[test]
    fn a_tier_three_acceptance_charges_the_exact_delta_not_the_independent_estimate() {
        // Round-5 external review: tier 3 paid for an exact joint re-tokenize and then threw the
        // result away, charging the cheaper independent tier-2 estimate to the running pool. This
        // asserts the invariant that made the exact call worth making: whatever the walk accepts,
        // the FINAL exact token count of the pruned document must not exceed the input's -- i.e.
        // the accounting the walk ran on has to track reality, not drift above it.
        let p = padding();
        let items: Vec<Value> = (0..40)
            .map(|i| serde_json::json!({"n": i, "pad": p, "note": format!("row {i}")}))
            .collect();
        let input = serde_json::json!({"items": items});
        let bytes = serde_json::to_vec(&input).unwrap();
        let est = ByteHeuristicEstimator;
        for ratio in [0.0, 0.2, 0.5, 0.9] {
            let Some(outcome) = prune(&bytes, &opts(ratio), &est).unwrap() else {
                continue;
            };
            let out_bytes = serde_json::to_vec(&outcome.json).unwrap();
            assert!(
                est.count_bytes(&out_bytes) <= est.count_bytes(&bytes),
                "ratio {ratio}: pruned output ({}) costs more than the input ({})",
                est.count_bytes(&out_bytes),
                est.count_bytes(&bytes)
            );
        }
    }

    #[test]
    fn sibling_eligible_arrays_at_different_paths_are_both_found() {
        let input = serde_json::json!({
            "a": [1,2,3],
            "b": {"c": [4,5,6]},
        });
        let bytes = serde_json::to_vec(&input).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        let mut arrays = Vec::new();
        collect_eligible_arrays(
            &value,
            String::new(),
            String::new(),
            &mut arrays,
            MIN_ARRAY_LEN,
            &mut || false,
        )
        .unwrap();
        let mut paths: Vec<&str> = arrays.iter().map(|a| a.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, vec!["a", "b.c"]);
        for array in arrays {
            let original = value.pointer(&array.pointer).unwrap().as_array().unwrap();
            assert!(
                std::ptr::eq(array.items.as_ptr(), original.as_ptr()),
                "selection must borrow the input rows at {}",
                array.pointer
            );
        }
    }
}
