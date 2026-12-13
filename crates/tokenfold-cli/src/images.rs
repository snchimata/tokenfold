use super::{GlobalFlags, RetrievalStore, RetrievalStrategy, TokenFoldError, config};
use std::io::{Read, Write};
use tokenfold_core::retrieval_store::{DEFAULT_TTL_SECONDS, hex_sha256};
use tokenfold_core::safety::{json_matches_minified_checked, parse_unambiguous_json};
use tokenfold_core::transforms::redaction::contains_secret;

#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(long, value_parser = ["openai", "anthropic", "gemini"])]
    provider: String,
    /// Permit storing the entire original request in the local retrieval store.
    #[arg(long, required = true)]
    store_originals: bool,
    /// Maximum resized edge in pixels (Anthropic and Gemini only).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=4096))]
    max_edge: Option<u32>,
}

fn refuse(reason: &str) -> TokenFoldError {
    TokenFoldError::SafetyViolation(reason.into())
}

pub(super) fn run(args: Args, global: &GlobalFlags) -> Result<i32, TokenFoldError> {
    if !global.experimental || !args.store_originals {
        return Err(refuse(
            "prepare-images requires --experimental and --store-originals",
        ));
    }
    if args.provider == "openai" && args.max_edge.is_some() {
        return Err(refuse("OpenAI uses detail=low, not --max-edge"));
    }
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut raw = Vec::new();
    std::io::stdin()
        .lock()
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut raw)?;
    if raw.len() > LIMIT
        || raw
            .iter()
            .filter(|&&b| matches!(b, b'[' | b'{' | b','))
            .count()
            > 65536
    {
        return Err(refuse("image request exceeds size or complexity limits"));
    }
    let mut request =
        parse_unambiguous_json(&raw).map_err(|_| refuse("expected unambiguous provider JSON"))?;
    // Don't let a numeric round trip or normalized escapes change unrelated fields.
    if !json_matches_minified_checked(&raw, super::json_compact(&request)?.as_bytes(), || false)
        || contains_secret(&raw)
    {
        return Err(refuse("unsafe or non-round-tripping image request"));
    }
    let changed =
        super::image_policy::prepare(&mut request, &args.provider, args.max_edge.unwrap_or(1024))
            .map_err(refuse)?;
    let prepared = super::json_compact(&request)?;
    if contains_secret(prepared.as_bytes()) {
        return Err(refuse("unsafe prepared image request"));
    }
    let mut receipt = serde_json::json!({
        "provider": args.provider,
        "changed_images":changed,
        "lossy":changed != 0,
        "original_sha256":hex_sha256(&raw),
        "prepared_sha256":hex_sha256(prepared.as_bytes()),
        "namespace":null, "ttl_seconds":null,
    });
    if changed != 0 {
        let cfg = config::resolve_trusted(global.config.as_deref())?;
        let namespace = &cfg.retrieval_namespace;
        let ttl = global
            .retrieval_ttl_secs
            .or(cfg.retrieval_ttl_seconds)
            .unwrap_or(DEFAULT_TTL_SECONDS);
        if cfg.retrieval_backend != "filesystem"
            || ttl < tokenfold_core::budget::MIN_LOSSY_TTL_SECONDS
            || (!cfg.retrieval_authorized_namespaces.is_empty()
                && !cfg.retrieval_authorized_namespaces.contains(namespace))
            || cfg
                .retrieval_max_restore_bytes
                .is_some_and(|limit| raw.len() > limit)
            || contains_secret(namespace.as_bytes())
        {
            return Err(refuse(
                "image request requires authorized, restorable filesystem storage",
            ));
        }
        receipt["namespace"] = namespace.as_str().into();
        receipt["ttl_seconds"] = ttl.into();
        let store = RetrievalStore::open("filesystem", "sha256", cfg.retrieval_store_path)?;
        store
            .store_batch_with_strategy_until(
                &[(&raw, namespace, Some(ttl))],
                cfg.retrieval_max_store_bytes,
                Some(&RetrievalStrategy::new("image_policy", "1.0.0")),
                || false,
            )?
            .ok_or_else(|| refuse("original request was not stored"))?;
    }
    let receipt = super::json_compact(&receipt)?;
    writeln!(
        std::io::stdout().lock(),
        "{{\"request\":{prepared},\"receipt\":{receipt}}}"
    )?;
    Ok(0)
}
