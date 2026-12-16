//! `tokenfold.toml` / env-var / flag precedence: flags beat environment variables, which beat
//! the config file (`tokenfold.toml` / `.tokenfoldrc`), which beats built-in defaults. Only the
//! `[compression]`, `[policy]`, `[output]`, `[safety]`, `[retrieval]`, `[analytics]`, and `[filters]`
//! sections are implemented — the remaining documented sections (`proxy`,
//! `update`, `benchmark`, `estimator`) describe subsystems that don't exist yet (v0.2+); they
//! parse as ignored unknown top-level tables rather than being rejected, so a config file
//! following the full documented schema doesn't break against this subset.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use tokenfold_core::config::{
    AnalyticsSection, CompressorControls, PolicySection, SavingsDefaults, env_bool, env_csv,
    env_string, load_host_config, load_local_config_with_project_source,
};
use tokenfold_core::{InputFormat, Preset, TaskScope, TokenFoldError};

use crate::args::{PresetArg, TaskScopeArg};
use crate::format::FormatArg;

pub mod show;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawConfig {
    compression: CompressionSection,
    policy: PolicySection,
    output: OutputSection,
    retrieval: RetrievalSection,
    analytics: AnalyticsSection,
    filters: FiltersSection,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CompressionSection {
    preset: Option<PresetArg>,
    target_tokens: Option<usize>,
    format: Option<String>,
    task_scope: Option<TaskScopeArg>,
    preserve_latest_user_message: Option<bool>,
    compressors: Option<Vec<String>>,
    disabled: Vec<String>,
    experimental: bool,
    enable: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OutputSection {
    no_color: bool,
    quiet: bool,
    json: bool,
}

/// `[retrieval]` — settings for publishing and reading reversible evidence.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct RetrievalSection {
    store_originals: bool,
    namespace: Option<String>,
    ttl_seconds: Option<u64>,
    /// Accepted when the CLI shares a host config with the proxy; only the proxy runs this timer.
    #[serde(rename = "gc_interval_secs")]
    _gc_interval_secs: Option<u64>,
    max_store_bytes: Option<u64>,
    backend: Option<String>,
    store_path: Option<PathBuf>,
    /// EP-05: namespaces `tokenfold retrieve` may read. Empty/absent means unrestricted.
    authorized_namespaces: Vec<String>,
    /// EP-05: per-retrieval restored-context byte budget. Absent means unbounded.
    max_restore_bytes: Option<usize>,
}

/// `[filters]` — filter-pack discovery and trust settings. `deny_unknown_fields` below makes
/// these five the complete accepted key set: `enabled`, `project_filters`, `user_filters`,
/// `trust_store`, `trust_project_filters`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FiltersSection {
    enabled: Option<bool>,
    project_filters: Option<PathBuf>,
    user_filters: Option<PathBuf>,
    trust_store: Option<PathBuf>,
    trust_project_filters: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub preset: Option<PresetArg>,
    pub target_tokens: Option<usize>,
    pub format: Option<FormatArg>,
    pub compressors: Vec<String>,
    pub disable: Vec<String>,
    pub json: bool,
    pub no_color: bool,
    pub quiet: bool,
    pub experimental: bool,
    pub task_scope: Option<TaskScopeArg>,
    pub enable: Vec<String>,
    pub store_originals: bool,
    pub retrieve_namespace: Option<String>,
    pub retrieval_ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Effective {
    pub preset: Preset,
    pub target_tokens: Option<usize>,
    pub savings_profile: Option<SavingsDefaults>,
    pub default_keep_ratio: Option<f64>,
    pub deadline_ms: Option<u64>,
    pub thresholds: tokenfold_core::budget::SizeThresholds,
    pub reserve_output_tokens: usize,
    pub role_policy: tokenfold_core::budget::RolePolicy,
    pub tool_policy: tokenfold_core::config::ToolPolicySettings,
    /// `None` means the user did not pin a format: detect it per input in core.
    pub format: Option<InputFormat>,
    pub task_scope: TaskScope,
    pub disabled: Vec<String>,
    pub experimental: bool,
    pub enable: Vec<String>,
    pub preserve_latest_user_message: bool,
    pub no_color: bool,
    pub quiet: bool,
    pub json: bool,
    pub retrieval_store_originals: bool,
    pub retrieval_namespace: String,
    pub retrieval_ttl_seconds: Option<u64>,
    /// Atomic admission limit for compression-time evidence storage.
    pub retrieval_max_store_bytes: Option<u64>,
    pub retrieval_backend: String,
    pub retrieval_store_path: Option<PathBuf>,
    /// Namespaces `tokenfold retrieve` may read. Empty means unrestricted (the pre-EP-05
    /// behavior); a non-empty list turns retrieval into an authorization boundary.
    pub retrieval_authorized_namespaces: Vec<String>,
    /// Per-retrieval restored-context budget in bytes. `None` means unbounded.
    pub retrieval_max_restore_bytes: Option<usize>,
    pub analytics_enabled: bool,
    pub analytics_ledger_path: PathBuf,
    pub analytics_retention_days: u64,
    pub analytics_hash_project_paths: bool,
    pub filters_enabled: bool,
    pub filters_project_filters_path: PathBuf,
    pub filters_user_filters_path: PathBuf,
    pub filters_trust_store_path: PathBuf,
    pub filters_trust_project_filters: bool,
}

#[derive(Debug)]
pub struct Resolved {
    pub effective: Effective,
    pub config_path: Option<PathBuf>,
    pub project_retrieval_settings: bool,
}

pub struct FeatureSelection {
    pub task_scope: TaskScope,
    pub experimental: bool,
    pub enable: Vec<String>,
}

impl FeatureSelection {
    pub fn load_host(
        explicit: Option<&Path>,
        overrides: &CliOverrides,
    ) -> Result<Self, TokenFoldError> {
        // Keep ignoring unrelated config keys at MCP startup.
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Config {
            compression: SelectionSection,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct SelectionSection {
            task_scope: Option<TaskScopeArg>,
            experimental: bool,
            enable: Vec<String>,
        }
        let Config { compression } = load_host_config(explicit)?;
        Self::resolve(
            overrides,
            compression.task_scope,
            compression.experimental,
            compression.enable,
        )
    }

    fn resolve(
        overrides: &CliOverrides,
        task_scope: Option<TaskScopeArg>,
        experimental: bool,
        file_enable: Vec<String>,
    ) -> Result<Self, TokenFoldError> {
        let validate = |ids: &[String], source| {
            for id in ids {
                tokenfold_core::modes::validate_compressor_id(id, false).map_err(|_| {
                    TokenFoldError::ConfigError(format!("unknown compressor ID in {source}"))
                })?;
            }
            Ok::<_, TokenFoldError>(())
        };
        validate(&file_enable, "[compression].enable")?;
        let env_enable = env_csv("TOKENFOLD_COMPRESSION_ENABLE");
        if let Some(ids) = &env_enable {
            validate(ids, "TOKENFOLD_COMPRESSION_ENABLE")?;
        }
        let enable = if overrides.enable.is_empty() {
            env_enable.unwrap_or(file_enable)
        } else {
            CompressorControls::validate_flags(&overrides.enable, &[])?;
            overrides.enable.clone()
        };
        let task_scope = if let Some(scope) = overrides.task_scope {
            scope.to_core()
        } else if let Some(scope) = env_string("TOKENFOLD_COMPRESSION_TASK_SCOPE") {
            TaskScopeArg::parse(&scope)
                .map_err(TokenFoldError::ConfigError)?
                .to_core()
        } else {
            task_scope.map_or(TaskScope::All, TaskScopeArg::to_core)
        };
        let experimental = resolve_bool(
            overrides.experimental,
            "TOKENFOLD_COMPRESSION_EXPERIMENTAL",
            experimental,
        )?;
        Ok(Self {
            task_scope,
            experimental,
            enable,
        })
    }
}

pub fn resolve(
    overrides: &CliOverrides,
    explicit_config: Option<&Path>,
) -> Result<Resolved, TokenFoldError> {
    let (cfg, config_path, from_project) =
        load_local_config_with_project_source::<RawConfig>(explicit_config)?;
    resolve_loaded(overrides, cfg, config_path, from_project)
}

pub fn resolve_trusted(explicit_config: Option<&Path>) -> Result<Effective, TokenFoldError> {
    let cfg = load_host_config::<RawConfig>(explicit_config)?;
    resolve_loaded(&CliOverrides::default(), cfg, None, false).map(|resolved| resolved.effective)
}

pub fn resolve_ledger_reset_path(explicit: Option<&Path>) -> Result<PathBuf, TokenFoldError> {
    let (local, _, from_project) = load_local_config_with_project_source::<RawConfig>(explicit)?;
    let ledger = local.analytics.resolve()?.ledger_path;
    if from_project {
        let host = load_host_config::<RawConfig>(None)?
            .analytics
            .resolve()?
            .ledger_path;
        if ledger != host {
            return Err(TokenFoldError::ConfigError(
                "ledger reset refuses a project-selected ledger; select a trusted --config".into(),
            ));
        }
    }
    Ok(ledger)
}

fn resolve_loaded(
    overrides: &CliOverrides,
    cfg: RawConfig,
    config_path: Option<PathBuf>,
    from_project: bool,
) -> Result<Resolved, TokenFoldError> {
    let project_retrieval_settings = from_project && cfg.retrieval != RetrievalSection::default();
    let (savings_profile, default_keep_ratio) = if from_project {
        (None, None)
    } else {
        let profile = cfg.policy.savings_defaults()?;
        let ratio = cfg.policy.default_keep_ratio(profile.as_ref())?;
        (profile, ratio)
    };

    let preset = match overrides.preset {
        Some(m) => m.to_core(),
        None => match env_string("TOKENFOLD_COMPRESSION_PRESET") {
            Some(s) => PresetArg::parse(&s)
                .map_err(TokenFoldError::ConfigError)?
                .to_core(),
            None => cfg
                .compression
                .preset
                .map(PresetArg::to_core)
                .unwrap_or(Preset::Balanced),
        },
    };

    let target_tokens = if let Some(t) = overrides.target_tokens {
        Some(t)
    } else if let Some(raw) = env_string("TOKENFOLD_COMPRESSION_TARGET_TOKENS") {
        Some(raw.trim().parse::<usize>().map_err(|_| {
            TokenFoldError::ConfigError(format!(
                "invalid integer for TOKENFOLD_COMPRESSION_TARGET_TOKENS: {raw:?}"
            ))
        })?)
    } else {
        cfg.compression.target_tokens
    }
    .or_else(|| {
        savings_profile
            .as_ref()
            .and_then(|profile| profile.target_tokens)
    });

    let format = if let Some(f) = overrides.format {
        Some(f.to_input_format())
    } else if let Some(s) = env_string("TOKENFOLD_COMPRESSION_FORMAT") {
        Some(
            FormatArg::parse(&s)
                .map_err(TokenFoldError::ConfigError)?
                .to_input_format(),
        )
    } else if let Some(s) = &cfg.compression.format {
        Some(
            FormatArg::parse(s)
                .map_err(TokenFoldError::ConfigError)?
                .to_input_format(),
        )
    } else {
        None
    };
    // `auto` is the same as "unset": both mean "sniff the format from content".
    let format = format.filter(|f| !matches!(f, InputFormat::Auto));

    let FeatureSelection {
        task_scope,
        experimental,
        enable,
    } = FeatureSelection::resolve(
        overrides,
        cfg.compression.task_scope,
        cfg.compression.experimental,
        cfg.compression.enable,
    )?;

    let disabled = CompressorControls {
        compressors: cfg.compression.compressors,
        disabled: cfg.compression.disabled,
    }
    .resolve(&overrides.compressors, &overrides.disable)?;

    let preserve_latest_user_message = if let Some(v) =
        env_bool("TOKENFOLD_COMPRESSION_PRESERVE_LATEST_USER_MESSAGE").transpose()?
    {
        v
    } else {
        cfg.compression.preserve_latest_user_message.unwrap_or(true)
    };

    // `NO_COLOR` (bare, presence-only per no-color.org) and `TOKENFOLD_OUTPUT_NO_COLOR`
    // (explicit true/false) share the "environment" precedence tier; the explicit form wins
    // over the bare one when both are set.
    let no_color = if overrides.no_color {
        true
    } else if let Some(v) = env_bool("TOKENFOLD_OUTPUT_NO_COLOR").transpose()? {
        v
    } else if std::env::var_os("NO_COLOR").is_some() {
        true
    } else {
        cfg.output.no_color
    };

    let quiet = resolve_bool(overrides.quiet, "TOKENFOLD_OUTPUT_QUIET", cfg.output.quiet)?;

    let json = resolve_bool(overrides.json, "TOKENFOLD_OUTPUT_JSON", cfg.output.json)?;

    let retrieval_store_originals = resolve_bool(
        overrides.store_originals,
        "TOKENFOLD_RETRIEVAL_STORE_ORIGINALS",
        cfg.retrieval.store_originals,
    )?;

    let retrieval_namespace = if let Some(ns) = &overrides.retrieve_namespace {
        ns.clone()
    } else if let Some(ns) = env_string("TOKENFOLD_RETRIEVAL_NAMESPACE") {
        ns
    } else if let Some(ns) = &cfg.retrieval.namespace {
        ns.clone()
    } else {
        "default".to_string()
    };

    let retrieval_ttl_seconds = if let Some(ttl) = overrides.retrieval_ttl_seconds {
        Some(ttl)
    } else if let Some(raw) = env_string("TOKENFOLD_RETRIEVAL_TTL_SECONDS") {
        Some(raw.trim().parse::<u64>().map_err(|_| {
            TokenFoldError::ConfigError(format!(
                "invalid integer for TOKENFOLD_RETRIEVAL_TTL_SECONDS: {raw:?}"
            ))
        })?)
    } else {
        Some(
            cfg.retrieval
                .ttl_seconds
                .unwrap_or(tokenfold_core::retrieval_store::DEFAULT_TTL_SECONDS),
        )
    };

    let retrieval_max_store_bytes =
        if let Some(raw) = env_string("TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES") {
            Some(raw.trim().parse::<u64>().map_err(|_| {
                TokenFoldError::ConfigError(format!(
                    "invalid integer for TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES: {raw:?}"
                ))
            })?)
        } else {
            cfg.retrieval.max_store_bytes
        };

    let retrieval_backend = if let Some(raw) = env_string("TOKENFOLD_RETRIEVAL_BACKEND") {
        raw
    } else {
        cfg.retrieval
            .backend
            .clone()
            .unwrap_or_else(|| "filesystem".to_string())
    };

    let retrieval_store_path = if let Some(raw) = env_string("TOKENFOLD_RETRIEVAL_STORE_PATH") {
        Some(PathBuf::from(raw))
    } else {
        cfg.retrieval.store_path.clone()
    };

    // EP-05 host contract. Both default to "unrestricted"/"unbounded" so an existing install keeps
    // working unchanged; setting them is what turns retrieval into an enforced boundary.
    let retrieval_authorized_namespaces =
        if let Some(raw) = env_string("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES") {
            raw.split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            cfg.retrieval.authorized_namespaces.clone()
        };

    let retrieval_max_restore_bytes =
        if let Some(raw) = env_string("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES") {
            Some(raw.trim().parse::<usize>().map_err(|_| {
                TokenFoldError::ConfigError(format!(
                    "invalid integer for TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES: {raw:?}"
                ))
            })?)
        } else {
            cfg.retrieval.max_restore_bytes
        };

    let analytics = cfg.analytics.resolve()?;

    let filters_enabled = if let Some(v) = env_bool("TOKENFOLD_FILTERS_ENABLED").transpose()? {
        v
    } else {
        cfg.filters.enabled.unwrap_or(true)
    };

    let filters_project_filters_path =
        if let Some(raw) = env_string("TOKENFOLD_FILTERS_PROJECT_FILTERS") {
            PathBuf::from(raw)
        } else {
            cfg.filters
                .project_filters
                .clone()
                .unwrap_or_else(|| PathBuf::from(".tokenfold/filters.toml"))
        };

    let filters_user_filters_path = if let Some(raw) = env_string("TOKENFOLD_FILTERS_USER_FILTERS")
    {
        PathBuf::from(raw)
    } else {
        cfg.filters
            .user_filters
            .clone()
            .unwrap_or_else(tokenfold_core::filters::default_user_filters_path)
    };

    let filters_trust_store_path = if let Some(raw) = env_string("TOKENFOLD_FILTERS_TRUST_STORE") {
        PathBuf::from(raw)
    } else {
        cfg.filters
            .trust_store
            .clone()
            .unwrap_or_else(tokenfold_core::filters::TrustStore::default_path)
    };

    // `TOKENFOLD_TRUST_PROJECT_FILTERS=1` is the literal CI override that lets project-tier
    // filter packs load without a trust-store record — deliberately NOT namespaced as
    // `TOKENFOLD_FILTERS_TRUST_PROJECT_FILTERS` so it matches the documented name exactly.
    let filters_trust_project_filters =
        if let Some(v) = env_bool("TOKENFOLD_TRUST_PROJECT_FILTERS").transpose()? {
            v
        } else {
            cfg.filters.trust_project_filters.unwrap_or(false)
        };

    Ok(Resolved {
        effective: Effective {
            preset,
            target_tokens,
            savings_profile,
            default_keep_ratio,
            deadline_ms: cfg.policy.deadline_ms()?,
            thresholds: cfg.policy.thresholds,
            reserve_output_tokens: if from_project {
                0
            } else {
                cfg.policy.reserve_output_tokens
            },
            // A discovered worktree must not opt the caller into rewriting instructions.
            role_policy: if from_project {
                Default::default()
            } else {
                cfg.policy.role_policy
            },
            tool_policy: cfg.policy.trusted_tool_policy(from_project)?,
            format,
            task_scope,
            disabled,
            experimental,
            enable,
            preserve_latest_user_message,
            no_color,
            quiet,
            json,
            retrieval_store_originals,
            retrieval_namespace,
            retrieval_ttl_seconds,
            retrieval_max_store_bytes,
            retrieval_backend,
            retrieval_store_path,
            retrieval_authorized_namespaces,
            retrieval_max_restore_bytes,
            analytics_enabled: analytics.enabled,
            analytics_ledger_path: analytics.ledger_path,
            analytics_retention_days: analytics.retention_days,
            analytics_hash_project_paths: analytics.hash_project_paths,
            filters_enabled,
            filters_project_filters_path,
            filters_user_filters_path,
            filters_trust_store_path,
            filters_trust_project_filters,
        },
        config_path,
        project_retrieval_settings,
    })
}

/// `flags > env > config` for a boolean setting. The CLI layer only ever contributes `true`
/// (bare presence flags like `--quiet` can't express "explicitly false"), so a lower layer's
/// value only surfaces when the higher layer wasn't set at all — critically, an env var that's
/// explicitly `false` still overrides a `true` set in the config file.
fn resolve_bool(cli_true: bool, env_name: &str, config_val: bool) -> Result<bool, TokenFoldError> {
    if cli_true {
        return Ok(true);
    }
    if let Some(v) = env_bool(env_name).transpose()? {
        return Ok(v);
    }
    Ok(config_val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokenfold_core::config::parse_bool;

    // Env vars are process-global; serialize every test that touches them (or writes a shared
    // temp config file) so parallel `cargo test` threads don't race each other.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn resolve_bool_cli_flag_wins_over_everything() {
        let _g = lock();
        unsafe {
            std::env::remove_var("TOKENFOLD_TEST_BOOL");
        }
        assert!(resolve_bool(true, "TOKENFOLD_TEST_BOOL", false).unwrap());
    }

    #[test]
    fn resolve_bool_env_overrides_config_in_both_directions() {
        let _g = lock();
        unsafe {
            std::env::set_var("TOKENFOLD_TEST_BOOL", "false");
        }
        assert!(!resolve_bool(false, "TOKENFOLD_TEST_BOOL", true).unwrap());
        unsafe {
            std::env::set_var("TOKENFOLD_TEST_BOOL", "true");
        }
        assert!(resolve_bool(false, "TOKENFOLD_TEST_BOOL", false).unwrap());
        unsafe {
            std::env::remove_var("TOKENFOLD_TEST_BOOL");
        }
    }

    #[test]
    fn resolve_bool_falls_back_to_config_when_unset() {
        let _g = lock();
        unsafe {
            std::env::remove_var("TOKENFOLD_TEST_BOOL");
        }
        assert!(resolve_bool(false, "TOKENFOLD_TEST_BOOL", true).unwrap());
    }

    #[test]
    fn parse_bool_accepts_documented_spellings() {
        for v in ["1", "true", "YES", "On"] {
            assert!(parse_bool("x", v).unwrap());
        }
        for v in ["0", "false", "NO", "Off"] {
            assert!(!parse_bool("x", v).unwrap());
        }
        assert!(parse_bool("x", "maybe").is_err());
    }

    #[test]
    fn env_csv_trims_and_drops_empty_entries() {
        let _g = lock();
        unsafe {
            std::env::set_var("TOKENFOLD_TEST_CSV", " a, b ,,c");
        }
        assert_eq!(
            env_csv("TOKENFOLD_TEST_CSV").unwrap(),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        unsafe {
            std::env::remove_var("TOKENFOLD_TEST_CSV");
        }
    }

    #[test]
    fn resolve_reads_a_config_file_and_env_overrides_it() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_config.toml");
        std::fs::write(
            &path,
            "[compression]\npreset = \"aggressive\"\ntarget_tokens = 50\n[output]\njson = true\n",
        )
        .unwrap();

        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert_eq!(resolved.effective.preset, Preset::Aggressive);
        assert_eq!(resolved.effective.target_tokens, Some(50));
        assert!(resolved.effective.json);

        unsafe {
            std::env::set_var("TOKENFOLD_OUTPUT_JSON", "false");
            std::env::set_var("TOKENFOLD_COMPRESSION_PRESET", "conservative");
        }
        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(!resolved.effective.json);
        assert_eq!(resolved.effective.preset, Preset::Conservative);
        unsafe {
            std::env::remove_var("TOKENFOLD_OUTPUT_JSON");
            std::env::remove_var("TOKENFOLD_COMPRESSION_PRESET");
        }

        let overrides = CliOverrides {
            preset: Some(PresetArg::Balanced),
            ..Default::default()
        };
        let resolved = resolve(&overrides, Some(&path)).unwrap();
        assert_eq!(resolved.effective.preset, Preset::Balanced);

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn resolve_rejects_unknown_field_as_config_error() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_config_typo.toml");
        std::fs::write(&path, "[compression]\nmdoe = \"balanced\"\n").unwrap();
        let err = resolve(&CliOverrides::default(), Some(&path)).unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn resolve_rejects_disabling_secret_redaction_via_disable_list() {
        // Takes the lock because `resolve()` reads the whole process environment: without it this
        // test could observe a half-mutated environment another test is concurrently writing, and
        // the assertion below would depend on which thread won the race.
        let _g = lock();
        let overrides = CliOverrides {
            disable: vec!["secret_redaction".to_string()],
            ..Default::default()
        };
        let err = resolve(&overrides, None).unwrap_err();
        assert!(matches!(err, TokenFoldError::InvalidInput(_)));
    }

    #[test]
    fn retrieval_defaults_when_section_is_absent() {
        let _g = lock();
        let resolved = resolve(&CliOverrides::default(), None).unwrap();
        assert!(!resolved.effective.retrieval_store_originals);
        assert_eq!(resolved.effective.retrieval_namespace, "default");
        assert_eq!(
            resolved.effective.retrieval_ttl_seconds,
            Some(tokenfold_core::retrieval_store::DEFAULT_TTL_SECONDS)
        );
        assert_eq!(resolved.effective.retrieval_max_store_bytes, None);
        assert_eq!(resolved.effective.retrieval_backend, "filesystem");
        assert_eq!(resolved.effective.retrieval_store_path, None);
    }

    #[test]
    fn retrieval_section_parses_from_config_file() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_retrieval_config.toml");
        std::fs::write(
            &path,
            "[retrieval]\nstore_originals = true\nnamespace = \"proj\"\nttl_seconds = 100\nmax_store_bytes = 5000\nbackend = \"memory\"\n",
        )
        .unwrap();

        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(resolved.effective.retrieval_store_originals);
        assert_eq!(resolved.effective.retrieval_namespace, "proj");
        assert_eq!(resolved.effective.retrieval_ttl_seconds, Some(100));
        assert_eq!(resolved.effective.retrieval_max_store_bytes, Some(5000));
        assert_eq!(resolved.effective.retrieval_backend, "memory");

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn retrieval_cli_flags_and_env_win_over_config_in_precedence_order() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_retrieval_precedence.toml");
        std::fs::write(
            &path,
            "[retrieval]\nstore_originals = false\nnamespace = \"from-config\"\n",
        )
        .unwrap();

        // env beats config.
        unsafe {
            std::env::set_var("TOKENFOLD_RETRIEVAL_STORE_ORIGINALS", "true");
            std::env::set_var("TOKENFOLD_RETRIEVAL_NAMESPACE", "from-env");
        }
        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(resolved.effective.retrieval_store_originals);
        assert_eq!(resolved.effective.retrieval_namespace, "from-env");

        // a CLI override beats env.
        let overrides = CliOverrides {
            retrieve_namespace: Some("from-flag".to_string()),
            ..Default::default()
        };
        let resolved = resolve(&overrides, Some(&path)).unwrap();
        assert_eq!(resolved.effective.retrieval_namespace, "from-flag");

        unsafe {
            std::env::remove_var("TOKENFOLD_RETRIEVAL_STORE_ORIGINALS");
            std::env::remove_var("TOKENFOLD_RETRIEVAL_NAMESPACE");
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn retrieval_section_rejects_unknown_field() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_retrieval_typo.toml");
        std::fs::write(&path, "[retrieval]\nnaemspace = \"typo\"\n").unwrap();
        let err = resolve(&CliOverrides::default(), Some(&path)).unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn analytics_defaults_when_section_is_absent() {
        let _g = lock();
        let resolved = resolve(&CliOverrides::default(), None).unwrap();
        assert!(resolved.effective.analytics_enabled);
        assert_eq!(resolved.effective.analytics_retention_days, 90);
        assert!(resolved.effective.analytics_hash_project_paths);
        assert_eq!(
            resolved.effective.analytics_ledger_path,
            tokenfold_core::stats::LedgerStore::default_path()
        );
    }

    #[test]
    fn analytics_section_parses_from_config_file() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_analytics_config.toml");
        std::fs::write(
            &path,
            "[analytics]\nenabled = false\nledger_db = \"/tmp/custom_ledger.db\"\nretention_days = 30\nhash_project_paths = false\n",
        )
        .unwrap();

        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(!resolved.effective.analytics_enabled);
        assert_eq!(
            resolved.effective.analytics_ledger_path,
            PathBuf::from("/tmp/custom_ledger.db")
        );
        assert_eq!(resolved.effective.analytics_retention_days, 30);
        assert!(!resolved.effective.analytics_hash_project_paths);

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn analytics_env_wins_over_config_in_precedence_order() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_analytics_precedence.toml");
        std::fs::write(&path, "[analytics]\nenabled = true\nretention_days = 90\n").unwrap();

        unsafe {
            std::env::set_var("TOKENFOLD_ANALYTICS_ENABLED", "false");
            std::env::set_var("TOKENFOLD_ANALYTICS_RETENTION_DAYS", "10");
        }
        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(!resolved.effective.analytics_enabled);
        assert_eq!(resolved.effective.analytics_retention_days, 10);

        unsafe {
            std::env::remove_var("TOKENFOLD_ANALYTICS_ENABLED");
            std::env::remove_var("TOKENFOLD_ANALYTICS_RETENTION_DAYS");
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn analytics_section_rejects_unknown_field() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_analytics_typo.toml");
        std::fs::write(&path, "[analytics]\nenalbed = true\n").unwrap();
        let err = resolve(&CliOverrides::default(), Some(&path)).unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn filters_defaults_when_section_is_absent() {
        let _g = lock();
        let resolved = resolve(&CliOverrides::default(), None).unwrap();
        assert!(resolved.effective.filters_enabled);
        assert_eq!(
            resolved.effective.filters_project_filters_path,
            PathBuf::from(".tokenfold/filters.toml")
        );
        assert_eq!(
            resolved.effective.filters_user_filters_path,
            tokenfold_core::filters::default_user_filters_path()
        );
        assert_eq!(
            resolved.effective.filters_trust_store_path,
            tokenfold_core::filters::TrustStore::default_path()
        );
        assert!(!resolved.effective.filters_trust_project_filters);
    }

    #[test]
    fn filters_section_parses_from_config_file() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_filters_config.toml");
        std::fs::write(
            &path,
            "[filters]\nenabled = false\nproject_filters = \"custom/filters.toml\"\nuser_filters = \"/tmp/user_filters.toml\"\ntrust_store = \"/tmp/trust.json\"\ntrust_project_filters = true\n",
        )
        .unwrap();

        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(!resolved.effective.filters_enabled);
        assert_eq!(
            resolved.effective.filters_project_filters_path,
            PathBuf::from("custom/filters.toml")
        );
        assert_eq!(
            resolved.effective.filters_user_filters_path,
            PathBuf::from("/tmp/user_filters.toml")
        );
        assert_eq!(
            resolved.effective.filters_trust_store_path,
            PathBuf::from("/tmp/trust.json")
        );
        assert!(resolved.effective.filters_trust_project_filters);

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn filters_env_wins_over_config_in_precedence_order() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_filters_precedence.toml");
        std::fs::write(&path, "[filters]\nenabled = true\n").unwrap();

        unsafe {
            std::env::set_var("TOKENFOLD_FILTERS_ENABLED", "false");
            // Contract-documented literal name, not the `TOKENFOLD_FILTERS_*` namespace.
            std::env::set_var("TOKENFOLD_TRUST_PROJECT_FILTERS", "1");
        }
        let resolved = resolve(&CliOverrides::default(), Some(&path)).unwrap();
        assert!(!resolved.effective.filters_enabled);
        assert!(resolved.effective.filters_trust_project_filters);

        unsafe {
            std::env::remove_var("TOKENFOLD_FILTERS_ENABLED");
            std::env::remove_var("TOKENFOLD_TRUST_PROJECT_FILTERS");
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn filters_section_rejects_unknown_field() {
        let _g = lock();
        let path = std::env::temp_dir().join("tokenfold_cli_test_filters_typo.toml");
        std::fs::write(&path, "[filters]\nenalbed = true\n").unwrap();
        let err = resolve(&CliOverrides::default(), Some(&path)).unwrap_err();
        assert!(matches!(err, TokenFoldError::ConfigError(_)));
        std::fs::remove_file(&path).ok();
    }
}
