use std::{collections::HashSet, fs::File, io::Read};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use tokenfold_output::{HOLDOUT_RESAMPLES, HOLDOUT_SEED, estimate_holdout_savings};

use crate::{Input, TokenFoldError, json_pretty};

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CONVERSATIONS: usize = 10_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    schema_version: String,
    kind: String,
    experiment_id: String,
    provider: String,
    model: String,
    assignment: String,
    token_basis: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Conversation {
    conversation_key: String,
    arm: Arm,
    complete: bool,
    retries: u64,
    completion_tokens: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Arm {
    Control,
    Treatment,
}

fn invalid(message: &str) -> TokenFoldError {
    TokenFoldError::InvalidInput(message.into())
}

fn parse<T: DeserializeOwned>(line: &str) -> Option<T> {
    if line.len() > 4096 {
        return None;
    }
    // Inspect keys before deserializing, so duplicate assignments cannot become last-wins.
    let value = tokenfold_core::safety::parse_unambiguous_json(line.as_bytes()).ok()?;
    // Both record types are flat objects, not Serde's positional structs or tagged arm maps.
    if value
        .as_object()?
        .values()
        .any(|v| v.is_object() || v.is_array())
    {
        return None;
    }
    serde_json::from_value(value).ok()
}

fn identifier(value: &str, extra: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || extra.contains(&byte))
}

pub(crate) fn from_log(input: Input) -> Result<i32, TokenFoldError> {
    let reader: Box<dyn Read> = match input {
        Input::Stdin => Box::new(std::io::stdin()),
        Input::Path(path) => Box::new(File::open(path)?),
    };
    let mut text = String::new();
    reader
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| invalid("could not read UTF-8 holdout log"))?;
    if text.len() as u64 > MAX_BYTES {
        return Err(invalid("holdout log exceeds the 8 MiB input limit"));
    }
    let mut lines = text.lines();
    let scope: Scope = lines.next().and_then(parse).ok_or_else(|| {
        invalid("expected a versioned output-holdout header; native attempt logs lack arm and conversation completion evidence")
    })?;
    if scope.schema_version != "1.0"
        || scope.kind != "tokenfold.output_holdout"
        || scope.assignment != "randomized_by_conversation"
        || scope.token_basis != "provider_reported_completion"
        || !identifier(&scope.experiment_id, b"._-")
        || !identifier(&scope.provider, b"._-:/")
        || !identifier(&scope.model, b"._-:/")
    {
        return Err(invalid("unsupported output-holdout scope"));
    }
    let mut seen = HashSet::new();
    let (mut control, mut treatment) = (Vec::new(), Vec::new());
    for (index, line) in lines.enumerate() {
        let Some(row): Option<Conversation> = parse(line) else {
            return Err(invalid(&format!(
                "invalid holdout conversation on line {}",
                index + 2
            )));
        };
        if !identifier(&row.conversation_key, b"._-")
            || !row.complete
            || row.retries != 0
            || row.completion_tokens > 9_007_199_254_740_991
            || !seen.insert(row.conversation_key)
        {
            return Err(invalid(&format!(
                "unqualified or duplicate holdout conversation on line {}",
                index + 2
            )));
        }
        if seen.len() > MAX_CONVERSATIONS {
            return Err(invalid("holdout log exceeds the 10,000 conversation limit"));
        }
        match row.arm {
            Arm::Control => control.push(row.completion_tokens),
            Arm::Treatment => treatment.push(row.completion_tokens),
        }
    }
    let (status, reason, savings, interval) = match estimate_holdout_savings(&control, &treatment) {
        Ok(result) => (
            "measured",
            None,
            Some(result.savings_pct),
            Some(result.confidence_interval_pct),
        ),
        Err(reason) => ("insufficient_data", Some(reason), None, None),
    };
    println!(
        "{}",
        json_pretty(&json!({
            "schema_version": "1.0", "status": status, "reason": reason,
            "input_sha256": tokenfold_core::retrieval_store::hex_sha256(text.as_bytes()),
            "provenance": "externally_attested",
            "token_basis": "provider_reported_completion",
            "control_conversations": control.len(), "treatment_conversations": treatment.len(),
            "savings_pct": savings, "confidence_interval_pct": interval, "confidence_level": 0.95,
            "interval_method": "conversation_percentile_bootstrap",
            "bootstrap_resamples": HOLDOUT_RESAMPLES, "bootstrap_seed": HOLDOUT_SEED,
        }))?
    );
    Ok(0)
}
