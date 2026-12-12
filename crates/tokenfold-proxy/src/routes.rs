use std::{cmp::Reverse, collections::HashSet};

use tiny_http::{Header, Method};
use tokenfold_adapters::{AdapterFormat, observation::format_for_route};
use tokenfold_core::config::proxy::UPSTREAM_PROVIDER_LABELS;
use ureq::http::header::{HeaderName, HeaderValue};

use crate::{
    guard::{control_route, path_has_prefix, request_target},
    upstream::{Upstream, should_forward_header},
};

pub(crate) fn provider_adapter(method: &Method, path: &str) -> Option<AdapterFormat> {
    if *method == Method::Post {
        format_for_route(path)
    } else {
        None
    }
}

/// Recognize native generation for response accounting only, without enabling request rewriting.
pub(crate) fn gemini_generation(method: &Method, path: &str) -> bool {
    *method == Method::Post
        && path
            .strip_prefix("/v1beta/models/")
            .and_then(|suffix| suffix.split_once(':'))
            .is_some_and(|(model, operation)| {
                model
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && model.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                    })
                    && matches!(operation, "generateContent" | "streamGenerateContent")
            })
}

pub(crate) fn count_generation_path<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    let generation = path.strip_suffix("/count_tokens")?;
    (provider_adapter(method, generation) == Some(AdapterFormat::AnthropicMessages))
        .then_some(generation)
}

pub struct Routes {
    default: Upstream,
    by_prefix: Vec<PathRoute>,
    allowed_origins: Vec<Upstream>,
    selection_enabled: bool,
}

struct PathRoute {
    prefix: String,
    name: Option<String>,
    upstream: Upstream,
}

impl Routes {
    pub fn parse(
        default: &str,
        entries: &[String],
        origins: &[String],
        allow_http: bool,
    ) -> Result<Self, &'static str> {
        const SYNTAX: &str = "--route requires PREFIX=URL[,name=N][,provider=LABEL]";
        let default = Upstream::parse(default, allow_http)?;
        let (mut prefixes, mut names) = (HashSet::new(), HashSet::new());
        let mut by_prefix = Vec::with_capacity(entries.len());
        for entry in entries {
            let (prefix, destination) = entry.split_once('=').ok_or(SYNTAX)?;
            if request_target(prefix).is_none()
                || prefix.contains('?')
                || control_route(prefix).is_some()
            {
                return Err("--route requires a valid path prefix outside local control routes");
            }
            let prefix = prefix.trim_end_matches('/');
            if !prefixes.insert(prefix) {
                return Err("duplicate --route path prefix");
            }
            let mut parts = destination.split(',');
            let url = parts.next().ok_or(SYNTAX)?;
            let (mut name, mut provider) = (None, None);
            for option in parts {
                if let Some(raw) = option.strip_prefix("provider=") {
                    if provider.is_some() || !UPSTREAM_PROVIDER_LABELS.contains(&raw) {
                        return Err("--route requires one supported provider label");
                    }
                    provider = Some(raw.to_owned());
                    continue;
                }
                if name.is_some() {
                    return Err(SYNTAX);
                }
                let raw = option.strip_prefix("name=").ok_or(SYNTAX)?;
                if raw.is_empty()
                    || !raw
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err(
                        "--route name requires ASCII letters, digits, hyphens or underscores",
                    );
                }
                if !names.insert(raw) {
                    return Err("duplicate --route name");
                }
                name = Some(raw.to_owned());
            }
            let mut upstream = Upstream::parse(url, allow_http).map_err(|_| {
                "--route requires an HTTP(S) base URL without credentials, a query, or a fragment (non-loopback HTTP requires --insecure-upstream)"
            })?;
            upstream.provider_label = provider;
            by_prefix.push(PathRoute {
                prefix: prefix.to_owned(),
                name,
                upstream,
            });
        }
        by_prefix.sort_unstable_by_key(|route| Reverse(route.prefix.len()));
        let mut allowed_origins: Vec<Upstream> = Vec::with_capacity(origins.len());
        for origin in origins {
            let origin = Upstream::parse_origin(origin, allow_http).ok_or(
                "--allow-client-upstream requires an exact HTTP(S) origin without credentials or a path (non-loopback HTTP requires --insecure-upstream)",
            )?;
            if allowed_origins.iter().any(|old| old.same_origin(&origin)) {
                return Err("duplicate --allow-client-upstream origin");
            }
            allowed_origins.push(origin);
        }
        let selection_enabled = !names.is_empty() || !allowed_origins.is_empty();
        Ok(Self {
            default,
            by_prefix,
            allowed_origins,
            selection_enabled,
        })
    }

    pub fn default_host(&self) -> &str {
        self.default.display_host()
    }

    pub(crate) fn set_default_provider(&mut self, label: Option<&str>) {
        self.default.provider_label = label.map(str::to_owned);
    }

    pub(crate) fn bind_headers(&mut self, specs: &[String]) -> Result<(), &'static str> {
        const INVALID: &str = "invalid --route-header; expected [ROUTE:]NAME=ENV:VARIABLE";
        const VALUE: &str = "--route-header requires a valid, nonempty upstream header value";
        for spec in specs {
            let (target, source) = spec.split_once('=').ok_or(INVALID)?;
            let variable = source.strip_prefix("ENV:").ok_or(INVALID)?;
            let (route, name) = target
                .split_once(':')
                .map_or((None, target), |(route, name)| (Some(route), name));
            if !variable
                .as_bytes()
                .first()
                .is_some_and(|first| first.is_ascii_alphabetic() || *first == b'_')
                || !variable
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(INVALID);
            }
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| INVALID)?;
            let name = name.as_str();
            if !should_forward_header(name)
                || name.starts_with("content-")
                || name.starts_with("x-forwarded-")
                || matches!(
                    name,
                    "accept-encoding" | "expect" | "forwarded" | "http2-settings" | "x-real-ip"
                )
            {
                return Err(
                    "--route-header may not set a transport, framing, or proxy-control header",
                );
            }
            let upstream = match route {
                None => &mut self.default,
                Some(name) => {
                    &mut self
                        .by_prefix
                        .iter_mut()
                        .find(|route| route.name.as_deref() == Some(name))
                        .ok_or("--route-header requires a configured route name")?
                        .upstream
                }
            };
            let value = std::env::var(variable).map_err(|_| VALUE)?;
            if value.is_empty()
                || value.trim() != value
                || value.len() > 8 * 1024
                || value.bytes().any(|b| b.is_ascii_control())
            {
                return Err(VALUE);
            }
            HeaderValue::from_str(&value).map_err(|_| VALUE)?;
            let header = Header::from_bytes(name, value).map_err(|()| VALUE)?;
            upstream.add_route_header(header)?;
        }
        Ok(())
    }

    pub fn default_fingerprint(&self) -> String {
        self.default.fingerprint()
    }

    pub fn upstream(&self, path: &str) -> &Upstream {
        self.by_prefix
            .iter()
            .find(|route| path_has_prefix(path, &route.prefix))
            .map_or(&self.default, |route| &route.upstream)
    }

    pub(crate) fn selection_enabled(&self) -> bool {
        self.selection_enabled
    }

    pub(crate) fn is_default(&self, upstream: &Upstream) -> bool {
        std::ptr::eq(upstream, &self.default)
    }

    pub(crate) fn selected_upstream(&self, selector: &str) -> Option<&Upstream> {
        if let Some(route) = self
            .by_prefix
            .iter()
            .find(|route| route.name.as_deref() == Some(selector))
        {
            return Some(&route.upstream);
        }
        if self.allowed_origins.is_empty() {
            return None;
        }
        let origin = Upstream::parse_origin(selector, true)?;
        // The submitted URI is used only as a key, never as the destination.
        self.allowed_origins
            .iter()
            .find(|allowed| allowed.same_origin(&origin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlisted_origins_compare_scheme_host_and_effective_port_only() {
        let routes = Routes::parse(
            "https://default.invalid",
            &[],
            &[
                "https://Allowed.Invalid:443".into(),
                "https://[::1]:8443".into(),
            ],
            false,
        )
        .unwrap();
        assert!(
            routes
                .selected_upstream("https://allowed.invalid/")
                .is_some()
        );
        assert!(routes.selected_upstream("https://[::1]:8443").is_some());
        for denied in [
            "http://allowed.invalid:443",
            "https://allowed.invalid:444",
            "https://allowed.invalid.evil",
            "https://allowed.invalid//",
            "https://allowed.invalid/?extra=true",
            "https://allowed.invalid/#fragment",
            "https://user@allowed.invalid",
        ] {
            assert!(routes.selected_upstream(denied).is_none(), "{denied}");
        }
        for malformed in [
            "https://allowed.invalid/path",
            "https://allowed.invalid:0",
            "http://allowed.invalid",
            "https://[not-an-ip]",
            "https://*.example.invalid",
        ] {
            assert!(
                Routes::parse("https://default.invalid", &[], &[malformed.into()], false).is_err()
            );
        }
    }

    #[test]
    fn observation_adapters_only_own_post_requests() {
        assert_eq!(
            provider_adapter(&Method::Post, "/backend-api/codex/responses"),
            Some(AdapterFormat::OpenAiResponses)
        );
        assert_eq!(
            provider_adapter(&Method::Get, "/backend-api/codex/responses"),
            None
        );
    }

    #[test]
    fn count_route_selects_only_its_anthropic_post_peer() {
        assert_eq!(
            count_generation_path(&Method::Post, "/gateway/v1/messages/count_tokens"),
            Some("/gateway/v1/messages")
        );
        assert_eq!(
            count_generation_path(&Method::Get, "/v1/messages/count_tokens"),
            None
        );
        assert_eq!(
            count_generation_path(&Method::Post, "/v1/mail/messages/count_tokens"),
            None
        );
    }
}
