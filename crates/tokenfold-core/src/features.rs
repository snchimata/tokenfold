//! Input-independent compression feature policy used for status and receipt correlation.

use serde::Serialize;

use crate::budget::{CompressionPolicy, Fidelity, Representation};
use crate::codec::OutputEncoding;
pub use crate::modes::FeatureReason;
use crate::modes::{ALL_ENTRIES, REDACTION_ID, REDACTION_VERSION};
use crate::pipeline::{mode_label, task_scope_label};
use crate::retrieval_store::hex_sha256;
use crate::transforms::{json_fold, json_prune};

pub const SNAPSHOT_VERSION: &str = "1.0";

/// The canonical on-wire form of a feature digest or a SHA-256 pin.
pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FeatureStatus {
    pub id: &'static str,
    pub version: &'static str,
    pub experimental: bool,
    pub enabled: bool,
    pub reason: FeatureReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_savings_ratio: Option<f64>,
}

impl FeatureStatus {
    fn new(
        id: &'static str,
        version: &'static str,
        experimental: bool,
        reason: FeatureReason,
    ) -> Self {
        Self {
            id,
            version,
            experimental,
            enabled: reason.is_enabled(),
            reason,
            max_savings_ratio: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FeatureSnapshot {
    pub snapshot_version: &'static str,
    pub feature_digest: String,
    #[serde(flatten)]
    pub settings: FeatureSettings,
    pub features: Vec<FeatureStatus>,
}

/// Only portable policy settings. No paths, namespaces, credentials, payload-derived data,
/// arbitrary options, timestamps, resource handles or platform-specific configuration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FeatureSettings {
    pub preset: &'static str,
    pub task_scope: &'static str,
    pub fidelity: Option<Fidelity>,
    pub representation: Option<Representation>,
    pub encoding: OutputEncoding,
    pub target_tokens: Option<usize>,
    pub reserve_output_tokens: usize,
    pub require_target: bool,
    pub deadline_ms: Option<u64>,
    pub experimental: bool,
    pub min_unit_tokens: usize,
    pub min_lossy_tokens: usize,
    pub min_items: usize,
    pub shell_lossy_min_chars: usize,
    pub preserve_latest_user_message: bool,
    pub compress_system: bool,
    pub compress_user_messages: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frozen_prefix_messages: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_exclusions_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protect_reads: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_lifecycle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_recent_turns: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_pruning_digest: Option<String>,
    pub store_originals: bool,
    pub keep_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_ranked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protects_matching_rows: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sdk_tokenizer: Option<crate::models::ModelTokenizer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sdk_tokenizer_is_exact: Option<bool>,
}

/// The digest identifies capabilities and configured limits, not which transforms ran or saved
/// tokens for a particular payload. The ordered catalog and fixed-field digest input are
/// independent of hash-map iteration, OS paths, config source, and user input.
pub fn snapshot(policy: &CompressionPolicy) -> FeatureSnapshot {
    let text_selection = policy.text_selection_enabled();
    let record_selection = policy.record_selection_enabled();
    let search_selection = policy.search_selection_enabled();
    let log_selection = policy.log_selection_enabled();
    let diff_selection = policy.diff_selection_enabled();
    let ranking = policy.pruning_enabled()
        || text_selection
        || record_selection
        || search_selection
        || policy.table_selection_enabled()
        || log_selection
        || diff_selection;
    let settings = FeatureSettings {
        preset: mode_label(policy.preset),
        task_scope: task_scope_label(policy.task_scope),
        fidelity: policy.fidelity,
        representation: policy.representation,
        encoding: policy.encoding,
        target_tokens: policy.target_tokens,
        reserve_output_tokens: policy.reserve_output_tokens,
        require_target: policy.require_target,
        deadline_ms: policy.deadline_ms,
        experimental: policy.experimental,
        min_unit_tokens: policy.thresholds.min_unit_tokens,
        min_lossy_tokens: policy.thresholds.min_lossy_tokens,
        min_items: policy.thresholds.min_items,
        shell_lossy_min_chars: policy.thresholds.shell_lossy_min_chars,
        preserve_latest_user_message: policy.preserve_latest_user_message,
        compress_system: policy.role_policy.compress_system,
        compress_user_messages: policy.role_policy.compress_user_messages,
        frozen_prefix_messages: Some(policy.role_policy.frozen_prefix_messages).filter(|&n| n != 0),
        tool_exclusions_digest: if let Some(paths) = &policy.sdk_allowed_unit_paths {
            Some(hex_sha256(
                &serde_json::to_vec(&(&policy.excluded_tools, &policy.protection_rules, paths))
                    .expect("unit exclusions are serializable"),
            ))
        } else if !policy.protection_rules.is_empty() {
            Some(hex_sha256(
                &serde_json::to_vec(&(&policy.excluded_tools, &policy.protection_rules))
                    .expect("protection rules are serializable"),
            ))
        } else {
            (!policy.excluded_tools.is_empty()).then(|| {
                hex_sha256(
                    &serde_json::to_vec(&policy.excluded_tools).expect("tool names are strings"),
                )
            })
        },
        protect_reads: (!policy.protect_reads).then_some(false),
        read_lifecycle: policy.read_lifecycle.then_some(true),
        protect_recent_turns: Some(policy.protect_recent_turns).filter(|&turns| turns != 0),
        tool_pruning_digest: (!policy.tool_pruning.is_empty()).then(|| {
            hex_sha256(
                &serde_json::to_vec(&policy.tool_pruning).expect("tool limits are serializable"),
            )
        }),
        store_originals: policy.store_originals,
        keep_ratio: ranking.then_some(policy.lossy_ratio),
        query_ranked: (text_selection
            || record_selection
            || search_selection
            || ((log_selection || policy.table_selection_enabled())
                && policy.prose_query().is_some())
            || (policy.pruning_enabled() && policy.pruning_query.is_some()))
        .then_some(true),
        protects_matching_rows: policy.preserve_patterns.is_some().then_some(true),
        sdk_tokenizer: policy.sdk_model.map(|model| model.tokenizer),
        sdk_tokenizer_is_exact: policy.sdk_model.map(|model| model.is_exact),
    };
    let mut features = Vec::with_capacity(ALL_ENTRIES.len() + 2);
    features.push(FeatureStatus::new(
        REDACTION_ID,
        REDACTION_VERSION,
        false,
        FeatureReason::Mandatory,
    ));
    for entry in ALL_ENTRIES {
        let selection = entry.selection(
            policy.preset,
            policy.task_scope,
            policy.experimental,
            &policy.enable,
            &policy.disabled,
        );
        let max_ratio = entry.max_ratio_for(policy.preset);
        let reason = if selection == FeatureReason::Disabled {
            selection
        } else if !entry.allows_fidelity(policy.fidelity) {
            FeatureReason::FidelityDenied
        } else if !entry.allows_representation(policy.representation) {
            FeatureReason::RepresentationDenied
        } else if selection.is_enabled() && max_ratio == 0.0 {
            FeatureReason::PresetBound
        } else {
            selection
        };
        let mut status = FeatureStatus::new(
            entry.transform_id.as_str(),
            entry.version,
            entry.experimental,
            reason,
        );
        status.max_savings_ratio = Some(max_ratio);
        features.push(status);
        if entry.transform_id.as_str() == json_fold::TRANSFORM_ID
            && policy.enable.iter().any(|id| id == json_fold::FIXED_ID)
        {
            let reason = if policy.disabled.iter().any(|id| id == json_fold::FIXED_ID) {
                FeatureReason::Disabled
            } else if !reason.is_enabled() {
                reason
            } else if policy.fidelity != Some(Fidelity::Lossless) {
                FeatureReason::FidelityDenied
            } else if policy.representation != Some(Representation::Folded) {
                FeatureReason::RepresentationDenied
            } else {
                FeatureReason::Explicit
            };
            features.push(FeatureStatus::new(
                json_fold::FIXED_ID,
                "1.0.0",
                true,
                reason,
            ));
        }
    }
    let pruning = if policy
        .disabled
        .iter()
        .any(|id| id == json_prune::TRANSFORM_ID)
    {
        FeatureReason::Disabled
    } else if policy.fidelity == Some(Fidelity::Lossless) {
        FeatureReason::FidelityDenied
    } else if policy.pruning_enabled() {
        FeatureReason::Explicit
    } else {
        FeatureReason::DefaultOff
    };
    features.push(FeatureStatus::new(
        json_prune::TRANSFORM_ID,
        json_prune::TRANSFORM_VERSION,
        false,
        pruning,
    ));
    if policy
        .enable
        .iter()
        .any(|id| id == crate::modes::CROSS_TURN_DEDUP_ID)
    {
        features.push(FeatureStatus::new(
            crate::modes::CROSS_TURN_DEDUP_ID,
            "1.0.0",
            false,
            if policy.cross_turn_dedup_enabled() {
                FeatureReason::Explicit
            } else {
                FeatureReason::Disabled
            },
        ));
    }
    if policy
        .enable
        .iter()
        .any(|id| id == crate::transforms::json_numeric_summary::ID)
    {
        features.push(FeatureStatus::new(
            crate::transforms::json_numeric_summary::ID,
            crate::transforms::json_numeric_summary::VERSION,
            false,
            if policy.numeric_summary_enabled() {
                FeatureReason::Explicit
            } else {
                FeatureReason::Disabled
            },
        ));
    }
    for (id, version, enabled) in [
        #[cfg(feature = "html")]
        (
            crate::transforms::html::TRANSFORM_ID,
            crate::transforms::html::TRANSFORM_VERSION,
            policy.html_extraction_enabled(),
        ),
        (
            crate::transforms::table::TRANSFORM_ID,
            crate::transforms::table::TRANSFORM_VERSION,
            policy.table_selection_enabled(),
        ),
        (
            crate::transforms::config::TRANSFORM_ID,
            crate::transforms::config::TRANSFORM_VERSION,
            policy.config_compact_enabled(),
        ),
    ] {
        if policy.enable.iter().any(|value| value == id) {
            features.push(FeatureStatus::new(
                id,
                version,
                false,
                if enabled {
                    FeatureReason::Explicit
                } else {
                    FeatureReason::Disabled
                },
            ));
        }
    }
    if policy.fidelity == Some(Fidelity::Reversible) && policy.pruning.is_some() {
        features.push(FeatureStatus::new(
            crate::transforms::json_string_offload::TRANSFORM_ID,
            crate::transforms::json_string_offload::TRANSFORM_VERSION,
            false,
            if policy.large_string_offload_enabled() {
                FeatureReason::Explicit
            } else {
                FeatureReason::Disabled
            },
        ));
        features.push(FeatureStatus::new(
            crate::transforms::log_select::TRANSFORM_ID,
            crate::transforms::log_select::TRANSFORM_VERSION,
            false,
            if log_selection {
                FeatureReason::Explicit
            } else {
                FeatureReason::Disabled
            },
        ));
        features.push(FeatureStatus::new(
            crate::transforms::diff::SELECT_ID,
            crate::transforms::diff::SELECT_VERSION,
            false,
            if diff_selection {
                FeatureReason::Explicit
            } else {
                FeatureReason::Disabled
            },
        ));
    }
    if policy.fidelity == Some(Fidelity::Reversible) && policy.prose_query().is_some() {
        for (id, version, enabled) in [
            (
                crate::transforms::text_select::TRANSFORM_ID,
                crate::transforms::text_select::TRANSFORM_VERSION,
                text_selection,
            ),
            (
                crate::transforms::record_select::TRANSFORM_ID,
                crate::transforms::record_select::TRANSFORM_VERSION,
                record_selection,
            ),
            (
                crate::transforms::search::SELECT_ID,
                crate::transforms::search::SELECT_VERSION,
                search_selection,
            ),
        ] {
            features.push(FeatureStatus::new(
                id,
                version,
                false,
                if enabled {
                    FeatureReason::Explicit
                } else {
                    FeatureReason::Disabled
                },
            ));
        }
    }
    let bytes = serde_json::to_vec(&(SNAPSHOT_VERSION, &settings, &features))
        .expect("the feature snapshot contains only JSON-compatible fields");
    FeatureSnapshot {
        snapshot_version: SNAPSHOT_VERSION,
        feature_digest: hex_sha256(&bytes),
        settings,
        features,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_column_status_requires_the_parent_fold() {
        let mut policy = CompressionPolicy::builder()
            .representation(Representation::Folded)
            .fidelity(Fidelity::Lossless)
            .enable(json_fold::TRANSFORM_ID)
            .enable(json_fold::FIXED_ID)
            .build()
            .unwrap();
        let status = |policy: &CompressionPolicy| {
            snapshot(policy)
                .features
                .into_iter()
                .find(|f| f.id == json_fold::FIXED_ID)
                .unwrap()
        };
        assert!(status(&policy).experimental);
        assert!(status(&policy).enabled);
        policy.disabled.push(json_fold::TRANSFORM_ID.into());
        assert!(!status(&policy).enabled);
    }

    #[test]
    fn canonical_native_policy_digest_has_a_portable_golden_value() {
        let policy = CompressionPolicy::builder()
            .representation(Representation::Json)
            .fidelity(Fidelity::Lossless)
            .build()
            .unwrap();
        // The ordered digest includes disabled features, including terminal_cleanup 1.2.
        let snapshot = snapshot(&policy);
        let table = snapshot
            .features
            .iter()
            .find(|f| f.id == "table_fold")
            .unwrap();
        assert_eq!(table.reason, FeatureReason::DefaultOff);
        assert!(!table.enabled);
        assert_eq!(
            snapshot.feature_digest,
            "b2be345475ab59d6dcd8e20f6a6f1aed785ce99ffcc915aa25e05770993a0e4a"
        );
    }

    #[test]
    fn read_lifecycle_is_opt_in_and_partitions_policy_identity() {
        let default = CompressionPolicy::builder().build().unwrap();
        let read = |enabled| {
            snapshot(
                &CompressionPolicy::builder()
                    .read_lifecycle(enabled)
                    .build()
                    .unwrap(),
            )
        };
        assert!(!default.read_lifecycle);
        assert_eq!(snapshot(&default), read(false));
        assert_ne!(read(true).feature_digest, read(false).feature_digest);
    }

    #[test]
    fn digest_is_independent_of_list_order_duplicates_and_local_paths() {
        let policy = |disabled: &[&str], dir, namespace| {
            disabled
                .iter()
                .fold(
                    CompressionPolicy::builder()
                        .representation(Representation::Json)
                        .fidelity(Fidelity::Lossless)
                        .retrieval_store_path(Some(std::path::PathBuf::from(dir)))
                        .retrieval_namespace(namespace),
                    |builder, id| builder.disable(*id),
                )
                .build()
                .unwrap()
        };
        let first = policy(
            &["log_compaction", "json_minify"],
            "D:/private-store",
            "first",
        );
        let second = policy(
            &["json_minify", "log_compaction", "json_minify"],
            "/tmp/other-store",
            "second",
        );
        assert_eq!(snapshot(&first), snapshot(&second));
        let clean = serde_json::to_string(&snapshot(&first)).unwrap();
        assert!(
            !clean.contains("private-store") && !clean.contains("first"),
            "{clean}"
        );
    }

    #[test]
    fn a_zero_preset_cap_cannot_be_overridden_into_a_saving_mode() {
        let policy = CompressionPolicy::builder()
            .preset(crate::Preset::Conservative)
            .fidelity(Fidelity::Lossless)
            .representation(Representation::Folded)
            .enable("json_field_fold")
            .build()
            .unwrap();
        let features = snapshot(&policy).features;
        let fold = features
            .iter()
            .find(|feature| feature.id == "json_field_fold")
            .unwrap();
        assert_eq!(fold.reason, FeatureReason::PresetBound);
        assert!(!fold.enabled);
    }
}
