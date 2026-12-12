use std::{cmp::Reverse, collections::HashSet};

use tiny_http::{Header, Method};
use tokenfold_adapters::{AdapterFormat, observation::format_for_route};
use tokenfold_core::config::proxy::UPSTREAM_PROVIDER_LABELS;
use ureq::http::{
    header::{HeaderName, HeaderValue},
    uri::PathAndQuery,
};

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

pub(crate) fn gemini_generation(method: &Method, path: &str) -> bool {
    gemini_generation_model(method, path).is_some()
}

/// Only a literal path model identifies a native request; query and JSON fields never do.
pub(crate) fn gemini_generation_model<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    (*method == Method::Post)
        .then(|| generation_model(path.strip_prefix("/v1beta/models/")?))
        .flatten()
}

fn generation_model(model_operation: &str) -> Option<&str> {
    let (model, operation) = model_operation.split_once(':')?;
    (model
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && matches!(operation, "generateContent" | "streamGenerateContent"))
    .then_some(model)
}

/// Derive the standard Google origin exclusively from the operator's literal route prefix.
fn vertex_origin(prefix: &str) -> Option<String> {
    let (project, location) = prefix
        .strip_prefix("/v1/projects/")?
        .split_once("/locations/")?;
    let lower = |byte: u8| byte.is_ascii_lowercase();
    let lowercase_alnum = |byte: u8| lower(byte) || byte.is_ascii_digit();
    let project_id = (6..=30).contains(&project.len())
        && project.bytes().next().is_some_and(lower)
        && project.bytes().last().is_some_and(lowercase_alnum)
        && project
            .bytes()
            .all(|byte| lowercase_alnum(byte) || byte == b'-');
    let project_number = project
        .bytes()
        .next()
        .is_some_and(|byte| matches!(byte, b'1'..=b'9'))
        && project.bytes().all(|byte| byte.is_ascii_digit())
        && project.parse::<u64>().is_ok();
    if !(project_id || project_number) {
        return None;
    }
    if location == "global" {
        return Some("https://aiplatform.googleapis.com".into());
    }
    // Standard regional names such as us-central1, not distinct multi-region endpoints.
    let (area, region) = location.split_once('-')?;
    let region_name = region.trim_end_matches(|ch: char| ch.is_ascii_digit());
    (location.len() <= 52
        && !area.is_empty()
        && area.bytes().all(lower)
        && !region_name.is_empty()
        && region_name.bytes().all(lower)
        && region_name.len() < region.len())
    .then(|| format!("https://{location}-aiplatform.googleapis.com"))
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
        const SYNTAX: &str = "--route requires PREFIX=URL[,name=N][,provider=LABEL] or /v1/projects/PROJECT/locations/LOCATION=vertex[,name=N]";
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
            let mut upstream = if url == "vertex" {
                if provider.is_some() {
                    return Err("vertex routes set their own provider label");
                }
                let origin = vertex_origin(prefix).ok_or("vertex routes require a literal /v1/projects/PROJECT/locations/LOCATION with a standard regional or global location")?;
                provider = Some("vertex".into());
                Upstream::parse(&origin, false)?
            } else {
                Upstream::parse(url, allow_http).map_err(|_| {
                    "--route requires an HTTP(S) base URL without credentials, a query, or a fragment (non-loopback HTTP requires --insecure-upstream)"
                })?
            };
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

    /// Applies to either prefix routing or explicit name selection, before upstream headers.
    pub(crate) fn vertex_model<'a>(
        &self,
        upstream: &Upstream,
        method: &Method,
        target: &'a PathAndQuery,
    ) -> Result<Option<&'a str>, &'static str> {
        if upstream.provider_label.as_deref() != Some("vertex") {
            return Ok(None);
        }
        const INVALID: &str = "unsupported request for configured Vertex route";
        let route = self
            .by_prefix
            .iter()
            .find(|route| std::ptr::eq(upstream, &route.upstream))
            .ok_or(INVALID)?;
        let suffix = target
            .path()
            .strip_prefix(&route.prefix)
            .and_then(|tail| tail.strip_prefix("/publishers/google/models/"))
            .ok_or(INVALID)?;
        if *method != Method::Post
            || !match target.query() {
                None => true,
                Some("alt=sse") => suffix.ends_with(":streamGenerateContent"),
                Some(_) => false,
            }
        {
            return Err(INVALID);
        }
        generation_model(suffix).map(Some).ok_or(INVALID)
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
    fn vertex_routes_derive_only_operator_selected_regional_and_global_authorities() {
        let routes = Routes::parse(
            "https://default.invalid",
            &[
                "/v1/projects/example-project/locations/us-central1=vertex,name=central".into(),
                "/v1/projects/123456789012/locations/global=vertex,name=global".into(),
            ],
            &[],
            true,
        )
        .unwrap();
        let central = routes.upstream(
            "/v1/projects/example-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent",
        );
        let global = routes.selected_upstream("global").unwrap();
        assert_eq!(
            central.display_host(),
            "us-central1-aiplatform.googleapis.com"
        );
        assert_eq!(global.display_host(), "aiplatform.googleapis.com");
        assert!(central.uses_tls() && global.uses_tls());
        assert_eq!(routes.default_host(), "default.invalid");
    }

    #[test]
    fn vertex_routes_check_the_method_project_location_and_operation_after_selection() {
        let routes = Routes::parse(
            "https://default.invalid",
            &["/v1/projects/example-project/locations/us-central1=vertex,name=central".into()],
            &[],
            false,
        )
        .unwrap();
        let named = routes.selected_upstream("central").unwrap();
        let target = request_target(
            "/v1/projects/example-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
        )
        .unwrap();
        assert!(std::ptr::eq(named, routes.upstream(target.path())));
        assert_eq!(
            routes.vertex_model(named, &Method::Post, &target),
            Ok(Some("gemini-2.5-flash"))
        );
        let uri = named.request_uri(&target).unwrap();
        assert_eq!(uri.path_and_query(), Some(&target));
        assert_eq!(uri.host(), Some("us-central1-aiplatform.googleapis.com"));
        assert!(routes.vertex_model(named, &Method::Get, &target).is_err());

        for path in [
            "/v1/projects/another-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent",
            "/v1/projects/example-project/locations/us-east1/publishers/google/models/gemini-2.5-flash:generateContent",
            "/v1/projects/example-project/locations/us-central1/publishers/anthropic/models/claude-sonnet:rawPredict",
            "/v1/projects/example-project/locations/us-central1/endpoints/123456789:generateContent",
            "/v1/projects/example-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:countTokens",
            "/v1/projects/example-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent?alt=json",
        ] {
            let target = request_target(path).unwrap();
            assert!(routes.vertex_model(named, &Method::Post, &target).is_err());
        }
        let target = request_target("/openai/v1/responses").unwrap();
        assert_eq!(
            routes.vertex_model(routes.upstream(target.path()), &Method::Post, &target),
            Ok(None)
        );
    }

    #[test]
    fn unsupported_vertex_route_configurations_fail_at_startup() {
        for route in [
            "/v1/projects/example-project/locations/eu=vertex",
            "/v1beta1/projects/example-project/locations/us-central1=vertex",
            "/v1/projects/example-project/locations/us-central1/publishers/google/models=vertex",
            "/v1/projects/example-project/locations/global=vertex,provider=gemini",
        ] {
            assert!(Routes::parse("https://default.invalid", &[route.into()], &[], false).is_err());
        }
    }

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
    fn azure_and_foundry_suffixes_keep_selecting_their_existing_adapters() {
        for (path, format) in [
            (
                "/openai/deployments/example/chat/completions",
                AdapterFormat::OpenAiChat,
            ),
            (
                "/api/projects/example/openai/v1/responses",
                AdapterFormat::OpenAiResponses,
            ),
            ("/anthropic/v1/messages", AdapterFormat::AnthropicMessages),
        ] {
            assert_eq!(provider_adapter(&Method::Post, path), Some(format));
            assert_eq!(provider_adapter(&Method::Get, path), None);
        }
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
