use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::{
    ClientStore, Code, Decision, Draft, ErrorData, PrepareOptions, PrepareSession, ProviderAdapter,
    RestoreClient, finish_until, plan_provider, prepare, prepare_policy, resolve_store, restore,
    serialize_reply,
};
use crate::fit::AccountingScope;
use crate::report::SupportMode;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OpenOptions {
    store: bool,
    namespace: Option<String>,
    data_dir: Option<PathBuf>,
    defaults: Map<String, Value>,
}

pub(super) enum CallKind {
    Prepare,
    Provider,
    Wrapper,
    Restore,
}

/// One preparation's cancellation/commit boundary. Once publication starts, its decision wins.
#[derive(Default)]
pub struct SdkCancellation(AtomicU8);

impl SdkCancellation {
    const PENDING: u8 = 0;
    const CANCELLED: u8 = 1;
    const COMMITTED: u8 = 2;

    pub fn cancel(&self) -> bool {
        matches!(
            self.transition(Self::CANCELLED),
            Ok(_) | Err(Self::CANCELLED)
        )
    }

    pub(super) fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::CANCELLED
    }

    pub(super) fn commit(&self) -> bool {
        matches!(
            self.transition(Self::COMMITTED),
            Ok(_) | Err(Self::COMMITTED)
        )
    }

    fn transition(&self, state: u8) -> Result<u8, u8> {
        self.0
            .compare_exchange(Self::PENDING, state, Ordering::AcqRel, Ordering::Acquire)
    }
}

/// Private binding client. Store authority is fixed for its entire lifetime.
pub struct SdkClient {
    pub(super) store: Option<ClientStore>,
    defaults: Map<String, Value>,
    closed: AtomicBool,
    pub(super) preparation: Arc<PreparationActivity>,
    restore: RestoreClient,
}

impl SdkClient {
    pub fn open(wire: &str) -> Result<Self, &'static str> {
        let OpenOptions {
            store,
            namespace,
            data_dir,
            defaults,
        } = serde_json::from_value(
            crate::safety::parse_unambiguous_json(wire.as_bytes()).map_err(|_| "bad_option")?,
        )
        .map_err(|_| "bad_option")?;
        let store = resolve_store(store.then_some(restore::StoreOptions {
            namespace,
            data_dir,
        }))
        .map_err(|_| "bad_option")?;
        let options: PrepareOptions =
            serde_json::from_value(Value::Object(defaults.clone())).map_err(|_| "bad_option")?;
        prepare_policy(&options, SupportMode::Optimize, store.as_ref()).map_err(|error| {
            if matches!(error.code, Code::NeedsStore) {
                "needs_store"
            } else {
                "bad_option"
            }
        })?;
        Ok(Self {
            store,
            defaults,
            closed: AtomicBool::new(false),
            preparation: Arc::default(),
            restore: RestoreClient::default(),
        })
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub fn prepare_json(&self, wire: &str) -> serde_json::Result<String> {
        self.prepare_json_until(wire, None)
    }

    #[doc(hidden)]
    pub fn prepare_json_until(
        &self,
        wire: &str,
        cancellation: Option<&SdkCancellation>,
    ) -> serde_json::Result<String> {
        self.complete_preparation(cancellation, || {
            let start = Instant::now();
            self.decode(wire, CallKind::Prepare)
                .and_then(|call| prepare(call, false, Some(self), start))
        })
    }

    pub fn prepare_provider_json(
        &self,
        wire: &str,
        adapter: ProviderAdapter,
    ) -> serde_json::Result<String> {
        self.prepare_provider_json_until(wire, adapter, None)
    }

    #[doc(hidden)]
    pub fn prepare_provider_json_until(
        &self,
        wire: &str,
        adapter: ProviderAdapter,
        cancellation: Option<&SdkCancellation>,
    ) -> serde_json::Result<String> {
        self.complete_preparation(cancellation, || {
            plan_provider(wire, false, adapter, Some(self))
        })
    }

    fn complete_preparation(
        &self,
        cancellation: Option<&SdkCancellation>,
        plan: impl FnOnce() -> Result<Draft, ErrorData>,
    ) -> serde_json::Result<String> {
        let cancelled = || serialize_reply(Err::<Decision, _>(ErrorData::new(Code::Cancelled)));
        if cancellation.is_some_and(SdkCancellation::cancelled) {
            return cancelled();
        }
        let result = plan().and_then(|draft| finish_until(draft, cancellation));
        if cancellation.is_some_and(|cancel| !cancel.commit()) {
            return cancelled();
        }
        self.preparation.record(&result);
        serialize_reply(result)
    }

    pub fn begin_prepare(
        &self,
        wire: &str,
        counter_id: &str,
    ) -> Result<PrepareSession, &'static str> {
        PrepareSession::open(counter_id, AccountingScope::RenderedText, |start| {
            self.decode(wire, CallKind::Prepare)
                .and_then(|call| prepare(call, true, Some(self), start))
        })
        .map(|session| session.with_activity(Arc::clone(&self.preparation)))
    }

    pub fn begin_provider(
        &self,
        wire: &str,
        counter_id: &str,
        adapter: ProviderAdapter,
    ) -> Result<PrepareSession, &'static str> {
        PrepareSession::open(counter_id, AccountingScope::ProviderRequest, |_| {
            plan_provider(wire, true, adapter, Some(self))
        })
        .map(|session| session.with_activity(Arc::clone(&self.preparation)))
    }

    pub fn restore_json(&self, wire: &str) -> serde_json::Result<String> {
        serialize_reply(self.decode(wire, CallKind::Restore).and_then(|call| {
            self.restore
                .restore_scoped(call, self.store.as_ref())
                .map_err(ErrorData::new)
        }))
    }

    pub fn stats_json(&self) -> serde_json::Result<String> {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            #[serde(flatten)]
            preparation: &'a PreparationStats,
            retrieval: restore::RetrievalSnapshot,
        }
        let totals = self
            .preparation
            .0
            .lock()
            .unwrap_or_else(|lock| lock.into_inner());
        serde_json::to_string(&Snapshot {
            preparation: &totals,
            retrieval: self.restore.snapshot(),
        })
    }

    pub(super) fn decode<T: DeserializeOwned>(
        &self,
        wire: &str,
        kind: CallKind,
    ) -> Result<T, ErrorData> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ErrorData::new(Code::Closed));
        }
        let bad = || ErrorData::new(Code::BadOption);
        let mut call = crate::safety::parse_unambiguous_json(wire.as_bytes()).map_err(|_| bad())?;
        let root = call.as_object_mut().ok_or_else(bad)?;
        if root.contains_key("store") {
            return Err(bad());
        }
        if matches!(kind, CallKind::Restore) {
            if let Some(query) = self.defaults.get("query") {
                root.entry("query").or_insert_with(|| query.clone());
            }
        } else {
            let mut defaults = self.defaults.clone();
            let wrapper = matches!(kind, CallKind::Wrapper);
            let provider = wrapper || matches!(kind, CallKind::Provider);
            if provider {
                defaults.remove("format");
                defaults.remove("query");
            }
            if wrapper {
                defaults.remove("target_tokens");
                defaults.remove("require_target");
            }
            if let Some(options) = root.remove("options") {
                let Value::Object(options) = options else {
                    return Err(bad());
                };
                for (key, value) in options {
                    if (provider && key == "query")
                        || (wrapper
                            && matches!(
                                key.as_str(),
                                "format" | "target_tokens" | "require_target"
                            ))
                    {
                        return Err(bad());
                    }
                    if key == "policy"
                        && let (Some(Value::Object(default)), Some(given)) =
                            (defaults.get_mut("policy"), value.as_object())
                    {
                        default.extend(given.clone());
                    } else {
                        defaults.insert(key, value);
                    }
                }
            }
            root.insert("options".into(), Value::Object(defaults));
        }
        serde_json::from_value(call).map_err(|_| bad())
    }
}

#[derive(Default)]
pub(super) struct PreparationActivity(Mutex<PreparationStats>);

#[derive(Default, Serialize)]
struct PreparationStats {
    calls: u64,
    changed: u64,
    tokens_before: u64,
    tokens_after: u64,
    saved: u64,
    would_save: u64,
    exact_calls: u64,
    by_kind: BTreeMap<String, u64>,
    by_tool: BTreeMap<String, u64>,
    skips: BTreeMap<String, u64>,
}

impl PreparationActivity {
    pub(super) fn record(&self, result: &Result<Decision, ErrorData>) {
        if result
            .as_ref()
            .is_err_and(|error| matches!(error.code, Code::Closed))
        {
            return;
        }
        let mut stats = self.0.lock().unwrap_or_else(|lock| lock.into_inner());
        stats.calls = stats.calls.saturating_add(1);
        let reason = match result {
            Ok(decision) => {
                stats.changed = stats.changed.saturating_add(u64::from(decision.changed));
                stats.exact_calls = stats.exact_calls.saturating_add(u64::from(decision.exact));
                stats.tokens_before = stats
                    .tokens_before
                    .saturating_add(decision.tokens_before.unwrap_or(0));
                stats.tokens_after = stats
                    .tokens_after
                    .saturating_add(decision.tokens_after.unwrap_or(0));
                stats.saved = stats.saved.saturating_add(decision.saved.unwrap_or(0));
                stats.would_save = stats
                    .would_save
                    .saturating_add(decision.would_save.unwrap_or(0));
                increment(&mut stats.by_kind, &decision.kind);
                for tool in decision
                    .receipt
                    .units
                    .iter()
                    .filter_map(|unit| unit.tool.as_deref())
                {
                    increment(&mut stats.by_tool, tool);
                }
                decision.reason.clone()
            }
            Err(error) => serde_json::to_value(error.code)
                .ok()
                .and_then(|code| code.as_str().map(str::to_owned)),
        };
        if let Some(reason) = reason {
            increment(&mut stats.skips, &reason);
        }
    }
}

fn increment(counts: &mut BTreeMap<String, u64>, key: &str) {
    let count = counts.entry(key.into()).or_default();
    *count = count.saturating_add(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_planning_does_not_settle_a_reply_or_update_stats() {
        let client = SdkClient::open("{}").unwrap();
        let cancelled = SdkCancellation::default();
        let reply = client
            .complete_preparation(Some(&cancelled), || {
                cancelled.cancel();
                Err(ErrorData::new(Code::BadOption))
            })
            .unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["error"]["code"], "cancelled");
        assert!(reply["error"].get("receipt").is_none());
        let stats: Value = serde_json::from_str(&client.stats_json().unwrap()).unwrap();
        assert_eq!(stats["calls"], 0);

        let committed = SdkCancellation::default();
        assert!(committed.commit());
        committed.cancel();
        assert!(!committed.cancelled());
        assert!(committed.commit());
    }
}
