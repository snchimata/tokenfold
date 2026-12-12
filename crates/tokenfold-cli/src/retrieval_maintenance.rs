use std::path::PathBuf;

use clap::{Args, Subcommand};
use tokenfold_core::{TokenFoldError, retrieval_store::RetrievalStore};

use crate::{GlobalFlags, config, json_pretty, overrides_for};

#[derive(Subcommand)]
pub(crate) enum Operation {
    /// Keep a stored original retrievable for a named holder.
    Lease {
        #[command(flatten)]
        target: Target,
        /// Seconds for which to retain the original; cannot shorten an existing lease.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        retain_secs: u32,
    },
    /// Give up a named holder's retention lease without deleting the original.
    Release(Target),
}

#[derive(Args)]
pub(crate) struct Target {
    /// Exact SHA-256 hash of the original (not a report or file path).
    hash: String,
    /// Non-secret identifier for this lease holder (1–128 ASCII letters, digits, '.', '_' or '-').
    #[arg(long)]
    holder: String,
    /// Namespace of the original; defaults to the resolved retrieval namespace.
    #[arg(long)]
    retrieval_namespace: Option<String>,
    /// Use this local filesystem store for the operation.
    #[arg(long)]
    retrieval_store: Option<PathBuf>,
}

pub(crate) fn run(global: &GlobalFlags, operation: Operation) -> Result<i32, TokenFoldError> {
    let (target, retain_secs) = match operation {
        Operation::Lease {
            target,
            retain_secs,
        } => (target, Some(retain_secs)),
        Operation::Release(target) => (target, None),
    };
    if target.hash.len() != 64 || !target.hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(TokenFoldError::InvalidInput(
            "lease operations require an exact SHA-256 hash".into(),
        ));
    }
    if target.holder.is_empty()
        || target.holder.len() > 128
        || !target
            .holder
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(TokenFoldError::InvalidInput(
            "invalid lease holder identifier".into(),
        ));
    }

    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    if resolved.project_retrieval_settings {
        return Err(TokenFoldError::ConfigError(
            "retrieval lease operations refuse auto-discovered project retrieval settings; pass a trusted --config".into(),
        ));
    }
    let effective = resolved.effective;
    let namespace = target
        .retrieval_namespace
        .unwrap_or(effective.retrieval_namespace);
    if !effective.retrieval_authorized_namespaces.is_empty()
        && !effective
            .retrieval_authorized_namespaces
            .iter()
            .any(|allowed| allowed == &namespace)
    {
        eprintln!("not authorized to manage a retrieval lease in this namespace");
        return Ok(8);
    }
    if namespace.trim() != namespace
        || namespace.is_empty()
        || namespace.ends_with('.')
        || namespace
            .chars()
            .any(|ch| ch.is_control() || r#"/\:*?"<>|"#.contains(ch))
    {
        return Err(TokenFoldError::InvalidInput(
            "invalid namespace for retrieval lease operation".into(),
        ));
    }
    if effective.retrieval_backend != "filesystem" {
        return Err(TokenFoldError::ConfigError(
            "retrieval lease operations require a persistent filesystem store".into(),
        ));
    }
    let store = RetrievalStore::open(
        &effective.retrieval_backend,
        "sha256",
        target.retrieval_store.or(effective.retrieval_store_path),
    )?;
    if let RetrievalStore::Filesystem { root } = &store
        && !root.is_dir()
    {
        return Err(TokenFoldError::ConfigError(
            "retrieval lease operations require an existing store directory".into(),
        ));
    }
    let hash = target.hash.to_ascii_lowercase();
    let (status, retained, message) = if let Some(seconds) = retain_secs {
        let lease = store.acquire_lease(&hash, &namespace, &target.holder, u64::from(seconds))?;
        ("leased", Some(lease.retain_until_unix), "Lease acquired.")
    } else if store.release_lease(&hash, &namespace, &target.holder)? {
        ("released", None, "Lease released.")
    } else {
        ("not_held", None, "No matching lease was held.")
    };
    if global.json {
        println!(
            "{}",
            json_pretty(&serde_json::json!({"status": status, "retain_until_unix": retained}))?
        );
    } else if let Some(until) = retained {
        println!("{message} Original retained until Unix time {until}.");
    } else {
        println!("{message}");
    }
    Ok(0)
}
