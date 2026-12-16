use std::borrow::Cow;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};

use rustls::pki_types::{
    CertificateDer,
    pem::{PemObject, SectionKind},
};
use tiny_http::Header;
use tokenfold_core::transforms::redaction::contains_secret;
use ureq::http::{
    HeaderMap, Uri,
    header::RETRY_AFTER,
    uri::{Authority, PathAndQuery, Scheme},
};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::unversioned::{
    resolver::DefaultResolver,
    transport::{
        Buffers, ConnectProxyConnector, ConnectionDetails, Connector, DefaultConnector, Either,
        NextTimeout, RustlsConnector, TcpConnector, Transport, time,
    },
};

use crate::guard::{MAX_URI_BYTES, request_target};

#[derive(Clone, Copy)]
pub(crate) struct Timeouts {
    pub(crate) exchange: Duration,
    pub(crate) connect: Option<Duration>,
    pub(crate) response: Option<Duration>,
    pub(crate) stream: Option<Duration>,
}

pub(crate) struct PoolLimits {
    pub(crate) total: u16,
    pub(crate) per_host: u16,
}

#[cfg(test)]
impl Default for PoolLimits {
    fn default() -> Self {
        use tokenfold_core::config::proxy::{
            DEFAULT_UPSTREAM_POOL_MAX_IDLE, DEFAULT_UPSTREAM_POOL_MAX_IDLE_PER_HOST,
        };
        Self {
            total: DEFAULT_UPSTREAM_POOL_MAX_IDLE,
            per_host: DEFAULT_UPSTREAM_POOL_MAX_IDLE_PER_HOST,
        }
    }
}

pub(crate) fn agent(
    timeouts: Timeouts,
    roots: RootCerts,
    proxy: Option<ureq::Proxy>,
    retry_connect: bool,
    pool: PoolLimits,
) -> ureq::Agent {
    let connect_proxy = proxy.as_ref().is_some_and(|proxy| {
        matches!(
            proxy.protocol(),
            ureq::ProxyProtocol::Http | ureq::ProxyProtocol::Https
        )
    });
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeouts.exchange))
        .timeout_connect(timeouts.connect)
        .timeout_recv_response(timeouts.response)
        .timeout_recv_body(timeouts.stream)
        .max_idle_connections(usize::from(pool.total))
        .max_idle_connections_per_host(usize::from(pool.per_host))
        .http_status_as_error(false)
        .max_redirects(0)
        .accept_encoding(ureq::config::AutoHeaderValue::None)
        .tls_config(TlsConfig::builder().root_certs(roots).build())
        .proxy(proxy)
        .build();
    if connect_proxy {
        let connector = BoundedTunnel::default()
            .chain(TcpConnector::default())
            .chain(RustlsConnector::default());
        if retry_connect {
            ureq::Agent::with_parts(
                config,
                StageConnector(connector),
                DefaultResolver::default(),
            )
        } else {
            ureq::Agent::with_parts(config, connector, DefaultResolver::default())
        }
    } else if retry_connect {
        ureq::Agent::with_parts(
            config,
            StageConnector(DefaultConnector::default()),
            DefaultResolver::default(),
        )
    } else {
        config.into()
    }
}

#[derive(Debug, Default)]
struct BoundedTunnel {
    connect: ConnectProxyConnector,
    gateway_tls: Arc<RustlsConnector>,
}

impl Connector for BoundedTunnel {
    type Out = DeadlineTransport<Either<(), Box<dyn Transport>>>;

    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        if details
            .config
            .proxy()
            .is_none_or(|proxy| proxy.is_no_proxy(details.uri))
        {
            return Ok(None);
        }
        reject_expired(details.timeout)?;
        let setup = ConnectBudget {
            active: Arc::new(AtomicBool::new(true)),
            deadline: details.now + details.timeout.after,
            clock: details.current_time.clone(),
            next: details.timeout,
        };
        let active = setup.active.clone();
        let gateway_tls = self.gateway_tls.clone();
        let mut bounded = with_timeout(details, details.timeout);
        bounded.run_connector = Arc::new(move |gateway| {
            // Account for DNS time before dialing, then check each socket I/O below gateway TLS.
            let mut gateway = with_timeout(gateway, setup.clamp(gateway.timeout)?);
            gateway.now = (setup.clock)();
            let inner = TcpConnector::default()
                .connect(&gateway, None::<()>)?
                .ok_or(ureq::Error::ConnectionFailed)?;
            let timed = DeadlineTransport {
                inner,
                tunnel: false,
                setup: Some(setup.clone()),
            };
            gateway_tls
                .connect(&gateway, Some(timed))?
                .map(Transport::boxed)
                .ok_or(ureq::Error::ConnectionFailed)
        });
        let tunnel = self.connect.connect(&bounded, chained);
        active.store(false, Ordering::Relaxed);
        tunnel.map(|transport| {
            transport.map(|inner| DeadlineTransport {
                inner,
                // Gateway TLS authenticates the gateway, not the provider inside the tunnel.
                tunnel: true,
                setup: None,
            })
        })
    }
}

fn with_timeout<'a>(
    details: &ConnectionDetails<'a>,
    timeout: NextTimeout,
) -> ConnectionDetails<'a> {
    let mut addrs = details.resolver.empty();
    for addr in details.addrs.iter() {
        addrs.push(*addr);
    }
    ConnectionDetails {
        uri: details.uri,
        addrs,
        config: details.config,
        request_level: details.request_level,
        resolver: details.resolver,
        now: details.now,
        timeout,
        current_time: details.current_time.clone(),
        run_connector: details.run_connector.clone(),
        register_shutdown: details.register_shutdown.clone(),
    }
}

#[derive(Clone)]
struct ConnectBudget {
    active: Arc<AtomicBool>,
    deadline: time::Instant,
    clock: Arc<dyn Fn() -> time::Instant + Send + Sync>,
    next: NextTimeout,
}

impl ConnectBudget {
    fn clamp(&self, mut timeout: NextTimeout) -> Result<NextTimeout, ureq::Error> {
        if let (time::Instant::Exact(end), time::Instant::Exact(now)) =
            (self.deadline, (self.clock)())
        {
            let remaining = end.saturating_duration_since(now);
            if remaining <= *timeout.after {
                timeout.after = time::Duration::Exact(remaining);
                timeout.reason = self.next.reason;
            }
        }
        reject_expired(timeout)?;
        Ok(timeout)
    }
}

impl std::fmt::Debug for ConnectBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectBudget")
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

pub(crate) fn provider_proxy(
    explicit: Option<&str>,
    use_env: bool,
) -> Result<Option<ureq::Proxy>, &'static str> {
    let Some(raw) = explicit else {
        return Ok(use_env.then(ureq::Proxy::try_from_env).flatten());
    };
    const INVALID: &str = "invalid --http-proxy; expected an HTTP(S) proxy URL without a path, query, fragment, or escaped credentials";
    if raw.len() > MAX_URI_BYTES || raw.contains(['?', '#', '\\']) {
        return Err(INVALID);
    }
    let uri: Uri = raw.parse().map_err(|_| INVALID)?;
    let authority = uri.authority().ok_or(INVALID)?;
    let (userinfo, host_port) = authority
        .as_str()
        .rsplit_once('@')
        .map_or((None, authority.as_str()), |(user, target)| {
            (Some(user), target)
        });
    let host = authority.host();
    let port = host_port.strip_prefix(host).ok_or(INVALID)?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || uri.path() != "/"
        || host.is_empty()
        || userinfo.is_some_and(|user| user.is_empty() || user.contains(['@', '%']))
        || (!port.is_empty()
            && (!port.starts_with(':') || authority.port_u16().is_none_or(|port| port == 0)))
    {
        return Err(INVALID);
    }
    ureq::Proxy::new(raw).map(Some).map_err(|_| INVALID)
}

#[derive(Debug)]
struct StageConnector<C>(C);

#[derive(Debug)]
struct ConnectFailure(ureq::Error);

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for ConnectFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl<C: Connector> Connector for StageConnector<C> {
    type Out = DeadlineTransport<C::Out>;

    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        // A later request write can report a Connect deadline. Only this phase proves
        // that no provider HTTP bytes were sent.
        reject_expired(details.timeout)
            .and_then(|()| self.0.connect(details, chained))
            .map(|transport| {
                transport.map(|inner| DeadlineTransport {
                    inner,
                    tunnel: false,
                    setup: None,
                })
            })
            .map_err(|error| {
                let retryable = match &error {
                    ureq::Error::Timeout(_) => true,
                    ureq::Error::Io(error) => matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::HostUnreachable
                            | io::ErrorKind::NetworkUnreachable
                            | io::ErrorKind::NotConnected
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::UnexpectedEof
                    ),
                    _ => false,
                };
                if retryable {
                    ureq::Error::Other(Box::new(ConnectFailure(error)))
                } else {
                    error
                }
            })
    }
}

#[derive(Debug)]
struct DeadlineTransport<T> {
    inner: T,
    tunnel: bool,
    setup: Option<ConnectBudget>,
}

impl<T> DeadlineTransport<T> {
    fn timeout(&mut self, timeout: NextTimeout) -> Result<NextTimeout, ureq::Error> {
        if let Some(setup) = &self.setup {
            if setup.active.load(Ordering::Relaxed) {
                return setup.clamp(timeout);
            }
            self.setup = None;
        }
        reject_expired(timeout)?;
        Ok(timeout)
    }
}

impl<T: Transport> Transport for DeadlineTransport<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let timeout = self.timeout(timeout)?;
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = self.timeout(timeout)?;
        self.inner.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        !self.tunnel && self.inner.is_tls()
    }
}

fn reject_expired(timeout: NextTimeout) -> Result<(), ureq::Error> {
    // ureq's native sockets otherwise turn an expired wait into a fresh one-second timeout.
    if timeout.after.is_zero() {
        Err(ureq::Error::Timeout(timeout.reason))
    } else {
        Ok(())
    }
}

pub(crate) const RETRY_BACKOFF: Duration = Duration::from_millis(100);

fn connection_failure(error: &ureq::Error) -> Option<&ConnectFailure> {
    match error {
        ureq::Error::Other(cause) => cause.downcast_ref::<ConnectFailure>(),
        _ => None,
    }
}

pub(crate) fn retryable_connect_error(error: &ureq::Error) -> bool {
    matches!(error, ureq::Error::ConnectionFailed) || connection_failure(error).is_some()
}

pub(crate) fn timed_out(error: &ureq::Error) -> bool {
    matches!(
        connection_failure(error).map_or(error, |failure| &failure.0),
        ureq::Error::Timeout(_),
    )
}

pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let all = headers.get_all(RETRY_AFTER);
    let mut values = all.iter();
    let Some(value) = values.next() else {
        return Some(RETRY_BACKOFF);
    };
    if values.next().is_some() {
        return None;
    }
    let value = value.to_str().ok()?.trim_ascii();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().ok().map(Duration::from_secs);
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(now).unwrap_or_default())
}

pub fn tls_roots(bundle: Option<&Path>) -> Result<RootCerts, &'static str> {
    let mut roots: Vec<_> = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|cert| Certificate::from_der(cert.as_ref()))
        .collect();
    if let Some(path) = bundle {
        let pem = std::fs::read(path).map_err(|_| "could not read --ca-bundle")?;
        let mut validation = rustls::RootCertStore::empty();
        const INVALID: &str = "--ca-bundle must contain valid PEM CA certificates only";
        for item in <(SectionKind, Vec<u8>)>::pem_slice_iter(&pem) {
            let (kind, der) = item.map_err(|_| INVALID)?;
            if kind != SectionKind::Certificate {
                return Err(INVALID);
            }
            // ureq skips unparseable roots in a mixed store; an explicit bundle must not
            // silently lose any configured certificate.
            validation
                .add(CertificateDer::from(der.as_slice()))
                .map_err(|_| INVALID)?;
            roots.push(Certificate::from_der(&der).to_owned());
        }
        if validation.is_empty() {
            return Err(INVALID);
        }
    }
    let native = rustls_native_certs::load_native_certs();
    if !native.errors.is_empty() {
        eprintln!("warning: could not load all system TLS roots; using available roots");
    }
    roots.extend(
        native
            .certs
            .iter()
            .map(|cert| Certificate::from_der(cert.as_ref()).to_owned()),
    );
    Ok(roots.into())
}

pub fn body_reader(body: ureq::Body) -> impl Read {
    UpstreamBody(body.into_reader())
}

struct UpstreamBody<R>(R);

impl<R: Read> Read for UpstreamBody<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .read(buf)
            .map_err(|error| match ureq::Error::from(error) {
                // ureq wraps body timeouts in ErrorKind::Other at its Read boundary.
                error @ ureq::Error::Timeout(_) => io::Error::new(io::ErrorKind::TimedOut, error),
                error => error.into_io(),
            })
    }
}

pub struct Upstream {
    scheme: Scheme,
    authority: Authority,
    path_prefix: String,
    pub(crate) provider_label: Option<String>,
    pub(crate) direct_http: bool,
    route_headers: Vec<Header>,
    route_header_scope: Option<String>,
}

impl Upstream {
    pub fn uses_tls(&self) -> bool {
        self.scheme == Scheme::HTTPS
    }

    pub fn is_numeric_loopback(&self) -> bool {
        self.authority
            .host()
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    }

    pub fn fingerprint(&self) -> String {
        // Hash the exact parsed base used to forward, including its mount path.
        tokenfold_core::retrieval_store::hex_sha256(
            format!("{}://{}{}", self.scheme, self.authority, self.path_prefix).as_bytes(),
        )
    }

    pub(crate) fn route_header_scope(&self) -> Option<&str> {
        self.route_header_scope.as_deref()
    }

    pub(crate) fn add_route_header(&mut self, header: Header) -> Result<(), &'static str> {
        if self
            .route_headers
            .iter()
            .any(|existing| existing.field == header.field)
        {
            return Err("duplicate --route-header field on one route");
        }
        if self.route_headers.len() >= 32
            || self
                .route_headers
                .iter()
                .chain(std::iter::once(&header))
                .map(|item| item.field.as_str().len() + item.value.len())
                .sum::<usize>()
                > 16 * 1024
        {
            return Err("--route-header settings exceed the per-route limit");
        }
        self.route_headers.push(header);
        self.route_headers
            .sort_unstable_by(|a, b| a.field.as_str().cmp(b.field.as_str()));
        let mut scope = self.fingerprint().into_bytes();
        for header in &self.route_headers {
            scope.push(0);
            scope.extend_from_slice(header.field.as_str().as_bytes());
            scope.push(0);
            scope.extend_from_slice(header.value.as_bytes());
        }
        // Scope replay and provider limits even for custom credential or tenant fields.
        self.route_header_scope = Some(tokenfold_core::retrieval_store::hex_sha256(&scope));
        Ok(())
    }

    pub(crate) fn effective_headers<'a>(&self, inbound: &'a [Header]) -> Cow<'a, [Header]> {
        if self.route_headers.is_empty() {
            return Cow::Borrowed(inbound);
        }
        Cow::Owned(
            inbound
                .iter()
                .filter(|header| {
                    !self
                        .route_headers
                        .iter()
                        .any(|trusted| header.field == trusted.field)
                })
                .chain(&self.route_headers)
                .cloned()
                .collect(),
        )
    }

    pub fn display_host(&self) -> &str {
        let host = self.authority.host();
        if contains_secret(host.as_bytes()) {
            "upstream"
        } else {
            host
        }
    }

    pub(crate) fn parse_origin(raw: &str, allow_http: bool) -> Option<Self> {
        if raw.len() > MAX_URI_BYTES || raw.parse::<Uri>().ok()?.path() != "/" {
            return None;
        }
        let origin = Self::parse(raw, allow_http).ok()?;
        let host = origin.authority.host();
        if host.contains('*')
            || (host.starts_with('[')
                && !host
                    .strip_prefix('[')
                    .and_then(|ip| ip.strip_suffix(']'))
                    .is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok()))
        {
            return None;
        }
        (origin.authority.port_u16() != Some(0)).then_some(origin)
    }

    pub(crate) fn same_origin(&self, other: &Self) -> bool {
        let port = |upstream: &Self| {
            upstream
                .authority
                .port_u16()
                .unwrap_or(if upstream.uses_tls() { 443 } else { 80 })
        };
        self.scheme == other.scheme
            && self
                .authority
                .host()
                .eq_ignore_ascii_case(other.authority.host())
            && port(self) == port(other)
    }

    pub fn parse(raw: &str, allow_http: bool) -> Result<Self, &'static str> {
        const INVALID: &str =
            "--upstream must be an HTTP(S) base URL without credentials, a query, or a fragment";
        if raw.contains(['?', '#', '\\']) {
            return Err(INVALID);
        }
        let uri: Uri = raw.parse().map_err(|_| INVALID)?;
        let scheme = match uri.scheme_str() {
            Some("https") => Scheme::HTTPS,
            Some("http") => Scheme::HTTP,
            _ => return Err(INVALID),
        };
        let authority = uri.authority().ok_or(INVALID)?;
        let host = authority.host();
        let port = authority.as_str().strip_prefix(host).ok_or(INVALID)?;
        if host.is_empty()
            || authority.as_str().contains('@')
            || (!port.is_empty() && (!port.starts_with(':') || authority.port_u16().is_none()))
            || request_target(uri.path()).is_none()
        {
            return Err(INVALID);
        }
        let direct_http = scheme == Scheme::HTTP && !allow_http;
        let upstream = Self {
            scheme,
            authority: authority.clone(),
            path_prefix: uri.path().trim_end_matches('/').to_owned(),
            provider_label: None,
            direct_http,
            route_headers: Vec::new(),
            route_header_scope: None,
        };
        if direct_http && !upstream.is_numeric_loopback() {
            return Err(
                "--upstream uses non-loopback HTTP without TLS; pass --insecure-upstream to allow this (not recommended)",
            );
        }
        Ok(upstream)
    }

    pub fn request_uri(&self, target: &PathAndQuery) -> Option<Uri> {
        let len = self.scheme.as_str().len()
            + 3
            + self.authority.as_str().len()
            + self.path_prefix.len()
            + target.as_str().len();
        if len > MAX_URI_BYTES {
            return None;
        }
        // The request can populate only path/query, never the scheme or authority.
        Uri::builder()
            .scheme(self.scheme.clone())
            .authority(self.authority.clone())
            .path_and_query(format!("{}{target}", self.path_prefix))
            .build()
            .ok()
    }
}

pub(crate) fn should_forward_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    ) && !name.starts_with("x-tokenfold-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_retry_needs_connector_provenance_even_for_a_connect_named_timeout() {
        // The pinned transport can attach this phase name to a later request write.
        let ambiguous = ureq::Error::Timeout(ureq::Timeout::Connect);
        assert!(!retryable_connect_error(&ambiguous));
        let ambiguous = ureq::Error::Io(io::ErrorKind::ConnectionRefused.into());
        assert!(!retryable_connect_error(&ambiguous));
    }

    #[test]
    fn upstream_retry_after_parses_seconds_dates_and_refuses_ambiguity() {
        let now = httpdate::parse_http_date("Wed, 09 Dec 2026 12:00:00 GMT").unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers, now), Some(RETRY_BACKOFF));
        for (value, expected) in [
            ("8", Some(8)),
            ("Wed, 09 Dec 2026 12:00:03 GMT", Some(3)),
            ("Wed, 09 Dec 2026 11:58:00 GMT", Some(0)),
            ("+4", None),
            ("18446744073709551616", None),
            ("", None),
        ] {
            headers.insert(RETRY_AFTER, value.parse().unwrap());
            assert_eq!(
                retry_after(&headers, now),
                expected.map(Duration::from_secs),
                "{value}"
            );
        }
        headers.append(RETRY_AFTER, "2".parse().unwrap());
        assert!(retry_after(&headers, now).is_none());
    }

    #[test]
    fn upstream_tls_keeps_bundled_mozilla_roots() {
        let RootCerts::Specific(roots) = tls_roots(None).unwrap() else {
            panic!("expected a merged root list");
        };
        let bundled = webpki_root_certs::TLS_SERVER_ROOT_CERTS;
        assert!(!bundled.is_empty());
        assert!(roots.len() >= bundled.len());
        for (actual, mozilla) in roots.iter().zip(bundled) {
            assert_eq!(actual.der(), mozilla.as_ref());
        }
    }

    #[test]
    fn keeps_base_prefix_port_and_query() {
        let upstream = Upstream::parse("https://example.invalid:8443/base/", false).unwrap();
        let target = request_target("/v1/models?output=json").unwrap();
        let uri = upstream.request_uri(&target).unwrap();
        assert_eq!(
            uri.to_string(),
            "https://example.invalid:8443/base/v1/models?output=json"
        );
        assert_eq!(upstream.display_host(), "example.invalid");
    }

    #[test]
    fn refuses_a_request_whose_url_exceeds_the_uri_limit() {
        let upstream = Upstream::parse("https://example.invalid/base", false).unwrap();
        let target = request_target(&format!("/{}", "a".repeat(65_520))).unwrap();
        assert!(upstream.request_uri(&target).is_none());
    }

    #[test]
    fn rejects_invalid_upstream_configuration() {
        for raw in [
            "example.invalid",
            "https://",
            "https://example.invalid:99999",
            "https://local-user@example.invalid",
            "https://example.invalid?format=json",
            "https://example.invalid/#section",
        ] {
            assert!(Upstream::parse(raw, false).is_err(), "accepted {raw:?}");
        }
    }

    #[test]
    fn allows_direct_numeric_loopback_but_requires_an_opt_in_for_other_http() {
        let upstream = Upstream::parse("http://[::1]:8080", true).unwrap();
        let request = upstream
            .request_uri(&request_target("/v1/models").unwrap())
            .unwrap();
        assert_eq!(request.to_string(), "http://[::1]:8080/v1/models");
        assert!(!upstream.direct_http);
        for raw in ["http://[::1]:8080", "http://127.0.0.1:8080"] {
            assert!(Upstream::parse(raw, false).unwrap().direct_http);
        }
        for raw in [
            "http://127.0.0.1.example.invalid",
            "http://localhost",
            "http://[::2]:8080",
            "http://192.0.2.1",
        ] {
            assert!(Upstream::parse(raw, false).is_err(), "accepted {raw}");
        }
    }
}
