use std::net::SocketAddr;
use std::time::Duration;

use tokenfold_core::Preset;
use tokenfold_core::proxy_registry::{
    MAX_RECORD_BYTES, ProxyIdentity, ProxyRun, read_held_run, registered_ports,
};

#[derive(serde::Serialize)]
pub(super) struct DiscoveredProxy {
    pub(super) bind: SocketAddr,
    pub(super) preset: Preset,
    pub(super) version_matches: bool,
}

pub(super) fn discover() -> Vec<DiscoveredProxy> {
    let local = local_agent(Duration::from_millis(250));
    registered_ports()
        .into_iter()
        .filter_map(read_held_run)
        .filter(|run| {
            run.bind.ip().to_canonical().is_loopback()
                && run.identity.service == "tokenfold-proxy"
                && run.identity.pid != 0
                && !run.identity.instance_id.is_empty()
        })
        .take(4)
        .filter(|run| still_serving(&local, run))
        .map(|run| DiscoveredProxy {
            bind: run.bind,
            preset: run.identity.preset,
            version_matches: run.identity.version == env!("CARGO_PKG_VERSION"),
        })
        .collect()
}

pub(super) fn local_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into()
}

pub(super) fn still_serving(local: &ureq::Agent, run: &ProxyRun) -> bool {
    // Never trust a registry-provided remote destination, even if its lock is held.
    run.bind.ip().to_canonical().is_loopback()
        && health(local, run.bind).as_ref() == Some(&run.identity)
        // Reject a record replaced, or unlocked, during the health request.
        && read_held_run(run.bind.port()).as_ref() == Some(run)
}

fn health(local: &ureq::Agent, addr: SocketAddr) -> Option<ProxyIdentity> {
    let mut response = local.get(format!("http://{addr}/health")).call().ok()?;
    if response.status() != 200 {
        return None;
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RECORD_BYTES)
        .read_to_vec()
        .ok()?;
    serde_json::from_slice(&body).ok()
}
