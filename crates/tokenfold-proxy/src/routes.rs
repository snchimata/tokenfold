use std::{cmp::Reverse, collections::HashSet};

use tiny_http::Method;
use tokenfold_adapters::{AdapterFormat, observation::format_for_route};

use crate::{
    guard::{control_route, path_has_prefix, request_target},
    upstream::Upstream,
};

pub(crate) fn provider_adapter(method: &Method, path: &str) -> Option<AdapterFormat> {
    if *method == Method::Post {
        format_for_route(path)
    } else {
        None
    }
}

pub(crate) fn count_generation_path<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    let generation = path.strip_suffix("/count_tokens")?;
    (provider_adapter(method, generation) == Some(AdapterFormat::AnthropicMessages))
        .then_some(generation)
}

pub struct Routes {
    default: Upstream,
    by_prefix: Vec<(String, Upstream)>,
}

impl Routes {
    pub fn parse(
        default: &str,
        entries: &[String],
        allow_http: bool,
    ) -> Result<Self, &'static str> {
        const SYNTAX: &str = "--route requires PREFIX=URL[,name=N]";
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
            let url = if let Some((url, label)) = destination.split_once(',') {
                let name = label.strip_prefix("name=").ok_or(SYNTAX)?;
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err(
                        "--route name requires ASCII letters, digits, hyphens or underscores",
                    );
                }
                if !names.insert(name) {
                    return Err("duplicate --route name");
                }
                url
            } else {
                destination
            };
            let upstream = Upstream::parse(url, allow_http).map_err(|_| {
                "--route requires an HTTP(S) base URL without credentials, a query, or a fragment (HTTP requires --insecure-upstream)"
            })?;
            by_prefix.push((prefix.to_owned(), upstream));
        }
        by_prefix.sort_unstable_by_key(|(prefix, _)| Reverse(prefix.len()));
        Ok(Self { default, by_prefix })
    }

    pub fn default_host(&self) -> &str {
        self.default.display_host()
    }

    pub fn default_fingerprint(&self) -> String {
        self.default.fingerprint()
    }

    pub fn upstream(&self, path: &str) -> &Upstream {
        self.by_prefix
            .iter()
            .find(|(prefix, _)| path_has_prefix(path, prefix))
            .map_or(&self.default, |(_, upstream)| upstream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
