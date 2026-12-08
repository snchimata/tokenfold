use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::{
    ClientStore, Code, Decision, ErrorData, PrepareOptions, PrepareSession, ProviderAdapter,
    RestoreClient, finish, plan_provider, prepare, prepare_policy, resolve_store, restore,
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
        let start = Instant::now();
        let result = self
            .decode(wire, CallKind::Prepare)
            .and_then(|call| prepare(call, false, Some(self), start))
            .and_then(finish);
        self.preparation.record(&result);
        serialize_reply(result)
    }

    pub fn prepare_provider_json(
        &self,
        wire: &str,
        adapter: ProviderAdapter,
    ) -> serde_json::Result<String> {
        let result = plan_provider(wire, false, adapter, Some(self)).and_then(finish);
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
        if !matches!(kind, CallKind::Restore) {
            let mut defaults = self.defaults.clone();
            let wrapper = matches!(kind, CallKind::Wrapper);
            if wrapper || matches!(kind, CallKind::Provider) {
                defaults.remove("format");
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
                    if wrapper
                        && matches!(key.as_str(), "format" | "target_tokens" | "require_target")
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
