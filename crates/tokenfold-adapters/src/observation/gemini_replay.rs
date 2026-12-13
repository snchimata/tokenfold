//! Strictly append-only Gemini replay. Only fingerprints enter the session snapshot.

use std::ops::Range;
use std::time::{Duration, Instant};

use tokenfold_core::CompressionPolicy;
use tokenfold_core::retrieval_store::{hex_sha256, hex_sha256_checked};
use tokenfold_core::safety::parse_unambiguous_json_checked;
use tokenfold_core::transforms::json::minify_json_checked;

use super::provider::RawGemini;
use super::{
    Disposition, ObservationOutcome, ObservationPolicy, SessionLedger, apply_observation_pin,
    compress_gemini_observations_since, deadline_elapsed, deadline_elapsed_with_headroom,
    is_excluded_tool, observation_pin,
};

const MAX_TURNS: usize = 128;

pub fn compress_gemini_stable_since(
    model: &str,
    payload: &[u8],
    observation: &ObservationPolicy,
    compression: &CompressionPolicy,
    session: (&SessionLedger, &str),
    start: Instant,
) -> Option<(ObservationOutcome, String, usize)> {
    let (ledger, id) = session;
    let expired = || deadline_elapsed(compression, start);
    let (known, pinned) = ledger.replay_snapshot(id, Instant::now(), &expired)?;
    if !known.is_empty() && pinned.is_none() {
        return None;
    }
    let pin = pinned.unwrap_or_else(|| observation_pin(observation, compression));
    let (observation, mut policy) = apply_observation_pin(observation, compression, &pin);
    policy.role_policy.compress_system = false;
    policy.role_policy.compress_user_messages = false;

    let parsed = parse_unambiguous_json_checked(payload, expired).ok()??;
    let raw = RawGemini::read(std::str::from_utf8(payload).ok()?, &expired)?;
    let count = raw.contents.len();
    if count == 0 || count > MAX_TURNS {
        return None;
    }
    let prefix_marker = |n| hex_sha256(format!("gemini-stable:1:frontier:{n}").as_bytes());
    let frontier = if known.is_empty() {
        0
    } else {
        let mut visible = (1..=MAX_TURNS).filter(|&n| known.contains(&prefix_marker(n)));
        let old = visible.next()?;
        if visible.next().is_some() || old > count {
            return None;
        }
        old
    };

    let suffix = payload.get(span(payload, raw.contents_wire)?.end.checked_sub(1)?..)?;
    let suffix_tag = digest_tag("suffix", suffix, &expired)?;
    let mut replacement = known.clone();
    let mut edits = Vec::new();
    if frontier != 0 {
        if !known.contains(&suffix_tag) {
            return None;
        }
        for (turn, entry) in raw.contents[..frontier].iter().enumerate() {
            for (part, slot) in entry.parts.iter().enumerate() {
                if expired() {
                    return None;
                }
                let Some(original) = slot.response.filter(|_| slot.protected.is_none()) else {
                    continue;
                };
                let bytes = original.as_bytes();
                if known.contains(&slot_tag("input", turn, part, bytes, &expired)?) {
                    // A newly disabled edit or a stronger frozen prefix cannot be replayed.
                    let tool = parsed["contents"][turn]["parts"][part]["functionResponse"]["name"]
                        .as_str()?;
                    if turn < policy.role_policy.frozen_prefix_messages
                        || policy.disabled.iter().any(|id| id == "json_minify")
                        || is_excluded_tool(Some(tool), &policy.excluded_tools)
                        || super::pack_protects(&policy, Some(tool), "json_object")
                        || original.len() < observation.min_content_tokens
                        || compression.thresholds.min_unit_tokens > pin.thresholds.min_unit_tokens
                    {
                        return None;
                    }
                    let minified = minify_json_checked(bytes, expired).ok()??;
                    if !known.contains(&slot_tag("output", turn, part, &minified, &expired)?) {
                        return None;
                    }
                    edits.push((span(payload, original)?, minified));
                }
            }
        }
    }

    let mut replayed = Vec::with_capacity(payload.len());
    let mut copied = 0;
    let mut shortened = 0;
    for (range, bytes) in &edits {
        replayed.extend_from_slice(payload.get(copied..range.start)?);
        replayed.extend_from_slice(bytes);
        shortened += range.len().checked_sub(bytes.len())?;
        copied = range.end;
    }
    replayed.extend_from_slice(payload.get(copied..)?);
    let verified_prefix_end = if frontier != 0 {
        let end = span(payload, raw.contents[frontier - 1].wire)?
            .end
            .checked_sub(shortened)?;
        let previous = digest_tag("prefix", replayed.get(..end)?, &expired)?;
        if !known.contains(&previous) {
            return None;
        }
        replacement.remove(&prefix_marker(frontier));
        replacement.remove(&previous);
        Some(end)
    } else {
        None
    };

    let mut outcome = if frontier == count {
        ObservationOutcome {
            original_bytes: payload.len(),
            compressed_bytes: replayed.len(),
            disposition: Disposition::NoEligibleResult,
            compressed_results: 0,
            bytes: std::mem::take(&mut replayed),
        }
    } else {
        compress_gemini_observations_since(model, &replayed, &observation, &policy, start).ok()?
    };
    let digest = tokenfold_core::features::snapshot(&policy).feature_digest;
    if expired() {
        return None;
    }
    if frontier < count {
        let outgoing = RawGemini::read(std::str::from_utf8(&outcome.bytes).ok()?, &expired)?;
        if outgoing.contents.len() != count
            || outcome.bytes.get(
                span(&outcome.bytes, outgoing.contents_wire)?
                    .end
                    .checked_sub(1)?..,
            )? != suffix
        {
            return None;
        }
        if let Some(end) = verified_prefix_end {
            let next_end = span(&outcome.bytes, outgoing.contents[frontier - 1].wire)?.end;
            if outcome.bytes.get(..next_end)? != replayed.get(..end)? {
                return None;
            }
        }
        let last = count - 1;
        // The P20 selector only edits this latest turn. Bind both endpoints to its actual slots.
        let before = &raw.contents[last];
        let after = &outgoing.contents[last];
        if before.parts.len() != after.parts.len() {
            return None;
        }
        for (index, (before, after)) in before.parts.iter().zip(&after.parts).enumerate() {
            if before.response != after.response {
                let (original, emitted) = (before.response?, after.response?);
                if before.protected.is_some()
                    || after.protected.is_some()
                    || minify_json_checked(original.as_bytes(), expired).ok()??
                        != emitted.as_bytes()
                {
                    return None;
                }
                replacement.insert(slot_tag(
                    "input",
                    last,
                    index,
                    original.as_bytes(),
                    &expired,
                )?);
                replacement.insert(slot_tag(
                    "output",
                    last,
                    index,
                    emitted.as_bytes(),
                    &expired,
                )?);
            }
        }
        let end = span(&outcome.bytes, after.wire)?.end;
        replacement.insert(prefix_marker(count));
        replacement.insert(suffix_tag);
        replacement.insert(digest_tag("prefix", outcome.bytes.get(..end)?, &expired)?);
        let headroom = |margin| deadline_elapsed_with_headroom(compression, start, margin);
        let clock = compression
            .deadline_ms
            .map(|_| &headroom as &dyn Fn(Duration) -> bool);
        if !ledger.commit_replay(id, &known, &replacement, &pin, Instant::now(), clock) {
            return None;
        }
    } else if !ledger.replay_snapshot_matches(id, &known, Instant::now()) {
        // Retransmission emits the identical frontier, but only while that state is still live.
        return None;
    }
    outcome.original_bytes = payload.len();
    outcome.compressed_results += edits.len();
    if !edits.is_empty() {
        outcome.disposition = Disposition::Compressed;
    }
    Some((outcome, digest, observation.min_content_tokens))
}

fn span(body: &[u8], fragment: &str) -> Option<Range<usize>> {
    let start = (fragment.as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
    let end = start.checked_add(fragment.len())?;
    body.get(start..end).map(|_| start..end)
}

fn digest_tag(kind: &str, bytes: &[u8], expired: &dyn Fn() -> bool) -> Option<String> {
    let digest = hex_sha256_checked(bytes, expired)?;
    Some(hex_sha256(
        format!("gemini-stable:1:{kind}:{digest}").as_bytes(),
    ))
}

fn slot_tag(
    kind: &str,
    turn: usize,
    part: usize,
    bytes: &[u8],
    expired: &dyn Fn() -> bool,
) -> Option<String> {
    digest_tag(&format!("{kind}:{turn}:{part}"), bytes, expired)
}
