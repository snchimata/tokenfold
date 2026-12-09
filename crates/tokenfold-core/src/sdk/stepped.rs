//! A caller-owned counter sees only the actions for this preparation, never a provisional decision.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::fit::{AccountingScope, CountBasis, TokenCount};
use crate::report::{SdkAccounting, SupportMode, TransformStatus};

use super::{
    Code, Draft, ErrorData, ProviderAdapter, SdkCancellation, baseline_receipt,
    client::PreparationActivity,
};

const PROTOCOL: &str = "InvalidSdkStep";

enum Phase {
    Original,
    Candidate(TokenCount),
    Done(TokenCount, Option<TokenCount>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    candidate_id: u8,
    counter_id: String,
    tokens: Option<u64>,
    basis: CountBasis,
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action<'a> {
    Count {
        candidate_id: u8,
        counter_id: &'a str,
        purpose: &'static str,
        scope: AccountingScope,
        payload: &'a str,
    },
    Done,
}

/// Private, single-use native preparation backed by caller-supplied accounting.
pub struct PrepareSession {
    draft: Option<Result<Draft, ErrorData>>,
    phase: Phase,
    counter_id: String,
    scope: AccountingScope,
    start: Instant,
    activity: Option<Arc<PreparationActivity>>,
}

impl PrepareSession {
    pub fn begin(wire: &str, counter_id: &str) -> Result<Self, &'static str> {
        Self::open(counter_id, AccountingScope::RenderedText, |start| {
            serde_json::from_str(wire)
                .map_err(|_| ErrorData::new(Code::BadOption))
                .and_then(|call| super::prepare(call, true, None, start))
        })
    }

    #[doc(hidden)]
    pub fn begin_provider(
        wire: &str,
        counter_id: &str,
        adapter: ProviderAdapter,
    ) -> Result<Self, &'static str> {
        Self::open(counter_id, AccountingScope::ProviderRequest, |_| {
            super::plan_provider(wire, true, adapter, None)
        })
    }

    pub(super) fn open(
        counter_id: &str,
        scope: AccountingScope,
        plan: impl FnOnce(Instant) -> Result<Draft, ErrorData>,
    ) -> Result<Self, &'static str> {
        crate::fit::validate_id(counter_id, false).map_err(|_| PROTOCOL)?;
        let start = Instant::now();
        let draft = plan(start).and_then(|draft| {
            if draft.mode == SupportMode::Optimize
                && draft.report.transforms.iter().any(|entry| {
                    entry.id == crate::modes::REDACTION_ID
                        && entry.status == TransformStatus::Applied
                })
            {
                // A host counter may veto optional work but must not undo mandatory redaction.
                return Err(ErrorData::new(Code::SecretDetected));
            }
            Ok(draft)
        });
        let phase = if draft.is_ok() {
            Phase::Original
        } else {
            Phase::Done(TokenCount::unavailable(), None)
        };
        Ok(Self {
            draft: Some(draft),
            phase,
            counter_id: counter_id.into(),
            scope,
            start,
            activity: None,
        })
    }

    pub(super) fn with_activity(mut self, activity: Arc<PreparationActivity>) -> Self {
        self.activity = Some(activity);
        self
    }

    pub fn action(&self) -> Result<String, &'static str> {
        let draft = self.draft.as_ref().ok_or(PROTOCOL)?;
        let action = match (&self.phase, draft) {
            (Phase::Original, Ok(draft)) => self.count_action(1, "original", &draft.text),
            (Phase::Candidate(_), Ok(draft)) => {
                self.count_action(2, "candidate", draft.candidate.as_deref().ok_or(PROTOCOL)?)
            }
            (Phase::Done(..), _) => Action::Done,
            _ => return Err(PROTOCOL),
        };
        serde_json::to_string(&action).map_err(|_| PROTOCOL)
    }

    fn count_action<'a>(
        &'a self,
        candidate_id: u8,
        purpose: &'static str,
        payload: &'a str,
    ) -> Action<'a> {
        Action::Count {
            candidate_id,
            counter_id: &self.counter_id,
            purpose,
            scope: self.scope,
            payload,
        }
    }

    pub fn step(&mut self, wire: &str) -> Result<String, &'static str> {
        let draft = self
            .draft
            .as_ref()
            .and_then(|d| d.as_ref().ok())
            .ok_or(PROTOCOL)?;
        let reply: Reply = serde_json::from_str(wire).map_err(|_| PROTOCOL)?;
        let count = TokenCount {
            tokens: reply.tokens,
            basis: reply.basis,
        };
        count.validate().map_err(|_| PROTOCOL)?;
        if reply.counter_id != self.counter_id {
            return Err(PROTOCOL);
        }
        self.phase = match self.phase {
            Phase::Original if reply.candidate_id == 1 => {
                if count.tokens.is_some()
                    && draft.candidate.is_some()
                    && !expired(draft, self.start)
                    && !reversible_target_met(draft, count)
                {
                    Phase::Candidate(count)
                } else {
                    Phase::Done(count, None)
                }
            }
            Phase::Candidate(before) if reply.candidate_id == 2 => Phase::Done(before, Some(count)),
            _ => return Err(PROTOCOL),
        };
        self.action()
    }

    pub fn finish(&mut self) -> Result<String, &'static str> {
        self.finish_with_cancellation(None)
    }

    #[doc(hidden)]
    pub fn finish_with_cancellation(
        &mut self,
        cancellation: Option<&SdkCancellation>,
    ) -> Result<String, &'static str> {
        let Phase::Done(before, after) = self.phase else {
            return Err(PROTOCOL);
        };
        let result = self.draft.take().ok_or(PROTOCOL)?.and_then(|mut draft| {
            let timed_out = draft.mode != SupportMode::Passthrough && expired(&draft, self.start);
            let verified = after
                .filter(|after| before.basis == after.basis)
                .and_then(|after| before.tokens.zip(after.tokens).map(|(b, a)| (b, a, after)));
            let would_save = if draft.mode != SupportMode::Observe
                || timed_out
                || draft.report.would_save.is_none()
            {
                None
            } else if draft.candidate.is_none() {
                before.tokens.map(|_| 0)
            } else {
                verified.map(|(before, after, _)| before.saturating_sub(after))
            };
            let mut actual = before;
            let reason = if timed_out {
                Some("deadline")
            } else if reversible_target_met(&draft, before) {
                Some("target_already_met")
            } else if draft.mode == SupportMode::Optimize && draft.candidate.is_some() {
                match verified {
                    Some((b, a, _)) if a == b && draft.publication.is_some() => {
                        Some("no_verified_savings")
                    }
                    Some((b, a, count)) if a <= b => {
                        actual = count;
                        None
                    }
                    Some(_) => Some("counter_growth"),
                    None => Some("counter_unverified"),
                }
            } else {
                None
            };
            if let Some(reason) = reason {
                draft.candidate = None;
                let protected_rows = draft.report.protected_rows_preserved();
                let digest = draft.report.feature_digest.take();
                draft.report = baseline_receipt(
                    draft.format,
                    &draft.policy,
                    draft.report.original_tokens,
                    draft.report.estimator,
                    draft.mode,
                    Some(reason),
                    None,
                );
                if protected_rows {
                    draft
                        .report
                        .warnings
                        .push(crate::report::Warning::row_preservation());
                }
                draft.report.feature_digest = digest;
            }
            // A native budget tally cannot certify a target set on the host basis.
            draft.report.budget = None;
            draft.report.sdk_accounting = Some(SdkAccounting {
                counter_id: self.counter_id.clone(),
                original: before,
                output: actual,
                target_tokens: draft.policy.target_tokens.map(|n| n as u64),
                require_target: draft.policy.require_target,
                would_save,
            });
            super::finish_until(draft, cancellation)
        });
        if cancellation.is_some_and(|cancel| !cancel.commit()) {
            return super::serialize_reply(Err::<super::Decision, _>(ErrorData::new(
                Code::Cancelled,
            )))
            .map_err(|_| PROTOCOL);
        }
        if let Some(activity) = &self.activity {
            activity.record(&result);
        }
        super::serialize_reply(result).map_err(|_| PROTOCOL)
    }
}

fn reversible_target_met(draft: &Draft, count: TokenCount) -> bool {
    draft.publication.is_some()
        && count.basis == CountBasis::Exact
        && count
            .tokens
            .zip(draft.policy.target_tokens)
            .is_some_and(|(tokens, target)| tokens <= target as u64)
}

fn expired(draft: &Draft, start: Instant) -> bool {
    draft
        .policy
        .deadline_ms
        .is_some_and(|ms| start.elapsed() >= Duration::from_millis(ms))
}
