//! Explicit turn trimming is independent of ordinary per-unit pruning.
use super::*;
use tokenfold_core::pipeline::{format_label, mode_label, task_scope_label};
use tokenfold_core::report::TransformReport;
use tokenfold_core::retrieval_store::RetrievalStrategy;

const ID: &str = "trim_turns";
const VERSION: &str = "1.0.0";

pub(super) fn requested(
    config: &ProxyConfig,
    headers: &[Header],
) -> Result<Option<usize>, &'static str> {
    let Some(raw) = single_policy_header(headers, "X-TokenFold-Keep-Last-Turns")
        .map_err(|_| "duplicate trim count")?
    else {
        return Ok(None);
    };
    if !config.allow_trim {
        return Err("turn trimming is disabled");
    }
    if !single_policy_header(headers, "X-TokenFold-Store-Originals")
        .map_err(|_| "duplicate storage consent")?
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    {
        return Err("turn trimming requires explicit storage consent");
    }
    single_policy_header(headers, "X-TokenFold-Retrieve-Store")
        .map_err(|_| "duplicate retrieval namespace")?;
    raw.parse::<usize>()
        .ok()
        .filter(|&n| {
            n > 0
                && n >= config.tool_policy.protect_recent_turns
                && raw.bytes().all(|b| b.is_ascii_digit())
        })
        .map(Some)
        .ok_or("invalid or protected trim count")
}

pub(super) fn prepare(
    config: &ProxyConfig,
    format: AdapterFormat,
    body: &[u8],
    policy: &CompressionPolicy,
    keep: usize,
    count_only: bool,
    expired: &dyn Fn() -> bool,
) -> Result<(Vec<u8>, CompressionReport, usize), &'static str> {
    let ttl = policy.retrieval_ttl_seconds.unwrap_or(DEFAULT_TTL_SECONDS);
    let namespace = policy.retrieval_namespace.as_str();
    let trimmed =
        tokenfold_adapters::observation::trim_turns(format, body, keep, namespace, ttl, expired)
            .ok_or_else(|| {
                if expired() {
                    "deadline"
                } else {
                    "trim_unavailable"
                }
            })?;
    if max_restore_bytes_from_env().is_some_and(|limit| trimmed.original.len() > limit) {
        return Err("trim_unavailable");
    }
    let before = ByteHeuristicEstimator.count_bytes(body);
    let after = ByteHeuristicEstimator.count_bytes(&trimmed.bytes);
    if after >= before {
        return Err("trim_unavailable");
    }
    let input_format = match format {
        AdapterFormat::OpenAiChat | AdapterFormat::OpenAiResponses => InputFormat::OpenAiJson,
        AdapterFormat::AnthropicMessages => InputFormat::AnthropicJson,
        _ => return Err("trim_unavailable"),
    };
    let mut report = CompressionReport::new(
        before,
        after,
        ByteHeuristicEstimator.info(),
        Status::Compressed,
        mode_label(policy.preset).into(),
        format_label(input_format).into(),
        task_scope_label(policy.task_scope).into(),
        Vec::new(),
        Vec::new(),
    );
    report.schema_version = FIDELITY_SCHEMA_VERSION.into();
    report.fidelity = Some(Fidelity::Reversible);
    report.transforms.push(TransformReport {
        id: ID.into(),
        version: VERSION.into(),
        tokens_before: before,
        tokens_after: after,
        saved_tokens: report.saved_tokens,
        savings_ratio: report.savings_ratio,
        elapsed_micros: None,
        status: TransformStatus::Applied,
        skipped_reason: None,
        warnings: Vec::new(),
    });
    let store = &config.retrieval_store;
    let original = trimmed.original.as_slice();
    let cap = policy.retrieval_max_store_bytes();
    if count_only {
        // Counting cannot extend a lease, create an original or expose an unresolved marker.
        if store.confirms_published_batch_until(
            namespace,
            [(hex_sha256(original).as_str(), original)],
            cap,
            expired,
        ) != Some(true)
        {
            return Err("count_originals_unavailable");
        }
    } else {
        store
            .store_batch_with_strategy_until(
                &[(original, namespace, Some(ttl))],
                cap,
                Some(&RetrievalStrategy::new(ID, VERSION)),
                expired,
            )
            .map_err(|_| "store_unavailable")?
            .ok_or("deadline")?;
        report.retrieval = Some(RetrievalReport {
            store_namespace: namespace.into(),
            hash_algorithm: "sha256".into(),
            marker_count: 1,
            ttl_seconds: Some(ttl),
            persisted_original_bytes: original.len(),
            skipped_original_bytes: 0,
        });
    }
    Ok((trimmed.bytes, report, trimmed.dropped_turns))
}
