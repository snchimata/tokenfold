use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CAPACITY: usize = 4096;
const WINDOW: Duration = Duration::from_secs(60);

struct Window {
    start: Instant,
    requests: u64,
    tokens: u64,
}

#[derive(Default)]
pub(crate) struct RateLimit {
    rpm: Option<u64>,
    tpm: Option<u64>,
    windows: Mutex<HashMap<String, Window>>,
}

impl RateLimit {
    pub fn new(rpm: Option<u64>, tpm: Option<u64>) -> Self {
        Self {
            rpm,
            tpm,
            ..Self::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.rpm.is_some() || self.tpm.is_some()
    }

    pub fn admit(&self, key: String, tokens: u64) -> Result<(), u64> {
        self.admit_at(key, tokens, Instant::now())
    }

    fn admit_at(&self, key: String, tokens: u64, now: Instant) -> Result<(), u64> {
        if self.tpm.is_some_and(|limit| tokens > limit) {
            return Err(60);
        }
        let mut windows = self.windows.lock().map_err(|_| 60u64)?;
        if windows.len() == CAPACITY && !windows.contains_key(&key) {
            // Never evict an active credential to admit a new one.
            windows.retain(|_, window| now.duration_since(window.start) < WINDOW);
            if windows.len() == CAPACITY {
                return Err(60);
            }
        }
        let fresh = || Window {
            start: now,
            requests: 0,
            tokens: 0,
        };
        let window = windows.entry(key).or_insert_with(fresh);
        let elapsed = now.duration_since(window.start);
        if elapsed >= WINDOW {
            *window = fresh();
        }
        if self.rpm.is_some_and(|limit| window.requests >= limit)
            || self.tpm.is_some_and(|limit| tokens > limit - window.tokens)
        {
            return Err(60 - elapsed.as_secs());
        }
        window.requests = window.requests.saturating_add(1);
        window.tokens = window.tokens.saturating_add(tokens);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_charge_together_and_refusals_do_not_extend_windows() {
        let limit = RateLimit::new(Some(2), Some(10));
        let start = Instant::now();
        let charge =
            |ms, tokens| limit.admit_at("a".into(), tokens, start + Duration::from_millis(ms));
        assert_eq!(charge(0, 9), Ok(()));
        assert_eq!(charge(500, 2), Err(60));
        assert_eq!(charge(1000, 1), Ok(()));
        assert_eq!(charge(59999, 0), Err(1));
        assert_eq!(charge(60000, 10), Ok(()));
        assert_eq!(charge(120000, 11), Err(60));
        assert_eq!(charge(120000, 10), Ok(()));
    }

    #[test]
    fn full_table_preserves_live_limits_until_expiry() {
        let limit = RateLimit::new(Some(1), None);
        let now = Instant::now();
        for i in 0..CAPACITY {
            limit.admit_at(i.to_string(), 0, now).unwrap();
        }
        assert_eq!(limit.admit_at("new".into(), 0, now), Err(60));
        assert_eq!(limit.admit_at("0".into(), 0, now), Err(60));
        assert_eq!(limit.admit_at("new".into(), 0, now + WINDOW), Ok(()));
    }
}
