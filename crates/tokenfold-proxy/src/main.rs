mod attempt_log;
mod cache_layout;
mod client_usage;
mod context_limit;
mod control;
mod expansion;
mod guard;
mod ingress;
mod model_routes;
mod quota;
mod rate_limit;
mod receipt_store;
mod response_cache;
mod routes;
mod server;
mod spend;
mod steering;
mod thinking;
mod tool_loop;
#[cfg(unix)]
mod uds;
mod upstream;
mod usage;
mod wire_debug;
mod ws_handshake;
mod ws_relay;

use tokenfold_adapters::observation::ObservationPolicy;
use tokenfold_adapters::session::SessionLedger;
use tokenfold_core::private_file;

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use tokenfold_core::config::proxy::{
    ProxyArgsError, ProxySource, ResolvedProxyArgs, proxy_bind_address, proxy_preset,
    resolve_proxy_args,
};
use tokenfold_core::config::{AnalyticsSettings, CompressorControls, RetrievalRetention};
use tokenfold_core::proxy_registry::{
    LAUNCH_CLAUDE_CLOUD_ENV, LAUNCH_CODEX_API_ENV, LAUNCH_COPILOT_ENV, LAUNCH_REUSE_CONTRACT,
    MAX_RECORD_BYTES, ProxyIdentity, ProxyRegistration, ProxyRun,
};
use tokenfold_core::retrieval_store::RetrievalStore;

fn invalid_proxy_args(error: ProxyArgsError) -> ! {
    match error {
        ProxyArgsError::Cli(error) => error.exit(),
        ProxyArgsError::Config(error) => {
            eprintln!("error: {error}");
            std::process::exit(error.exit_code());
        }
    }
}

fn request_shutdown(stopping: &AtomicBool, grace: Duration) {
    if !stopping.swap(true, Ordering::SeqCst) {
        eprintln!("shutdown requested; draining active requests");
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            eprintln!("shutdown deadline exceeded; terminating active requests");
            std::process::exit(6);
        });
    }
}

fn healthcheck_address(bind: &str) -> Option<SocketAddr> {
    let bind: SocketAddr = bind.parse().ok()?;
    let ip = match bind.ip().to_canonical() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip if ip.is_loopback() => ip,
        _ => return None,
    };
    (bind.port() != 0).then(|| SocketAddr::new(ip, bind.port()))
}

fn probe_health(bind: &str) -> Option<()> {
    #[derive(serde::Deserialize)]
    struct Health<'a> {
        status: &'a str,
        service: &'a str,
    }

    let addr = healthcheck_address(bind)?;
    let local: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(1)))
        .max_redirects(0)
        .build()
        .into();
    let mut response = local.get(format!("http://{addr}/health")).call().ok()?;
    if response.status() != 200 {
        return None;
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RECORD_BYTES + 1)
        .read_to_vec()
        .ok()?;
    if body.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let health: Health<'_> = serde_json::from_slice(&body).ok()?;
    (health.status == "ok" && health.service == "tokenfold-proxy").then_some(())
}

// Attribute only explicit service or launcher modes, never provider URLs or request headers.
fn ledger_client(
    claude_service: bool,
    launched: bool,
    codex: bool,
    uncompressed: bool,
) -> Option<&'static str> {
    if launched && codex {
        Some("codex")
    } else if claude_service || (launched && uncompressed) {
        Some("claude")
    } else {
        None
    }
}

fn main() {
    let ResolvedProxyArgs {
        attribution_agent,
        attribution_project,
        attribution_tag,
        args: cli,
        claude_service,
        sources,
        policy: host_policy,
        default_keep_ratio,
        ..
    } = resolve_proxy_args(std::env::args_os().collect())
        .unwrap_or_else(|error| invalid_proxy_args(error));
    #[cfg(not(unix))]
    if cli.uds.is_some() {
        eprintln!("error: --uds is not supported on {}", std::env::consts::OS);
        std::process::exit(2);
    }
    if cli.healthcheck {
        if probe_health(&cli.bind).is_none() {
            eprintln!("error: local Tokenfold proxy health check failed");
            std::process::exit(1);
        }
        return;
    }
    for (allow, disable, source) in [
        (cli.compressors.as_slice(), &[][..], sources["compressors"]),
        (&[][..], cli.disable.as_slice(), sources["disable"]),
    ] {
        if let Err(error) = CompressorControls::validate_flags(allow, disable) {
            if source == ProxySource::Flag {
                eprintln!("error: {error}");
                std::process::exit(error.exit_code());
            }
            eprintln!("error: invalid compressor in inherited proxy settings");
            std::process::exit(5);
        }
    }
    let allow =
        (sources["compressors"] != ProxySource::Default).then_some(cli.compressors.as_slice());
    let disabled_compressors = CompressorControls::load_host(cli.config.as_deref())
        .unwrap_or_else(|error| {
            eprintln!("error: invalid trusted [compression] settings");
            std::process::exit(error.exit_code());
        })
        .resolve_allowlist(allow, &cli.disable)
        .unwrap_or_else(|error| {
            eprintln!("error: unknown compressor ID or invalid selection in trusted [compression] settings");
            std::process::exit(error.exit_code());
        });

    if cli.experimental_line_runs
        && !(sources["representation"] == ProxySource::Flag
            && sources["compressors"] == ProxySource::Flag
            && cli.representation == tokenfold_core::Representation::Folded
            && cli.fidelity == "lossless"
            && cli.compressors.iter().any(|id| id == "line_runs")
            && cli.compressors.iter().enumerate().all(|(i, id)| {
                matches!(id.as_str(), "line_runs" | "path_fold" | "terminal_cleanup")
                    && !cli.compressors[..i].contains(id)
            })
            && !cli.stabilize)
    {
        eprintln!(
            "error: --experimental-line-runs requires --representation folded --compressors line_runs (optionally with path_fold or terminal_cleanup) and lossless fidelity without stabilization"
        );
        std::process::exit(2);
    }
    let experimental_line_runs = cli.experimental_line_runs
        && !disabled_compressors
            .iter()
            .any(|id| matches!(id.as_str(), "line_runs" | "native_folds"));

    // Mixed frames may contain log and JSON folds. Require the complete recipe.
    let mixed_tool_results = sources["representation"] == ProxySource::Flag
        && sources["compressors"] == ProxySource::Flag
        && cli.representation == tokenfold_core::Representation::Folded
        && cli.fidelity == "lossless"
        && [
            "mixed_sections",
            "log_field_fold",
            "json_minify",
            "json_field_fold",
        ]
        .iter()
        .all(|id| {
            cli.compressors.iter().any(|value| value == id)
                && !disabled_compressors.iter().any(|value| value == id)
        });

    if cli.unsafe_disable_redaction {
        eprintln!("error: --unsafe-disable-redaction is forbidden in proxy preset");
        std::process::exit(5);
    }
    let Some(upstream) = cli.upstream.as_deref() else {
        eprintln!("error: configure --upstream, TOKENFOLD_PROXY_UPSTREAM or [proxy].upstream");
        std::process::exit(2);
    };
    let codex_api_key_only = cli.launch_stdio
        && std::env::var_os(LAUNCH_CODEX_API_ENV).is_some_and(|value| value == "1");
    let copilot_passthrough =
        cli.launch_stdio && std::env::var_os(LAUNCH_COPILOT_ENV).is_some_and(|value| value == "1");
    let claude_cloud = cli
        .launch_stdio
        .then(|| std::env::var_os(LAUNCH_CLAUDE_CLOUD_ENV))
        .flatten();
    if claude_cloud.is_some()
        && (codex_api_key_only
            || copilot_passthrough
            || !cli.stateless
            || cli.no_compress
            || cli.observe
            || cli.client_usage != "uncompressed"
            || cli.uds.is_some()
            || cli.mcp_http
            || !cli.route_headers.is_empty()
            || cli.upstream_provider.is_some()
            || cli.http_proxy.is_some()
            || cli.model_routes.is_some()
            || cli.ca_bundle.is_some())
    {
        eprintln!("error: Claude cloud requires owned stateless direct routing without overrides");
        std::process::exit(5);
    }
    if copilot_passthrough
        && (codex_api_key_only
            || !cli.stateless
            || !cli.no_compress
            || cli.client_usage != "provider"
            || cli.uds.is_some()
            || cli.mcp_http
            || !cli.route_headers.is_empty()
            || cli.upstream_provider.is_some()
            || cli.http_proxy.is_some()
            || cli.model_routes.is_some()
            || cli.allow_trim
            || cli.auto_cache_control
            || cli.envelope_minify
            || cli.tool_schema.is_some()
            || cli.retry_max_attempts > 0)
    {
        eprintln!(
            "error: Copilot BYOK requires stateless direct passthrough with provider usage and no routing overrides, retries or rewrites"
        );
        std::process::exit(5);
    }
    if codex_api_key_only && !cli.route_headers.is_empty() {
        eprintln!("error: Codex launcher-owned proxy does not accept operator route headers");
        std::process::exit(5);
    }
    let mut routes = routes::Routes::parse(
        upstream,
        &cli.routes,
        &cli.allow_client_upstream,
        cli.insecure_upstream,
    )
    .unwrap_or_else(|message| {
        eprintln!("error: {message}");
        std::process::exit(5);
    });
    routes.set_default_provider(cli.upstream_provider.as_deref());
    routes
        .bind_headers(&cli.route_headers)
        .unwrap_or_else(|message| {
            eprintln!("error: {message}");
            std::process::exit(5);
        });
    let default_tls_trust = cli.uses_default_tls_trust();
    let tls_roots = upstream::tls_roots(cli.ca_bundle.as_deref()).unwrap_or_else(|message| {
        eprintln!("error: {message}");
        std::process::exit(5);
    });
    let bind_addr = proxy_bind_address(&cli.bind, sources["bind"])
        .unwrap_or_else(|error| invalid_proxy_args(error));
    let remote_bind = !bind_addr.ip().to_canonical().is_loopback();
    let single_upstream = cli.routes.is_empty() && cli.allow_client_upstream.is_empty();
    if cli.launch_stdio && (remote_bind || !single_upstream) {
        eprintln!("error: launcher-owned proxy requires a loopback bind and one upstream");
        std::process::exit(5);
    }
    let numeric_loopback_default =
        cli.routes.is_empty() && routes.upstream("/").is_numeric_loopback();
    let direct_loopback = single_upstream && numeric_loopback_default;
    let default_uses_tls = routes.upstream("/").uses_tls();
    let outbound_proxy = upstream::provider_proxy(
        cli.http_proxy.as_deref(),
        !cli.no_env_proxy && !direct_loopback,
    )
    .unwrap_or_else(|message| {
        eprintln!("error: {message}");
        std::process::exit(5);
    });
    if routes.codex_chatgpt() {
        let local_fixture = direct_loopback
            && !default_uses_tls
            && cli.insecure_upstream
            && upstream
                .parse::<ureq::http::Uri>()
                .is_ok_and(|uri| uri.path() == "/" && uri.query().is_none());
        if !(local_fixture || (upstream == "https://chatgpt.com" && default_tls_trust))
            || remote_bind
            || !single_upstream
            || cli.uds.is_some()
            || cli.mcp_http
            || !cli.stateless
            || cli.client_usage != "provider"
            || cli.no_compress
            || cli.observe
            || cli.websocket_relay
            || cli.model_routes.is_some()
            || !cli.route_headers.is_empty()
            || cli.retry_max_attempts != 0
            || outbound_proxy.is_some()
            || cli.http_proxy.is_some()
            || cli.ca_bundle.is_some()
        {
            eprintln!(
                "error: codex-chatgpt requires stateless loopback, direct https://chatgpt.com or a numeric HTTP loopback fixture, provider usage and no route overrides, relay or retries"
            );
            std::process::exit(5);
        }
    }
    let claude_cloud = claude_cloud.map(|backend| {
        let backend = backend.to_str().unwrap_or_default();
        let expected = tokenfold_core::proxy_registry::claude_cloud_origin(backend);
        let mock = direct_loopback && !default_uses_tls && upstream.parse::<ureq::http::Uri>().is_ok_and(|uri| uri.path() == "/");
        if outbound_proxy.is_some() || expected.as_deref().is_none_or(|origin| !mock && upstream != origin) {
            eprintln!("error: invalid Claude cloud backend or upstream; expected the direct regional or resource origin");
            std::process::exit(5);
        }
        backend.to_owned()
    });
    let claude_vertex_prefix = (claude_cloud.as_deref() == Some("vertex")).then(|| {
        // Project and location were validated while deriving the pinned origin.
        let project = std::env::var("ANTHROPIC_VERTEX_PROJECT_ID").expect("validated project");
        let region = std::env::var("CLOUD_ML_REGION").expect("validated region");
        format!("/v1/projects/{project}/locations/{region}/publishers/anthropic/models/")
    });
    if copilot_passthrough && outbound_proxy.is_some() {
        eprintln!("error: Copilot BYOK requires a direct upstream");
        std::process::exit(5);
    }
    let websocket = cli.websocket_relay.then(|| {
        if remote_bind || cli.launch_stdio || claude_service || !single_upstream
            || (!default_uses_tls && !direct_loopback) || outbound_proxy.is_some()
            || !cli.route_headers.is_empty() || cli.upstream_provider.is_some()
            || cli.model_routes.is_some() || cli.output_steering.is_some()
            || cli.budget_micros().is_some() || cli.rpm.is_some() || cli.tpm.is_some()
            || cli.connect_timeout_secs.is_some() || cli.response_timeout_secs.is_some()
            || cli.stream_timeout_secs.is_some() || cli.receipts_dir.is_some()
        {
            eprintln!("error: --websocket-relay requires standalone local service, one direct HTTPS or numeric loopback upstream, no route overrides, model routing, steering, budgets, rate limits, receipts or phase timeouts");
            std::process::exit(5);
        }
        let ureq::tls::RootCerts::Specific(certs) = &tls_roots else {
            unreachable!("tls_roots supplies explicit certificates")
        };
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(certs.iter().map(|cert| rustls::pki_types::CertificateDer::from(cert.der())));
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        eprintln!("warning: WebSocket frames bypass HTTP redaction, compression and token accounting");
        ws_relay::Settings {
            timeout: Duration::from_secs(cli.upstream_timeout_secs),
            tls: Arc::new(tls),
        }
    });
    // Exact-origin selections may use an ambient gateway without changing egress for the
    // preexisting standalone numeric-loopback default.
    let direct_default_request =
        numeric_loopback_default && cli.http_proxy.is_none() && outbound_proxy.is_some();
    if cli.launch_stdio && !default_uses_tls && (!direct_loopback || outbound_proxy.is_some()) {
        eprintln!(
            "error: launcher-owned proxy requires direct numeric loopback for a plaintext upstream"
        );
        std::process::exit(5);
    }
    if remote_bind && !cli.allow_non_loopback_bind {
        eprintln!(
            "error: refusing to bind non-loopback address {bind_addr} without --allow-non-loopback-bind"
        );
        std::process::exit(5);
    }
    let mut admission = guard::Admission::load(
        &cli.allowed_hosts,
        cli.token_file.as_deref(),
        cli.allow_unauthenticated_bind,
    )
    .unwrap_or_else(|message| {
        eprintln!("error: {message}");
        std::process::exit(5);
    });
    if cli.mcp_http && cli.launch_stdio && cli.token_file.is_some() {
        eprintln!("error: launcher MCP needs a session token, not a configured token file");
        std::process::exit(5);
    }
    if cli.mcp_http && !admission.permits_mcp_listener(bind_addr) {
        eprintln!(
            "error: --mcp-http requires a loopback TCP bind and --token-file or TOKENFOLD_PROXY_TOKEN"
        );
        std::process::exit(5);
    }
    if codex_api_key_only && !cli.stateless {
        eprintln!("error: Codex launcher-owned proxy must be stateless");
        std::process::exit(5);
    }
    if codex_api_key_only || copilot_passthrough {
        let name = if copilot_passthrough {
            "COPILOT_PROVIDER_API_KEY"
        } else {
            "CODEX_API_KEY"
        };
        std::env::var(name)
            .ok()
            .and_then(|key| admission.require_launch_key(&key).ok())
            .unwrap_or_else(|| {
                eprintln!("error: missing or invalid {name}");
                std::process::exit(5);
            });
    }
    if remote_bind && !admission.permits_remote_bind() {
        eprintln!(
            "error: non-loopback bind requires --token-file or TOKENFOLD_PROXY_TOKEN (or explicit --allow-unauthenticated-bind)"
        );
        std::process::exit(5);
    }
    let preset = proxy_preset(&cli.preset, sources["preset"])
        .unwrap_or_else(|error| invalid_proxy_args(error));

    if remote_bind && !admission.authenticate_remote() {
        eprintln!(
            "warning: non-loopback routes have no client authentication; require an authenticated gateway and network isolation (including retrieval routes)"
        );
    }
    #[cfg(unix)]
    let socket = cli.uds.as_deref().map(|path| {
        uds::prepare(path).unwrap_or_else(|_| {
            eprintln!("error: --uds needs an absolute socket path in a safe owner-only proxy run directory");
            std::process::exit(5);
        })
    });
    let workers = cli.worker_count();
    let queue_capacity = cli.effective_queue_capacity();
    let model_routes = cli.model_routes.as_deref().map(|file| {
        model_routes::ModelRoutes::load(file, cli.enforce_model_routes).unwrap_or_else(|| {
            eprintln!("error: expected a nonempty JSON map of supported lower-cost model routes");
            std::process::exit(5);
        })
    });
    let spend_budget = cli
        .budget_micros()
        .map(|micros| spend::Budget::new(micros, &cli.budget_period, &cli.budget_estimated_basis));
    let default_forwarding_limits = cli.uses_default_forwarding_limits();
    let default_upstream_transport = cli.uses_default_upstream_transport();
    let session_ttl = Duration::from_secs(cli.observation_session_ttl_secs);
    let sessions = match cli.observation_ledger_path {
        Some(path) => {
            SessionLedger::open_persistent(path, session_ttl, cli.observation_max_sessions)
                .unwrap_or_else(|_| {
                    eprintln!("error: could not open observation ledger");
                    std::process::exit(5)
                })
        }
        None => SessionLedger::new(session_ttl, cli.observation_max_sessions),
    };
    let sessions = match cli.observation_cache_dir {
        Some(directory) => sessions
            .with_recompression_cache_dir(&directory)
            .unwrap_or_else(|_| {
                eprintln!("error: could not open the private observation cache directory");
                std::process::exit(5)
            }),
        None => sessions,
    };
    let mut analytics =
        AnalyticsSettings::load_host(cli.config.as_deref()).unwrap_or_else(|error| {
            eprintln!("error: invalid trusted [analytics] settings");
            std::process::exit(error.exit_code());
        });
    analytics.enabled &= !cli.stateless;
    let deadline_ms = host_policy.deadline_ms().unwrap_or_else(|error| {
        eprintln!("error: invalid proxy compression deadline");
        std::process::exit(error.exit_code());
    });
    let retrieval_retention = RetrievalRetention {
        ttl_seconds: cli.retrieval_ttl_secs,
        max_store_bytes: cli.retrieval_max_store_bytes,
        gc_interval_secs: cli.retrieval_gc_interval_secs,
    };
    let backend = cli
        .retrieval_backend
        .as_deref()
        .unwrap_or(if cli.stateless {
            "memory"
        } else {
            "filesystem"
        });
    let mut store_path = cli.retrieval_store_path;
    if backend == "filesystem" && store_path.is_none() {
        let default = tokenfold_core::retrieval_store::default_store_path();
        if !default.is_absolute() {
            eprintln!(
                "error: implicit retrieval store needs an absolute data or home directory; use --retrieval-store-path"
            );
            std::process::exit(5);
        }
        store_path = Some(default);
    }
    let retrieval_store =
        RetrievalStore::open(backend, "sha256", store_path).unwrap_or_else(|error| {
            eprintln!("error: {error}");
            std::process::exit(error.exit_code());
        });
    let mut identity = ProxyIdentity::new(
        env!("CARGO_PKG_VERSION"),
        preset,
        routes.default_fingerprint(),
        !cli.stateless && cli.uds.is_none(),
    );
    let ambient_egress = outbound_proxy.as_ref().is_some_and(|proxy| {
        upstream
            .parse::<ureq::http::Uri>()
            .map_or(true, |origin| !proxy.is_no_proxy(&origin))
    });
    identity.uncompressed_client_usage = cli.client_usage == "uncompressed";
    identity.codex_api_key_only = codex_api_key_only;
    identity.copilot_passthrough = copilot_passthrough;
    identity.claude_cloud = claude_cloud;
    identity.reusable = identity.registered
        && !cli.mcp_http
        && !cli.launch_stdio
        && !remote_bind
        && single_upstream
        && cli.idle_exit_secs.is_none()
        && !cli.no_compress
        && !cli.observe
        && !experimental_line_runs
        && !mixed_tool_results
        && disabled_compressors.is_empty()
        && cli.route_headers.is_empty()
        && cli.upstream_provider.is_none()
        && cli.log_file.is_none()
        && cli.receipts_dir.is_none()
        && cli.debug_dump_dir.is_none()
        && cli.attribution.is_none()
        && !cli.no_env_proxy
        && cli.http_proxy.is_none()
        && !ambient_egress
        && cli.cache_mode == "stable"
        && cli.fidelity == "lossless"
        && default_forwarding_limits
        && default_upstream_transport
        && default_tls_trust
        && deadline_ms.is_none()
        && (default_uses_tls || direct_loopback);
    identity.reuse_contract = identity.reusable.then_some(LAUNCH_REUSE_CONTRACT);
    let tool_policy = host_policy.tool_policy().unwrap_or_else(|error| {
        eprintln!("error: {error}");
        std::process::exit(error.exit_code());
    });
    let attempt_log = cli.log_file.as_deref().map(|path| {
        attempt_log::AttemptLog::open(path, attempt_log::MAX_BYTES)
            .map(Arc::new)
            .unwrap_or_else(|_| {
                eprintln!("error: could not open or lock the owner-only proxy attempt log");
                std::process::exit(5);
            })
    });
    let receipts = cli.receipts_dir.as_deref().map(|path| {
        receipt_store::ReceiptStore::open(path, receipt_store::LIMIT).unwrap_or_else(|_| {
            eprintln!("error: could not open or lock the private proxy receipt directory");
            std::process::exit(5);
        })
    });
    let wire_debug = cli.debug_dump_dir.as_deref().map(|path| {
        wire_debug::WireDebug::open(path).unwrap_or_else(|_| {
            eprintln!("error: could not open or lock the private wire snapshot directory");
            std::process::exit(5);
        })
    });
    let select_runtime = cli.select_runtime.as_deref().map(|path| {
        Arc::new(
            tokenfold_adapters::hybrid_runtime::HybridRuntime::new(path).unwrap_or_else(|error| {
                eprintln!("error: {error}");
                std::process::exit(2)
            }),
        )
    });
    let config = server::ProxyConfig {
        select_runtime,
        claude_vertex_prefix,
        wire_debug,
        attribution_agent,
        attribution_project,
        attribution_tag,
        started_at: std::time::Instant::now(),
        service_profile: claude_service.then_some("claude"),
        ledger_client: ledger_client(
            claude_service,
            cli.launch_stdio,
            codex_api_key_only,
            identity.uncompressed_client_usage,
        ),
        identity,
        attempt_log,
        receipts,
        context_limits: context_limit::Limits::default(),
        metrics: control::Metrics::default(),
        quota: quota::Quota::default(),
        model_routes,
        spend_budget,
        response_cache: cli.response_cache.then(response_cache::Cache::default),
        rate_limit: rate_limit::RateLimit::new(cli.rpm, cli.tpm),
        idle_exit: cli.idle_exit_secs.map(Duration::from_secs),
        workers,
        queue_capacity,
        upstream_agent: upstream::agent(
            upstream::Timeouts {
                exchange: Duration::from_secs(cli.upstream_timeout_secs),
                connect: cli.connect_timeout_secs.map(Duration::from_secs),
                response: cli.response_timeout_secs.map(Duration::from_secs),
                stream: cli.stream_timeout_secs.map(Duration::from_secs),
            },
            tls_roots,
            outbound_proxy,
            cli.retry_max_attempts > 0,
            upstream::PoolLimits {
                total: cli.upstream_pool_max_idle,
                per_host: cli.upstream_pool_max_idle_per_host,
            },
        ),
        websocket,
        direct_default_request,
        retry_max_attempts: cli.retry_max_attempts,
        routes,
        admission,
        mcp_http: cli.mcp_http,
        max_body_bytes: cli.max_body_bytes,
        max_compress_bytes: cli.max_compress_bytes,
        compress: !cli.no_compress,
        observe: cli.observe,
        preset,
        target_tokens: cli.target_tokens,
        default_keep_ratio,
        deadline_ms,
        thresholds: host_policy.thresholds,
        reserve_output_tokens: host_policy.reserve_output_tokens,
        role_policy: host_policy.role_policy,
        tool_policy,
        representation: cli.representation,
        experimental_line_runs,
        mixed_tool_results,
        disabled_compressors,
        retrieval_store: Arc::new(retrieval_store),
        retrieval_activity: Default::default(),
        retrieval_retention,
        steering: cli.output_steering.map(|level| {
            steering::Pins::open(level, cli.output_holdout).unwrap_or_else(|_| {
                eprintln!("error: could not open or lock private output steering pins");
                std::process::exit(5);
            })
        }),
        retrieve_tool: cli.retrieve_tool,
        expansions: cli.expand_budget_tokens.map(server::Expansions::new),
        allow_trim: cli.allow_trim,
        auto_cache_control: cli.auto_cache_control,
        cache_advisor: cli.cache_advisor,
        stabilize: cli.stabilize,
        compact_tools: cli.tool_schema.is_some(),
        reversible_forwarding: cli.fidelity == "reversible",
        stable_cache: cli.cache_mode == "stable",
        envelope_minify: cli.envelope_minify,
        observations: ObservationPolicy {
            enabled: true,
            min_content_tokens: cli.observation_min_content_bytes,
        },
        sessions,
        analytics,
        turns: Default::default(),
        #[cfg(test)]
        panic_next_compression: AtomicBool::new(false),
    };

    // Budgeted forwarding needs the default counter for mandatory redaction
    // or accounting even when no optional rewrite can run.
    if config.compress && config.deadline_ms.is_some() {
        tokenfold_core::models::prepare_forwarding_estimators();
    }

    let tcp = || ingress::Listener::tcp(bind_addr);
    #[cfg(unix)]
    let listener = socket.as_deref().map_or_else(tcp, uds::listen);
    #[cfg(not(unix))]
    let listener = tcp();
    let http_server = match listener {
        Ok(s) => s,
        Err(e) => {
            if cli.uds.is_some() {
                eprintln!("error: failed to bind Unix socket: {e}");
            } else {
                eprintln!("error: failed to bind {}: {e}", cli.bind);
            }
            std::process::exit(6);
        }
    };
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stopping);
    let grace = Duration::from_secs(cli.shutdown_timeout_secs);
    if let Err(error) = ctrlc::set_handler(move || request_shutdown(&signal, grace)) {
        eprintln!("error: cannot install shutdown handler: {error}");
        drop(http_server);
        std::process::exit(6);
    }
    // Publish and report the address assigned by the kernel, not the requested port zero.
    let tcp_address = http_server.tcp_address();
    let registration = tcp_address.filter(|_| config.identity.registered).map(|address| {
        ProxyRegistration::publish(address, &config.identity).unwrap_or_else(|_| {
            eprintln!("error: could not publish proxy run file; check the data directory or use --stateless");
            std::process::exit(5);
        })
    });
    if cli.launch_stdio {
        let ready = ProxyRun {
            bind: tcp_address.expect("the launcher protocol requires a TCP socket"),
            identity: config.identity.clone(),
        };
        let mut parent = io::stdout().lock();
        let published = serde_json::to_writer(&mut parent, &ready)
            .map_err(io::Error::other)
            .and_then(|()| parent.write_all(b"\n"))
            .and_then(|()| parent.flush());
        if published.is_err() {
            drop(registration);
            eprintln!("error: could not report readiness to the launcher");
            std::process::exit(6);
        }
        let owner = Arc::clone(&stopping);
        std::thread::spawn(move || {
            // The parent owns the write end; EOF also arrives when it crashes. There are no commands on this pipe.
            let _ = io::stdin().lock().read(&mut [0]);
            request_shutdown(&owner, grace);
        });
    }
    let address = tcp_address.map_or_else(|| "Unix socket".into(), |address| address.to_string());
    eprintln!(
        "tokenfold-proxy listening on {address} -> {}",
        config.routes.default_host()
    );
    let _maintenance = config.analytics.start_maintenance();
    let result = server::run(Arc::new(config), http_server, stopping, grace);
    drop(registration);
    if let Err(error) = result {
        eprintln!("error: proxy ingress stopped: {error}");
        std::process::exit(6);
    }
}

#[cfg(test)]
mod tests {
    use super::{healthcheck_address, ledger_client};

    #[test]
    fn ledger_labels_require_a_service_or_owned_launcher() {
        assert_eq!(ledger_client(false, false, false, true), None);
        assert_eq!(ledger_client(false, true, false, false), None);
        assert_eq!(ledger_client(false, true, true, false), Some("codex"));
        assert_eq!(ledger_client(false, true, true, true), Some("codex"));
        assert_eq!(ledger_client(false, true, false, true), Some("claude"));
        assert_eq!(ledger_client(true, false, false, true), Some("claude"));
    }

    #[test]
    fn proxy_healthcheck_addresses_are_numeric_loopback_only() {
        for (bind, destination) in [
            ("0.0.0.0:8787", "127.0.0.1:8787"),
            ("[::]:8787", "[::1]:8787"),
        ] {
            assert_eq!(
                healthcheck_address(bind),
                Some(destination.parse().unwrap())
            );
        }
        for bind in ["127.0.0.1:0", "203.0.113.1:8787", "localhost:8787"] {
            assert_eq!(healthcheck_address(bind), None);
        }
    }
}
