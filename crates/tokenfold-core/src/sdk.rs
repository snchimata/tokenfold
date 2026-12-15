//! Internal native wire contract for 0.7 bindings. The Fit API remains independent.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::report::{
    BudgetReport, BypassReport, CompressionReport, EstimatorInfo, RetrievalReport, SupportMode,
    UnitReport, Warning,
};
use crate::retrieval_store::{DEFAULT_TTL_SECONDS, RetrievalStore};
use crate::router::ContentKind;
use crate::token_estimator::TokenEstimator;
use crate::transforms::json_prune;
use crate::{
    CompressionInput, CompressionOutput, CompressionPolicy, Fidelity, InputFormat, PruningPolicy,
    Representation,
};

mod client;
mod handoff;
mod ledger;
mod restore;
mod simulation;
mod stepped;
mod wrapper;
pub use client::{SdkCancellation, SdkClient};
#[doc(hidden)]
pub use restore::MAX_RESTORE_BYTES;
#[doc(hidden)]
pub use restore::{
    ProviderRestore, ProviderRestoreError, RestoreProtocol, restore_json_with_provider,
};
pub use restore::{RestoreClient, restore_json};
pub use stepped::PrepareSession;

type ClientStore = (String, Arc<RetrievalStore>);

fn resolve_store(config: Option<restore::StoreOptions>) -> Result<Option<ClientStore>, ErrorData> {
    config
        .map(restore::StoreOptions::resolve)
        .transpose()
        .map_err(ErrorData::new)
        .map(|store| store.map(|(namespace, store)| (namespace, Arc::new(store))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareCall {
    input: PrepareInput,
    #[serde(default)]
    options: PrepareOptions,
    store: Option<restore::StoreOptions>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PrepareInput {
    Text { text: String },
    Json { value: serde_json::Value },
}

#[derive(Clone, Copy, Default)]
enum Format {
    #[default]
    Auto,
    Text,
    Kind(ContentKind),
}

impl Format {
    fn parse(label: &str) -> Option<Self> {
        match label {
            "auto" => Some(Self::Auto),
            "text" => Some(Self::Text),
            _ => ContentKind::from_label(label).map(Self::Kind),
        }
    }

    fn is_json(self) -> bool {
        matches!(
            self,
            Self::Kind(ContentKind::Json | ContentKind::JsonMessages)
        )
    }
}

impl<'de> Deserialize<'de> for Format {
    fn deserialize<D: serde::Deserializer<'de>>(value: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(value)?)
            .ok_or_else(|| serde::de::Error::custom("unknown SDK format"))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PreparePolicy {
    deadline_ms: Option<u64>,
    keep_ratio: Option<f64>,
    #[serde(deserialize_with = "present")]
    reserve_output_tokens: Option<usize>,
    #[serde(deserialize_with = "present")]
    compress_user_messages: Option<bool>,
    #[serde(deserialize_with = "present")]
    compress_system: Option<bool>,
    #[serde(deserialize_with = "present")]
    frozen_prefix_messages: Option<usize>,
    exclude_tools: BTreeSet<String>,
    protection_rules: BTreeSet<crate::config::ProtectionRule>,
    #[serde(deserialize_with = "present")]
    allowed_unit_paths: Option<BTreeSet<String>>,
    #[serde(deserialize_with = "present")]
    protect_reads: Option<bool>,
    #[serde(deserialize_with = "present")]
    read_lifecycle: Option<bool>,
    #[serde(deserialize_with = "present")]
    protect_recent_turns: Option<usize>,
    tools: BTreeMap<String, crate::budget::ToolPruningLimits>,
    min_unit_tokens: usize,
    min_lossy_tokens: usize,
    min_items: usize,
    shell_lossy_min_chars: usize,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PrepareOptions {
    mode: SupportMode,
    #[serde(deserialize_with = "present")]
    format: Option<Format>,
    #[serde(deserialize_with = "present_query")]
    query: Option<Option<String>>,
    model: Option<String>,
    fidelity: Fidelity,
    allow_unrecoverable: bool,
    representation: Representation,
    target_tokens: Option<usize>,
    require_target: bool,
    compressors: Option<Vec<String>>,
    disable: Vec<String>,
    preserve_patterns: Vec<String>,
    policy: PreparePolicy,
}

fn present_query<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(value).map(Some)
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Code {
    BadOption,
    NotJson,
    NeedsStore,
    NeedsLedger,
    LedgerUnavailable,
    StoreUnavailable,
    StoreFull,
    EnvOff,
    NamespaceDenied,
    TooLarge,
    Expired,
    NotFound,
    SecretDetected,
    Unmet,
    Unknown,
    Busy,
    Closed,
    Cancelled,
    // Preserve SDK wire compatibility while letting the CLI identify a safety failure.
    #[serde(rename = "internal")]
    Safety,
    Internal,
}

#[derive(Serialize)]
struct ErrorData {
    code: Code,
    class: &'static str,
    message: &'static str,
    retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<Box<CompressionReport>>,
}

impl ErrorData {
    fn new(code: Code) -> Self {
        let (class, message) = match code {
            Code::BadOption => ("input_error", "invalid or unsupported SDK option"),
            Code::NotJson => ("input_error", "input is not supported JSON"),
            Code::NeedsStore => ("unavailable_error", "this operation needs a store"),
            Code::NeedsLedger => (
                "unavailable_error",
                "a time window requires an enabled SDK ledger",
            ),
            Code::LedgerUnavailable => (
                "unavailable_error",
                "SDK ledger must be a valid local ledger no larger than 16 MiB",
            ),
            Code::StoreUnavailable => (
                "unavailable_error",
                "the local handoff store is unavailable",
            ),
            Code::StoreFull => (
                "refused_error",
                "the handoff namespace has reached its entry cap",
            ),
            Code::EnvOff => (
                "unavailable_error",
                "the SDK off switch disables local handoff",
            ),
            Code::NamespaceDenied => ("refused_error", "retrieval namespace is not authorized"),
            Code::TooLarge => ("refused_error", "restored output exceeds the byte limit"),
            Code::Expired => ("missing_error", "the stored original expired"),
            Code::NotFound => ("missing_error", "the stored original was not found"),
            Code::SecretDetected => (
                "refused_error",
                "secret-bearing input is not eligible for stepped optimization",
            ),
            Code::Unmet => ("budget_error", "required token target was not met"),
            Code::Unknown => (
                "budget_error",
                "required token target could not be verified",
            ),
            Code::Busy => (
                "unavailable_error",
                "a safe baseline could not be verified before the deadline",
            ),
            Code::Closed => ("unavailable_error", "SDK client is closed"),
            Code::Cancelled => ("tokenfold_error", "native preparation was cancelled"),
            Code::Internal | Code::Safety => ("tokenfold_error", "native SDK operation failed"),
        };
        Self {
            code,
            class,
            message,
            retryable: matches!(code, Code::Busy),
            receipt: None,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Budget {
    Met,
    Unmet,
    Unknown,
}

#[derive(Serialize)]
struct Decision {
    output: String,
    kind: String,
    mode: SupportMode,
    fidelity: Fidelity,
    changed: bool,
    reason: Option<String>,
    tokens_before: Option<u64>,
    tokens_after: Option<u64>,
    saved: Option<u64>,
    would_save: Option<u64>,
    exact: bool,
    budget_status: Option<Budget>,
    receipt: CompressionReport,
    #[serde(skip)]
    unit_skips: BTreeSet<String>,
    #[serde(skip)]
    input_rate_nanos: Option<u64>,
}

/// One-shot preparation and dry runs with the built-in counter.
pub fn prepare_json(wire: &str) -> serde_json::Result<String> {
    let start = Instant::now();
    serialize_reply(
        serde_json::from_str(wire)
            .map_err(|_| ErrorData::new(Code::BadOption))
            .and_then(|call| prepare(call, false, None, start))
            .and_then(finish),
    )
}

fn serialize_reply(result: Result<impl Serialize, ErrorData>) -> serde_json::Result<String> {
    #[derive(Serialize)]
    struct Refusal {
        error: ErrorData,
    }
    match result {
        Ok(decision) => serde_json::to_string(&decision),
        Err(error) => serde_json::to_string(&Refusal { error }),
    }
}

#[doc(hidden)]
pub fn sdk_off() -> bool {
    std::env::var_os("TOKENFOLD_SDK_OFF").is_some_and(|value| value == "1")
}

fn effective_mode(requested: SupportMode) -> (SupportMode, bool) {
    let off = sdk_off();
    (
        if off {
            SupportMode::Passthrough
        } else {
            requested
        },
        off,
    )
}

fn prepare_policy(
    options: &PrepareOptions,
    mode: SupportMode,
    store: Option<&ClientStore>,
) -> Result<CompressionPolicy, ErrorData> {
    let bad_option = |_| ErrorData::new(Code::BadOption);
    let query = options
        .query
        .as_ref()
        .and_then(|query| query.as_deref())
        .map(|query| {
            crate::relevance::PruningQuery::new(query)
                .ok_or_else(|| ErrorData::new(Code::BadOption))
        })
        .transpose()?;
    if options.fidelity == Fidelity::Reversible && store.is_none() {
        return Err(ErrorData::new(Code::NeedsStore));
    }
    let settings = &options.policy;
    let frozen_prefix_messages = settings.frozen_prefix_messages.unwrap_or_default();
    let reserve_output_tokens = settings.reserve_output_tokens.unwrap_or_default();
    let thresholds = crate::budget::SizeThresholds {
        min_unit_tokens: settings.min_unit_tokens,
        min_lossy_tokens: settings.min_lossy_tokens,
        min_items: settings.min_items,
        shell_lossy_min_chars: settings.shell_lossy_min_chars,
    };
    if [
        frozen_prefix_messages,
        settings.protect_recent_turns.unwrap_or_default(),
        reserve_output_tokens,
        thresholds.min_unit_tokens,
        thresholds.min_lossy_tokens,
        thresholds.min_items,
        thresholds.shell_lossy_min_chars,
    ]
    .into_iter()
    .any(|value| value as u64 > crate::fit::MAX_SAFE_INTEGER)
    {
        return Err(ErrorData::new(Code::BadOption));
    }
    let mut builder = CompressionPolicy::builder()
        .fidelity(options.fidelity)
        .allow_unrecoverable(options.allow_unrecoverable)
        .representation(options.representation)
        .role_policy(crate::budget::RolePolicy {
            compress_user_messages: settings.compress_user_messages.unwrap_or_default(),
            compress_system: settings.compress_system.unwrap_or_default(),
            frozen_prefix_messages,
        })
        .excluded_tools(settings.exclude_tools.clone())
        .protection_rules(settings.protection_rules.clone())
        .protect_reads(settings.protect_reads.unwrap_or(true))
        .read_lifecycle(settings.read_lifecycle.unwrap_or(false))
        .protect_recent_turns(settings.protect_recent_turns.unwrap_or_default())
        .tool_pruning(settings.tools.clone())
        .thresholds(thresholds)
        .reserve_output_tokens(reserve_output_tokens)
        .require_target(options.require_target)
        .preview(mode == SupportMode::Observe);
    if let Some(target) = options.target_tokens {
        if target as u64 > crate::fit::MAX_SAFE_INTEGER {
            return Err(ErrorData::new(Code::BadOption));
        }
        builder = builder.target_tokens(target);
    }
    if let Some(deadline) = options.policy.deadline_ms {
        builder = builder.deadline_ms(deadline);
    }
    if let Some((namespace, store)) = store {
        builder = builder
            .retrieval_namespace(namespace)
            .retrieval_store_handle(Arc::clone(store));
    }
    let named_limits = settings
        .tools
        .values()
        .any(|rule| rule.max_items.is_some() || rule.keep_ratio.is_some());
    let explicit_structured_selection = options.fidelity == Fidelity::Reversible
        && options.compressors.as_ref().is_some_and(|ids| {
            ids.iter().any(|id| {
                matches!(
                    id.as_str(),
                    crate::transforms::log_select::TRANSFORM_ID
                        | "html_extract"
                        | crate::transforms::config::TRANSFORM_ID
                        | crate::transforms::table::TRANSFORM_ID
                        | crate::transforms::diff::SELECT_ID
                        | crate::transforms::terminal::ID
                        | crate::transforms::mixed::ID
                        | crate::transforms::json_numeric_summary::ID
                )
            })
        });
    if options.fidelity != Fidelity::Lossless
        && (options.target_tokens.is_some()
            || reserve_output_tokens != 0
            || options.policy.keep_ratio.is_some()
            || named_limits
            || explicit_structured_selection
            || query.is_some())
    {
        builder = builder.pruning(PruningPolicy {
            keep_ratio: options
                .policy
                .keep_ratio
                .or_else(|| {
                    ((query.is_some() || explicit_structured_selection)
                        && options.target_tokens.is_none())
                    .then_some(0.3)
                })
                .or_else(|| {
                    (reserve_output_tokens != 0 && options.target_tokens.is_none()).then_some(0.5)
                })
                .or_else(|| (named_limits && options.target_tokens.is_none()).then_some(1.0)),
            retrieval_namespace: None,
            preserve_paths: Vec::new(),
            retrieval_store: None,
        });
    }
    if let Some(allowed) = &options.compressors {
        builder = builder.restrict_compressors(allowed).map_err(bad_option)?;
        for id in allowed.iter().filter(|id| {
            matches!(
                id.as_str(),
                crate::transforms::terminal::ID
                    | "html_extract"
                    | crate::transforms::config::TRANSFORM_ID
                    | crate::transforms::table::TRANSFORM_ID
                    | crate::transforms::mixed::ID
                    | crate::transforms::json_fold::FIXED_ID
                    | crate::transforms::scalar_array::ID
                    | crate::transforms::json_numeric_summary::ID
                    | crate::modes::CROSS_TURN_DEDUP_ID
            ) || (id.as_str() != crate::transforms::search::TRANSFORM_ID
                && crate::modes::is_native_fold_id(id))
        }) {
            builder = builder.enable(id);
        }
    }
    if matches!(options.format, Some(Format::Kind(ContentKind::Search))) {
        builder = builder.enable(crate::transforms::search::TRANSFORM_ID);
    }
    for id in &options.disable {
        builder = builder.disable(id.as_str());
    }
    builder = builder
        .preserve_patterns(&options.preserve_patterns)
        .map_err(bad_option)?;
    let mut policy = builder.build().map_err(bad_option)?;
    policy
        .sdk_allowed_unit_paths
        .clone_from(&settings.allowed_unit_paths);
    if let Some(name) = options.model.as_deref() {
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(ErrorData::new(Code::BadOption));
        }
        let model = crate::models::named_profile(name)
            .map_err(bad_option)?
            .ok_or_else(|| ErrorData::new(Code::BadOption))?;
        policy.sdk_model = Some(model);
        policy.sdk_input_rate_nanos = crate::models::configured_registry()
            .map_err(bad_option)?
            .input_rate_nanos(name, model.provider);
    }
    policy.pruning_query = query;
    Ok(policy)
}

struct Draft {
    text: String,
    candidate: Option<String>,
    projected_after: Option<usize>,
    waste: Option<crate::report::SimulationWaste>,
    blocks: Option<crate::report::SimulationBlocks>,
    simulation_prefix: Option<crate::report::PrefixDiagnostics>,
    kind: String,
    format: InputFormat,
    mode: SupportMode,
    policy: CompressionPolicy,
    report: CompressionReport,
    unit_skips: BTreeSet<String>,
    publication: Option<Publication>,
}

struct Publication {
    originals: Vec<json_prune::DroppedItem>,
    store: Arc<RetrievalStore>,
    start: Instant,
}

impl Publication {
    fn publish(
        self,
        policy: &CompressionPolicy,
        report: &mut CompressionReport,
        cancellation: Option<&SdkCancellation>,
        finalize: Option<&mut dyn FnMut() -> Result<(), &'static str>>,
    ) -> Result<(), &'static str> {
        let expired = || {
            cancellation.is_some_and(SdkCancellation::cancelled)
                || policy
                    .deadline_ms
                    .is_some_and(|ms| self.start.elapsed() >= Duration::from_millis(ms))
        };
        let ttl = policy.retrieval_ttl_seconds.unwrap_or(DEFAULT_TTL_SECONDS);
        let entries: Vec<_> = self
            .originals
            .iter()
            .map(|item| {
                (
                    item.bytes.as_slice(),
                    policy.retrieval_namespace.as_str(),
                    Some(ttl),
                )
            })
            .collect();
        let quota = policy.retrieval_max_store_bytes();
        let strategy = |index: usize| Some(self.originals[index].producer.strategy());
        let mut late_result = Ok(());
        let stored = if let Some(finalize) = finalize {
            self.store
                .store_batch_with_finalizer_until(&entries, quota, strategy, expired, || {
                    late_result = finalize();
                    late_result.is_ok()
                })
        } else {
            self.store
                .store_batch_with_commit_until(&entries, quota, strategy, expired, || {
                    cancellation.is_none_or(SdkCancellation::commit)
                })
        };
        match stored {
            Ok(Some(_)) => {
                report.retrieval = Some(RetrievalReport {
                    store_namespace: policy.retrieval_namespace.clone(),
                    hash_algorithm: "sha256".into(),
                    marker_count: entries.len(),
                    ttl_seconds: Some(ttl),
                    persisted_original_bytes: entries.iter().map(|(bytes, _, _)| bytes.len()).sum(),
                    skipped_original_bytes: 0,
                });
                if let Some(pruning) = &mut report.pruning {
                    pruning.evidence_refs = self
                        .originals
                        .iter()
                        .filter(|item| item.producer == json_prune::EvidenceProducer::JsonPrune)
                        .count();
                }
                Ok(())
            }
            Ok(None) => late_result.and(Err("deadline")),
            Err(_) => Err("store_unavailable"),
        }
    }
}

/// Publish a verified local provider proposal using the surface's authorized store.
#[doc(hidden)]
pub fn publish_provider_originals(
    originals: Vec<json_prune::DroppedItem>,
    policy: &CompressionPolicy,
    report: &mut CompressionReport,
    start: Instant,
    finalize: Option<&mut dyn FnMut() -> Result<(), &'static str>>,
) -> Result<(), &'static str> {
    if policy.is_preview() {
        return Err("preview");
    }
    let store = policy
        .open_retrieval_store()
        .map_err(|_| "store_unavailable")?;
    Publication {
        originals,
        store,
        start,
    }
    .publish(policy, report, None, finalize)
}

fn prepare(
    call: PrepareCall,
    stepped: bool,
    client: Option<&SdkClient>,
    start: Instant,
) -> Result<Draft, ErrorData> {
    prepare_with_diagnostics(call, stepped, client, start, false)
}

fn prepare_with_diagnostics(
    call: PrepareCall,
    stepped: bool,
    client: Option<&SdkClient>,
    start: Instant,
    simulation: bool,
) -> Result<Draft, ErrorData> {
    let PrepareCall {
        input,
        options,
        store,
    } = call;
    if options.policy.compress_system.is_some()
        || options.policy.compress_user_messages.is_some()
        || options.policy.frozen_prefix_messages.is_some()
        || options.policy.read_lifecycle.is_some()
        || options.policy.protect_recent_turns.is_some()
        || options.policy.reserve_output_tokens.is_some()
    {
        return Err(ErrorData::new(Code::BadOption));
    }
    let (mode, off) = effective_mode(options.mode);
    let store = match client {
        Some(client) => client.store.clone(),
        None => resolve_store(store)?,
    };
    let mut policy = prepare_policy(&options, mode, store.as_ref())?;
    let (text, typed) = match input {
        PrepareInput::Text { text } => (text, false),
        PrepareInput::Json { value } => {
            let value = crate::fit::canonical_json_snapshot(value)
                .map_err(|_| ErrorData::new(Code::NotJson))?;
            (
                serde_json::to_string(&value).map_err(|_| ErrorData::new(Code::NotJson))?,
                true,
            )
        }
    };
    let hint = options.format.unwrap_or_default();
    if typed && matches!(hint, Format::Kind(_)) && !hint.is_json() {
        return Err(ErrorData::new(Code::BadOption));
    }
    let expired = || {
        policy
            .deadline_ms
            .is_some_and(|ms| start.elapsed() >= Duration::from_millis(ms))
    };
    let raw_number_skip = if !typed
        && mode != SupportMode::Passthrough
        && (hint.is_json()
            || (matches!(hint, Format::Auto)
                && matches!(
                    text.as_bytes().trim_ascii_start().first(),
                    Some(b'{' | b'[')
                ))) {
        match crate::transforms::json::has_out_of_range_integer(text.as_bytes(), expired) {
            Some(true) => Some("unsafe_number"),
            Some(false) => None,
            None => Some("deadline"),
        }
    } else {
        None
    };
    let (kind, format) = match hint {
        Format::Text => ("text".into(), InputFormat::PlainText),
        Format::Kind(kind) => (
            kind.to_string(),
            match kind {
                // A label cannot opt into provider protocol or role transforms.
                ContentKind::Json | ContentKind::JsonMessages => InputFormat::Json,
                ContentKind::BuildLog => InputFormat::CommandOutput,
                ContentKind::Diff => InputFormat::GitDiff,
                _ => InputFormat::PlainText,
            },
        ),
        Format::Auto if typed => ("json".into(), InputFormat::Json),
        Format::Auto if raw_number_skip == Some("unsafe_number") => {
            ("json".into(), InputFormat::Json)
        }
        Format::Auto => match crate::router::detect(text.as_bytes()) {
            ContentKind::Json | ContentKind::JsonMessages => ("json".into(), InputFormat::Json),
            ContentKind::Diff
                if policy.diff_selection_enabled()
                    && !(policy.mixed_sections_enabled()
                        && crate::router::has_mixed_sections_checked(&text, expired)
                            == Some(true)) =>
            {
                ("diff".into(), InputFormat::GitDiff)
            }
            kind => (kind.to_string(), InputFormat::PlainText),
        },
    };
    if format != InputFormat::Json
        && match hint {
            Format::Auto | Format::Text | Format::Kind(ContentKind::Prose) => false,
            Format::Kind(
                kind @ (ContentKind::Search
                | ContentKind::BuildLog
                | ContentKind::Table
                | ContentKind::Config),
            ) => crate::router::detect(text.as_bytes()) != kind,
            _ => true,
        }
    {
        policy.pruning_query = None;
    }
    let reversible_skip =
        if mode != SupportMode::Passthrough && options.fidelity == Fidelity::Reversible {
            if text.len() > restore::MAX_RESTORE_BYTES {
                Some("restore_limit")
            } else if crate::transforms::redaction::contains_secret(text.as_bytes()) {
                Some("secret_detected")
            } else {
                None
            }
        } else {
            None
        };
    let number_requires_redaction = raw_number_skip.is_some()
        && options.fidelity != Fidelity::Reversible
        && crate::transforms::redaction::contains_secret(text.as_bytes());
    let skip = reversible_skip
        .or(raw_number_skip.filter(|_| !number_requires_redaction))
        .or_else(|| {
            if mode == SupportMode::Passthrough {
                return None;
            }
            let reason = policy.original_rewrite_guard(text.as_bytes(), expired)?;
            // Non-reversible SDK preparation still owns its existing mandatory redaction.
            if options.fidelity != Fidelity::Reversible
                && crate::transforms::redaction::contains_secret(text.as_bytes())
            {
                return None;
            }
            Some(if expired() { "deadline" } else { reason })
        });
    if let Some(ms) = policy.deadline_ms.filter(|&ms| ms > 0) {
        // An interrupted positive-budget scan cannot authorize returning the
        // original, regardless of whether the tokenizer is already warm.
        if skip == Some("deadline") {
            verify_unpriced_data(&text, format, &policy, expired)?;
        }
        let limit = Duration::from_millis(ms);
        let ready = crate::token_estimator::prepare_sdk_data_estimator(
            policy.sdk_model,
            limit.saturating_sub(start.elapsed()),
        );
        if ready != Some(true) {
            let reason = if mode == SupportMode::Passthrough {
                if off { "env_off" } else { "passthrough" }
            } else {
                skip.unwrap_or(if ready.is_none() {
                    "deadline"
                } else {
                    "count_unavailable"
                })
            };
            if mode != SupportMode::Passthrough && skip.is_none() {
                verify_unpriced_data(&text, format, &policy, || start.elapsed() >= limit)?;
            }
            let mut report = baseline_receipt(
                format,
                &policy,
                0,
                EstimatorInfo {
                    backend: "unavailable".into(),
                    model: None,
                    is_exact: false,
                },
                mode,
                Some(reason),
                None,
            );
            mark_native_count_unavailable(&mut report, &policy);
            return Ok(Draft {
                candidate: None,
                projected_after: None,
                waste: None,
                blocks: None,
                simulation_prefix: None,
                text,
                kind,
                format,
                mode,
                policy,
                report,
                unit_skips: BTreeSet::new(),
                publication: None,
            });
        }
    }
    let mut originals = Vec::new();
    let mut projected_after = None;
    let mut waste = None;
    let (rendered, report) = if mode == SupportMode::Passthrough || skip.is_some() {
        let estimator = crate::token_estimator::for_model(policy.sdk_model);
        let bytes = text.as_bytes();
        let mut info = estimator.info();
        if policy.sdk_model.is_none()
            && format == InputFormat::Json
            && crate::token_estimator::may_need_json_estimator_metadata(bytes)
            && let Ok(json) = serde_json::from_slice(bytes)
        {
            info = crate::token_estimator::for_json_request(info, format, &json);
        }
        let reason = skip.unwrap_or(if off { "env_off" } else { "passthrough" });
        let tokens = estimator.count_bytes(bytes);
        projected_after = (mode == SupportMode::Observe && reason != "deadline").then_some(tokens);
        if simulation && projected_after.is_some() && info.is_exact {
            waste = Some(Default::default());
        }
        (
            None,
            baseline_receipt(format, &policy, tokens, info, mode, Some(reason), None),
        )
    } else {
        // With a host counter the native target cannot decide to skip a viable transform.
        let working_policy = stepped.then(|| untargeted(&policy));
        let input = CompressionInput {
            format,
            bytes: text.as_bytes().to_vec(),
        };
        let working = working_policy.as_ref().unwrap_or(&policy);
        let output = if number_requires_redaction && raw_number_skip == Some("unsafe_number") {
            // A syntactic overflow is safe to keep, but mandatory masking still requires
            // the strict shape proof. Never release unscreened bytes if that proof fails.
            crate::router::validate_json_checked(text.as_bytes(), expired)
                .map_err(|_| ErrorData::new(Code::NotJson))?
                .ok_or_else(|| ErrorData::new(Code::Busy))?;
            crate::pipeline::compress_sdk_unsafe_number(input, working)
        } else if working.pruning_enabled()
            || working.text_selection_enabled()
            || working.record_selection_enabled()
            || working.search_selection_enabled()
            || working.log_selection_enabled()
            || working.structured_text_enabled()
            || working.terminal_elision_enabled()
            || working.mixed_selection_enabled()
            || working.diff_selection_enabled()
            || working.large_string_offload_enabled()
            || working.numeric_summary_enabled()
        {
            crate::pipeline::plan_sdk_pruning(input, working, start, None, &mut originals)
        } else {
            crate::pipeline::compress_since(input, working, start)
        }
        .map_err(|error| {
            ErrorData::new(match error {
                crate::TokenFoldError::InvalidInput(_) if format == InputFormat::Json => {
                    Code::NotJson
                }
                crate::TokenFoldError::SafetyViolation(_)
                | crate::TokenFoldError::RedactionFailed(_) => Code::Safety,
                _ => Code::Internal,
            })
        })?;
        let mut report = output.report;
        if mode == SupportMode::Observe {
            let reason = report
                .bypass
                .as_ref()
                .map_or("observed", |bypass| bypass.reason.as_str());
            let projected = (reason != "deadline").then_some(report.saved_tokens);
            projected_after = projected.map(|_| report.compressed_tokens);
            if simulation && projected.is_some() && report.estimator.is_exact {
                waste = Some(simulation::stage_waste(&report));
            }
            let candidate = if stepped && projected.is_some() && output.bytes != text.as_bytes() {
                Some(String::from_utf8(output.bytes).map_err(|_| ErrorData::new(Code::Internal))?)
            } else {
                None
            };
            let protected_rows = report.protected_rows_preserved();
            let mut baseline = baseline_receipt(
                format,
                &policy,
                report.original_tokens,
                report.estimator,
                mode,
                Some(reason),
                projected,
            );
            if protected_rows {
                baseline.warnings.push(Warning::row_preservation());
            }
            (candidate, baseline)
        } else {
            if let Some(pruning) = &mut report.pruning {
                pruning.preview = false;
            }
            if stepped {
                report.feature_digest = Some(crate::features::snapshot(&policy).feature_digest);
            }
            let rendered =
                String::from_utf8(output.bytes).map_err(|_| ErrorData::new(Code::Internal))?;
            (Some(rendered), report)
        }
    };
    let publication = if mode == SupportMode::Optimize && !originals.is_empty() {
        store.map(|(_, store)| Publication {
            originals,
            store,
            start,
        })
    } else {
        None
    };
    Ok(Draft {
        candidate: rendered.filter(|value| value != &text),
        projected_after,
        waste,
        blocks: None,
        simulation_prefix: None,
        text,
        kind,
        format,
        mode,
        policy,
        report,
        unit_skips: BTreeSet::new(),
        publication,
    })
}

fn verify_unpriced_data(
    text: &str,
    format: InputFormat,
    policy: &CompressionPolicy,
    mut expired: impl FnMut() -> bool,
) -> Result<(), ErrorData> {
    let bytes = text.as_bytes();
    // A cold tokenizer worker may start after the optional deadline. Finish the
    // mandatory proof only for a tiny baseline; larger checks stay deadline-bound.
    const MAX_TINY_ADMISSION_BYTES: usize = 256;
    let mut expired = || bytes.len() > MAX_TINY_ADMISSION_BYTES && expired();
    let not_json = |_| ErrorData::new(Code::NotJson);
    let busy = || ErrorData::new(Code::Busy);
    if expired() {
        return Err(busy());
    }
    if format == InputFormat::Json {
        if policy.representation == Some(Representation::Folded) {
            let value = crate::transforms::json::parse_json_checked(bytes, &mut expired)
                .map_err(not_json)?
                .ok_or_else(busy)?;
            if crate::codec::contains_folded_frame_checked(&value, &mut expired).ok_or_else(busy)? {
                return Err(ErrorData::new(Code::NotJson));
            }
        } else {
            crate::router::validate_json_checked(bytes, expired)
                .map_err(not_json)?
                .ok_or_else(busy)?;
        }
    }
    if crate::transforms::redaction::contains_secret(bytes) {
        // Without a count we cannot verify that mandatory masking was non-growing.
        return Err(busy());
    }
    Ok(())
}

#[doc(hidden)]
pub fn untargeted(policy: &CompressionPolicy) -> CompressionPolicy {
    let mut working = policy.clone();
    working.target_tokens = None;
    working.require_target = false;
    if let Some(pruning) = &mut working.pruning
        && pruning.keep_ratio.is_none()
    {
        // A stepped proposal has no native target from which to derive a keep ratio.
        pruning.keep_ratio = Some(0.5);
        working.lossy_ratio = 0.5;
    }
    working
}

fn finish(draft: Draft) -> Result<Decision, ErrorData> {
    finish_until(draft, None)
}

fn finish_until(
    draft: Draft,
    cancellation: Option<&SdkCancellation>,
) -> Result<Decision, ErrorData> {
    if cancellation.is_some_and(SdkCancellation::cancelled) {
        return Err(ErrorData::new(Code::Cancelled));
    }
    let Draft {
        text,
        candidate,
        kind,
        format,
        mode,
        policy,
        mut report,
        unit_skips,
        publication,
        ..
    } = draft;
    let rendered = if mode == SupportMode::Optimize {
        candidate
    } else {
        None
    };
    let accounting = report.sdk_accounting.as_ref();
    let exact = accounting.map_or(report.estimator.is_exact, |counts| {
        counts.output.basis == crate::fit::CountBasis::Exact
    });
    let (tokens_before, tokens_after, saved, would_save) = accounting.map_or_else(
        || {
            (
                Some(report.original_tokens as u64),
                Some(report.compressed_tokens as u64),
                Some(report.saved_tokens as u64),
                report.would_save.map(|count| count as u64),
            )
        },
        |counts| {
            (
                counts.original.tokens,
                counts.output.tokens,
                counts
                    .original
                    .tokens
                    .zip(counts.output.tokens)
                    .map(|(before, after)| before.saturating_sub(after)),
                counts.would_save,
            )
        },
    );
    let meets_target = accounting.map_or_else(
        || report.meets_exact_target(),
        |counts| {
            exact
                && counts
                    .output
                    .tokens
                    .zip(policy.target_tokens)
                    .is_some_and(|(count, target)| count <= target as u64)
        },
    );
    let unresolved_reserve = policy.reserve_output_tokens != 0 && policy.target_tokens.is_none();
    let budget_status = (policy.target_tokens.is_some() || unresolved_reserve).then_some({
        if !exact || unresolved_reserve {
            Budget::Unknown
        } else if meets_target {
            Budget::Met
        } else {
            Budget::Unmet
        }
    });
    if policy.require_target && !meets_target {
        let mut error = ErrorData::new(if exact && !unresolved_reserve {
            Code::Unmet
        } else {
            Code::Unknown
        });
        if publication.is_some() {
            report.pruning = None;
            report.units.clear();
            report.reverted_units = None;
        }
        error.receipt = Some(Box::new(report));
        return Err(error);
    }
    if rendered.is_some()
        && let Some(publication) = publication
        && let Err(reason) = publication.publish(&policy, &mut report, cancellation, None)
    {
        if cancellation.is_some_and(SdkCancellation::cancelled) {
            return Err(ErrorData::new(Code::Cancelled));
        }
        let protected_rows = report.protected_rows_preserved();
        let mut fallback = baseline_receipt(
            format,
            &policy,
            report.original_tokens,
            report.estimator,
            mode,
            Some(reason),
            None,
        );
        if protected_rows {
            fallback.warnings.push(Warning::row_preservation());
        }
        fallback.warnings.extend(
            report
                .warnings
                .into_iter()
                .filter(Warning::is_invalid_tool_json),
        );
        // A refused write changes the outcome, not the policy or provider that was evaluated.
        fallback.feature_digest = report.feature_digest;
        fallback.passthrough = report.passthrough;
        fallback.sdk_accounting = report.sdk_accounting.map(|mut counts| {
            counts.output = counts.original;
            counts
        });
        if fallback.sdk_accounting.is_some() {
            fallback.budget = None;
        }
        return finish(Draft {
            text,
            candidate: None,
            projected_after: None,
            waste: None,
            blocks: None,
            simulation_prefix: None,
            kind,
            format,
            mode,
            policy,
            report: fallback,
            unit_skips,
            publication: None,
        });
    }
    let changed = rendered.as_ref().is_some_and(|output| output != &text);
    let reason = report
        .bypass
        .as_ref()
        .map(|bypass| bypass.reason.clone())
        .or_else(|| {
            (!changed).then(|| {
                if report.format == "json"
                    && crate::safety::validated_json_matches_minified(
                        text.as_bytes(),
                        text.as_bytes(),
                        || false,
                    )
                {
                    "already_compact"
                } else {
                    "unchanged"
                }
                .into()
            })
        });
    Ok(Decision {
        input_rate_nanos: policy.sdk_input_rate_nanos,
        output: rendered.unwrap_or(text),
        kind,
        mode,
        fidelity: policy
            .fidelity
            .expect("native SDK policy specifies fidelity"),
        changed,
        reason,
        tokens_before,
        tokens_after,
        saved,
        would_save,
        exact,
        budget_status,
        receipt: report,
        unit_skips,
    })
}

/// Ephemeral unit descriptors; the binding keeps the path private.
#[doc(hidden)]
#[derive(Serialize)]
pub struct ProtectionUnit {
    pub path: String,
    pub role: String,
    pub tool: Option<String>,
    pub kind: String,
    pub size: usize,
}

/// Verified output from a provider adapter. Core owns the wire decision and hard admission.
#[doc(hidden)]
pub struct ProviderPreparation {
    pub protection_units: Vec<ProtectionUnit>,
    pub input_rate_nanos: Option<u64>,
    pub format: InputFormat,
    /// Effective whole-request target when the adapter can resolve an output reserve.
    pub reserve_target: Option<usize>,
    pub original_tokens: Option<usize>,
    pub estimator: EstimatorInfo,
    pub candidate: Option<(Vec<u8>, usize)>,
    pub reason: Option<&'static str>,
    pub units: Vec<UnitReport>,
    pub passthrough: Vec<crate::report::PassthroughMedia>,
    pub reverted_units: usize,
    pub originals: Vec<json_prune::DroppedItem>,
    pub protected_rows_preserved: bool,
    pub invalid_tool_json: bool,
    pub quality: Option<crate::report::QualityReport>,
    pub simulation_blocks: Option<crate::report::SimulationBlocks>,
    pub simulation_prefix: Option<crate::report::PrefixDiagnostics>,
}

#[doc(hidden)]
pub enum ProviderError {
    BadOption,
    NotJson,
    Internal,
}

#[doc(hidden)]
pub enum ProviderPayload<'a> {
    Wire(&'a [u8]),
    Opaque {
        shape: &'a [u8],
        part: OpaqueToolPart,
    },
}

#[doc(hidden)]
pub enum OpaqueToolPart {
    Chat(BTreeMap<usize, OpaqueTextSlots>),
    Anthropic(BTreeMap<(usize, usize), OpaqueTextSlots>),
    Responses(BTreeMap<usize, OpaqueTextSlots>),
}

#[doc(hidden)]
pub enum OpaqueTextSlots {
    Single(Option<usize>),
    Indexed(Vec<usize>),
}

fn opaque_manifest(protocol: &str, manifest: &Value) -> Option<OpaqueToolPart> {
    let slots = manifest
        .as_array()
        .filter(|slots| (2..=16).contains(&slots.len()))?;
    let arity = match protocol {
        "openai_chat" | "openai_responses" => 2,
        "anthropic_messages" => 3,
        _ => return None,
    };
    let read_index = |value: &Value| usize::try_from(value.as_u64()?).ok();
    let mut groups = BTreeMap::new();
    for slot in slots {
        let slot = slot.as_array().filter(|slot| slot.len() == arity)?;
        let item = read_index(&slot[0])?;
        let block = if arity == 3 {
            Some(read_index(&slot[1])?)
        } else {
            None
        };
        let last = &slot[arity - 1];
        let part = if last.is_null() {
            None
        } else {
            Some(read_index(last)?)
        };
        match groups.entry((item, block)) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(OpaqueTextSlots::Single(part));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let index = part?;
                let slots = entry.get_mut();
                match slots {
                    OpaqueTextSlots::Single(Some(first)) if *first != index => {
                        *slots = OpaqueTextSlots::Indexed(vec![*first, index]);
                    }
                    OpaqueTextSlots::Indexed(indices) if !indices.contains(&index) => {
                        indices.push(index)
                    }
                    _ => return None,
                }
            }
        }
    }
    match protocol {
        "openai_chat" => Some(OpaqueToolPart::Chat(
            groups
                .into_iter()
                .map(|((item, _), slots)| (item, slots))
                .collect(),
        )),
        "anthropic_messages" => Some(OpaqueToolPart::Anthropic(
            groups
                .into_iter()
                .map(|((item, block), slots)| Some(((item, block?), slots)))
                .collect::<Option<_>>()?,
        )),
        "openai_responses" => Some(OpaqueToolPart::Responses(
            groups
                .into_iter()
                .map(|((item, _), slots)| (item, slots))
                .collect(),
        )),
        _ => None,
    }
}

pub type ProviderAdapter = fn(
    &str,
    ProviderPayload<'_>,
    &CompressionPolicy,
    SupportMode,
    bool,
    Instant,
) -> Result<ProviderPreparation, ProviderError>;

/// Provider wire dispatch is injected by `tokenfold-adapters` to avoid a Core dependency on it.
#[doc(hidden)]
pub fn prepare_provider_json(wire: &str, adapter: ProviderAdapter) -> serde_json::Result<String> {
    serialize_reply(plan_provider(wire, false, adapter, None).and_then(finish))
}

fn plan_provider(
    wire: &str,
    stepped: bool,
    adapter: ProviderAdapter,
    client: Option<&SdkClient>,
) -> Result<Draft, ErrorData> {
    let start = Instant::now();
    let call = match client {
        Some(client) => client.decode(wire, client::CallKind::Provider)?,
        None => serde_json::from_str(wire).map_err(|_| ErrorData::new(Code::BadOption))?,
    };
    plan_provider_call(call, stepped, adapter, client, start)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderCall {
    protocol: String,
    request: String,
    #[serde(default, deserialize_with = "present")]
    opaque_chat_part: Option<Option<(usize, Option<usize>)>>,
    #[serde(default, deserialize_with = "present")]
    opaque_anthropic_part: Option<Option<(usize, usize, Option<usize>)>>,
    #[serde(default, deserialize_with = "present")]
    opaque_responses_part: Option<Option<(usize, Option<usize>)>>,
    #[serde(default, deserialize_with = "present")]
    opaque_tool_slots: Option<Value>,
    #[serde(default)]
    options: PrepareOptions,
    store: Option<restore::StoreOptions>,
}

fn plan_provider_call(
    call: ProviderCall,
    stepped: bool,
    adapter: ProviderAdapter,
    client: Option<&SdkClient>,
    start: Instant,
) -> Result<Draft, ErrorData> {
    plan_provider_call_with_diagnostics(call, stepped, adapter, client, start, false, None)
}

fn plan_provider_call_with_diagnostics(
    ProviderCall {
        protocol,
        request,
        opaque_chat_part,
        opaque_anthropic_part,
        opaque_responses_part,
        opaque_tool_slots,
        options,
        store,
    }: ProviderCall,
    stepped: bool,
    adapter: ProviderAdapter,
    client: Option<&SdkClient>,
    start: Instant,
    simulation: bool,
    inspection: Option<&mut Vec<ProtectionUnit>>,
) -> Result<Draft, ErrorData> {
    if opaque_tool_slots.is_some()
        && (opaque_chat_part.is_some()
            || opaque_anthropic_part.is_some()
            || opaque_responses_part.is_some())
    {
        return Err(ErrorData::new(Code::BadOption));
    }
    let opaque = match (
        opaque_chat_part.flatten(),
        opaque_anthropic_part.flatten(),
        opaque_responses_part.flatten(),
        opaque_tool_slots,
    ) {
        (None, None, None, None) => None,
        (Some((index, part)), None, None, None) => Some(OpaqueToolPart::Chat(BTreeMap::from([(
            index,
            OpaqueTextSlots::Single(part),
        )]))),
        (None, Some((index, result, part)), None, None) => Some(OpaqueToolPart::Anthropic(
            BTreeMap::from([((index, result), OpaqueTextSlots::Single(part))]),
        )),
        (None, None, Some((index, part)), None) => Some(OpaqueToolPart::Responses(BTreeMap::from(
            [(index, OpaqueTextSlots::Single(part))],
        ))),
        (None, None, None, Some(manifest)) => Some(
            opaque_manifest(&protocol, &manifest).ok_or_else(|| ErrorData::new(Code::BadOption))?,
        ),
        _ => return Err(ErrorData::new(Code::BadOption)),
    };
    let shape_only = opaque.is_some();
    if options.format.is_some() || options.query.is_some() || (stepped && shape_only) {
        return Err(ErrorData::new(Code::BadOption));
    }
    let (mode, off) = effective_mode(options.mode);
    let store = match client {
        Some(client) => client.store.clone(),
        None => resolve_store(store)?,
    };
    let mut policy = prepare_policy(&options, mode, store.as_ref())?;
    policy.sdk_inspect_units = inspection.is_some();
    let payload = match opaque {
        Some(part) => ProviderPayload::Opaque {
            shape: request.as_bytes(),
            part,
        },
        None => ProviderPayload::Wire(request.as_bytes()),
    };
    let preparation =
        adapter(&protocol, payload, &policy, mode, stepped, start).map_err(|error| {
            ErrorData::new(match error {
                ProviderError::BadOption => Code::BadOption,
                ProviderError::NotJson => Code::NotJson,
                ProviderError::Internal => Code::Internal,
            })
        })?;
    if shape_only
        && (preparation.original_tokens.is_some()
            || preparation.candidate.is_some()
            || !preparation.originals.is_empty()
            || !preparation.units.is_empty())
    {
        return Err(ErrorData::new(Code::Internal));
    }
    if let Some(units) = inspection {
        if preparation.candidate.is_some() || !preparation.originals.is_empty() {
            return Err(ErrorData::new(Code::Internal));
        }
        *units = preparation.protection_units;
    }
    // A counting override does not identify the provider model being billed.
    policy.sdk_input_rate_nanos = preparation.input_rate_nanos;
    if policy.reserve_output_tokens != 0 {
        // Never fall back to a larger explicit limit when the model cap is unknown.
        policy.target_tokens = preparation.reserve_target;
    }
    let reason = match mode {
        SupportMode::Passthrough => Some(if off { "env_off" } else { "passthrough" }),
        SupportMode::Observe => preparation.reason.or(Some("observed")),
        SupportMode::Optimize => preparation.reason,
    };
    let projected = preparation
        .original_tokens
        .filter(|_| {
            mode == SupportMode::Observe
                && reason != Some("deadline")
                && reason != Some("unsupported_protocol")
        })
        .map(|before| {
            preparation
                .candidate
                .as_ref()
                .map_or(0, |(_, after)| before.saturating_sub(*after))
        });
    let projected_after = projected.and_then(|_| {
        preparation
            .candidate
            .as_ref()
            .map(|(_, after)| *after)
            .or(preparation.original_tokens)
    });
    let waste = if simulation && preparation.estimator.is_exact {
        projected.and_then(|saved| simulation::provider_waste(saved, &preparation.units))
    } else {
        None
    };
    let mut report = baseline_receipt(
        preparation.format,
        &policy,
        preparation.original_tokens.unwrap_or_default(),
        preparation.estimator,
        mode,
        reason,
        projected,
    );
    if preparation.original_tokens.is_none() {
        mark_native_count_unavailable(&mut report, &policy);
    }
    report.passthrough = preparation.passthrough;
    if preparation.protected_rows_preserved {
        report.warnings.push(Warning::row_preservation());
    }
    if preparation.invalid_tool_json {
        report.warnings.push(Warning::invalid_tool_json());
    }
    stamp_provider_digest(&mut report, &protocol);
    // Retain only reason codes when observe or a fallback suppresses unit receipts.
    let unit_skips = preparation
        .units
        .iter()
        .filter_map(|unit| unit.skip_reason.clone())
        .collect();
    let mut output = CompressionOutput {
        bytes: Vec::new(),
        report,
    };
    let mut rendered = None;
    let mut publication = None;
    if mode == SupportMode::Optimize {
        if !preparation.units.is_empty() {
            output.report.units = preparation.units;
            output.report.reverted_units = Some(preparation.reverted_units);
        }
        if let Some((bytes, tokens)) = preparation.candidate {
            output.report.quality = preparation.quality;
            if !preparation.originals.is_empty() {
                publication = store.map(|(_, store)| Publication {
                    store,
                    originals: preparation.originals,
                    start,
                });
            }
            crate::pipeline::commit_provider_candidate(&mut output, bytes, tokens);
            rendered =
                Some(String::from_utf8(output.bytes).map_err(|_| ErrorData::new(Code::Internal))?);
        }
    } else if mode == SupportMode::Observe
        && let Some((bytes, _)) = preparation.candidate
    {
        rendered = Some(String::from_utf8(bytes).map_err(|_| ErrorData::new(Code::Internal))?);
    }
    Ok(Draft {
        candidate: rendered.filter(|value| value != &request),
        projected_after,
        waste,
        blocks: preparation.simulation_blocks,
        simulation_prefix: preparation.simulation_prefix,
        // The binding returns the original host object, not the classification shape.
        text: if shape_only { String::new() } else { request },
        kind: "json_messages".into(),
        format: preparation.format,
        mode,
        policy,
        report: output.report,
        unit_skips,
        publication,
    })
}

#[doc(hidden)]
pub fn stamp_provider_digest(report: &mut CompressionReport, protocol: &str) {
    let revision = if matches!(
        protocol,
        "openai_chat" | "openai_responses" | "gemini_generate"
    ) {
        "sdk-provider-feature-policy:2"
    } else {
        "sdk-provider-feature-policy:1"
    };
    let digest = serde_json::to_vec(&(revision, protocol, &report.feature_digest))
        .expect("provider fingerprint is JSON-compatible");
    report.feature_digest = Some(crate::retrieval_store::hex_sha256(&digest));
}

fn mark_native_count_unavailable(report: &mut CompressionReport, policy: &CompressionPolicy) {
    // The numeric fields in the shared legacy receipt cannot express unknown counts.
    report.budget = None;
    report.sdk_accounting = Some(crate::report::SdkAccounting {
        counter_id: "tokenfold:native".into(),
        original: crate::fit::TokenCount::unavailable(),
        output: crate::fit::TokenCount::unavailable(),
        target_tokens: policy.target_tokens.map(|tokens| tokens as u64),
        require_target: policy.require_target,
        would_save: None,
    });
}

fn baseline_receipt(
    format: InputFormat,
    policy: &CompressionPolicy,
    tokens: usize,
    estimator: EstimatorInfo,
    mode: SupportMode,
    reason: Option<&str>,
    would_save: Option<usize>,
) -> CompressionReport {
    use crate::pipeline::{format_label, mode_label, task_scope_label};
    let mut report = CompressionReport::new(
        tokens,
        tokens,
        estimator,
        crate::Status::Passthrough,
        mode_label(policy.preset).into(),
        format_label(format).into(),
        task_scope_label(policy.task_scope).into(),
        Vec::new(),
        Vec::new(),
    );
    report.schema_version = crate::report::FIDELITY_SCHEMA_VERSION.into();
    report.fidelity = policy.fidelity;
    report.output_encoding = if format == InputFormat::Json {
        "json"
    } else {
        "native"
    }
    .into();
    report.feature_digest = Some(crate::features::snapshot(policy).feature_digest);
    report.mode = Some(mode);
    report.would_save = would_save;
    report.bypass = reason.map(|reason| BypassReport {
        reason: reason.into(),
        source: "sdk".into(),
    });
    // Providers may rewrite tool spans; zero is a conservative lower bound in optimize.
    let floor = if mode == SupportMode::Optimize {
        0
    } else {
        tokens
    };
    report.budget = Some(BudgetReport {
        status: crate::pipeline::budget_status(
            policy.target_tokens,
            floor,
            tokens,
            report.estimator.is_exact,
        ),
        target_tokens: policy.target_tokens,
        protected_floor: floor,
        achieved_tokens: tokens,
    });
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_policy_digest_tracks_each_route_revision() {
        for (protocol, version) in [
            ("openai_chat", "sdk-provider-feature-policy:2"),
            ("openai_responses", "sdk-provider-feature-policy:2"),
            ("gemini_generate", "sdk-provider-feature-policy:2"),
            ("anthropic_messages", "sdk-provider-feature-policy:1"),
        ] {
            let mut receipt = baseline_receipt(
                InputFormat::OpenAiJson,
                &CompressionPolicy::builder().build().unwrap(),
                100,
                crate::token_estimator::ByteHeuristicEstimator.info(),
                SupportMode::Optimize,
                None,
                None,
            );
            let key = serde_json::to_vec(&(version, protocol, &receipt.feature_digest)).unwrap();
            stamp_provider_digest(&mut receipt, protocol);
            assert_eq!(
                receipt.feature_digest,
                Some(crate::retrieval_store::hex_sha256(&key))
            );
        }
    }

    #[test]
    fn tiny_unpriced_json_still_needs_admission_after_optional_expiry() {
        let policy = CompressionPolicy::builder().build().unwrap();
        let folded = CompressionPolicy::builder()
            .representation(Representation::Folded)
            .build()
            .unwrap();
        let expired = || true;
        let verify = |text, policy| verify_unpriced_data(text, InputFormat::Json, policy, expired);
        assert!(verify(r#"{ "items": [1, 2] }"#, &policy).is_ok());
        assert!(matches!(
            verify(r#"{ "items": [1,"#, &policy),
            Err(ErrorData {
                code: Code::NotJson,
                ..
            })
        ));
        assert!(matches!(
            verify(r#"{"__tf_dict__":["v"],"__tf_data__":[[0]]}"#, &folded),
            Err(ErrorData {
                code: Code::NotJson,
                ..
            })
        ));
        assert!(matches!(
            verify(r#"{ "key": "sk-TESTONLY0123456789abcdefghijkl" }"#, &policy),
            Err(ErrorData {
                code: Code::Busy,
                ..
            })
        ));
        let large = format!(r#"{{"text":"{}"}}"#, "x".repeat(4096));
        assert!(matches!(
            verify(&large, &policy),
            Err(ErrorData {
                code: Code::Busy,
                ..
            })
        ));
    }

    #[test]
    fn explicit_zero_deadline_still_returns_an_unchanged_large_baseline() {
        let raw = format!(r#"{{ "text": "{}" }}"#, "abc ".repeat(100));
        let wire = serde_json::json!({
            "input": {"kind": "text", "text": raw},
            "options": {"format": "json", "policy": {"deadline_ms": 0}}
        });
        let reply: serde_json::Value =
            serde_json::from_str(&prepare_json(&wire.to_string()).unwrap()).unwrap();
        assert_eq!(reply["output"], raw);
        assert_eq!(reply["reason"], "deadline");
        assert!(reply["tokens_before"].is_number());
        assert_eq!(reply["tokens_before"], reply["tokens_after"]);
    }

    #[test]
    fn sdk_data_preparation_spends_only_one_deadline() {
        fn decide(text: &str, start: Instant) -> serde_json::Value {
            let call = serde_json::from_value(serde_json::json!({
                "input": {"kind": "text", "text": text},
                "options": {"format": "json", "policy": {"deadline_ms": 1000}}
            }))
            .unwrap();
            let reply =
                serialize_reply(prepare(call, false, None, start).and_then(finish)).unwrap();
            serde_json::from_str(&reply).unwrap()
        }

        let _ = crate::token_estimator::configured_estimator();
        let original = r#"{ "items": [1, 2] }"#;
        let fresh = decide(original, Instant::now());
        assert_eq!(fresh["output"], r#"{"items":[1,2]}"#);

        let expired = Instant::now() - Duration::from_secs(2);
        let late = decide(original, expired);
        assert_eq!(late["output"], original);
        assert_eq!(late["reason"], "deadline");
        let malformed = decide(r#"{ "items": [1,"#, expired);
        assert_eq!(malformed["error"]["code"], "not_json");
        assert!(malformed.get("output").is_none());

        let credential = r#"{ "key": "sk-TESTONLY0123456789abcdefghijkl", "items": [1,2] }"#;
        let late = decide(credential, expired);
        assert_eq!(
            late["output"],
            r#"{ "key": "[REDACTED:api_key]", "items": [1,2] }"#
        );
        assert_eq!(late["reason"], "deadline");
    }
}
