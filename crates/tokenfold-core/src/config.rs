//! Config discovery and settings shared by the CLI and host services.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, de::DeserializeOwned};

mod protection;
pub use protection::ProtectionRule;

pub const CODEX_CHATGPT: &str = "codex-chatgpt";
pub const UPSTREAM_PROVIDER_LABELS: [&str; 6] = [
    "ollama",
    "vllm",
    "llama.cpp",
    "openai-compatible",
    "gemini",
    CODEX_CHATGPT,
];

#[cfg(feature = "proxy-config")]
pub mod proxy;

use crate::{
    TokenFoldError,
    budget::{RolePolicy, SizeThresholds, ToolPruningLimits},
    stats::LedgerStore,
};

pub const DEFAULT_RETRIEVAL_GC_INTERVAL_SECS: u64 = 3600;

#[derive(Debug, Default)]
pub struct RetrievalRetention {
    pub ttl_seconds: Option<u64>,
    pub max_store_bytes: Option<u64>,
    pub gc_interval_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnalyticsSection {
    enabled: Option<bool>,
    ledger_db: Option<PathBuf>,
    retention_days: Option<u64>,
    hash_project_paths: Option<bool>,
}

pub struct AnalyticsSettings {
    pub enabled: bool,
    pub ledger_path: PathBuf,
    pub retention_days: u64,
    pub hash_project_paths: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct PolicySection {
    pub deadline_ms: Option<u64>,
    keep_ratio: Option<f64>,
    savings_profile: Option<String>,
    #[serde(default)]
    savings_profiles: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub reserve_output_tokens: usize,
    #[serde(flatten)]
    pub thresholds: SizeThresholds,
    #[serde(flatten)]
    pub role_policy: RolePolicy,
    #[serde(default)]
    exclude_tools: BTreeSet<String>,
    // Defer decoding until we know the configuration came from a trusted host.
    protection_pack: Option<toml::Value>,
    pub protect_reads: Option<bool>,
    pub read_lifecycle: Option<bool>,
    #[serde(default)]
    protect_recent_turns: usize,
    #[serde(default)]
    tools: BTreeMap<String, ToolSettings>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ToolSettings {
    skip: bool,
    max_items: Option<usize>,
    keep_ratio: Option<f64>,
}

#[derive(Debug, Default, Clone)]
pub struct ToolPolicySettings {
    pub excluded_tools: BTreeSet<String>,
    pub protection_rules: BTreeSet<ProtectionRule>,
    pub protect_reads: Option<bool>,
    pub read_lifecycle: Option<bool>,
    pub protect_recent_turns: usize,
    pub pruning: BTreeMap<String, ToolPruningLimits>,
}

#[derive(Debug, Clone)]
pub struct SavingsDefaults {
    pub name: String,
    pub target_tokens: Option<usize>,
    pub keep_ratio: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavingsCandidate {
    quality_score: f64,
    cost: f64,
    approved_by: String,
    target_tokens: Option<usize>,
    keep_ratio: Option<f64>,
}

impl PolicySection {
    /// Project discovery may change local defaults, but it cannot shadow trusted protections.
    pub fn trusted_tool_policy(
        &self,
        from_project: bool,
    ) -> Result<ToolPolicySettings, TokenFoldError> {
        if from_project {
            Self::load_host(None)?.tool_policy()
        } else {
            self.tool_policy()
        }
    }

    /// A per-tool skip can add a protection, never cancel one.
    pub fn tool_policy(&self) -> Result<ToolPolicySettings, TokenFoldError> {
        let mut excluded = self.exclude_tools.clone();
        let mut pruning = BTreeMap::new();
        for (name, rule) in &self.tools {
            if rule.skip {
                excluded.insert(name.clone());
            }
            let limits = ToolPruningLimits {
                max_items: rule.max_items,
                keep_ratio: rule.keep_ratio,
            };
            limits.validate()?;
            if limits != ToolPruningLimits::default() {
                pruning.insert(name.clone(), limits);
            }
        }
        Ok(ToolPolicySettings {
            excluded_tools: excluded,
            protection_rules: self
                .protection_pack
                .as_ref()
                .map(protection::load)
                .transpose()?
                .unwrap_or_default(),
            protect_reads: self.protect_reads,
            read_lifecycle: self.read_lifecycle,
            protect_recent_turns: self.protect_recent_turns,
            pruning,
        })
    }

    /// Trusted policy values override profile defaults, but never authorize pruning.
    pub fn default_keep_ratio(
        &self,
        profile: Option<&SavingsDefaults>,
    ) -> Result<Option<f64>, TokenFoldError> {
        if self
            .keep_ratio
            .is_some_and(|ratio| !(0.0 < ratio && ratio <= 1.0))
        {
            return Err(TokenFoldError::ConfigError(
                "[policy].keep_ratio must be greater than 0 and at most 1".into(),
            ));
        }
        Ok(self
            .keep_ratio
            .or_else(|| profile.and_then(|p| p.keep_ratio)))
    }

    /// Only a trusted config may opt in; unselected candidates never affect compression.
    pub fn savings_defaults(&self) -> Result<Option<SavingsDefaults>, TokenFoldError> {
        use crate::profiles::{Profile, QualityFloor, Rejection, approve};

        let Some(name) = &self.savings_profile else {
            return Ok(None);
        };
        let invalid = |message: &str| {
            TokenFoldError::ConfigError(format!("invalid [policy] savings profile: {message}"))
        };
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || ["conservative", "balanced", "aggressive"]
                .iter()
                .any(|preset| name.eq_ignore_ascii_case(preset))
        {
            return Err(invalid(
                "use a distinct name of 1–64 letters, digits, underscores or hyphens",
            ));
        }
        let candidate: SavingsCandidate = self
            .savings_profiles
            .get(name)
            .ok_or_else(|| invalid("selected profile is not defined"))?
            .clone()
            .try_into()
            .map_err(|_| invalid("malformed profile definition"))?;
        let SavingsCandidate {
            quality_score,
            cost,
            approved_by,
            target_tokens,
            keep_ratio,
        } = candidate;
        if !(0.0..=1.0).contains(&quality_score) || !cost.is_finite() || cost < 0.0 {
            return Err(invalid(
                "quality_score must be in [0, 1] and cost must be finite and non-negative",
            ));
        }
        if target_tokens == Some(0)
            || keep_ratio.is_some_and(|ratio| !(0.0 < ratio && ratio <= 1.0))
            || (target_tokens.is_none() && keep_ratio.is_none())
        {
            return Err(invalid(
                "set a positive target_tokens or a keep_ratio in (0, 1]",
            ));
        }
        let mut proposed = Profile::new(name).measured(quality_score, cost);
        if let Some(target) = target_tokens {
            proposed = proposed.knob("target_tokens", target.to_string());
        }
        if let Some(ratio) = keep_ratio {
            proposed = proposed.knob("lossy_ratio", ratio.to_string());
        }
        approve(&proposed, QualityFloor::default(), &approved_by).map_err(|reason| {
            invalid(match reason {
                Rejection::BelowQualityFloor { .. } => "quality_score is below the required floor",
                Rejection::Unmeasured => "approval identity is required",
                _ => "malformed profile definition",
            })
        })?;
        Ok(Some(SavingsDefaults {
            name: name.clone(),
            target_tokens,
            keep_ratio,
        }))
    }

    pub fn deadline_ms(&self) -> Result<Option<u64>, TokenFoldError> {
        if let Some(raw) = env_string("TOKENFOLD_POLICY_DEADLINE_MS") {
            return raw.trim().parse().map(Some).map_err(|_| {
                TokenFoldError::ConfigError(
                    "invalid integer for TOKENFOLD_POLICY_DEADLINE_MS".into(),
                )
            });
        }
        Ok(self.deadline_ms)
    }

    /// Services do not let discovered project files set request deadlines.
    pub fn host_deadline_ms(explicit: Option<&Path>) -> Result<Option<u64>, TokenFoldError> {
        Self::load_host(explicit)?.deadline_ms()
    }

    /// Services read policy only from explicit, environment or user-global config.
    pub fn load_host(explicit: Option<&Path>) -> Result<Self, TokenFoldError> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Config {
            policy: PolicySection,
        }
        let (config, _, _) = load::<Config>(explicit, false)?;
        Ok(config.policy)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CompressorControls {
    pub compressors: Option<Vec<String>>,
    pub disabled: Vec<String>,
}

impl CompressorControls {
    /// Resolve the trusted service configuration without project discovery.
    pub fn load_host(explicit: Option<&Path>) -> Result<Self, TokenFoldError> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Config {
            compression: CompressorControls,
        }
        let (config, _, _) = load::<Config>(explicit, false)?;
        Ok(config.compression)
    }

    pub fn validate_flags(allow: &[String], disable: &[String]) -> Result<(), TokenFoldError> {
        for (list, disabled) in [(allow, false), (disable, true)] {
            for id in list {
                crate::modes::validate_compressor_id(id, disabled)
                    .map_err(TokenFoldError::InvalidInput)?;
            }
        }
        Ok(())
    }

    /// The flag allowlist narrows config; explicit disables always win. The
    /// environment disable list retains its legacy precedence over the file.
    pub fn resolve(
        self,
        allow: &[String],
        disable: &[String],
    ) -> Result<Vec<String>, TokenFoldError> {
        self.resolve_allowlist((!allow.is_empty()).then_some(allow), disable)
    }

    /// An explicitly empty allowlist disables every optional compressor.
    pub fn resolve_allowlist(
        self,
        allow: Option<&[String]>,
        disable: &[String],
    ) -> Result<Vec<String>, TokenFoldError> {
        Self::validate_flags(allow.unwrap_or_default(), disable)?;
        for id in &self.disabled {
            crate::modes::validate_compressor_id(id, true).map_err(TokenFoldError::ConfigError)?;
        }
        let mut builder = crate::CompressionPolicy::builder();
        if let Some(ids) = self.compressors {
            builder = builder.restrict_compressors(&ids)?;
        }
        if let Some(allow) = allow {
            builder = builder.restrict_compressors(allow)?;
        }
        let configured = env_csv("TOKENFOLD_COMPRESSION_DISABLED").unwrap_or(self.disabled);
        for id in configured.into_iter().chain(disable.iter().cloned()) {
            builder = builder.disable(id);
        }
        Ok(builder.build()?.disabled)
    }
}

impl AnalyticsSection {
    pub fn resolve(self) -> Result<AnalyticsSettings, TokenFoldError> {
        const ENABLED: &str = "TOKENFOLD_ANALYTICS_ENABLED";
        const RETENTION: &str = "TOKENFOLD_ANALYTICS_RETENTION_DAYS";
        const HASH_PATHS: &str = "TOKENFOLD_ANALYTICS_HASH_PROJECT_PATHS";
        let retention_days = match env_string(RETENTION) {
            Some(value) => value.trim().parse().map_err(|_| {
                TokenFoldError::ConfigError(format!("invalid integer for {RETENTION}: {value:?}"))
            })?,
            None => self.retention_days.unwrap_or(90),
        };
        Ok(AnalyticsSettings {
            enabled: env_bool(ENABLED)
                .transpose()?
                .or(self.enabled)
                .unwrap_or(true),
            ledger_path: std::env::var_os("TOKENFOLD_ANALYTICS_LEDGER_DB")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or(self.ledger_db)
                .unwrap_or_else(LedgerStore::default_path),
            retention_days,
            hash_project_paths: env_bool(HASH_PATHS)
                .transpose()?
                .or(self.hash_project_paths)
                .unwrap_or(true),
        })
    }
}

impl AnalyticsSettings {
    /// Services only trust an explicit config, TOKENFOLD_CONFIG, or user-global config.
    /// Worktree-local config is not allowed to choose where a service writes its ledger.
    pub fn load_host(explicit: Option<&Path>) -> Result<Self, TokenFoldError> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Config {
            analytics: AnalyticsSection,
        }

        let (mut config, path, _) = load::<Config>(explicit, false)?;
        if let Some(dir) = path.as_deref().and_then(Path::parent)
            && let Some(ledger) = &mut config.analytics.ledger_db
            && ledger.is_relative()
        {
            *ledger = dir.join(&*ledger);
        }
        config.analytics.resolve()
    }

    pub fn store(&self) -> Option<LedgerStore> {
        self.enabled.then(|| LedgerStore::new(&self.ledger_path))
    }

    /// Runs service retention off the response path. Drop the token to stop maintenance.
    pub fn start_maintenance(&self) -> Option<std::sync::mpsc::Sender<()>> {
        use std::sync::mpsc;
        use std::time::Duration;

        let store = self.store()?;
        let days = self.retention_days;
        let (keep_running, stop) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let _ = store.gc_if_due(days);
                if !matches!(
                    stop.recv_timeout(Duration::from_secs(3600)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
        });
        Some(keep_running)
    }
}

/// Local CLI invocations retain their worktree-local config discovery.
pub fn load_local_config<T: Default + DeserializeOwned>(
    explicit: Option<&Path>,
) -> Result<(T, Option<PathBuf>), TokenFoldError> {
    let (config, path, _) = load(explicit, true)?;
    Ok((config, path))
}

/// Services trust only explicit, environment-selected or user-global configuration.
pub fn load_host_config<T: Default + DeserializeOwned>(
    explicit: Option<&Path>,
) -> Result<T, TokenFoldError> {
    let (config, _, _) = load(explicit, false)?;
    Ok(config)
}

/// The boolean is true only for a config auto-discovered in the working directory.
pub fn load_local_config_with_project_source<T: Default + DeserializeOwned>(
    explicit: Option<&Path>,
) -> Result<(T, Option<PathBuf>, bool), TokenFoldError> {
    load(explicit, true)
}

fn load<T: Default + DeserializeOwned>(
    explicit: Option<&Path>,
    project: bool,
) -> Result<(T, Option<PathBuf>, bool), TokenFoldError> {
    let Some((path, from_project)) = explicit
        .map(|path| (path.to_path_buf(), false))
        .or_else(|| discover_config(project))
    else {
        return Ok((T::default(), None, false));
    };
    let text = std::fs::read_to_string(&path).map_err(|e| {
        TokenFoldError::ConfigError(format!("failed to read {}: {e}", path.display()))
    })?;
    let config = toml::from_str(&text).map_err(|e| {
        TokenFoldError::ConfigError(format!("invalid config at {}: {e}", path.display()))
    })?;
    Ok((config, Some(path), from_project))
}

fn discover_config(project: bool) -> Option<(PathBuf, bool)> {
    if let Some(path) = std::env::var_os("TOKENFOLD_CONFIG") {
        return Some((path.into(), false));
    }
    if project
        && let Some(path) = ["tokenfold.toml", ".tokenfoldrc"]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.exists())
    {
        return Some((path, true));
    }
    if let Some(path) = crate::paths::config_dir()
        .map(|dir| dir.join("config.toml"))
        .filter(|path| path.exists())
    {
        return Some((path, false));
    }
    crate::paths::legacy_config_file()
        .filter(|path| path.exists())
        .map(|path| (path, false))
}

pub fn env_string(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

pub fn env_csv(name: &str) -> Option<Vec<String>> {
    env_string(name).map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

pub fn env_bool(name: &str) -> Option<Result<bool, TokenFoldError>> {
    env_string(name).map(|raw| parse_bool(name, &raw))
}

pub fn parse_bool(name: &str, raw: &str) -> Result<bool, TokenFoldError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(TokenFoldError::ConfigError(format!(
            "invalid boolean for {name}: {raw:?}"
        ))),
    }
}
