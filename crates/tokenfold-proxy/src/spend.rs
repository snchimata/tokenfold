//! Process-local spend circuit breaker. No billing ledger, credentials, or request history.
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokenfold_adapters::AdapterFormat;
use tokenfold_core::{
    measurement::{CompletionState, MeasurementEvent, ProviderUsage, UsageDisposition},
    models::{ModelProvider, ModelRegistry, configured_registry},
};

pub(crate) struct Budget {
    cap: u128,
    period: Duration,
    basis: String,
    window: Mutex<Window>,
}

struct Window {
    since: Instant,
    spent: u128,
    blocked: bool,
    estimated: u64,
}

pub(crate) struct Permit<'a> {
    budget: &'a Budget,
    window: MutexGuard<'a, Window>,
    model: String,
    registry: &'static ModelRegistry,
    fallback: Option<u64>,
}

impl Budget {
    pub(crate) fn new(micros: u64, period: &str, basis: &str) -> Self {
        let hours = match period {
            "hour" => 1,
            "day" => 24,
            "month" => 720,
            _ => unreachable!("validated budget period"),
        };
        Self {
            cap: u128::from(micros) * 1000,
            period: Duration::from_secs(hours * 3600),
            basis: basis.to_owned(),
            window: Mutex::new(Window::new(Instant::now())),
        }
    }

    // Keep the permit until stream termination. A parallel call cannot spend the same balance.
    fn acquire(&self, now: Instant) -> Option<MutexGuard<'_, Window>> {
        let mut window = self.window.try_lock().ok()?;
        if now.duration_since(window.since) >= self.period {
            *window = Window::new(now);
        }
        Some(window)
    }

    pub(crate) fn admit(
        &self,
        adapter: Option<AdapterFormat>,
        path_model: Option<&str>,
        body: &[u8],
        input: usize,
    ) -> Option<Permit<'_>> {
        #[derive(serde::Deserialize)]
        struct Request {
            model: String,
        }

        let window = self.acquire(Instant::now())?;
        if window.blocked || window.spent >= self.cap {
            return None;
        }
        let (provider, model) = if let Some(name) = path_model {
            (ModelProvider::Gemini, name.to_owned())
        } else {
            let provider = match adapter? {
                AdapterFormat::OpenAiChat | AdapterFormat::OpenAiResponses => ModelProvider::OpenAi,
                AdapterFormat::AnthropicMessages => ModelProvider::Anthropic,
                _ => return None,
            };
            if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
                return None;
            }
            (
                provider,
                serde_json::from_slice::<Request>(body).ok()?.model,
            )
        };
        let registry = configured_registry().ok()?;
        let spec = registry
            .get(&model)
            .filter(|spec| spec.provider == provider)?;
        let estimate = |output| {
            registry.estimated_cost_nanos(
                &model,
                &ProviderUsage {
                    prompt_tokens: Some(input),
                    completion_tokens: Some(output),
                    ..Default::default()
                },
            )
        };
        if u128::from(estimate(0)?) > self.cap - window.spent {
            return None;
        }
        let fallback = estimate(spec.max_output_tokens);
        Some(Permit {
            budget: self,
            window,
            model,
            registry,
            fallback,
        })
    }

    pub(crate) fn summary(&self) -> Value {
        let mut summary = json!({"scope":"process","period_seconds":self.period.as_secs(),
            "limit_nanos":self.cap.to_string(),"estimated_basis":self.basis});
        if let Some(window) = self.acquire(Instant::now()) {
            summary["spent_nanos"] = window.spent.to_string().into();
            summary["estimated_attempts"] = window.estimated.into();
            summary["status"] = if window.blocked {
                "unpriced"
            } else if window.spent >= self.cap {
                "exhausted"
            } else {
                "available"
            }
            .into();
        } else {
            summary["status"] = "unavailable".into();
        }
        summary
    }
}

impl Window {
    fn new(since: Instant) -> Self {
        Self {
            since,
            spent: 0,
            blocked: false,
            estimated: 0,
        }
    }
}

impl Permit<'_> {
    pub(crate) fn settle(mut self, events: &[MeasurementEvent]) {
        // Intermediate retries are rejected 429/529 responses or pre-connect failures.
        let charge = events.last().and_then(|event| {
            if event.completion != CompletionState::Completed
                || event.usage_disposition != UsageDisposition::Reported
            {
                return None;
            }
            self.registry
                .estimated_cost_nanos(&self.model, event.provider_usage.as_ref()?)
        });
        self.charge(charge);
    }

    fn charge(&mut self, reported: Option<u64>) {
        let cost = reported.or_else(|| {
            self.window.estimated = self.window.estimated.saturating_add(1);
            match self.budget.basis.as_str() {
                "ignore" => Some(0),
                "count" => self.fallback,
                _ => None,
            }
        });
        match cost {
            Some(nanos) => self.window.spent = self.window.spent.saturating_add(u128::from(nanos)),
            None => self.window.blocked = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_until_settled_and_reset_only_after_period() {
        let budget = Budget::new(10000, "hour", "count");
        let admit = || {
            budget.admit(
                Some(AdapterFormat::OpenAiChat),
                None,
                br#"{"model":"gpt-4o"}"#,
                10,
            )
        };
        let mut permit = admit().unwrap();
        let start = permit.window.since;
        assert!(admit().is_none());
        permit.charge(None);
        drop(permit);
        assert!(admit().is_none());
        assert_eq!(budget.summary()["status"], "exhausted");
        assert!(
            budget
                .acquire(start + Duration::from_secs(3599))
                .unwrap()
                .spent
                > 0
        );
        assert_eq!(
            budget
                .acquire(start + Duration::from_secs(3600))
                .unwrap()
                .spent,
            0
        );
        assert!(admit().is_some());
    }

    #[test]
    fn ambiguous_model_wrong_provider_and_over_budget_input_are_refused() {
        let budget = Budget::new(10, "hour", "ignore");
        let chat = Some(AdapterFormat::OpenAiChat);
        let body = br#"{"model":"gpt-4o"}"#;
        assert!(budget.admit(chat, None, body, 100).is_none());
        assert!(
            budget
                .admit(chat, None, br#"{"model":"x","model":"gpt-4o"}"#, 1)
                .is_none()
        );
        assert!(
            budget
                .admit(Some(AdapterFormat::AnthropicMessages), None, body, 1)
                .is_none()
        );
        assert!(budget.admit(chat, None, body, 1).is_some());
    }
}
