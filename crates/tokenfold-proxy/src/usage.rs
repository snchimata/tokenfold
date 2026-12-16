use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokenfold_core::stats::{LedgerRecord, LedgerStore};
use tokenfold_core::{measurement::ProviderUsage, safety::parse_unambiguous_json};

#[derive(Default)]
pub(crate) struct PendingTurns(Mutex<VecDeque<(Instant, String, LedgerRecord)>>);

impl PendingTurns {
    pub fn register(&self, record: LedgerRecord) -> Option<String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).ok()?;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        let mut pending = self.0.lock().ok()?;
        if pending.len() == 1024 {
            pending.pop_front();
        }
        pending.push_back((Instant::now(), id.clone(), record));
        Some(id)
    }

    pub fn reset_ledger(&self, store: &LedgerStore) -> Option<usize> {
        let mut pending = self.0.try_lock().ok()?;
        let removed = store.reset().ok()?;
        pending.clear();
        Some(removed)
    }

    pub fn take(&self, id: &str) -> Option<LedgerRecord> {
        let mut pending = self.0.lock().ok()?;
        let index = pending.iter().position(|(_, key, _)| key == id)?;
        let (created, _, record) = pending.remove(index)?;
        (created.elapsed() < Duration::from_secs(900)).then_some(record)
    }
}

pub(crate) fn parse(body: &[u8]) -> Option<(String, ProviderUsage)> {
    let mut request = parse_unambiguous_json(body).ok()?;
    let fields = request.as_object_mut()?;
    let raw = fields.remove("provider_usage")?;
    let id = fields.get("turn_id")?.as_str()?;
    if fields.len() != 1
        || id.len() != 32
        || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }

    // Stored events tolerate future fields; this write endpoint accepts only known counters.
    for (key, count) in raw.as_object()? {
        if !matches!(
            key.as_str(),
            "prompt_tokens"
                | "completion_tokens"
                | "total_tokens"
                | "cache_read_tokens"
                | "cache_write_tokens"
                | "cache_write_1h_tokens"
                | "reasoning_tokens"
        ) || (!count.is_null() && count.as_u64()? > 1_000_000_000)
        {
            return None;
        }
    }
    let usage: ProviderUsage = serde_json::from_value(raw).ok()?;
    if usage == ProviderUsage::default()
        || matches!((usage.cache_write_1h_tokens, usage.cache_write_tokens), (Some(hour), Some(all)) if hour > all)
    {
        return None;
    }
    // Cache and reasoning may overlap input and output; a provider total can include extras.
    if let Some(total) = usage.total_tokens {
        let input = usage
            .prompt_tokens
            .max(usage.cache_read_tokens)
            .max(usage.cache_write_tokens)
            .max(usage.cache_write_1h_tokens);
        let output = usage.completion_tokens.max(usage.reasoning_tokens);
        if input.unwrap_or_default() + output.unwrap_or_default() > total {
            return None;
        }
    }
    Some((id.to_owned(), usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_turns_are_bounded_and_expire() {
        let turns = PendingTurns::default();
        let first = turns.register(LedgerRecord::default()).unwrap();
        for _ in 0..1024 {
            turns.register(LedgerRecord::default()).unwrap();
        }
        assert!(turns.take(&first).is_none());
        let last = turns.register(LedgerRecord::default()).unwrap();
        turns.0.lock().unwrap().back_mut().unwrap().0 -= Duration::from_secs(901);
        assert!(turns.take(&last).is_none());
    }

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn request(usage: &str) -> String {
        format!(r#"{{"turn_id":"{ID}","provider_usage":{usage}}}"#)
    }

    #[test]
    fn accepts_partial_and_overlapping_provider_counts() {
        for usage in [
            r#"{"total_tokens":0,"prompt_tokens":null}"#,
            r#"{"cache_write_tokens":3,"cache_write_1h_tokens":2}"#,
            r#"{"prompt_tokens":10,"cache_read_tokens":9,"completion_tokens":2,"reasoning_tokens":1,"total_tokens":12}"#,
            r#"{"prompt_tokens":10,"completion_tokens":2,"reasoning_tokens":3,"total_tokens":15}"#,
        ] {
            let (id, parsed) = parse(request(usage).as_bytes()).unwrap();
            assert_eq!(id, ID);
            assert_eq!(
                parsed,
                serde_json::from_str::<ProviderUsage>(usage).unwrap()
            );
        }
    }

    #[test]
    fn rejects_ambiguous_or_inconsistent_usage() {
        for usage in [
            "{}",
            r#"{"prompt_tokens":null}"#,
            r#"{"total_tokens":1,"other":0}"#,
            r#"{"total_tokens":1,"total_tokens":1}"#,
            r#"{"total_tokens":-1}"#,
            r#"{"total_tokens":1.5}"#,
            r#"{"total_tokens":1000000001}"#,
            r#"{"cache_write_tokens":2,"cache_write_1h_tokens":3}"#,
            r#"{"prompt_tokens":10,"completion_tokens":2,"total_tokens":11}"#,
        ] {
            assert!(parse(request(usage).as_bytes()).is_none(), "{usage}");
        }
        let body = request(r#"{"total_tokens":1}"#);
        for bad in [
            body.replace(ID, "a"),
            body.replace(ID, &ID.to_uppercase()),
            body.replacen('{', r#"{"extra":1,"#, 1),
        ] {
            assert!(parse(bad.as_bytes()).is_none());
        }
    }
}
