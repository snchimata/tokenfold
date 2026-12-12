//! Shared root resolution for Tokenfold configuration and local state.

use std::path::PathBuf;

fn absolute_env(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn home_dir() -> Option<PathBuf> {
    absolute_env("HOME").or_else(|| absolute_env("USERPROFILE"))
}

/// The trusted user config root, without assuming the working directory is trusted.
pub fn config_dir() -> Option<PathBuf> {
    absolute_env("TOKENFOLD_CONFIG_DIR").or_else(|| {
        absolute_env("XDG_CONFIG_HOME")
            .or_else(|| home_dir().map(|home| home.join(".config")))
            .map(|base| base.join("tokenfold"))
    })
}

/// Keep the legacy home file discoverable unless the operator selected a separate config root.
pub(crate) fn legacy_config_file() -> Option<PathBuf> {
    if absolute_env("TOKENFOLD_CONFIG_DIR").is_some() {
        return None;
    }
    home_dir().map(|home| home.join(".tokenfoldrc"))
}

/// The shared state root. Its legacy no-home fallback is relative; services that need an
/// absolute implicit location must reject that fallback.
pub fn data_dir() -> PathBuf {
    absolute_env("TOKENFOLD_DATA_DIR").unwrap_or_else(|| {
        absolute_env("XDG_DATA_HOME")
            .unwrap_or_else(|| {
                home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".local")
                    .join("share")
            })
            .join("tokenfold")
    })
}

/// The sole proxy run-file directory. Never publish service state in a worktree fallback.
pub fn proxy_run_dir() -> Option<PathBuf> {
    let data = data_dir();
    data.is_absolute().then(|| data.join("run"))
}
