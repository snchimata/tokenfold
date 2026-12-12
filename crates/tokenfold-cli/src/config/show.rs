//! Allowlisted diagnostic views. Never serialize a resolved file or argv directly.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokenfold_core::TokenFoldError;
use tokenfold_core::config::proxy::{
    ProxyArgsError, ProxySource, ResolvedProxyArgs, proxy_preset, request_preset, request_target,
    resolve_proxy_args,
};
use tokenfold_core::config::{
    AnalyticsSection, SavingsDefaults, env_string, load_host_config,
    load_local_config_with_project_source,
};
use tokenfold_core::pipeline::{format_label, mode_label, task_scope_label};

use super::{CliOverrides, Effective, RawConfig, resolve_loaded};
use crate::GlobalFlags;
use crate::args::PresetArg;
use crate::format::FormatArg;

#[derive(clap::Args)]
pub struct ShowArgs {
    /// Preview a local CLI preset override.
    #[arg(long)]
    preset: Option<PresetArg>,
    /// Preview a local CLI target override.
    #[arg(long)]
    target_tokens: Option<usize>,
    /// Preview a local CLI input format override.
    #[arg(long)]
    format: Option<FormatArg>,
    /// Preview the X-TokenFold-Preset header, without making a request.
    #[arg(long)]
    request_preset: Option<String>,
    /// Preview the X-TokenFold-Target-Tokens header, without making a request.
    #[arg(long)]
    request_target_tokens: Option<String>,
}

pub fn run(global: &GlobalFlags, args: ShowArgs) -> Result<i32, TokenFoldError> {
    let mut argv = vec![std::ffi::OsString::from("tokenfold-proxy")];
    if let Some(config) = &global.config {
        argv.push("--config".into());
        argv.push(config.as_os_str().to_owned());
    }
    let resolved = resolve_proxy_args(argv).map_err(proxy_error)?;
    let mut proxy = resolved.public_view().map_err(proxy_error)?;
    let (policy, analytics) = proxy_sections(&resolved)?;
    proxy["policy"] = policy;
    proxy["analytics"] = analytics;
    let proxy_request = proxy_request(&resolved, &args)?;

    let overrides = crate::overrides_for(
        global,
        args.preset,
        args.target_tokens,
        args.format,
        false,
        None,
    );
    // Retain key presence solely to distinguish explicit false/zero/empty settings from defaults.
    let invalid = |_| TokenFoldError::ConfigError("could not inspect local configuration".into());
    let (file, path, project) =
        load_local_config_with_project_source::<toml::Table>(global.config.as_deref())
            .map_err(invalid)?;
    let cfg: RawConfig = toml::Value::Table(file.clone())
        .try_into()
        .map_err(|_| TokenFoldError::ConfigError("could not inspect local configuration".into()))?;
    let resolved = resolve_loaded(&overrides, cfg, path, project).map_err(invalid)?;
    let file_source = source(
        global.config.is_some(),
        std::env::var_os("TOKENFOLD_CONFIG").is_some(),
        resolved.config_path.is_some(),
    );
    let local = json!({
        "scope": "local_cli_with_supplied_options",
        "config": {"configured": resolved.config_path.is_some(), "source": file_source, "project": project},
        "compression": compression_view(&file, &resolved.effective, &overrides, global),
        "policy": policy_view(&file, resolved.effective.deadline_ms, resolved.effective.thresholds,
            resolved.effective.reserve_output_tokens,
            (resolved.effective.role_policy, resolved.effective.tool_policy.protect_recent_turns), project,
            (resolved.effective.savings_profile.as_ref(), resolved.effective.default_keep_ratio)),
        "output": output_view(&file, &resolved.effective, &overrides, global.no_truncate),
        "retrieval": retrieval_view(&file, &resolved.effective, &overrides),
        "analytics": analytics_view(&file, resolved.effective.analytics_enabled,
            resolved.effective.analytics_retention_days, resolved.effective.analytics_hash_project_paths),
        "filters": filters_view(&file, &resolved.effective),
    });
    println!(
        "{}",
        crate::json_pretty(&json!({
            "scope": "proxy_startup_without_daemon_flags",
            "proxy": proxy,
            "proxy_request": proxy_request,
            "local": local,
        }))?
    );
    Ok(0)
}

fn proxy_error(error: ProxyArgsError) -> TokenFoldError {
    match error {
        ProxyArgsError::Config(error) => error,
        ProxyArgsError::Cli(_) => {
            TokenFoldError::InvalidInput("could not inspect proxy configuration".into())
        }
    }
}

fn proxy_request(proxy: &ResolvedProxyArgs, args: &ShowArgs) -> Result<Value, TokenFoldError> {
    let startup_source = |id: &str| {
        proxy
            .sources
            .get(id)
            .copied()
            .unwrap_or(ProxySource::Default)
    };
    let preset = if let Some(raw) = &args.request_preset {
        let preset =
            request_preset(raw).map_err(|message| TokenFoldError::InvalidInput(message.into()))?;
        field(mode_label(preset), "request_header")
    } else {
        let source = startup_source("preset");
        let preset = proxy_preset(&proxy.args.preset, source).map_err(proxy_error)?;
        field(mode_label(preset), source)
    };
    let target = if let Some(raw) = &args.request_target_tokens {
        let target =
            request_target(raw).map_err(|message| TokenFoldError::InvalidInput(message.into()))?;
        field(target, "request_header")
    } else {
        field(proxy.args.target_tokens, startup_source("target_tokens"))
    };
    Ok(json!({"preset": preset, "target_tokens": target}))
}

fn proxy_sections(proxy: &ResolvedProxyArgs) -> Result<(Value, Value), TokenFoldError> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Sections {
        analytics: AnalyticsSection,
    }
    let invalid = |_| {
        TokenFoldError::ConfigError("could not inspect trusted proxy policy or analytics".into())
    };
    let file = load_host_config::<toml::Table>(proxy.args.config.as_deref()).map_err(invalid)?;
    let sections: Sections = toml::Value::Table(file.clone()).try_into().map_err(|_| {
        TokenFoldError::ConfigError("could not inspect trusted proxy policy or analytics".into())
    })?;
    let p = &proxy.policy;
    let a = sections.analytics.resolve().map_err(invalid)?;
    Ok((
        Value::Object(policy_view(
            &file,
            p.deadline_ms().map_err(invalid)?,
            p.thresholds,
            p.reserve_output_tokens,
            (p.role_policy, p.tool_policy()?.protect_recent_turns),
            false,
            (proxy.savings_profile.as_ref(), proxy.default_keep_ratio),
        )),
        Value::Object(analytics_view(
            &file,
            a.enabled,
            a.retention_days,
            a.hash_project_paths,
        )),
    ))
}

const DEFAULT: &str = "default";
const FILE: &str = "config_file";
const ENV: &str = "environment";
const FLAG: &str = "flag";

fn source(flag: bool, environment: bool, file: bool) -> &'static str {
    if flag {
        FLAG
    } else if environment {
        ENV
    } else if file {
        FILE
    } else {
        DEFAULT
    }
}

fn field(value: impl Serialize, source: impl Serialize) -> Value {
    json!({"value": value, "source": source})
}

struct Section<'a> {
    file: Option<&'a toml::Table>,
    out: Map<String, Value>,
}

impl<'a> Section<'a> {
    fn new(file: &'a toml::Table, key: &str) -> Self {
        Self {
            file: file.get(key).and_then(toml::Value::as_table),
            out: Map::new(),
        }
    }

    fn has(&self, key: &str) -> bool {
        self.file.is_some_and(|file| file.contains_key(key))
    }

    fn insert(&mut self, key: &str, value: Value) {
        self.out.insert(key.into(), value);
    }

    fn value(&mut self, key: &str, value: impl Serialize, env: &str, flag: bool) {
        self.insert(
            key,
            field(
                value,
                source(
                    flag,
                    !env.is_empty() && env_string(env).is_some(),
                    self.has(key),
                ),
            ),
        );
    }

    fn private(&mut self, key: &str, env: &str) {
        let source = source(false, env_string(env).is_some(), self.has(key));
        self.insert(
            key,
            json!({"configured": source != DEFAULT, "source": source}),
        );
    }
}

fn compression_view(
    file: &toml::Table,
    e: &Effective,
    o: &CliOverrides,
    global: &GlobalFlags,
) -> Map<String, Value> {
    let mut view = Section::new(file, "compression");
    view.value(
        "preset",
        mode_label(e.preset),
        "TOKENFOLD_COMPRESSION_PRESET",
        o.preset.is_some(),
    );
    let target_source = source(
        o.target_tokens.is_some(),
        env_string("TOKENFOLD_COMPRESSION_TARGET_TOKENS").is_some(),
        view.has("target_tokens"),
    );
    let target_source = if target_source == DEFAULT && e.target_tokens.is_some() {
        "savings_profile"
    } else {
        target_source
    };
    view.insert("target_tokens", field(e.target_tokens, target_source));
    view.value(
        "format",
        e.format.map_or("auto", format_label),
        "TOKENFOLD_COMPRESSION_FORMAT",
        o.format.is_some(),
    );
    view.value(
        "representation",
        global.representation,
        "",
        global.representation_explicit,
    );
    view.value(
        "task_scope",
        task_scope_label(e.task_scope),
        "TOKENFOLD_COMPRESSION_TASK_SCOPE",
        o.task_scope.is_some(),
    );
    view.value(
        "experimental",
        e.experimental,
        "TOKENFOLD_COMPRESSION_EXPERIMENTAL",
        o.experimental,
    );
    view.value(
        "enable",
        &e.enable,
        "TOKENFOLD_COMPRESSION_ENABLE",
        !o.enable.is_empty(),
    );
    view.value(
        "preserve_latest_user_message",
        e.preserve_latest_user_message,
        "TOKENFOLD_COMPRESSION_PRESERVE_LATEST_USER_MESSAGE",
        false,
    );
    let env_disabled = env_string("TOKENFOLD_COMPRESSION_DISABLED").is_some();
    let sources: Vec<_> = [
        (!o.compressors.is_empty() || !o.disable.is_empty()).then_some(FLAG),
        env_disabled.then_some(ENV),
        (view.has("compressors") || (!env_disabled && view.has("disabled"))).then_some(FILE),
    ]
    .into_iter()
    .flatten()
    .collect();
    let winner = match sources.as_slice() {
        [] => DEFAULT,
        [single] => single,
        _ => "combined",
    };
    view.insert(
        "disabled",
        json!({"value":e.disabled,"source":winner,"sources":sources}),
    );
    view.out
}

fn policy_view(
    file: &toml::Table,
    deadline: Option<u64>,
    thresholds: tokenfold_core::budget::SizeThresholds,
    reserve: usize,
    (roles, recent_turns): (tokenfold_core::budget::RolePolicy, usize),
    project: bool,
    savings: (Option<&SavingsDefaults>, Option<f64>),
) -> Map<String, Value> {
    let mut view = Section::new(file, "policy");
    view.value(
        "deadline_ms",
        deadline,
        "TOKENFOLD_POLICY_DEADLINE_MS",
        false,
    );
    for (key, value) in [
        ("min_unit_tokens", thresholds.min_unit_tokens),
        ("min_lossy_tokens", thresholds.min_lossy_tokens),
        ("min_items", thresholds.min_items),
        ("shell_lossy_min_chars", thresholds.shell_lossy_min_chars),
    ] {
        view.value(key, value, "", false);
    }
    for (key, value) in [
        ("reserve_output_tokens", json!(reserve)),
        ("compress_system", json!(roles.compress_system)),
        (
            "frozen_prefix_messages",
            json!(roles.frozen_prefix_messages),
        ),
        (
            "compress_user_messages",
            json!(roles.compress_user_messages),
        ),
    ] {
        view.insert(
            key,
            field(value, source(false, false, !project && view.has(key))),
        );
    }
    let (profile, keep_ratio) = savings;
    view.insert(
        "protect_recent_turns",
        field(
            json!(recent_turns),
            source(
                false,
                false,
                recent_turns != 0 || !project && view.has("protect_recent_turns"),
            ),
        ),
    );
    if let Some(profile) = profile {
        view.insert("savings_profile", field(&profile.name, FILE));
    }
    if let Some(ratio) = keep_ratio {
        let origin = if view.has("keep_ratio") {
            FILE
        } else {
            "savings_profile"
        };
        view.insert("keep_ratio", field(ratio, origin));
    }
    view.out
}

fn output_view(
    file: &toml::Table,
    e: &Effective,
    o: &CliOverrides,
    no_truncate: bool,
) -> Map<String, Value> {
    let mut view = Section::new(file, "output");
    let color_env =
        env_string("TOKENFOLD_OUTPUT_NO_COLOR").is_some() || std::env::var_os("NO_COLOR").is_some();
    view.insert(
        "no_color",
        field(
            e.no_color,
            source(o.no_color, color_env, view.has("no_color")),
        ),
    );
    view.value("quiet", e.quiet, "TOKENFOLD_OUTPUT_QUIET", o.quiet);
    view.value("json", e.json, "TOKENFOLD_OUTPUT_JSON", o.json);
    view.insert(
        "no_truncate",
        field(no_truncate, source(no_truncate, false, false)),
    );
    view.out
}

fn retrieval_view(file: &toml::Table, e: &Effective, o: &CliOverrides) -> Map<String, Value> {
    let mut view = Section::new(file, "retrieval");
    view.value(
        "store_originals",
        e.retrieval_store_originals,
        "TOKENFOLD_RETRIEVAL_STORE_ORIGINALS",
        o.store_originals,
    );
    view.value(
        "ttl_seconds",
        e.retrieval_ttl_seconds,
        "TOKENFOLD_RETRIEVAL_TTL_SECONDS",
        o.retrieval_ttl_seconds.is_some(),
    );
    view.value(
        "max_store_bytes",
        e.retrieval_max_store_bytes,
        "TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES",
        false,
    );
    view.value(
        "max_restore_bytes",
        e.retrieval_max_restore_bytes,
        "TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES",
        false,
    );
    let backend = match e.retrieval_backend.as_str() {
        value @ ("filesystem" | "memory" | "sqlite") => value,
        _ => "unsupported",
    };
    view.value("backend", backend, "TOKENFOLD_RETRIEVAL_BACKEND", false);
    view.private("store_path", "TOKENFOLD_RETRIEVAL_STORE_PATH");
    view.private("namespace", "TOKENFOLD_RETRIEVAL_NAMESPACE");
    let source = source(
        false,
        env_string("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES").is_some(),
        view.has("authorized_namespaces"),
    );
    view.insert(
        "authorized_namespaces",
        json!({"count":e.retrieval_authorized_namespaces.len(),"source":source}),
    );
    view.out
}

fn analytics_view(
    file: &toml::Table,
    enabled: bool,
    retention: u64,
    hash_paths: bool,
) -> Map<String, Value> {
    let mut view = Section::new(file, "analytics");
    view.value("enabled", enabled, "TOKENFOLD_ANALYTICS_ENABLED", false);
    view.value(
        "retention_days",
        retention,
        "TOKENFOLD_ANALYTICS_RETENTION_DAYS",
        false,
    );
    view.value(
        "hash_project_paths",
        hash_paths,
        "TOKENFOLD_ANALYTICS_HASH_PROJECT_PATHS",
        false,
    );
    let source = source(
        false,
        std::env::var_os("TOKENFOLD_ANALYTICS_LEDGER_DB").is_some_and(|v| !v.is_empty()),
        view.has("ledger_db"),
    );
    view.insert(
        "ledger_db",
        json!({"configured":source != DEFAULT,"source":source}),
    );
    view.out
}

fn filters_view(file: &toml::Table, e: &Effective) -> Map<String, Value> {
    let mut view = Section::new(file, "filters");
    view.value(
        "enabled",
        e.filters_enabled,
        "TOKENFOLD_FILTERS_ENABLED",
        false,
    );
    view.value(
        "trust_project_filters",
        e.filters_trust_project_filters,
        "TOKENFOLD_TRUST_PROJECT_FILTERS",
        false,
    );
    for (key, env) in [
        ("project_filters", "TOKENFOLD_FILTERS_PROJECT_FILTERS"),
        ("user_filters", "TOKENFOLD_FILTERS_USER_FILTERS"),
        ("trust_store", "TOKENFOLD_FILTERS_TRUST_STORE"),
    ] {
        view.private(key, env);
    }
    view.out
}
