use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::ledger::{SdkLedger, Totals};
use super::{
    ClientStore, Code, Decision, Draft, ErrorData, PrepareOptions, PrepareSession, ProviderAdapter,
    RestoreClient, finish_until, plan_provider, prepare, prepare_policy, resolve_store, restore,
    serialize_reply,
};
use crate::TokenFoldError;
use crate::config::{
    CompressorControls, PolicySection, env_string, load_local_config_with_project_source,
};
use crate::fit::AccountingScope;
use crate::report::{SimulationReport, SupportMode};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OpenOptions {
    store: bool,
    ledger: bool,
    namespace: Option<String>,
    data_dir: Option<PathBuf>,
    defaults: Map<String, Value>,
    #[serde(deserialize_with = "present_path")]
    config_path: Option<Option<PathBuf>>,
}

fn present_path<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<Option<Option<PathBuf>>, D::Error> {
    Option::<PathBuf>::deserialize(value).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SdkConfig {
    compression: SdkCompressionConfig,
    policy: PolicySection,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SdkCompressionConfig {
    target_tokens: Option<usize>,
    format: Option<String>,
    #[serde(flatten)]
    controls: CompressorControls,
}

fn config_defaults(
    path: Option<&std::path::Path>,
) -> Result<(Map<String, Value>, Vec<String>), &'static str> {
    let (cfg, _, project) =
        load_local_config_with_project_source::<SdkConfig>(path).map_err(|_| "bad_option")?;
    let profile = if project {
        None
    } else {
        cfg.policy.savings_defaults().map_err(|_| "bad_option")?
    };
    let mut defaults = Map::new();
    let target = env_string("TOKENFOLD_COMPRESSION_TARGET_TOKENS")
        .map(|raw| raw.trim().parse::<usize>())
        .transpose()
        .map_err(|_| "bad_option")?
        .or(cfg.compression.target_tokens)
        .or_else(|| profile.as_ref().and_then(|p| p.target_tokens));
    if let Some(target) = target {
        defaults.insert("target_tokens".into(), target.into());
    }
    if let Some(format) = env_string("TOKENFOLD_COMPRESSION_FORMAT").or(cfg.compression.format) {
        let format = format.to_ascii_lowercase();
        let format = match format.as_str() {
            "plain_text" | "text" => "text",
            "command" | "command_output" => "build_log",
            "git_diff" => "diff",
            "openai" | "openai_json" | "anthropic" | "anthropic_json" => "json_messages",
            label => label,
        };
        super::Format::parse(format).ok_or("bad_option")?;
        defaults.insert("format".into(), format.into());
    }
    let mut policy = Map::new();
    if let Some(deadline) = cfg.policy.deadline_ms().map_err(|_| "bad_option")? {
        policy.insert("deadline_ms".into(), deadline.into());
    }
    if !project
        && let Some(keep_ratio) = cfg
            .policy
            .default_keep_ratio(profile.as_ref())
            .map_err(|_| "bad_option")?
    {
        policy.insert("keep_ratio".into(), keep_ratio.into());
    }
    let sizes = cfg.policy.thresholds;
    for (key, size) in [
        ("min_unit_tokens", sizes.min_unit_tokens),
        ("min_lossy_tokens", sizes.min_lossy_tokens),
        ("min_items", sizes.min_items),
        ("shell_lossy_min_chars", sizes.shell_lossy_min_chars),
    ] {
        if size != 0 {
            policy.insert(key.into(), size.into());
        }
    }
    let tools = cfg
        .policy
        .trusted_tool_policy(project)
        .map_err(|_| "bad_option")?;
    if let Some(protect_reads) = tools.protect_reads {
        policy.insert("protect_reads".into(), protect_reads.into());
    }
    if let Some(enabled) = tools.read_lifecycle {
        policy.insert("read_lifecycle".into(), enabled.into());
    }
    if tools.protect_recent_turns != 0 {
        policy.insert(
            "protect_recent_turns".into(),
            tools.protect_recent_turns.into(),
        );
    }
    if !tools.protection_rules.is_empty() {
        policy.insert(
            "protection_rules".into(),
            serde_json::to_value(&tools.protection_rules).map_err(|_| "bad_option")?,
        );
    }
    if !tools.excluded_tools.is_empty() {
        policy.insert(
            "exclude_tools".into(),
            Value::Array(
                tools
                    .excluded_tools
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if !tools.pruning.is_empty() {
        policy.insert(
            "tools".into(),
            serde_json::to_value(tools.pruning).map_err(|_| "bad_option")?,
        );
    }
    if !project {
        let roles = cfg.policy.role_policy;
        if cfg.policy.reserve_output_tokens != 0 {
            policy.insert(
                "reserve_output_tokens".into(),
                cfg.policy.reserve_output_tokens.into(),
            );
        }
        if roles.compress_system {
            policy.insert("compress_system".into(), true.into());
        }
        if roles.compress_user_messages {
            policy.insert("compress_user_messages".into(), true.into());
        }
        if roles.frozen_prefix_messages != 0 {
            policy.insert(
                "frozen_prefix_messages".into(),
                roles.frozen_prefix_messages.into(),
            );
        }
    }
    if !policy.is_empty() {
        defaults.insert("policy".into(), Value::Object(policy));
    }
    let disabled = cfg
        .compression
        .controls
        .resolve_allowlist(None, &[])
        .map_err(|_| "bad_option")?;
    Ok((defaults, disabled))
}

fn merge_defaults(defaults: &mut Map<String, Value>, options: Map<String, Value>) {
    for (key, value) in options {
        if key == "policy" {
            match (defaults.get_mut("policy"), value) {
                (Some(Value::Object(default)), Value::Object(mut given)) => {
                    for key in ["exclude_tools", "protection_rules"] {
                        if let (Some(Value::Array(host)), Some(Value::Array(request))) =
                            (default.get(key), given.get_mut(key))
                        {
                            request.extend(host.iter().cloned());
                        }
                    }
                    if default.get("protect_reads") == Some(&Value::Bool(true))
                        && given.get("protect_reads") == Some(&Value::Bool(false))
                    {
                        given.insert("protect_reads".into(), true.into());
                    }
                    if default.get("read_lifecycle") == Some(&Value::Bool(false))
                        && given.get("read_lifecycle") == Some(&Value::Bool(true))
                    {
                        given.insert("read_lifecycle".into(), false.into());
                    }
                    for key in ["protect_recent_turns", "frozen_prefix_messages"] {
                        if let (Some(host), Some(request)) = (
                            default.get(key).and_then(Value::as_u64),
                            given.get(key).and_then(Value::as_u64),
                        ) {
                            given.insert(key.into(), host.max(request).into());
                        }
                    }
                    if let (Some(Value::Object(host)), Some(Value::Object(request))) =
                        (default.get("tools"), given.get_mut("tools"))
                    {
                        // A request may add tool settings, but cannot replace a trusted rule.
                        request.extend(host.clone());
                    }
                    default.extend(given);
                }
                (_, value) => {
                    defaults.insert(key, value);
                }
            }
        } else {
            defaults.insert(key, value);
        }
    }
}

fn apply_config_disables(defaults: &mut Map<String, Value>, disabled: &[String]) -> Option<()> {
    if !disabled.is_empty() {
        defaults
            .entry("disable")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()?
            .extend(disabled.iter().cloned().map(Value::String));
    }
    Some(())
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
    config_disabled: Vec<String>,
    closed: AtomicBool,
    pub(super) preparation: Arc<PreparationActivity>,
    restore: RestoreClient,
}

impl SdkClient {
    pub fn open(wire: &str) -> Result<Self, &'static str> {
        let OpenOptions {
            store,
            ledger,
            namespace,
            data_dir,
            defaults,
            config_path,
        } = serde_json::from_value(
            crate::safety::parse_unambiguous_json(wire.as_bytes()).map_err(|_| "bad_option")?,
        )
        .map_err(|_| "bad_option")?;
        // A file provides policy defaults, never explicit authority to open a store.
        let (mut configured, config_disabled) = match config_path {
            Some(path) => config_defaults(path.as_deref())?,
            None => (Map::new(), Vec::new()),
        };
        merge_defaults(&mut configured, defaults);
        let mut validation = configured.clone();
        apply_config_disables(&mut validation, &config_disabled).ok_or("bad_option")?;
        let options: PrepareOptions =
            serde_json::from_value(Value::Object(validation)).map_err(|_| "bad_option")?;
        let ledger = ledger
            .then(|| SdkLedger::new(data_dir.clone()))
            .transpose()?;
        let store = resolve_store(store.then_some(restore::StoreOptions {
            namespace,
            data_dir,
        }))
        .map_err(|_| "bad_option")?;
        prepare_policy(&options, SupportMode::Optimize, store.as_ref()).map_err(|error| {
            if matches!(error.code, Code::NeedsStore) {
                "needs_store"
            } else {
                "bad_option"
            }
        })?;
        Ok(Self {
            store,
            defaults: configured,
            config_disabled,
            closed: AtomicBool::new(false),
            preparation: Arc::new(PreparationActivity {
                totals: Mutex::default(),
                ledger,
            }),
            restore: RestoreClient::default(),
        })
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    #[doc(hidden)]
    pub fn doctor_store(&self) -> Option<&crate::retrieval_store::RetrievalStore> {
        self.store.as_ref().map(|(_, store)| store.as_ref())
    }

    /// Reuse the native Observe plan but expose the candidate count, never its bytes.
    #[doc(hidden)]
    pub fn simulate(
        &self,
        wire: &str,
        adapter: Option<ProviderAdapter>,
    ) -> Result<SimulationReport, TokenFoldError> {
        if self.store.is_some() {
            return Err(TokenFoldError::InvalidInput(
                "simulation must use a storeless SDK client".into(),
            ));
        }
        let start = Instant::now();
        let safe_error = |error: ErrorData| match error.code {
            Code::Internal => TokenFoldError::InternalError(error.message.into()),
            Code::Safety => {
                TokenFoldError::SafetyViolation("could not verify safe simulation redaction".into())
            }
            _ => TokenFoldError::InvalidInput(error.message.into()),
        };
        let draft = if let Some(adapter) = adapter {
            let mut call: super::ProviderCall =
                self.decode(wire, CallKind::Provider).map_err(safe_error)?;
            call.options.mode = SupportMode::Observe;
            super::plan_provider_call_with_diagnostics(
                call,
                false,
                adapter,
                Some(self),
                start,
                true,
                None,
            )
        } else {
            let mut call: super::PrepareCall =
                self.decode(wire, CallKind::Prepare).map_err(safe_error)?;
            call.options.mode = SupportMode::Observe;
            super::prepare_with_diagnostics(call, false, Some(self), start, true)
        }
        .map_err(safe_error)?;
        let mut draft = draft;
        let projected = draft.projected_after.map(|count| count as u64);
        let waste = draft.waste.take();
        let blocks = draft.blocks.take();
        let prefix = draft
            .simulation_prefix
            .take()
            .filter(|_| projected.is_some());
        let decision = super::finish(draft).map_err(safe_error)?;
        let tokens_after = if decision.mode == SupportMode::Passthrough {
            decision.tokens_before
        } else {
            projected
        };
        Ok(SimulationReport {
            schema_version: "1.0",
            kind: decision.kind,
            mode: decision.mode,
            reason: decision.reason,
            tokens_before: decision.tokens_before,
            tokens_after,
            would_save: decision.would_save,
            exact: decision.exact && tokens_after.is_some(),
            waste,
            prefix_alignment: prefix.as_ref().map(|p| p.prefix_alignment),
            stable_prefix_sha256: prefix.map(|p| p.stable_prefix_sha256),
            blocks: if adapter.is_some() {
                blocks
            } else {
                decision.tokens_before.map(|tokens| {
                    std::collections::BTreeMap::from([(
                        "input",
                        crate::report::SimulationBlock {
                            tokens,
                            exact: decision.exact,
                        },
                    )])
                })
            },
            receipt: decision.receipt,
        })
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
        self.restore_json_inner(wire, None)
    }

    #[doc(hidden)]
    pub fn restore_json_with_provider(
        &self,
        wire: &str,
        provider: restore::ProviderRestore,
    ) -> serde_json::Result<String> {
        self.restore_json_inner(wire, Some(provider))
    }

    fn restore_json_inner(
        &self,
        wire: &str,
        provider: Option<restore::ProviderRestore>,
    ) -> serde_json::Result<String> {
        serialize_reply(self.decode(wire, CallKind::Restore).and_then(|call| {
            self.restore
                .restore_scoped(call, self.store.as_ref(), provider)
                .map_err(ErrorData::new)
        }))
    }

    pub fn handoff_json(&self, wire: &str) -> serde_json::Result<String> {
        serialize_reply((|| {
            if self.closed.load(Ordering::Acquire) {
                return Err(ErrorData::new(Code::Closed));
            }
            if super::sdk_off() {
                return Err(ErrorData::new(Code::EnvOff));
            }
            // Bound input before parsing; the compact original has its own tighter cap.
            if wire.len() > crate::retrieval_store::handoff::MAX_VALUE_BYTES + 1024 {
                return Err(ErrorData::new(Code::TooLarge));
            }
            let bad_option = |_| ErrorData::new(Code::BadOption);
            let input =
                crate::safety::parse_unambiguous_json(wire.as_bytes()).map_err(bad_option)?;
            let call: super::handoff::Call =
                serde_json::from_value(input).map_err(|_| ErrorData::new(Code::BadOption))?;
            call.execute(self.store.as_ref()).map_err(|code| {
                let mut error = ErrorData::new(code);
                error.message = match code {
                    Code::SecretDetected => "refusing to store secret-bearing handoff data",
                    Code::TooLarge => "handoff input exceeds the byte limit",
                    _ => error.message,
                };
                error
            })
        })())
    }

    pub fn stats_json(&self) -> serde_json::Result<String> {
        self.stats_since_json(None)
    }

    pub fn stats_since_json(&self, since: Option<&str>) -> serde_json::Result<String> {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            #[serde(flatten)]
            preparation: &'a PreparationStats,
            retrieval: restore::RetrievalSnapshot,
            #[serde(skip_serializing_if = "Option::is_none")]
            ledger: Option<Totals<'a>>,
        }
        let ledger = match (&self.preparation.ledger, since) {
            (None, Some(_)) => {
                return serialize_reply(Err::<Snapshot<'_>, _>(ErrorData::new(Code::NeedsLedger)));
            }
            (None, None) => None,
            (Some(store), since) => match store.totals(since) {
                Ok(report) => Some(report),
                Err(error) => return serialize_reply(Err::<Snapshot<'_>, _>(error)),
            },
        };
        let totals = self
            .preparation
            .totals
            .lock()
            .unwrap_or_else(|lock| lock.into_inner());
        serde_json::to_string(&Snapshot {
            preparation: &totals,
            retrieval: self.restore.snapshot(),
            ledger,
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
            if !root.contains_key("protocol")
                && let Some(query) = self.defaults.get("query")
            {
                root.entry("query").or_insert_with(|| query.clone());
            }
        } else {
            let mut defaults = self.defaults.clone();
            let wrapper = matches!(kind, CallKind::Wrapper);
            let provider = wrapper || matches!(kind, CallKind::Provider);
            let inapplicable_policy = |key: &str| {
                (!matches!(kind, CallKind::Provider)
                    && matches!(
                        key,
                        "compress_system"
                            | "compress_user_messages"
                            | "reserve_output_tokens"
                            | "read_lifecycle"
                    ))
                    || (!provider
                        && matches!(key, "frozen_prefix_messages" | "protect_recent_turns"))
            };
            if let Some(Value::Object(policy)) = defaults.get_mut("policy") {
                policy.retain(|key, _| !inapplicable_policy(key));
            }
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
                for key in options.keys() {
                    if (provider && key == "query")
                        || (wrapper
                            && matches!(
                                key.as_str(),
                                "format" | "target_tokens" | "require_target"
                            ))
                    {
                        return Err(bad());
                    }
                }
                if let Some(Value::Object(policy)) = options.get("policy")
                    && policy.keys().any(|key| inapplicable_policy(key))
                {
                    return Err(bad());
                }
                merge_defaults(&mut defaults, options);
            }
            apply_config_disables(&mut defaults, &self.config_disabled).ok_or_else(bad)?;
            root.insert("options".into(), Value::Object(defaults));
        }
        serde_json::from_value(call).map_err(|_| bad())
    }
}

pub(super) struct PreparationActivity {
    totals: Mutex<PreparationStats>,
    ledger: Option<SdkLedger>,
}

#[derive(Default, Serialize)]
struct PreparationStats {
    calls: u64,
    changed: u64,
    tokens_before: u64,
    tokens_after: u64,
    saved: u64,
    would_save: u64,
    exact_calls: u64,
    #[serde(flatten)]
    cost: super::ledger::SavedCost,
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
        let mut stats = self.totals.lock().unwrap_or_else(|lock| lock.into_inner());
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
                if decision.mode != crate::report::SupportMode::Observe
                    && let Some(saved) = decision.saved
                {
                    stats.cost.record(saved, decision.input_rate_nanos);
                }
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
                for reason in &decision.unit_skips {
                    increment(&mut stats.skips, reason);
                }
                decision
                    .reason
                    .as_ref()
                    .filter(|reason| !decision.unit_skips.contains(*reason))
                    .cloned()
            }
            Err(error) => serde_json::to_value(error.code)
                .ok()
                .and_then(|code| code.as_str().map(str::to_owned)),
        };
        if let Some(reason) = reason {
            increment(&mut stats.skips, &reason);
        }
        drop(stats);
        if let (Some(ledger), Ok(decision)) = (&self.ledger, result) {
            ledger.record(decision);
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
    fn opted_in_sdk_ledger_records_only_after_a_counted_preparation() {
        let dir = std::env::temp_dir().join(format!(
            "tokenfold-sdk-ledger-{}",
            crate::stats::generate_request_id()
        ));
        let client =
            SdkClient::open(&serde_json::json!({"ledger": true, "data_dir": dir}).to_string())
                .unwrap_or_else(|code| panic!("ledger opt-in refused: {code}"));
        let stats = |client: &SdkClient| -> Value {
            serde_json::from_str(&client.stats_json().unwrap()).unwrap()
        };
        assert_eq!(stats(&client)["ledger"]["recorded_calls"], 0);
        assert!(!dir.exists());
        let response: Value = serde_json::from_str(
            &client
                .prepare_json_until(
                    r#"{"input":{"kind":"text","text":"local private ledger fixture"}}"#,
                    None,
                )
                .unwrap(),
        )
        .unwrap();
        assert!(response.get("error").is_none(), "{response:?}");
        assert_eq!(stats(&client)["ledger"]["recorded_calls"], 1);
        let raw = std::fs::read_to_string(dir.join("ledger.db")).unwrap();
        assert!(raw.contains(r#""surface":"sdk""#));
        assert!(!raw.contains("local private ledger fixture"));
        let store = crate::stats::LedgerStore::new(dir.join("ledger.db"));
        let mut old = store.read_all().unwrap().remove(0);
        old.request_id = "older-sdk-request".into();
        old.timestamp = crate::stats::format_unix_timestamp(crate::stats::now_unix() - 3 * 86_400);
        store.append(&old).unwrap();
        let mut unrelated = old.clone();
        unrelated.surface = "proxy".into();
        store.append(&unrelated).unwrap();
        assert_eq!(stats(&client)["ledger"]["recorded_calls"], 2);
        let recent: Value =
            serde_json::from_str(&client.stats_since_json(Some("24h")).unwrap()).unwrap();
        assert_eq!(recent["ledger"]["recorded_calls"], 1);
        assert_eq!(recent["ledger"]["window"], "24h");
        let missing: Value = serde_json::from_str(
            &SdkClient::open("{}")
                .unwrap()
                .stats_since_json(Some("24h"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(missing["error"]["code"], "needs_ledger");
        let cancelled = SdkCancellation::default();
        cancelled.cancel();
        let _ = client
            .prepare_json_until(
                r#"{"input":{"kind":"text","text":"not committed"}}"#,
                Some(&cancelled),
            )
            .unwrap();
        assert_eq!(stats(&client)["ledger"]["recorded_calls"], 2);
        std::fs::write(store.path(), b"invalid-private-row").unwrap();
        assert_eq!(stats(&client)["error"]["code"], "ledger_unavailable");
        assert!(!stats(&client).to_string().contains("invalid-private-row"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn simulation_preserves_the_internal_exit_code_from_its_adapter() {
        let client = SdkClient::open("{}").unwrap();
        let error = client
            .simulate(
                r#"{"protocol":"openai_chat","request":"private canary"}"#,
                Some(|_, _, _, _, _, _| Err(super::super::ProviderError::Internal)),
            )
            .unwrap_err();
        assert_eq!(error.exit_code(), 6);
        assert!(matches!(error, TokenFoldError::InternalError(_)));
        assert!(!error.to_string().contains("private canary"));
    }

    #[test]
    fn tool_exclusions_from_config_defaults_and_calls_are_additive() {
        let mut defaults = serde_json::Map::from_iter([(
            "policy".to_owned(),
            serde_json::json!({"exclude_tools":["configured"],"protect_reads":true,"protection_rules":[{"kind":"diff","tool":"review"}]}),
        )]);
        for options in [
            serde_json::json!({"policy":{"exclude_tools":["client"],"protection_rules":[]}}),
            serde_json::json!({"policy":{"exclude_tools":["request"],"protect_reads":false}}),
        ] {
            merge_defaults(&mut defaults, options.as_object().unwrap().clone());
        }
        let parsed: PrepareOptions = serde_json::from_value(Value::Object(defaults)).unwrap();
        assert_eq!(
            parsed.policy.exclude_tools,
            ["client", "configured", "request"]
                .map(str::to_owned)
                .into()
        );
        assert_eq!(parsed.policy.protect_reads, Some(true));
        assert_eq!(
            parsed.policy.protection_rules.first().unwrap().tool,
            "review"
        );
    }

    #[test]
    fn explicit_read_lifecycle_veto_survives_policy_merge() {
        for (host, call) in [(false, true), (true, false), (true, true)] {
            let mut defaults = serde_json::json!({"policy":{"read_lifecycle":host}});
            let request = serde_json::json!({"policy":{"read_lifecycle":call}});
            merge_defaults(
                defaults.as_object_mut().unwrap(),
                request.as_object().unwrap().clone(),
            );
            let parsed: PrepareOptions = serde_json::from_value(defaults).unwrap();
            assert_eq!(parsed.policy.read_lifecycle, Some(host && call));
        }
    }

    #[test]
    fn callers_cannot_lower_trusted_turn_or_prefix_protection() {
        let mut defaults =
            serde_json::json!({"policy":{"protect_recent_turns":3,"frozen_prefix_messages":5}})
                .as_object()
                .unwrap()
                .clone();
        merge_defaults(
            &mut defaults,
            serde_json::json!({"policy":{"protect_recent_turns":0,"frozen_prefix_messages":2}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(defaults["policy"]["protect_recent_turns"], 3);
        assert_eq!(defaults["policy"]["frozen_prefix_messages"], 5);
        merge_defaults(
            &mut defaults,
            serde_json::json!({"policy":{"protect_recent_turns":4,"frozen_prefix_messages":6}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(defaults["policy"]["protect_recent_turns"], 4);
        assert_eq!(defaults["policy"]["frozen_prefix_messages"], 6);
    }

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
