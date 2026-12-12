//! Bounded, passive observations of provider rate-limit response headers.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};
use ureq::http::HeaderMap;

const MAX_SCOPES: usize = 64;
const TTL: Duration = Duration::from_secs(300);
const MAX_JSON_INTEGER: u64 = (1 << 53) - 1;
const MAX_RESET_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Family {
    Anthropic,
    OpenAi,
}

#[derive(Clone, Default, Serialize)]
struct Meter {
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_after_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_at: Option<String>,
}

#[derive(Clone, Serialize)]
struct Snapshot {
    family: Family,
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<Meter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Meter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_tokens: Option<Meter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_tokens: Option<Meter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_tokens: Option<Meter>,
}

type Entries = BTreeMap<(Family, String), (Instant, Snapshot)>;

#[derive(Default)]
pub(crate) struct Quota(Mutex<Entries>);

impl Quota {
    /// Read terminal upstream headers, never a response body. Scope is hashed and never rendered.
    pub(crate) fn observe(
        &self,
        family: Family,
        headers: &HeaderMap,
        now: Instant,
        scope: impl FnOnce() -> Option<String>,
    ) {
        let Some(snapshot) = Snapshot::from_headers(headers, family) else {
            return;
        };
        let Some(scope) = scope() else { return };
        let key = (snapshot.family, scope);
        let mut entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
        entries.retain(|_, (at, _)| now.saturating_duration_since(*at) < TTL);
        if entries.get(&key).is_some_and(|(at, _)| *at > now) {
            return;
        }
        if entries.len() == MAX_SCOPES
            && !entries.contains_key(&key)
            && let Some((oldest, (oldest_at, _))) = entries.iter().min_by_key(|(_, (at, _))| *at)
        {
            if now < *oldest_at {
                return;
            }
            let oldest = oldest.clone();
            entries.remove(&oldest);
        }
        entries.insert(key, (now, snapshot));
    }

    fn live(&self, now: Instant) -> Vec<(Instant, Snapshot)> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .filter(|(at, _)| now.saturating_duration_since(*at) < TTL)
            .cloned()
            .collect()
    }

    pub(crate) fn report(&self, now: Instant) -> Value {
        let mut live = self.live(now);
        live.sort_by_key(|(at, snapshot)| (snapshot.family, std::cmp::Reverse(*at)));
        let snapshots: Vec<_> = live
            .into_iter()
            .map(|(at, snapshot)| {
                let mut row =
                    serde_json::to_value(snapshot).expect("quota fields are JSON-compatible");
                row["age_seconds"] = now.saturating_duration_since(at).as_secs().into();
                row
            })
            .collect();
        json!({"snapshots": snapshots})
    }

    pub(crate) fn summary(&self, now: Instant) -> Value {
        let (mut anthropic, mut openai) = (0, 0);
        let entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
        for (at, snapshot) in entries.values() {
            if now.saturating_duration_since(*at) >= TTL {
                continue;
            }
            match snapshot.family {
                Family::Anthropic => anthropic += 1,
                Family::OpenAi => openai += 1,
            }
        }
        json!({"snapshots": anthropic + openai, "by_family": {"anthropic": anthropic, "openai": openai}})
    }
}

impl Snapshot {
    fn from_headers(headers: &HeaderMap, family: Family) -> Option<Self> {
        let openai = headers
            .keys()
            .any(|key| key.as_str().starts_with("x-ratelimit-"));
        let anthropic = headers
            .keys()
            .any(|key| key.as_str().starts_with("anthropic-ratelimit-"));
        if !matches!(
            (family, openai, anthropic),
            (Family::OpenAi, true, false) | (Family::Anthropic, false, true)
        ) {
            return None;
        }
        let meter = |name| Meter::from_headers(headers, family, name);
        let snapshot = Self {
            family,
            requests: meter("requests"),
            tokens: meter("tokens"),
            project_tokens: (family == Family::OpenAi)
                .then(|| meter("project-tokens"))
                .flatten(),
            input_tokens: (family == Family::Anthropic)
                .then(|| meter("input-tokens"))
                .flatten(),
            output_tokens: (family == Family::Anthropic)
                .then(|| meter("output-tokens"))
                .flatten(),
        };
        (snapshot.requests.is_some()
            || snapshot.tokens.is_some()
            || snapshot.project_tokens.is_some()
            || snapshot.input_tokens.is_some()
            || snapshot.output_tokens.is_some())
        .then_some(snapshot)
    }
}

impl Meter {
    fn from_headers(headers: &HeaderMap, family: Family, name: &str) -> Option<Self> {
        let get = |field| {
            let name = match family {
                Family::OpenAi => format!("x-ratelimit-{field}-{name}"),
                Family::Anthropic => format!("anthropic-ratelimit-{name}-{field}"),
            };
            let mut values = headers.get_all(name.as_str()).iter();
            let value = values.next()?.to_str().ok()?;
            values.next().is_none().then_some(value)
        };
        let limit = get("limit").and_then(decimal);
        let remaining = get("remaining")
            .and_then(decimal)
            .filter(|&remaining| limit.is_none_or(|limit| remaining <= limit));
        let (reset_after_ms, reset_at) = match family {
            Family::OpenAi => (get("reset").and_then(openai_reset), None),
            Family::Anthropic => (
                None,
                get("reset")
                    .filter(|value| canonical_utc(value))
                    .map(str::to_owned),
            ),
        };
        (limit.is_some() || remaining.is_some() || reset_after_ms.is_some() || reset_at.is_some())
            .then_some(Self {
                limit,
                remaining,
                reset_after_ms,
                reset_at,
            })
    }
}

fn decimal(value: &str) -> Option<u64> {
    if value.is_empty() || value.len() > 20 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value
        .parse::<u64>()
        .ok()
        .filter(|&number| number <= MAX_JSON_INTEGER)
}

fn openai_reset(mut value: &str) -> Option<u64> {
    if value.is_empty() || value.len() > 32 {
        return None;
    }
    let (mut total, mut previous) = (0_u64, 6);
    while !value.is_empty() {
        let digits = value.bytes().take_while(u8::is_ascii_digit).count();
        let (digits, rest) = value.split_at(digits);
        let number = decimal(digits)?;
        let mut fraction = 0;
        let (rank, factor, rest) = if let Some(tail) = rest.strip_prefix('.') {
            let (digits, unit) = tail.split_once('s')?;
            if digits.len() > 3 || !unit.is_empty() {
                return None;
            }
            fraction = decimal(digits)? * 10_u64.pow((3 - digits.len()) as u32);
            (2, 1000, unit)
        } else {
            [
                ("ms", 1, 1),
                ("s", 2, 1_000),
                ("m", 3, 60_000),
                ("h", 4, 3_600_000),
                ("d", 5, 86_400_000),
            ]
            .into_iter()
            .find_map(|(unit, rank, factor)| Some((rank, factor, rest.strip_prefix(unit)?)))?
        };
        if rank >= previous {
            return None;
        }
        previous = rank;
        total = total.checked_add(number.checked_mul(factor)?.checked_add(fraction)?)?;
        value = rest;
    }
    (total <= MAX_RESET_MS).then_some(total)
}

fn canonical_utc(value: &str) -> bool {
    fn valid(value: &str) -> Option<()> {
        let value = value.strip_suffix('Z')?;
        if !value.is_ascii()
            || value.len() < 19
            || value.len() > 29
            || [4, 7, 10, 13, 16].map(|at| value.as_bytes()[at]) != *b"--T::"
        {
            return None;
        }
        let year = decimal(&value[0..4])?;
        let month = usize::try_from(decimal(&value[5..7])?).ok()?;
        let day = decimal(&value[8..10])?;
        let hour = decimal(&value[11..13])?;
        let minute = decimal(&value[14..16])?;
        let second = decimal(&value[17..19])?;
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let month_days = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        if year == 0
            || day == 0
            || day > *month_days.get(month.checked_sub(1)?)?
            || hour > 23
            || minute > 59
            || second > 59
        {
            return None;
        }
        if value.len() > 19 {
            decimal(value[19..].strip_prefix('.')?)?;
        }
        Some(())
    }
    valid(value).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_bounds_scope_count_and_retains_only_latest_live_snapshot() {
        let quota = Quota::default();
        let start = Instant::now();
        let observe = |scope: usize, value: usize, at| {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-ratelimit-remaining-requests",
                value.to_string().parse().unwrap(),
            );
            quota.observe(Family::OpenAi, &headers, at, || Some(scope.to_string()));
        };
        for scope in 0..=MAX_SCOPES {
            observe(scope, scope, start + Duration::from_millis(scope as u64));
        }
        observe(MAX_SCOPES, 999, start); // A worker completed the old observation late.
        observe(MAX_SCOPES + 1, 999, start); // Also older than every resident entry.
        let end = start + Duration::from_millis(MAX_SCOPES as u64);
        let report = quota.report(end);
        let rows = report["snapshots"].as_array().unwrap();
        assert_eq!(rows.len(), MAX_SCOPES);
        assert_eq!(rows.first().unwrap()["requests"]["remaining"], MAX_SCOPES);
        assert_eq!(rows.last().unwrap()["requests"]["remaining"], 1);
        observe(MAX_SCOPES, 0, end + Duration::from_millis(1));
        let last = end + Duration::from_millis(1) + TTL;
        assert_eq!(
            quota.report(last - Duration::from_millis(1))["snapshots"][0]["requests"]["remaining"],
            0
        );
        assert_eq!(quota.report(last)["snapshots"], json!([]));
        assert_eq!(quota.summary(last)["snapshots"], 0);
    }

    #[test]
    fn quota_accepts_only_bounded_typed_resets_and_one_family() {
        assert_eq!(openai_reset("1h6m0s"), Some(3_960_000));
        assert_eq!(openai_reset("1.125s"), Some(1125));
        for invalid in ["1s1m", "1.1234s", "-1s", "1seconds", "31d", "1h<script>"] {
            assert_eq!(openai_reset(invalid), None);
        }
        assert!(canonical_utc("2024-02-29T23:59:59.123456789Z"));
        for invalid in [
            "2023-02-29T23:59:59Z",
            "2024-06-31T23:59:59Z",
            "2024-06-30T23:59:59+00:00",
            "2024-06-30T24:00:00Z",
        ] {
            assert!(!canonical_utc(invalid));
        }
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-limit-requests", "0".parse().unwrap());
        assert!(Snapshot::from_headers(&headers, Family::Anthropic).is_none());
        headers.insert("anthropic-ratelimit-requests-limit", "1".parse().unwrap());
        assert!(Snapshot::from_headers(&headers, Family::OpenAi).is_none());
    }
}
