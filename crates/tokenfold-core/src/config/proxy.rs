use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{
    Arg, ArgAction, CommandFactory, FromArgMatches, Parser, error::ErrorKind, parser::ValueSource,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::TokenFoldError;
use crate::{Preset, Representation};

/// Conservative forwarding limit from the Windows loopback tool-schema pilot.
pub const DEFAULT_MAX_COMPRESS_BYTES: usize = 256 * 1024;
const DEFAULT_MAX_BODY_BYTES: usize = 100 * 1024 * 1024;
pub const DEFAULT_UPSTREAM_TIMEOUT_SECS: u64 = 300;
const CLAUDE_LAUNCH_UPSTREAM_TIMEOUT_SECS: u64 = 660;
pub const DEFAULT_UPSTREAM_POOL_MAX_IDLE: u16 = 10;
pub const DEFAULT_UPSTREAM_POOL_MAX_IDLE_PER_HOST: u16 = 3;
pub use super::UPSTREAM_PROVIDER_LABELS;

/// HTTP proxy that compresses provider-shaped JSON requests before forwarding them upstream.
/// Deliberately a separate binary rather than a `tokenfold` subcommand, so the HTTP server and
/// its network surface stay out of the CLI.
#[derive(Parser)]
#[command(name = "tokenfold-proxy", version, about)]
pub struct ProxyArgs {
    /// Read settings from this host-managed config file.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Probe the local proxy's /health and exit 0 when healthy or 1 otherwise.
    #[arg(long, conflicts_with = "launch_stdio")]
    pub healthcheck: bool,
    /// Serve authenticated Streamable HTTP MCP on loopback TCP at /mcp (explicit flag only).
    #[arg(long, conflicts_with_all = ["uds", "healthcheck"])]
    pub mcp_http: bool,
    /// Explicit data representation for the compression route and opted-in observations.
    #[arg(long, default_value = "json")]
    pub representation: Representation,
    /// Allow reversible provider forwarding for requests that opt into storing originals.
    #[arg(long, default_value = "lossless", value_parser = ["lossless", "reversible"])]
    pub fidelity: String,
    /// Approved local Select v3 runtime for experimental reversible prose ranking (CLI only).
    #[arg(long, value_name = "APPROVAL")]
    pub select_runtime: Option<std::path::PathBuf>,
    /// Default upstream base URL (e.g. <https://api.openai.com>), fixed at process start.
    #[arg(long)]
    pub upstream: Option<String>,
    /// Optional default provider label: ollama, vllm, llama.cpp, openai-compatible, gemini or the restricted codex-chatgpt preset.
    #[arg(long)]
    pub upstream_provider: Option<String>,
    /// Trusted path route, `PREFIX=URL[,name=N][,provider=LABEL]` or
    /// `/v1/projects/PROJECT/locations/LOCATION=vertex[,name=N]` (repeatable).
    #[arg(long = "route")]
    pub routes: Vec<String>,
    /// Trusted provider header: `[ROUTE:]NAME=ENV:VARIABLE` (repeatable).
    #[arg(long = "route-header")]
    pub route_headers: Vec<String>,
    /// Exact HTTP(S) origin clients may select; repeat to allow additional origins.
    #[arg(long)]
    pub allow_client_upstream: Vec<String>,
    /// Explicit HTTP(S) CONNECT proxy for provider requests.
    #[arg(long)]
    pub http_proxy: Option<String>,
    /// Ignore ambient proxy settings for provider requests.
    #[arg(long)]
    pub no_env_proxy: bool,
    /// Add PEM CA certificates to upstream TLS trust (verification remains enabled).
    #[arg(long)]
    pub ca_bundle: Option<PathBuf>,
    /// Address to bind. Defaults to loopback; use --allow-non-loopback-bind to change that.
    #[arg(long, default_value = "127.0.0.1:8787")]
    pub bind: String,
    /// Serve only on an owner-only Unix socket under the proxy run directory.
    #[arg(long, conflicts_with_all = ["bind", "healthcheck", "launch_stdio", "allow_non_loopback_bind", "allow_unauthenticated_bind"])]
    pub uds: Option<PathBuf>,
    /// Permit plaintext upstreams beyond direct numeric loopback.
    #[arg(long)]
    pub insecure_upstream: bool,
    /// Relay opaque Responses WebSocket frames without redaction, compression or token accounting.
    #[arg(long)]
    pub websocket_relay: bool,
    /// Allow binding a non-loopback address.
    #[arg(long)]
    pub allow_non_loopback_bind: bool,
    /// Read the remote-client proxy token from a file instead of TOKENFOLD_PROXY_TOKEN.
    #[arg(long)]
    pub token_file: Option<PathBuf>,
    /// Additional allowed HTTP Host value (repeatable; optional port).
    #[arg(long = "allowed-host")]
    pub allowed_hosts: Vec<String>,
    /// Permit remote clients without a token (only behind a trusted gateway).
    #[arg(long)]
    pub allow_unauthenticated_bind: bool,
    /// Reject request bodies larger than this many bytes.
    #[arg(long, default_value_t = DEFAULT_MAX_BODY_BYTES)]
    pub max_body_bytes: usize,
    /// Forward larger admitted bodies unchanged without attempting compression.
    #[arg(long, default_value_t = DEFAULT_MAX_COMPRESS_BYTES)]
    pub max_compress_bytes: usize,
    /// Maximum requests per minute per credential (default: unlimited).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub rpm: Option<u64>,
    /// Maximum estimated input tokens per minute per credential (default: unlimited).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub tpm: Option<u64>,
    /// Spend cap in USD per period, up to six decimal places (default: unlimited).
    #[arg(long, value_parser = parse_budget_usd)]
    pub budget_usd: Option<String>,
    /// Spend window for --budget-usd (month is 30 days).
    #[arg(long, default_value = "day", value_parser = ["hour", "day", "month"])]
    pub budget_period: String,
    /// How to handle estimated spend under --budget-usd.
    #[arg(long, default_value = "block", value_parser = ["count", "ignore", "block"])]
    pub budget_estimated_basis: String,
    /// Read cost-aware model routing rules from FILE (advice only by default).
    #[arg(long, value_name = "FILE")]
    pub model_routes: Option<PathBuf>,
    /// Apply eligible model routes instead of only logging advice.
    #[arg(long)]
    pub enforce_model_routes: bool,
    /// Worker count (default: twice the available CPU count, clamped to 4-16).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=256))]
    pub workers: Option<u16>,
    /// Pending application requests (default: twice the worker count).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=1024))]
    pub queue_capacity: Option<u16>,
    /// Maximum idle upstream connections in total (0 disables idle reuse).
    #[arg(long, default_value_t = DEFAULT_UPSTREAM_POOL_MAX_IDLE, value_parser = clap::value_parser!(u16).range(0..=256))]
    pub upstream_pool_max_idle: u16,
    /// Maximum idle upstream connections per endpoint (0 disables idle reuse).
    #[arg(long, default_value_t = DEFAULT_UPSTREAM_POOL_MAX_IDLE_PER_HOST, value_parser = clap::value_parser!(u16).range(0..=256))]
    pub upstream_pool_max_idle_per_host: u16,
    /// Whole upstream exchange deadline, including SSE body (not an idle timeout).
    #[arg(long, default_value_t = DEFAULT_UPSTREAM_TIMEOUT_SECS, value_parser = clap::value_parser!(u64).range(1..=86400))]
    pub upstream_timeout_secs: u64,
    /// Optional upstream socket establishment and TLS handshake limit.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
    pub connect_timeout_secs: Option<u64>,
    /// Optional upstream response-header phase limit (not the response body).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
    pub response_timeout_secs: Option<u64>,
    /// Optional upstream response-body phase limit, including SSE (not an idle timer).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
    pub stream_timeout_secs: Option<u64>,
    /// Maximum extra attempts on upstream 429, 529 or a verified connection failure (0 disables).
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
    pub retry_max_attempts: u8,
    /// Drain deadline after a termination signal; forced exit is code 6.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=300))]
    pub shutdown_timeout_secs: u64,
    /// Exit after this many seconds without active or queued requests. Omit to stay running.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
    pub idle_exit_secs: Option<u64>,
    /// Private launcher protocol over inherited stdin/stdout pipes, not a host setting.
    #[arg(long, hide = true)]
    pub launch_stdio: bool,
    /// Keep proxy state in memory and do not create a reusable run file.
    #[arg(long)]
    pub stateless: bool,
    /// Disable request-body compression (pure passthrough proxy).
    #[arg(long)]
    pub no_compress: bool,
    /// Project compression savings but send admitted provider request bytes unchanged.
    #[arg(long)]
    pub observe: bool,
    /// Anthropic response usage seen by the client; provider billing always stays untouched.
    #[arg(long, default_value = "provider", value_parser = ["provider", "uncompressed"])]
    pub client_usage: String,
    /// Cache responses locally for repeated requests (loopback only).
    #[arg(long)]
    pub response_cache: bool,
    /// Stable pins per-session unit policy; token applies the current policy without a pin.
    #[arg(long, default_value = "stable", value_parser = ["stable", "token"])]
    pub cache_mode: String,
    /// Allow reversible X-TokenFold-Keep-Last-Turns requests (command line only; requires token cache mode).
    #[arg(long)]
    pub allow_trim: bool,
    /// Resolve injected retrieval calls and resend upstream; may incur extra charges (command line only; requires --fidelity reversible).
    #[arg(long)]
    pub retrieve_tool: bool,
    /// Append relevant session originals to a new user turn (1–8192 tokens, command line only; requires --fidelity reversible).
    #[arg(long)]
    pub expand_budget_tokens: Option<usize>,
    /// Report Anthropic cache opportunities without enabling cache writes (command line only).
    #[arg(long)]
    pub cache_advisor: bool,
    /// Opt into Anthropic automatic prompt caching; may increase provider charges (command line only).
    #[arg(long)]
    pub auto_cache_control: bool,
    /// Experimental, lossy: stabilize tool declaration key order for prompt caching (command line only; stable mode).
    #[arg(long)]
    pub stabilize: bool,
    /// Opt into legacy whole-envelope JSON minification on Chat and Messages (token mode only).
    #[arg(long)]
    pub envelope_minify: bool,
    /// Opt into fixed output-steering instructions at level 1..4.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=4))]
    pub output_steering: Option<u8>,
    /// Fraction of conversations kept unsteered (0..1); requires output steering.
    #[arg(long, default_value_t = 0.0)]
    pub output_holdout: f64,
    /// Experimental lossy tool-schema annotation removal (command line only; requires --cache-mode token).
    #[arg(long, value_parser = ["compact"])]
    pub tool_schema: Option<String>,
    /// Experimental inline counts for repeated tool lines (command line only).
    #[arg(long)]
    pub experimental_line_runs: bool,
    /// Restrict optional compressors to these comma-separated IDs.
    #[arg(long, value_delimiter = ',')]
    pub compressors: Vec<String>,
    /// Disable these optional compressors, even if allowlisted.
    #[arg(long, value_delimiter = ',')]
    pub disable: Vec<String>,
    #[arg(long, default_value = "balanced")]
    pub preset: String,
    #[arg(long)]
    pub target_tokens: Option<usize>,
    /// Always rejected: secret redaction cannot be disabled in proxy preset.
    #[arg(long = "unsafe-disable-redaction", hide = true)]
    pub unsafe_disable_redaction: bool,
    /// Retrieval-store backend used by `/v1/retrieve*` and `X-TokenFold-Store-Originals`.
    #[arg(long, value_parser = ["filesystem", "memory", "sqlite"])]
    pub retrieval_backend: Option<String>,
    /// Retrieval-store filesystem root override; defaults to the standard XDG-based path.
    #[arg(long)]
    pub retrieval_store_path: Option<PathBuf>,
    /// How long new originals are retrievable, in seconds.
    #[arg(long)]
    pub retrieval_ttl_secs: Option<u64>,
    /// Maximum stored payload bytes before new writes are refused.
    #[arg(long)]
    pub retrieval_max_store_bytes: Option<u64>,
    /// Seconds between background retrieval-store sweeps (default: 3600; 0 disables).
    #[arg(long)]
    pub retrieval_gc_interval_secs: Option<u64>,
    /// Compatibility switch for the provider unit adapter, now enabled by default.
    #[arg(long)]
    pub observations: bool,
    /// Skip tool results smaller than this many bytes. Below the threshold, re-encoding and
    /// validation cost more than the compression can save.
    #[arg(long, default_value_t = 0)]
    pub observation_min_content_bytes: usize,
    /// How long a session's committed observations are remembered. After this, a replayed
    /// session is treated as unknown: no idempotence and no cross-turn claim.
    #[arg(long, default_value_t = 3600)]
    pub observation_session_ttl_secs: u64,
    /// Most sessions tracked at once, so a caller cannot grow the map with session ids.
    #[arg(long, default_value_t = 4096)]
    pub observation_max_sessions: usize,
    /// Persist observation fingerprints across restarts. Host-owned, exclusively locked file.
    #[arg(long)]
    pub observation_ledger_path: Option<PathBuf>,
    /// Write private, rotated provider attempt JSONL (no request or response bodies).
    #[arg(long)]
    pub log_file: Option<PathBuf>,
    /// Store private metadata-only compression receipts in this existing directory.
    #[arg(long)]
    pub receipts_dir: Option<PathBuf>,
    /// Write private, bounded JSON request shape snapshots before and after optimization (no literal values).
    #[arg(long, value_name = "DIR")]
    pub debug_dump_dir: Option<PathBuf>,

    /// Operator labels: agent=ID,project=LABEL,tag=LABEL (any subset). Only hashes are recorded.
    #[arg(long)]
    pub attribution: Option<String>,
    /// Opt in to a private directory for bounded lossless result-cache snapshots.
    #[arg(long)]
    pub observation_cache_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxySource {
    Flag,
    Environment,
    ConfigFile,
    SavingsProfile,
    Default,
}

pub struct ResolvedProxyArgs {
    /// Explicit service launch marker, not inferred from provider or client usage.
    pub claude_service: bool,
    pub attribution_agent: Option<String>,
    pub attribution_project: Option<String>,
    pub attribution_tag: Option<String>,
    pub args: ProxyArgs,
    pub sources: BTreeMap<String, ProxySource>,
    pub policy: super::PolicySection,
    pub savings_profile: Option<super::SavingsDefaults>,
    pub default_keep_ratio: Option<f64>,
}

fn usd_micros(value: &str) -> Option<u64> {
    let (whole, fraction) = match value.split_once('.') {
        Some((_, "")) => return None,
        Some(parts) => parts,
        None => (value, ""),
    };
    if whole.is_empty()
        || fraction.len() > 6
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let micros = format!("{whole}{fraction:0<6}").parse::<u64>().ok()?;
    (micros > 0).then_some(micros)
}

fn parse_budget_usd(value: &str) -> Result<String, &'static str> {
    usd_micros(value)
        .map(|_| value.to_owned())
        .ok_or("expected a positive USD amount with at most six decimal places")
}

impl ProxyArgs {
    /// The validated spend cap in millionths of one US dollar.
    pub fn budget_micros(&self) -> Option<u64> {
        self.budget_usd.as_deref().and_then(usd_micros)
    }

    /// Reuse cannot substitute a different inbound admission limit.
    pub fn uses_default_body_limit(&self) -> bool {
        self.max_body_bytes == DEFAULT_MAX_BODY_BYTES
    }

    /// Reuse must preserve admission, inspection and per-credential limits.
    pub fn uses_default_forwarding_limits(&self) -> bool {
        self.uses_default_body_limit()
            && self.max_compress_bytes == DEFAULT_MAX_COMPRESS_BYTES
            && self.rpm.is_none()
            && self.tpm.is_none()
            && self.budget_usd.is_none()
            && self.model_routes.is_none()
            && self.output_steering.is_none()
            && !self.allow_trim
            && self.select_runtime.is_none()
            && !self.retrieve_tool
            && self.expand_budget_tokens.is_none()
            && !self.response_cache
            && !self.cache_advisor
            && !self.auto_cache_control
    }

    /// A borrowed process must not inherit or bypass configured upstream trust.
    pub fn uses_default_tls_trust(&self) -> bool {
        self.ca_bundle.is_none()
            && std::env::var_os("SSL_CERT_FILE").is_none()
            && std::env::var_os("SSL_CERT_DIR").is_none()
    }

    pub fn worker_count(&self) -> usize {
        self.workers.map(usize::from).unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(4, |cpus| usize::from(cpus).saturating_mul(2))
                .clamp(4, 16)
        })
    }

    pub fn effective_queue_capacity(&self) -> usize {
        self.queue_capacity
            .map(usize::from)
            .unwrap_or_else(|| self.worker_count() * 2)
    }

    pub fn uses_default_upstream_pool(&self) -> bool {
        self.upstream_pool_max_idle == DEFAULT_UPSTREAM_POOL_MAX_IDLE
            && self.upstream_pool_max_idle_per_host == DEFAULT_UPSTREAM_POOL_MAX_IDLE_PER_HOST
    }

    fn launcher_exchange_default_secs(&self) -> u64 {
        if self.client_usage == "uncompressed" {
            CLAUDE_LAUNCH_UPSTREAM_TIMEOUT_SECS
        } else {
            DEFAULT_UPSTREAM_TIMEOUT_SECS
        }
    }

    /// Launcher reuse supports only the upstream transport defaults for its usage mode.
    pub fn uses_default_upstream_transport(&self) -> bool {
        !self.websocket_relay
            && !self.experimental_line_runs
            && !self.stabilize
            && self.uses_default_upstream_pool()
            && self.upstream_timeout_secs == self.launcher_exchange_default_secs()
            && self.connect_timeout_secs.is_none()
            && self.response_timeout_secs.is_none()
            && self.stream_timeout_secs.is_none()
            && self.retry_max_attempts == 0
    }
}

impl ResolvedProxyArgs {
    /// A deliberately allowlisted projection, not serialization of argv, paths or raw TOML.
    pub fn public_view(&self) -> Result<Value, ProxyArgsError> {
        let a = &self.args;
        let source = |id: &str| {
            self.sources
                .get(id)
                .copied()
                .unwrap_or(ProxySource::Default)
        };
        let bind = proxy_bind_address(&a.bind, source("bind"))?;
        proxy_preset(&a.preset, source("preset"))?;
        let mut view = serde_json::Map::new();
        for (id, value) in [
            ("representation", json!(a.representation)),
            (
                "bind",
                json!({"loopback": bind.ip().to_canonical().is_loopback(), "port": bind.port()}),
            ),
            ("insecure_upstream", json!(a.insecure_upstream)),
            ("upstream_provider", json!(a.upstream_provider)),
            ("no_env_proxy", json!(a.no_env_proxy)),
            ("allow_non_loopback_bind", json!(a.allow_non_loopback_bind)),
            (
                "allow_unauthenticated_bind",
                json!(a.allow_unauthenticated_bind),
            ),
            ("max_body_bytes", json!(a.max_body_bytes)),
            ("max_compress_bytes", json!(a.max_compress_bytes)),
            ("rpm", json!(a.rpm)),
            ("tpm", json!(a.tpm)),
            ("budget_usd", json!(a.budget_usd)),
            ("budget_period", json!(a.budget_period)),
            ("budget_estimated_basis", json!(a.budget_estimated_basis)),
            ("workers", json!(a.worker_count())),
            ("queue_capacity", json!(a.effective_queue_capacity())),
            ("upstream_pool_max_idle", json!(a.upstream_pool_max_idle)),
            (
                "upstream_pool_max_idle_per_host",
                json!(a.upstream_pool_max_idle_per_host),
            ),
            ("upstream_timeout_secs", json!(a.upstream_timeout_secs)),
            ("connect_timeout_secs", json!(a.connect_timeout_secs)),
            ("response_timeout_secs", json!(a.response_timeout_secs)),
            ("stream_timeout_secs", json!(a.stream_timeout_secs)),
            ("retry_max_attempts", json!(a.retry_max_attempts)),
            ("shutdown_timeout_secs", json!(a.shutdown_timeout_secs)),
            ("idle_exit_secs", json!(a.idle_exit_secs)),
            ("stateless", json!(a.stateless)),
            ("no_compress", json!(a.no_compress)),
            ("response_cache", json!(a.response_cache)),
            ("observe", json!(a.observe)),
            ("enforce_model_routes", json!(a.enforce_model_routes)),
            ("preset", json!(a.preset.to_ascii_lowercase())),
            ("target_tokens", json!(a.target_tokens)),
            (
                "unsafe_disable_redaction",
                json!(a.unsafe_disable_redaction),
            ),
            (
                "retrieval_backend",
                json!(a.retrieval_backend.as_deref().unwrap_or(if a.stateless {
                    "memory"
                } else {
                    "filesystem"
                })),
            ),
            (
                "retrieval_ttl_secs",
                json!(
                    a.retrieval_ttl_secs
                        .unwrap_or(crate::retrieval_store::DEFAULT_TTL_SECONDS)
                ),
            ),
            (
                "retrieval_max_store_bytes",
                json!(a.retrieval_max_store_bytes),
            ),
            (
                "retrieval_gc_interval_secs",
                json!(
                    a.retrieval_gc_interval_secs
                        .unwrap_or(super::DEFAULT_RETRIEVAL_GC_INTERVAL_SECS)
                ),
            ),
            ("observations", json!(a.observations)),
            ("cache_mode", json!(a.cache_mode)),
            ("client_usage", json!(a.client_usage)),
            ("envelope_minify", json!(a.envelope_minify)),
            ("fidelity", json!(a.fidelity)),
            (
                "observation_min_content_bytes",
                json!(a.observation_min_content_bytes),
            ),
            (
                "observation_session_ttl_secs",
                json!(a.observation_session_ttl_secs),
            ),
            (
                "observation_max_sessions",
                json!(a.observation_max_sessions),
            ),
        ] {
            view.insert(id.into(), json!({"value":value,"source":source(id)}));
        }
        if let Some(level) = a.output_steering {
            for (id, value) in [
                ("output_steering", json!(level)),
                ("output_holdout", json!(a.output_holdout)),
            ] {
                view.insert(id.into(), json!({"value":value,"source":source(id)}));
            }
        }
        for (id, configured) in [
            ("config", source("config") != ProxySource::Default),
            ("upstream", a.upstream.is_some()),
            ("http_proxy", a.http_proxy.is_some()),
            ("ca_bundle", a.ca_bundle.is_some()),
            ("token_file", a.token_file.is_some()),
            ("log_file", a.log_file.is_some()),
            ("receipts_dir", a.receipts_dir.is_some()),
            ("debug_dump_dir", a.debug_dump_dir.is_some()),
            ("model_routes", a.model_routes.is_some()),
            ("attribution", a.attribution.is_some()),
            ("retrieval_store_path", a.retrieval_store_path.is_some()),
            (
                "observation_ledger_path",
                a.observation_ledger_path.is_some(),
            ),
            ("observation_cache_dir", a.observation_cache_dir.is_some()),
        ] {
            view.insert(
                id.into(),
                json!({"configured":configured,"source":source(id)}),
            );
        }
        for (id, count) in [
            ("allowed_hosts", a.allowed_hosts.len()),
            ("routes", a.routes.len()),
            ("route_headers", a.route_headers.len()),
            ("allow_client_upstream", a.allow_client_upstream.len()),
            ("compressors", a.compressors.len()),
            ("disable", a.disable.len()),
        ] {
            view.insert(id.into(), json!({"count":count,"source":source(id)}));
        }
        Ok(Value::Object(view))
    }
}

#[derive(Debug)]
pub enum ProxyArgsError {
    Cli(clap::Error),
    Config(TokenFoldError),
}

impl ProxyArgsError {
    fn config(message: impl Into<String>) -> Self {
        Self::Config(TokenFoldError::ConfigError(message.into()))
    }
}

pub fn proxy_bind_address(bind: &str, source: ProxySource) -> Result<SocketAddr, ProxyArgsError> {
    bind.parse().map_err(|_| {
        invalid_value(
            source,
            "invalid --bind address; expected an IP address and port",
        )
    })
}

pub fn proxy_preset(preset: &str, source: ProxySource) -> Result<Preset, ProxyArgsError> {
    match preset.to_ascii_lowercase().as_str() {
        "conservative" => Ok(Preset::Conservative),
        "balanced" => Ok(Preset::Balanced),
        "aggressive" => Ok(Preset::Aggressive),
        _ => Err(invalid_value(
            source,
            "invalid --preset; expected conservative, balanced or aggressive",
        )),
    }
}

/// Parse the exact per-request preset spelling; startup flags retain their own rules.
pub fn request_preset(value: &str) -> Result<Preset, &'static str> {
    match value {
        "conservative" => Ok(Preset::Conservative),
        "balanced" => Ok(Preset::Balanced),
        "aggressive" => Ok(Preset::Aggressive),
        _ => Err("invalid X-TokenFold-Preset header"),
    }
}

/// Parse the per-request target without printing the submitted value on error.
pub fn request_target(value: &str) -> Result<usize, &'static str> {
    value
        .parse()
        .map_err(|_| "invalid X-TokenFold-Target-Tokens header")
}

fn invalid_value(source: ProxySource, message: &'static str) -> ProxyArgsError {
    if source == ProxySource::Flag {
        ProxyArgsError::Cli(clap::Error::raw(ErrorKind::InvalidValue, message))
    } else {
        ProxyArgsError::config(message)
    }
}

/// Apply host settings to the native proxy's existing CLI schema. Only explicitly supplied
/// flags beat environment and file settings; Clap defaults are applied last.
pub fn resolve_proxy_args(argv: Vec<OsString>) -> Result<ResolvedProxyArgs, ProxyArgsError> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Config {
        proxy: toml::Table,
        retrieval: toml::Table,
        steering: toml::Table,
        policy: super::PolicySection,
    }

    // Keep these private argv-only roles out of the public ProxyArgs structure.
    let schema = ProxyArgs::command()
        .arg(
            Arg::new("claude_service")
                .long("claude-service")
                .hide(true)
                .action(ArgAction::SetTrue)
                .conflicts_with_all(["launch_stdio", "healthcheck", "mcp_http"]),
        )
        .arg(
            Arg::new("launch_long_history")
                .long("launch-long-history")
                .hide(true)
                .action(ArgAction::SetTrue)
                .requires("launch_stdio"),
        );
    let flags = schema
        .clone()
        .try_get_matches_from(&argv)
        .map_err(ProxyArgsError::Cli)?;
    let claude_service = flags.get_flag("claude_service");
    let config_env = std::env::var_os("TOKENFOLD_PROXY_CONFIG")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let config_path = flags
        .get_one::<PathBuf>("config")
        .cloned()
        .or(config_env.clone());
    let (file, loaded, _) = super::load::<Config>(config_path.as_deref(), false)
        .map_err(|_| ProxyArgsError::config("could not read or parse trusted proxy config"))?;
    let mut proxy = file.proxy;
    let mut steering = file.steering;
    let mut sources = BTreeMap::from([(
        "config".into(),
        if flags.get_one::<PathBuf>("config").is_some() {
            ProxySource::Flag
        } else if config_env.is_some() || std::env::var_os("TOKENFOLD_CONFIG").is_some() {
            ProxySource::Environment
        } else if loaded.is_some() {
            ProxySource::ConfigFile
        } else {
            ProxySource::Default
        },
    )]);

    let mut effective = argv.first().cloned().into_iter().collect::<Vec<_>>();
    for arg in schema.get_arguments() {
        let id = arg.get_id().as_str();
        let Some(long) = arg.get_long() else { continue };
        if matches!(
            id,
            "config"
                | "help"
                | "version"
                | "websocket_relay"
                | "launch_stdio"
                | "claude_service"
                | "launch_long_history"
                | "healthcheck"
                | "mcp_http"
                | "allow_trim"
                | "select_runtime"
                | "retrieve_tool"
                | "expand_budget_tokens"
                | "cache_advisor"
                | "auto_cache_control"
                | "experimental_line_runs"
                | "stabilize"
                | "tool_schema"
                | "uds"
        ) {
            continue;
        }
        let alias = retrieval_alias(id);
        let saved = match id {
            "output_steering" => steering.remove("level").map(|v| (v, "steering", "level")),
            "output_holdout" => steering
                .remove("holdout")
                .map(|v| (v, "steering", "holdout")),
            _ => proxy.remove(id).map(|value| (value, "proxy", id)),
        }
        .or_else(|| {
            let key = alias?.1;
            file.retrieval
                .get(key)
                .cloned()
                .map(|value| (value, "retrieval", key))
        });
        let source = if flags.value_source(id) == Some(ValueSource::CommandLine) {
            ProxySource::Flag
        } else {
            let variable = format!(
                "TOKENFOLD_PROXY_{}",
                long.to_ascii_uppercase().replace('-', "_")
            );
            let inherited = nonempty_env(&variable)
                .map(|value| (&*variable, value))
                .or_else(|| {
                    (id == "log_file")
                        .then(|| nonempty_env("TOKENFOLD_LOG"))
                        .flatten()
                        .map(|value| ("TOKENFOLD_LOG", value))
                })
                .or_else(|| {
                    let key = alias?.0;
                    nonempty_env(key).map(|value| (key, value))
                });
            if let Some((key, value)) = inherited {
                let error = || ProxyArgsError::config(format!("invalid proxy setting in {key}"));
                let values = env_values(arg.get_action(), value, id).ok_or_else(error)?;
                extend(&mut effective, long, values);
                ProxySource::Environment
            } else if let Some((value, table, key)) = saved {
                let error = || ProxyArgsError::config(format!("invalid [{table}].{key} setting"));
                let values = file_values(arg.get_action(), value, id).ok_or_else(error)?;
                extend(&mut effective, long, values);
                ProxySource::ConfigFile
            } else {
                ProxySource::Default
            }
        };
        sources.insert(id.to_owned(), source);
    }
    if !steering.is_empty() {
        return Err(ProxyArgsError::config("unknown setting in [steering]"));
    }
    if !proxy.is_empty() {
        return Err(ProxyArgsError::config("unknown setting in [proxy]"));
    }
    effective.extend(argv.into_iter().skip(1));
    // Clap errors for inherited values can quote secrets. The explicit argv was already
    // validated above, so never print the final parser's raw error.
    let mut args = schema
        .try_get_matches_from(effective)
        .and_then(|mut matches| ProxyArgs::from_arg_matches_mut(&mut matches))
        .map_err(|_| {
            ProxyArgsError::config(
                "invalid proxy option from [proxy], [steering] or TOKENFOLD_PROXY_*; see --help",
            )
        })?;
    if args.budget_usd.is_none() {
        for id in ["budget_period", "budget_estimated_basis"] {
            if sources[id] != ProxySource::Default {
                return Err(invalid_value(
                    sources[id],
                    "--budget-period and --budget-estimated-basis require --budget-usd",
                ));
            }
        }
    }
    let fixed_body = args.no_compress
        || args.envelope_minify
        || file.policy.role_policy.frozen_prefix_messages != 0;
    let protected_body = fixed_body || sources["fidelity"] != ProxySource::Default;
    if args.stabilize
        && (protected_body
            || args.cache_mode != "stable"
            || args.auto_cache_control
            || args.output_steering.is_some()
            || args.tool_schema.is_some()
            || args.observations
            || args.allow_trim
            || args.retrieve_tool
            || args.expand_budget_tokens.is_some()
            || args.websocket_relay
            || args.launch_stdio
            || claude_service)
    {
        return Err(invalid_value(
            ProxySource::Flag,
            "--stabilize requires standalone stable mode with default fidelity and compression; incompatible with frozen prefixes, envelope minification, automatic caching, steering, schema compaction, observations, trimming, retrieval tools, expansion or WebSocket relay",
        ));
    }
    if args.select_runtime.is_some()
        && (args.fidelity != "reversible"
            || args.cache_mode != "token"
            || args.observe
            || fixed_body
            || args.healthcheck
            || args.websocket_relay
            || args.allow_trim)
    {
        return Err(invalid_value(
            ProxySource::Flag,
            "--select-runtime requires --fidelity reversible --cache-mode token and active HTTP compression",
        ));
    }
    if args.retrieve_tool && (args.fidelity != "reversible" || args.observe || fixed_body) {
        return Err(invalid_value(
            ProxySource::Flag,
            "--retrieve-tool requires --fidelity reversible and cannot be combined with --observe, --no-compress, --envelope-minify or a frozen prefix",
        ));
    }
    if let Some(tokens) = args.expand_budget_tokens {
        if !(1..=8192).contains(&tokens) {
            return Err(invalid_value(
                ProxySource::Flag,
                "--expand-budget-tokens must be between 1 and 8192",
            ));
        }
        if args.fidelity != "reversible" || args.observe || fixed_body {
            return Err(invalid_value(
                ProxySource::Flag,
                "--expand-budget-tokens requires --fidelity reversible and cannot be combined with --observe, --no-compress, --envelope-minify or a frozen prefix",
            ));
        }
        if args.allow_trim
            || args.client_usage != "provider"
            || args.budget_usd.is_some()
            || args.tpm.is_some()
            || args.response_cache
        {
            return Err(invalid_value(
                ProxySource::Flag,
                "--expand-budget-tokens cannot be combined with --allow-trim, --client-usage uncompressed, --budget-usd, --tpm or --response-cache",
            ));
        }
    }
    if args.allow_trim
        && (args.fidelity != "reversible"
            || args.cache_mode != "token"
            || args.observe
            || args
                .retrieval_backend
                .as_deref()
                .is_some_and(|b| b != "filesystem")
            || args
                .retrieval_ttl_secs
                .is_some_and(|n| n < crate::budget::MIN_LOSSY_TTL_SECONDS)
            || fixed_body)
    {
        return Err(invalid_value(
            ProxySource::Flag,
            "--allow-trim requires durable storage (TTL >= 86400), --fidelity reversible --cache-mode token and cannot be combined with --observe, --no-compress, --envelope-minify or a frozen prefix",
        ));
    }
    if args.auto_cache_control
        && (protected_body || args.tool_schema.is_some() || args.output_steering.is_some())
    {
        return Err(invalid_value(
            ProxySource::Flag,
            "--auto-cache-control cannot be combined with --no-compress, --envelope-minify, explicit fidelity, a frozen prefix, --tool-schema or --output-steering",
        ));
    }
    if args.tool_schema.is_some() {
        if args.cache_mode != "token" {
            return Err(invalid_value(
                ProxySource::Flag,
                "--tool-schema requires --cache-mode token",
            ));
        }
        if protected_body {
            return Err(invalid_value(
                ProxySource::Flag,
                "--tool-schema cannot be combined with --no-compress, --envelope-minify, explicit fidelity or a frozen prefix",
            ));
        }
    }
    if claude_service && args.client_usage != "uncompressed" {
        return Err(invalid_value(
            ProxySource::Flag,
            "--claude-service requires uncompressed client usage",
        ));
    }
    if flags.get_flag("launch_long_history")
        && sources["max_compress_bytes"] == ProxySource::Default
    {
        args.max_compress_bytes = 1024 * 1024;
    }
    if (args.launch_stdio || claude_service)
        && sources["upstream_timeout_secs"] == ProxySource::Default
    {
        // Leave room for a ten-minute Claude stream plus the rest of its exchange.
        args.upstream_timeout_secs = args.launcher_exchange_default_secs();
    }
    args.config = loaded;
    let (mut attribution_agent, mut attribution_project, mut attribution_tag) = (None, None, None);
    if let Some(value) = &args.attribution {
        let invalid = || {
            invalid_value(
                sources["attribution"],
                "invalid proxy attribution; expected agent=ID,project=LABEL,tag=LABEL (any subset, without duplicates)",
            )
        };
        for entry in value.split(',') {
            let (name, label) = entry.split_once('=').ok_or_else(invalid)?;
            let slot = match name {
                "agent" if attribution_agent.is_none() => &mut attribution_agent,
                "tag" if attribution_tag.is_none() => &mut attribution_tag,
                "project" if attribution_project.is_none() => &mut attribution_project,
                _ => return Err(invalid()),
            };
            *slot = Some(crate::stats::attribution_id(label).ok_or_else(invalid)?);
        }
    }
    if args.stateless && args.log_file.is_some() {
        return Err(invalid_value(
            sources["log_file"],
            "--stateless cannot use --log-file",
        ));
    }
    if args.stateless && args.debug_dump_dir.is_some() {
        return Err(invalid_value(
            sources["debug_dump_dir"],
            "--stateless cannot use --debug-dump-dir",
        ));
    }
    if args.stateless && args.receipts_dir.is_some() {
        return Err(invalid_value(
            sources["receipts_dir"],
            "--stateless cannot use --receipts-dir",
        ));
    }
    if args
        .upstream_provider
        .as_deref()
        .is_some_and(|label| !UPSTREAM_PROVIDER_LABELS.contains(&label))
    {
        return Err(invalid_value(
            sources["upstream_provider"],
            "invalid --upstream-provider label",
        ));
    }
    let savings_profile = file
        .policy
        .savings_defaults()
        .map_err(ProxyArgsError::Config)?;
    let default_keep_ratio = file
        .policy
        .default_keep_ratio(savings_profile.as_ref())
        .map_err(ProxyArgsError::Config)?;
    if args.target_tokens.is_none()
        && let Some(target) = savings_profile
            .as_ref()
            .and_then(|profile| profile.target_tokens)
    {
        args.target_tokens = Some(target);
        sources.insert("target_tokens".into(), ProxySource::SavingsProfile);
    }
    for (invalid, id, message) in [
        (
            args.response_cache
                && (args.stateless
                    || args.observe
                    || !proxy_bind_address(&args.bind, sources["bind"])?
                        .ip()
                        .to_canonical()
                        .is_loopback()),
            "response_cache",
            "--response-cache requires a loopback bind and cannot be combined with --stateless or --observe",
        ),
        (
            args.enforce_model_routes
                && (args.model_routes.is_none() || args.observe || args.no_compress),
            "enforce_model_routes",
            "--enforce-model-routes requires --model-routes and cannot be combined with --observe or --no-compress",
        ),
        (
            !(0.0..=1.0).contains(&args.output_holdout)
                || (sources["output_holdout"] != ProxySource::Default
                    && args.output_steering.is_none()),
            "output_holdout",
            "--output-holdout requires --output-steering and a fraction from 0 to 1",
        ),
        (
            args.output_steering.is_some() && (args.stateless || args.observe || protected_body),
            "output_steering",
            "--output-steering cannot be combined with --stateless, --observe, --no-compress, --envelope-minify, explicit fidelity or a frozen prefix",
        ),
        (
            args.stateless
                && (args.observation_ledger_path.is_some()
                    || args.observation_cache_dir.is_some()
                    || args.retrieval_store_path.is_some()
                    || args
                        .retrieval_backend
                        .as_deref()
                        .is_some_and(|backend| backend != "memory")
                    || args.fidelity == "reversible"),
            "stateless",
            "--stateless cannot use persistent observation or retrieval storage, or reversible fidelity",
        ),
        (
            args.envelope_minify && args.cache_mode != "token",
            "envelope_minify",
            "--envelope-minify requires --cache-mode token",
        ),
        (
            args.envelope_minify
                && (args.observations
                    || args.fidelity == "reversible"
                    || file.policy.role_policy.frozen_prefix_messages != 0),
            "envelope_minify",
            "--envelope-minify cannot be combined with --observations, reversible fidelity or a frozen prefix",
        ),
        (
            args.observe && args.no_compress,
            "observe",
            "--observe cannot be used with --no-compress",
        ),
        (
            args.allow_unauthenticated_bind && !args.allow_non_loopback_bind,
            "allow_unauthenticated_bind",
            "--allow-unauthenticated-bind requires --allow-non-loopback-bind",
        ),
    ] {
        if invalid {
            return Err(if sources.get(id) == Some(&ProxySource::Flag) {
                ProxyArgsError::Cli(clap::Error::raw(
                    ErrorKind::MissingRequiredArgument,
                    message,
                ))
            } else {
                ProxyArgsError::config(message)
            });
        }
    }
    Ok(ResolvedProxyArgs {
        attribution_agent,
        attribution_project,
        attribution_tag,
        claude_service,
        args,
        sources,
        policy: file.policy,
        savings_profile,
        default_keep_ratio,
    })
}

fn nonempty_env(key: &str) -> Option<OsString> {
    std::env::var_os(key).filter(|value| !value.is_empty())
}

fn retrieval_alias(id: &str) -> Option<(&'static str, &'static str)> {
    Some(match id {
        "retrieval_backend" => ("TOKENFOLD_RETRIEVAL_BACKEND", "backend"),
        "retrieval_store_path" => ("TOKENFOLD_RETRIEVAL_STORE_PATH", "store_path"),
        "retrieval_ttl_secs" => ("TOKENFOLD_RETRIEVAL_TTL_SECONDS", "ttl_seconds"),
        "retrieval_max_store_bytes" => ("TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES", "max_store_bytes"),
        "retrieval_gc_interval_secs" => {
            ("TOKENFOLD_RETRIEVAL_GC_INTERVAL_SECS", "gc_interval_secs")
        }
        _ => return None,
    })
}

enum Values {
    Switch(bool),
    Set(Vec<OsString>),
}

fn numeric_setting(id: &str) -> bool {
    matches!(
        id,
        "max_body_bytes"
            | "max_compress_bytes"
            | "rpm"
            | "tpm"
            | "workers"
            | "queue_capacity"
            | "upstream_pool_max_idle"
            | "upstream_pool_max_idle_per_host"
            | "upstream_timeout_secs"
            | "connect_timeout_secs"
            | "response_timeout_secs"
            | "stream_timeout_secs"
            | "retry_max_attempts"
            | "shutdown_timeout_secs"
            | "idle_exit_secs"
            | "target_tokens"
            | "retrieval_ttl_secs"
            | "retrieval_max_store_bytes"
            | "retrieval_gc_interval_secs"
            | "observation_min_content_bytes"
            | "observation_session_ttl_secs"
            | "observation_max_sessions"
            | "output_steering"
            | "output_holdout"
    )
}

fn env_values(action: &ArgAction, value: OsString, id: &str) -> Option<Values> {
    match action {
        ArgAction::SetTrue => Some(Values::Switch(
            super::parse_bool("proxy option", value.to_str()?).ok()?,
        )),
        ArgAction::Append => Some(Values::Set(
            value
                .to_str()?
                .split(if id == "routes" { '\n' } else { ',' })
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(OsString::from)
                .collect(),
        )),
        ArgAction::Set if numeric_setting(id) || id == "budget_usd" => {
            Some(Values::Set(vec![OsString::from(value.to_str()?.trim())]))
        }
        ArgAction::Set => Some(Values::Set(vec![value])),
        _ => None,
    }
}

fn file_values(action: &ArgAction, value: toml::Value, id: &str) -> Option<Values> {
    let numeric = numeric_setting(id);
    match (action, value) {
        (ArgAction::SetTrue, toml::Value::Boolean(value)) => Some(Values::Switch(value)),
        (ArgAction::Set, toml::Value::String(value)) if !numeric => {
            Some(Values::Set(vec![OsString::from(value)]))
        }
        (ArgAction::Set, toml::Value::Float(value)) if id == "output_holdout" => {
            Some(Values::Set(vec![OsString::from(value.to_string())]))
        }
        // Fractional budgets use a quoted decimal, never a rounded TOML float.
        (ArgAction::Set, toml::Value::Integer(value)) if numeric || id == "budget_usd" => {
            Some(Values::Set(vec![OsString::from(value.to_string())]))
        }
        (ArgAction::Append, toml::Value::Array(values)) => values
            .iter()
            .map(|value| value.as_str().map(OsString::from))
            .collect::<Option<Vec<_>>>()
            .map(Values::Set),
        _ => None,
    }
}

fn extend(args: &mut Vec<OsString>, long: &str, values: Values) {
    match values {
        Values::Switch(true) => args.push(OsString::from(format!("--{long}"))),
        Values::Switch(false) => {}
        // The '=' keeps inherited strings as data, even if they begin with '--'.
        Values::Set(values) => args.extend(values.iter().map(|value| {
            let mut arg = OsString::from(format!("--{long}="));
            arg.push(value);
            arg
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_defaults_bound_worker_and_idle_connection_counts() {
        let defaults = ProxyArgs::try_parse_from(["tokenfold-proxy"]).unwrap();
        let cpus = std::thread::available_parallelism().map_or(2, usize::from);
        assert_eq!(defaults.worker_count(), cpus.saturating_mul(2).clamp(4, 16));
        assert_eq!(
            defaults.effective_queue_capacity(),
            defaults.worker_count() * 2
        );
        assert_eq!(
            (
                defaults.upstream_pool_max_idle,
                defaults.upstream_pool_max_idle_per_host
            ),
            (10, 3)
        );
        assert!(defaults.uses_default_upstream_pool());

        let overridden = ProxyArgs::try_parse_from([
            "tokenfold-proxy",
            "--workers",
            "1",
            "--queue-capacity",
            "5",
            "--upstream-pool-max-idle",
            "0",
        ])
        .unwrap();
        assert_eq!(
            (
                overridden.worker_count(),
                overridden.effective_queue_capacity()
            ),
            (1, 5)
        );
        assert!(!overridden.uses_default_upstream_pool());
        for limit in [
            "--upstream-pool-max-idle",
            "--upstream-pool-max-idle-per-host",
        ] {
            assert!(ProxyArgs::try_parse_from(["tokenfold-proxy", limit, "257"]).is_err());
        }
    }

    #[test]
    fn response_cache_is_opt_in_and_loopback_only_after_merging() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        assert!(!resolve(&[]).unwrap().args.response_cache);
        assert!(resolve(&["--response-cache"]).unwrap().args.response_cache);
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("tokenfold-response-cache-{stamp}.toml"));
        std::fs::write(&path, "[proxy]\nresponse_cache=true").unwrap();
        let config = path.to_str().unwrap();
        let applied = resolve(&["--config", config]).unwrap();
        assert!(!applied.args.uses_default_forwarding_limits());
        assert_eq!(
            applied.public_view().unwrap()["response_cache"],
            json!({"value":true,"source":"config_file"})
        );
        for flag in ["--stateless", "--observe", "--bind=0.0.0.0:8080"] {
            assert!(resolve(&["--config", config, flag]).is_err());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn model_routes_are_advisory_unless_explicitly_enforced_after_merging() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let defaults = resolve(&[]).unwrap().args;
        assert!(defaults.model_routes.is_none() && !defaults.enforce_model_routes);
        assert!(resolve(&["--enforce-model-routes"]).is_err());
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("tokenfold-model-routes-{stamp}.toml"));
        std::fs::write(&path, "[proxy]\nmodel_routes='private-routes'").unwrap();
        let config = path.to_str().unwrap();
        let advice = resolve(&["--config", config]).unwrap();
        assert!(!advice.args.enforce_model_routes);
        assert!(!advice.args.uses_default_forwarding_limits());
        let applied = resolve(&["--config", config, "--enforce-model-routes"]).unwrap();
        assert!(applied.args.enforce_model_routes);
        let view = applied.public_view().unwrap();
        assert_eq!(
            view["model_routes"],
            json!({"configured":true,"source":"config_file"})
        );
        assert_eq!(
            view["enforce_model_routes"],
            json!({"value":true,"source":"flag"})
        );
        assert!(!view.to_string().contains("private-routes"));
        std::fs::write(&path, "[proxy]\nenforce_model_routes=true").unwrap();
        let flags = ["--config", config, "--model-routes", "rules"];
        assert!(resolve(&flags).unwrap().args.enforce_model_routes);
        for conflict in ["--observe", "--no-compress"] {
            let mut conflicting = flags.to_vec();
            conflicting.push(conflict);
            assert!(resolve(&conflicting).is_err());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn debug_snapshots_require_persistence_and_never_report_the_path() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        assert!(resolve(&[]).unwrap().args.debug_dump_dir.is_none());
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("tokenfold-debug-{stamp}.toml"));
        std::fs::write(&path, "[proxy]\ndebug_dump_dir='private-wire'").unwrap();
        let config = path.to_str().unwrap();
        let saved = resolve(&["--config", config]).unwrap();
        assert_eq!(
            saved.args.debug_dump_dir,
            Some(PathBuf::from("private-wire"))
        );
        assert_eq!(
            saved.public_view().unwrap()["debug_dump_dir"],
            json!({"configured": true, "source": "config_file"})
        );
        let explicit = resolve(&["--config", config, "--debug-dump-dir", "override"]).unwrap();
        assert_eq!(
            explicit.args.debug_dump_dir,
            Some(PathBuf::from("override"))
        );
        assert_eq!(explicit.sources["debug_dump_dir"], ProxySource::Flag);
        assert!(resolve(&["--config", config, "--stateless"]).is_err());
        assert!(resolve(&["--debug-dump-dir", "wire", "--stateless"]).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn output_steering_is_opt_in_bounded_and_not_reusable() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let default = resolve(&[]).unwrap().args;
        assert_eq!(
            (default.output_steering, default.output_holdout),
            (None, 0.0)
        );
        for bad in [
            "--output-steering=0",
            "--output-steering=5",
            "--output-holdout=0",
        ] {
            assert!(resolve(&[bad]).is_err(), "{bad}");
        }
        for bad in [
            "--stateless",
            "--observe",
            "--no-compress",
            "--envelope-minify",
            "--fidelity=reversible",
            "--fidelity=lossless",
            "--output-holdout=NaN",
            "--output-holdout=-0.1",
            "--output-holdout=1.01",
            "--output-holdout=inf",
        ] {
            assert!(resolve(&["--output-steering=1", bad]).is_err(), "{bad}");
        }
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "tokenfold-steering-{}-{stamp}.toml",
            std::process::id()
        ));
        let config = path.to_str().unwrap();
        std::fs::write(&path, "[steering]\nlevel=4\nholdout=0.25\n").unwrap();
        let resolved = resolve(&["--config", config]).unwrap();
        assert_eq!(resolved.args.output_steering, Some(4));
        assert_eq!(resolved.args.output_holdout, 0.25);
        assert_eq!(
            resolved.public_view().unwrap()["output_steering"]["value"],
            4
        );
        assert_eq!(resolved.sources["output_holdout"], ProxySource::ConfigFile);
        assert!(!resolved.args.uses_default_forwarding_limits());
        let overridden = resolve(&[
            "--config",
            config,
            "--output-steering=1",
            "--output-holdout=1",
        ])
        .unwrap();
        assert_eq!(overridden.args.output_steering, Some(1));
        assert_eq!(overridden.args.output_holdout, 1.0);
        for invalid in [
            "[proxy]\noutput_steering=1",
            "[steering]\nlevel=1\nholduot=0.3",
            "[steering]\nlevel=1\nholdout=nan",
            "[steering]\nlevel=1\n[policy]\nfrozen_prefix_messages=1",
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(resolve(&["--config", config]).is_err(), "{invalid}");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn expansion_requires_explicit_budget_and_reversible_forwarding() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let default = resolve(&[]).unwrap();
        assert_eq!(default.args.expand_budget_tokens, None);
        assert!(!default.sources.contains_key("expand_budget_tokens"));
        let fidelity = "--fidelity=reversible";
        let expand = "--expand-budget-tokens=8192";
        assert!(resolve(&[expand]).is_err());
        for n in [0, 1, 8192, 8193] {
            let result = resolve(&[fidelity, &format!("--expand-budget-tokens={n}")]);
            if n == 1 || n == 8192 {
                let args = result.unwrap().args;
                assert_eq!(args.expand_budget_tokens, Some(n));
                assert!(!args.uses_default_forwarding_limits());
            } else {
                assert!(result.is_err());
            }
        }
        for conflict in [
            "--observe",
            "--no-compress",
            "--envelope-minify",
            "--allow-trim",
            "--client-usage=uncompressed",
            "--output-steering=1",
            "--auto-cache-control",
            "--budget-usd=1",
            "--tpm=100",
            "--response-cache",
        ] {
            assert!(
                resolve(&[fidelity, expand, "--cache-mode=token", conflict]).is_err(),
                "{conflict}"
            );
        }
        assert!(resolve(&[fidelity, expand, "--retrieve-tool"]).is_ok());
    }

    #[test]
    fn select_runtime_requires_explicit_reversible_token_mode() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec![
                "tokenfold-proxy".into(),
                "--select-runtime=approval.json".into(),
            ];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let fidelity = "--fidelity=reversible";
        let token = "--cache-mode=token";
        assert!(resolve(&[token]).is_err());
        assert!(resolve(&[fidelity, "--cache-mode=stable"]).is_err());
        for flag in ["--observe", "--no-compress", "--stateless", "--healthcheck"] {
            assert!(resolve(&[fidelity, token, flag]).is_err());
        }
        let active = resolve(&[fidelity, token]).unwrap();
        assert!(active.args.select_runtime.is_some());
        assert!(!active.args.uses_default_forwarding_limits());
    }

    #[test]
    fn retrieve_tool_requires_explicit_consent_and_reversible_forwarding() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let default = resolve(&[]).unwrap();
        assert!(!default.args.retrieve_tool);
        assert!(!default.sources.contains_key("retrieve_tool"));
        let flags = ["--retrieve-tool", "--fidelity=reversible"];
        assert!(resolve(&flags[..1]).is_err());
        let enabled = resolve(&flags).unwrap();
        assert!(enabled.args.retrieve_tool);
        assert!(!enabled.args.uses_default_forwarding_limits());
        for conflict in [
            "--observe",
            "--no-compress",
            "--stateless",
            "--envelope-minify",
        ] {
            assert!(
                resolve(&[flags[0], flags[1], conflict]).is_err(),
                "{conflict}"
            );
        }
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "tokenfold-retrieve-tool-{}-{stamp}.toml",
            std::process::id()
        ));
        let config = path.to_str().unwrap();
        std::fs::write(&path, "[proxy]\nfidelity='reversible'").unwrap();
        assert!(resolve(&[flags[0], "--config", config]).is_ok());
        std::fs::write(&path, "[proxy]\nfidelity='reversible'\nretrieve_tool=true").unwrap();
        assert!(resolve(&["--config", config]).is_err());
        std::fs::write(
            &path,
            "[proxy]\nfidelity='reversible'\nexpand_budget_tokens=300",
        )
        .unwrap();
        assert!(resolve(&["--config", config]).is_err());
        std::fs::write(&path, "[policy]\nfrozen_prefix_messages=1").unwrap();
        assert!(resolve(&[flags[0], flags[1], "--config", config]).is_err());
        assert!(resolve(&["--expand-budget-tokens=300", flags[1], "--config", config]).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn allow_trim_requires_reversible_token_mode_and_explicit_host_consent() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let default = resolve(&[]).unwrap();
        assert!(!default.args.allow_trim);
        assert!(!default.sources.contains_key("allow_trim"));
        assert!(default.public_view().unwrap().get("allow_trim").is_none());
        let flags = [
            "--allow-trim",
            "--fidelity=reversible",
            "--cache-mode=token",
        ];
        let enabled = resolve(&flags).unwrap();
        assert!(enabled.args.allow_trim);
        assert!(!enabled.args.uses_default_forwarding_limits());
        assert!(resolve(&flags[..2]).is_err());
        assert!(resolve(&[flags[0], flags[2]]).is_err());
        for conflict in [
            "--observe",
            "--no-compress",
            "--stateless",
            "--retrieval-backend=memory",
            "--retrieval-ttl-secs=10",
            "--envelope-minify",
            "--tool-schema=compact",
            "--auto-cache-control",
            "--output-steering=1",
        ] {
            assert!(
                resolve(&[flags[0], flags[1], flags[2], conflict]).is_err(),
                "{conflict}"
            );
        }
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "tokenfold-trim-{}-{stamp}.toml",
            std::process::id()
        ));
        let config = path.to_str().unwrap();
        std::fs::write(&path, "[proxy]\nallow_trim=true").unwrap();
        assert!(resolve(&[flags[1], flags[2], "--config", config]).is_err());
        std::fs::write(&path, "[policy]\nfrozen_prefix_messages=1").unwrap();
        assert!(resolve(&[flags[0], flags[1], flags[2], "--config", config]).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cache_advice_automatic_control_and_stabilization_are_cli_only_and_not_reusable() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let default = resolve(&[]).unwrap();
        assert!(!default.args.cache_advisor && !default.args.auto_cache_control);
        assert!(!default.args.stabilize);
        for id in [
            "cache_advisor",
            "auto_cache_control",
            "stabilize",
            "experimental_line_runs",
        ] {
            assert!(!default.sources.contains_key(id));
            assert!(default.public_view().unwrap().get(id).is_none());
        }
        let advice = resolve(&["--cache-advisor"]).unwrap();
        assert!(advice.args.cache_advisor && !advice.args.auto_cache_control);
        assert!(!advice.args.uses_default_forwarding_limits());
        let auto = resolve(&["--auto-cache-control", "--observe"]).unwrap();
        assert!(auto.args.auto_cache_control && auto.args.observe);
        assert!(!auto.args.uses_default_forwarding_limits());
        let stable = resolve(&["--stabilize", "--observe"]).unwrap();
        assert!(stable.args.stabilize && stable.args.observe);
        let standalone = resolve(&["--stabilize"]).unwrap();
        assert!(!standalone.args.uses_default_upstream_transport());
        for conflict in [
            "--cache-mode=token",
            "--auto-cache-control",
            "--observations",
            "--allow-trim",
            "--retrieve-tool",
            "--expand-budget-tokens=1",
            "--websocket-relay",
            "--launch-stdio",
            "--claude-service",
        ] {
            assert!(resolve(&["--stabilize", conflict]).is_err(), "{conflict}");
        }
        for conflict in [
            "--no-compress",
            "--envelope-minify",
            "--fidelity=reversible",
            "--fidelity=lossless",
            "--tool-schema=compact",
            "--output-steering=1",
        ] {
            assert!(resolve(&["--stabilize", conflict]).is_err(), "{conflict}");
            assert!(
                matches!(
                    resolve(&["--auto-cache-control", "--cache-mode=token", conflict]),
                    Err(ProxyArgsError::Cli(_))
                ),
                "{conflict}"
            );
        }
        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "tokenfold-cache-{}-{stamp}.toml",
            std::process::id()
        ));
        for invalid in [
            "[proxy]\ncache_advisor=true",
            "[proxy]\nauto_cache_control=true",
            "[proxy]\nstabilize=true",
            "[policy]\nfrozen_prefix_messages=1",
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(
                resolve(&["--stabilize", "--config", path.to_str().unwrap()]).is_err(),
                "{invalid}"
            );
            assert!(
                resolve(&["--auto-cache-control", "--config", path.to_str().unwrap()]).is_err(),
                "{invalid}"
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tool_schema_compaction_requires_explicit_opt_in_and_token_mode() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        assert!(resolve(&[]).unwrap().args.tool_schema.is_none());
        let compact = resolve(&["--tool-schema", "compact", "--cache-mode=token"]).unwrap();
        assert_eq!(compact.args.tool_schema.as_deref(), Some("compact"));
        assert!(!compact.sources.contains_key("tool_schema"));
        assert!(resolve(&["--tool-schema=compact"]).is_err());
        assert!(resolve(&["--tool-schema=unknown", "--cache-mode=token"]).is_err());
        for conflict in [
            "--no-compress",
            "--envelope-minify",
            "--fidelity=reversible",
            "--fidelity=lossless",
        ] {
            assert!(matches!(
                resolve(&["--tool-schema=compact", "--cache-mode=token", conflict]),
                Err(ProxyArgsError::Cli(_))
            ));
        }
    }

    #[test]
    fn spend_budget_uses_exact_micros_and_requires_an_explicit_cap() {
        let resolve = |flags: &[&str]| {
            let mut argv = vec!["tokenfold-proxy".into()];
            argv.extend(flags.iter().map(OsString::from));
            resolve_proxy_args(argv)
        };
        let defaults = resolve(&[]).unwrap().args;
        assert_eq!(defaults.budget_micros(), None);
        assert_eq!(defaults.budget_period, "day");
        assert_eq!(defaults.budget_estimated_basis, "block");
        for amount in [
            "",
            "0",
            "0.000000",
            "-1",
            "+1",
            ".5",
            "1.",
            "1.0000001",
            "1e2",
            "NaN",
            "18446744073709.551616",
        ] {
            assert!(resolve(&["--budget-usd", amount]).is_err(), "{amount}");
        }
        for (amount, micros) in [
            ("0.000001", 1),
            ("3.25", 3_250_000),
            ("18446744073709.551615", u64::MAX),
        ] {
            let args = resolve(&["--budget-usd", amount]).unwrap().args;
            assert_eq!(args.budget_micros(), Some(micros));
            assert!(!args.uses_default_forwarding_limits());
        }
        for flag in ["--budget-period=day", "--budget-estimated-basis=block"] {
            assert!(resolve(&[flag]).is_err());
        }
        for flag in ["--budget-period=year", "--budget-estimated-basis=estimate"] {
            assert!(resolve(&["--budget-usd=5", flag]).is_err());
        }

        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("tokenfold-budget-{stamp}.toml"));
        let config = path.to_str().unwrap();
        std::fs::write(
            &path,
            "[proxy]\nbudget_period='month'\nbudget_estimated_basis='count'",
        )
        .unwrap();
        assert!(resolve(&["--config", config]).is_err());
        let resolved = resolve(&["--config", config, "--budget-usd=10"]).unwrap();
        let view = resolved.public_view().unwrap();
        assert_eq!(view["budget_usd"], json!({"source":"flag", "value":"10"}));
        assert_eq!(
            view["budget_period"],
            json!({"source":"config_file", "value":"month"})
        );
        assert_eq!(view["budget_estimated_basis"]["value"], "count");
        for (value, micros) in [("5", 5_000_000), ("'5.000001'", 5_000_001)] {
            std::fs::write(&path, format!("[proxy]\nbudget_usd={value}")).unwrap();
            let args = resolve(&[
                "--config",
                config,
                "--budget-period=hour",
                "--budget-estimated-basis=ignore",
            ])
            .unwrap()
            .args;
            assert_eq!(args.budget_micros(), Some(micros));
        }
        std::fs::write(&path, "[proxy]\nbudget_usd=0.0000001").unwrap();
        assert!(resolve(&["--config", config]).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rate_limits_are_positive_opt_in_and_prevent_reuse() {
        let defaults = ProxyArgs::try_parse_from(["tokenfold-proxy"]).unwrap();
        assert_eq!((defaults.rpm, defaults.tpm), (None, None));
        assert!(defaults.uses_default_forwarding_limits());
        for id in ["rpm", "tpm"] {
            assert!(numeric_setting(id));
            for invalid in ["0", "-1", "1.5", "18446744073709551616"] {
                assert!(
                    ProxyArgs::try_parse_from(["tokenfold-proxy", &format!("--{id}={invalid}")])
                        .is_err()
                );
            }
            let resolved =
                resolve_proxy_args(vec!["tokenfold-proxy".into(), format!("--{id}=42").into()])
                    .unwrap();
            assert!(!resolved.args.uses_default_forwarding_limits());
            assert_eq!(
                resolved.public_view().unwrap()[id],
                json!({"value":42, "source":ProxySource::Flag})
            );
        }
    }

    #[test]
    fn proxy_attribution_hashes_labels_and_keeps_values_private() {
        let resolve = |value: &str| {
            resolve_proxy_args(vec![
                "tokenfold-proxy".into(),
                format!("--attribution={value}").into(),
            ])
        };
        let resolved = resolve("project=private-project,agent=private-agent").unwrap();
        assert_eq!(
            resolved.attribution_agent,
            Some(crate::measurement::opaque_id("private-agent"))
        );
        assert_eq!(
            resolved.attribution_project,
            Some(crate::measurement::opaque_id("private-project"))
        );
        let view = resolved.public_view().unwrap();
        assert_eq!(
            view["attribution"],
            json!({"configured":true, "source":ProxySource::Flag})
        );
        assert!(!view.to_string().contains("private-"));
        assert!(resolve("agent=a").unwrap().attribution_project.is_none());
        assert!(resolve("project=b").unwrap().attribution_agent.is_none());

        for value in [
            "",
            "agent=",
            "tag=a,tag=b",
            "private-value",
            "user=private-value",
            "agent=private-value/",
            "agent=private-value,agent=a",
            "project=b,project=private-value",
            "agent=private-value,",
        ] {
            let error = resolve(value).err().unwrap();
            assert!(matches!(error, ProxyArgsError::Cli(_)));
            assert!(!format!("{error:?}").contains("private-value"));
        }
    }

    #[test]
    fn upstream_retries_default_off_and_accept_one_extra_attempt() {
        let command = ProxyArgs::command();
        let args = command
            .try_get_matches_from(["tokenfold-proxy", "--retry-max-attempts", "1"])
            .unwrap();
        assert_eq!(args.get_one::<u8>("retry_max_attempts"), Some(&1));
        assert_eq!(
            ProxyArgs::command()
                .get_matches_from(["tokenfold-proxy"])
                .get_one::<u8>("retry_max_attempts"),
            Some(&0)
        );
        assert!(ProxyArgs::try_parse_from(["tokenfold-proxy", "--retry-max-attempts=4"]).is_err());
    }

    #[test]
    fn request_body_limit_defaults_to_100_mib() {
        let cli =
            ProxyArgs::try_parse_from(["tokenfold-proxy", "--upstream", "https://example.invalid"])
                .unwrap();
        assert_eq!(cli.max_body_bytes, 100 * 1024 * 1024);
        assert_eq!(cli.max_compress_bytes, DEFAULT_MAX_COMPRESS_BYTES);
    }

    #[test]
    fn upstream_phase_timeout_flags_are_independent_and_bounded() {
        let args = [
            "tokenfold-proxy",
            "--connect-timeout-secs=2",
            "--response-timeout-secs=3",
            "--stream-timeout-secs=4",
        ];
        assert!(ProxyArgs::try_parse_from(args).is_ok());
        for flag in [
            "--connect-timeout-secs",
            "--response-timeout-secs",
            "--stream-timeout-secs",
        ] {
            for invalid in ["0", "86401"] {
                assert_eq!(
                    ProxyArgs::try_parse_from(["tokenfold-proxy", &format!("{flag}={invalid}")])
                        .err()
                        .unwrap()
                        .kind(),
                    ErrorKind::ValueValidation
                );
            }
        }
    }

    #[test]
    fn claude_roles_default_to_a_longer_exchange_without_overriding_host_limits() {
        const CHILD: &str = "TOKENFOLD_TEST_CLAUDE_EXCHANGE_TIMEOUT";
        const TIMEOUT: &str = "TOKENFOLD_PROXY_UPSTREAM_TIMEOUT_SECS";
        if let Some(path) = std::env::var_os(CHILD) {
            let config = PathBuf::from(path);
            let resolve_args = |mode: &str, role: Option<&str>, extra: &[&str]| {
                let mut argv = vec![
                    OsString::from("tokenfold-proxy"),
                    "--config".into(),
                    config.as_os_str().to_owned(),
                    "--client-usage".into(),
                    mode.into(),
                ];
                argv.extend(role.map(OsString::from));
                argv.extend(extra.iter().copied().map(OsString::from));
                resolve_proxy_args(argv)
            };
            let resolve = |mode, role, extra: &[&str]| {
                let resolved = resolve_args(mode, role, extra)?;
                assert_eq!(resolved.args.stream_timeout_secs, Some(9));
                Ok::<_, ProxyArgsError>((
                    resolved.args.upstream_timeout_secs,
                    resolved.sources["upstream_timeout_secs"],
                ))
            };
            let claude_modes = [Some("--launch-stdio"), Some("--claude-service")];
            let limit = |extra: &[&str]| {
                let resolved = resolve_args("provider", Some("--launch-stdio"), extra).unwrap();
                (
                    resolved.args.max_compress_bytes,
                    resolved.sources["max_compress_bytes"],
                )
            };
            let managed = ["--launch-long-history"];
            assert!(resolve_args("provider", None, &managed).is_err());
            assert_eq!(
                limit(&["--launch-long-history", "--max-compress-bytes=0"]),
                (0, ProxySource::Flag)
            );
            if std::env::var_os(TIMEOUT).is_some() {
                assert_eq!(limit(&managed), (131072, ProxySource::Environment));
                for role in claude_modes {
                    assert_eq!(
                        resolve("uncompressed", role, &[]).unwrap(),
                        (330, ProxySource::Environment)
                    );
                    assert_eq!(
                        resolve("uncompressed", role, &["--upstream-timeout-secs=340"]).unwrap(),
                        (340, ProxySource::Flag)
                    );
                }
            } else {
                assert_eq!(
                    limit(&[]),
                    (DEFAULT_MAX_COMPRESS_BYTES, ProxySource::Default)
                );
                assert_eq!(limit(&managed), (1024 * 1024, ProxySource::Default));
                assert_eq!(
                    resolve("provider", None, &[]).unwrap(),
                    (300, ProxySource::Default)
                );
                assert_eq!(
                    resolve("provider", Some("--launch-stdio"), &[]).unwrap(),
                    (300, ProxySource::Default)
                );
                assert!(resolve("provider", Some("--claude-service"), &[]).is_err());
                assert!(
                    resolve(
                        "uncompressed",
                        Some("--claude-service"),
                        &["--launch-stdio"]
                    )
                    .is_err()
                );
                assert_eq!(
                    resolve("uncompressed", None, &[]).unwrap(),
                    (300, ProxySource::Default)
                );
                for role in claude_modes {
                    assert_eq!(
                        resolve("uncompressed", role, &[]).unwrap(),
                        (660, ProxySource::Default)
                    );
                }
                std::fs::write(
                    &config,
                    "[proxy]\nstream_timeout_secs = 9\nupstream_timeout_secs = 300\n",
                )
                .unwrap();
                for role in claude_modes {
                    assert_eq!(
                        resolve("uncompressed", role, &[]).unwrap(),
                        (300, ProxySource::ConfigFile)
                    );
                }
                std::fs::write(&config, "[proxy]\nmax_compress_bytes = 262144\n").unwrap();
                assert_eq!(limit(&managed), (262144, ProxySource::ConfigFile));
                std::fs::write(&config, "[proxy]\nlaunch_long_history = true\n").unwrap();
                assert!(resolve_args("provider", Some("--launch-stdio"), &[]).is_err());
                std::fs::write(&config, "[proxy]\nclaude_service = true\n").unwrap();
                assert!(resolve("uncompressed", None, &[]).is_err());
            }
            return;
        }

        let stamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let config = std::env::temp_dir().join(format!(
            "tokenfold-test-claude-timeout-{}-{stamp}.toml",
            std::process::id()
        ));
        for timeout in [None, Some("330")] {
            let settings = if timeout.is_some() {
                "[proxy]\nstream_timeout_secs = 9\nupstream_timeout_secs = 300\n"
            } else {
                "[proxy]\nstream_timeout_secs = 9\n"
            };
            std::fs::write(&config, settings).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "config::proxy::tests::claude_roles_default_to_a_longer_exchange_without_overriding_host_limits"])
                .env(CHILD, &config)
                .env("TOKENFOLD_PROXY_CLAUDE_SERVICE", "true")
                .env("TOKENFOLD_PROXY_LAUNCH_LONG_HISTORY", "true")
                .env_remove("TOKENFOLD_PROXY_MAX_COMPRESS_BYTES")
                .env_remove("TOKENFOLD_PROXY_STREAM_TIMEOUT_SECS")
                .env_remove(TIMEOUT);
            if let Some(timeout) = timeout {
                child
                    .env(TIMEOUT, timeout)
                    .env("TOKENFOLD_PROXY_MAX_COMPRESS_BYTES", "131072");
            }
            let output = child.output().unwrap();
            std::fs::remove_file(&config).unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
    }
}
