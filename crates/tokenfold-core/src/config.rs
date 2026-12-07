//! Config discovery and settings shared by the CLI and host services.

use std::path::{Path, PathBuf};

use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    TokenFoldError,
    budget::{RolePolicy, SizeThresholds},
    stats::LedgerStore,
};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RetrievalRetention {
    pub backend: Option<String>,
    pub store_path: Option<PathBuf>,
    pub ttl_seconds: Option<u64>,
    pub max_store_bytes: Option<u64>,
    pub gc_interval_secs: Option<u64>,
}

impl RetrievalRetention {
    /// Service options are host-owned: flags, environment, then trusted TOML.
    pub fn load_host(
        explicit: Option<&Path>,
        ttl_seconds: Option<u64>,
        gc_interval_secs: Option<u64>,
    ) -> Result<Self, TokenFoldError> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Config {
            retrieval: RetrievalRetention,
        }
        let (config, _, _) = load::<Config>(explicit, false)?;
        let resolve = |flag, env: &str, config| {
            if let Some(flag) = flag {
                return Ok(Some(flag));
            }
            env_string(env)
                .map(|value| {
                    value.trim().parse::<u64>().map_err(|_| {
                        TokenFoldError::ConfigError(format!(
                            "invalid non-negative integer for {env}"
                        ))
                    })
                })
                .transpose()
                .map(|value| value.or(config))
        };
        Ok(Self {
            backend: env_string("TOKENFOLD_RETRIEVAL_BACKEND").or(config.retrieval.backend),
            store_path: std::env::var_os("TOKENFOLD_RETRIEVAL_STORE_PATH")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .or(config.retrieval.store_path),
            ttl_seconds: resolve(
                ttl_seconds,
                "TOKENFOLD_RETRIEVAL_TTL_SECONDS",
                config.retrieval.ttl_seconds,
            )?,
            max_store_bytes: resolve(
                None,
                "TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES",
                config.retrieval.max_store_bytes,
            )?,
            gc_interval_secs: resolve(
                gc_interval_secs,
                "TOKENFOLD_RETRIEVAL_GC_INTERVAL_SECS",
                config.retrieval.gc_interval_secs,
            )?,
        })
    }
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
    #[serde(default)]
    pub reserve_output_tokens: usize,
    #[serde(flatten)]
    pub thresholds: SizeThresholds,
    #[serde(flatten)]
    pub role_policy: RolePolicy,
}

impl PolicySection {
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
        Self::validate_flags(allow, disable)?;
        for id in &self.disabled {
            crate::modes::validate_compressor_id(id, true).map_err(TokenFoldError::ConfigError)?;
        }
        let mut builder = crate::CompressionPolicy::builder();
        if let Some(ids) = self.compressors {
            builder = builder.restrict_compressors(&ids)?;
        }
        if !allow.is_empty() {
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
    // Implicit global config must not resolve through the current worktree.
    let absolute = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let home = absolute("HOME").or_else(|| absolute("USERPROFILE"));
    let xdg =
        absolute("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|path| path.join(".config")));
    if let Some(path) = xdg
        .map(|dir| dir.join("tokenfold/config.toml"))
        .filter(|path| path.exists())
    {
        return Some((path, false));
    }
    home.map(|path| path.join(".tokenfoldrc"))
        .filter(|path| path.exists())
        .map(|path| (path, false))
}

/// Model overrides are never discovered in the worktree.
pub(crate) fn model_config_dir() -> Option<PathBuf> {
    let absolute = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    std::env::var_os("TOKENFOLD_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            absolute("XDG_CONFIG_HOME")
                .or_else(|| {
                    absolute("HOME")
                        .or_else(|| absolute("USERPROFILE"))
                        .map(|home| home.join(".config"))
                })
                .map(|base| base.join("tokenfold"))
        })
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
