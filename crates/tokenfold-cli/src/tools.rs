use clap::Subcommand;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub(super) enum Action {
    /// Report whether optional code tools are available on PATH.
    Doctor,
}

pub(super) fn find_on_path(name: &str, accepts: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_owned())
            .split(';')
            .map(str::trim)
            .filter(|ext| !ext.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for extension in &extensions {
            let candidate = dir.join(format!("{name}{extension}"));
            if accepts(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub(super) fn executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(super) fn doctor(json: bool) {
    let entries = [
        ("ast-grep", "ast-grep"),
        ("difftastic", "difft"),
        ("scc", "scc"),
    ];
    let found =
        entries.map(|(name, command)| (name, command, find_on_path(command, executable).is_some()));
    if json {
        let report = found
            .into_iter()
            .map(|(name, _, available)| (name, available))
            .collect::<BTreeMap<_, _>>();
        println!("{}", serde_json::json!(report));
    } else {
        for (name, command, available) in found {
            let status = if available { "found" } else { "missing" };
            if name == command {
                println!("{name}: {status}");
            } else {
                println!("{name} ({command}): {status}");
            }
        }
    }
}
