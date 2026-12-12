use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokenfold_core::config::CompressorControls;
use tokenfold_core::config::proxy::{ProxySource, proxy_preset, resolve_proxy_args};
use tokenfold_core::proxy_registry::{LAUNCH_REUSE_CONTRACT, read_held_run, registered_ports};
use tokenfold_core::retrieval_store::hex_sha256;

use crate::proxy_discovery::{local_agent, still_serving};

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
        || ureq::Proxy::try_from_env().is_some_and(|proxy| ambient_proxy_applies(upstream, &proxy))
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
    if !disabled.is_empty() {
        return None;
    }
    let preset = proxy_preset(&args.preset, resolved.sources["preset"]).ok()?;
    let uncompressed_client_usage = args.client_usage == super::CLAUDE_CLIENT_USAGE;
    let upstream_sha256 = hex_sha256(upstream.as_bytes());
    let ports = if port == 0 {
        registered_ports()
    } else {
        vec![port]
    };
    let local = local_agent(Duration::from_secs(1));

    ports
        .into_iter()
        .filter_map(read_held_run)
        .filter(|run| {
            let id = &run.identity;
            run.bind.ip() == Ipv4Addr::LOCALHOST
                && id.reusable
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
        .find_map(|run| still_serving(&local, &run).then_some(run.bind))
}

fn ambient_proxy_applies(upstream: &str, proxy: &ureq::Proxy) -> bool {
    let Ok(origin) = upstream.parse::<ureq::http::Uri>() else {
        return true;
    };
    let is_numeric_loopback = origin
        .host()
        .and_then(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .is_some_and(|ip| ip.is_loopback());
    !is_numeric_loopback && !proxy.is_no_proxy(&origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_gateway_only_blocks_reuse_where_it_affects_egress() {
        let proxy = ureq::Proxy::builder(ureq::ProxyProtocol::Http)
            .host("proxy.invalid")
            .no_proxy("excluded.invalid")
            .build()
            .unwrap();
        assert!(!ambient_proxy_applies("https://127.0.0.1:8000", &proxy));
        assert!(!ambient_proxy_applies("https://[::1]:8000", &proxy));
        assert!(!ambient_proxy_applies("https://excluded.invalid", &proxy));
        assert!(ambient_proxy_applies("https://different.invalid", &proxy));
    }
}
