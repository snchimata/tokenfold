use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{Fidelity, status::Status};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompressionReport {
    pub schema_version: String,
    pub original_tokens: usize,
    pub compressed_tokens: usize,
    pub saved_tokens: usize,
    pub savings_ratio: f64, // fraction: 0.353
    pub savings_pct: f64,   // positive percent: 35.3
    pub estimator: EstimatorInfo,
    pub status: Status,
    pub preset: String,
    pub format: String,
    pub output_encoding: String,
    pub task_scope: String,
    pub request_id: Option<String>,
    /// Staged `raw -> RTK -> tokenfold` accounting. `None` for the common
    /// single-stage path; populated only by RTK-composed `wrap --rtk` runs.
    #[serde(default)]
    pub pipeline: Option<PipelineReport>,
    pub quality: Option<QualityReport>,
    pub budget: Option<BudgetReport>,
    pub encoding: Option<EncodingReport>,
    pub pruning: Option<PruningReport>,
    pub cache: Option<CacheReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_prefix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_alignment: Option<f64>,
    pub retrieval: Option<RetrievalReport>,
    pub output_savings: Option<OutputSavingsReport>,
    pub bypass: Option<BypassReport>,
    pub command: Option<CommandReport>,
    pub ledger: Option<LedgerReport>,
    /// Authorized fidelity, independent of whether a reduction was actually applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity: Option<Fidelity>,
    /// Portable fingerprint of the requested feature policy, independent of applied transforms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_digest: Option<String>,
    /// Explicit non-optimizing SDK result. Absent on unchanged 0.6 receipt paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SupportMode>,
    /// Candidate savings, separate from the accounting of bytes actually returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub would_save: Option<usize>,
    /// Host accounting for the original and returned text, or explicit unavailability
    /// when the SDK cannot complete native counting. An unavailable estimator means the
    /// required numeric receipt fields are placeholders, not measured token counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_accounting: Option<SdkAccounting>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<UnitReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_units: Option<usize>,
    /// Opaque provider media kept inline; these are not edited units.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passthrough: Vec<PassthroughMedia>,
    pub transforms: Vec<TransformReport>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrefixDiagnostics {
    pub stable_prefix_sha256: String,
    pub prefix_alignment: f64,
}

pub(crate) fn valid_prefix(digest: Option<&str>, alignment: Option<f64>) -> bool {
    digest.is_none_or(crate::features::is_digest)
        && alignment.is_none_or(|ratio| (0.0..=1.0).contains(&ratio))
}

/// Metadata-only view of the built-in SDK Observe plan; no source or output bytes.
#[derive(Debug, Serialize)]
pub struct SimulationReport {
    pub schema_version: &'static str,
    pub kind: String,
    pub mode: SupportMode,
    pub reason: Option<String>,
    pub tokens_before: Option<u64>,
    /// The planner's projected count for the optimized result, not the unchanged Observe output.
    pub tokens_after: Option<u64>,
    pub would_save: Option<u64>,
    pub exact: bool,
    /// Exactly attributed savings in the supported categories, or null when unavailable.
    pub waste: Option<SimulationWaste>,
    /// Isolated source-block counts, not a partition of the whole-request token count.
    pub blocks: Option<SimulationBlocks>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_prefix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_alignment: Option<f64>,
    pub receipt: CompressionReport,
}

pub type SimulationWaste = BTreeMap<&'static str, WasteIndicator>;
pub type SimulationBlocks = BTreeMap<&'static str, SimulationBlock>;

#[derive(Debug, Serialize)]
pub struct WasteIndicator {
    pub transform: &'static str,
    pub tokens_saved: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulationBlock {
    pub tokens: u64,
    pub exact: bool,
}

impl CompressionReport {
    /// Whether pruning kept at least one array inline to protect a matching row.
    pub fn protected_rows_preserved(&self) -> bool {
        self.warnings.iter().any(Warning::is_row_preservation)
    }

    /// True if mandatory masking changed the original payload.
    #[doc(hidden)]
    pub fn redaction_applied(&self) -> bool {
        self.transforms.iter().any(|entry| {
            entry.id == crate::modes::REDACTION_ID && entry.status == TransformStatus::Applied
        })
    }

    /// Whether this report can establish that a required input budget was met.
    pub fn meets_exact_target(&self) -> bool {
        self.estimator.is_exact
            && self
                .budget
                .as_ref()
                .is_some_and(|budget| budget.status == BudgetStatus::Met)
    }

    /// Reads archived 1.0 receipts and the additive 2.x family.
    ///
    /// This is the versioned reader. Plain `serde_json::from_slice` is still available and still
    /// used on paths where the bytes came from this process, but a receipt from disk or from a
    /// network must go through here: other major versions and malformed versions are refused.
    pub fn parse_versioned(bytes: &[u8]) -> Result<Self, ReportParseError> {
        let mut value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| ReportParseError::Malformed)?;
        let version = value
            .get("schema_version")
            .and_then(serde_json::Value::as_str)
            .ok_or(ReportParseError::Malformed)?;
        if version != "1.0"
            && !version.strip_prefix("2.").is_some_and(|minor| {
                !minor.is_empty() && minor.bytes().all(|byte| byte.is_ascii_digit())
            })
        {
            return Err(ReportParseError::UnsupportedVersion {
                got: version.to_owned(),
            });
        }
        // A known older shape is normalized here rather than refused: refusing a receipt we have
        // shipped and documented would make every archived receipt unreadable.
        if version == "1.0" {
            value = upgrade_v1_receipt(value);
        }
        let report: Self =
            serde_json::from_value(value).map_err(|_| ReportParseError::Malformed)?;
        if !report
            .feature_digest
            .as_deref()
            .is_none_or(crate::features::is_digest)
            || !valid_prefix(
                report.stable_prefix_sha256.as_deref(),
                report.prefix_alignment,
            )
        {
            return Err(ReportParseError::Malformed);
        }
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        original_tokens: usize,
        compressed_tokens: usize,
        estimator: EstimatorInfo,
        status: Status,
        preset: String,
        format: String,
        task_scope: String,
        transforms: Vec<TransformReport>,
        warnings: Vec<Warning>,
    ) -> Self {
        let saved_tokens = original_tokens.saturating_sub(compressed_tokens);
        let savings_ratio = if original_tokens == 0 {
            0.0
        } else {
            saved_tokens as f64 / original_tokens as f64
        };
        let savings_pct = savings_ratio * 100.0;
        Self {
            schema_version: "2.0".to_string(),
            original_tokens,
            compressed_tokens,
            saved_tokens,
            savings_ratio,
            savings_pct,
            estimator,
            status,
            preset,
            format,
            output_encoding: "native".to_string(),
            task_scope,
            request_id: None,
            pipeline: None,
            quality: None,
            budget: None,
            encoding: None,
            pruning: None,
            cache: None,
            stable_prefix_sha256: None,
            prefix_alignment: None,
            retrieval: None,
            output_savings: None,
            bypass: None,
            command: None,
            ledger: None,
            fidelity: None,
            feature_digest: None,
            mode: None,
            would_save: None,
            sdk_accounting: None,
            passthrough: Vec::new(),
            units: Vec::new(),
            reverted_units: None,
            transforms,
            warnings,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportMode {
    #[default]
    Optimize,
    Observe,
    Passthrough,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SdkAccounting {
    pub counter_id: String,
    pub original: crate::fit::TokenCount,
    pub output: crate::fit::TokenCount,
    pub target_tokens: Option<u64>,
    pub require_target: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub would_save: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PassthroughMedia {
    pub kind: String,
    pub path: String,
    pub token_count: crate::fit::TokenCount,
}

/// A selected provider JSON span. Counts and hashes describe its encoded wire value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnitReport {
    pub path: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub kind: String,
    pub route: String,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub sha256_before: String,
    pub sha256_after: String,
    /// Fidelity of an adopted prune; lossless edits carry a separate proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity: Option<Fidelity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lossless_proof: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    pub elapsed_micros: u64,
}

/// The schema version this build writes without provider-unit diagnostics.
pub const CURRENT_SCHEMA_VERSION: &str = "2.0";

/// The additive writer version for receipts with provider-unit diagnostics.
pub const UNIT_SCHEMA_VERSION: &str = "2.1";

/// The additive writer version for receipts with an explicit fidelity policy.
pub const FIDELITY_SCHEMA_VERSION: &str = "2.2";

/// Published receipt schema baselines. The reader also accepts additive 2.x versions.
pub const SUPPORTED_SCHEMA_VERSIONS: &[&str] = &[
    "1.0",
    CURRENT_SCHEMA_VERSION,
    UNIT_SCHEMA_VERSION,
    FIDELITY_SCHEMA_VERSION,
];

/// Why a receipt could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportParseError {
    /// The bytes were not a JSON receipt at all.
    Malformed,
    /// The receipt declares a `schema_version` this build does not read.
    ///
    /// Refused rather than best-effort parsed. A caller that needs this receipt must be told the
    /// format is unknown, not handed numbers from a contract it is not reading.
    UnsupportedVersion { got: String },
}

impl std::fmt::Display for ReportParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReportParseError::Malformed => write!(f, "not a valid compression report"),
            ReportParseError::UnsupportedVersion { got } => write!(
                f,
                "unsupported compression report schema_version {got:?}; this build reads 1.0 and 2.x"
            ),
        }
    }
}

impl std::error::Error for ReportParseError {}

/// Normalizes a v1 receipt into the v2 field set.
///
/// Every mapping here is a *rename or a documented absence*, never an invented measurement:
///
/// * v1 named the preset field `mode`; v2 renamed it to `preset`. Same value, renamed.
/// * v1 predates output re-encoding, so it always emitted the input's own encoding. `native` is
///   therefore the truthful value, not a default that hides a difference.
/// * v1 predates pruning accounting entirely, so it is `null` -- "not measured", which must not
///   become a zero.
fn upgrade_v1_receipt(mut value: serde_json::Value) -> serde_json::Value {
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    let legacy_mode = object.remove("mode");
    if !object.contains_key("preset")
        && let Some(mode) = legacy_mode
    {
        object.insert("preset".to_string(), mode);
    }
    object
        .entry("output_encoding".to_string())
        .or_insert_with(|| serde_json::json!("native"));
    object
        .entry("pruning".to_string())
        .or_insert(serde_json::Value::Null);
    value
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EstimatorInfo {
    pub backend: String,
    pub model: Option<String>,
    pub is_exact: bool,
}

/// Separates savings and recoverability across composed stages (RTK then
/// tokenfold) so RTK's savings are never credited to tokenfold. The top-level
/// `original_tokens` keeps its v1 meaning — tokens *entering* `tokenfold_core`,
/// which is the post-RTK count when composed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PipelineReport {
    /// Pre-RTK byte count. `Some` only when a complete raw capture was observed.
    pub raw_input_bytes: Option<usize>,
    /// Pre-RTK token count. `Some` only when raw capture is complete.
    pub raw_input_tokens: Option<usize>,
    pub final_output_bytes: usize,
    /// Equals top-level `compressed_tokens`.
    pub final_output_tokens: usize,
    /// Populated only when raw and final counts use the same estimator.
    pub total_saved_tokens: Option<usize>,
    /// `"complete"`, `"partial"`, `"unavailable"`, or `"not_applicable"`.
    pub raw_capture: String,
    /// `"full"`, `"tokenfold_only"`, `"none"`, or `"not_applicable"`.
    pub upstream_recoverability: String,
    pub stages: Vec<PipelineStageReport>,
}

/// One composed stage. Count fields are nullable because an unavailable
/// stage or missing pre-stage capture cannot be measured honestly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PipelineStageReport {
    /// `"rtk"` or `"tokenfold"`.
    pub id: String,
    pub version: Option<String>,
    pub input_bytes: Option<usize>,
    pub output_bytes: Option<usize>,
    pub saved_bytes: Option<usize>,
    pub input_tokens: Option<usize>,
    pub output_tokens: Option<usize>,
    pub saved_tokens: Option<usize>,
    pub estimator: Option<EstimatorInfo>,
    /// `"applied"`, `"passthrough"`, `"unavailable"`, `"incompatible"`, or `"failed"`.
    pub status: String,
    pub duration_ms: Option<f64>,
    pub bypass_reason: Option<String>,
    /// e.g. `"external:rtk@0.4.1"` or `"tokenfold_core"`.
    pub provenance: String,
    /// `"full"`, `"partial"`, `"none"`, or `"not_applicable"`.
    pub recoverability: String,
    pub evidence_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BudgetReport {
    pub status: BudgetStatus,
    pub target_tokens: Option<usize>,
    pub protected_floor: usize,
    pub achieved_tokens: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BudgetStatus {
    NotRequested,
    Met,
    BestEffort,
    Unreachable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EncodingReport {
    pub codec: String,
    pub version: String,
    pub roundtrip_verified: bool,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub token_delta: i64,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PruningReport {
    pub requested: bool,
    pub applied: bool,
    pub preview: bool,
    pub candidate_items: usize,
    pub retained_items: usize,
    pub pruned_items: usize,
    pub evidence_refs: usize,
    pub preserve_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QualityReport {
    pub eval_profile_id: String,
    pub task_scope: String,
    pub validated_ratio_band: Option<String>,
    /// `None` when a lossy transform ran but no fidelity-gate data was baked in at build time —
    /// the documented "early dev build, before any gate data exists" state. These were plain
    /// `f64` before, which forced that state to be reported as a fabricated `0.0` ("nothing was
    /// retained") — indistinguishable from a real, measured total-loss result. Absent data must
    /// read as absent, not as a measurement.
    #[serde(default)]
    pub quality_retention: Option<f64>,
    #[serde(default)]
    pub contrastive_failure_rate: Option<f64>,
    pub gate_passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TransformReport {
    pub id: String,
    pub version: String,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub saved_tokens: usize,
    pub savings_ratio: f64,
    pub elapsed_micros: Option<u64>,
    pub status: TransformStatus,
    pub skipped_reason: Option<SkippedReason>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransformStatus {
    Applied,
    NoOp,
    Skipped,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkippedReason {
    TargetAlreadyMet,
    NotApplicableToFormat,
    NotEnabledInMode,
    /// The transform is enabled for this preset/format, but a lossy run (`policy.lossy`) actually
    /// pruned the payload, and this transform restructures arrays in a way that would move a
    /// `lossy_preserve` path off the array it names. See `pipeline::apply_transforms`, which
    /// defers these until after the lossy stage and only skips them when pruning really applied.
    IncompatibleWithLossy,
    ExperimentalFlagRequired,
    DisabledByUser,
    WouldIncreaseTokens,
    FilterUntrusted,
    FilterFailedVerify,
    BypassEnvSet,
    UnsupportedCommandShape,
    PipeOrHeredocNotRewritten,
    BinaryOutputDetected,
    UnsafeCommandPassthrough,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Warning {
    pub code: WarningCode,
    pub severity: Severity,
    pub transform: Option<String>,
    pub message: String,
}

impl Warning {
    const INVALID_TOOL_JSON_MESSAGE: &str =
        "Kept malformed JSON tool-result text unchanged (invalid_json).";

    pub(crate) fn invalid_tool_json() -> Self {
        Self {
            code: WarningCode::SafetyDowngrade,
            severity: Severity::Warn,
            transform: None,
            message: Self::INVALID_TOOL_JSON_MESSAGE.into(),
        }
    }

    pub(crate) fn is_invalid_tool_json(&self) -> bool {
        self.code == WarningCode::SafetyDowngrade && self.message == Self::INVALID_TOOL_JSON_MESSAGE
    }

    const ROW_PRESERVATION_MESSAGE: &str =
        "Kept a JSON array unchanged because pruning would remove a protected row.";

    pub(crate) fn row_preservation() -> Self {
        Self {
            code: WarningCode::SafetyDowngrade,
            severity: Severity::Warn,
            transform: Some(crate::transforms::json_prune::TRANSFORM_ID.into()),
            message: Self::ROW_PRESERVATION_MESSAGE.into(),
        }
    }

    pub(crate) fn is_row_preservation(&self) -> bool {
        self.code == WarningCode::SafetyDowngrade && self.message == Self::ROW_PRESERVATION_MESSAGE
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warn,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    UnreachableTarget,
    UnredactedContentPossible,
    SafetyDowngrade,
    SecurityFieldAltered,
    HeuristicBudgetUsed,
    PrefixModified,
    OutputEncodingIncreased,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CacheReport {
    pub boundary_kind: Option<String>,
    pub protected_bytes: usize,
    pub prefix_byte_identical: bool,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RetrievalReport {
    pub store_namespace: String,
    pub hash_algorithm: String,
    pub marker_count: usize,
    pub ttl_seconds: Option<u64>,
    pub persisted_original_bytes: usize,
    pub skipped_original_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutputSavingsReport {
    pub profile: String,
    pub estimated_output_tokens_saved: Option<usize>,
    pub measured_output_tokens_saved: Option<usize>,
    pub provenance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BypassReport {
    pub reason: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandReport {
    pub command_family: Option<String>,
    pub child_exit_code: Option<i32>,
    pub duration_ms: u64,
    pub raw_output_bytes: usize,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub stderr_mode: String,
    pub stderr_truncated: bool,
    pub compressed_output_bytes: usize,
    pub filter_pack_id: Option<String>,
    pub filter_version: Option<String>,
    pub never_worse_applied: bool,
    pub bypass_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LedgerReport {
    pub recorded: bool,
    pub scope: Option<String>,
    pub project_hash: Option<String>,
    pub record_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heuristic_estimator() -> EstimatorInfo {
        EstimatorInfo {
            backend: "heuristic".to_string(),
            model: None,
            is_exact: false,
        }
    }

    #[test]
    fn saved_tokens_and_ratio_are_derived_correctly() {
        let report = CompressionReport::new(
            18_400,
            11_900,
            heuristic_estimator(),
            Status::Compressed,
            "balanced".to_string(),
            "plain_text".to_string(),
            "general".to_string(),
            vec![],
            vec![],
        );
        assert_eq!(report.saved_tokens, 6_500);
        assert!((report.savings_ratio - 0.353_260_869_565_217_4).abs() < f64::EPSILON * 10.0);
        assert!((report.savings_pct - 35.326_086_956_521_74).abs() < 1e-9);
        assert_eq!(report.schema_version, "2.0");
    }

    #[test]
    fn zero_original_tokens_never_divides_by_zero() {
        let report = CompressionReport::new(
            0,
            0,
            heuristic_estimator(),
            Status::Passthrough,
            "balanced".to_string(),
            "plain_text".to_string(),
            "general".to_string(),
            vec![],
            vec![],
        );
        assert_eq!(report.saved_tokens, 0);
        assert_eq!(report.savings_ratio, 0.0);
        assert_eq!(report.savings_pct, 0.0);
    }

    #[test]
    fn compressed_never_exceeding_original_keeps_saved_tokens_nonnegative() {
        // saturating_sub guards against compressed_tokens > original_tokens (should never
        // happen, but the report must never panic or underflow if it does).
        let report = CompressionReport::new(
            10,
            15,
            heuristic_estimator(),
            Status::Compressed,
            "balanced".to_string(),
            "plain_text".to_string(),
            "general".to_string(),
            vec![],
            vec![],
        );
        assert_eq!(report.saved_tokens, 0);
    }

    #[test]
    fn status_serializes_inside_report_as_snake_case() {
        let report = CompressionReport::new(
            100,
            80,
            heuristic_estimator(),
            Status::Compressed,
            "balanced".to_string(),
            "plain_text".to_string(),
            "general".to_string(),
            vec![],
            vec![],
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["status"], "compressed");
        assert_eq!(json["estimator"]["backend"], "heuristic");
        assert_eq!(json["estimator"]["is_exact"], false);
    }

    #[test]
    fn quality_report_round_trips() {
        let quality = QualityReport {
            eval_profile_id: "smoke-first-consumer".to_string(),
            task_scope: "code_review".to_string(),
            validated_ratio_band: Some("0.6-0.8".to_string()),
            quality_retention: Some(0.975),
            contrastive_failure_rate: Some(0.0),
            gate_passed: true,
        };
        let json = serde_json::to_string(&quality).unwrap();
        let back: QualityReport = serde_json::from_str(&json).unwrap();
        assert_eq!(quality, back);
    }

    #[test]
    fn quality_report_without_baked_in_gate_data_round_trips_as_absent_not_zero() {
        let quality = QualityReport {
            eval_profile_id: "unvalidated".to_string(),
            task_scope: "all".to_string(),
            validated_ratio_band: None,
            quality_retention: None,
            contrastive_failure_rate: None,
            gate_passed: false,
        };
        let json = serde_json::to_value(&quality).unwrap();
        assert!(
            json["quality_retention"].is_null(),
            "absent must not serialize as 0.0"
        );
        let back: QualityReport = serde_json::from_value(json).unwrap();
        assert_eq!(quality, back);
    }

    fn assert_strict_writer_schema(schema: &serde_json::Value) {
        assert_eq!(schema["additionalProperties"], false);
        let props = &schema["properties"];
        assert_eq!(
            props["stable_prefix_sha256"],
            serde_json::json!({"type": "string", "pattern": "^[0-9a-f]{64}$"})
        );
        assert_eq!(
            props["prefix_alignment"],
            serde_json::json!({"type": "number", "minimum": 0, "maximum": 1})
        );
        for key in schema["required"].as_array().unwrap() {
            assert_ne!(key, "stable_prefix_sha256");
            assert_ne!(key, "prefix_alignment");
        }
    }

    #[test]
    fn canonical_v2_report_fixture_round_trips_without_schema_drift() {
        let expected: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/compression_report_v2.json"
        ))
        .unwrap();
        let report: CompressionReport = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(serde_json::to_value(report).unwrap(), expected);

        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/compression_report_v2.schema.json"
        ))
        .unwrap();
        assert_strict_writer_schema(&schema);
        let expected_keys = expected.as_object().unwrap().keys().collect::<Vec<_>>();
        let schema_keys = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| {
                !matches!(
                    key.as_str(),
                    "feature_digest" | "stable_prefix_sha256" | "prefix_alignment"
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(schema_keys, expected_keys);
        assert_eq!(
            schema["required"].as_array().unwrap().len(),
            expected_keys.len()
        );
    }

    #[test]
    fn canonical_v2_1_writer_fixture_round_trips_with_strict_unit_fields() {
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v2_1_writer.json");
        let expected: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let report = CompressionReport::parse_versioned(bytes).unwrap();
        assert_eq!(report.reverted_units, Some(1));
        assert_eq!(
            report.units[0].lossless_proof.as_deref(),
            Some("json_roundtrip")
        );
        assert_eq!(report.units[1].sha256_before, report.units[1].sha256_after);
        assert_eq!(serde_json::to_value(report).unwrap(), expected);
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/compression_report_v2_1.schema.json"
        ))
        .unwrap();
        assert_eq!(
            schema["properties"]["schema_version"]["const"],
            UNIT_SCHEMA_VERSION
        );
        assert_strict_writer_schema(&schema);
        assert_eq!(
            schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|key| !matches!(
                    key.as_str(),
                    "feature_digest" | "stable_prefix_sha256" | "prefix_alignment"
                ))
                .collect::<Vec<_>>(),
            expected.as_object().unwrap().keys().collect::<Vec<_>>(),
        );
        let unit_schema = &schema["$defs"]["unit"];
        assert_eq!(unit_schema["additionalProperties"], false);
        for unit in expected["units"].as_array().unwrap() {
            for name in unit.as_object().unwrap().keys() {
                assert!(unit_schema["properties"].get(name).is_some(), "{name}");
            }
            for name in unit_schema["required"].as_array().unwrap() {
                assert!(unit.get(name.as_str().unwrap()).is_some(), "{name}");
            }
        }
    }

    #[test]
    fn versioned_report_prefix_round_trips() {
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v2_2_writer.json");
        let mut wire: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        wire["stable_prefix_sha256"] = "a".repeat(64).into();
        wire["prefix_alignment"] = 0.75.into();
        let report =
            CompressionReport::parse_versioned(&serde_json::to_vec(&wire).unwrap()).unwrap();
        assert_eq!(report.prefix_alignment, Some(0.75));
        assert_eq!(report.stable_prefix_sha256, Some("a".repeat(64)));
        let round_trip = serde_json::to_value(report).unwrap();
        assert_eq!(
            round_trip["stable_prefix_sha256"],
            wire["stable_prefix_sha256"]
        );
        assert_eq!(round_trip["prefix_alignment"], wire["prefix_alignment"]);
        wire["prefix_alignment"] = 1.01.into();
        assert!(CompressionReport::parse_versioned(&serde_json::to_vec(&wire).unwrap()).is_err());
        wire["prefix_alignment"] = 0.0.into();
        wire["stable_prefix_sha256"] = "A".repeat(64).into();
        assert!(CompressionReport::parse_versioned(&serde_json::to_vec(&wire).unwrap()).is_err());
    }

    #[test]
    fn versioned_report_rejects_noncanonical_feature_digests() {
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v2_2_writer.json");
        let mut wire: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        for invalid in ["a".repeat(63), "A".repeat(64), "g".repeat(64)] {
            wire["feature_digest"] = invalid.into();
            assert!(matches!(
                CompressionReport::parse_versioned(&serde_json::to_vec(&wire).unwrap()),
                Err(ReportParseError::Malformed)
            ));
        }
    }

    #[test]
    fn canonical_v2_2_writer_round_trips_with_fidelity_and_optional_units() {
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v2_2_writer.json");
        let mut expected: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let report = CompressionReport::parse_versioned(bytes).unwrap();
        assert_eq!(report.schema_version, FIDELITY_SCHEMA_VERSION);
        assert_eq!(report.fidelity, Some(Fidelity::Lossless));
        assert_eq!(report.feature_digest.as_deref().unwrap().len(), 64);
        assert_eq!(serde_json::to_value(report).unwrap(), expected);

        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/compression_report_v2_2.schema.json"
        ))
        .unwrap();
        assert_strict_writer_schema(&schema);
        let props = schema["properties"].as_object().unwrap();
        assert_eq!(props["schema_version"]["const"], FIDELITY_SCHEMA_VERSION);
        assert_eq!(
            props
                .keys()
                .filter(|key| !matches!(
                    key.as_str(),
                    "mode"
                        | "would_save"
                        | "sdk_accounting"
                        | "passthrough"
                        | "stable_prefix_sha256"
                        | "prefix_alignment"
                ))
                .collect::<Vec<_>>(),
            expected.as_object().unwrap().keys().collect::<Vec<_>>(),
        );
        assert_eq!(
            props["mode"]["enum"],
            serde_json::json!(["optimize", "observe", "passthrough"])
        );
        assert_eq!(
            schema["dependentRequired"]["would_save"],
            serde_json::json!(["mode"])
        );
        let mut mode_fixture = expected.clone();
        mode_fixture["mode"] = "observe".into();
        mode_fixture["would_save"] = 0.into();
        let observed =
            CompressionReport::parse_versioned(&serde_json::to_vec(&mode_fixture).unwrap())
                .unwrap();
        assert_eq!(observed.mode, Some(SupportMode::Observe));
        assert_eq!(observed.would_save, Some(0));
        assert_eq!(serde_json::to_value(observed).unwrap(), mode_fixture);
        let mut audio_fixture = expected.clone();
        audio_fixture["estimator"]["is_exact"] = false.into();
        audio_fixture["passthrough"] = serde_json::json!([{
            "kind":"audio", "path":"/messages/1/content/0", "token_count":{"tokens":null,"basis":"unavailable"}
        }]);
        let audio =
            CompressionReport::parse_versioned(&serde_json::to_vec(&audio_fixture).unwrap())
                .unwrap();
        assert_eq!(
            audio.passthrough[0].token_count,
            crate::fit::TokenCount::unavailable()
        );
        assert_eq!(serde_json::to_value(audio).unwrap(), audio_fixture);
        for field in ["units", "reverted_units"] {
            expected.as_object_mut().unwrap().shift_remove(field);
        }
        expected
            .as_object_mut()
            .unwrap()
            .shift_remove("feature_digest");
        let ordinary =
            CompressionReport::parse_versioned(&serde_json::to_vec(&expected).unwrap()).unwrap();
        assert!(ordinary.feature_digest.is_none());
        assert_eq!(serde_json::to_value(ordinary).unwrap(), expected);
        for required in schema["required"].as_array().unwrap() {
            assert!(expected.get(required.as_str().unwrap()).is_some());
        }
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("fidelity"))
        );
        let serialized = [Fidelity::Lossless, Fidelity::Reversible, Fidelity::Lossy]
            .map(|mode| serde_json::to_value(mode).unwrap());
        assert_eq!(props["fidelity"]["enum"].as_array().unwrap(), &serialized);
        assert_eq!(
            schema["$defs"]["unit"]["properties"]["fidelity"]["enum"],
            serde_json::json!(&serialized[1..])
        );
    }

    #[test]
    fn archived_v1_mode_is_not_read_as_a_current_support_level() {
        let mut fixture: serde_json::Value = serde_json::from_slice(include_bytes!(
            "../../../tests/fixtures/compression_report_v1.json"
        ))
        .unwrap();
        fixture["preset"] = "aggressive".into();
        let report =
            CompressionReport::parse_versioned(&serde_json::to_vec(&fixture).unwrap()).unwrap();
        assert_eq!(report.preset, "aggressive");
        assert_eq!(report.mode, None);
    }

    // --- EP-02: the versioned reader, old receipts, and unavailable values --------
    //
    // These close the deliberately-open item: a reader must know which schema versions it
    // understands *before* it exposes numbers, and an unavailable value must never surface as a
    // plausible-looking zero.

    #[test]
    fn the_shipped_v1_receipt_fixture_is_still_readable() {
        // v1 predates several sections; every one of them is absent there, and absence must parse
        // as "unknown", not as a zero.
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v1.json");
        let report = CompressionReport::parse_versioned(bytes)
            .expect("the shipped v1 receipt must remain readable");

        assert_eq!(report.schema_version, "1.0");
        assert_eq!(report.original_tokens, 4);
        assert_eq!(report.savings_ratio, 0.0);
        assert!(
            report.estimator.model.is_none(),
            "v1 has no model; must not be invented"
        );
    }

    #[test]
    fn absent_v1_sections_parse_as_unknown_rather_than_as_zero() {
        // This is the property the item is really about: in a numeric-only schema, an absent
        // section must stay absent. A reader that defaulted these to 0 would report "we measured
        // zero" for something it never measured.
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v1.json");
        let report = CompressionReport::parse_versioned(bytes).unwrap();
        let json = serde_json::to_value(&report).unwrap();

        for key in [
            "request_id",
            "pipeline",
            "quality",
            "budget",
            "encoding",
            "pruning",
            "cache",
            "retrieval",
            "output_savings",
            "bypass",
            "command",
            "ledger",
        ] {
            assert!(
                json[key].is_null(),
                "absent section {key:?} was exposed as a value: {json:?}"
            );
        }
        assert_eq!(report.quality, None);
        assert_eq!(report.retrieval, None);
    }

    #[test]
    fn an_absent_nested_metric_does_not_become_a_number_after_a_round_trip() {
        // The numeric trap in its purest form: `Option<f64>` that serializes as `0.0` reads as a
        // real measurement of zero.
        let quality = QualityReport {
            eval_profile_id: "smoke".to_string(),
            task_scope: "all".to_string(),
            validated_ratio_band: None,
            quality_retention: None,
            contrastive_failure_rate: None,
            gate_passed: false,
        };
        let json = serde_json::to_value(&quality).unwrap();
        assert!(json["quality_retention"].is_null());

        let back: QualityReport = serde_json::from_value(json).unwrap();
        assert_eq!(back.quality_retention, None);
        assert!(serde_json::to_value(&back).unwrap()["quality_retention"].is_null());
    }

    #[test]
    fn a_v1_receipt_survives_read_then_write_without_gaining_or_losing_numbers() {
        // Reading an old receipt and writing it back must not silently upgrade it into a v2 claim.
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v1.json");
        let report = CompressionReport::parse_versioned(bytes).unwrap();
        let written = serde_json::to_vec(&report).unwrap();
        let reread = CompressionReport::parse_versioned(&written).unwrap();
        assert_eq!(reread, report, "a read/write cycle changed the receipt");
        assert_eq!(reread.schema_version, "1.0");
    }

    #[test]
    fn the_current_v2_receipt_fixture_is_readable_by_the_versioned_reader() {
        let bytes = include_bytes!("../../../tests/fixtures/compression_report_v2.json");
        let report = CompressionReport::parse_versioned(bytes).unwrap();
        assert_eq!(report.schema_version, CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn an_unknown_future_schema_version_is_refused_rather_than_best_effort_parsed() {
        // The whole point of versioning the reader. A v3 receipt may make numbers optional;
        // parsing it anyway would turn "absent" into a number this build cannot justify.
        let mut value: serde_json::Value = serde_json::from_slice(include_bytes!(
            "../../../tests/fixtures/compression_report_v2.json"
        ))
        .unwrap();
        value["schema_version"] = serde_json::json!("3.0");
        let bytes = serde_json::to_vec(&value).unwrap();

        assert_eq!(
            CompressionReport::parse_versioned(&bytes),
            Err(ReportParseError::UnsupportedVersion {
                got: "3.0".to_string()
            })
        );
    }

    #[test]
    fn a_receipt_with_no_schema_version_is_malformed_rather_than_assumed_current() {
        // Defaulting an absent version to "the one I write" would let an unrelated document be
        // read as a receipt.
        let value = serde_json::json!({"original_tokens": 1, "compressed_tokens": 1});
        let bytes = serde_json::to_vec(&value).unwrap();
        assert_eq!(
            CompressionReport::parse_versioned(&bytes),
            Err(ReportParseError::Malformed)
        );
    }

    #[test]
    fn bytes_that_are_not_a_receipt_are_malformed() {
        assert_eq!(
            CompressionReport::parse_versioned(b"not json at all"),
            Err(ReportParseError::Malformed)
        );
    }

    #[test]
    fn every_supported_version_is_actually_supported_by_the_reader() {
        // Keeps the constant honest: a version listed as readable but not handled would be a
        // silent promise.
        for version in SUPPORTED_SCHEMA_VERSIONS {
            let mut value: serde_json::Value = serde_json::from_slice(include_bytes!(
                "../../../tests/fixtures/compression_report_v2.json"
            ))
            .unwrap();
            value["schema_version"] = serde_json::json!(version);
            let bytes = serde_json::to_vec(&value).unwrap();
            assert!(
                CompressionReport::parse_versioned(&bytes).is_ok(),
                "{version:?} is listed as supported but the reader rejected it"
            );
        }
    }

    #[test]
    fn v2_family_receipts_read_fixed_fields_and_ignore_additions() {
        let fixtures: &[(&[u8], &str, usize)] = &[
            (
                include_bytes!("../../../tests/fixtures/compression_report_v2.json"),
                "2.0",
                28,
            ),
            (
                include_bytes!("../../../tests/fixtures/compression_report_v2_1.json"),
                "2.1",
                19,
            ),
            (
                include_bytes!("../../../tests/fixtures/compression_report_v2_9.json"),
                "2.9",
                27,
            ),
        ];
        for &(data, version, tokens) in fixtures {
            let report = CompressionReport::parse_versioned(data).unwrap();
            assert_eq!(report.schema_version, version);
            assert_eq!(report.compressed_tokens, tokens);
            assert!(report.estimator.is_exact);
        }
        let future = include_str!("../../../tests/fixtures/compression_report_v2_9.json");
        for version in ["1.9", "2.", "2.9.0", "2.9\\n", "3.0"] {
            let invalid = future.replace("2.9", version);
            assert!(matches!(
                CompressionReport::parse_versioned(invalid.as_bytes()),
                Err(ReportParseError::UnsupportedVersion { .. })
            ));
        }
    }
}

/// Signed measurements are separate from the legacy nonnegative savings receipt.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OutputDelta {
    pub schema_version: String,
    pub baseline_tokens: usize,
    pub shaped_tokens: usize,
    pub delta_tokens: i64,
    pub estimator: EstimatorInfo,
}
