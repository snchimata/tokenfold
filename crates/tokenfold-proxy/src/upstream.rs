use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use rustls::pki_types::{
    CertificateDer,
    pem::{PemObject, SectionKind},
};
use tokenfold_core::transforms::redaction::contains_secret;
use ureq::http::{
    Uri,
    uri::{Authority, PathAndQuery, Scheme},
};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

use crate::guard::{MAX_URI_BYTES, request_target};

#[derive(Clone, Copy)]
pub(crate) struct Timeouts {
    pub(crate) exchange: Duration,
    pub(crate) connect: Option<Duration>,
    pub(crate) response: Option<Duration>,
    pub(crate) stream: Option<Duration>,
}

pub(crate) fn agent(timeouts: Timeouts, roots: RootCerts, direct_loopback: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeouts.exchange))
        .timeout_connect(timeouts.connect)
        .timeout_recv_response(timeouts.response)
        .timeout_recv_body(timeouts.stream)
        .http_status_as_error(false)
        .max_redirects(0)
        .accept_encoding(ureq::config::AutoHeaderValue::None)
        .tls_config(TlsConfig::builder().root_certs(roots).build());
    let config = if direct_loopback {
        config.proxy(None)
    } else {
        config
    };
    config.build().into()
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
}

impl Upstream {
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

    pub fn display_host(&self) -> &str {
        let host = self.authority.host();
        if contains_secret(host.as_bytes()) {
            "upstream"
        } else {
            host
        }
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
            Some("http") if allow_http => Scheme::HTTP,
            Some("http") => {
                return Err(
                    "--upstream uses HTTP without TLS; pass --insecure-upstream to allow this (not recommended)",
                );
            }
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
        Ok(Self {
            scheme,
            authority: authority.clone(),
            path_prefix: uri.path().trim_end_matches('/').to_owned(),
        })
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn accepts_root_ipv6_upstream_with_opt_in_http() {
        let upstream = Upstream::parse("http://[::1]:8080", true).unwrap();
        let request = upstream
            .request_uri(&request_target("/v1/models").unwrap())
            .unwrap();
        assert_eq!(request.to_string(), "http://[::1]:8080/v1/models");
        assert!(Upstream::parse("http://[::1]:8080", false).is_err());
    }
}
