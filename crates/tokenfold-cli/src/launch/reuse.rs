use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use tokenfold_core::config::proxy::{ProxySource, proxy_preset, resolve_proxy_args};
use tokenfold_core::proxy_registry::{
    LAUNCH_REUSE_CONTRACT, ProxyRun, read_held_run, read_held_run_in, registered_ports,
};
use tokenfold_core::retrieval_store::hex_sha256;
use tokenfold_core::{Preset, config::CompressorControls};

use crate::proxy_discovery::{still_serving, still_serving_in};
use crate::service::{ActiveProfile, PROFILE_PORT, Profile, active_profile};

pub(super) fn find(port: u16, upstream: &str, options: &[OsString]) -> Option<SocketAddr> {
    let resolved = resolve_proxy_args(
        std::iter::once(OsString::from("tokenfold-proxy"))
            .chain(options.iter().cloned())
            .collect(),
    )
    .ok()?;
    let args = resolved.args;
    if args.stateless
        || !args.routes.is_empty()
        || !args.route_headers.is_empty()
        || args.upstream_provider.is_some()
        || args.log_file.is_some()
        || args.receipts_dir.is_some()
        || args.debug_dump_dir.is_some()
        || args.attribution.is_some()
        || !args.allow_client_upstream.is_empty()
        || args.idle_exit_secs.is_some()
        || args.no_compress
        || args.observe
        || args.http_proxy.is_some()
        || args.no_env_proxy
        || !args.uses_default_forwarding_limits()
        || !args.uses_default_upstream_transport()
        || !args.uses_default_tls_trust()
        || resolved.policy.deadline_ms().ok()?.is_some()
        || ambient_proxy_applies(upstream, |name| std::env::var(name).ok())
        || args.cache_mode != "stable"
        || args.fidelity != "lossless"
    {
        return None;
    }
    let allow = (resolved.sources["compressors"] != ProxySource::Default)
        .then_some(args.compressors.as_slice());
    let disabled = CompressorControls::load_host(args.config.as_deref())
        .ok()?
        .resolve_allowlist(allow, &args.disable)
        .ok()?;
    if !disabled.is_empty() || args.compressors.iter().any(|id| id == "mixed_sections") {
        return None;
    }
    let preset = proxy_preset(&args.preset, resolved.sources["preset"]).ok()?;
    let uncompressed_client_usage = args.client_usage == super::UNCOMPRESSED_CLIENT_USAGE;
    let upstream_sha256 = hex_sha256(upstream.as_bytes());
    let ports = if port == 0 {
        registered_ports()
    } else {
        vec![port]
    };
    ports
        .into_iter()
        .filter_map(read_held_run)
        .filter(|run| {
            let id = &run.identity;
            run.bind.ip() == Ipv4Addr::LOCALHOST
                && id.reusable
                && !id.copilot_passthrough
                && id.claude_cloud.is_none()
                && id.reuse_contract == Some(LAUNCH_REUSE_CONTRACT)
                && id.service == "tokenfold-proxy"
                && id.version == env!("CARGO_PKG_VERSION")
                && id.preset == preset
                && id.uncompressed_client_usage == uncompressed_client_usage
                && id.pid != 0
                && !id.instance_id.is_empty()
                && id.upstream_sha256 == upstream_sha256
        })
        .take(4)
        .find_map(|run| still_serving(&run, Duration::from_secs(1)).then_some(run.bind))
}

pub(super) fn find_service(profile: Profile) -> Option<SocketAddr> {
    join_profile(
        || active_profile(profile),
        |root| read_held_run_in(root, PROFILE_PORT),
        |root, run| still_serving_in(root, run, Duration::from_secs(1)),
    )
}

fn join_profile(
    mut profile: impl FnMut() -> Option<ActiveProfile>,
    read: impl FnOnce(&Path) -> Option<ProxyRun>,
    verify: impl FnOnce(&Path, &ProxyRun) -> bool,
) -> Option<SocketAddr> {
    let service = profile()?;
    let run = read(&service.registry)?;
    let id = &run.identity;
    if run.bind != SocketAddr::from((Ipv4Addr::LOCALHOST, PROFILE_PORT))
        || !id.registered
        || !id.reusable
        || id.reuse_contract != Some(LAUNCH_REUSE_CONTRACT)
        || id.service != "tokenfold-proxy"
        || id.version != env!("CARGO_PKG_VERSION")
        || id.preset != Preset::Balanced
        || id.pid != service.pid
        || id.instance_id.is_empty()
        || !id.uncompressed_client_usage
        || id.codex_api_key_only
        || id.copilot_passthrough
        || id.claude_cloud.is_some()
        || id.upstream_sha256 != hex_sha256(super::CLAUDE_UPSTREAM.as_bytes())
        || !verify(&service.registry, &run)
        || profile().as_ref() != Some(&service)
    {
        return None;
    }
    Some(run.bind)
}

/// Match the pinned proxy client's environment decision without linking its transport.
fn ambient_proxy_applies(upstream: &str, env: impl Fn(&str) -> Option<String>) -> bool {
    if ![
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .into_iter()
    .filter_map(&env)
    .any(|value| supported_proxy_uri(&value))
    {
        return false;
    }
    let Ok(origin) = upstream.parse::<http::Uri>() else {
        return true;
    };
    let Some(host) = origin.host() else {
        return true;
    };
    if host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
    {
        return false;
    }
    !["NO_PROXY", "no_proxy"]
        .into_iter()
        .find_map(env)
        .is_some_and(|rules| bypasses_proxy(host, &rules))
}

fn supported_proxy_uri(raw: &str) -> bool {
    raw.parse::<http::Uri>().is_ok_and(|uri| {
        uri.authority().is_some()
            && uri.scheme_str().is_none_or(|scheme| {
                matches!(
                    scheme.to_ascii_lowercase().as_str(),
                    "http" | "https" | "socks4" | "socks4a" | "socks" | "socks5" | "socks5h"
                )
            })
    })
}

fn bypasses_proxy(host: &str, rules: &str) -> bool {
    let host = host.to_ascii_lowercase();
    // Use the client's literal comma-separated expressions, without trimming or CIDR parsing.
    rules.split(',').any(|rule| {
        let rule = rule.to_ascii_lowercase();
        if let Some(suffix) = rule.strip_prefix('*') {
            host.ends_with(suffix)
        } else if rule.starts_with('.') {
            host.ends_with(&rule)
        } else if let Some(prefix) = rule.strip_suffix('*') {
            host.starts_with(prefix)
        } else if rule.ends_with('.') {
            host.starts_with(&rule)
        } else {
            host == rule
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_reuse_requires_same_namespace_manager_pid_and_full_health_verification() {
        use crate::service::ActiveProfile;
        use std::path::PathBuf;
        use tokenfold_core::{
            Preset,
            proxy_registry::{ProxyIdentity, ProxyRun},
        };

        let profile = ActiveProfile {
            registry: PathBuf::from("isolated-registry"),
            pid: 42,
            unit_sha256: "trusted".into(),
        };
        let mut run = ProxyRun {
            bind: "127.0.0.1:8787".parse().unwrap(),
            identity: ProxyIdentity::new(
                env!("CARGO_PKG_VERSION"),
                Preset::Balanced,
                hex_sha256(super::super::CLAUDE_UPSTREAM.as_bytes()),
                true,
            ),
        };
        run.identity.pid = 42;
        run.identity.uncompressed_client_usage = true;
        run.identity.reusable = true;
        run.identity.reuse_contract = Some(LAUNCH_REUSE_CONTRACT);
        let verified =
            |root: &std::path::Path, actual: &ProxyRun| root == profile.registry && actual == &run;
        let read = |root: &std::path::Path| {
            (root == profile.registry).then(|| ProxyRun {
                bind: run.bind,
                identity: run.identity.clone(),
            })
        };
        assert_eq!(
            join_profile(|| Some(profile.clone()), read, verified),
            Some(run.bind)
        );
        assert!(join_profile(|| Some(profile.clone()), read, |_, _| false).is_none());
        let mut attempts = 0;
        assert!(
            join_profile(
                || {
                    attempts += 1;
                    Some(ActiveProfile {
                        registry: profile.registry.clone(),
                        pid: 41 + attempts,
                        unit_sha256: profile.unit_sha256.clone(),
                    })
                },
                read,
                verified
            )
            .is_none()
        );
        let mut unexpected = false;
        assert!(
            join_profile(
                || Some(ActiveProfile {
                    pid: 7,
                    ..profile.clone()
                }),
                read,
                |_, _| {
                    unexpected = true;
                    true
                }
            )
            .is_none()
        );
        assert!(!unexpected);
    }

    #[test]
    fn ambient_gateway_only_blocks_reuse_where_it_affects_egress() {
        let read = |name: &str| match name {
            "ALL_PROXY" => Some("unsupported://proxy.invalid".into()),
            "https_proxy" => Some("proxy.invalid:9000".into()),
            "NO_PROXY" => Some("excluded.invalid".into()),
            "no_proxy" => Some("*".into()),
            _ => None,
        };
        assert!(!ambient_proxy_applies("https://127.0.0.1:8000", read));
        assert!(!ambient_proxy_applies("https://[::1]:8000", read));
        assert!(!ambient_proxy_applies("https://excluded.invalid", read));
        assert!(ambient_proxy_applies("https://different.invalid", read));
        assert!(ambient_proxy_applies("invalid upstream", read));
        assert!(!ambient_proxy_applies("invalid upstream", |_| None));
    }

    #[test]
    fn gateway_uri_and_no_proxy_match_the_locked_client() {
        for value in [
            "",
            "/path",
            "proxy.invalid",
            "proxy.invalid:8000",
            "http://proxy.invalid",
            "HTTPS://proxy.invalid/",
            "socks://proxy.invalid",
            "socks4://proxy.invalid",
            "socks4a://proxy.invalid",
            "socks5://proxy.invalid",
            "socks5h://proxy.invalid",
            "http://user:placeholder@proxy.invalid:8080/path",
            "unknown://proxy.invalid",
            "http://[::1]:8080",
            "http://proxy.invalid:65536",
            " proxy.invalid ",
        ] {
            assert_eq!(
                supported_proxy_uri(value),
                ureq::Proxy::new(value).is_ok(),
                "{value}"
            );
        }
        for rules in [
            "*",
            "Example.invalid",
            "*.example.invalid",
            ".example.invalid",
            "*invalid",
            "API.*",
            "api.",
            "api*",
            "a*b",
            "*api*",
            "localhost, *.invalid",
            "example.invalid:443",
            "[2001:db8::1]",
            "192.0.2.0/24",
            "",
        ] {
            let mut reference = ureq::Proxy::builder(ureq::ProxyProtocol::Http);
            for rule in rules.split(',') {
                reference = reference.no_proxy(rule);
            }
            let reference = reference.build().unwrap();
            for upstream in [
                "https://example.invalid",
                "https://API.Example.invalid:443/v1",
                "https://myinvalid",
                "https://example.invalid.",
                "https://localhost",
                "https://192.0.2.42",
                "https://[2001:db8::1]",
            ] {
                let uri: http::Uri = upstream.parse().unwrap();
                assert_eq!(
                    bypasses_proxy(uri.host().unwrap(), rules),
                    reference.is_no_proxy(&uri),
                    "{upstream} vs {rules:?}"
                );
            }
        }
    }
}
