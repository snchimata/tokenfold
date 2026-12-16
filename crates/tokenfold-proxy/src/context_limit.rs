//! Advisory Anthropic input limits learned from a complete, bounded upstream error.

use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tiny_http::Header;

const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_INSPECTED_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_LIMITS: usize = 256;
const TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Default, Clone)]
pub(crate) struct Limits(Arc<Mutex<HashMap<String, (usize, Instant)>>>);

impl Limits {
    pub(crate) fn get(&self, key: &str) -> Option<usize> {
        let limits = self.0.lock().ok()?;
        let &(limit, learned) = limits.get(key)?;
        (learned.elapsed() < TTL).then_some(limit)
    }

    fn record(&self, key: String, limit: usize, now: Instant) {
        let Ok(mut limits) = self.0.lock() else {
            return;
        };
        if limits.get(&key).is_some_and(|(_, learned)| *learned > now) {
            return;
        }
        limits.retain(|_, (_, learned)| now.saturating_duration_since(*learned) < TTL);
        if limits.len() >= MAX_LIMITS
            && !limits.contains_key(&key)
            && let Some(oldest) = limits
                .iter()
                .min_by_key(|(_, (_, learned))| *learned)
                .map(|(key, _)| key.clone())
        {
            limits.remove(&oldest);
        }
        limits.insert(key, (limit, now));
    }

    pub(crate) fn probe(&self, key: String) -> Probe {
        Probe {
            limits: self.clone(),
            key,
        }
    }
}

pub(crate) fn warning(estimated_input: usize, limit: usize, learned: bool) -> Option<Header> {
    if estimated_input < limit - limit / 10 {
        return None;
    }
    let source = if learned { "provider" } else { "registry" };
    Header::from_bytes(
        "X-TokenFold-Context-Warning",
        format!("estimated-input={estimated_input}; limit={limit}; source={source}"),
    )
    .ok()
}

pub(crate) fn request_model(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct RequestModel<'a> {
        #[serde(borrow)]
        model: &'a serde_json::value::RawValue,
        #[serde(borrow)]
        messages: &'a serde_json::value::RawValue,
    }
    if body.len() > MAX_INSPECTED_REQUEST_BYTES
        || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
    {
        return None;
    }
    // Borrow the messages value rather than materializing long requests or accepting duplicate model keys.
    let request: RequestModel<'_> = serde_json::from_slice(body).ok()?;
    let items = request.messages.get().strip_prefix('[')?.trim_start();
    if items.starts_with(']') || request.model.get().len() > 6 * 128 + 2 {
        return None;
    }
    serde_json::from_str(request.model.get()).ok()
}

fn parse_limit(body: &[u8]) -> Option<usize> {
    let value = tokenfold_core::safety::parse_unambiguous_json(body).ok()?;
    let error = value.get("error")?;
    if value.get("type")?.as_str()? != "error"
        || error.get("type")?.as_str()? != "invalid_request_error"
    {
        return None;
    }
    let (input, limit) = error
        .get("message")?
        .as_str()?
        .strip_prefix("prompt is too long: ")?
        .strip_suffix(" maximum")?
        .split_once(" tokens > ")?;
    let parse = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<usize>().ok())
            .flatten()
    };
    let (input, limit) = (parse(input)?, parse(limit)?);
    (limit > 0 && input > limit).then_some(limit)
}

pub(crate) struct Probe {
    limits: Limits,
    key: String,
}

pub(crate) fn observe<R: Read>(inner: R, len: Option<usize>, probe: Option<Probe>) -> impl Read {
    Observed {
        inner,
        probe: probe
            .filter(|_| len.is_none_or(|n| n <= MAX_ERROR_BYTES))
            .map(|probe| (probe, Vec::new())),
    }
}

struct Observed<R> {
    inner: R,
    probe: Option<(Probe, Vec<u8>)>,
}

impl<R: Read> Read for Observed<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let result = self.inner.read(out);
        match result {
            Ok(0) => {
                if let Some((probe, body)) = self.probe.take()
                    && let Some(limit) = parse_limit(&body)
                {
                    probe.limits.record(probe.key, limit, Instant::now());
                }
            }
            Ok(n) => {
                if let Some((_, body)) = &mut self.probe {
                    if n <= MAX_ERROR_BYTES - body.len() {
                        body.extend_from_slice(&out[..n]);
                    } else {
                        self.probe = None;
                    }
                }
            }
            Err(ref error) if error.kind() != io::ErrorKind::Interrupted => self.probe = None,
            Err(_) => {}
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ERROR: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 201234 tokens > 200000 maximum"}}"#;

    #[test]
    fn learns_only_an_unambiguous_numeric_provider_error() {
        assert_eq!(parse_limit(ERROR.as_bytes()), Some(200_000));
        for raw in [
            ERROR.replace("201234", "200000"),
            ERROR.replace("200000", "0"),
            ERROR.replace("200000", "+200000"),
            ERROR.replace(" maximum", " maximum!"),
            ERROR.replace("invalid_request_error", "authentication_error"),
            ERROR.replace("\"message\":", "\"message\":\"other\",\"message\":"),
        ] {
            assert_eq!(parse_limit(raw.as_bytes()), None, "{raw}");
        }
        assert_eq!(
            request_model(br#"{"model":"known","messages":[{}]}"#).as_deref(),
            Some("known")
        );
        assert!(request_model(br#"{"model":"other","model":"known","messages":[{}]}"#).is_none());
        assert!(request_model(br#"{"model":"known","messages":[]}"#).is_none());
    }

    #[test]
    fn reading_an_incomplete_or_oversized_error_never_learns() {
        struct Truncated;
        impl Read for Truncated {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::UnexpectedEof.into())
            }
        }
        let cache = Limits::default();
        let mut bytes = Vec::new();
        let mut partial = observe(
            ERROR.as_bytes().chain(Truncated),
            None,
            Some(cache.probe("truncated".into())),
        );
        assert_eq!(
            partial.read_to_end(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(bytes, ERROR.as_bytes());
        assert_eq!(cache.get("truncated"), None);

        let oversized = format!("{ERROR}{}", " ".repeat(MAX_ERROR_BYTES));
        bytes.clear();
        observe(oversized.as_bytes(), None, Some(cache.probe("over".into())))
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, oversized.as_bytes());
        assert_eq!(cache.get("over"), None);
    }

    #[test]
    fn learned_limits_expire_and_have_a_fixed_entry_cap() {
        let cache = Limits::default();
        let now = Instant::now();
        cache.record("expired".into(), 200_000, now - TTL);
        assert_eq!(cache.get("expired"), None);
        cache.record("oldest".into(), 100, now - Duration::from_secs(1));
        for index in 0..MAX_LIMITS {
            cache.record(index.to_string(), index + 1, now);
        }
        assert_eq!(cache.get("oldest"), None);
        assert_eq!(cache.get("42"), Some(43));
        cache.record("42".into(), 19, now - Duration::from_secs(1));
        assert_eq!(cache.get("42"), Some(43));
        assert_eq!(cache.0.lock().unwrap().len(), MAX_LIMITS);
    }
}
