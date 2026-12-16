use serde_json::Value;
#[cfg(feature = "tiktoken")]
use std::sync::OnceLock;

use crate::input::InputFormat;
use crate::models::{ModelSpec, ModelTokenizer};
use crate::report::EstimatorInfo;

#[cfg(feature = "compact-tokenizers")]
mod compact_bpe;
#[cfg(feature = "hf-tokenizer")]
mod huggingface;
#[cfg(any(feature = "tiktoken", feature = "hf-tokenizer"))]
mod sdk_startup;
#[cfg(feature = "tiktoken")]
mod smollm2_estimate;

/// Wait for the selected SDK tokenizer without running its cold initialization on the caller.
/// `None` means the waiting budget elapsed; `Some(false)` means startup failed.
#[doc(hidden)]
pub fn prepare_provider_estimator(
    model: Option<&'static ModelSpec>,
    remaining: std::time::Duration,
) -> Option<bool> {
    #[cfg(any(feature = "tiktoken", feature = "hf-tokenizer"))]
    return sdk_startup::prepare(model, Some(remaining));
    #[cfg(not(any(feature = "tiktoken", feature = "hf-tokenizer")))]
    {
        let _ = model;
        (!remaining.is_zero()).then_some(true)
    }
}

/// Use an already ready tokenizer, or request background startup without waiting for it.
#[doc(hidden)]
pub fn try_start_provider_estimator(model: Option<&'static ModelSpec>) -> Option<bool> {
    #[cfg(any(feature = "tiktoken", feature = "hf-tokenizer"))]
    return sdk_startup::prepare(model, None);
    #[cfg(not(any(feature = "tiktoken", feature = "hf-tokenizer")))]
    {
        let _ = model;
        Some(true)
    }
}

/// A ready standalone encoder can still price mandatory work when the optional budget has elapsed.
pub(crate) fn prepare_sdk_data_estimator(
    model: Option<&'static ModelSpec>,
    remaining: std::time::Duration,
) -> Option<bool> {
    #[cfg(any(feature = "tiktoken", feature = "hf-tokenizer"))]
    if !sdk_startup::initialized(model.map_or(ModelTokenizer::O200kBase, |model| model.tokenizer)) {
        return sdk_startup::prepare(model, Some(remaining));
    }
    let _ = (model, remaining);
    Some(true)
}

pub trait TokenEstimator {
    /// Estimator provenance for `CompressionReport.estimator`.
    fn info(&self) -> EstimatorInfo;
    fn count_bytes(&self, bytes: &[u8]) -> usize;

    /// Count serialized JSON units separately, in input order, on the same basis as `count_bytes`.
    #[doc(hidden)]
    fn count_json_units(&self, units: &[&[u8]]) -> Vec<usize> {
        units.iter().map(|unit| self.count_bytes(unit)).collect()
    }

    /// The deadline-aware form keeps the estimator's cooperative count behavior.
    #[doc(hidden)]
    fn count_json_units_until(
        &self,
        units: &[&[u8]],
        expired: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<usize>> {
        units
            .iter()
            .map(|unit| self.count_bytes_until(unit, expired).filter(|_| !expired()))
            .collect()
    }

    /// Count the replacement on the same basis. The supplied baseline must be this estimator's
    /// count of `before`. Estimators without proven independent cuts recount in full.
    #[doc(hidden)]
    fn count_bytes_after_replacement(
        &self,
        _before: &[u8],
        after: &[u8],
        _original_tokens: usize,
    ) -> usize {
        self.count_bytes(after)
    }

    /// Return the exact replacement delta without a full baseline, when cuts are provable.
    #[doc(hidden)]
    fn count_replacement_delta(&self, _before: &[u8], _after: &[u8]) -> Option<i64> {
        None
    }

    #[doc(hidden)]
    fn count_replacement_delta_until(
        &self,
        _before: &[u8],
        _after: &[u8],
        _expired: &mut dyn FnMut() -> bool,
    ) -> Option<i64> {
        None
    }

    /// Count on the same basis or return `None` if optional accounting cannot finish.
    /// Custom estimators keep their count implementation with cooperative outer checks.
    fn count_bytes_until(&self, bytes: &[u8], expired: &mut dyn FnMut() -> bool) -> Option<usize> {
        if expired() {
            return None;
        }
        let tokens = self.count_bytes(bytes);
        (!expired()).then_some(tokens)
    }
}

/// Default encoding for text and requests without a registered model.
pub fn configured_estimator() -> &'static dyn TokenEstimator {
    #[cfg(feature = "tiktoken")]
    if let Some(estimator) = bundled_encoding("o200k_base") {
        return estimator;
    }
    &ByteHeuristicEstimator
}

/// Recover the same counting basis for a previously reported stage, without substituting
/// a different encoder when that basis is unavailable.
pub fn matching_estimator(info: &EstimatorInfo) -> Option<&'static dyn TokenEstimator> {
    match (info.backend.as_str(), info.model.as_deref()) {
        ("heuristic", None) => Some(&ByteHeuristicEstimator),
        #[cfg(feature = "hf-tokenizer")]
        ("huggingface", Some(huggingface::SMOLLM2_REVISION)) => huggingface::smollm2(),
        #[cfg(feature = "tiktoken")]
        (smollm2_estimate::BACKEND, Some("o200k_base")) => smollm2_estimate::estimator(),
        #[cfg(feature = "tiktoken")]
        ("tiktoken", Some(name)) => {
            bundled_encoding(name).map(|encoder| encoder as &dyn TokenEstimator)
        }
        _ => None,
    }
}

/// Select a registered encoding or the default count for local data.
pub fn for_model(model: Option<&ModelSpec>) -> impl TokenEstimator + use<> {
    for_request_model(model, InputFormat::Json)
}

/// A provider envelope with no trusted model match uses a labelled fallback.
pub fn for_request_model(
    model: Option<&ModelSpec>,
    format: InputFormat,
) -> impl TokenEstimator + use<> {
    struct Selected {
        tokenizer: ModelTokenizer,
        approximate: bool,
    }
    impl Selected {
        fn encoder(&self) -> &'static dyn TokenEstimator {
            if self.tokenizer == ModelTokenizer::Smollm2 {
                #[cfg(feature = "hf-tokenizer")]
                if let Some(encoder) = huggingface::smollm2() {
                    return encoder;
                }
                #[cfg(feature = "tiktoken")]
                if let Some(encoder) = smollm2_estimate::estimator() {
                    return encoder;
                }
                return &ByteHeuristicEstimator;
            }
            #[cfg(feature = "tiktoken")]
            if self.tokenizer == ModelTokenizer::Cl100kBase {
                return bundled_encoding("cl100k_base")
                    .map_or(&ByteHeuristicEstimator as &dyn TokenEstimator, |encoder| {
                        encoder
                    });
            }
            configured_estimator()
        }
    }
    impl TokenEstimator for Selected {
        fn info(&self) -> EstimatorInfo {
            let mut info = self.encoder().info();
            info.is_exact &= !self.approximate;
            info
        }

        fn count_bytes(&self, bytes: &[u8]) -> usize {
            self.encoder().count_bytes(bytes)
        }

        fn count_json_units(&self, units: &[&[u8]]) -> Vec<usize> {
            self.encoder().count_json_units(units)
        }

        fn count_json_units_until(
            &self,
            units: &[&[u8]],
            expired: &mut dyn FnMut() -> bool,
        ) -> Option<Vec<usize>> {
            self.encoder().count_json_units_until(units, expired)
        }

        fn count_bytes_after_replacement(
            &self,
            before: &[u8],
            after: &[u8],
            original_tokens: usize,
        ) -> usize {
            self.encoder()
                .count_bytes_after_replacement(before, after, original_tokens)
        }

        fn count_replacement_delta(&self, before: &[u8], after: &[u8]) -> Option<i64> {
            self.encoder().count_replacement_delta(before, after)
        }

        fn count_replacement_delta_until(
            &self,
            before: &[u8],
            after: &[u8],
            expired: &mut dyn FnMut() -> bool,
        ) -> Option<i64> {
            self.encoder()
                .count_replacement_delta_until(before, after, expired)
        }

        fn count_bytes_until(
            &self,
            bytes: &[u8],
            expired: &mut dyn FnMut() -> bool,
        ) -> Option<usize> {
            self.encoder().count_bytes_until(bytes, expired)
        }
    }
    Selected {
        tokenizer: model.map_or(ModelTokenizer::O200kBase, |model| model.tokenizer),
        approximate: model.map_or(
            matches!(format, InputFormat::OpenAiJson | InputFormat::AnthropicJson),
            |model| !model.is_exact,
        ),
    }
}

#[cfg(feature = "tiktoken")]
static O200K: OnceLock<Option<TiktokenEstimator>> = OnceLock::new();
#[cfg(feature = "tiktoken")]
static CL100K: OnceLock<Option<TiktokenEstimator>> = OnceLock::new();

#[cfg(feature = "tiktoken")]
pub(crate) fn bundled_encoding(encoding: &str) -> Option<&'static TiktokenEstimator> {
    match encoding {
        "o200k_base" => O200K
            .get_or_init(|| TiktokenEstimator::o200k_base().ok())
            .as_ref(),
        "cl100k_base" => CL100K
            .get_or_init(|| TiktokenEstimator::cl100k_base().ok())
            .as_ref(),
        _ => None,
    }
}

/// A bundled BPE can count the serialized bytes, but is not an exact tokenizer for
/// Claude or Gemini requests. Leave explicit custom estimator provenance alone.
pub(crate) fn for_json_request(
    mut info: EstimatorInfo,
    format: InputFormat,
    body: &Value,
) -> EstimatorInfo {
    if info.backend != "tiktoken" || !info.is_exact {
        return info;
    }
    let gemini_contents = body
        .get("contents")
        .and_then(Value::as_array)
        .is_some_and(|contents| {
            contents
                .iter()
                .any(|entry| entry.get("parts").is_some_and(Value::is_array))
        });
    let chat_envelope = format == InputFormat::OpenAiJson
        || body.get("messages").is_some_and(Value::is_array)
        || body
            .get("input")
            .is_some_and(|input| input.is_array() || input.is_string());
    let named_provider = body
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(|model| {
            model.trim().split(['/', '.']).any(|segment| {
                ["claude-", "gemini-"].iter().any(|prefix| {
                    segment
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                })
            })
        });
    if format == InputFormat::AnthropicJson || gemini_contents || (chat_envelope && named_provider)
    {
        info.is_exact = false;
    }
    info
}

/// Conservative prefilter for the generic-JSON cases in `for_json_request`.
/// Unicode escapes may spell a field name or model prefix, so keep the parsed fallback for them.
pub(crate) fn may_need_json_estimator_metadata(bytes: &[u8]) -> bool {
    static HINTS: std::sync::OnceLock<regex::bytes::Regex> = std::sync::OnceLock::new();
    HINTS
        .get_or_init(|| {
            regex::bytes::Regex::new(r#""contents"|\\u|(?i:claude-|gemini-)"#)
                .expect("fixed JSON accounting hints")
        })
        .is_match(bytes)
}

/// Fast pre-filter ONLY; under-counts dense JSON/code. Never used to claim exact savings.
#[derive(Debug, Clone, Copy, Default)]
pub struct ByteHeuristicEstimator;

impl TokenEstimator for ByteHeuristicEstimator {
    fn info(&self) -> EstimatorInfo {
        EstimatorInfo {
            backend: "heuristic".to_string(),
            model: None,
            is_exact: false,
        }
    }

    fn count_bytes(&self, bytes: &[u8]) -> usize {
        if bytes.is_empty() {
            0
        } else {
            bytes.len().div_ceil(4)
        }
    }
}

#[cfg(feature = "tiktoken")]
pub struct TiktokenEstimator {
    model: &'static str,
    bpe: tiktoken_rs::CoreBPE,
    special_prefix: Option<u8>,
}

#[cfg(feature = "tiktoken")]
impl TiktokenEstimator {
    pub fn o200k_base() -> Result<Self, crate::errors::TokenFoldError> {
        #[cfg(feature = "compact-tokenizers")]
        let bpe = compact_bpe::o200k_base()?;
        #[cfg(not(feature = "compact-tokenizers"))]
        let bpe = tiktoken_rs::o200k_base()
            .map_err(|e| crate::errors::TokenFoldError::EstimatorError(e.to_string()))?;
        Ok(Self::with_bpe("o200k_base", bpe))
    }

    pub fn cl100k_base() -> Result<Self, crate::errors::TokenFoldError> {
        #[cfg(feature = "compact-tokenizers")]
        let bpe = compact_bpe::cl100k_base()?;
        #[cfg(not(feature = "compact-tokenizers"))]
        let bpe = tiktoken_rs::cl100k_base()
            .map_err(|e| crate::errors::TokenFoldError::EstimatorError(e.to_string()))?;
        Ok(Self::with_bpe("cl100k_base", bpe))
    }

    fn with_bpe(model: &'static str, bpe: tiktoken_rs::CoreBPE) -> Self {
        let specials = bpe.special_tokens();
        let special_prefix = specials
            .iter()
            .next()
            .and_then(|token| token.as_bytes().first().copied())
            .filter(|prefix| {
                specials
                    .iter()
                    .all(|token| token.as_bytes().first() == Some(prefix))
            });
        Self {
            model,
            bpe,
            special_prefix,
        }
    }

    fn count_uncached(&self, bytes: &[u8]) -> usize {
        let text = String::from_utf8_lossy(bytes);
        // Without the shared prefix, the special matcher cannot change the exact count.
        if self
            .special_prefix
            .is_some_and(|byte| !text.as_bytes().contains(&byte))
        {
            self.bpe.encode_ordinary(&text).len()
        } else {
            self.bpe.encode_with_special_tokens(&text).len()
        }
    }

    fn count_independent_lines(&self, bytes: &[u8]) -> Option<usize> {
        const MAX_LINE: usize = 512;
        if bytes.len() < 4096 || !bytes[..MAX_LINE].contains(&b'\n') {
            return None;
        }
        let lines = bytes.split_inclusive(|&byte| byte == b'\n');
        if !lines.clone().enumerate().all(|(index, line)| {
            line.len() <= MAX_LINE
                && (index == 0
                    || line
                        .iter()
                        .copied()
                        .find(|b| !matches!(b, b' ' | b'\t'))
                        .is_some_and(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'"' | b'{' | b'}' | b'[' | b']')
                        }))
        }) {
            return None;
        }
        // Both pinned pre-tokenizers stop at LF before these nonblank lines. In
        // particular, don't split before a slash (o200k can consume it after LF).
        // Neither supported encoder has special tokens that span a newline.
        let pretty_json = lines
            .clone()
            .next()
            .is_some_and(|line| matches!(line.trim_ascii(), b"{" | b"["));
        let mut whole_lines = std::collections::HashMap::new();
        let mut fragments = std::collections::HashMap::new();
        Some(
            lines
                .map(|line| {
                    Self::count_cached_part(line, &mut whole_lines, || {
                        // Unique JSON rows can still share exact counts for repeated fragments.
                        if pretty_json {
                            self.count_json_fragments(line, &mut fragments)
                        } else {
                            self.count_uncached(line)
                        }
                    })
                })
                .sum(),
        )
    }

    fn count_json_parts(&self, bytes: &[u8]) -> Option<usize> {
        if bytes.len() < 4096 || !matches!(bytes.trim_ascii_start().first(), Some(b'{' | b'[')) {
            return None;
        }
        // The proven punctuation cuts also work in pretty envelopes with a long
        // escaped tool result, where the independent-line fast path cannot help.
        Some(self.count_json_fragments(bytes, &mut std::collections::HashMap::new()))
    }

    fn count_json_fragments<'a>(
        &self,
        bytes: &'a [u8],
        cache: &mut std::collections::HashMap<&'a [u8], usize>,
    ) -> usize {
        json_parts(bytes)
            .map(|part| self.count_json_fragment(part, cache))
            .sum()
    }

    fn count_json_fragment<'a>(
        &self,
        part: &'a [u8],
        cache: &mut std::collections::HashMap<&'a [u8], usize>,
    ) -> usize {
        let mut cached =
            |slice: &'a [u8]| Self::count_cached_part(slice, cache, || self.count_uncached(slice));
        // Numeric JSON fields split after the key. Both pinned vocabularies encode
        // the closing quote + colon as one token, then digits in groups of three.
        if let Some(digits) = part.strip_prefix(b"\":")
            && !digits.is_empty()
            && digits.iter().all(u8::is_ascii_digit)
        {
            return 1 + digits.len().div_ceil(3);
        }
        const PREFIX: &[u8] = b"\":\"";
        let Some(hash) = part.strip_prefix(PREFIX).filter(|bytes| {
            bytes.len() == 64 && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }) else {
            return cached(part);
        };
        // Both pinned pre-tokenizers separate letters and group consecutive digits
        // left to right in threes. Their vocabularies cover every 1–3 digit group.
        hash.chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit())
            .enumerate()
            .map(|(index, run)| {
                if run[0].is_ascii_digit() {
                    let prefix = if index == 0 { cached(PREFIX) } else { 0 };
                    prefix + run.len().div_ceil(3)
                } else if index == 0 {
                    // The opening punctuation can join the first letter run.
                    cached(&part[..PREFIX.len() + run.len()])
                } else if run.len() == 1 {
                    1
                } else {
                    cached(run)
                }
            })
            .sum()
    }

    fn count_cached_part<'a>(
        part: &'a [u8],
        cache: &mut std::collections::HashMap<&'a [u8], usize>,
        count: impl FnOnce() -> usize,
    ) -> usize {
        const CACHE_ENTRIES: usize = 512;
        if part.len() > 512 {
            return count();
        }
        if let Some(&count) = cache.get(part) {
            return count;
        }
        let count = count();
        if cache.len() < CACHE_ENTRIES {
            cache.insert(part, count);
        }
        count
    }
}

#[cfg(feature = "tiktoken")]
fn json_parts(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = 0;
    bytes
        .windows(2)
        .enumerate()
        .filter_map(|(i, pair)| exact_split(pair[0], pair[1]).then_some(i + 1))
        .chain(std::iter::once(bytes.len()))
        .map(move |end| {
            let part = &bytes[start..end];
            start = end;
            part
        })
}

#[cfg(feature = "tiktoken")]
fn shared_edge(
    before: &[u8],
    after: &[u8],
    from_end: bool,
    expired: &mut (impl FnMut() -> bool + ?Sized),
) -> Option<usize> {
    // Compare whole unchanged blocks between deadline checks. Only the block
    // containing the edit needs a byte-by-byte search.
    let limit = before.len().min(after.len());
    for offset in (0..limit).step_by(4096) {
        if expired() {
            return None;
        }
        let end = (offset + 4096).min(limit);
        let range = |len: usize| {
            if from_end {
                len - end..len - offset
            } else {
                offset..end
            }
        };
        let a = &before[range(before.len())];
        let b = &after[range(after.len())];
        if a != b {
            let pairs = a.iter().zip(b);
            let matched = if from_end {
                pairs.rev().take_while(|(x, y)| x == y).count()
            } else {
                pairs.take_while(|(x, y)| x == y).count()
            };
            return Some(offset + matched);
        }
    }
    Some(limit)
}

#[cfg(feature = "tiktoken")]
fn replacement_middles<'a>(
    before: &'a [u8],
    after: &'a [u8],
    expired: &mut (impl FnMut() -> bool + ?Sized),
) -> Option<(&'a [u8], &'a [u8])> {
    if after.len() < 4096 {
        return None;
    }
    // Both bytes on each cut must be common, not just the byte on the unchanged side.
    let prefix = shared_edge(before, after, false, expired)?;
    let start = prefix.saturating_sub(1)
        - scan_until(
            (1..prefix).rev(),
            |i| exact_split(before[i - 1], before[i]),
            expired,
        )?;
    let suffix = shared_edge(&before[prefix..], &after[prefix..], true, expired)?;
    let tail = suffix.saturating_sub(1)
        - scan_until(
            (1..suffix).rev(),
            |len| {
                let cut = before.len() - len;
                exact_split(before[cut - 1], before[cut])
            },
            expired,
        )?;
    let old_middle = &before[start..before.len() - tail];
    let new_middle = &after[start..after.len() - tail];
    (old_middle.len().saturating_add(new_middle.len()) < after.len())
        .then_some((old_middle, new_middle))
}

#[cfg(feature = "tiktoken")]
fn scan_until<T>(
    values: impl Iterator<Item = T>,
    mut stop: impl FnMut(T) -> bool,
    expired: &mut (impl FnMut() -> bool + ?Sized),
) -> Option<usize> {
    let mut skipped = 0usize;
    for value in values {
        if skipped.is_multiple_of(4096) && expired() {
            return None;
        }
        if stop(value) {
            break;
        }
        skipped += 1;
    }
    Some(skipped)
}

#[cfg(feature = "tiktoken")]
fn count_bounded_chunks<'a>(
    mut bytes: &'a [u8],
    expired: &mut dyn FnMut() -> bool,
    mut count: impl FnMut(&'a [u8]) -> usize,
) -> Option<usize> {
    let mut tokens = 0;
    const CHUNK_BYTES: usize = 512;
    while bytes.len() > CHUNK_BYTES {
        if expired() {
            return None;
        }
        let end = (1..=CHUNK_BYTES)
            .rev()
            .find(|&i| exact_split(bytes[i - 1], bytes[i]))?;
        tokens += count(&bytes[..end]);
        bytes = &bytes[end..];
    }
    if expired() {
        return None;
    }
    tokens += count(bytes);
    (!expired()).then_some(tokens)
}

#[cfg(feature = "tiktoken")]
impl TokenEstimator for TiktokenEstimator {
    fn info(&self) -> EstimatorInfo {
        EstimatorInfo {
            backend: "tiktoken".to_string(),
            model: Some(self.model.to_string()),
            is_exact: true,
        }
    }

    fn count_bytes(&self, bytes: &[u8]) -> usize {
        self.count_independent_lines(bytes)
            .or_else(|| self.count_json_parts(bytes))
            .unwrap_or_else(|| self.count_uncached(bytes))
    }

    fn count_json_units(&self, units: &[&[u8]]) -> Vec<usize> {
        let mut cache = std::collections::HashMap::new();
        units
            .iter()
            .map(|unit| self.count_json_fragments(unit, &mut cache))
            .collect()
    }

    fn count_json_units_until(
        &self,
        units: &[&[u8]],
        expired: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<usize>> {
        let mut cache = std::collections::HashMap::new();
        units
            .iter()
            .map(|unit| {
                count_bounded_chunks(unit, expired, |chunk| {
                    self.count_json_fragments(chunk, &mut cache)
                })
            })
            .collect()
    }

    fn count_bytes_after_replacement(
        &self,
        before: &[u8],
        after: &[u8],
        original_tokens: usize,
    ) -> usize {
        let Some((old_middle, new_middle)) = replacement_middles(before, after, &mut || false)
        else {
            return self.count_bytes(after);
        };

        original_tokens
            .checked_sub(self.count_bytes(old_middle))
            .and_then(|shared| shared.checked_add(self.count_bytes(new_middle)))
            .unwrap_or_else(|| self.count_bytes(after))
    }

    fn count_replacement_delta(&self, before: &[u8], after: &[u8]) -> Option<i64> {
        let (old_middle, new_middle) = replacement_middles(before, after, &mut || false)?;
        Some(self.count_bytes(new_middle) as i64 - self.count_bytes(old_middle) as i64)
    }

    fn count_replacement_delta_until(
        &self,
        before: &[u8],
        after: &[u8],
        expired: &mut dyn FnMut() -> bool,
    ) -> Option<i64> {
        let (old_middle, new_middle) = replacement_middles(before, after, expired)?;
        let old = self.count_bytes_until(old_middle, expired)?;
        let new = self.count_bytes_until(new_middle, expired)?;
        Some(new as i64 - old as i64)
    }

    fn count_bytes_until(&self, bytes: &[u8], expired: &mut dyn FnMut() -> bool) -> Option<usize> {
        count_bounded_chunks(bytes, expired, |chunk| self.count_bytes(chunk))
    }
}

#[cfg(feature = "tiktoken")]
fn exact_split(left: u8, right: u8) -> bool {
    // Neither pinned pre-tokenizer spans ASCII alphanumerics followed by these
    // delimiters, nor LF followed by ASCII alphanumerics. No special token spans
    // these cuts, and both adjacent bytes are ASCII (including for lossy UTF-8).
    // A backslash or ESC can prefix the next pre-token but cannot extend the preceding one.
    (left.is_ascii_alphanumeric()
        && matches!(right, b'"' | b',' | b':' | b']' | b'}' | b'\\' | 0x1b))
        || (left == b'\n' && right.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "tiktoken")]
    #[test]
    fn ordinary_fast_path_preserves_pinned_special_and_raw_counts() {
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            let marker = br#"{"$tf_ref":{"hash":"9fc0d9700e6d4ed36bf12cf5a76d4328018fb9bf5f60499ff0c603dd5f344c6a","alg":"sha256","namespace":"default"}}"#;
            for bytes in [
                marker.as_slice(),
                b"before <|endoftext|> after",
                b"literal <, not special",
                b"invalid \xff near <|endofprompt|>",
                "مرحبا café 雪".as_bytes(),
            ] {
                let text = String::from_utf8_lossy(bytes);
                assert_eq!(
                    estimator.count_uncached(bytes),
                    estimator.bpe.encode_with_special_tokens(&text).len(),
                    "{encoding}: {text}"
                );
            }
            assert_eq!(estimator.special_prefix, Some(b'<'));
            assert_eq!(estimator.count_uncached(b"<|endoftext|>"), 1);
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn numeric_json_fields_match_full_encoding_without_filling_the_fragment_cache() {
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            for digits in ["0", "12", "000", "1234", "1234567891234567890"] {
                let mut cache = std::collections::HashMap::new();
                let part = format!("\":{digits}");
                assert_eq!(
                    estimator.count_json_fragment(part.as_bytes(), &mut cache),
                    estimator.count_uncached(part.as_bytes())
                );
                assert!(cache.is_empty());
            }
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn shared_edges_preserve_offsets_and_deadline_checks() {
        let a = vec![b'x'; 8200];
        for from_end in [false, true] {
            for n in [0, 1, 4095, 4096, 4097, 8192, 8199] {
                let mut b = vec![b'x'; 8205];
                b[if from_end { 8204 - n } else { n }] = b'y';
                assert_eq!(shared_edge(&a, &b, from_end, &mut || false), Some(n));
            }
            assert_eq!(
                shared_edge(&a, &a[..4097], from_end, &mut || false),
                Some(4097)
            );
            let mut checks = 0;
            assert_eq!(
                shared_edge(&a, &a, from_end, &mut || {
                    checks += 1;
                    checks == 2
                }),
                None
            );
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn canonical_sha_markers_reuse_exact_digest_fragments() {
        use crate::retrieval_store::hex_sha256;
        use crate::transforms::json_prune::marker_json;

        let first = format!("{}a432", "f123e".repeat(12));
        let hashes = [
            first,
            "a".repeat(64),
            "0".repeat(64),
            "A".repeat(64),
            "01234abcde".repeat(6),
        ]
        .into_iter()
        .chain((0..550).map(|id: u16| hex_sha256(&id.to_le_bytes())));
        let wires: Vec<_> = hashes
            .enumerate()
            .map(|(i, hash)| {
                let namespaces = ["default", "雪/\"\\", "<|endoftext|>"];
                serde_json::to_vec(&marker_json(&hash, namespaces[i % namespaces.len()])).unwrap()
            })
            .collect();
        let units: Vec<_> = wires.iter().map(Vec::as_slice).collect();
        let mut array = vec![b'['];
        for wire in &wires {
            array.extend_from_slice(wire);
            array.push(b',');
        }
        // Ordinary data with the same isolated fragment shape must remain exact, too.
        array.extend_from_slice(
            format!(
                r#"{{"checksum":"{}","detail":"雪 <|endoftext|>"}}]"#,
                "e023fabc".repeat(8)
            )
            .as_bytes(),
        );
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            let exact: Vec<_> = units
                .iter()
                .map(|wire| {
                    estimator
                        .bpe
                        .encode_with_special_tokens(std::str::from_utf8(wire).unwrap())
                        .len()
                })
                .collect();
            assert_eq!(estimator.count_json_units(&units), exact, "{encoding}");
            assert_eq!(
                estimator.count_json_units_until(&units, &mut || false),
                Some(exact.clone()),
                "{encoding}"
            );
            assert_eq!(
                estimator.count_bytes(&array),
                estimator.count_uncached(&array),
                "{encoding} aggregate marker and ordinary JSON count"
            );
            let mut cache = std::collections::HashMap::new();
            assert_eq!(
                estimator.count_json_fragments(units[0], &mut cache),
                exact[0]
            );
            let punctuation = estimator.count_uncached(b"\":\"");
            for (width, limit) in [(1, 10), (2, 100), (3, 1000)] {
                for value in 0..limit {
                    let digits = format!("{value:0width$}");
                    assert_eq!(
                        estimator.count_uncached(digits.as_bytes()),
                        1,
                        "{encoding}: {digits}"
                    );
                    let prefixed = format!("\":\"{digits}");
                    assert_eq!(
                        estimator.count_uncached(prefixed.as_bytes()),
                        punctuation + 1,
                        "{encoding}: {prefixed}",
                    );
                }
            }
            assert!(
                cache.contains_key(b"ef".as_slice()),
                "letter runs should still be reusable"
            );
            assert!(
                !cache.contains_key(b"123".as_slice()),
                "complete numeric groups should not need a cache entry"
            );
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn batched_json_units_match_independent_full_encodes() {
        let detail = "Repeated text in multiple rows, across punctuation. ".repeat(6);
        let mut rows: Vec<Vec<u8>> = (0..550)
            .map(|id| {
                serde_json::to_vec(&serde_json::json!({
                    "id": id, "detail": detail, "extra": ["é雪", "x\ny", "<|endoftext|>"]
                }))
                .unwrap()
            })
            .collect();
        rows.extend([
            br#"null"#.to_vec(),
            br#"["a,b:c","escaped\r\n"]"#.to_vec(),
            br#"{"$tf_ref":{"hash":"c2f634b19a","alg":"sha256","namespace":"test"}}"#.to_vec(),
            serde_json::to_vec(&"long".repeat(150)).unwrap(),
        ]);
        rows.push(rows[0].clone());
        let refs: Vec<_> = rows.iter().map(Vec::as_slice).collect();
        for estimator in [
            TiktokenEstimator::o200k_base().unwrap(),
            TiktokenEstimator::cl100k_base().unwrap(),
        ] {
            let expected: Vec<_> = refs
                .iter()
                .map(|row| estimator.count_uncached(row))
                .collect();
            assert_eq!(
                estimator.count_json_units(&refs),
                expected,
                "{}",
                estimator.model
            );
            // A long unit without a cut still prevents bounded publication.
            assert_eq!(estimator.count_json_units_until(&refs, &mut || false), None);
            let supported: Vec<_> = refs
                .iter()
                .copied()
                .filter(|row| row.len() <= 512)
                .collect();
            assert_eq!(
                estimator.count_json_units_until(&supported, &mut || false),
                Some(
                    supported
                        .iter()
                        .map(|row| estimator.count_uncached(row))
                        .collect()
                )
            );
            let mut polls = 0;
            assert_eq!(
                estimator.count_json_units_until(&supported, &mut || {
                    polls += 1;
                    polls >= 5
                }),
                None,
                "no partial vector should survive cancellation"
            );
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn replacement_counts_match_both_full_encoders() {
        let context = r#"{"line":"résumé\n<|endoftext|>","n":2},"#.repeat(768);
        let cases = [
            (
                format!(r#"[{context}"before"]"#).into_bytes(),
                format!(r#"[{context}"*"]"#).into_bytes(),
            ),
            (
                format!(r#"["before",{context}null]"#).into_bytes(),
                format!(r#"["*",{context}null]"#).into_bytes(),
            ),
            (
                format!(r#"[{context}"before",{context}"end"]"#).into_bytes(),
                format!(r#"[{context}"*",{context}"end"]"#).into_bytes(),
            ),
            (vec![b'a'; 5000], vec![b'z'; 5000]),
            (
                [vec![0xff; 400], context.as_bytes().to_vec(), b"1]".to_vec()].concat(),
                [vec![0xff; 400], context.as_bytes().to_vec(), b"9]".to_vec()].concat(),
            ),
        ];
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            for (index, (before, after)) in cases.iter().enumerate() {
                let original = estimator.count_uncached(before);
                let expected = estimator.count_uncached(after);
                assert_eq!(
                    estimator.count_bytes_after_replacement(before, after, original),
                    expected,
                    "{encoding}; {} bytes -> {} bytes",
                    before.len(),
                    after.len()
                );
                // With no common safe cut the all-changed case must keep full accounting.
                assert_eq!(
                    estimator.count_replacement_delta(before, after),
                    (index != 3).then_some(expected as i64 - original as i64),
                    "{encoding}, replacement case {index}"
                );
                assert_eq!(
                    estimator.count_replacement_delta_until(before, after, &mut || false),
                    (index != 3).then_some(expected as i64 - original as i64),
                    "{encoding}, bounded replacement case {index}"
                );
                let mut polls = 0;
                assert_eq!(
                    estimator.count_replacement_delta_until(before, after, &mut || {
                        polls += 1;
                        polls >= 3
                    }),
                    None
                );
            }
        }
    }

    #[test]
    fn heuristic_rounds_up_for_dense_input() {
        let est = ByteHeuristicEstimator;
        assert_eq!(est.count_bytes(b""), 0);
        assert_eq!(est.count_bytes(b"a"), 1); // div_ceil(1, 4) == 1
        assert_eq!(est.count_bytes(b"abcd"), 1);
        assert_eq!(est.count_bytes(b"abcde"), 2);
    }

    #[test]
    fn heuristic_info_is_labeled_not_exact() {
        let info = ByteHeuristicEstimator.info();
        assert_eq!(info.backend, "heuristic");
        assert_eq!(info.model, None);
        assert!(!info.is_exact);
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn tiktoken_smoke_counts_known_string() {
        let est = TiktokenEstimator::o200k_base().expect("o200k_base should load");
        let info = est.info();
        assert_eq!(info.backend, "tiktoken");
        assert_eq!(info.model.as_deref(), Some("o200k_base"));
        assert!(info.is_exact);

        assert_eq!(est.count_bytes(b""), 0);
        assert!(est.count_bytes(b"hello world") > 0);
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn repeated_lines_match_the_unpartitioned_pinned_encoders() {
        let mixed = b"{\"id\":12,\r\n  \"a\":\"<|endoftext|> <|fim_prefix|> can't\",\r\n  \"b\":\"bad\xff bytes\",\r\n  \"c\":\"ready\"\r\n}\r\n";
        let unicode = "INFO 예제 café ১২৩ <|endofprompt|>\n\tlog count 123\n  \"quoted text\"\n";
        let layouts = [
            mixed.repeat(80),
            unicode.as_bytes().repeat(80),
            "punctuation:!\n/slash can extend the preceding piece\n\n\t \r\nUnicode\n"
                .repeat(100)
                .into_bytes(),
            "a".repeat(600).into_bytes().repeat(8),
        ];
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            assert!(
                estimator
                    .bpe
                    .special_tokens()
                    .iter()
                    .all(|token| !token.contains('\n'))
            );
            for (i, fixture) in layouts.iter().enumerate() {
                let exact = estimator
                    .bpe
                    .encode_with_special_tokens(&String::from_utf8_lossy(fixture))
                    .len();
                assert_eq!(
                    estimator.count_independent_lines(fixture),
                    (i < 2).then_some(exact),
                    "{encoding}, fixture {i}"
                );
                assert_eq!(estimator.count_bytes(fixture), exact, "{encoding}");
            }
            for left in [
                "item\n",
                "item\r\n",
                "}/\n",
                "    \r\n",
                "résumé \n",
                "<|endoftext|>\n",
            ] {
                for right in ["item", "  123", "\t}", "  [0]", "{\n", "\"é\"", "\t]"] {
                    let joined = format!("{left}{right}");
                    assert_eq!(
                        estimator.count_uncached(joined.as_bytes()),
                        estimator.count_uncached(left.as_bytes())
                            + estimator.count_uncached(right.as_bytes()),
                        "{encoding}: {left:?} + {right:?}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn unique_pretty_json_rows_match_the_pinned_encoders() {
        let mut pretty = String::from("[\r\n");
        for id in 0..700_u64 {
            if id != 0 {
                pretty.push_str(",\r\n");
            }
            pretty.push_str(&format!(
                r#"  {{"event_id": {}, "status": "ready", "note": "café 日本語 ১২৩ <|endoftext|> \"quote\" \u2764"}}"#,
                419_907_773_903_u64.wrapping_mul(id)
            ));
        }
        pretty.push_str("\r\n]");
        let parsed: serde_json::Value = serde_json::from_str(&pretty).unwrap();
        let compact = serde_json::to_vec(&parsed).unwrap();
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            let exact = |bytes: &[u8]| {
                estimator
                    .bpe
                    .encode_with_special_tokens(&String::from_utf8_lossy(bytes))
                    .len()
            };
            assert_eq!(
                estimator.count_independent_lines(pretty.as_bytes()),
                Some(exact(pretty.as_bytes())),
                "{encoding}"
            );
            assert_eq!(
                estimator.count_bytes(&compact),
                exact(&compact),
                "{encoding}"
            );
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn compact_json_part_counts_match_both_unpartitioned_encoders() {
        let cases = [
            format!(r#"[{}{{"id":123456,"tag":"<|endoftext|> <|fim_prefix|>","p":"café 日本語 ১২৩ can't"}}]"#,
                r#"{"id":49,"tag":"ready","p":"alpha"}, "#.repeat(300)
            ).into_bytes(),
            [b" [".as_slice(), &b"{\"id\":1e+3,\"d\":\"\xff\xc3(:\",\"tag\":\"<|endofprompt|>\"},".repeat(300), b"null]"].concat(),
            format!("[\"{}\"]", "a".repeat(4096)).into_bytes(),
        ];
        for name in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(name).unwrap();
            for bytes in &cases {
                let exact = estimator.count_uncached(bytes);
                assert_eq!(estimator.count_json_parts(bytes), Some(exact), "{name}");
                assert_eq!(estimator.count_bytes(bytes), exact, "{name}");
            }
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn json_part_counts_cover_pretty_envelopes_with_escaped_tool_json() {
        let inner = [
            "[\r\n".as_bytes(),
            &"  { \"id\": 501, \"note\": \"café 日本語 ১২৩ <|endoftext|> <|fim_prefix|> isn't ready\" },\r\n"
                .as_bytes().repeat(300),
            b"  null\r\n]",
        ]
        .concat();
        let request = serde_json::to_vec_pretty(&serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "tool", "content": String::from_utf8(inner).unwrap()}],
        }))
        .unwrap();
        assert!(request.contains(&b'\n') && request.windows(4).any(|part| part == b"\\r\\n"));
        for name in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(name).unwrap();
            let exact = estimator.count_uncached(&request);
            assert_eq!(estimator.count_independent_lines(&request), None);
            assert_eq!(estimator.count_json_parts(&request), Some(exact), "{name}");
            assert_eq!(estimator.count_bytes(&request), exact, "{name}");
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn ascii_alphanumerics_before_escapes_are_exact_cut_points() {
        assert!(exact_split(b'a', b'\\'));
        assert!(exact_split(b'0', b'\\'));
        assert!(exact_split(b'm', 0x1b));
        assert!(exact_split(b'0', 0x1b));
        let redraw = "42\x1b[0m\x1b[32m".repeat(80);
        for name in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(name).unwrap();
            assert_eq!(
                estimator.count_bytes_until(redraw.as_bytes(), &mut || false),
                Some(estimator.count_uncached(redraw.as_bytes()))
            );
            assert!(
                estimator
                    .bpe
                    .special_tokens()
                    .iter()
                    .all(|token| !token.contains(['\\', '\x1b']))
            );
            for left in [
                "plain word",
                "0024",
                "don't",
                "9.130",
                "<|endoftext|> Énergie",
                "東京a",
                "a\r\n 9",
            ] {
                for right in [
                    "\x1b[31merror",
                    "\x1b[0m\r\x1b[2K",
                    "\x1bword",
                    r#"\",\n"#,
                    r"\u00e9β",
                    r"\\\x123",
                    r"\n   ",
                    r"\<|endoftext|>",
                    "\\\r\nnext",
                ] {
                    let joined = format!("{left}{right}");
                    assert_eq!(
                        estimator.count_uncached(joined.as_bytes()),
                        estimator.count_uncached(left.as_bytes())
                            + estimator.count_uncached(right.as_bytes()),
                        "{name}: {left:?} + {right:?}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    #[ignore = "wall-clock qualification; run serially on a quiet host"]
    fn running_exact_candidate_count_stays_within_deadline_tolerance() {
        use std::time::{Duration, Instant};
        let candidate = [
            b"[".as_slice(),
            &br#"{"id":123,"name":"ready"},"#.repeat(20_000),
            b"null]",
        ]
        .concat();
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            let start = Instant::now();
            let count = estimator.count_bytes_until(&candidate, &mut || {
                start.elapsed() >= Duration::from_millis(25)
            });
            let elapsed = start.elapsed();
            eprintln!("{encoding}: {elapsed:?} for {count:?} tokens");
            assert!(
                elapsed <= Duration::from_micros(27_500),
                "{encoding}: exceeded 25 ms +10%"
            );
            assert!(count.is_none(), "{encoding}: partial count must not escape");
        }
    }

    #[cfg(feature = "tiktoken")]
    #[test]
    fn budgeted_bpe_preserves_exact_counts_at_supported_boundaries() {
        let row = "{\"id\":12345,\"name\":\"ready\",\"text\":\"한글 café ১২৩ <|endoftext|> <|fim_prefix|> and can't\",\"ok\":true}\nStartup\r\nA123, B234\n34567: x\n";
        for encoding in ["o200k_base", "cl100k_base"] {
            let estimator = bundled_encoding(encoding).unwrap();
            for shift in 0..24 {
                let mut input = vec![b' '; shift];
                for _ in 0..13 {
                    input.extend_from_slice(row.as_bytes());
                    input.extend_from_slice(b"\xff\nnext\r\n");
                }
                assert_eq!(
                    estimator.count_bytes_until(&input, &mut || false),
                    Some(estimator.count_bytes(&input)),
                    "{encoding}, shift {shift}"
                );
            }
            assert_eq!(
                estimator.count_bytes_until(&vec![b'x'; 513], &mut || false),
                None,
                "{encoding}: no provable cut"
            );
        }
    }
}
