//! Bounded, process-local response reuse. No raw request, URI or credential is retained.
mod eligible;

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tiny_http::{Header, Response, StatusCode};
use tokenfold_core::{
    retrieval_store::contains_inline_marker_checked, safety::parse_unambiguous_json,
    transforms::redaction::contains_secret,
};

use crate::server::BodyReader;

const SLOTS: usize = 64;
const MAX_BYTES: usize = 256 * 1024;
const TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct Cache(Mutex<VecDeque<Entry>>);

struct Entry {
    key: [u8; 32],
    inserted: Instant,
    content_type: Header,
    body: Arc<[u8]>,
}

pub(crate) struct Lookup<'a> {
    cache: &'a Cache,
    key: [u8; 32],
}

// Length frames prevent collisions between adjacent fields, including repeated headers.
fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn headers(hash: &mut Sha256, headers: &[Header]) {
    hash.update((headers.len() as u64).to_be_bytes());
    for h in headers {
        field(hash, h.field.as_str().as_bytes());
        field(hash, h.value.as_bytes());
    }
}

pub(crate) fn request(path: &str, inbound: &[Header], body: &[u8]) -> Option<Sha256> {
    if body.len() > MAX_BYTES
        || inbound.iter().any(|h| {
            matches!(
                h.field.as_str().as_str().to_ascii_lowercase().as_str(),
                "cache-control"
                    | "pragma"
                    | "cookie"
                    | "idempotency-key"
                    | "range"
                    | "if-match"
                    | "if-none-match"
                    | "if-modified-since"
                    | "if-unmodified-since"
            )
        })
    {
        return None;
    }
    let json = parse_unambiguous_json(body).ok()?;
    let fields = json.as_object()?;
    if !fields
        .get("stream")
        .is_none_or(|s| s.as_bool() == Some(false))
        || [
            "tools",
            "functions",
            "previous_response_id",
            "conversation",
            "background",
            "session_id",
        ]
        .iter()
        .any(|k| fields.contains_key(*k))
        || !eligible::safe_fields(&json)
        || contains_secret(body)
        || contains_inline_marker_checked(body, || false) != Some(false)
    {
        return None;
    }
    let mut hash = Sha256::new();
    field(&mut hash, path.as_bytes());
    headers(&mut hash, inbound);
    field(&mut hash, body);
    Some(hash)
}

impl Cache {
    pub(crate) fn lookup(
        &self,
        mut hash: Sha256,
        uri: &str,
        effective: &[Header],
        body: &[u8],
        digest: &str,
    ) -> Lookup<'_> {
        field(&mut hash, uri.as_bytes());
        headers(&mut hash, effective);
        field(&mut hash, body);
        field(&mut hash, digest.as_bytes());
        Lookup {
            cache: self,
            key: hash.finalize().into(),
        }
    }
}

impl Lookup<'_> {
    pub(crate) fn hit(&self) -> Option<Response<BodyReader>> {
        let mut entries = self.cache.0.lock().ok()?;
        while entries
            .front()
            .is_some_and(|entry| entry.inserted.elapsed() >= TTL)
        {
            entries.pop_front();
        }
        let entry = entries.iter().find(|item| item.key == self.key)?;
        Some(Response::new(
            StatusCode(200),
            vec![
                entry.content_type.clone(),
                Header::from_bytes("X-TokenFold-Response-Cache", "hit").unwrap(),
                Header::from_bytes("Cache-Control", "no-store").unwrap(),
            ],
            Box::new(Cursor::new(Arc::clone(&entry.body))) as BodyReader,
            Some(entry.body.len()),
            None,
        ))
    }

    pub(crate) fn store(self, headers: &ureq::http::HeaderMap, bytes: &[u8]) {
        if bytes.len() > MAX_BYTES || !eligible::response(headers, bytes) {
            return;
        }
        let Some(content_type) = headers
            .get("content-type")
            .filter(|v| v.len() <= 256)
            .and_then(|v| Header::from_bytes("Content-Type", v.as_bytes()).ok())
        else {
            return;
        };
        let Ok(mut entries) = self.cache.0.lock() else {
            return;
        };
        entries.retain(|entry| entry.key != self.key);
        if entries.len() >= SLOTS {
            entries.pop_front();
        }
        entries.push_back(Entry {
            key: self.key,
            inserted: Instant::now(),
            content_type,
            body: Arc::from(bytes),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_partition_and_expiry() {
        let cache = Cache::default();
        let key = |uri: &str, body: &[u8]| {
            cache.lookup(
                request("/v1/messages", &[], b"{}").unwrap(),
                uri,
                &[],
                body,
                "policy",
            )
        };
        let mut headers = ureq::http::HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        let reply = br#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
        key("https://one/v1/messages", b"{}").store(&headers, reply);
        assert!(key("https://one/v1/messages", b"{}").hit().is_some());
        assert!(key("https://two/v1/messages", b"{}").hit().is_none());
        assert!(key("https://one/v1/messages?q=1", b"{}").hit().is_none());
        assert!(key("https://one/v1/messages", b"{ }").hit().is_none());
        cache.0.lock().unwrap().front_mut().unwrap().inserted -= TTL;
        assert!(key("https://one/v1/messages", b"{}").hit().is_none());
    }
}
