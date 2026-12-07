mod guard;
mod server;
mod upstream;

use tokenfold_adapters::observation::ObservationPolicy;
use tokenfold_adapters::session::SessionLedger;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use clap::Parser;
use tokenfold_core::config::{
    AnalyticsSettings, CompressorControls, PolicySection, RetrievalRetention,
};
use tokenfold_core::retrieval_store::RetrievalStore;
use tokenfold_core::{Preset, Representation};

/// HTTP proxy that compresses provider-shaped JSON requests before forwarding them upstream.
/// Deliberately a separate binary rather than a `tokenfold` subcommand, so the HTTP server and
/// its network surface stay out of the CLI.
#[derive(Parser)]
#[command(name = "tokenfold-proxy", version, about)]
struct Cli {
    /// Read settings from this host-managed config file.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Explicit data representation for the compression route and opted-in observations.
    #[arg(long, default_value = "json")]
    representation: Representation,
    /// Upstream base URL (e.g. <https://api.openai.com>). Fixed at process start; no request
    /// header or body field can redirect it (SSRF invariant).
    #[arg(long)]
    upstream: String,
    /// Address to bind. Defaults to loopback; use --allow-non-loopback-bind to change that.
    #[arg(long, default_value = "127.0.0.1:8787")]
    bind: String,
    /// Allow a plain http:// upstream (default requires https://).
    #[arg(long)]
    insecure_upstream: bool,
    /// Allow binding a non-loopback address.
    #[arg(long)]
    allow_non_loopback_bind: bool,
    /// Read the remote-client proxy token from a file instead of TOKENFOLD_PROXY_TOKEN.
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Additional allowed HTTP Host value (repeatable; optional port).
    #[arg(long = "allowed-host")]
    allowed_hosts: Vec<String>,
    /// Permit remote clients without a token (only behind a trusted gateway).
    #[arg(long, requires = "allow_non_loopback_bind")]
    allow_unauthenticated_bind: bool,
    /// Reject request bodies larger than this many bytes.
    #[arg(long, default_value_t = 100 * 1024 * 1024)]
    max_body_bytes: usize,
    /// Worker count (default: CPU count clamped to 2-16).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=256))]
    workers: Option<u16>,
    /// Pending application requests (default: twice the worker count).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=1024))]
    queue_capacity: Option<u16>,
    /// Whole upstream exchange deadline, including SSE body (not an idle timeout).
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=86400))]
    upstream_timeout_secs: u64,
    /// Drain deadline after a termination signal; forced exit is code 6.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=300))]
    shutdown_timeout_secs: u64,
    /// Disable request-body compression (pure passthrough proxy).
    #[arg(long)]
    no_compress: bool,
    /// Restrict optional compressors to these comma-separated IDs.
    #[arg(long, value_delimiter = ',')]
    compressors: Vec<String>,
    /// Disable these optional compressors, even if allowlisted.
    #[arg(long, value_delimiter = ',')]
    disable: Vec<String>,
    #[arg(long, default_value = "balanced")]
    preset: String,
    #[arg(long)]
    target_tokens: Option<usize>,
    /// Always rejected: secret redaction cannot be disabled in proxy preset.
    #[arg(long = "unsafe-disable-redaction", hide = true)]
    unsafe_disable_redaction: bool,
    /// Retrieval-store backend used by `/v1/retrieve*` and `X-TokenFold-Store-Originals`.
    #[arg(long)]
    retrieval_backend: Option<String>,
    /// Retrieval-store filesystem root override; defaults to the standard XDG-based path.
    #[arg(long)]
    retrieval_store_path: Option<PathBuf>,
    /// How long new originals are retrievable, in seconds.
    #[arg(long)]
    retrieval_ttl_secs: Option<u64>,
    /// Seconds between background retrieval-store sweeps (default: 3600; 0 disables).
    #[arg(long)]
    retrieval_gc_interval_secs: Option<u64>,
    /// Enable lossless tool-result observation compression on /v1/chat/completions. Off by
    /// default: it rewrites request bodies, so an operator opts in explicitly.
    #[arg(long)]
    observations: bool,
    /// Skip tool results smaller than this many bytes. Below the threshold, re-encoding and
    /// validation cost more than the compression can save.
    #[arg(long, default_value_t = 0)]
    observation_min_content_bytes: usize,
    /// How long a session's committed observations are remembered. After this, a replayed
    /// session is treated as unknown: no idempotence and no cross-turn claim.
    #[arg(long, default_value_t = 3600)]
    observation_session_ttl_secs: u64,
    /// Most sessions tracked at once, so a caller cannot grow the map with session ids.
    #[arg(long, default_value_t = 4096)]
    observation_max_sessions: usize,
    /// Persist observation fingerprints across restarts. Host-owned, exclusively locked file.
    #[arg(long, requires = "observations")]
    observation_ledger_path: Option<PathBuf>,
}

fn main() {
    let cli = Cli::parse();
    let disabled_compressors = CompressorControls::validate_flags(&cli.compressors, &cli.disable)
        .and_then(|()| CompressorControls::load_host(cli.config.as_deref()))
        .and_then(|controls| controls.resolve(&cli.compressors, &cli.disable))
        .unwrap_or_else(|error| {
            eprintln!("error: {error}");
            std::process::exit(error.exit_code());
        });

    if cli.unsafe_disable_redaction {
        eprintln!("error: --unsafe-disable-redaction is forbidden in proxy preset");
        std::process::exit(5);
    }
    let upstream =
        upstream::Upstream::parse(&cli.upstream, cli.insecure_upstream).unwrap_or_else(|message| {
            eprintln!("error: {message}");
            std::process::exit(5);
        });
    let bind_addr: SocketAddr = match cli.bind.parse() {
        Ok(addr) => addr,
        Err(e) => {
            eprintln!("error: invalid --bind address {}: {e}", cli.bind);
            std::process::exit(2);
        }
    };
    let remote_bind = !bind_addr.ip().to_canonical().is_loopback();
    if remote_bind && !cli.allow_non_loopback_bind {
        eprintln!(
            "error: refusing to bind non-loopback address {bind_addr} without --allow-non-loopback-bind"
        );
        std::process::exit(5);
    }
    let admission = guard::Admission::load(
        &cli.allowed_hosts,
        cli.token_file.as_deref(),
        cli.allow_unauthenticated_bind,
    )
    .unwrap_or_else(|message| {
        eprintln!("error: {message}");
        std::process::exit(5);
    });
    if remote_bind && !admission.permits_remote_bind() {
        eprintln!(
            "error: non-loopback bind requires --token-file or TOKENFOLD_PROXY_TOKEN (or explicit --allow-unauthenticated-bind)"
        );
        std::process::exit(5);
    }
    let preset = match cli.preset.to_ascii_lowercase().as_str() {
        "conservative" => Preset::Conservative,
        "balanced" => Preset::Balanced,
        "aggressive" => Preset::Aggressive,
        other => {
            eprintln!("error: invalid --preset {other}");
            std::process::exit(2);
        }
    };

    if remote_bind && !admission.authenticate_remote() {
        eprintln!(
            "warning: non-loopback routes have no client authentication; require an authenticated gateway and network isolation (including retrieval routes)"
        );
    }
    let workers = cli.workers.map(usize::from).unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(2)
            .clamp(2, 16)
    });
    let session_ttl = Duration::from_secs(cli.observation_session_ttl_secs);
    let sessions = match cli.observation_ledger_path {
        Some(path) => {
            SessionLedger::open_persistent(path, session_ttl, cli.observation_max_sessions)
                .unwrap_or_else(|error| {
                    eprintln!("error: observation ledger: {error}");
                    std::process::exit(5)
                })
        }
        None => SessionLedger::new(session_ttl, cli.observation_max_sessions),
    };
    let analytics = AnalyticsSettings::load_host(cli.config.as_deref()).unwrap_or_else(|error| {
        eprintln!("error: {error}");
        std::process::exit(error.exit_code());
    });
    let host_policy = PolicySection::load_host(cli.config.as_deref()).unwrap_or_else(|error| {
        eprintln!("error: {error}");
        std::process::exit(error.exit_code());
    });
    let deadline_ms = host_policy.deadline_ms().unwrap_or_else(|error| {
        eprintln!("error: {error}");
        std::process::exit(error.exit_code());
    });
    let retrieval_retention = RetrievalRetention::load_host(
        cli.config.as_deref(),
        cli.retrieval_ttl_secs,
        cli.retrieval_gc_interval_secs,
    )
    .unwrap_or_else(|error| {
        eprintln!("error: {error}");
        std::process::exit(error.exit_code());
    });
    let backend = cli
        .retrieval_backend
        .as_deref()
        .or(retrieval_retention.backend.as_deref())
        .unwrap_or("filesystem");
    let mut store_path = cli
        .retrieval_store_path
        .or_else(|| retrieval_retention.store_path.clone());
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
    let config = server::ProxyConfig {
        workers,
        queue_capacity: cli.queue_capacity.map(usize::from).unwrap_or(workers * 2),
        upstream_agent: upstream::agent(Duration::from_secs(cli.upstream_timeout_secs)),
        upstream,
        admission,
        max_body_bytes: cli.max_body_bytes,
        compress: !cli.no_compress,
        preset,
        target_tokens: cli.target_tokens,
        deadline_ms,
        thresholds: host_policy.thresholds,
        reserve_output_tokens: host_policy.reserve_output_tokens,
        role_policy: host_policy.role_policy,
        representation: cli.representation,
        disabled_compressors,
        retrieval_store: Arc::new(retrieval_store),
        retrieval_retention,
        observations: ObservationPolicy {
            enabled: cli.observations,
            min_content_tokens: cli.observation_min_content_bytes,
        },
        sessions,
        analytics,
        #[cfg(test)]
        panic_next_compression: AtomicBool::new(false),
    };

    let http_server = match tiny_http::Server::http(&cli.bind) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed to bind {}: {e}", cli.bind);
            std::process::exit(6);
        }
    };
    // Report the address actually bound, not the one requested: with `--bind 127.0.0.1:0` the
    // kernel assigns the port, and this line is how a caller learns it. Printing the requested
    // string instead would report port 0 and hide which socket is really serving.
    eprintln!(
        "tokenfold-proxy listening on {} -> {}",
        http_server.server_addr(),
        config.upstream.display_host()
    );
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stopping);
    if let Err(error) = ctrlc::set_handler(move || {
        if !signal.swap(true, Ordering::SeqCst) {
            eprintln!("shutdown requested; draining active requests");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(cli.shutdown_timeout_secs));
                eprintln!("shutdown deadline exceeded; terminating active requests");
                std::process::exit(6);
            });
        }
    }) {
        eprintln!("error: cannot install shutdown handler: {error}");
        std::process::exit(6);
    }
    let _maintenance = config.analytics.start_maintenance();
    server::run(&config, &http_server, &stopping);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_body_limit_defaults_to_100_mib() {
        let cli = Cli::try_parse_from(["tokenfold-proxy", "--upstream", "https://example.invalid"])
            .unwrap();
        assert_eq!(cli.max_body_bytes, 100 * 1024 * 1024);
    }
}
