use crate::{agent_config, codex_doctor, launch, proxy_discovery::DiscoveredProxy};
use serde_json::{Value, json};
use std::net::SocketAddr;

// Never print a user-defined hostname, userinfo, path, query or fragment.
pub(super) fn safe_base_url(raw: &str) -> Option<String> {
    let url = raw.strip_suffix('/').unwrap_or(raw);
    let origin = url.strip_suffix("/v1").unwrap_or(url);
    if matches!(origin, launch::CLAUDE_UPSTREAM | "https://api.openai.com")
        || ["http://", "https://"].iter().any(|scheme| {
            origin
                .strip_prefix(scheme)
                .and_then(|host| host.parse::<SocketAddr>().ok())
                .is_some_and(|addr| {
                    addr.ip().to_canonical().is_loopback()
                        && addr.port() != 0
                        && !origin.contains('%')
                })
        })
    {
        Some(url.into())
    } else {
        None
    }
}

pub(super) fn inspect(name: &str, proxies: &[DiscoveredProxy]) -> Value {
    let (mut result, key, default) = match name {
        "claude" | "claude-code" => (
            agent_config::doctor_status(),
            "ANTHROPIC_BASE_URL",
            launch::CLAUDE_UPSTREAM,
        ),
        "codex" => (
            codex_doctor::doctor_status(),
            "OPENAI_BASE_URL",
            "https://api.openai.com/v1",
        ),
        _ => return json!({"name":name,"supported":false,"configured":false,"path":null}),
    };
    let env = std::env::var_os(key).filter(|v| !v.is_empty());
    let configured = result["base_url_override"] == true;
    let (source, url) = if name != "codex" && launch::claude_cloud_backend() {
        ("cloud_backend", None)
    } else if configured && env.is_some() {
        ("multiple_overrides", None)
    } else if configured {
        (
            "config",
            result["config_base_url"].as_str().map(str::to_owned),
        )
    } else if let Some(value) = env {
        ("environment", value.to_str().and_then(safe_base_url))
    } else {
        ("default", Some(default.to_owned()))
    };
    if let Some(fields) = result.as_object_mut() {
        fields.remove("config_base_url");
    }
    let verified = url
        .as_deref()
        .and_then(|url| url.strip_prefix("http://"))
        .and_then(|host| {
            host.strip_suffix("/v1")
                .unwrap_or(host)
                .parse::<SocketAddr>()
                .ok()
        })
        .is_some_and(|addr| proxies.iter().any(|p| p.bind == addr));
    result["name"] = name.into();
    result["supported"] = true.into();
    result["base_url"] = url.into();
    result["route_source"] = source.into();
    result["verified_proxy"] = verified.into();
    result
}

pub(super) fn print(status: &Value) {
    let name = status["name"].as_str().unwrap_or_default();
    if status["supported"] != true {
        println!("  agent '{name}': unsupported (supported: claude-code, codex)");
        return;
    }
    let configured = if status["configured"] == true {
        "configured"
    } else {
        "not configured"
    };
    println!(
        "  agent '{name}': {configured}; {} (owned: {}, drift: {})",
        status["status"].as_str().unwrap_or("unavailable"),
        status["owned"],
        status["drift"]
    );
    println!(
        "    base URL: {} ({}; verified proxy: {})",
        status["base_url"].as_str().unwrap_or("withheld or unknown"),
        status["route_source"].as_str().unwrap_or("unknown"),
        status["verified_proxy"]
    );
    if let Some(hook) = status["output_hook"]["status"].as_str() {
        println!("    output hook: {hook}");
    }
    if name == "codex" {
        println!(
            "    provider leftover: {}; CODEX_HOME override: {}",
            status["provider_leftover"], status["home_override"]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn doctor_base_urls_only_disclose_known_origins_and_numeric_loopback() {
        for raw in [
            "https://other.example",
            "http://127.0.0.1:0",
            "http://127.0.0.1:9/private",
            "https://api.openai.com/v1?token=secret",
            "http://private@127.0.0.1:234",
            "https://api.anthropic.com#fragment",
            "http://[::1%2]:80",
        ] {
            assert_eq!(safe_base_url(raw), None);
        }
        for raw in [
            "http://[::1]:9999",
            "http://127.0.0.1:3333/v1",
            "https://api.openai.com/v1",
            "https://api.anthropic.com",
        ] {
            assert_eq!(safe_base_url(raw).as_deref(), Some(raw));
        }
    }
}
