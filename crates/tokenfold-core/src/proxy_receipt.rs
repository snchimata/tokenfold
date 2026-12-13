//! Canonical metadata-only proxy receipts shared by retention and offline inspection.

use std::io::{self, Read};

use serde::{Deserialize, Serialize};

use crate::Fidelity;
use crate::features::is_digest;
use crate::report::{BudgetStatus, CompressionReport};
use crate::status::Status;

pub const MAX_RECEIPT_BYTES: u64 = 4096;
pub const SUFFIX: &str = ".receipt.json";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Surface {
    Local,
    Provider,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    TokenfoldProxyReceipt,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptBudget {
    status: BudgetStatus,
    target_tokens: Option<usize>,
    protected_floor: usize,
    achieved_tokens: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    kind: Kind,
    schema_version: u8,
    pub request_id: String,
    surface: Surface,
    status: Status,
    fidelity: Option<Fidelity>,
    original_tokens: usize,
    compressed_tokens: usize,
    saved_tokens: usize,
    estimator_is_exact: bool,
    budget: Option<ReceiptBudget>,
    modified_units: Option<usize>,
    retrieval_markers: usize,
    redacted: bool,
    // Old version-1 receipts must still serialize to their original bytes for retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    diff: Option<ByteDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retrieval_cost: Option<RetrievalCost>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stabilization: Vec<String>,
    // Only the live report can authorize computing a diff; never infer storage from a marker.
    #[serde(skip)]
    stored_bytes: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ByteDiff {
    prefix_bytes: usize,
    removed_bytes: usize,
    inserted_bytes: usize,
    suffix_bytes: usize,
    persisted_original_bytes: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetrievalCost {
    extra_tokens: Option<usize>,
    net_saved_tokens: Option<i64>,
}

impl Receipt {
    pub fn record_retrieval_cost(&mut self, extra_tokens: Option<usize>) {
        self.retrieval_cost = Some(RetrievalCost {
            extra_tokens,
            net_saved_tokens: extra_tokens
                .and_then(|n| i64::try_from(self.saved_tokens as i128 - n as i128).ok()),
        });
    }

    fn valid_cost(&self) -> bool {
        self.retrieval_cost.as_ref().is_none_or(|cost| {
            matches!(self.surface, Surface::Provider)
                && self.retrieval_markers > 0
                && match (cost.extra_tokens, cost.net_saved_tokens) {
                    (Some(extra), Some(net)) => {
                        self.saved_tokens as i128 - extra as i128 == i128::from(net)
                    }
                    (None, None) => true,
                    _ => false,
                }
        })
    }

    pub fn from_report(id: String, local: bool, report: &CompressionReport) -> Option<Self> {
        if report.saved_tokens
            != report
                .original_tokens
                .saturating_sub(report.compressed_tokens)
        {
            return None;
        }
        let feature_digest = report.feature_digest.clone()?;
        Some(Self {
            kind: Kind::TokenfoldProxyReceipt,
            schema_version: 1,
            request_id: id,
            surface: if local {
                Surface::Local
            } else {
                Surface::Provider
            },
            status: report.status.clone(),
            fidelity: report.fidelity,
            original_tokens: report.original_tokens,
            compressed_tokens: report.compressed_tokens,
            saved_tokens: report.saved_tokens,
            estimator_is_exact: report.estimator.is_exact,
            budget: report.budget.as_ref().map(|budget| ReceiptBudget {
                status: budget.status,
                target_tokens: budget.target_tokens,
                protected_floor: budget.protected_floor,
                achieved_tokens: budget.achieved_tokens,
            }),
            modified_units: (!report.units.is_empty()).then(|| {
                report
                    .units
                    .iter()
                    .filter(|unit| unit.sha256_before != unit.sha256_after)
                    .count()
            }),
            retrieval_markers: report
                .retrieval
                .as_ref()
                .map_or(0, |retrieval| retrieval.marker_count),
            redacted: report.redaction_applied(),
            diff: None,
            retrieval_cost: None,
            stabilization: Vec::new(),
            stored_bytes: report
                .retrieval
                .as_ref()
                .map_or(0, |r| r.persisted_original_bytes),
            feature_digest: Some(feature_digest),
        })
    }

    /// Summarize one replacement span in bytes, without retaining any content or hashes.
    #[must_use]
    pub fn with_diff(mut self, before: &[u8], after: &[u8]) -> Self {
        if self.redacted
            || self.retrieval_markers == 0
            || self.stored_bytes == 0
            || self.status != Status::Compressed
        {
            return self;
        }
        let prefix_bytes = before.iter().zip(after).take_while(|(a, b)| a == b).count();
        if prefix_bytes == before.len() && prefix_bytes == after.len() {
            return self;
        }
        let suffix_bytes = before[prefix_bytes..]
            .iter()
            .rev()
            .zip(after[prefix_bytes..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        self.diff = Some(ByteDiff {
            prefix_bytes,
            removed_bytes: before.len() - prefix_bytes - suffix_bytes,
            inserted_bytes: after.len() - prefix_bytes - suffix_bytes,
            suffix_bytes,
            persisted_original_bytes: self.stored_bytes,
        });
        self
    }

    fn valid_diff(&self) -> bool {
        self.diff.as_ref().is_none_or(|d| {
            !self.redacted
                && self.status == Status::Compressed
                && self.feature_digest.is_some()
                && self.retrieval_markers > 0
                && d.persisted_original_bytes > 0
                && (d.removed_bytes > 0 || d.inserted_bytes > 0)
                && d.prefix_bytes
                    .checked_add(d.suffix_bytes)
                    .and_then(|common| common.checked_add(d.removed_bytes.max(d.inserted_bytes)))
                    .is_some()
        })
    }

    pub fn with_stabilization(mut self, labels: &[&str]) -> Self {
        self.stabilization = labels.iter().map(|s| (*s).to_owned()).collect();
        self
    }

    fn valid_stabilization(&self) -> bool {
        let mut allowed = ["tool", "function", "schema"].into_iter();
        self.stabilization.is_empty()
            || (matches!(self.surface, Surface::Provider)
                && matches!(self.fidelity, Some(Fidelity::Lossy))
                && self.feature_digest.is_some()
                && self
                    .stabilization
                    .iter()
                    .all(|label| allowed.any(|valid| valid == label)))
    }

    pub fn observation(
        id: String,
        original: usize,
        compressed: usize,
        redacted: bool,
        fidelity: Fidelity,
        feature_digest: String,
    ) -> Self {
        Self {
            kind: Kind::TokenfoldProxyReceipt,
            schema_version: 1,
            request_id: id,
            surface: Surface::Provider,
            status: Status::Compressed,
            fidelity: Some(fidelity),
            original_tokens: original,
            compressed_tokens: compressed,
            saved_tokens: original.saturating_sub(compressed),
            estimator_is_exact: false,
            budget: None,
            modified_units: None,
            retrieval_markers: 0,
            redacted,
            diff: None,
            retrieval_cost: None,
            stabilization: Vec::new(),
            stored_bytes: 0,
            feature_digest: Some(feature_digest),
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

pub fn read_verified(file: impl Read) -> io::Result<Receipt> {
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 <= MAX_RECEIPT_BYTES
        && let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes)
        && receipt.schema_version == 1
        && valid_id(&receipt.request_id)
        && receipt.valid_diff()
        && receipt.saved_tokens
            == receipt
                .original_tokens
                .saturating_sub(receipt.compressed_tokens)
        && receipt.valid_cost()
        && receipt.valid_stabilization()
        && receipt.feature_digest.as_deref().is_none_or(is_digest)
        && serde_json::to_vec(&receipt)? == bytes
    {
        return Ok(receipt);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "unrecognized receipt",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::RetrievalReport;
    use crate::token_estimator::{ByteHeuristicEstimator, TokenEstimator};

    fn report_fixture(markers: usize, stored: usize) -> CompressionReport {
        let mut report = CompressionReport::new(
            20,
            10,
            ByteHeuristicEstimator.info(),
            Status::Compressed,
            "balanced".into(),
            "json".into(),
            "proxy".into(),
            vec![],
            vec![],
        );
        report.feature_digest = Some("ab".repeat(32));
        report.retrieval = Some(RetrievalReport {
            store_namespace: "private".into(),
            hash_algorithm: "sha256".into(),
            marker_count: markers,
            ttl_seconds: None,
            persisted_original_bytes: stored,
            skipped_original_bytes: 0,
        });
        report
    }

    fn fixture(markers: usize, stored: usize) -> Receipt {
        Receipt::from_report(
            "0123456789abcdef".into(),
            false,
            &report_fixture(markers, stored),
        )
        .unwrap()
    }

    #[test]
    fn stabilization_labels_are_ordered_and_closed() {
        for (labels, valid) in [
            (vec!["tool", "schema"], true),
            (vec!["schema", "function"], false),
            (vec!["tool", "tool"], false),
            (vec!["unknown"], false),
        ] {
            let receipt = Receipt::observation(
                "0123456789abcdef".into(),
                40,
                40,
                false,
                Fidelity::Lossy,
                "ab".repeat(32),
            )
            .with_stabilization(&labels);
            assert_eq!(
                read_verified(serde_json::to_vec(&receipt).unwrap().as_slice()).is_ok(),
                valid
            );
        }
    }

    #[test]
    fn savings_must_match_token_counts_even_when_net_cost_agrees() {
        let mut report = report_fixture(1, 6);
        report.saved_tokens += 1;
        assert!(Receipt::from_report("0123456789abcdef".into(), false, &report).is_none());

        let mut receipt = fixture(1, 6);
        receipt.saved_tokens = 11;
        receipt.record_retrieval_cost(Some(3));
        assert!(read_verified(serde_json::to_vec(&receipt).unwrap().as_slice()).is_err());

        // Expansion is permitted but cannot claim positive savings.
        receipt.compressed_tokens = 25;
        receipt.saved_tokens = 0;
        receipt.record_retrieval_cost(Some(3));
        assert!(read_verified(serde_json::to_vec(&receipt).unwrap().as_slice()).is_ok());
        receipt.saved_tokens = 1;
        receipt.record_retrieval_cost(Some(3));
        assert!(read_verified(serde_json::to_vec(&receipt).unwrap().as_slice()).is_err());
    }

    #[test]
    fn retrieval_cost_preserves_negative_savings_and_rejects_wrong_totals() {
        let mut receipt = fixture(1, 6);
        receipt.record_retrieval_cost(Some(49));
        let raw = serde_json::to_string(&receipt).unwrap();
        assert!(raw.contains("\"net_saved_tokens\":-39"));
        assert!(read_verified(raw.as_bytes()).is_ok());
        assert!(read_verified(raw.replace("-39", "0").as_bytes()).is_err());
        receipt.record_retrieval_cost(None);
        assert!(read_verified(serde_json::to_vec(&receipt).unwrap().as_slice()).is_ok());
    }

    #[test]
    fn stored_receipt_diff_counts_one_byte_span_without_retaining_contents() {
        let before = b"abc-secret-end";
        let after = b"abc-x-end";
        let mut redacted = fixture(1, 6);
        redacted.redacted = true;
        for receipt in [fixture(0, 6), fixture(1, 0), redacted] {
            let original = serde_json::to_vec(&receipt).unwrap();
            assert_eq!(
                serde_json::to_vec(&receipt.with_diff(before, after)).unwrap(),
                original
            );
        }
        assert!(fixture(1, 6).with_diff(before, before).diff.is_none());
        let bytes = serde_json::to_vec(&fixture(1, 6).with_diff(before, after)).unwrap();
        let receipt = read_verified(bytes.as_slice()).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(!text.contains("secret") && !text.contains("private"));
        let diff = receipt.diff.unwrap();
        assert_eq!(
            (
                diff.prefix_bytes,
                diff.removed_bytes,
                diff.inserted_bytes,
                diff.suffix_bytes
            ),
            (4, 6, 1, 4)
        );
        let deletion = fixture(1, 3).with_diff(b"aaaa", b"aaa").diff.unwrap();
        assert_eq!(
            (
                deletion.prefix_bytes,
                deletion.removed_bytes,
                deletion.suffix_bytes
            ),
            (3, 1, 0)
        );
    }

    #[test]
    fn verified_receipt_rejects_impossible_diffs_and_noncanonical_bytes() {
        let raw = serde_json::to_string(&fixture(1, 6).with_diff(b"abc", b"adc")).unwrap();
        for changed in [
            raw.replace(r#""redacted":false"#, r#""redacted":true"#),
            raw.replace(r#""retrieval_markers":1"#, r#""retrieval_markers":0"#),
            raw.replace(
                r#""persisted_original_bytes":6"#,
                r#""persisted_original_bytes":0"#,
            ),
            raw.replace(
                r#""prefix_bytes":1"#,
                &format!(r#""prefix_bytes":{}"#, usize::MAX),
            ),
            format!("{raw}\n"),
        ] {
            assert!(read_verified(changed.as_bytes()).is_err());
        }
    }
}
