//! Project a verified wrapper skeleton decision into committed tool-text edits.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Code, Decision, Draft, ErrorData, PrepareOptions, ProviderAdapter, ProviderCall, SdkClient,
    baseline_receipt, client::CallKind, finish, plan_provider_call, prepare_policy,
    serialize_reply,
};
use crate::fit::TokenCount;
use crate::report::{CompressionReport, SdkAccounting, SupportMode};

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
    #[doc(hidden)]
    pub fn validate_wrapper_options_json(&self, wire: &str) -> serde_json::Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Call {
            #[serde(default)]
            options: PrepareOptions,
        }
        serialize_reply(
            self.decode::<Call>(wire, CallKind::Wrapper)
                .and_then(|call| {
                    prepare_policy(&call.options, SupportMode::Optimize, self.store.as_ref())
                        .map(|_| serde_json::json!({"valid": true}))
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
                let deadline = *call.options.policy.deadline_ms.get_or_insert(250);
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
            counter_id: "tokenfold:wrapper-skeleton".into(),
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
