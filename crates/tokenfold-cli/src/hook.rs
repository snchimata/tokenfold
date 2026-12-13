use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokenfold_core::safety::parse_unambiguous_json_checked;
use tokenfold_core::token_estimator::ByteHeuristicEstimator;
use tokenfold_core::transforms::redaction::contains_secret;
use tokenfold_core::{
    CompressionInput, CompressionPolicy, DecodeFormat, Fidelity, InputFormat, Preset, TransformId,
    compress_with_estimator, decode,
};

const MAX_WIRE_BYTES: u64 = 256 * 1024;
const BUDGET: Duration = Duration::from_millis(250);

pub(super) fn claude_posttool() -> i32 {
    let start = Instant::now();
    let mut input = Vec::new();
    if io::stdin()
        .lock()
        .take(MAX_WIRE_BYTES + 1)
        .read_to_end(&mut input)
        .is_ok()
        && input.len() as u64 <= MAX_WIRE_BYTES
        && let Some(output) = folded_output(&input, start)
    {
        let _ = io::stdout().lock().write_all(&output);
    }
    // Exit zero with no output means leave the host's original result alone.
    0
}

fn folded_output(input: &[u8], start: Instant) -> Option<Vec<u8>> {
    let expired = || start.elapsed() >= BUDGET;
    let mut event = parse_unambiguous_json_checked(input, expired).ok()??;
    if event["hook_event_name"] != "PostToolUse"
        || event["tool_name"] != "Bash"
        || !event["tool_use_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    {
        return None;
    }
    let result = event.get_mut("tool_response")?.as_object_mut()?;
    // Claude Code 2.1.178 adds this flag to plain Bash results.
    let expected_fields = match result.get("noOutputExpected") {
        None => 4,
        Some(Value::Bool(false)) => 5,
        _ => return None,
    };
    if result.len() != expected_fields
        || result.get("isImage")?.as_bool()?
        || result.get("interrupted")?.as_bool()?
        || contains_secret(result.get("stderr")?.as_str()?.as_bytes())
    {
        return None;
    }
    let original = result.get("stdout")?.as_str()?;
    let remaining_ms = BUDGET.saturating_sub(start.elapsed()).as_millis() as u64;
    if remaining_ms == 0 {
        return None;
    }
    let policy = CompressionPolicy::builder()
        .preset(Preset::Conservative)
        .fidelity(Fidelity::Lossless)
        .enable(TransformId::LineRuns.as_str())
        .deadline_ms(remaining_ms)
        .build()
        .ok()?;
    let folded = compress_with_estimator(
        CompressionInput {
            format: InputFormat::CommandOutput,
            bytes: original.as_bytes().to_vec(),
        },
        &policy,
        &ByteHeuristicEstimator,
    )
    .ok()?;
    if expired()
        || folded.report.redaction_applied()
        || folded.bytes.len() >= original.len()
        || decode(&folded.bytes, DecodeFormat::Text).ok()? != original.as_bytes()
    {
        return None;
    }
    *result.get_mut("stdout")? = Value::String(String::from_utf8(folded.bytes).ok()?);
    let output = serde_json::to_vec(&json!({
        "hookSpecificOutput": { "hookEventName": "PostToolUse", "updatedToolOutput": result },
    }))
    .ok()?;
    (!expired()).then_some(output)
}
