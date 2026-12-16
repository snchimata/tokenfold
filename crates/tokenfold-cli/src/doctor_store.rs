//! Compare trusted settings, not the filesystem or a running proxy. HTTP MCP shares its proxy store.
use std::path::{Path, PathBuf};

use tokenfold_core::config::proxy::resolve_proxy_args;
use tokenfold_core::retrieval_store::default_store_path;

pub(super) fn check(config: Option<&Path>) -> (&'static str, &'static str) {
    let mut argv = vec!["tokenfold-proxy".into()];
    if let Some(file) = config {
        argv.extend(["--config".into(), file.as_os_str().to_owned()]);
    }
    let Ok(resolved) = resolve_proxy_args(argv) else {
        return ("unknown", "invalid_proxy_settings");
    };
    let proxy = resolved.args;
    // The stdio server reads these variables directly, not [retrieval] or [proxy].
    let backend =
        std::env::var("TOKENFOLD_RETRIEVAL_BACKEND").unwrap_or_else(|_| "filesystem".into());
    let path = std::env::var_os("TOKENFOLD_RETRIEVAL_STORE_PATH").map(PathBuf::from);
    let default = default_store_path();
    compare(
        proxy.stateless,
        proxy.retrieval_backend.as_deref().unwrap_or("filesystem"),
        proxy.retrieval_store_path.as_deref().unwrap_or(&default),
        &backend,
        path.as_deref().unwrap_or(&default),
    )
}

fn compare(
    stateless: bool,
    proxy_backend: &str,
    proxy_root: &Path,
    stdio_backend: &str,
    stdio_root: &Path,
) -> (&'static str, &'static str) {
    if stateless {
        return ("mismatch", "stateless");
    }
    match (proxy_backend, stdio_backend) {
        ("memory", _) | (_, "memory") => ("mismatch", "memory"),
        ("filesystem", "filesystem") => {
            if !proxy_root.is_absolute() || !stdio_root.is_absolute() {
                ("unknown", "relative_path")
            } else if proxy_root == stdio_root {
                ("matched", "same_path")
            } else {
                ("mismatch", "different_paths")
            }
        }
        _ => ("unknown", "invalid_backend"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_store_compares_only_absolute_filesystem_settings() {
        let root = std::env::temp_dir().join("private-store-canary");
        let check = |other: &Path| compare(false, "filesystem", &root, "filesystem", other);
        assert_eq!(check(&root), ("matched", "same_path"));
        assert_eq!(check(&root.join("other")), ("mismatch", "different_paths"));
        assert_eq!(check(Path::new("store")), ("unknown", "relative_path"));
        assert_eq!(
            compare(true, "filesystem", &root, "filesystem", &root),
            ("mismatch", "stateless")
        );
        for (proxy, stdio) in [
            ("memory", "memory"),
            ("memory", "filesystem"),
            ("filesystem", "memory"),
        ] {
            assert_eq!(
                compare(false, proxy, &root, stdio, &root),
                ("mismatch", "memory")
            );
        }
        assert_eq!(
            compare(false, "sqlite", &root, "filesystem", &root),
            ("unknown", "invalid_backend")
        );
    }
}
