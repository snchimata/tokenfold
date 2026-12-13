use std::io::Read;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::Path;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tiny_http::Header;
use ureq::http::uri::{Authority, PathAndQuery};

const TOKEN_HEADER: &str = "X-TokenFold-Proxy-Token";
const MAX_TOKEN_BYTES: usize = 1024;

pub struct Admission {
    allowed_hosts: Vec<Authority>,
    token: Option<ProxyToken>,
    codex_key: Option<ProxyToken>,
    allow_unauthenticated: bool,
}

impl Admission {
    pub fn load(
        allowed_hosts: &[String],
        token_file: Option<&Path>,
        allow_unauthenticated: bool,
    ) -> Result<Self, &'static str> {
        let allowed_hosts = allowed_hosts
            .iter()
            .map(|value| {
                authority(value).ok_or(
                    "invalid --allowed-host; expected a hostname or address with an optional port",
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            allowed_hosts,
            token: load_token(token_file)?,
            codex_key: None,
            allow_unauthenticated,
        })
    }

    pub fn permits_remote_bind(&self) -> bool {
        self.token.is_some() || self.allow_unauthenticated
    }

    pub fn permits_mcp_listener(&self, bind: SocketAddr) -> bool {
        self.token.is_some() && tcp_loopback(Some(bind))
    }

    pub fn check_mcp(
        &self,
        headers: &[Header],
        peer: Option<SocketAddr>,
    ) -> Result<(), (u16, &'static str)> {
        if !tcp_loopback(peer)
            || !single_header(headers, "Host")
                .ok()
                .flatten()
                .and_then(authority)
                .is_some_and(|host| loopback_host(host.host()))
        {
            return Err((403, "MCP requires loopback TCP and a local Host"));
        }
        if !self.token.as_ref().is_some_and(|token| {
            single_header(headers, TOKEN_HEADER)
                .ok()
                .flatten()
                .is_some_and(|value| token.matches(value.as_bytes()))
        }) {
            return Err((401, "proxy token required"));
        }
        Ok(())
    }

    pub fn authenticate_remote(&self) -> bool {
        self.token.is_some()
    }

    pub fn require_codex_key(&mut self, key: &str) -> Result<(), &'static str> {
        self.codex_key =
            Some(ProxyToken::new(key.trim().as_bytes()).map_err(|_| "invalid CODEX_API_KEY")?);
        Ok(())
    }

    pub fn matches_codex_key(&self, headers: &[Header]) -> bool {
        self.codex_key.as_ref().is_none_or(|key| {
            !headers.iter().any(|header| {
                [
                    "X-Api-Key",
                    "Api-Key",
                    "X-Goog-Api-Key",
                    "Cookie",
                    "ChatGPT-Account-Id",
                ]
                .iter()
                .any(|name| header.field.equiv(name))
            }) && single_header(headers, "Authorization")
                .ok()
                .flatten()
                .and_then(|header| header.split_once(' '))
                .is_some_and(|(scheme, value)| {
                    scheme.eq_ignore_ascii_case("Bearer") && key.matches(value.as_bytes())
                })
        })
    }

    pub fn check(
        &self,
        headers: &[Header],
        peer: Option<SocketAddr>,
        unix_listener: bool,
        path: &str,
    ) -> Result<(), (u16, &'static str)> {
        let host = single_header(headers, "Host")
            .ok()
            .flatten()
            .and_then(authority)
            .filter(|host| {
                loopback_host(host.host())
                    || self.allowed_hosts.iter().any(|allowed| {
                        allowed.host().eq_ignore_ascii_case(host.host())
                            && allowed
                                .port_u16()
                                .is_none_or(|port| host.port_u16() == Some(port))
                    })
            })
            .ok_or((421, "request Host is not allowed"))?;

        let reset = path == "/stats/reset";
        if reset && (unix_listener || !tcp_loopback(peer)) {
            return Err((403, "stats reset is available only on loopback TCP"));
        }
        // Only the listener can establish Unix locality; a TCP request still needs its actual peer.
        let local = match peer {
            Some(peer) => tcp_loopback(Some(peer)),
            None if unix_listener => true,
            None => return Err((401, "TCP peer could not be authenticated")),
        };
        if !local || reset {
            let authenticated = match &self.token {
                Some(token) => single_header(headers, TOKEN_HEADER)
                    .is_ok_and(|value| value.is_some_and(|value| token.matches(value.as_bytes()))),
                None => !reset && self.allow_unauthenticated && path != "/metrics",
            };
            if !authenticated {
                return Err((401, "proxy token required"));
            }
        }
        if control_route(path).is_some() && !same_origin(headers, &host) {
            return Err((403, "control routes require a same-origin request"));
        }
        if matches!(path, "/dashboard" | "/dashboard/style.css" | "/config") && !tcp_loopback(peer)
        {
            return Err((
                403,
                "dashboard and configuration are available only on loopback TCP",
            ));
        }
        if path == "/stats-history" && !tcp_loopback(peer) {
            return Err((403, "stats history is available only on loopback TCP"));
        }
        if path == "/v1/usage" && !tcp_loopback(peer) {
            return Err((403, "usage relay is available only on loopback TCP"));
        }
        if path == "/quota" && !tcp_loopback(peer) {
            return Err((403, "quota is available only on loopback TCP"));
        }
        Ok(())
    }
}

pub(crate) fn tcp_loopback(peer: Option<SocketAddr>) -> bool {
    peer.is_some_and(|peer| peer.ip().to_canonical().is_loopback())
}

struct ProxyToken([u8; 32]);

impl ProxyToken {
    fn new(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.is_empty()
            || bytes.len() > MAX_TOKEN_BYTES
            || !bytes.iter().all(u8::is_ascii_graphic)
        {
            return Err("proxy token must contain 1–1024 visible ASCII characters without spaces");
        }
        Ok(Self(Sha256::digest(bytes).into()))
    }

    fn matches(&self, candidate: &[u8]) -> bool {
        // Equal-size digests keep comparison work independent of the configured token's length.
        let candidate: [u8; 32] = Sha256::digest(candidate).into();
        bool::from(self.0.ct_eq(&candidate))
    }
}

fn load_token(path: Option<&Path>) -> Result<Option<ProxyToken>, &'static str> {
    if let Some(path) = path {
        let file = std::fs::File::open(path).map_err(|_| "could not read --token-file")?;
        let mut bytes = Vec::new();
        file.take((MAX_TOKEN_BYTES + 3) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "could not read --token-file")?;
        if bytes.len() > MAX_TOKEN_BYTES + 2 {
            return Err("--token-file is too long");
        }
        let bytes = bytes
            .strip_suffix(b"\r\n")
            .or_else(|| bytes.strip_suffix(b"\n"))
            .unwrap_or(&bytes);
        return ProxyToken::new(bytes).map(Some);
    }
    match std::env::var("TOKENFOLD_PROXY_TOKEN") {
        Ok(value) => ProxyToken::new(value.as_bytes()).map(Some),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err("invalid TOKENFOLD_PROXY_TOKEN"),
    }
}

fn single_header<'a>(headers: &'a [Header], name: &str) -> Result<Option<&'a str>, ()> {
    let mut fields = headers
        .iter()
        .filter(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name));
    let value = fields.next().map(|header| header.value.as_str());
    if fields.next().is_some() {
        Err(())
    } else {
        Ok(value)
    }
}

fn authority(raw: &str) -> Option<Authority> {
    let authority: Authority = raw.parse().ok()?;
    let host = authority.host();
    let suffix = raw.strip_prefix(host)?;
    if !suffix.is_empty()
        && !suffix.strip_prefix(':').is_some_and(|port| {
            !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && authority.port_u16().is_some()
        })
    {
        return None;
    }
    let valid = if let Some(ip) = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        ip.parse::<Ipv6Addr>().is_ok()
    } else {
        host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    };
    valid.then_some(authority)
}

fn loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.to_canonical().is_loopback())
}

fn same_origin(headers: &[Header], host: &Authority) -> bool {
    let site = single_header(headers, "Sec-Fetch-Site");
    if !matches!(site, Ok(None | Some("same-origin" | "none"))) {
        return false;
    }
    match single_header(headers, "Origin") {
        Ok(None) => true,
        Ok(Some(origin)) => origin
            .strip_prefix("http://")
            .and_then(authority)
            .is_some_and(|origin| {
                origin.host().eq_ignore_ascii_case(host.host())
                    && origin.port_u16().unwrap_or(80) == host.port_u16().unwrap_or(80)
            }),
        Err(()) => false,
    }
}

pub fn control_route(path: &str) -> Option<&'static str> {
    [
        "/livez",
        "/readyz",
        "/health",
        "/v1/compress",
        "/v1/retrieve",
        "/stats",
        "/stats-history",
        "/metrics",
        "/dashboard",
        "/admin",
        "/debug",
        "/cache",
        "/config",
        "/quota",
        "/v1/usage",
        "/mcp",
    ]
    .into_iter()
    .find(|prefix| path_has_prefix(path, prefix))
}

pub fn path_has_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

// PathAndQuery stores its query offset in a u16 and reserves the maximum as a sentinel.
pub const MAX_URI_BYTES: usize = (u16::MAX - 1) as usize;

pub fn request_target(raw: &str) -> Option<PathAndQuery> {
    if raw.len() > MAX_URI_BYTES || !raw.starts_with('/') || raw.contains(['#', '\\']) {
        return None;
    }
    let target: PathAndQuery = raw.parse().ok()?;
    let path = target.path();
    let mut escapes = path.as_bytes().windows(3).filter(|bytes| bytes[0] == b'%');
    if escapes
        .clone()
        .any(|bytes| bytes.eq_ignore_ascii_case(b"%2e") || bytes.eq_ignore_ascii_case(b"%5c"))
    {
        return None;
    }
    // Some upstreams interpret escaped slashes as separators. Validate that interpretation
    // without rewriting encoded resource names on the wire.
    let decoded_slashes = escapes
        .any(|bytes| bytes.eq_ignore_ascii_case(b"%2f"))
        .then(|| path.replace("%2f", "/").replace("%2F", "/"));
    let checked_path = decoded_slashes.as_deref().unwrap_or(path);
    if checked_path.starts_with("//")
        || checked_path
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
    {
        return None;
    }
    Some(target)
}

/// Strip attribution only from forwarding routes, before admission or any route selection.
pub(crate) fn attributed_target(
    raw: &str,
    headers: &[Header],
) -> Option<(PathAndQuery, Option<String>)> {
    let target = request_target(raw)?;
    let header = single_header(headers, "X-TokenFold-Project").ok()?;
    if let Some(prefix) = target.path().strip_prefix("/p/") {
        let (project, _) = prefix.split_once('/')?;
        if header.is_some_and(|value| value != project) {
            return None;
        }
        let id = tokenfold_core::stats::attribution_id(project)?;
        let stripped = request_target(raw.strip_prefix("/p/")?.strip_prefix(project)?)?;
        if path_has_prefix(stripped.path(), "/p") || control_route(stripped.path()).is_some() {
            return None;
        }
        return Some((stripped, Some(id)));
    }
    let id = match header {
        Some(value) => Some(tokenfold_core::stats::attribution_id(value)?),
        None => None,
    };
    Some((target, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_authentication_uses_the_socket_and_dedicated_token_only() {
        let guard = Admission {
            allowed_hosts: vec![authority("proxy.invalid").unwrap()],
            token: Some(ProxyToken::new(b"unit-test-token").unwrap()),
            codex_key: None,
            allow_unauthenticated: true,
        };
        let remote = Some("192.0.2.1:3100".parse().unwrap());
        let mut headers = vec![
            Header::from_bytes("Host", "proxy.invalid:8787").unwrap(),
            Header::from_bytes("Authorization", "unit-test-token").unwrap(),
            Header::from_bytes("X-Forwarded-For", "127.0.0.1").unwrap(),
        ];
        assert_eq!(
            guard
                .check(&headers, remote, false, "/v1/models")
                .unwrap_err()
                .0,
            401
        );
        headers.push(Header::from_bytes(TOKEN_HEADER, "short").unwrap());
        assert_eq!(
            guard
                .check(&headers, remote, false, "/v1/models")
                .unwrap_err()
                .0,
            401
        );
        headers.pop();
        headers.push(Header::from_bytes(TOKEN_HEADER, "unit-test-token").unwrap());
        assert!(guard.check(&headers, remote, false, "/v1/models").is_ok());
        headers.push(Header::from_bytes(TOKEN_HEADER, "unit-test-token").unwrap());
        assert_eq!(
            guard
                .check(&headers, remote, false, "/v1/models")
                .unwrap_err()
                .0,
            401
        );
    }

    #[test]
    fn peerless_requests_are_local_only_on_the_unix_listener() {
        let guard = Admission {
            allowed_hosts: vec![],
            token: None,
            codex_key: None,
            allow_unauthenticated: true,
        };
        let headers = [Header::from_bytes("Host", "localhost").unwrap()];
        assert_eq!(
            guard.check(&headers, None, false, "/livez").unwrap_err().0,
            401
        );
        assert!(guard.check(&headers, None, true, "/livez").is_ok());
        let remote = Some("192.0.2.1:3100".parse().unwrap());
        assert_eq!(
            guard
                .check(&headers, remote, true, "/metrics")
                .unwrap_err()
                .0,
            401
        );
    }

    #[test]
    fn quota_requires_an_actual_loopback_tcp_peer_even_with_the_proxy_token() {
        let guard = Admission {
            allowed_hosts: Vec::new(),
            token: Some(ProxyToken::new(b"quota-test-proxy-token").unwrap()),
            codex_key: None,
            allow_unauthenticated: true,
        };
        let headers = [
            Header::from_bytes("Host", "localhost").unwrap(),
            Header::from_bytes(TOKEN_HEADER, "quota-test-proxy-token").unwrap(),
            Header::from_bytes("X-Forwarded-For", "127.0.0.1").unwrap(),
        ];
        let remote = Some("192.0.2.1:3100".parse().unwrap());
        let local = Some("[::ffff:127.0.0.1]:3100".parse().unwrap());
        assert!(guard.check(&headers, remote, false, "/stats").is_ok());
        for path in [
            "/quota",
            "/v1/usage",
            "/stats-history",
            "/stats/reset",
            "/dashboard",
            "/dashboard/style.css",
            "/config",
        ] {
            assert!(guard.check(&headers, local, false, path).is_ok());
            assert_eq!(
                guard.check(&headers, remote, false, path).unwrap_err().0,
                403
            );
            assert_eq!(guard.check(&headers, None, true, path).unwrap_err().0, 403);
        }
    }

    #[test]
    fn mcp_requires_loopback_bind_peer_host_and_a_configured_token() {
        let mut guard = Admission {
            allowed_hosts: vec![],
            token: None,
            codex_key: None,
            allow_unauthenticated: true,
        };
        let local = "127.0.0.1:0".parse().unwrap();
        let remote = "192.0.2.1:1234".parse().unwrap();
        assert!(!guard.permits_mcp_listener(local));
        guard.token = Some(ProxyToken::new(b"local-only").unwrap());
        assert!(guard.permits_mcp_listener(local));
        assert!(!guard.permits_mcp_listener(remote));
        let mut headers = vec![
            Header::from_bytes("Host", "localhost").unwrap(),
            Header::from_bytes(TOKEN_HEADER, "local-only").unwrap(),
        ];
        assert!(guard.check_mcp(&headers, Some(local)).is_ok());
        assert!(guard.check_mcp(&headers, None).is_err());
        assert!(guard.check_mcp(&headers, Some(remote)).is_err());
        headers[0] = Header::from_bytes("Host", "example.org").unwrap();
        assert!(guard.check_mcp(&headers, Some(local)).is_err());
    }

    #[test]
    fn stats_reset_requires_one_configured_token_even_on_loopback() {
        let mut guard = Admission {
            allowed_hosts: Vec::new(),
            token: None,
            codex_key: None,
            allow_unauthenticated: true,
        };
        let local = Some("127.0.0.1:3100".parse().unwrap());
        let mut headers = vec![Header::from_bytes("Host", "localhost").unwrap()];
        let check = |guard: &Admission, headers: &[Header]| {
            guard
                .check(headers, local, false, "/stats/reset")
                .map_err(|e| e.0)
        };
        let token = || Header::from_bytes(TOKEN_HEADER, "unit-test-token").unwrap();
        headers.push(token());
        assert_eq!(check(&guard, &headers), Err(401));
        guard.token = Some(ProxyToken::new(b"unit-test-token").unwrap());
        assert_eq!(check(&guard, &headers[..1]), Err(401));
        assert_eq!(check(&guard, &headers), Ok(()));
        headers.push(token());
        assert_eq!(check(&guard, &headers), Err(401));
        headers.pop();
        headers.push(Header::from_bytes("Origin", "https://other.invalid").unwrap());
        assert_eq!(check(&guard, &headers), Err(403));
        headers.truncate(1);
        headers.push(Header::from_bytes(TOKEN_HEADER, "wrong").unwrap());
        assert_eq!(check(&guard, &headers), Err(401));
    }

    #[test]
    fn metrics_requires_a_proxy_token_from_non_loopback_even_when_forwarding_is_open() {
        let mut guard = Admission {
            allowed_hosts: vec![authority("proxy.invalid").unwrap()],
            token: None,
            codex_key: None,
            allow_unauthenticated: true,
        };
        let remote = Some("192.0.2.1:3100".parse().unwrap());
        let local = Some("[::ffff:127.0.0.1]:3100".parse().unwrap());
        let mut headers = vec![
            Header::from_bytes("Host", "proxy.invalid:8787").unwrap(),
            Header::from_bytes("X-Forwarded-For", "127.0.0.1").unwrap(),
            Header::from_bytes("Authorization", "Bearer unit-test-token").unwrap(),
        ];
        assert!(guard.check(&headers, remote, false, "/v1/models").is_ok());
        assert!(guard.check(&headers, local, false, "/metrics").is_ok());
        assert_eq!(
            guard
                .check(&headers, remote, false, "/metrics")
                .unwrap_err()
                .0,
            401
        );

        guard.token = Some(ProxyToken::new(b"unit-test-token").unwrap());
        assert_eq!(
            guard
                .check(&headers, remote, false, "/metrics")
                .unwrap_err()
                .0,
            401
        );
        headers.push(Header::from_bytes(TOKEN_HEADER, "unit-test-token").unwrap());
        assert!(guard.check(&headers, remote, false, "/metrics").is_ok());
        headers.push(Header::from_bytes("Origin", "http://unlisted.invalid").unwrap());
        assert_eq!(
            guard
                .check(&headers, remote, false, "/metrics")
                .unwrap_err()
                .0,
            403
        );
    }

    #[test]
    fn host_authorities_and_fetch_site_are_checked_strictly() {
        let guard = Admission {
            allowed_hosts: vec![authority("proxy.invalid:8787").unwrap()],
            token: None,
            codex_key: None,
            allow_unauthenticated: false,
        };
        let local = Some("[::ffff:127.0.0.1]:3100".parse().unwrap());
        for (host, status) in [
            ("proxy.invalid:8787", None),
            ("[::1]:8787", None),
            ("proxy.invalid:8788", Some(421)),
            ("localhost:8787/path", Some(421)),
        ] {
            let header = Header::from_bytes("Host", host).unwrap();
            assert_eq!(
                guard
                    .check(&[header], local, false, "/stats")
                    .err()
                    .map(|(code, _)| code),
                status
            );
        }
        let headers = [
            Header::from_bytes("Host", "localhost:8787").unwrap(),
            Header::from_bytes("Sec-Fetch-Site", "same-site").unwrap(),
        ];
        assert_eq!(
            guard.check(&headers, local, false, "/stats").unwrap_err().0,
            403
        );
    }

    #[test]
    fn accepts_origin_paths_and_preserves_queries() {
        let raw = "/v1/models/team%2Fdemo.json?format=text%2Fplain&q=a%2Eb";
        assert_eq!(request_target(raw).unwrap().as_str(), raw);
        assert_eq!(request_target("/").unwrap().as_str(), "/");
    }

    #[test]
    fn refuses_an_overlong_request_target() {
        let raw = format!("/{}", "a".repeat(65_535));
        assert!(request_target(&raw).is_none());
    }

    #[test]
    fn rejects_unsupported_request_target_forms() {
        for raw in [
            "",
            "*",
            "models",
            "@evil.example/v1/x",
            ".evil.com/x",
            "http://evil/x",
            "/../x",
            "/%2e%2e/x",
            "/models#section",
            "/models name",
            "/models/.",
        ] {
            assert!(request_target(raw).is_none(), "accepted {raw:?}");
        }
    }
}
