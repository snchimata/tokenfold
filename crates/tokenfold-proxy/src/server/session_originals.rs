//! In-memory grants, not a second store. A caller-supplied session ID alone is never authority.
use super::*;
use std::collections::VecDeque;

const SESSIONS: usize = 128;
const ORIGINALS: usize = 64;

struct Session {
    scope: String,
    hashes: VecDeque<(String, Instant)>,
}

pub(crate) struct Expansions {
    budget: usize,
    sessions: Mutex<VecDeque<Session>>,
}

pub(super) fn scope(
    headers: &[Header],
    uri: &Uri,
    route: &str,
    route_scope: Option<&str>,
    model: &str,
) -> Option<String> {
    let id = single_policy_header(headers, "x-tokenfold-session-id").ok()??;
    if id.trim().is_empty()
        || id.len() > 256
        || id.chars().any(char::is_control)
        || model.trim().is_empty()
        || !single_policy_header(headers, "x-tokenfold-store-originals")
            .ok()??
            .eq_ignore_ascii_case("true")
        || !unsigned_body(headers)
        || header_value(headers, "idempotency-key").is_some()
    {
        return None;
    }
    let namespace = single_policy_header(headers, "x-tokenfold-retrieve-store")
        .ok()?
        .unwrap_or("default");
    let credentials = lineage_credential_scope(headers)?;
    let bytes = serde_json::to_vec(&(
        "expansion:1",
        uri.to_string(),
        route,
        model,
        credentials,
        id,
        namespace,
    ))
    .ok()?;
    Some(scoped_provider_hash(bytes, route_scope))
}

impl Expansions {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            budget,
            sessions: Mutex::default(),
        }
    }

    pub(super) fn remember(&self, scope: String, hashes: Vec<String>, expires: Instant) {
        if hashes.is_empty() || expires <= Instant::now() {
            return;
        }
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        let mut session = sessions
            .iter()
            .position(|s| s.scope == scope)
            .and_then(|i| sessions.remove(i))
            .unwrap_or_else(|| Session {
                scope,
                hashes: VecDeque::new(),
            });
        for hash in hashes.into_iter().take(ORIGINALS) {
            session.hashes.retain(|(h, _)| h != &hash);
            session.hashes.push_back((hash, expires));
        }
        while session.hashes.len() > ORIGINALS {
            session.hashes.pop_front();
        }
        sessions.push_back(session);
        if sessions.len() > SESSIONS {
            sessions.pop_front();
        }
    }

    pub(super) fn expand(
        &self,
        config: &ProxyConfig,
        scope: &str,
        namespace: &str,
        format: AdapterFormat,
        body: &[u8],
        expired: impl Fn() -> bool,
    ) -> Option<Vec<u8>> {
        let hashes = self
            .sessions
            .lock()
            .ok()?
            .iter()
            .find(|s| s.scope == scope)?
            .hashes
            .clone();
        if expired() || !crate::expansion::eligible(format, body) {
            return None;
        }
        let allowed = authorized_namespaces_from_env();
        let mut remaining = max_restore_bytes_from_env()
            .unwrap_or(usize::MAX)
            .min(256 * 1024);
        let mut originals = Vec::new();
        let mut earliest = None;
        for (hash, expiry) in hashes.into_iter().rev() {
            if expired() {
                return None;
            }
            if expiry <= Instant::now() {
                continue;
            }
            let outcome = config.retrieval_store.retrieve_with_metadata_authorized(
                &hash,
                namespace,
                &allowed,
                Some(remaining),
            );
            config.retrieval_activity.record_outcome(&outcome);
            if let RetrievalOutcome::Found(entry) = outcome {
                remaining = remaining.checked_sub(entry.bytes.len())?;
                if hex_sha256(&entry.bytes) != hash || contains_secret(&entry.bytes) {
                    continue;
                }
                if let Ok(text) = String::from_utf8(entry.bytes) {
                    originals.push(text);
                    earliest = Some(earliest.unwrap_or(expiry).min(expiry));
                }
            }
            if remaining == 0 {
                break;
            }
        }
        let until = earliest?;
        if expired() {
            return None;
        }
        crate::expansion::expand(
            format,
            body,
            originals,
            self.budget,
            config.max_body_bytes.min(config.max_compress_bytes),
        )
        .filter(|_| !expired() && Instant::now() < until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_scopes_reject_ambiguous_consent_and_separate_model_and_destination() {
        let uri: Uri = "https://provider.invalid/v1/messages".parse().unwrap();
        let headers = [
            Header::from_bytes("Authorization", "Bearer test").unwrap(),
            Header::from_bytes("X-TokenFold-Session-Id", "example").unwrap(),
            Header::from_bytes("X-TokenFold-Store-Originals", "true").unwrap(),
        ];
        let key = |h: &[Header], u: &Uri, model: &str, route_scope: Option<&str>| {
            scope(h, u, "/v1/messages", route_scope, model)
        };
        let grant = key(&headers, &uri, "m", None).unwrap();
        assert!(key(&headers[1..], &uri, "m", None).is_none());
        for h in &headers {
            let mut duplicate = headers.to_vec();
            duplicate.push(h.clone());
            assert!(key(&duplicate, &uri, "m", None).is_none());
        }
        assert_ne!(grant, key(&headers, &uri, "other", None).unwrap());
        assert_ne!(grant, key(&headers, &uri, "m", Some("route-two")).unwrap());
        let other = "https://other.invalid/v1/messages".parse().unwrap();
        assert_ne!(grant, key(&headers, &other, "m", None).unwrap());
    }

    #[test]
    fn expansion_grants_bound_memory_and_do_not_extend_expired_authority() {
        let index = Expansions::new(1024);
        let expiry = Instant::now() + Duration::from_secs(60);
        index.remember("expired".into(), vec!["value".into()], Instant::now());
        assert!(index.sessions.lock().unwrap().is_empty());
        for n in 0..=SESSIONS {
            index.remember(n.to_string(), vec!["old".into()], expiry);
        }
        index.remember(
            "1".into(),
            (0..=ORIGINALS).map(|i| i.to_string()).collect(),
            expiry,
        );
        let sessions = index.sessions.lock().unwrap();
        assert_eq!(sessions.len(), SESSIONS);
        assert!(sessions.iter().all(|s| s.scope != "0"));
        assert_eq!(sessions.back().unwrap().hashes.len(), ORIGINALS);
    }
}
