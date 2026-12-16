use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::budget::{
    CompressionPolicy, Fidelity, Preset, Representation, TaskScope, protected_segments_for_provider,
};
use crate::errors::TokenFoldError;
use crate::input::{CompressionInput, CompressionOutput, InputFormat};
use crate::modes::{self, ModeEntry, TransformId};
use crate::report::{
    BudgetReport, BudgetStatus, BypassReport, CompressionReport, EncodingReport, EstimatorInfo,
    PruningReport, QualityReport, RetrievalReport, Severity, SkippedReason, TransformReport,
    TransformStatus, Warning, WarningCode,
};
use crate::retrieval_store::{self, RetrievalStrategy};
use crate::safety;
use crate::status::Status;
use crate::token_estimator::TokenEstimator;
pub use crate::token_estimator::configured_estimator;
use crate::transforms;

/// Compresses `input` under `policy` with the bundled tokenizer when available, or a
/// byte-based estimate otherwise. A bundled encoding need not be exact for a provider.
pub fn compress(
    input: CompressionInput,
    policy: &CompressionPolicy,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_configured(
        input,
        policy,
        CompressionPath::Detect(InputFormat::PlainText, None),
    )
}

/// Compress one input using the start of a shared operation's budget.
pub fn compress_since(
    input: CompressionInput,
    policy: &CompressionPolicy,
    start: Instant,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_configured(
        input,
        policy,
        CompressionPath::Detect(InputFormat::PlainText, Some(start)),
    )
}

/// Compress captured command output. Auto still detects structured input, with a
/// command-output fallback instead of the generic text fallback.
pub fn compress_wrapped(
    input: CompressionInput,
    policy: &CompressionPolicy,
    start: Instant,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_configured(
        input,
        policy,
        CompressionPath::Detect(InputFormat::CommandOutput, Some(start)),
    )
}

/// Verify a pre-Core wrap rewrite on the same counting basis its input will use.
/// Returns the verified pre-rewrite token count for stage accounting.
pub fn wrap_candidate_baseline_tokens(
    raw: &[u8],
    candidate: &[u8],
    format: InputFormat,
    mut expired: impl FnMut() -> bool,
) -> Option<usize> {
    if candidate.len() > raw.len() || expired() || crate::router::json_is_invalid(format, candidate)
    {
        return None;
    }
    let format = crate::router::resolve_format(format, candidate, InputFormat::CommandOutput);
    let model = crate::models::model_for_request(format, candidate).ok()?;
    let estimator = crate::token_estimator::for_model(model);
    let before = estimator.count_bytes_until(raw, &mut expired)?;
    let after = estimator.count_bytes_until(candidate, &mut expired)?;
    (after <= before).then_some(before)
}

/// After a surface identifies malformed JSON, run only mandatory redaction and
/// report why optional transforms and retrieval were skipped.
pub fn compress_invalid_json(
    input: CompressionInput,
    policy: &CompressionPolicy,
    source: &str,
) -> Result<CompressionOutput, TokenFoldError> {
    redact_only(
        input,
        policy,
        source,
        "invalid_json",
        Some("invalid JSON kept without compression"),
        CompressionPath::RedactOnly {
            check_json: false,
            openai_responses: None,
        },
    )
}

/// Do not rerun optional transforms or persist originals after a compression panic.
pub fn compress_panic_fallback(
    input: CompressionInput,
    policy: &CompressionPolicy,
    source: &str,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_panic_fallback_with_openai_route(input, policy, source, None)
}

#[doc(hidden)]
pub fn compress_panic_fallback_with_openai_route(
    input: CompressionInput,
    policy: &CompressionPolicy,
    source: &str,
    openai_responses: Option<bool>,
) -> Result<CompressionOutput, TokenFoldError> {
    redact_only(
        input,
        policy,
        source,
        "compression_panic",
        Some("compression stopped; baseline kept after redaction"),
        CompressionPath::RedactOnly {
            check_json: true,
            openai_responses,
        },
    )
}

/// Honor an explicit local bypass while retaining mandatory redaction and publish no originals.
pub fn compress_client_bypass(
    input: CompressionInput,
    policy: &CompressionPolicy,
    source: &str,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_client_bypass_with_openai_route(input, policy, source, None)
}

#[doc(hidden)]
pub fn compress_client_bypass_with_openai_route(
    input: CompressionInput,
    policy: &CompressionPolicy,
    source: &str,
    openai_responses: Option<bool>,
) -> Result<CompressionOutput, TokenFoldError> {
    redact_only(
        input,
        policy,
        source,
        "client_bypass",
        None,
        CompressionPath::RedactOnly {
            check_json: true,
            openai_responses,
        },
    )
}

/// Keep all bytes outside mandatory masks when an SDK number cannot be represented.
pub(crate) fn compress_sdk_unsafe_number(
    input: CompressionInput,
    policy: &CompressionPolicy,
) -> Result<CompressionOutput, TokenFoldError> {
    let mut output = redact_only(
        input,
        policy,
        "sdk",
        "unsafe_number",
        None,
        CompressionPath::RedactOnly {
            check_json: true,
            openai_responses: None,
        },
    )?;
    output.report.format = format_label(InputFormat::Json).into();
    output.report.output_encoding = "json".into();
    Ok(output)
}

fn redact_only(
    input: CompressionInput,
    policy: &CompressionPolicy,
    source: &str,
    reason: &str,
    warning: Option<&str>,
    path: CompressionPath,
) -> Result<CompressionOutput, TokenFoldError> {
    let mut output = compress_configured(input, policy, path)?;
    output.report.bypass = Some(BypassReport {
        reason: reason.into(),
        source: source.into(),
    });
    if let Some(warning) = warning {
        output.report.warnings.push(Warning {
            code: WarningCode::SafetyDowngrade,
            severity: Severity::Warn,
            transform: None,
            message: warning.into(),
        });
    }
    Ok(output)
}

// The 0.6 Python low-level API uses Auto for redaction-only passthrough.
#[doc(hidden)]
pub fn compress_resolved(
    input: CompressionInput,
    policy: &CompressionPolicy,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_configured(input, policy, CompressionPath::Declared)
}

/// Establish the strict redacted baseline for a caller that proves its own optional splices.
pub fn provider_baseline(
    input: CompressionInput,
    policy: &CompressionPolicy,
    start: Instant,
) -> Result<CompressionOutput, TokenFoldError> {
    provider_baseline_with_openai_route(input, policy, start, None)
}

/// Use the adapter-selected OpenAI route when describing media in the baseline.
#[doc(hidden)]
pub fn provider_baseline_with_openai_route(
    input: CompressionInput,
    policy: &CompressionPolicy,
    start: Instant,
    openai_responses: Option<bool>,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_configured(
        input,
        policy,
        CompressionPath::ProviderBaseline {
            start,
            openai_responses,
        },
    )
}

/// Replace a provider baseline with independently verified, smaller wire bytes.
pub fn commit_provider_candidate(output: &mut CompressionOutput, bytes: Vec<u8>, tokens: usize) {
    let report = &mut output.report;
    report.compressed_tokens = tokens;
    report.saved_tokens = report.original_tokens.saturating_sub(tokens);
    report.savings_ratio = ratio(report.original_tokens, tokens);
    report.savings_pct = 100.0 * report.savings_ratio;
    report.status = Status::Compressed;
    if let Some(budget) = &mut report.budget {
        budget.achieved_tokens = tokens;
        budget.status = budget_status(
            budget.target_tokens,
            budget.protected_floor,
            tokens,
            report.estimator.is_exact,
        );
    }
    output.bytes = bytes;
}

#[derive(Clone, Copy)]
enum CompressionPath {
    Detect(InputFormat, Option<Instant>),
    Declared,
    ProviderBaseline {
        start: Instant,
        openai_responses: Option<bool>,
    },
    RedactOnly {
        check_json: bool,
        openai_responses: Option<bool>,
    },
}

struct Deadline {
    clock: Option<(Instant, Duration)>,
    reached: Cell<bool>,
}

impl Deadline {
    fn new(ms: Option<u64>, start: Option<Instant>) -> Self {
        Self {
            clock: ms.map(|ms| {
                (
                    start.unwrap_or_else(Instant::now),
                    Duration::from_millis(ms),
                )
            }),
            reached: Cell::new(false),
        }
    }

    fn expired(&self) -> bool {
        if self
            .clock
            .is_some_and(|(start, limit)| start.elapsed() >= limit)
        {
            self.reached.set(true);
        }
        self.reached.get()
    }

    fn count_candidate(&self, estimator: &dyn TokenEstimator, bytes: &[u8]) -> Option<usize> {
        let tokens = if self.clock.is_some() {
            estimator.count_bytes_until(bytes, &mut || self.expired())
        } else {
            Some(estimator.count_bytes(bytes))
        };
        tokens.filter(|_| !self.expired())
    }

    fn json_tree_expired(&self) -> impl FnMut() -> bool + '_ {
        let stage_start = Instant::now();
        let work = self.clock.map(|(start, limit)| {
            let remaining = limit.saturating_sub(stage_start.saturating_duration_since(start));
            // Leave time to drop partially allocated JSON trees on cancellation.
            remaining - remaining / 3
        });
        move || {
            if work.is_some_and(|work| stage_start.elapsed() >= work) {
                self.reached.set(true);
            }
            self.reached.get()
        }
    }
}

/// Keep the original bytes outside mandatory masks. Do not forward a JSON
/// document if raw masking would cross its string/field boundaries.
pub fn redact_safe_baseline(
    bytes: &[u8],
) -> Result<transforms::redaction::RedactionOutcome, TokenFoldError> {
    let redacted = transforms::redaction::redact_payload(bytes, false);
    if redacted.redacted_count == 0 {
        return Ok(redacted);
    }
    let estimator = configured_estimator();
    let (redacted, _) = verify_payload_redaction(
        bytes,
        redacted,
        true,
        estimator,
        estimator.count_bytes(bytes),
    )?;
    Ok(redacted)
}

fn verify_payload_redaction(
    bytes: &[u8],
    mut redacted: transforms::redaction::RedactionOutcome,
    check_envelope: bool,
    estimator: &dyn TokenEstimator,
    original_tokens: usize,
) -> Result<(transforms::redaction::RedactionOutcome, usize), TokenFoldError> {
    if redacted.redacted_count == 0 && redacted.bytes == bytes {
        return Ok((redacted, original_tokens));
    }
    let mut tokens =
        estimator.count_bytes_after_replacement(bytes, &redacted.bytes, original_tokens);
    if redacted.redacted_count != 0
        && (tokens > original_tokens || redacted.bytes.len() > bytes.len())
    {
        redacted = transforms::redaction::redact_payload(bytes, true);
        tokens = estimator.count_bytes_after_replacement(bytes, &redacted.bytes, original_tokens);
        if tokens > original_tokens || redacted.bytes.len() > bytes.len() {
            return Err(TokenFoldError::SafetyViolation(
                "redaction would enlarge the payload".into(),
            ));
        }
    }
    if check_envelope
        && redacted.redacted_count != 0
        && !crate::router::json_is_invalid(InputFormat::Json, bytes)
        && (crate::router::json_is_invalid(InputFormat::Json, &redacted.bytes)
            || !json_envelope(bytes).eq(json_envelope(&redacted.bytes)))
    {
        return Err(TokenFoldError::SafetyViolation(
            "redaction would change the JSON envelope".into(),
        ));
    }
    Ok((redacted, tokens))
}

fn json_envelope(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    let mut in_string = false;
    let mut escaped = false;
    bytes.iter().copied().filter(move |&byte| {
        if !in_string {
            in_string = byte == b'"';
            return true;
        }
        if escaped {
            escaped = false;
        } else if byte == b'"' {
            in_string = false;
            return true;
        } else {
            escaped = byte == b'\\';
        }
        false
    })
}

fn compress_configured(
    input: CompressionInput,
    policy: &CompressionPolicy,
    path: CompressionPath,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_inner(
        input,
        policy,
        None,
        path,
        None,
        matches!(path, CompressionPath::Detect(..)),
    )
}

/// Run the SDK's reversible proposal entirely as a preview. Originals remain in memory
/// until the SDK can compare all counts and decide which payload it will actually return.
#[doc(hidden)]
pub fn plan_sdk_pruning(
    input: CompressionInput,
    policy: &CompressionPolicy,
    start: Instant,
    estimator: Option<&dyn TokenEstimator>,
    originals: &mut Vec<transforms::json_prune::DroppedItem>,
) -> Result<CompressionOutput, TokenFoldError> {
    let mut preview = policy.clone();
    preview.preview = true;
    compress_inner(
        input,
        &preview,
        estimator,
        CompressionPath::Detect(InputFormat::PlainText, Some(start)),
        Some(originals),
        false,
    )
}

/// Count the Core pruner's eligible slots in provider tool text.
#[doc(hidden)]
pub fn sdk_prunable_items(
    bytes: &[u8],
    policy: &CompressionPolicy,
    mut expired: impl FnMut() -> bool,
) -> Option<usize> {
    let mut first = None;
    for chunk in bytes.chunks(4096) {
        if expired() {
            return None;
        }
        first = chunk.iter().find(|byte| !byte.is_ascii_whitespace());
        if first.is_some() {
            break;
        }
    }
    if !matches!(first, Some(b'{' | b'[')) {
        return Some(0);
    }
    let value = crate::safety::parse_unambiguous_json_checked(bytes, &mut expired).ok()??;
    transforms::json_prune::eligible_item_count(
        &value,
        policy.thresholds.min_items,
        &policy.retrieval_namespace,
        &mut expired,
    )
}

/// Compress an inner unit with the owning request's estimator and deadline origin.
pub fn compress_since_with_estimator(
    input: CompressionInput,
    policy: &CompressionPolicy,
    start: Instant,
    estimator: &dyn TokenEstimator,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_inner(
        input,
        policy,
        Some(estimator),
        CompressionPath::Detect(InputFormat::PlainText, Some(start)),
        None,
        false,
    )
}

pub fn compress_with_estimator(
    input: CompressionInput,
    policy: &CompressionPolicy,
    estimator: &dyn TokenEstimator,
) -> Result<CompressionOutput, TokenFoldError> {
    compress_inner(
        input,
        policy,
        Some(estimator),
        CompressionPath::Detect(InputFormat::PlainText, None),
        None,
        false,
    )
}

fn compress_inner(
    mut input: CompressionInput,
    policy: &CompressionPolicy,
    estimator: Option<&dyn TokenEstimator>,
    path: CompressionPath,
    planned_originals: Option<&mut Vec<transforms::json_prune::DroppedItem>>,
    publish_text_originals: bool,
) -> Result<CompressionOutput, TokenFoldError> {
    // Every `CompressionPolicy` field is `pub`, so a caller can build or mutate one without
    // ever going through `CompressionPolicyBuilder::build` -- re-validate here so a hand-built
    // policy can't silently bypass the same invariants (e.g. lossy-without-durable-retrieval)
    // the builder enforces for free.
    policy.validate()?;
    let requested_policy = policy;
    let start = match path {
        CompressionPath::Detect(_, start) => start,
        CompressionPath::ProviderBaseline { start, .. } => Some(start),
        _ => None,
    };
    let deadline = Deadline::new(policy.deadline_ms, start);
    let redact_only = matches!(path, CompressionPath::RedactOnly { .. });
    let timed_toon_requested = !redact_only
        && policy.encoding == crate::codec::OutputEncoding::Toon
        && policy.deadline_ms.is_some_and(|ms| ms != 0);
    let validate_in_route = timed_toon_requested
        && input.format == InputFormat::Auto
        && matches!(path, CompressionPath::Detect(..));
    let declared_format = input.format;
    input.format = match path {
        CompressionPath::Detect(..) if validate_in_route => {
            let generic = crate::router::is_generic_json_container_checked(&input.bytes, || {
                deadline.expired()
            })
            .ok_or_else(toon_deadline_error)?;
            if !generic {
                return Err(toon_format_error());
            }
            InputFormat::Json
        }
        CompressionPath::Detect(fallback, _) => {
            let format = crate::router::resolve_format(input.format, &input.bytes, fallback);
            if input.format == InputFormat::Auto
                && format == InputFormat::GitDiff
                && policy.mixed_sections_enabled()
                && let Ok(text) = std::str::from_utf8(&input.bytes)
                && crate::router::has_mixed_sections_checked(text, || deadline.expired())
                    == Some(true)
            {
                InputFormat::PlainText
            } else {
                format
            }
        }
        CompressionPath::RedactOnly { .. } if input.format != InputFormat::CommandOutput => {
            InputFormat::PlainText
        }
        _ => input.format,
    };
    let timed_toon = timed_toon_requested && input.format == InputFormat::Json;
    if timed_toon && deadline.expired() {
        return Err(toon_deadline_error());
    }
    let invalid_json = |error| TokenFoldError::InvalidInput(format!("invalid JSON: {error}"));
    let needs_prunable_array =
        policy.fidelity.is_none() && policy.thresholds.min_items != 0 && policy.pruning_enabled();
    let json = match input.format {
        InputFormat::Json
            if policy.representation != Some(Representation::Folded)
                && !needs_prunable_array
                && !crate::token_estimator::may_need_json_estimator_metadata(&input.bytes) =>
        {
            if !validate_in_route {
                if timed_toon {
                    crate::router::validate_json_checked(&input.bytes, || deadline.expired())
                        .map_err(invalid_json)?
                        .ok_or_else(toon_deadline_error)?;
                } else {
                    crate::router::validate_json(&input.bytes).map_err(invalid_json)?;
                }
            }
            None
        }
        InputFormat::Json if timed_toon => Some(
            transforms::json::parse_json_checked(&input.bytes, deadline.json_tree_expired())
                .map_err(invalid_json)?
                .ok_or_else(toon_deadline_error)?,
        ),
        InputFormat::Json | InputFormat::OpenAiJson | InputFormat::AnthropicJson => {
            Some(serde_json::from_slice::<Value>(&input.bytes).map_err(invalid_json)?)
        }
        _ => None,
    };
    let protect_workflow =
        if !redact_only && !matches!(path, CompressionPath::ProviderBaseline { .. }) {
            let mut expired = timed_toon.then(|| deadline.json_tree_expired());
            crate::router::has_literals_or_decoded_workflow_tags(
                &input.bytes,
                json.as_ref(),
                expired
                    .as_mut()
                    .map(|check| check as &mut dyn FnMut() -> bool),
            )
            .ok_or_else(toon_deadline_error)?
        } else {
            false
        };
    if protect_workflow && policy.encoding == crate::codec::OutputEncoding::Toon {
        return Err(TokenFoldError::InvalidInput(
            "TOON cannot preserve the wire bytes of workflow-tagged content".into(),
        ));
    }
    if input.format == InputFormat::Json
        && policy.representation == Some(Representation::Folded)
        && json
            .as_ref()
            .is_some_and(crate::codec::contains_folded_frame)
    {
        return Err(TokenFoldError::InvalidInput(
            "data collides with Tokenfold frame syntax".into(),
        ));
    }
    let model = if json.is_some() && (estimator.is_none() || policy.reserve_output_tokens != 0) {
        crate::models::model_for_request(input.format, &input.bytes)?
    } else {
        None
    };
    let selected;
    let estimator = match estimator {
        Some(estimator) => estimator,
        None => {
            selected =
                crate::token_estimator::for_request_model(policy.sdk_model.or(model), input.format);
            &selected
        }
    };
    let mut estimator_info = match &json {
        Some(json) if policy.sdk_model.is_none() => {
            crate::token_estimator::for_json_request(estimator.info(), input.format, json)
        }
        _ => estimator.info(),
    };
    let (passthrough, media_inspection_incomplete) = match path {
        CompressionPath::RedactOnly {
            check_json: true,
            openai_responses,
        } if openai_responses.is_some()
            || matches!(
                declared_format,
                InputFormat::OpenAiJson | InputFormat::AnthropicJson
            ) =>
        {
            // Redact-only keeps its plain-text baseline. Inspect only media metadata
            // without changing redaction or its clock.
            let expired = || {
                deadline
                    .clock
                    .is_some_and(|(start, limit)| !limit.is_zero() && start.elapsed() >= limit)
            };
            let parsed = if openai_responses.is_some() {
                transforms::json::parse_json_checked(&input.bytes, expired)
            } else {
                safety::parse_unambiguous_json_checked(&input.bytes, expired)
            };
            match parsed {
                Ok(Some(body)) => match openai_responses {
                    Some(responses) => (
                        crate::provider_media::openai_passthrough(&body, responses),
                        false,
                    ),
                    None if declared_format == InputFormat::OpenAiJson
                        && body["messages"].is_array()
                        && (body["input"].is_array() || body["input"].is_string()) =>
                    {
                        (Vec::new(), true)
                    }
                    None => (
                        crate::provider_media::passthrough(&body, declared_format),
                        false,
                    ),
                },
                _ => (Vec::new(), true),
            }
        }
        _ => (
            json.as_ref().map_or_else(Vec::new, |body| match path {
                CompressionPath::ProviderBaseline {
                    openai_responses: Some(responses),
                    ..
                } => crate::provider_media::openai_passthrough(body, responses),
                _ => crate::provider_media::passthrough(body, input.format),
            }),
            false,
        ),
    };
    let preserve_media = !passthrough.is_empty();
    // A text counter can size the envelope but cannot certify the provider's media tokens.
    estimator_info.is_exact &= !preserve_media && !media_inspection_incomplete;
    let reserved_target = model.and_then(|model| model.reserved_input_target(policy));
    let adjusted = reserved_target
        .filter(|target| Some(*target) != policy.target_tokens)
        .map(|target| {
            let mut adjusted = policy.clone();
            adjusted.target_tokens = Some(target);
            adjusted
        });
    let policy = adjusted.as_ref().unwrap_or(policy);
    let original_tokens = if timed_toon {
        // A timed codec cannot prove non-growth if its original count is unavailable.
        if deadline.expired() {
            return Err(toon_deadline_error());
        }
        deadline
            .count_candidate(estimator, &input.bytes)
            .ok_or_else(toon_deadline_error)?
    } else {
        estimator.count_bytes(&input.bytes)
    };
    let implicit_store = !protect_workflow
        && policy.fidelity.is_none()
        && policy.pruning_enabled()
        && input.format == InputFormat::Json
        && original_tokens >= policy.thresholds.min_unit_tokens
        && original_tokens >= policy.thresholds.min_lossy_tokens
        && !deadline.expired()
        && (policy.thresholds.min_items == 0
            || json.as_ref().is_some_and(|value| {
                transforms::json_prune::has_prunable_array(
                    value,
                    policy.thresholds.min_items,
                    &policy.lossy_preserve,
                )
            }));
    drop(json);
    // A hard miss or a refused codec must not leave an original for an unreleased payload.
    let defer_storage =
        policy.require_target || policy.encoding == crate::codec::OutputEncoding::Toon;
    let deferred_original = (defer_storage
        && !redact_only
        && !policy.preview
        && (policy.store_originals || implicit_store))
        .then(|| input.bytes.clone());
    let retrieval = if redact_only || defer_storage {
        None
    } else {
        maybe_store_originals(&input.bytes, implicit_store, policy, &deadline)
    };

    let format = input.format;
    let original_bytes = input.bytes.len();
    let mut output = apply_transforms(
        input,
        policy,
        estimator,
        estimator_info,
        original_tokens,
        retrieval,
        path,
        &deadline,
        reserved_target == Some(0),
        protect_workflow || preserve_media,
        planned_originals,
        publish_text_originals,
    )?;
    if !redact_only && !preserve_media {
        apply_output_encoding(
            &mut output,
            format,
            policy,
            estimator,
            original_bytes,
            &deadline,
        )?;
    }
    output.report.passthrough = passthrough;
    if let Some(original) = deferred_original
        && (!policy.require_target || output.report.meets_exact_target())
        && let Some(whole) = maybe_store_originals(&original, implicit_store, policy, &deadline)
    {
        merge_retrieval_report(&mut output.report.retrieval, whole);
    }
    if let Some(fidelity) = policy.fidelity {
        output.report.fidelity = Some(fidelity);
        output.report.schema_version = crate::report::FIDELITY_SCHEMA_VERSION.into();
    }
    output.report.feature_digest = Some(crate::features::snapshot(requested_policy).feature_digest);
    if protect_workflow {
        output.report.bypass = Some(BypassReport {
            reason: "workflow_tag".into(),
            source: "pipeline".into(),
        });
    }
    if deadline.reached.get() {
        note_deadline(&mut output.report);
    }
    Ok(output)
}

/// Record an optional-work deadline without replacing a specific bypass.
pub fn note_deadline(report: &mut CompressionReport) {
    if report.bypass.is_none() {
        report.bypass = Some(BypassReport {
            reason: "deadline".into(),
            source: "pipeline".into(),
        });
        report.warnings.push(Warning {
            code: WarningCode::SafetyDowngrade,
            severity: Severity::Warn,
            transform: None,
            message: "compression deadline reached; kept the last verified output".into(),
        });
    }
}

fn toon_deadline_error() -> TokenFoldError {
    TokenFoldError::InvalidInput(
        "TOON output could not be verified before the compression deadline; use JSON or increase the deadline".into(),
    )
}

fn toon_format_error() -> TokenFoldError {
    TokenFoldError::InvalidInput("TOON encoding is only valid for generic JSON input".into())
}

fn verify_toon_literals(
    original: &[u8],
    value: &Value,
    deadline: Option<&Deadline>,
) -> Result<(), TokenFoldError> {
    // Leave room for buffer growth between polls and for discarding unfinished output.
    let mut proof_clock = deadline.map(Deadline::json_tree_expired);
    let mut expired = || proof_clock.as_mut().is_some_and(|check| check());
    let decoded =
        crate::codec::toon_literal_json(value, deadline.is_some().then_some(&mut expired))?
            .ok_or_else(toon_deadline_error)?;
    let literals_match = safety::validated_json_matches_minified(original, &decoded, &mut expired);
    if expired() {
        return Err(toon_deadline_error());
    }
    if !literals_match {
        return Err(TokenFoldError::InvalidInput(
            "TOON cannot round-trip this JSON without changing its literals".into(),
        ));
    }
    Ok(())
}

fn apply_output_encoding(
    output: &mut CompressionOutput,
    format: InputFormat,
    policy: &CompressionPolicy,
    estimator: &dyn TokenEstimator,
    original_bytes: usize,
    deadline: &Deadline,
) -> Result<(), TokenFoldError> {
    use crate::codec::OutputEncoding;
    if policy.encoding == OutputEncoding::Toon {
        if format != InputFormat::Json {
            return Err(toon_format_error());
        }
        // Zero disables optional transforms, but still honors a mandatory codec.
        let timed = policy.deadline_ms.is_some_and(|ms| ms != 0);
        let mut expired = || timed && deadline.expired();
        let tokens_before = output.report.compressed_tokens;
        let (encoded, decoded) = crate::codec::encode_toon_verified(
            &output.bytes,
            Some(original_bytes),
            timed.then_some(&mut expired),
        )?
        .ok_or_else(toon_deadline_error)?;
        if policy.fidelity.is_some() {
            verify_toon_literals(&output.bytes, &decoded, timed.then_some(deadline))?;
        }
        let tokens_after = if timed {
            deadline
                .count_candidate(estimator, &encoded)
                .ok_or_else(toon_deadline_error)?
        } else {
            estimator.count_bytes(&encoded)
        };
        if tokens_after > output.report.original_tokens {
            return Err(TokenFoldError::InvalidInput(
                "TOON output would increase token count over the input; use JSON".into(),
            ));
        }
        let token_delta = tokens_after as i64 - tokens_before as i64;
        let mut encoding_warnings = Vec::new();
        if token_delta > 0 {
            let warning = Warning {
                code: WarningCode::OutputEncodingIncreased,
                severity: Severity::Warn,
                transform: None,
                message: format!("explicit TOON encoding increased output by {token_delta} tokens"),
            };
            output.report.warnings.push(warning.clone());
            encoding_warnings.push(warning);
        }
        output.bytes = encoded;
        output.report.output_encoding = "toon".to_string();
        output.report.compressed_tokens = tokens_after;
        output.report.saved_tokens = output.report.original_tokens.saturating_sub(tokens_after);
        output.report.savings_ratio = if output.report.original_tokens == 0 {
            0.0
        } else {
            output.report.saved_tokens as f64 / output.report.original_tokens as f64
        };
        output.report.savings_pct = output.report.savings_ratio * 100.0;
        output.report.encoding = Some(EncodingReport {
            codec: "toon".to_string(),
            version: "4.1".to_string(),
            roundtrip_verified: true,
            tokens_before,
            tokens_after,
            token_delta,
            warnings: encoding_warnings,
        });
        if let Some(budget) = &mut output.report.budget {
            budget.achieved_tokens = tokens_after;
            budget.status = budget_status(
                budget.target_tokens,
                budget.protected_floor,
                tokens_after,
                output.report.estimator.is_exact,
            );
        }
    } else {
        output.report.output_encoding = if format == InputFormat::Json {
            "json".to_string()
        } else {
            "native".to_string()
        };
    }
    Ok(())
}

pub(crate) fn budget_status(
    target: Option<usize>,
    floor: usize,
    achieved: usize,
    exact: bool,
) -> BudgetStatus {
    match target {
        None => BudgetStatus::NotRequested,
        Some(_) if !exact => BudgetStatus::BestEffort,
        Some(target) if target < floor => BudgetStatus::Unreachable,
        Some(target) if achieved <= target => BudgetStatus::Met,
        Some(_) => BudgetStatus::BestEffort,
    }
}

/// When `policy.store_originals` is set, persists the full pre-transform input to the
/// configured reversible evidence store under its SHA-256 hash, unless it contains
/// secret-shaped content. Any storage failure is reported as `skipped_original_bytes`.
fn maybe_store_originals(
    input_bytes: &[u8],
    implicit_store: bool,
    policy: &CompressionPolicy,
    deadline: &Deadline,
) -> Option<RetrievalReport> {
    // A preview (`tokenfold inspect` / `compress --dry-run`) must never write anything real to
    // disk, no matter what store_originals/lossy say -- report nothing rather than either a
    // fake success or a misleading "skipped" (which would otherwise read as "we tried and
    // couldn't", not "we deliberately didn't try").
    if policy.preview {
        return None;
    }
    // A pruning run may need the full pre-transform input. An inapplicable
    // pruning request does not authorize that write; explicit storage still does.
    if (!policy.store_originals && !implicit_store) || deadline.expired() {
        return None;
    }
    let ttl_seconds = policy
        .retrieval_ttl_seconds
        .unwrap_or(retrieval_store::DEFAULT_TTL_SECONDS);
    let skipped = || RetrievalReport {
        store_namespace: policy.retrieval_namespace.clone(),
        hash_algorithm: "sha256".to_string(),
        marker_count: 0,
        ttl_seconds: None,
        persisted_original_bytes: 0,
        skipped_original_bytes: input_bytes.len(),
    };
    let store = policy.open_retrieval_store();
    if deadline.expired() {
        return None;
    }
    let Ok(store) = store else {
        return Some(skipped());
    };
    let stored = store.store_batch_within_until(
        &[(input_bytes, &policy.retrieval_namespace, Some(ttl_seconds))],
        policy.retrieval_max_store_bytes,
        || deadline.expired(),
    );
    deadline.expired();
    match stored {
        Ok(Some(_)) => Some(RetrievalReport {
            store_namespace: policy.retrieval_namespace.clone(),
            hash_algorithm: "sha256".to_string(),
            marker_count: 1,
            ttl_seconds: Some(ttl_seconds),
            persisted_original_bytes: input_bytes.len(),
            skipped_original_bytes: 0,
        }),
        Ok(None) => None,
        Err(_) => Some(skipped()),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_transforms(
    input: CompressionInput,
    policy: &CompressionPolicy,
    estimator: &dyn TokenEstimator,
    estimator_info: EstimatorInfo,
    original_tokens: usize,
    retrieval: Option<RetrievalReport>,
    path: CompressionPath,
    deadline: &Deadline,
    reserve_exhausts_context: bool,
    protect_workflow: bool,
    mut planned_originals: Option<&mut Vec<transforms::json_prune::DroppedItem>>,
    publish_text_originals: bool,
) -> Result<CompressionOutput, TokenFoldError> {
    let target = policy.target_tokens;
    let mut warnings = Vec::new();
    let mut transform_reports = Vec::new();
    if !estimator_info.is_exact {
        warnings.push(estimated_budget_warning(&estimator_info));
    }

    // Step 1: secret_redaction — mandatory, always first, cannot be disabled via `disabled`
    // (CompressionPolicyBuilder::build rejects that).
    let check_envelope = match path {
        CompressionPath::RedactOnly { check_json, .. } => check_json,
        CompressionPath::ProviderBaseline { .. } => true,
        _ => {
            policy.deadline_ms.is_some()
                || matches!(
                    input.format,
                    InputFormat::Json | InputFormat::OpenAiJson | InputFormat::AnthropicJson
                )
        }
    };
    let (outcome, tokens_after) = verify_payload_redaction(
        &input.bytes,
        transforms::redaction::redact_payload(&input.bytes, false),
        check_envelope,
        estimator,
        original_tokens,
    )?;
    warnings.push(Warning {
        code: WarningCode::UnredactedContentPossible,
        severity: Severity::Info,
        transform: Some(modes::REDACTION_ID.to_string()),
        message: "redaction is best-effort; it is not a guarantee that no secret survives"
            .to_string(),
    });
    transform_reports.push(TransformReport {
        id: modes::REDACTION_ID.to_string(),
        version: modes::REDACTION_VERSION.to_string(),
        tokens_before: original_tokens,
        tokens_after,
        saved_tokens: original_tokens.saturating_sub(tokens_after),
        savings_ratio: ratio(original_tokens, tokens_after),
        elapsed_micros: None,
        status: if outcome.redacted_count > 0 {
            TransformStatus::Applied
        } else {
            TransformStatus::NoOp
        },
        skipped_reason: None,
        warnings: Vec::new(),
    });
    let redacted = outcome.redacted_count != 0;
    let mut bytes = outcome.bytes;
    // Status listings and workflow units bypass compressors, not mandatory redaction.
    let preserve_output = matches!(path, CompressionPath::RedactOnly { .. })
        || protect_workflow
        || crate::router::is_git_status_input(&input);
    // Protected content is computed against the POST-redaction view: redaction may
    // legitimately alter protected content that itself contained a secret, so later
    // transforms are held to "survives redaction", not "survives the original bytes".
    // Core has no provider wire spans; only the adapter can rewrite outside a frozen prefix.
    let provider_baseline = matches!(path, CompressionPath::ProviderBaseline { .. })
        || (policy.role_policy.frozen_prefix_messages != 0
            && matches!(
                input.format,
                InputFormat::OpenAiJson | InputFormat::AnthropicJson
            ));
    let protected = if preserve_output {
        Vec::new()
    } else {
        protected_segments_for_provider(&bytes, input.format, policy, provider_baseline)
    };
    let floor = if preserve_output {
        tokens_after
    } else {
        estimator.count_bytes(&protected.concat())
    };
    // A provider envelope requires at least one token even without protected text.
    let floor = if reserve_exhausts_context {
        floor.max(1)
    } else {
        floor
    };
    let mut current_tokens = tokens_after;
    let budget_report = |achieved_tokens, exact| BudgetReport {
        status: if reserve_exhausts_context {
            BudgetStatus::Unreachable
        } else {
            budget_status(target, floor, achieved_tokens, exact)
        },
        target_tokens: target,
        protected_floor: floor,
        achieved_tokens,
    };

    if let Some(t) = target
        && t < floor
        && (estimator_info.is_exact || reserve_exhausts_context)
    {
        warnings.push(Warning {
            code: WarningCode::UnreachableTarget,
            severity: Severity::Warn,
            transform: None,
            message: format!("target {t} tokens is below the protected floor of {floor} tokens"),
        });
    }
    if preserve_output
        || provider_baseline
        || original_tokens < policy.thresholds.min_unit_tokens
        || target.is_some_and(|t| t < floor)
        || deadline.expired()
    {
        let mut report = CompressionReport::new(
            original_tokens,
            current_tokens,
            estimator_info,
            if bytes == input.bytes {
                Status::Passthrough
            } else {
                Status::Compressed
            },
            mode_label(policy.preset).to_string(),
            format_label(input.format).to_string(),
            task_scope_label(policy.task_scope).to_string(),
            transform_reports,
            warnings,
        );
        report.budget = Some(budget_report(current_tokens, report.estimator.is_exact));
        report.retrieval = retrieval;
        return Ok(CompressionOutput { bytes, report });
    }

    // Step 2: preset-matrix-selected transforms, in canonical order, stopping early once the
    // target is met (the pipeline's "early exit" rule).
    //
    // Defer JSON folds and dictionaries until pruning sees the original shape. Each can
    // restructure an eligible array, which can silently move a user's `--lossy-preserve` path to
    // a different array path than the one they named (a real, reproduced gap: preserving
    // `"items"` did nothing once `json_field_fold` had already turned it into per-field
    // sub-arrays), and can just as easily confuse json_prune's own per-item structural scoring on
    // the restructured shape.
    //
    // Deferred, NOT disabled: the conflict only exists when pruning actually happens. A round-5
    // external review measured what unconditional disabling cost -- a `--lossy-ratio 0.25` run
    // over a fixture where pruning turned out to be a no-op emitted 1,834 bytes against plain
    // lossless's 644, ~3x WORSE while dropping nothing at all, because the two transforms that
    // would have done the real work had been switched off for a stage that never ran. So they are
    // held back here and replayed below through the identical gates whenever the lossy stage ends
    // up NoOp/Skipped/RolledBack.
    let lossy_size_allowed = original_tokens >= policy.thresholds.min_lossy_tokens;
    let prune = policy.pruning_enabled() && lossy_size_allowed;
    let defer_for_lossy = |entry: &ModeEntry| {
        prune
            && matches!(
                entry.transform_id,
                TransformId::JsonFieldFold
                    | TransformId::JsonValueDict
                    | TransformId::ScalarArrayFold
            )
    };
    let entries = modes::pipeline_for(
        policy.preset,
        policy.task_scope,
        input.format,
        policy.experimental,
        &policy.enable,
        &policy.disabled,
    );
    let mut deferred: Vec<&ModeEntry> = Vec::new();
    let mut code = None;
    let mut shell_size_allowed = None;
    let shell = input.format == InputFormat::CommandOutput
        || matches!(path, CompressionPath::Detect(InputFormat::CommandOutput, _));
    for entry in entries {
        if !entry.allows_representation(policy.representation) {
            continue;
        }
        if deadline.expired() {
            break;
        }
        let lossy_text = entry.lossy_text();
        if !entry.allows_fidelity(policy.fidelity) {
            transform_reports.push(skipped(
                entry,
                current_tokens,
                SkippedReason::DisabledByUser,
            ));
            continue;
        }
        if lossy_text
            && (!lossy_size_allowed
                || (shell
                    && !*shell_size_allowed
                        .get_or_insert_with(|| policy.thresholds.shell_size_allowed(&input.bytes))))
        {
            transform_reports.push(skipped(
                entry,
                current_tokens,
                SkippedReason::DisabledByUser,
            ));
            continue;
        }
        if lossy_text
            && *code.get_or_insert_with(|| {
                matches!(
                    crate::router::detect(&input.bytes),
                    crate::router::ContentKind::Code(_)
                )
            })
        {
            transform_reports.push(skipped(
                entry,
                current_tokens,
                SkippedReason::NotApplicableToFormat,
            ));
            continue;
        }
        if defer_for_lossy(entry) {
            deferred.push(entry);
            continue;
        }
        run_transform_entry(
            entry,
            policy,
            input.format,
            estimator,
            &protected,
            target,
            &mut bytes,
            &mut current_tokens,
            &mut transform_reports,
            &mut warnings,
            deadline,
        );
    }

    // Terminal, opt-in lossy stage — strictly after the lossless loop above and its own safety
    // gates, never gated by `modes.rs`/`ALL_ENTRIES`. `retrieval` may already hold the
    // whole-payload evidence-store report computed up front; lossy's own per-item stores merge
    // into it rather than replacing it.
    //
    // Both branches are computed and the better one adopted. Merely deferring the two array-
    // restructuring transforms past the lossy stage (rather than disabling them outright) fixes
    // only the case where pruning turns out to be a no-op; it does NOT cover a prune that
    // succeeds and is still beaten by folding. That case is real and was measured: 30 identical
    // large rows fold/dictionary down to 1,186 bytes, while a successful `--lossy-ratio 0.25`
    // prune of the same document emits 7,589 — 6.4x worse, with four items genuinely dropped.
    // Accepting data loss is only ever justified by an output the lossless pipeline could not
    // produce, so the lossless branch is what the lossy branch has to beat.
    let mut retrieval = retrieval;
    let mut lossy_applied = false;
    let mut committed_pruning = None;
    // Direct local commands can commit their own evidence. Provider unit callers using the
    // owning request estimator must propose through plan_sdk_pruning instead.
    let direct_text = publish_text_originals
        && input.bytes.len() <= crate::sdk::MAX_RESTORE_BYTES
        && !policy.enable.is_empty()
        && policy.fidelity == Some(Fidelity::Reversible)
        && !policy.preview
        && policy.encoding == crate::codec::OutputEncoding::Json;
    let text_plan = if (planned_originals.is_some() || direct_text)
        && (policy.text_selection_enabled()
            || policy.record_selection_enabled()
            || policy.search_selection_enabled()
            || policy.log_selection_enabled()
            || policy.structured_text_enabled()
            || policy.terminal_elision_enabled()
            || policy.mixed_selection_enabled()
            || policy.diff_selection_enabled())
        && matches!(input.format, InputFormat::PlainText | InputFormat::CommandOutput | InputFormat::GitDiff)
        // Originals must reconstruct the byte stream the caller supplied, not an earlier rewrite.
        && !redacted
        && lossy_size_allowed
        && target.is_none_or(|target| current_tokens > target)
        // The unified-diff planner keeps every protected header in its exact inline spans.
        && (protected.is_empty() || input.format == InputFormat::GitDiff)
        && policy.preserve_patterns.is_none()
        && !deadline.expired()
        && let Ok(text) = std::str::from_utf8(&input.bytes)
    {
        let query = policy
            .prose_query()
            .map_or("", crate::relevance::PruningQuery::as_str);
        let budget = (text.len() as f64 * policy.lossy_ratio) as usize;
        // Target-driven JSON pruning has no fixed ratio; structured text still needs a visible budget.
        let structured_budget = if policy
            .pruning
            .as_ref()
            .is_some_and(|p| p.keep_ratio.is_none())
        {
            (text.len() as f64 * 0.3) as usize
        } else {
            budget
        };
        let admit = |plan: transforms::text_select::ReversibleTextPlan| {
            let count = deadline.count_candidate(estimator, &plan.wire)?;
            let strategy = plan.originals.first()?.producer.strategy();
            (count < current_tokens).then_some((plan, count, strategy))
        };
        let kind = crate::router::detect(&input.bytes);
        let mixed = if input.format != InputFormat::GitDiff
            && policy.mixed_selection_enabled()
            && (!(shell || kind == crate::router::ContentKind::BuildLog)
                || *shell_size_allowed
                    .get_or_insert_with(|| policy.thresholds.shell_size_allowed(&input.bytes)))
        {
            transforms::mixed::plan_selection(
                text,
                query,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(&admit)
        } else {
            None
        };
        if mixed.is_some() {
            mixed
        } else if input.format == InputFormat::CommandOutput && policy.terminal_elision_enabled() {
            transforms::terminal::plan_elision(
                text,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(&admit)
        } else if input.format == InputFormat::GitDiff && policy.diff_selection_enabled() {
            transforms::diff::plan_selection(
                text,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(admit)
        } else if input.format != InputFormat::GitDiff
            && kind == crate::router::ContentKind::BuildLog
            && policy.log_selection_enabled()
        {
            transforms::log_select::plan_selection(
                text,
                query,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(admit)
        } else if input.format == InputFormat::PlainText
            && kind == crate::router::ContentKind::Table
            && policy.table_selection_enabled()
        {
            transforms::table::plan_selection(
                text,
                query,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(admit)
        } else if input.format == InputFormat::PlainText
            && kind == crate::router::ContentKind::Html
            && policy.html_extraction_enabled()
        {
            #[cfg(feature = "html")]
            {
                transforms::html::plan_selection(
                    text,
                    query,
                    structured_budget,
                    &policy.retrieval_namespace,
                    policy.pruning_max_items,
                    || deadline.expired(),
                )
                .and_then(admit)
            }
            #[cfg(not(feature = "html"))]
            {
                None
            }
        } else if input.format == InputFormat::PlainText
            && kind == crate::router::ContentKind::Config
            && policy.config_compact_enabled()
        {
            transforms::config::plan_selection(
                text,
                query,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(admit)
        } else if input.format == InputFormat::PlainText
            && kind == crate::router::ContentKind::Search
            && policy.search_selection_enabled()
        {
            transforms::search::plan_selection(
                text,
                query,
                structured_budget,
                &policy.retrieval_namespace,
                policy.pruning_max_items,
                || deadline.expired(),
            )
            .and_then(admit)
        } else if input.format == InputFormat::PlainText
            && bytes == input.bytes
            && kind == crate::router::ContentKind::Prose
        {
            policy
                .text_selection_enabled()
                .then(|| {
                    let baseline = transforms::text_select::plan_reversible_checked(
                        text,
                        query,
                        budget,
                        &policy.retrieval_namespace,
                        &|| deadline.expired(),
                    )
                    .and_then(&admit);
                    // Selection is an alternate ordering, never permission to spend
                    // more tokens than the existing reversible prose candidate.
                    if let Some(scorer) = &policy.prose_scorer
                        && let Some(plan) = transforms::text_select::plan_ranked_checked(
                            text,
                            query,
                            budget,
                            &policy.retrieval_namespace,
                            &|| deadline.expired(),
                            scorer.0.as_ref(),
                        )
                        && let Some(candidate) = admit(plan)
                        && baseline.as_ref().is_none_or(|old| candidate.1 <= old.1)
                    {
                        return Some(candidate);
                    }
                    baseline
                })
                .flatten()
                .or_else(|| {
                    (policy.record_selection_enabled() && !deadline.expired())
                        .then(|| {
                            transforms::record_select::plan_reversible(
                                text,
                                query,
                                budget,
                                &policy.retrieval_namespace,
                                &|| deadline.expired(),
                            )
                        })
                        .flatten()
                        .and_then(admit)
                })
        } else {
            None
        }
    } else {
        None
    };
    let text_plan = text_plan.filter(|(plan, count, strategy)| {
        if planned_originals.is_some() {
            true
        } else if direct_text
            && policy.enable.contains(&strategy.id)
            && (!policy.require_target
                || budget_report(*count, estimator_info.is_exact).status == BudgetStatus::Met)
        {
            publish_originals(&plan.originals, policy, deadline).is_some_and(|published| {
                merge_retrieval_report(&mut retrieval, published);
                true
            })
        } else {
            false
        }
    });
    let text_selected = text_plan.is_some();
    if !text_selected && policy.pruning_enabled() && !lossy_size_allowed && !deadline.expired() {
        transform_reports.push(skipped_at(
            transforms::json_prune::TRANSFORM_ID,
            transforms::json_prune::TRANSFORM_VERSION,
            current_tokens,
            SkippedReason::DisabledByUser,
        ));
    }
    if let Some((plan, count, strategy)) = text_plan {
        transform_reports.push(TransformReport {
            id: strategy.id,
            version: strategy.version,
            tokens_before: current_tokens,
            tokens_after: count,
            saved_tokens: current_tokens - count,
            savings_ratio: ratio(current_tokens, count),
            elapsed_micros: None,
            status: TransformStatus::Applied,
            skipped_reason: None,
            warnings: Vec::new(),
        });
        if let Some(originals) = planned_originals.as_deref_mut() {
            originals.extend(plan.originals);
        }
        bytes = plan.wire;
        current_tokens = count;
        lossy_applied = true;
    } else if prune && !deadline.expired() {
        let mut protected_rows = false;
        // The lossless branch, computed on a clone: exactly what a run without `--lossy` would
        // have emitted from this point on.
        let mut lossless_bytes = bytes.clone();
        let mut lossless_tokens = current_tokens;
        let mut lossless_reports = Vec::new();
        let mut lossless_warnings = Vec::new();
        for entry in &deferred {
            if deadline.expired() {
                break;
            }
            run_transform_entry(
                entry,
                policy,
                input.format,
                estimator,
                &protected,
                target,
                &mut lossless_bytes,
                &mut lossless_tokens,
                &mut lossless_reports,
                &mut lossless_warnings,
                deadline,
            );
        }

        // The "early exit" rule applies to the lossy stage too, and it is where the
        // rule matters most: every other transform is checked against the target before it runs
        // (`run_transform_entry`), but this one used to run unconditionally, so a target the
        // LOSSLESS pipeline could already hit still cost the caller real data. Measured: with
        // `--target-tokens 1462`, which `json_minify` alone reaches, `json_prune` ran anyway and
        // replaced 17 items with markers. The bar is the lossless branch's own result, not
        // `current_tokens` — if compression without data loss meets the target, data loss is never
        // warranted, whichever deferred transform got it there.
        let target_met_losslessly = target.is_some_and(|t| lossless_tokens <= t);
        if deadline.expired() {
            // Retain the last verified output of the lossless branch below.
        } else if target_met_losslessly {
            transform_reports.push(skipped_at(
                transforms::json_prune::TRANSFORM_ID,
                transforms::json_prune::TRANSFORM_VERSION,
                current_tokens,
                SkippedReason::TargetAlreadyMet,
            ));
        } else {
            let (new_bytes, new_tokens, lossy_report) = apply_lossy_reduction(
                &bytes,
                current_tokens,
                lossless_tokens,
                policy,
                input.format,
                estimator,
                &protected,
                &mut retrieval,
                &mut committed_pruning,
                target,
                deadline,
                planned_originals.as_deref_mut(),
            )?;
            lossy_applied = lossy_report.status == TransformStatus::Applied;
            protected_rows = lossy_report
                .warnings
                .iter()
                .any(Warning::is_row_preservation);
            if protected_rows {
                warnings.push(Warning::row_preservation());
            }
            if lossy_applied {
                bytes = new_bytes;
                current_tokens = new_tokens;
            }
            transform_reports.push(lossy_report);
        }

        if lossy_applied || protected_rows {
            // Keep marker-bearing and pattern-protected arrays in their current inline shape;
            // a deferred fold must not hide either behind a different representation.
            for entry in deferred {
                transform_reports.push(skipped(
                    entry,
                    current_tokens,
                    SkippedReason::IncompatibleWithLossy,
                ));
            }
        } else {
            // Pruning was skipped, was a no-op, was rolled back, or simply lost to folding: take
            // the lossless branch wholesale, reports and all, so `--lossy` is never worse than
            // omitting it.
            bytes = lossless_bytes;
            current_tokens = lossless_tokens;
            transform_reports.extend(lossless_reports);
            warnings.extend(lossless_warnings);
        }
    }

    let mut offloaded = false;
    if input.format == InputFormat::Json
        && policy.encoding == crate::codec::OutputEncoding::Json
        && policy.representation != Some(Representation::Folded)
        && lossy_size_allowed
        && target.is_none_or(|target| current_tokens > target)
        && protected.is_empty()
        && policy.lossy_preserve.is_empty()
        && policy.preserve_patterns.is_none()
    {
        for numeric_summary in [true, false] {
            let enabled = if numeric_summary {
                policy.numeric_summary_enabled()
                    && committed_pruning.is_none()
                    && input.bytes.len() <= crate::sdk::MAX_RESTORE_BYTES
            } else {
                policy.large_string_offload_enabled()
                    && bytes.len() >= transforms::json_string_offload::MIN_LEAF_BYTES
            };
            if !enabled || deadline.expired() {
                continue;
            }
            let expired = || deadline.expired();
            let Ok(Some(value)) = crate::safety::parse_unambiguous_json_checked(&bytes, expired)
            else {
                break;
            };
            // A prior row-pruning proposal already proved the input and supplied its markers.
            if committed_pruning.is_none()
                && !safe_to_prune_typed_json(&input.bytes, &value, expired)
            {
                break;
            }
            let proposal = if numeric_summary {
                transforms::json_numeric_summary::plan(
                    value,
                    policy.thresholds.min_items,
                    bytes.len(),
                    &policy.retrieval_namespace,
                    &expired,
                )
            } else {
                transforms::json_string_offload::plan(
                    value,
                    policy
                        .prose_query()
                        .filter(|_| policy.text_selection_enabled())
                        .map(|query| query.as_str()),
                    policy.lossy_ratio,
                    &policy.retrieval_namespace,
                    &expired,
                )
            };
            let Some((candidate, dropped)) =
                proposal.filter(|(candidate, _)| candidate.len() < bytes.len())
            else {
                continue;
            };
            let Some(count) = deadline
                .count_candidate(estimator, &candidate)
                .filter(|&n| n < current_tokens)
            else {
                continue;
            };
            let (id, version) = if numeric_summary {
                (
                    transforms::json_numeric_summary::ID,
                    transforms::json_numeric_summary::VERSION,
                )
            } else {
                (
                    transforms::json_string_offload::TRANSFORM_ID,
                    transforms::json_string_offload::TRANSFORM_VERSION,
                )
            };
            let admitted = match planned_originals.as_deref_mut() {
                Some(originals) => {
                    originals.extend(dropped);
                    true
                }
                None if policy.preview => true,
                None if !policy.require_target
                    || budget_report(count, estimator_info.is_exact).status
                        == BudgetStatus::Met =>
                {
                    publish_originals(&dropped, policy, deadline).is_some_and(|published| {
                        merge_retrieval_report(&mut retrieval, published);
                        true
                    })
                }
                None => false,
            };
            if admitted {
                transform_reports.push(TransformReport {
                    id: id.into(),
                    version: version.into(),
                    tokens_before: current_tokens,
                    tokens_after: count,
                    saved_tokens: current_tokens - count,
                    savings_ratio: ratio(current_tokens, count),
                    elapsed_micros: None,
                    status: TransformStatus::Applied,
                    skipped_reason: None,
                    warnings: Vec::new(),
                });
                bytes = candidate;
                current_tokens = count;
                lossy_applied = true;
                offloaded = true;
                break;
            }
        }
    }

    let status = if bytes == input.bytes {
        Status::Passthrough
    } else {
        Status::Compressed
    };

    let mut report = CompressionReport::new(
        original_tokens,
        current_tokens,
        estimator_info,
        status,
        mode_label(policy.preset).to_string(),
        format_label(input.format).to_string(),
        task_scope_label(policy.task_scope).to_string(),
        transform_reports,
        warnings,
    );
    report.budget = Some(budget_report(current_tokens, report.estimator.is_exact));
    // The `quality` presence rule: `None` iff no lossy transform ran, `Some` with a
    // `validated_ratio_band: None` / metrics-absent body when one did but no fidelity-gate data
    // was baked in at build time. Phase 1 is exactly that second case — there is no baked gate
    // for `json_prune` yet — so the honest report is "a lossy transform ran, and nothing here has
    // been validated", never a fabricated retention number and never a silent `None` that makes a
    // pruned payload indistinguishable from a lossless one.
    if lossy_applied {
        report.quality = Some(QualityReport {
            eval_profile_id: "unvalidated".to_string(),
            task_scope: task_scope_label(policy.task_scope).to_string(),
            validated_ratio_band: None,
            quality_retention: None,
            contrastive_failure_rate: None,
            gate_passed: false,
        });
    }
    report.retrieval = retrieval;
    report.pruning = committed_pruning.or_else(|| {
        (!text_selected && !offloaded && policy.pruning_enabled() && !deadline.expired()).then(
            || {
                let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                pruning_report(policy, count_array_slots(&value), 0, false)
            },
        )
    });
    Ok(CompressionOutput { bytes, report })
}

fn count_array_slots(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.values().map(count_array_slots).sum(),
        Value::Array(items) => items.len() + items.iter().map(count_array_slots).sum::<usize>(),
        _ => 0,
    }
}

fn publish_originals(
    dropped: &[transforms::json_prune::DroppedItem],
    policy: &CompressionPolicy,
    deadline: &Deadline,
) -> Option<RetrievalReport> {
    if deadline.expired() {
        return None;
    }
    let store = policy.open_retrieval_store().ok()?;
    let namespace = policy.retrieval_namespace.as_str();
    let ttl = policy
        .retrieval_ttl_seconds
        .unwrap_or(retrieval_store::DEFAULT_TTL_SECONDS);
    let entries: Vec<_> = dropped
        .iter()
        .map(|item| (item.bytes.as_slice(), namespace, Some(ttl)))
        .collect();
    store
        .store_batch_with_entry_strategies_until(
            &entries,
            policy.retrieval_max_store_bytes(),
            |index| Some(dropped[index].producer.strategy()),
            || deadline.expired(),
        )
        .ok()??;
    Some(RetrievalReport {
        store_namespace: namespace.into(),
        hash_algorithm: "sha256".into(),
        marker_count: entries.len(),
        ttl_seconds: Some(ttl),
        persisted_original_bytes: dropped.iter().map(|item| item.bytes.len()).sum(),
        skipped_original_bytes: 0,
    })
}

fn merge_retrieval_report(current: &mut Option<RetrievalReport>, additional: RetrievalReport) {
    if let Some(current) = current {
        current.marker_count += additional.marker_count;
        current.persisted_original_bytes += additional.persisted_original_bytes;
        current.skipped_original_bytes += additional.skipped_original_bytes;
        current.ttl_seconds = current.ttl_seconds.or(additional.ttl_seconds);
    } else {
        *current = Some(additional);
    }
}

fn pruning_report(
    policy: &CompressionPolicy,
    candidate_items: usize,
    pruned_items: usize,
    applied: bool,
) -> PruningReport {
    PruningReport {
        requested: true,
        applied,
        preview: policy.preview,
        candidate_items,
        retained_items: candidate_items.saturating_sub(pruned_items),
        pruned_items,
        evidence_refs: if policy.preview || policy.fidelity == Some(Fidelity::Lossy) {
            0
        } else {
            pruned_items
        },
        preserve_paths: policy.lossy_preserve.clone(),
    }
}

/// Explicit generic JSON cannot grant permission to prune provider turns or existing frames.
fn safe_to_prune_typed_json(
    bytes: &[u8],
    value: &Value,
    mut expired: impl FnMut() -> bool,
) -> bool {
    if expired()
        || value["messages"].is_array()
        || ((value["input"].is_string() || value["input"].is_array())
            && (value["model"].is_string()
                || value.get("previous_response_id").is_some()
                || value.get("conversation").is_some()))
        || value["contents"].as_array().is_some_and(|turns| {
            turns
                .iter()
                .any(|turn| expired() || turn["parts"].is_array())
        })
        || value["input"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                expired()
                    || item["role"].is_string()
                    || matches!(
                        item["type"].as_str(),
                        Some(
                            "message"
                                | "item_reference"
                                | "reasoning"
                                | "function_call"
                                | "function_call_output"
                                | "custom_tool_call"
                                | "custom_tool_call_output"
                        )
                    )
            })
        })
        || crate::codec::contains_folded_frame_checked(value, &mut expired) != Some(false)
        || retrieval_store::contains_inline_marker_checked(bytes, &mut expired) != Some(false)
    {
        return false;
    }
    transforms::json::write_json_limited_checked(value, bytes.len(), &mut expired).is_ok_and(
        |parsed| {
            parsed.is_some_and(|parsed| {
                safety::validated_json_matches_minified(bytes, &parsed, expired)
            })
        },
    )
}

/// One iteration of the preset-matrix transform loop: budget early-exit, run, regression check,
/// preset ratio cap, safety validation, and the matching `TransformReport`. Extracted so the
/// deferred lossy-safe entries (see `apply_transforms`) replay through the exact same gates
/// instead of a second copy that could drift from this one.
#[allow(clippy::too_many_arguments)]
fn run_transform_entry(
    entry: &ModeEntry,
    policy: &CompressionPolicy,
    format: InputFormat,
    estimator: &dyn TokenEstimator,
    protected: &[Vec<u8>],
    target: Option<usize>,
    bytes: &mut Vec<u8>,
    current_tokens: &mut usize,
    transform_reports: &mut Vec<TransformReport>,
    warnings: &mut Vec<Warning>,
    deadline: &Deadline,
) {
    if deadline.expired() {
        return;
    }
    if let Some(t) = target
        && *current_tokens <= t
    {
        transform_reports.push(skipped(
            entry,
            *current_tokens,
            SkippedReason::TargetAlreadyMet,
        ));
        return;
    }

    let tokens_before = *current_tokens;
    let max_ratio = entry.max_ratio_for(policy.preset);

    let candidate = apply_single_transform(entry.transform_id, bytes, policy, deadline);
    if deadline.expired() {
        transform_reports.push(rolled_back(entry, tokens_before));
        return;
    }
    let candidate = match candidate {
        Ok(candidate) => candidate,
        Err(_) => {
            transform_reports.push(skipped(
                entry,
                tokens_before,
                SkippedReason::NotApplicableToFormat,
            ));
            return;
        }
    };
    if candidate.len() > bytes.len() {
        transform_reports.push(rolled_back(entry, tokens_before));
        warnings.push(byte_growth_warning(entry.transform_id.as_str()));
        return;
    }

    let candidate_count = if candidate == *bytes {
        (!deadline.expired()).then_some(tokens_before)
    } else {
        deadline.count_candidate(estimator, &candidate)
    };
    let Some(tokens_after_candidate) = candidate_count else {
        transform_reports.push(rolled_back(entry, tokens_before));
        if !deadline.expired() {
            warnings.push(uncounted_candidate_warning(entry.transform_id.as_str()));
        }
        return;
    };
    if tokens_after_candidate > tokens_before {
        // A genuine regression: never adopt a transform that costs more tokens than it saves.
        transform_reports.push(skipped(
            entry,
            tokens_before,
            SkippedReason::WouldIncreaseTokens,
        ));
        return;
    }
    if tokens_after_candidate == tokens_before {
        // The transform ran (unlike the cases above/below, which never call it) but had no
        // measurable effect — that's NoOp, not Skipped, per the TransformStatus contract.
        transform_reports.push(TransformReport {
            id: entry.transform_id.as_str().to_string(),
            version: entry.version.to_string(),
            tokens_before,
            tokens_after: tokens_before,
            saved_tokens: 0,
            savings_ratio: 0.0,
            elapsed_micros: None,
            status: TransformStatus::NoOp,
            skipped_reason: None,
            warnings: Vec::new(),
        });
        return;
    }
    let ratio_used = 1.0 - (tokens_after_candidate as f64 / tokens_before.max(1) as f64);
    if ratio_used > max_ratio {
        transform_reports.push(skipped(
            entry,
            tokens_before,
            SkippedReason::NotEnabledInMode,
        ));
        return;
    }

    let safe = validate_safety(
        entry.transform_id,
        format,
        bytes,
        &candidate,
        protected,
        deadline,
        policy.representation,
    );
    if deadline.expired() {
        transform_reports.push(rolled_back(entry, tokens_before));
        return;
    }
    if !safe {
        transform_reports.push(rolled_back(entry, tokens_before));
        warnings.push(safety_downgrade_warning(entry.transform_id.as_str()));
        return;
    }

    *bytes = candidate;
    *current_tokens = tokens_after_candidate;
    transform_reports.push(TransformReport {
        id: entry.transform_id.as_str().to_string(),
        version: entry.version.to_string(),
        tokens_before,
        tokens_after: *current_tokens,
        saved_tokens: tokens_before.saturating_sub(*current_tokens),
        savings_ratio: ratio(tokens_before, *current_tokens),
        elapsed_micros: None,
        status: TransformStatus::Applied,
        skipped_reason: None,
        warnings: Vec::new(),
    });
}

fn apply_single_transform(
    transform_id: TransformId,
    bytes: &[u8],
    policy: &CompressionPolicy,
    deadline: &Deadline,
) -> Result<Vec<u8>, String> {
    // The text decoder restores one frame; do not rewrite or wrap an existing native frame.
    if transforms::runs::is_frame(bytes) || bytes.starts_with(transforms::mixed::HEADER.as_bytes())
    {
        return Ok(bytes.to_vec());
    }
    match transform_id {
        TransformId::JsonMinify if deadline.clock.is_some() => {
            transforms::json::minify_json_checked(bytes, || deadline.expired())
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::JsonMinify => transforms::json::minify_json(bytes).map_err(|e| e.to_string()),
        TransformId::JsonFieldFold => {
            if policy.representation == Some(Representation::Folded) {
                use transforms::json_fold::{Columns, FIXED_ID};
                let layout = if policy.fidelity == Some(Fidelity::Lossless)
                    && policy.enable.iter().any(|id| id == FIXED_ID)
                    && !policy.disabled.iter().any(|id| id == FIXED_ID)
                {
                    Columns::Fixed
                } else {
                    Columns::Ordered
                };
                transforms::json_fold::fold_columns_checked(
                    bytes,
                    layout,
                    deadline.json_tree_expired(),
                )
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "compression deadline reached".into())
            } else if deadline.clock.is_some() {
                transforms::json_fold::fold_json_checked(bytes, deadline.json_tree_expired())
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "compression deadline reached".into())
            } else {
                transforms::json_fold::fold_json(bytes).map_err(|e| e.to_string())
            }
        }
        TransformId::ScalarArrayFold => {
            transforms::scalar_array::fold_checked(bytes, deadline.json_tree_expired())
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::JsonValueDict if deadline.clock.is_some() => {
            transforms::json_dict::dict_json_checked(bytes, deadline.json_tree_expired())
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::JsonValueDict => {
            transforms::json_dict::dict_json(bytes).map_err(|e| e.to_string())
        }
        TransformId::SchemaCompaction => {
            // ponytail: a fixed example cap for now; per-preset example counts are a future
            // config knob (schema compaction only requires the kept-example count be
            // controlled by preset config, not that distinct values ship per preset yet).
            if deadline.clock.is_some() {
                transforms::schema::compact_schema_checked(bytes, 1, deadline.json_tree_expired())
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "compression deadline reached".into())
            } else {
                transforms::schema::compact_schema(bytes, 1).map_err(|e| e.to_string())
            }
        }
        TransformId::SearchFold => {
            if crate::router::detect(bytes) != crate::router::ContentKind::Search {
                return Ok(bytes.to_vec());
            }
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            transforms::search::fold_checked(text, || deadline.expired())
                .map(String::into_bytes)
                .ok_or_else(|| "compression deadline reached".into())
        }
        id @ (TransformId::PathFold
        | TransformId::TableFold
        | TransformId::StanzaRuns
        | TransformId::LineRuns
        | TransformId::TerminalCleanup) => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            if id == TransformId::PathFold && policy.proxy_tool_folds() {
                return Ok(
                    transforms::dense_paths::fold_checked(text, || deadline.expired())
                        .map_or_else(|| bytes.to_vec(), String::into_bytes),
                );
            }
            if id == TransformId::TerminalCleanup && policy.proxy_tool_folds() {
                return Ok(
                    transforms::rust_diagnostics::fold_checked(text, || deadline.expired())
                        .or_else(|| transforms::pip::fold_pip_checked(text, || deadline.expired()))
                        .or_else(|| transforms::progress::fold_checked(text, || deadline.expired()))
                        .map_or_else(|| bytes.to_vec(), String::into_bytes),
                );
            }
            let counted = id == TransformId::LineRuns && policy.proxy_tool_folds();
            transforms::runs::fold_checked(text, id, policy.experimental || counted, || {
                deadline.expired()
            })
            .map(String::into_bytes)
            .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::MixedSections => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            let min_lines = if policy.preset == Preset::Aggressive {
                2
            } else {
                transforms::log_fold::MIN_LINES
            };
            transforms::mixed::fold_checked(
                text,
                policy.representation == Some(Representation::Folded),
                min_lines,
                || deadline.expired(),
            )
            .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::LogFieldFold => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            let min_lines = if policy.preset == Preset::Aggressive {
                2
            } else {
                transforms::log_fold::MIN_LINES
            };
            transforms::log_fold::fold_log_checked(text, min_lines, || deadline.expired())
                .map(String::into_bytes)
                .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::LogCompaction => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            transforms::logs::compact_checked(text, false, || deadline.expired())
                .map(String::into_bytes)
                .ok_or_else(|| "compression deadline reached".into())
        }
        TransformId::DiffCompaction => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            let keep_line_bodies = policy.task_scope != TaskScope::ChangeSummary;
            transforms::diff::compact_diff_checked(text, keep_line_bodies, || deadline.expired())
                .map(String::into_bytes)
                .ok_or_else(|| "compression deadline reached".into())
        }
    }
}

fn serialize_prune_candidate(
    value: &Value,
    expired: Option<impl FnMut() -> bool>,
) -> serde_json::Result<Option<Vec<u8>>> {
    match expired {
        Some(expired) => transforms::json::write_json_checked(value, expired),
        None => serde_json::to_vec(value).map(Some),
    }
}

/// Design doc §4: the terminal, opt-in lossy stage. Fail-closed — an item `transforms::json_prune`
/// proposed dropping is only actually removed if `RetrievalStore::store` returns `Ok` for it; a
/// store failure (including the secret-shaped-content refusal every call goes through
/// unconditionally) puts that item back rather than losing it silently. Always returns a
/// `TransformReport` (NoOp/Skipped/Applied), matching how every other transform is accounted for.
#[allow(clippy::too_many_arguments)]
fn apply_lossy_reduction(
    bytes: &[u8],
    tokens_before: usize,
    must_beat_tokens: usize,
    policy: &CompressionPolicy,
    format: InputFormat,
    estimator: &dyn TokenEstimator,
    protected: &[Vec<u8>],
    retrieval: &mut Option<RetrievalReport>,
    committed_pruning: &mut Option<PruningReport>,
    target: Option<usize>,
    deadline: &Deadline,
    planned_originals: Option<&mut Vec<transforms::json_prune::DroppedItem>>,
) -> Result<(Vec<u8>, usize, TransformReport), TokenFoldError> {
    use transforms::json_prune::{
        PruneAttempt, PruneCounter, PruneInput, QueryRanking, prune_with_counts,
    };

    let protected_rows = std::cell::Cell::new(false);
    let protection_warnings = || {
        protected_rows
            .get()
            .then(Warning::row_preservation)
            .into_iter()
            .collect::<Vec<_>>()
    };
    let noop = |status, reason| TransformReport {
        id: transforms::json_prune::TRANSFORM_ID.to_string(),
        version: transforms::json_prune::TRANSFORM_VERSION.to_string(),
        tokens_before,
        tokens_after: tokens_before,
        saved_tokens: 0,
        savings_ratio: 0.0,
        elapsed_micros: None,
        status,
        skipped_reason: reason,
        warnings: protection_warnings(),
    };
    let deadline_hit = || {
        (
            Vec::new(),
            tokens_before,
            noop(TransformStatus::Skipped, None),
        )
    };
    let uncounted = || {
        if deadline.expired() {
            deadline_hit()
        } else {
            let mut report = noop(TransformStatus::RolledBack, None);
            report.warnings.push(uncounted_candidate_warning(
                transforms::json_prune::TRANSFORM_ID,
            ));
            (Vec::new(), tokens_before, report)
        }
    };
    let byte_regression = || {
        let mut report = noop(TransformStatus::RolledBack, None);
        report
            .warnings
            .push(byte_growth_warning(transforms::json_prune::TRANSFORM_ID));
        (bytes.to_vec(), tokens_before, report)
    };
    let count = |bytes: &[u8]| deadline.count_candidate(estimator, bytes);
    let serialize = |value: &Value| {
        serialize_prune_candidate(
            value,
            deadline.clock.is_some().then_some(|| deadline.expired()),
        )
        .map_err(|e| TokenFoldError::InternalError(format!("failed to serialize pruned json: {e}")))
    };
    let price =
        |value: &Value| Ok::<_, TokenFoldError>(serialize(value)?.and_then(|bytes| count(&bytes)));

    // json_prune has no concept of message roles: it treats a `messages`/`system` array the
    // same as any other JSON array, so on OpenAI/Anthropic payloads it can nominate a protected
    // message as a droppable candidate. `protected_segments_present` (below) only checks that
    // protected BYTES appear somewhere in the final output, not that the specific protected
    // MESSAGE survived -- a real gap when protected content is byte-identical to surviving,
    // unprotected content elsewhere in the document (e.g. templated/duplicated text), which a
    // live repro confirmed defeats the check entirely. Until real role-aware protection exists,
    // the only fail-closed option is to keep lossy pruning off every format where "protected
    // segments" is a real, non-empty concept -- i.e. run it only for generic `Json`, exactly
    // like every other JSON-data-only transform's `NotApplicableToFormat` path.
    if format != InputFormat::Json {
        return Ok((
            bytes.to_vec(),
            tokens_before,
            noop(
                TransformStatus::Skipped,
                Some(SkippedReason::NotApplicableToFormat),
            ),
        ));
    }
    let mut admitted = if policy.fidelity.is_some() {
        let Some(value) = safety::parse_unambiguous_json_checked(bytes, || deadline.expired())
            .ok()
            .flatten()
            .filter(|value| safe_to_prune_typed_json(bytes, value, || deadline.expired()))
        else {
            // Do not prune a document if parsing alone changes number spellings or drops keys.
            return Ok((
                bytes.to_vec(),
                tokens_before,
                noop(TransformStatus::RolledBack, None),
            ));
        };
        Some(value)
    } else {
        None
    };

    let irreversible = policy.fidelity == Some(Fidelity::Lossy);
    let mut options = transforms::json_prune::LossyOptions {
        preserve_paths: policy.lossy_preserve.clone(),
        ratio: policy.lossy_ratio,
        namespace: policy.retrieval_namespace.clone(),
    };
    let item_limits = (policy.thresholds.min_items, policy.pruning_max_items);
    let mut query = policy.pruning_query.as_ref().map(QueryRanking::new);
    let mut select = |options: &transforms::json_prune::LossyOptions| {
        let mut expired = || deadline.expired();
        let counter = if deadline.clock.is_some() {
            PruneCounter::Bounded(estimator, &mut expired)
        } else {
            PruneCounter::Unbounded(estimator)
        };
        prune_with_counts(
            // Retry from the original source, not the tree consumed by the previous trial.
            admitted
                .take()
                .map_or(PruneInput::Raw(bytes), PruneInput::Admitted),
            options,
            item_limits,
            irreversible,
            query.as_mut(),
            policy.preserve_patterns.as_ref(),
            counter,
        )
    };
    let mut selected = select(&options);
    if deadline.expired() {
        return Ok(deadline_hit());
    }
    if let (Some(target), Ok(PruneAttempt::Selected(minimum, _))) = (target, &selected) {
        let Some(minimum_tokens) = price(&minimum.json)? else {
            return Ok(uncounted());
        };
        if minimum_tokens <= target {
            let mut low = policy.lossy_ratio;
            let mut high = 1.0;
            for _ in 0..12 {
                if deadline.expired() {
                    return Ok(deadline_hit());
                }
                let ratio = (low + high) / 2.0;
                options.ratio = ratio;
                let candidate = select(&options);
                let meets = match &candidate {
                    Ok(PruneAttempt::Selected(outcome, _)) => {
                        let Some(tokens) = price(&outcome.json)? else {
                            return Ok(uncounted());
                        };
                        tokens <= target
                    }
                    Ok(PruneAttempt::Uncounted) => return Ok(uncounted()),
                    _ => false,
                };
                if meets {
                    low = ratio;
                    selected = candidate;
                } else {
                    high = ratio;
                }
            }
        }
    }
    let outcome = match selected {
        Ok(PruneAttempt::Selected(outcome, preserved)) => {
            protected_rows.set(preserved);
            outcome
        }
        Ok(PruneAttempt::Uncounted) => return Ok(uncounted()),
        Ok(attempt @ (PruneAttempt::Unchanged | PruneAttempt::ProtectedRows)) => {
            protected_rows.set(matches!(attempt, PruneAttempt::ProtectedRows));
            return Ok((
                bytes.to_vec(),
                tokens_before,
                noop(TransformStatus::NoOp, None),
            ));
        }
        // Not JSON-shaped input (or empty): json_prune is only applicable to JSON, exactly like
        // every other JSON-only transform's NotApplicableToFormat path.
        Err(_) => {
            return Ok((
                bytes.to_vec(),
                tokens_before,
                noop(
                    TransformStatus::Skipped,
                    Some(SkippedReason::NotApplicableToFormat),
                ),
            ));
        }
    };

    // Preflight, BEFORE the store is so much as opened. `outcome.json` is this stage's best
    // possible result: every proposed drop storing successfully. The fail-closed path below can
    // only put items BACK, never remove more, so this token count is a hard lower bound on what
    // the stage can achieve. If even the best case can't beat the lossless branch, the stage is
    // going to be rolled back no matter what happens next -- so decide it here, while deciding it
    // is still free of side effects.
    //
    // Without this, a losing branch still ran every `store()` call first and left the persisted
    // bytes behind when its output was discarded: measured on a document that folds well, a
    // rolled-back prune left 4 per-item blobs on disk that no marker in the output referenced and
    // no field of the report counted. Storage the caller can neither see nor reach is not a
    // harmless leftover -- it is their data, written to disk as a side effect of an operation that
    // was reported as having been rolled back.
    let Some(best_case_bytes) = serialize(&outcome.json)? else {
        return Ok(deadline_hit());
    };
    if best_case_bytes.len() > bytes.len() {
        return Ok(byte_regression());
    }
    let Some(best_case_tokens) = count(&best_case_bytes) else {
        return Ok(uncounted());
    };
    let best_case_safe = safety::protected_segments_present(protected, &best_case_bytes);
    if deadline.expired() {
        return Ok(deadline_hit());
    }
    if best_case_tokens >= must_beat_tokens
        || (policy.require_target
            && (!estimator.info().is_exact
                || target.is_none_or(|target| best_case_tokens > target)))
        || (policy.fidelity.is_some() && best_case_bytes.len() == bytes.len())
        || !best_case_safe
    {
        let mut report = noop(TransformStatus::RolledBack, None);
        if !best_case_safe {
            report.warnings.push(safety_downgrade_warning(
                transforms::json_prune::TRANSFORM_ID,
            ));
        }
        return Ok((bytes.to_vec(), tokens_before, report));
    }
    if best_case_bytes == bytes {
        return Ok((
            bytes.to_vec(),
            tokens_before,
            noop(TransformStatus::NoOp, None),
        ));
    }
    if irreversible {
        let counts = outcome.report;
        *committed_pruning = Some(pruning_report(
            policy,
            counts.total_candidates,
            counts.dropped_candidates,
            true,
        ));
        return Ok((
            best_case_bytes,
            best_case_tokens,
            TransformReport {
                tokens_after: best_case_tokens,
                saved_tokens: tokens_before.saturating_sub(best_case_tokens),
                savings_ratio: ratio(tokens_before, best_case_tokens),
                ..noop(TransformStatus::Applied, None)
            },
        ));
    }

    let ttl_seconds = policy
        .retrieval_ttl_seconds
        .unwrap_or(retrieval_store::DEFAULT_TTL_SECONDS);
    // A preview must never write anything real to the retrieval store -- `store` stays `None`
    // unconditionally, never even opened, so a preview can't create so much as an empty
    // directory. An unopenable store for a REAL run (e.g. the documented `backend = "sqlite"`
    // scope cut) is folded into the same fail-closed path as an individual `store()` call
    // failing, matching how `maybe_store_originals` treats the identical failure class as a
    // soft skip rather than aborting compression — `--lossy` proposing zero recoverable drops
    // is a degraded but valid outcome, not a hard error.
    let store = if policy.preview {
        None
    } else {
        policy.open_retrieval_store().ok()
    };

    let mut restore: HashMap<String, Value> = HashMap::new();
    let mut persisted_bytes = 0usize;
    let mut skipped_bytes = 0usize;
    let mut marker_count = 0usize;
    if policy.preview {
        for item in &outcome.dropped {
            if deadline.expired() {
                return Ok(deadline_hit());
            }
            // A public preview cannot promise space. A staged proposal still has to pass the
            // caller's atomic quota check before it can be released.
            let would_store = (planned_originals.is_some()
                || policy.retrieval_max_store_bytes.is_none())
                && retrieval_store::validate_store_input(&item.bytes, &policy.retrieval_namespace)
                    .is_ok();
            if !would_store {
                // Mirrors the real fail-closed branch below: put the item back rather than
                // leave its marker in a projection that a real run would never produce.
                let original: Value = serde_json::from_slice(&item.bytes).map_err(|e| {
                    TokenFoldError::InternalError(format!(
                        "json_prune produced a dropped item that isn't valid JSON: {e}"
                    ))
                })?;
                restore.insert(item.pointer.clone(), original);
            }
        }
    } else {
        let entries: Vec<_> = outcome
            .dropped
            .iter()
            .map(|item| {
                (
                    item.bytes.as_slice(),
                    policy.retrieval_namespace.as_str(),
                    Some(ttl_seconds),
                )
            })
            .collect();
        if deadline.expired() {
            return Ok(deadline_hit());
        }
        let stored = store.as_ref().map(|store| {
            store.store_batch_with_strategy_until(
                &entries,
                policy.retrieval_max_store_bytes,
                Some(&RetrievalStrategy::new(
                    transforms::json_prune::TRANSFORM_ID,
                    transforms::json_prune::TRANSFORM_VERSION,
                )),
                || deadline.expired(),
            )
        });
        if matches!(stored, Some(Ok(None))) {
            return Ok(deadline_hit());
        }
        if matches!(stored, Some(Ok(Some(_)))) {
            persisted_bytes = outcome.dropped.iter().map(|item| item.bytes.len()).sum();
            marker_count = outcome.dropped.len();
        } else {
            if deadline.expired() {
                return Ok(deadline_hit());
            }
            for item in &outcome.dropped {
                let original: Value = serde_json::from_slice(&item.bytes).map_err(|e| {
                    TokenFoldError::InternalError(format!(
                        "json_prune produced a dropped item that isn't valid JSON: {e}"
                    ))
                })?;
                restore.insert(item.pointer.clone(), original);
                skipped_bytes += item.bytes.len();
            }
        }
    }

    let (final_bytes, tokens_after_candidate, violates_protected_segments) = if restore.is_empty() {
        // The proof still applies to an unchanged projection. Once committed, do not
        // discard the verified markers for originals that have already been published.
        if deadline.expired() && marker_count == 0 {
            return Ok(deadline_hit());
        }
        (best_case_bytes, best_case_tokens, false)
    } else {
        let final_json = transforms::json_prune::revert_markers(&outcome.json, &restore);
        let Some(final_bytes) = serialize(&final_json)? else {
            return Ok(deadline_hit());
        };
        if final_bytes.len() > bytes.len() {
            return Ok(byte_regression());
        }
        let Some(tokens) = count(&final_bytes) else {
            return Ok(uncounted());
        };
        let violates = !safety::protected_segments_present(protected, &final_bytes);
        if deadline.expired() {
            return Ok(deadline_hit());
        }
        (final_bytes, tokens, violates)
    };

    // A regression here means every proposed drop failed to store (fail-closed put everything
    // back) while the marker scaffolding still added overhead -- report it plainly rather than
    // silently emitting a larger payload than we started with. Status is decided BEFORE the
    // retrieval report is touched (below): on rollback, `bytes_out` reverts to the original
    // plaintext with zero `$tf_ref` markers in it, so the report must not claim any markers
    // exist either. Batched publication above ensures a refused set commits no new entries.
    //
    // `json_prune` has no concept of message roles/protected content -- it happily nominates a
    // system message or the latest user turn in an OpenAI/Anthropic `messages` array as prunable
    // like any other array item. This check is what actually enforces the "system + latest-user
    // survive every transform byte-for-byte" invariant for the lossy stage, mirroring exactly
    // how `validate_safety()` gates every lossless transform in the loop above via
    // `safety::protected_segments_present` -- a protected-segment violation is treated identically
    // to a token regression: roll the whole stage back, never partially apply it.
    // `must_beat_tokens` is the LOSSLESS branch's own result (see `apply_transforms`), which is
    // always <= `tokens_before`, so this subsumes the plain token-regression check. `>=`, not
    // `>`: an output that merely ties the lossless one while having thrown items away is
    // strictly worse, not a wash -- the caller paid in data for nothing.
    let status = if final_bytes == bytes {
        TransformStatus::NoOp
    } else if tokens_after_candidate >= must_beat_tokens || violates_protected_segments {
        TransformStatus::RolledBack
    } else {
        TransformStatus::Applied
    };
    if status == TransformStatus::Applied {
        let pruned = if policy.preview {
            outcome.dropped.len() - restore.len()
        } else {
            marker_count
        };
        *committed_pruning = Some(pruning_report(
            policy,
            outcome.report.total_candidates,
            pruned,
            true,
        ));
        if let Some(originals) = planned_originals {
            originals.extend(
                outcome
                    .dropped
                    .into_iter()
                    .filter(|item| !restore.contains_key(&item.pointer)),
            );
        }
    }
    let bytes_out = if status == TransformStatus::RolledBack {
        bytes.to_vec()
    } else {
        final_bytes
    };
    let tokens_after = if status == TransformStatus::RolledBack {
        tokens_before
    } else {
        tokens_after_candidate
    };

    if status != TransformStatus::RolledBack {
        match retrieval {
            Some(existing) => {
                existing.marker_count += marker_count;
                existing.persisted_original_bytes += persisted_bytes;
                existing.skipped_original_bytes += skipped_bytes;
                // The whole-payload receipt can legitimately have been refused (e.g. secret-shaped
                // input, which `RetrievalStore::store` rejects unconditionally), leaving
                // `ttl_seconds: None` on the report it produced. These per-item entries, though,
                // were really written WITH `ttl_seconds` -- the redaction pass runs before them, so
                // they can succeed where the raw payload could not. Reporting a null TTL beside a
                // positive `marker_count`/`persisted_original_bytes` misdescribes what is on disk
                // and, worse, reads as "these never expire" (live repro: 18 markers, 15,840
                // persisted bytes, `ttl_seconds: null`, while every entry on disk carried 604800).
                if marker_count > 0 {
                    existing.ttl_seconds = Some(ttl_seconds);
                }
            }
            None if marker_count > 0 || skipped_bytes > 0 => {
                *retrieval = Some(RetrievalReport {
                    store_namespace: policy.retrieval_namespace.clone(),
                    hash_algorithm: "sha256".to_string(),
                    marker_count,
                    ttl_seconds: Some(ttl_seconds),
                    persisted_original_bytes: persisted_bytes,
                    skipped_original_bytes: skipped_bytes,
                });
            }
            None => {}
        }
    }

    let mut report_warnings = protection_warnings();
    if status == TransformStatus::RolledBack && violates_protected_segments {
        report_warnings.push(safety_downgrade_warning(
            transforms::json_prune::TRANSFORM_ID,
        ));
    }

    Ok((
        bytes_out,
        tokens_after,
        TransformReport {
            id: transforms::json_prune::TRANSFORM_ID.to_string(),
            version: transforms::json_prune::TRANSFORM_VERSION.to_string(),
            tokens_before,
            tokens_after,
            saved_tokens: tokens_before.saturating_sub(tokens_after),
            savings_ratio: ratio(tokens_before, tokens_after),
            elapsed_micros: None,
            status,
            skipped_reason: None,
            warnings: report_warnings,
        },
    ))
}

fn validate_safety(
    transform_id: TransformId,
    format: InputFormat,
    before: &[u8],
    after: &[u8],
    protected: &[Vec<u8>],
    deadline: &Deadline,
    representation: Option<Representation>,
) -> bool {
    match transform_id {
        // json_field_fold intentionally restructures JSON (arrays of objects -> columnar
        // form), so key-order preservation does NOT apply. Its safety invariant is instead
        // exact reversibility: unfolding the output must reproduce the input's data.
        TransformId::JsonFieldFold if deadline.clock.is_some() => {
            if !transforms::json_fold::round_trips_checked(
                before,
                after,
                representation == Some(Representation::Folded),
                deadline.json_tree_expired(),
            ) {
                return false;
            }
        }
        TransformId::JsonFieldFold => {
            if !safety::json_still_valid(after) {
                return false;
            }
            let round_trips = if representation == Some(Representation::Folded) {
                if !safety::parse_unambiguous_json(before)
                    .is_ok_and(|value| !crate::codec::contains_folded_frame(&value))
                {
                    return false;
                }
                // Comparing parsed numbers can miss rounding or silently discarded duplicate keys.
                matches!(
                    (transforms::json::minify_json(before), crate::decode(after, crate::DecodeFormat::Json)),
                    (Ok(original), Ok(restored)) if original == restored
                )
            } else {
                transforms::json_fold::round_trips(before, after)
            };
            if !round_trips {
                return false;
            }
        }
        TransformId::ScalarArrayFold => {
            if !crate::codec::json_roundtrip_checked(before, after, deadline.json_tree_expired()) {
                return false;
            }
        }
        // json_value_dict replaces repeated values with dictionary references — also a
        // reversible restructure, gated on exact round-trip reconstruction.
        TransformId::JsonValueDict if deadline.clock.is_some() => {
            if !transforms::json_dict::round_trips_checked(
                before,
                after,
                deadline.json_tree_expired(),
            ) {
                return false;
            }
        }
        TransformId::JsonValueDict => {
            if !safety::json_still_valid(after) {
                return false;
            }
            if !transforms::json_dict::round_trips(before, after) {
                return false;
            }
        }
        TransformId::JsonMinify => {
            // The minifier has already strictly parsed `before`; prove the wire edit without
            // reparsing two buffers or losing escape spellings and duplicate fields.
            if !safety::validated_json_matches_minified(before, after, || deadline.expired()) {
                return false;
            }
            if matches!(format, InputFormat::OpenAiJson | InputFormat::AnthropicJson) {
                // Provider protected strings may be escaped; their original wire spans match.
                return true;
            }
        }
        // Schema compaction may remove values, but must preserve key order.
        TransformId::SchemaCompaction => {
            let is_json_format = matches!(
                format,
                InputFormat::OpenAiJson | InputFormat::AnthropicJson | InputFormat::Json
            );
            if is_json_format {
                let preserved = if deadline.clock.is_some() {
                    safety::json_key_order_preserved_checked(
                        before,
                        after,
                        deadline.json_tree_expired(),
                    )
                } else {
                    safety::json_key_order_preserved(before, after)
                };
                if !preserved {
                    return false;
                }
            }
        }
        // log_field_fold restructures templated log lines into a columnar form, so its safety
        // invariant is exact reversibility: unfolding the output must reproduce the input bytes.
        TransformId::LogFieldFold => {
            if !transforms::log_fold::round_trips_checked(before, after, || deadline.expired()) {
                return false;
            }
        }
        TransformId::SearchFold
        | TransformId::PathFold
        | TransformId::TableFold
        | TransformId::StanzaRuns
        | TransformId::LineRuns
        | TransformId::TerminalCleanup
        | TransformId::MixedSections => {
            if !std::str::from_utf8(after).is_ok_and(|frame| {
                crate::codec::text_roundtrip_checked(before, frame, || deadline.expired())
            }) {
                return false;
            }
        }
        TransformId::LogCompaction | TransformId::DiffCompaction => {}
    }
    if deadline.clock.is_some() {
        safety::protected_segments_present_checked(protected, after, || deadline.expired())
    } else {
        safety::protected_segments_present(protected, after)
    }
}

fn skipped(entry: &ModeEntry, tokens: usize, reason: SkippedReason) -> TransformReport {
    skipped_at(entry.transform_id.as_str(), entry.version, tokens, reason)
}

fn skipped_at(id: &str, version: &str, tokens: usize, reason: SkippedReason) -> TransformReport {
    TransformReport {
        id: id.to_string(),
        version: version.to_string(),
        tokens_before: tokens,
        tokens_after: tokens,
        saved_tokens: 0,
        savings_ratio: 0.0,
        elapsed_micros: None,
        status: TransformStatus::Skipped,
        skipped_reason: Some(reason),
        warnings: Vec::new(),
    }
}

fn rolled_back(entry: &ModeEntry, tokens: usize) -> TransformReport {
    TransformReport {
        id: entry.transform_id.as_str().to_string(),
        version: entry.version.to_string(),
        tokens_before: tokens,
        tokens_after: tokens,
        saved_tokens: 0,
        savings_ratio: 0.0,
        elapsed_micros: None,
        status: TransformStatus::RolledBack,
        skipped_reason: None,
        warnings: Vec::new(),
    }
}

fn safety_downgrade_warning(transform_id: &str) -> Warning {
    Warning {
        code: WarningCode::SafetyDowngrade,
        severity: Severity::Warn,
        transform: Some(transform_id.to_string()),
        message: format!(
            "{transform_id} was rolled back: a safety invariant would have been violated"
        ),
    }
}

fn uncounted_candidate_warning(transform_id: &str) -> Warning {
    Warning {
        code: WarningCode::SafetyDowngrade,
        severity: Severity::Warn,
        transform: Some(transform_id.into()),
        message: "could not verify candidate token count within the bounded work policy".into(),
    }
}

fn byte_growth_warning(transform_id: &str) -> Warning {
    Warning {
        code: WarningCode::SafetyDowngrade,
        severity: Severity::Warn,
        transform: Some(transform_id.into()),
        message: "candidate would increase payload byte size".into(),
    }
}

fn estimated_budget_warning(estimator: &EstimatorInfo) -> Warning {
    Warning {
        code: WarningCode::HeuristicBudgetUsed,
        severity: Severity::Info,
        transform: None,
        message: match estimator.backend.as_str() {
            "heuristic" => "token counts are heuristic estimates (~bytes/4), not exact",
            "tiktoken" => {
                "local token counts use a different tokenizer and are estimates for this provider"
            }
            _ => "token counts are estimates, not exact",
        }
        .to_string(),
    }
}

fn ratio(before: usize, after: usize) -> f64 {
    if before == 0 {
        0.0
    } else {
        before.saturating_sub(after) as f64 / before as f64
    }
}

/// The stable preset spelling used in reports and diagnostics.
pub fn mode_label(preset: Preset) -> &'static str {
    match preset {
        Preset::Conservative => "conservative",
        Preset::Balanced => "balanced",
        Preset::Aggressive => "aggressive",
    }
}

/// The stable input-format spelling used in reports and diagnostics.
pub fn format_label(format: InputFormat) -> &'static str {
    match format {
        InputFormat::Auto => "auto",
        InputFormat::OpenAiJson => "openai_json",
        InputFormat::AnthropicJson => "anthropic_json",
        InputFormat::Json => "json",
        InputFormat::PlainText => "plain_text",
        InputFormat::CommandOutput => "command_output",
        InputFormat::GitDiff => "git_diff",
    }
}

/// The stable task-scope spelling used in reports and diagnostics.
pub fn task_scope_label(scope: TaskScope) -> &'static str {
    match scope {
        TaskScope::All => "all",
        TaskScope::General => "general",
        TaskScope::CodeReview => "code_review",
        TaskScope::ChangeSummary => "change_summary",
        TaskScope::Debugging => "debugging",
        TaskScope::Generation => "generation",
        TaskScope::ApiOverview => "api_overview",
        TaskScope::RetrievalQa => "retrieval_qa",
        TaskScope::AgentHistory => "agent_history",
    }
}

#[cfg(test)]
mod tests;
