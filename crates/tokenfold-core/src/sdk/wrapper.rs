//! Project a verified wrapper skeleton decision into committed tool-text edits.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Code, Decision, Draft, ErrorData, PrepareOptions, ProviderAdapter, ProviderCall, SdkClient,
    baseline_receipt, client::CallKind, finish, mark_native_count_unavailable, plan_provider_call,
    prepare_policy, serialize_reply, stamp_provider_digest,
};
use crate::InputFormat;
use crate::fit::TokenCount;
use crate::report::{CompressionReport, EstimatorInfo, SdkAccounting, SupportMode};

const DEFAULT_DEADLINE_MS: u64 = 250;
const SKELETON_COUNTER: &str = "tokenfold:wrapper-skeleton";

#[derive(Serialize)]
struct Patch {
    path: String,
    text: String,
}

#[derive(Serialize)]
struct Reply {
    patches: Vec<Patch>,
    reason: Option<String>,
    receipt: CompressionReport,
}

impl SdkClient {
    /// Check wrapper options before the host touches the provider client.
    /// Hosts with receipt hooks can request templates for calls that skip native preparation.
    #[doc(hidden)]
    pub fn validate_wrapper_options_json(&self, wire: &str) -> serde_json::Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Call {
            #[serde(default)]
            options: PrepareOptions,
            #[serde(default)]
            receipt_templates: bool,
        }
        serialize_reply(
            self.decode::<Call>(wire, CallKind::Wrapper)
                .and_then(|mut call| {
                    call.options
                        .policy
                        .deadline_ms
                        .get_or_insert(DEFAULT_DEADLINE_MS);
                    let mode = call.options.mode;
                    let policy = prepare_policy(&call.options, mode, self.store.as_ref())?;
                    if !call.receipt_templates {
                        return Ok(serde_json::json!({"valid": true}));
                    }
                    // Keep receipt formatting in Core even if the host bypasses preparation.
                    let mut receipts = serde_json::Map::new();
                    for (protocol, format) in [
                        ("openai_chat", InputFormat::OpenAiJson),
                        ("openai_responses", InputFormat::OpenAiJson),
                        ("anthropic_messages", InputFormat::AnthropicJson),
                    ] {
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
                            None,
                            None,
                        );
                        stamp_provider_digest(&mut report, protocol);
                        mark_native_count_unavailable(&mut report, &policy);
                        if let Some(accounting) = &mut report.sdk_accounting {
                            accounting.counter_id = SKELETON_COUNTER.into();
                        }
                        receipts.insert(protocol.into(), serde_json::json!(report));
                    }
                    Ok(serde_json::json!({"valid": true, "receipts": receipts}))
                }),
        )
    }

    /// Discover only the units eligible under this client's policy. Never finish,
    /// publish originals, advance counters or record a separate preparation.
    #[doc(hidden)]
    pub fn protection_units_json(
        &self,
        wire: &str,
        adapter: ProviderAdapter,
        wrapper: bool,
        stepped: bool,
    ) -> serde_json::Result<String> {
        let start = Instant::now();
        let kind = if wrapper {
            CallKind::Wrapper
        } else {
            CallKind::Provider
        };
        serialize_reply(
            self.decode::<ProviderCall>(wire, kind)
                .and_then(|mut call| {
                    if wrapper {
                        call.options
                            .policy
                            .deadline_ms
                            .get_or_insert(DEFAULT_DEADLINE_MS);
                    }
                    let mut units = Vec::new();
                    super::plan_provider_call_with_diagnostics(
                        call,
                        stepped,
                        adapter,
                        Some(self),
                        start,
                        false,
                        Some(&mut units),
                    )?;
                    Ok(serde_json::json!({"units":units}))
                }),
        )
    }

    /// Prepare a provider-shaped skeleton and release only the finished path patches.
    #[doc(hidden)]
    pub fn prepare_wrapper_json(
        &self,
        wire: &str,
        adapter: ProviderAdapter,
    ) -> serde_json::Result<String> {
        let start = Instant::now();
        let mut patches = Vec::new();
        let result = self
            .decode::<ProviderCall>(wire, CallKind::Wrapper)
            .and_then(|mut call| {
                let deadline = *call
                    .options
                    .policy
                    .deadline_ms
                    .get_or_insert(DEFAULT_DEADLINE_MS);
                let mut draft = plan_provider_call(call, false, adapter, Some(self), start)?;
                if let Some(planned) = project(&draft, || {
                    deadline > 0 && start.elapsed() >= Duration::from_millis(deadline)
                })? {
                    patches = planned;
                } else {
                    // Expired projection must not publish originals or send a partial set of patches.
                    expire(&mut draft);
                }
                finish(draft)
            });
        self.preparation.record(&result);
        serialize_reply(result.map(|decision| Reply::new(decision, patches)))
    }
}

fn project(draft: &Draft, expired: impl Fn() -> bool) -> Result<Option<Vec<Patch>>, ErrorData> {
    let Some(candidate) = draft
        .candidate
        .as_ref()
        .filter(|_| draft.mode == SupportMode::Optimize)
    else {
        return Ok(Some(Vec::new()));
    };
    let invalid = || ErrorData::new(Code::Internal);
    let Some(output): Option<Value> =
        crate::transforms::json::parse_json_checked(candidate.as_bytes(), &expired)
            .map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    let mut patches = Vec::new();
    let mut seen = BTreeSet::new();
    for unit in &draft.report.units {
        if expired() {
            return Ok(None);
        }
        if unit.sha256_before == unit.sha256_after {
            continue;
        }
        if unit.role != "tool"
            || unit.skip_reason.is_some()
            || !unit.path.starts_with('/')
            || !seen.insert(&unit.path)
        {
            return Err(invalid());
        }
        let text = output
            .pointer(&unit.path)
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        patches.push(Patch {
            path: unit.path.clone(),
            text: text.to_owned(),
        });
    }
    if patches.is_empty() {
        return Err(invalid());
    }
    Ok((!expired()).then_some(patches))
}

fn expire(draft: &mut Draft) {
    draft.candidate = None;
    draft.publication = None;
    let mut baseline = baseline_receipt(
        draft.format,
        &draft.policy,
        draft.report.original_tokens,
        draft.report.estimator.clone(),
        draft.mode,
        Some("deadline"),
        None,
    );
    baseline.feature_digest = draft.report.feature_digest.take();
    baseline.sdk_accounting = draft.report.sdk_accounting.take();
    baseline.passthrough = std::mem::take(&mut draft.report.passthrough);
    draft.report = baseline;
}

impl Reply {
    fn new(decision: Decision, mut patches: Vec<Patch>) -> Self {
        if !decision.changed {
            patches.clear(); // The intended candidate can still fall back at store publication.
        }
        let count = if decision.exact {
            TokenCount::exact
        } else {
            TokenCount::estimated
        };
        let mut receipt = decision.receipt;
        receipt.sdk_accounting = Some(SdkAccounting {
            counter_id: SKELETON_COUNTER.into(),
            original: decision
                .tokens_before
                .map_or_else(TokenCount::unavailable, count),
            output: decision
                .tokens_after
                .map_or_else(TokenCount::unavailable, count),
            target_tokens: None,
            require_target: false,
            would_save: decision.would_save,
        });
        Self {
            patches,
            reason: decision.reason,
            receipt,
        }
    }
}
