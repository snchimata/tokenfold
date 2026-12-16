//! Request handling for `tokenfold-proxy`.
//!
//! Scope: compress provider-shaped JSON requests before forwarding upstream, pass SSE responses
//! through unbuffered, reject conflicting-framing (CL.TE/TE.CL) requests before any upstream
//! call, and never log a credential header value. Alongside those provider-facing duties the
//! proxy serves the tokenfold-native control routes `/v1/retrieve`, `/v1/retrieve/{hash}`,
//! `/v1/retrieve/stats`, `/stats`, `/stats-history`, `/stats/reset`, `/dashboard`, `/config`, `/metrics`, and `/quota`.
//!
//! Deliberately still deferred (see `handle`'s route dispatch):
//! `/cache/clear`, and the `/admin/*`/`/debug/*` dev surfaces.

use std::borrow::Cow;
use std::cell::Cell;
use std::io::{self, Cursor, Read};
use std::net::SocketAddr;
use std::panic::{self, AssertUnwindSafe};
#[cfg(test)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, StatusCode};
use tokenfold_adapters::observation::{
    Disposition, compress_gemini_observations_since, compress_gemini_stable_since,
    compress_observations_with_pin_since, gemini_protected_parts, observation_policy_revision,
    plan_reversible_forwarding_with_provenance,
};
use tokenfold_adapters::session::{SessionLedger, provider_lineage_anchor};
use tokenfold_adapters::{AdapterFormat, ObservationPolicy};
use tokenfold_core::budget::CompressionPolicyBuilder;
use tokenfold_core::config::{
    AnalyticsSettings, DEFAULT_RETRIEVAL_GC_INTERVAL_SECS, RetrievalRetention,
};
use tokenfold_core::measurement::{
    AuthKind, CompletionState, EventSink, MeasurementEvent, MeasurementReader, MeasurementSpec,
    ModelResolution, UsageDisposition, format_event_line, opaque_id, resolve_model,
};
use tokenfold_core::proxy_registry::ProxyIdentity;
use tokenfold_core::report::{
    CompressionReport, FIDELITY_SCHEMA_VERSION, RetrievalReport, TransformStatus,
};
use tokenfold_core::retrieval_store::{
    DEFAULT_TTL_SECONDS, RetrievalOutcome, RetrievalQuery, RetrievalStore, RetrievedOriginal,
    hex_sha256, parse_retrieval_reference,
};
use tokenfold_core::stats::{self, LedgerRecord, LedgerStore, RetrievalActivity};
use tokenfold_core::status::Status;
use tokenfold_core::token_estimator::{ByteHeuristicEstimator, TokenEstimator};
use tokenfold_core::transforms::redaction::{RedactionOutcome, contains_secret};
use tokenfold_core::{
    CompressionInput, CompressionPolicy, Fidelity, InputFormat, Preset, PruningPolicy,
    Representation, TokenFoldError,
};
use ureq::http::{Uri, uri::PathAndQuery};

use crate::{
    attempt_log::AttemptLog,
    cache_layout,
    control::Metrics,
    guard,
    ingress::{self, Job, Queue, Reply},
    quota::{Family as QuotaFamily, Quota},
    receipt_store::{Receipt, ReceiptStore},
    routes::{
        Routes, count_generation_path, gemini_generation, gemini_generation_model, provider_adapter,
    },
    thinking,
    upstream::should_forward_header,
};

pub(crate) type BodyReader = Box<dyn Read>;
const MAX_BUFFERED_RESPONSE_BYTES: usize = 1024 * 1024;
const ANTHROPIC_MESSAGES_ROUTE: &str = "/v1/messages";
const GEMINI_CONFLICT: (u16, &str) = (422, "cannot safely rewrite protected Gemini thought parts");
const GEMINI_REPLAY_CONFLICT: &str = "Gemini stable prefix could not be verified or committed";

thread_local! {
    static PRIVATE_WORK: Cell<bool> = const { Cell::new(false) };
}

fn recover_private<T>(work: impl FnOnce() -> T) -> Option<T> {
    static INSTALL_HOOK: Once = Once::new();
    INSTALL_HOOK.call_once(|| {
        // The default hook prints the panic even when it will be caught. A
        // dependency's panic message may contain request data; log only fixed warnings.
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !PRIVATE_WORK.try_with(Cell::get).unwrap_or(false) {
                previous(info);
            }
        }));
    });
    PRIVATE_WORK.with(|active| {
        let previous = active.replace(true);
        let outcome = match panic::catch_unwind(AssertUnwindSafe(work)) {
            Ok(value) => Some(value),
            Err(payload) => {
                // An arbitrary panic payload may itself have a panicking Drop.
                if let Err(secondary) = panic::catch_unwind(AssertUnwindSafe(|| drop(payload))) {
                    std::mem::forget(secondary);
                }
                None
            }
        };
        active.set(previous);
        outcome
    })
}

fn recover_compression<T>(_config: &ProxyConfig, work: impl FnOnce() -> T) -> Option<T> {
    recover_private(|| {
        #[cfg(test)]
        panic_if_injected(_config);
        work()
    })
}

mod mcp_http;
mod session_originals;
mod trim;
pub(crate) use session_originals::Expansions;

pub struct ProxyConfig {
    pub(crate) claude_vertex_prefix: Option<String>,
    pub mcp_http: bool,
    pub started_at: Instant,
    pub service_profile: Option<&'static str>,
    pub ledger_client: Option<&'static str>,
    pub attribution_agent: Option<String>,
    pub attribution_project: Option<String>,
    pub attribution_tag: Option<String>,
    pub identity: ProxyIdentity,
    pub attempt_log: Option<Arc<AttemptLog>>,
    pub receipts: Option<ReceiptStore>,
    pub wire_debug: Option<crate::wire_debug::WireDebug>,
    pub context_limits: crate::context_limit::Limits,
    pub metrics: Metrics,
    pub(crate) quota: Quota,
    pub(crate) model_routes: Option<crate::model_routes::ModelRoutes>,
    pub(crate) response_cache: Option<crate::response_cache::Cache>,
    pub(crate) spend_budget: Option<crate::spend::Budget>,
    pub(crate) rate_limit: crate::rate_limit::RateLimit,
    pub idle_exit: Option<Duration>,
    pub workers: usize,
    pub queue_capacity: usize,
    pub upstream_agent: ureq::Agent,
    pub(crate) websocket: Option<crate::ws_relay::Settings>,
    pub direct_default_request: bool,
    pub retry_max_attempts: u8,
    pub routes: Routes,
    pub admission: guard::Admission,
    pub analytics: AnalyticsSettings,
    pub(crate) turns: crate::usage::PendingTurns,
    pub max_body_bytes: usize,
    pub max_compress_bytes: usize,
    pub compress: bool,
    pub observe: bool,
    pub preset: Preset,
    pub target_tokens: Option<usize>,
    pub default_keep_ratio: Option<f64>,
    pub deadline_ms: Option<u64>,
    pub thresholds: tokenfold_core::budget::SizeThresholds,
    pub reserve_output_tokens: usize,
    pub role_policy: tokenfold_core::budget::RolePolicy,
    pub tool_policy: tokenfold_core::config::ToolPolicySettings,
    pub representation: Representation,
    pub mixed_tool_results: bool,
    pub experimental_line_runs: bool,
    pub disabled_compressors: Vec<String>,
    pub retrieval_store: Arc<RetrievalStore>,
    pub retrieval_activity: RetrievalActivity,
    pub retrieval_retention: RetrievalRetention,
    pub steering: Option<crate::steering::Pins>,
    pub retrieve_tool: bool,
    pub(crate) expansions: Option<Expansions>,
    pub allow_trim: bool,
    pub auto_cache_control: bool,
    pub cache_advisor: bool,
    pub stabilize: bool,
    pub compact_tools: bool,
    pub select_runtime: Option<Arc<tokenfold_adapters::hybrid_runtime::HybridRuntime>>,
    pub reversible_forwarding: bool,
    pub stable_cache: bool,
    pub envelope_minify: bool,
    /// Tool-result observation policy for routes owned by the adapter.
    pub observations: ObservationPolicy,
    /// What each session has already been sent, so a committed observation is never
    /// folded a second time and cross-turn stability is evidenced rather than assumed.
    /// Stable forwarding can infer a lineage when no explicit session was supplied.
    pub sessions: SessionLedger,
    #[cfg(test)]
    pub(crate) panic_next_compression: AtomicBool,
}

pub(crate) struct IdleExit {
    limit: Duration,
    activity: Mutex<(usize, Instant)>,
}

impl IdleExit {
    fn new(limit: Duration) -> Self {
        Self {
            limit,
            activity: Mutex::new((0, Instant::now())),
        }
    }

    pub(crate) fn queued(&self) {
        self.activity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .0 += 1;
    }

    pub(crate) fn finished(&self) {
        let mut activity = self
            .activity
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        activity.0 -= 1;
        if activity.0 == 0 {
            activity.1 = Instant::now();
        }
    }

    pub(crate) fn elapsed(&self) -> bool {
        let (pending, since) = *self
            .activity
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pending == 0 && since.elapsed() >= self.limit
    }
}

pub fn run(
    config: Arc<ProxyConfig>,
    listener: ingress::Listener,
    stopping: Arc<AtomicBool>,
    grace: Duration,
) -> io::Result<()> {
    let workers = config.workers;
    let queue = Arc::new(Queue::new(config.queue_capacity));
    let gc_cancelled = &AtomicBool::new(false);
    let idle = config.idle_exit.map(IdleExit::new).map(Arc::new);
    let (gc_wake, gc_stop) = mpsc::channel::<()>();
    let gc_interval = Duration::from_secs(
        config
            .retrieval_retention
            .gc_interval_secs
            .unwrap_or(DEFAULT_RETRIEVAL_GC_INTERVAL_SECS),
    );

    std::thread::scope(|scope| {
        if !gc_interval.is_zero() {
            let config = Arc::clone(&config);
            let stopping = Arc::clone(&stopping);
            scope.spawn(move || {
                let cancelled =
                    || gc_cancelled.load(Ordering::Relaxed) || stopping.load(Ordering::Relaxed);
                while matches!(
                    gc_stop.recv_timeout(gc_interval),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    if cancelled() {
                        break;
                    }
                    if config
                        .retrieval_store
                        .try_gc(config.retrieval_retention.max_store_bytes, cancelled)
                        .is_err()
                    {
                        eprintln!("warning: retrieval store cleanup failed; will retry");
                    }
                }
            });
        }
        for _ in 0..workers {
            let queue = &queue;
            let config = &config;
            let stopping = &stopping;
            scope.spawn(move || {
                loop {
                    let Some(job) = queue.receive() else { break };
                    let Job {
                        admitted,
                        start,
                        body,
                        reply,
                        _activity,
                    } = job;
                    let now = Instant::now();
                    let method = match &admitted.method {
                        Method::NonStandard(_) => "OTHER",
                        method => method.as_str(),
                    }
                    .to_owned();
                    let path = admitted.target.path();
                    let control = guard::control_route(path);
                    let route = control.unwrap_or_else(|| provider_route(path));
                    let accepting = !stopping.load(Ordering::SeqCst);
                    let status = if start.send(accepting).is_err() || !accepting {
                        503
                    } else if let Ok(body) = body.blocking_recv() {
                        match body {
                            Ok(body) => {
                                recover_private(|| handle(config, queue, admitted, body, reply))
                                    .unwrap_or_else(|| {
                                        // I/O may already have begun. Do not replay the request.
                                        eprintln!(
                                            "warning: proxy request stopped after an internal panic"
                                        );
                                        500
                                    })
                            }
                            Err(status) => status,
                        }
                    } else {
                        503
                    };
                    if control.is_none() {
                        config.metrics.record_request(now.elapsed());
                    }
                    log_access(&method, route, status, now.elapsed());
                }
            });
        }
        let result = ingress::run(
            listener,
            Arc::clone(&config),
            Arc::clone(&queue),
            idle.clone(),
            Arc::clone(&stopping),
            grace,
        );
        queue.stop();
        gc_cancelled.store(true, Ordering::Relaxed);
        drop(gc_wake);
        result
    })
}

pub(crate) fn busy_response(message: &str) -> Response<BodyReader> {
    let (_, mut response) = error_response(503, message);
    response.add_header(Header::from_bytes("Retry-After", "1").unwrap());
    response
}

pub(crate) struct Admitted {
    pub(crate) relay: Option<crate::ws_relay::Offer>,
    project_hash: Option<String>,
    method: Method,
    url: String,
    headers: Vec<Header>,
    peer: Option<SocketAddr>,
    target: PathAndQuery,
    http11: bool,
    pub(crate) retain_body: bool,
}

pub(crate) struct RequestHead {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) headers: Vec<Header>,
    pub(crate) peer: Option<SocketAddr>,
    pub(crate) http11: bool,
}

pub(crate) fn admit(
    config: &ProxyConfig,
    RequestHead {
        method,
        url,
        headers,
        peer,
        http11,
    }: RequestHead,
    unix_listener: bool,
) -> Result<Admitted, Response<BodyReader>> {
    let (target, project_hash) = check_framing(&headers)
        .and_then(|()| {
            guard::attributed_target(&url, &headers)
                .ok_or_else(|| "invalid HTTP request target".to_string())
        })
        .map_err(|message| error_response(400, &message).1)?;
    let path = target.path();
    config
        .admission
        .check(&headers, peer, unix_listener, path)
        .map_err(|(status, message)| error_response(status, message).1)?;

    if config.routes.codex_chatgpt() {
        match (&method, url.as_str()) {
            (Method::Get, "/livez" | "/readyz" | "/health") => {}
            (Method::Get, "/backend-api/codex/responses")
                if header_value(&headers, "upgrade")
                    .is_some_and(|v| v.eq_ignore_ascii_case("websocket")) =>
            {
                return Err(error_response(426, "use Responses HTTP streaming").1);
            }
            (Method::Post, "/backend-api/codex/responses") if target.as_str() == url => {
                let account = single_policy_header(&headers, "ChatGPT-Account-Id")
                    .ok()
                    .flatten();
                if !launcher_auth(false, &headers)
                    || !account.is_some_and(|id| {
                        !id.is_empty()
                            && id.len() <= 128
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                {
                    return Err(error_response(
                        401,
                        "Codex requires one bearer and account identifier",
                    )
                    .1);
                }
                if !plain_launcher_json(&headers) {
                    return Err(
                        error_response(400, "Codex requires plain JSON without overrides").1,
                    );
                }
            }
            _ => return Err(error_response(404, "unsupported Codex route").1),
        }
    }
    if let Some(cloud) = config.identity.claude_cloud.as_deref() {
        match (&method, url.as_str()) {
            (Method::Get, "/livez" | "/readyz" | "/health") => {}
            (Method::Post, raw)
                if raw == target.as_str()
                    && claude_cloud_path(
                        cloud,
                        config.claude_vertex_prefix.as_deref(),
                        &target,
                    ) =>
            {
                if !launcher_auth(cloud == "foundry", &headers) {
                    return Err(error_response(
                        401,
                        "Claude cloud requires one provider credential",
                    )
                    .1);
                }
                if !plain_launcher_json(&headers) {
                    return Err(error_response(
                        400,
                        "Claude cloud requires plain JSON without request overrides",
                    )
                    .1);
                }
            }
            _ => return Err(error_response(404, "unsupported Claude cloud route").1),
        }
    }
    if config.identity.copilot_passthrough {
        // Match the original target: project prefixes and query parameters are not BYOK routes.
        match (&method, url.as_str()) {
            (Method::Get, "/livez" | "/readyz" | "/health") => {}
            (Method::Post, "/v1/chat/completions") => {
                if !plain_launcher_json(&headers) {
                    return Err(error_response(
                        400,
                        "Copilot requires plain JSON without request overrides",
                    )
                    .1);
                }
            }
            _ => return Err(error_response(404, "unsupported Copilot route").1),
        }
    }
    if path == "/mcp" {
        if !config.mcp_http {
            return Err(error_response(404, "unknown control route").1);
        }
        config
            .admission
            .check_mcp(&headers, peer)
            .map_err(|(status, msg)| error_response(status, msg).1)?;
        mcp_http::check(&method, &headers, target.query().is_some())?;
    }
    if path == "/stats/reset" && method == Method::Post {
        if !config.analytics.enabled {
            return Err(error_response(403, "stats reset requires local analytics").1);
        }
        if target.query().is_some() {
            return Err(error_response(400, "stats reset takes no query parameters").1);
        }
    }
    let is_control = guard::control_route(path).is_some();
    let upgrade_requested = headers
        .iter()
        .filter(|header| header.field.equiv("connection"))
        .flat_map(|header| header.value.as_str().split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    // Preserve the legacy refusal for ambiguous Connection values without entering upgrade mode.
    let mut relay = None;
    if upgrade_requested
        || header_value(&headers, "connection")
            .is_some_and(|value| value.to_ascii_lowercase().contains("upgrade"))
    {
        if !is_control
            && method == Method::Get
            && upgrade_requested
            && header_value(&headers, "upgrade")
                .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            && provider_adapter(&Method::Post, path) == Some(AdapterFormat::OpenAiResponses)
            && header_value(&headers, "content-length").is_none_or(|length| length == "0")
            && header_value(&headers, "transfer-encoding").is_none()
        {
            if config.websocket.is_none() {
                // Stock Responses clients use this status to select HTTP/SSE fallback.
                return Err(error_response(
                    426,
                    "WebSocket relay is unavailable; use Responses HTTP streaming",
                )
                .1);
            }
            let invalid = || error_response(400, "invalid WebSocket upgrade").1;
            if !http11 {
                return Err(invalid());
            }
            let uri = config
                .routes
                .upstream(path)
                .request_uri(&target)
                .ok_or_else(invalid)?;
            let (request, expected) =
                crate::ws_handshake::offer(&headers, &uri).ok_or_else(invalid)?;
            relay = Some(crate::ws_relay::Offer {
                uri,
                request,
                expected,
            });
        } else {
            return Err(error_response(501, "protocol upgrades are not supported").1);
        }
    }
    if !is_control && !config.admission.matches_launch_key(&headers) {
        return Err(error_response(
            401,
            if config.identity.copilot_passthrough {
                "the owned Copilot proxy requires the launch API key without alternate credentials"
            } else {
                "the owned Codex proxy requires the launch API key without alternate credentials"
            },
        )
        .1);
    }
    let retain_body = !is_control
        || (method == Method::Post
            && matches!(
                path,
                "/v1/compress" | "/v1/retrieve" | "/v1/usage" | "/stats/reset" | "/mcp"
            ));
    Ok(Admitted {
        relay,
        project_hash,
        method,
        url,
        headers,
        peer,
        target,
        http11,
        retain_body,
    })
}

pub(crate) fn health_response(
    config: &ProxyConfig,
    head: &Admitted,
) -> Option<Response<BodyReader>> {
    if head.method != Method::Get {
        return None;
    }
    Some(match head.target.path() {
        "/livez" => text_response(200, "ok"),
        "/readyz" => json_response(
            200,
            &json!({"ready": true, "upstream": config.routes.default_host(), "version": env!("CARGO_PKG_VERSION")}),
        ),
        "/health" => {
            let mut health = json!({
                "uptime_secs": config.started_at.elapsed().as_secs(), "mode": forwarding_mode(config),
                "status": "ok", "upstream": config.routes.default_host(),
                "version": config.identity.version, "feature_digest": host_feature_digest(config),
                "service": config.identity.service, "preset": config.identity.preset,
                "pid": config.identity.pid, "instance_id": config.identity.instance_id,
                "upstream_sha256": config.identity.upstream_sha256, "registered": config.identity.registered,
                "reusable": config.identity.reusable
            });
            if let Some(backend) = &config.identity.claude_cloud {
                health["claude_cloud"] = json!(backend);
            } else if config.identity.copilot_passthrough {
                health["copilot_passthrough"] = json!(true);
            } else if guard::tcp_loopback(head.peer) {
                health["dashboard"] = json!(true);
            }
            if let Some(profile) = config.service_profile {
                health["service_profile"] = json!(profile);
            }
            if let Some(contract) = config.identity.reuse_contract {
                health["reuse_contract"] = json!(contract);
            }
            if config.identity.uncompressed_client_usage {
                health["uncompressed_client_usage"] = json!(true);
            }
            json_response(200, &health)
        }
        _ => return None,
    }.1)
}

fn handle(
    config: &ProxyConfig,
    queue: &Queue<Job>,
    admitted: Admitted,
    body: Vec<u8>,
    reply: Reply,
) -> u16 {
    let handler_started = Instant::now();
    let health = health_response(config, &admitted);
    let Admitted {
        project_hash,
        method,
        url,
        headers,
        peer,
        target,
        http11,
        ..
    } = admitted;
    let path = target.path();
    let is_control = guard::control_route(path).is_some();
    let has_body = method != Method::Head;
    let log_attempts = config.attempt_log.is_some() && !is_control;
    let save_receipt = config.receipts.is_some() && (!is_control || path == "/v1/compress");
    let mut accounting = ResponseAccounting {
        project_hash,
        dispatched: false,
        ledger: None,
        spend: None,
        attempts: (log_attempts
            || config.spend_budget.is_some()
            || (save_receipt && config.retrieve_tool))
            .then(Arc::default),
        trace_key: (log_attempts || save_receipt || config.wire_debug.is_some()).then(|| {
            let sequence = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            format!("{}:{sequence}", config.identity.instance_id)
        }),
        receipt: None,
        snapshot: None,
    };
    let (status, mut resp) = if let Some(response) = health {
        (200, response)
    } else {
        match (method.clone(), path) {
            (Method::Post, "/v1/compress") => handle_compress(
                config,
                &headers,
                &body,
                &mut accounting,
                guard::tcp_loopback(peer),
            ),
            (Method::Post, "/mcp") if config.mcp_http => mcp_http::respond(config, &body),
            (Method::Post, "/v1/usage") => handle_usage(config, &body),
            (Method::Post, "/v1/retrieve") => handle_retrieve_post(config, &headers, &body),
            (Method::Get, "/v1/retrieve/stats") => handle_retrieve_stats(config),
            (Method::Get, p) if p.starts_with("/v1/retrieve/") => {
                handle_retrieve_get(config, &headers, p, &url)
            }
            (Method::Get, "/dashboard" | "/dashboard/style.css" | "/config") => {
                dashboard_response(config, path)
            }
            (Method::Post, "/stats/reset") => handle_stats_reset(config, &body),
            (Method::Get, "/stats") => handle_stats(config, queue, &url, guard::tcp_loopback(peer)),
            (Method::Get, "/stats-history") => {
                let (status, mut response) = handle_stats_history(config, &url);
                response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
                (status, response)
            }
            (Method::Get, "/quota") => {
                let (status, mut response) =
                    json_response(200, &config.quota.report(Instant::now()));
                response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
                (status, response)
            }
            (Method::Get, "/metrics") => {
                let (status, mut response) =
                    text_response(200, &config.metrics.render(queue.depth()));
                response.add_header(
                    Header::from_bytes("Content-Type", "text/plain; version=0.0.4").unwrap(),
                );
                response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
                (status, response)
            }
            _ if is_control => error_response(404, "unknown control route"),
            _ => handle_passthrough(
                config,
                method,
                &target,
                &headers,
                body,
                http11,
                &mut accounting,
            ),
        }
    };
    if status >= 400 && !accounting.dispatched {
        config.metrics.record_refusal();
    }
    if let Some(receipt) = accounting.receipt.as_ref() {
        resp.add_header(
            Header::from_bytes("X-TokenFold-Receipt-Id", receipt.request_id.as_bytes())
                .expect("receipt IDs are hex"),
        );
    }
    reply.respond(resp, has_body);
    if let Some(mut ledger) = accounting.ledger {
        ledger.record.total_ms = Some(handler_started.elapsed().as_secs_f64() * 1000.0);
        ledger.publish(accounting.attempts.as_deref());
    }
    if accounting.dispatched
        && let Some(permit) = accounting.spend
    {
        let events = accounting
            .attempts
            .as_ref()
            .expect("budget attempts")
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        permit.settle(&events);
    }
    if config.retrieve_tool
        && let (Some(receipt), Some(events)) = (&mut accounting.receipt, &accounting.attempts)
    {
        let events = events.lock().unwrap_or_else(|e| e.into_inner());
        if events
            .iter()
            .any(|event| event.status.as_deref() == Some("retrieval"))
        {
            // The initial prompt and final completion are not retrieval overhead.
            let cost = events.windows(2).try_fold(0usize, |total, pair| {
                if pair.iter().any(|e| {
                    e.completion != CompletionState::Completed || e.upstream_status != Some(200)
                }) {
                    return None;
                }
                let output = pair[0].provider_usage?.completion_tokens?;
                let next = pair[1].provider_usage?;
                // Providers disagree on whether cached tokens are included in prompt usage.
                if next.cache_read_tokens.unwrap_or(0) > 0
                    || next.cache_write_tokens.unwrap_or(0) > 0
                {
                    return None;
                }
                total.checked_add(output)?.checked_add(next.prompt_tokens?)
            });
            receipt.record_retrieval_cost(cost);
        }
    }
    if let Some((log, pending)) = config.attempt_log.as_ref().zip(accounting.attempts) {
        let events = std::mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()));
        let id = accounting
            .trace_key
            .as_deref()
            .expect("attempt logging has a trace key");
        for event in &events {
            log.record(id, event);
        }
    }
    if accounting.dispatched
        && let Some((debug, snapshot)) = config.wire_debug.as_ref().zip(accounting.snapshot)
    {
        debug.publish(&snapshot);
    }
    if let Some((store, receipt)) = config.receipts.as_ref().zip(accounting.receipt) {
        store.record(&receipt);
    }
    status
}

fn provider_route(path: &str) -> &'static str {
    [
        "/v1/chat/completions",
        ANTHROPIC_MESSAGES_ROUTE,
        "/v1/responses",
        "/v1/models",
        "/v1/embeddings",
    ]
    .into_iter()
    .find(|route| *route == path)
    .unwrap_or("passthrough")
}

fn log_access(method: &str, route: &str, status: u16, elapsed: Duration) {
    eprintln!("{method} {route} -> {status} ({}ms)", elapsed.as_millis());
}

/// Rejects requests with conflicting framing (multiple differing `Content-Length` values, or
/// both `Content-Length` and `Transfer-Encoding` present) before any upstream request is sent —
/// the standard CL.TE/TE.CL request-smuggling defense.
fn check_framing(headers: &[Header]) -> Result<(), String> {
    let content_lengths: Vec<&str> = headers
        .iter()
        .filter(|h| {
            h.field
                .as_str()
                .as_str()
                .eq_ignore_ascii_case("content-length")
        })
        .map(|h| h.value.as_str())
        .collect();
    let has_transfer_encoding = headers.iter().any(|h| {
        h.field
            .as_str()
            .as_str()
            .eq_ignore_ascii_case("transfer-encoding")
    });

    if content_lengths.iter().any(|v| *v != content_lengths[0]) {
        return Err("conflicting Content-Length headers".to_string());
    }
    if has_transfer_encoding && !content_lengths.is_empty() {
        return Err("conflicting Content-Length and Transfer-Encoding headers".to_string());
    }
    Ok(())
}

pub(crate) fn body_refusal(status: u16) -> Response<BodyReader> {
    if status == 413 {
        let (_, mut response) = error_response(status, "request body exceeds max_body_bytes");
        response.add_header(Header::from_bytes("X-TokenFold-Skip-Reason", "oversized").unwrap());
        response
    } else {
        error_response(status, "could not read request body").1
    }
}

fn header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn unsigned_body(headers: &[Header]) -> bool {
    headers
        .iter()
        .filter(|h| h.field.equiv("Authorization"))
        .all(|h| {
            h.value
                .as_str()
                .split_ascii_whitespace()
                .next()
                .is_some_and(|scheme| {
                    scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic")
                })
        })
        && ![
            "signature",
            "signature-input",
            "content-md5",
            "digest",
            "content-digest",
            "x-amz-content-sha256",
        ]
        .iter()
        .any(|key| header_value(headers, key).is_some())
}

fn single_policy_header<'a>(headers: &'a [Header], name: &str) -> Result<Option<&'a str>, String> {
    let mut values = headers
        .iter()
        .filter(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name));
    let value = values.next().map(|header| header.value.as_str());
    if values.next().is_some() {
        return Err(format!("duplicate {name} header"));
    }
    Ok(value)
}

fn launcher_auth(allow_key: bool, headers: &[Header]) -> bool {
    let Some(scope) = lineage_credential_scope(headers) else {
        return false;
    };
    if header_value(headers, "Cookie").is_some() {
        return false;
    }
    let token =
        |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic() && b != b',');
    match (scope[0], scope[1]) {
        (Some(bearer), None) => bearer
            .split_once(' ')
            .is_some_and(|(scheme, key)| scheme.eq_ignore_ascii_case("Bearer") && token(key)),
        (None, Some(key)) => allow_key && token(key),
        _ => false,
    }
}

fn claude_cloud_path(backend: &str, vertex_prefix: Option<&str>, target: &PathAndQuery) -> bool {
    if target.query().is_some() && !(backend == "foundry" && target.query() == Some("beta=true")) {
        return false;
    }
    let path = target.path();
    match backend {
        "foundry" => matches!(
            path,
            "/anthropic/v1/messages" | "/anthropic/v1/messages/count_tokens"
        ),
        "vertex" => {
            let Some(suffix) = vertex_prefix.and_then(|prefix| path.strip_prefix(prefix)) else {
                return false;
            };
            if suffix == "count-tokens:rawPredict" {
                return true;
            }
            let Some((model, operation)) = suffix.split_once(':') else {
                return false;
            };
            matches!(operation, "rawPredict" | "streamRawPredict")
                && model.strip_prefix("claude-").is_some_and(|name| {
                    !name.is_empty()
                        && name.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'@')
                        })
                })
        }
        _ => false,
    }
}

fn plain_launcher_json(headers: &[Header]) -> bool {
    let Ok(Some(content_type)) = single_policy_header(headers, "Content-Type") else {
        return false;
    };
    content_type
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        && !headers.iter().any(|header| {
            header.field.equiv("Content-Encoding")
                || header
                    .field
                    .as_str()
                    .as_str()
                    .to_ascii_lowercase()
                    .starts_with("x-tokenfold-")
        })
}

// Passthrough may refuse but must not silently redact or transform the submitted bytes.
fn copilot_chat(body: &[u8]) -> bool {
    let Ok(document) = tokenfold_core::safety::parse_unambiguous_json(body) else {
        return false;
    };
    document["model"]
        .as_str()
        .is_some_and(|model| !model.trim().is_empty())
        && document["messages"]
            .as_array()
            .is_some_and(|messages| !messages.is_empty())
        && !contains_secret(body)
        && !(body.contains(&b'\\') && thinking::decoded_secret(&document))
}

fn client_bypass(headers: &[Header]) -> Result<bool, String> {
    match single_policy_header(headers, "X-TokenFold-Mode")? {
        Some(mode) if mode.eq_ignore_ascii_case("passthrough") => Ok(true),
        Some(_) => Err("invalid X-TokenFold-Mode header".into()),
        None => Ok(header_value(headers, "X-TokenFold-Bypass")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))),
    }
}

fn effective_request_policy(
    config: &ProxyConfig,
    headers: &[Header],
    explicit_preset: Option<Preset>,
    explicit_target: Option<usize>,
) -> Result<(Preset, Option<usize>), String> {
    use tokenfold_core::config::proxy::{request_preset, request_target};
    let preset = if let Some(preset) = explicit_preset {
        preset
    } else {
        match single_policy_header(headers, "X-TokenFold-Preset")? {
            Some(value) => request_preset(value)?,
            None => config.preset,
        }
    };
    let target = if explicit_target.is_some() {
        explicit_target
    } else {
        match single_policy_header(headers, "X-TokenFold-Target-Tokens")? {
            Some(value) => Some(request_target(value)?),
            None => config.target_tokens,
        }
    };
    Ok((preset, target))
}

fn has_content_coding(value: &str) -> bool {
    value
        .split(',')
        .any(|coding| !coding.trim().eq_ignore_ascii_case("identity"))
}

// ---- /v1/compress ----

fn handle_usage(config: &ProxyConfig, body: &[u8]) -> (u16, Response<BodyReader>) {
    let Some(store) = config.analytics.store() else {
        return error_response(403, "usage relay requires local analytics");
    };
    let Some((id, usage)) = crate::usage::parse(body) else {
        return error_response(400, "invalid turn or provider usage");
    };
    // Consume before writing: concurrent submissions and ambiguous write failures cannot double-count.
    let Some(mut record) = config.turns.take(&id) else {
        return error_response(404, "unknown or expired turn");
    };
    record.provider_usage = Some(usage);
    if store.append(&record).is_err() {
        return error_response(500, "could not record usage");
    }
    json_response(200, &json!({"recorded": true}))
}

fn handle_compress(
    config: &ProxyConfig,
    headers: &[Header],
    body: &[u8],
    accounting: &mut ResponseAccounting<'_>,
    loopback: bool,
) -> (u16, Response<BodyReader>) {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return error_response(400, &format!("invalid JSON body: {e}")),
    };
    let value = if value.get("shape").is_some() {
        drop(value);
        match tokenfold_core::safety::parse_unambiguous_json(body) {
            Ok(value) => value,
            Err(_) => {
                return error_response(422, "provider `shape` requires unambiguous request JSON");
            }
        }
    } else {
        value
    };
    match run_compress(config, headers, &value) {
        Ok((mut response_value, report)) => {
            if let Some(id) = accounting
                .trace_key
                .as_deref()
                .filter(|_| config.receipts.is_some())
            {
                accounting.receipt =
                    Receipt::from_report(opaque_id(id), true, &report).map(|receipt| {
                        match (
                            value["content"].as_str(),
                            response_value["content"].as_str(),
                        ) {
                            (Some(before), Some(after)) => {
                                receipt.with_diff(before.as_bytes(), after.as_bytes())
                            }
                            _ if report.retrieval.is_some() && value["messages"].is_array() => {
                                let before =
                                    serde_json::to_vec(&value["messages"]).expect("JSON value");
                                let after = serde_json::to_vec(&response_value["messages"])
                                    .expect("JSON value");
                                receipt.with_diff(&before, &after)
                            }
                            _ => receipt,
                        }
                    });
            }
            if loopback && config.analytics.enabled {
                let mut record = stats::record_from_report(
                    &report,
                    generate_request_id(),
                    stats::format_unix_timestamp(stats::now_unix()),
                    accounting
                        .project_hash
                        .clone()
                        .or_else(|| config.attribution_project.clone()),
                );
                record.surface = "proxy".into();
                record.route = Some("/v1/compress".into());
                record.estimator_is_exact = Some(report.estimator.is_exact);
                record.client = config.ledger_client.map(str::to_owned);
                record.session_id = header_value(headers, "x-tokenfold-session-id").map(opaque_id);
                record.agent_label.clone_from(&config.attribution_agent);
                record.tag.clone_from(&config.attribution_tag);
                if let Some(id) = config.turns.register(record) {
                    response_value["turn_id"] = Value::String(id);
                }
            }
            let (status, mut resp) = json_response(200, &response_value);
            resp.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
            let request_id = request_id_for(header_value(headers, "x-tokenfold-request-id"));
            for header in report_headers(&report, &request_id) {
                resp.add_header(header);
            }
            if let Some(digest) = &report.feature_digest {
                resp.add_header(feature_digest_header(digest));
            }
            if let Some(bypass) = report.bypass
                && let Ok(header) = Header::from_bytes("X-TokenFold-Skip-Reason", bypass.reason)
            {
                resp.add_header(header);
            }
            (status, resp)
        }
        Err((status, message)) => error_response(status, &message),
    }
}

fn run_compress(
    config: &ProxyConfig,
    headers: &[Header],
    value: &Value,
) -> Result<(Value, CompressionReport), (u16, String)> {
    let invalid_request = |message| (422, message);
    let started = Instant::now();
    let bypassed = client_bypass(headers).map_err(|message| (400, message))?;
    let session = local_session_id(headers, value)?;
    let shape = parse_local_shape(value).map_err(invalid_request)?;
    let (input, from_messages) = build_input(value, shape).map_err(invalid_request)?;
    if shape == Some(AdapterFormat::AnthropicMessages) {
        if from_messages && thinking::has_protected_blocks(&input.bytes) {
            return Err((
                422,
                "signed Anthropic thinking requires the full JSON string in `content`".into(),
            ));
        }
        if thinking::local_redaction_conflict(&input.bytes) {
            return Err((thinking::CONFLICT.0, thinking::CONFLICT.1.into()));
        }
    }
    let policy = build_policy(config, headers, value).map_err(invalid_request)?;
    let openai_responses = match shape {
        Some(AdapterFormat::OpenAiChat) => Some(false),
        Some(AdapterFormat::OpenAiResponses) => Some(true),
        _ => None,
    };
    let attempt = recover_compression(config, || {
        if bypassed {
            tokenfold_core::pipeline::compress_client_bypass_with_openai_route(
                input,
                &policy,
                "proxy_compress",
                openai_responses,
            )
        } else if shape.is_none()
            && !from_messages
            && tokenfold_core::router::json_is_invalid(input.format, &input.bytes)
        {
            tokenfold_core::pipeline::compress_invalid_json(input, &policy, "proxy_compress")
        } else {
            tokenfold_adapters::observation::compress_local_in_session_with_shape(
                input,
                &policy,
                "/v1/compress",
                session.map(|id| (&config.sessions, id)),
                shape.map(|shape| (shape, started)),
            )
        }
    });
    let mut output = match attempt {
        Some(result) => result.map_err(|error| match error {
            TokenFoldError::ConfigError(_) => (500, "compression configuration unavailable".into()),
            error => invalid_request(error.to_string()),
        })?,
        None => {
            let (baseline, _) = build_input(value, shape).map_err(invalid_request)?;
            let fallback = recover_private(|| {
                tokenfold_core::pipeline::compress_panic_fallback_with_openai_route(
                    baseline,
                    &policy,
                    "proxy_compress",
                    openai_responses,
                )
            })
            .and_then(Result::ok)
            .ok_or_else(|| {
                eprintln!("warning: local compression safety fallback failed");
                (500, "compression safety fallback failed".into())
            })?;
            eprintln!("warning: local compression panicked; keeping the redacted baseline");
            fallback
        }
    };
    if bypassed {
        let fingerprint =
            serde_json::to_vec(&("proxy-local-client-bypass:1", &output.report.feature_digest))
                .expect("the feature digest is JSON-compatible");
        output.report.feature_digest = Some(hex_sha256(&fingerprint));
    }
    let report = output.report.clone();
    if from_messages {
        let parsed: Value =
            serde_json::from_slice(&output.bytes).map_err(|e| invalid_request(e.to_string()))?;
        let messages = parsed.get("messages").cloned().unwrap_or_else(|| json!([]));
        Ok((
            json!({"messages": messages, "report": output.report}),
            report,
        ))
    } else {
        let content = String::from_utf8_lossy(&output.bytes).into_owned();
        Ok((json!({"content": content, "report": output.report}), report))
    }
}

fn local_session_id<'a>(
    headers: &'a [Header],
    body: &'a Value,
) -> Result<Option<&'a str>, (u16, String)> {
    let header = single_policy_header(headers, "X-TokenFold-Session-Id")
        .map_err(|message| (400, message))?
        .map(str::trim);
    let field = body
        .get("session_id")
        .map(|value| {
            value
                .as_str()
                .map(str::trim)
                .ok_or_else(|| (422, "session_id must be a string".into()))
        })
        .transpose()?;
    if let (Some(header), Some(field)) = (header, field)
        && header != field
    {
        return Err((
            400,
            "session_id conflicts with X-TokenFold-Session-Id".into(),
        ));
    }
    let id = field.or(header);
    if id.is_some_and(|id| id.is_empty() || id.len() > 4096 || id.chars().any(char::is_control)) {
        return Err((422, "invalid session_id".into()));
    }
    Ok(id)
}

fn parse_local_shape(value: &Value) -> Result<Option<AdapterFormat>, String> {
    let Some(shape) = value.get("shape") else {
        return Ok(None);
    };
    if value.get("format").is_some() {
        return Err("specify `shape` or `format`, not both".into());
    }
    match shape.as_str() {
        Some("openai_chat") => Ok(Some(AdapterFormat::OpenAiChat)),
        Some("openai_responses") => Ok(Some(AdapterFormat::OpenAiResponses)),
        Some("anthropic_messages") => Ok(Some(AdapterFormat::AnthropicMessages)),
        _ => Err("unsupported provider `shape`".into()),
    }
}

/// As with the MCP tool, exactly one of `content` or `messages` is required.
fn build_input(
    value: &Value,
    shape: Option<AdapterFormat>,
) -> Result<(CompressionInput, bool), String> {
    let content_present = value.get("content").is_some_and(|v| !v.is_null());
    let messages_present = value.get("messages").is_some_and(|v| !v.is_null());
    let format = match shape {
        Some(AdapterFormat::OpenAiResponses) => InputFormat::OpenAiJson,
        Some(format) => legacy_input_format(Some(format)).ok_or("unsupported provider `shape`")?,
        None => parse_format(value.get("format").and_then(Value::as_str))?,
    };

    match (content_present, messages_present) {
        (true, true) => {
            Err("exactly one of `content` or `messages` is required, not both".to_string())
        }
        (false, false) => Err("exactly one of `content` or `messages` is required".to_string()),
        (true, false) => {
            let text = value["content"]
                .as_str()
                .ok_or("`content` must be a string")?;
            if let Some(shape) = shape {
                let wire = tokenfold_core::safety::parse_unambiguous_json(text.as_bytes())
                    .map_err(|_| "`content` must be unambiguous provider JSON")?;
                let valid = if shape == AdapterFormat::OpenAiResponses {
                    wire["input"].is_array() || wire["input"].is_string()
                } else {
                    wire["messages"].is_array()
                };
                if !valid {
                    return Err("`content` does not match the requested provider `shape`".into());
                }
            }
            let bytes = text.as_bytes().to_vec();
            Ok((CompressionInput { format, bytes }, false))
        }
        (false, true) => {
            if shape == Some(AdapterFormat::OpenAiResponses) {
                return Err("shape `openai_responses` requires `content`".into());
            }
            // Generic folds may replace the messages array with a folded document.
            if format == InputFormat::Json {
                return Err("format `json` requires `content`, not `messages`".into());
            }
            let messages = value["messages"]
                .as_array()
                .ok_or("`messages` must be an array")?;
            let bytes =
                serde_json::to_vec(&json!({"messages": messages})).map_err(|e| e.to_string())?;
            // An empty messages envelope is not a generic JSON compression request.
            let format = if format == InputFormat::Auto && messages.is_empty() {
                InputFormat::PlainText
            } else {
                format
            };
            Ok((CompressionInput { format, bytes }, true))
        }
    }
}

fn parse_format(raw: Option<&str>) -> Result<InputFormat, String> {
    match raw {
        None | Some("auto") => Ok(InputFormat::Auto),
        Some("json") => Ok(InputFormat::Json),
        Some("openai_json") | Some("openai") => Ok(InputFormat::OpenAiJson),
        Some("anthropic_json") | Some("anthropic") => Ok(InputFormat::AnthropicJson),
        Some("plain_text") | Some("text") => Ok(InputFormat::PlainText),
        Some("command_output") | Some("command") => Ok(InputFormat::CommandOutput),
        Some("git_diff") | Some("diff") => Ok(InputFormat::GitDiff),
        Some(other) => Err(format!("unknown format: {other}")),
    }
}

fn build_policy(
    config: &ProxyConfig,
    headers: &[Header],
    value: &Value,
) -> Result<CompressionPolicy, String> {
    let preset = value
        .get("preset")
        .and_then(Value::as_str)
        .map(|value| {
            tokenfold_core::config::proxy::request_preset(value)
                .map_err(|_| format!("unknown preset: {value}"))
        })
        .transpose()?;
    let target = value
        .get("target_tokens")
        .and_then(Value::as_u64)
        .map(|t| t as usize);
    let (preset, target) = effective_request_policy(config, headers, preset, target)?;
    let fidelity = value
        .get("fidelity")
        .map(|value| {
            serde_json::from_value::<Fidelity>(value.clone()).map_err(|_| "invalid fidelity")
        })
        .transpose()?
        .unwrap_or_default();
    if fidelity == Fidelity::Lossy
        || value
            .get("allow_unrecoverable")
            .is_some_and(|value| value.as_bool() != Some(false))
    {
        return Err("proxy clients cannot authorize unrecoverable compression".into());
    }
    let keep_ratio = value
        .get("keep_ratio")
        .map(|value| value.as_f64().ok_or("keep_ratio must be a number"))
        .transpose()?;
    let preserve_paths = value
        .get("preserve_paths")
        .map(|value| {
            serde_json::from_value::<Vec<String>>(value.clone())
                .map_err(|_| "preserve_paths must be an array of strings")
        })
        .transpose()?
        .unwrap_or_default();
    if fidelity == Fidelity::Lossless && (keep_ratio.is_some() || !preserve_paths.is_empty()) {
        return Err("keep_ratio and preserve_paths require reversible fidelity".into());
    }
    let keep_ratio = keep_ratio.or(config.default_keep_ratio).or_else(|| {
        (fidelity == Fidelity::Reversible
            && target.is_none()
            && !config.tool_policy.pruning.is_empty())
        .then_some(1.0)
    });
    let mut roles = config.role_policy;
    if let Some(value) = value.get("frozen_prefix_messages") {
        let requested = value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or("frozen_prefix_messages must be a nonnegative integer")?;
        roles.frozen_prefix_messages = roles.frozen_prefix_messages.max(requested);
    }
    let mut builder = compression_builder(config, preset, target)
        .fidelity(fidelity)
        .role_policy(roles);
    if let Some(value) = value.get("protect_recent_turns") {
        let requested = value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or("protect_recent_turns must be a nonnegative integer")?;
        builder =
            builder.protect_recent_turns(config.tool_policy.protect_recent_turns.max(requested));
    }
    if let Some(value) = value.get("preserve_patterns") {
        let patterns = serde_json::from_value::<Vec<String>>(value.clone())
            .map_err(|_| "preserve_patterns must be an array of strings")?;
        builder = builder
            .preserve_patterns(&patterns)
            .map_err(|error| error.to_string())?;
    }
    if let Some(value) = value.get("representation") {
        let representation = serde_json::from_value::<Representation>(value.clone())
            .map_err(|_| "representation must be json or folded")?;
        builder = builder.representation(representation);
    }
    builder = apply_retrieval_overrides(builder, config, headers);
    if fidelity == Fidelity::Reversible
        && (keep_ratio.is_some() || target.is_some() || !preserve_paths.is_empty())
    {
        if !original_storage_requested(headers) {
            return Err("reversible pruning requires X-TokenFold-Store-Originals: true".into());
        }
        let authorized = authorized_namespaces_from_env();
        if !authorized.is_empty() && !authorized.contains(&retrieval_namespace_header(headers)) {
            return Err("pruning namespace is unauthorized".into());
        }
        builder = builder.pruning(PruningPolicy {
            keep_ratio,
            preserve_paths,
            retrieval_store: None,
            retrieval_namespace: None,
        });
    }
    builder.build().map_err(|e| e.to_string())
}

fn compression_builder(
    config: &ProxyConfig,
    preset: Preset,
    target: Option<usize>,
) -> CompressionPolicyBuilder {
    let mut builder = CompressionPolicy::builder()
        .preset(preset)
        .fidelity(Fidelity::Lossless)
        .representation(config.representation)
        .thresholds(config.thresholds)
        .reserve_output_tokens(config.reserve_output_tokens)
        .role_policy(config.role_policy)
        .excluded_tools(config.tool_policy.excluded_tools.clone())
        .protection_rules(config.tool_policy.protection_rules.clone())
        .protect_reads(config.tool_policy.protect_reads.unwrap_or(true))
        .read_lifecycle(config.tool_policy.read_lifecycle.unwrap_or(false))
        .protect_recent_turns(config.tool_policy.protect_recent_turns)
        .tool_pruning(config.tool_policy.pruning.clone());
    if let Some(target) = target {
        builder = builder.target_tokens(target);
    }
    if let Some(deadline_ms) = config.deadline_ms {
        builder = builder.deadline_ms(deadline_ms);
    }
    for id in &config.disabled_compressors {
        builder = builder.disable(id.clone());
    }
    builder
}

fn original_storage_requested(headers: &[Header]) -> bool {
    header_value(headers, "x-tokenfold-store-originals")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

fn forwarding_compression_builder(
    config: &ProxyConfig,
    preset: Preset,
    target: Option<usize>,
    adapter: Option<AdapterFormat>,
) -> CompressionPolicyBuilder {
    let builder = compression_builder(config, preset, target);
    if config.representation == Representation::Json
        && config.disabled_compressors.is_empty()
        && !config.stabilize
        && matches!(
            adapter,
            Some(AdapterFormat::OpenAiResponses | AdapterFormat::AnthropicMessages)
        )
    {
        return builder.proxy_tool_folds();
    }
    if config.experimental_line_runs
        && matches!(
            adapter,
            Some(AdapterFormat::OpenAiResponses | AdapterFormat::AnthropicMessages)
        )
    {
        let mut builder = builder.enable("line_runs").experimental(true);
        // The explicit compressor allowlist disables every omitted transform.
        if !config
            .disabled_compressors
            .iter()
            .any(|id| matches!(id.as_str(), "path_fold" | "native_folds"))
        {
            builder = builder.enable("path_fold");
        }
        if !config
            .disabled_compressors
            .iter()
            .any(|id| id == "terminal_cleanup")
        {
            builder = builder.enable("terminal_cleanup");
        }
        return builder;
    }
    if config.mixed_tool_results
        && matches!(
            adapter,
            Some(AdapterFormat::OpenAiResponses | AdapterFormat::AnthropicMessages)
        )
    {
        let mut builder = builder.enable("mixed_sections");
        for id in [
            "terminal_cleanup",
            tokenfold_core::transforms::json_fold::FIXED_ID,
        ] {
            if !config.disabled_compressors.iter().any(|value| value == id) {
                builder = builder.enable(id);
            }
        }
        builder
    } else if adapter == Some(AdapterFormat::GeminiGenerateContent) {
        builder.role_policy(tokenfold_core::budget::RolePolicy {
            frozen_prefix_messages: config.role_policy.frozen_prefix_messages,
            ..Default::default()
        })
    } else {
        builder
    }
}

fn legacy_input_format(adapter: Option<AdapterFormat>) -> Option<InputFormat> {
    match adapter {
        Some(AdapterFormat::OpenAiChat) => Some(InputFormat::OpenAiJson),
        Some(AdapterFormat::AnthropicMessages) => Some(InputFormat::AnthropicJson),
        _ => None,
    }
}

fn observation_format(
    config: &ProxyConfig,
    adapter: Option<AdapterFormat>,
) -> Option<AdapterFormat> {
    if config.observations.enabled
        && !(config.envelope_minify && legacy_input_format(adapter).is_some())
    {
        adapter
    } else {
        None
    }
}

fn host_feature_digest(config: &ProxyConfig) -> String {
    forwarding_feature_digest(
        config,
        config.preset,
        config.target_tokens,
        Some(AdapterFormat::OpenAiChat),
        false,
        false,
        None,
    )
}

fn forwarding_feature_digest(
    config: &ProxyConfig,
    preset: Preset,
    target: Option<usize>,
    adapter: Option<AdapterFormat>,
    bypassed: bool,
    storage_requested: bool,
    effective_observation: Option<(&str, usize)>,
) -> String {
    let reversible = adapter != Some(AdapterFormat::GeminiGenerateContent)
        && config.reversible_forwarding
        && storage_requested
        && !config.observe;
    let effective_observation = effective_observation.filter(|_| !reversible);
    let (mode, observation) = if !config.compress {
        ("disabled", None)
    } else if bypassed {
        ("client_bypass", None)
    } else if let Some(format) = observation_format(config, adapter) {
        // Distinct adapters have distinct wire proofs and revisions.
        let revision = observation_policy_revision(format);
        let revision = match format {
            AdapterFormat::AnthropicMessages => format!("anthropic:{revision}"),
            AdapterFormat::OpenAiResponses => format!("responses:{revision}"),
            AdapterFormat::GeminiGenerateContent => format!("gemini:{revision}"),
            _ => revision.to_owned(),
        };
        (
            match (config.stable_cache, reversible) {
                (true, true) => "reversible_observation",
                (false, true) => "reversible_token_observation",
                (true, false) => "observation",
                (false, false)
                    if config.compact_tools && format != AdapterFormat::GeminiGenerateContent =>
                {
                    "token_observation+tool_schema_compaction@1.0.0"
                }
                (false, false) => "token_observation",
            },
            Some((
                revision,
                effective_observation
                    .map_or(config.observations.min_content_tokens, |(_, threshold)| {
                        threshold
                    }),
            )),
        )
    } else if legacy_input_format(adapter).is_some() {
        ("compression", None)
    } else {
        ("redaction_only", None)
    };
    let reversible_mode = matches!(
        mode,
        "reversible_observation" | "reversible_token_observation"
    );
    let mut builder = forwarding_compression_builder(config, preset, target, adapter)
        .store_originals(
            (mode == "compression" && storage_requested && !config.observe) || reversible_mode,
        );
    if reversible_mode {
        builder = builder
            .fidelity(Fidelity::Reversible)
            .pruning(reversible_pruning(config));
    }
    let policy = builder
        .build()
        .expect("the proxy validates its host compressor controls at startup");
    let digest = effective_observation
        .map(|(digest, _)| digest.to_owned())
        .unwrap_or_else(|| tokenfold_core::features::snapshot(&policy).feature_digest);
    // This describes the route's admitted policy, not runtime switches based on body or outcome.
    let snapshot = serde_json::to_vec(&(
        if config.observe {
            "proxy-feature-policy:2:observe"
        } else {
            "proxy-feature-policy:2"
        },
        digest,
        mode,
        observation,
        config.max_compress_bytes,
    ))
    .expect("the proxy feature snapshot is JSON-compatible");
    hex_sha256(&snapshot)
}

/// Wires the `X-TokenFold-Store-Originals` (enable storage) and `X-TokenFold-Retrieve-Store`
/// (namespace/scope) request headers into a policy builder, so a per-request opt-in to the
/// retrieval store works on both `/v1/compress` (via `build_policy`) and provider passthrough
/// (`handle_passthrough`).
fn apply_retrieval_overrides(
    mut builder: CompressionPolicyBuilder,
    config: &ProxyConfig,
    headers: &[Header],
) -> CompressionPolicyBuilder {
    builder = builder
        .store_originals(original_storage_requested(headers))
        .retrieval_store_handle(Arc::clone(&config.retrieval_store))
        .retrieval_ttl_seconds(config.retrieval_retention.ttl_seconds)
        .retrieval_max_store_bytes(config.retrieval_retention.max_store_bytes);
    if let Some(namespace) = header_value(headers, "x-tokenfold-retrieve-store") {
        builder = builder.retrieval_namespace(namespace);
    }
    builder
}

fn reversible_pruning(config: &ProxyConfig) -> PruningPolicy {
    PruningPolicy {
        keep_ratio: config.default_keep_ratio.or(Some(0.5)),
        preserve_paths: Vec::new(),
        retrieval_store: None,
        retrieval_namespace: None,
    }
}

// One inference at most per eligible forwarding request, including planner retries.
struct RequestRanker {
    runtime: Arc<tokenfold_adapters::hybrid_runtime::HybridRuntime>,
    attempted: AtomicBool,
    started: Instant,
    limit: Duration,
}

impl tokenfold_core::budget::ProseScorer for RequestRanker {
    fn scores(&self, query: &str, groups: &[String]) -> Option<Vec<f64>> {
        let remaining = self.limit.checked_sub(self.started.elapsed())?;
        if remaining < Duration::from_millis(10) || self.attempted.swap(true, Ordering::Relaxed) {
            return None;
        }
        self.runtime.scores(query, groups, remaining)
    }
}

struct ReversibleForward {
    bytes: Vec<u8>,
    report: CompressionReport,
    grants: Vec<String>,
    injected: bool,
}

fn prepare_reversible_forwarding(
    config: &ProxyConfig,
    format: AdapterFormat,
    body: &[u8],
    policy: &CompressionPolicy,
    session_id: Option<&str>,
    started: Instant,
    count_only: bool,
) -> Result<Option<ReversibleForward>, &'static str> {
    use tokenfold_core::pipeline::{format_label, mode_label, task_scope_label};

    let ranked;
    let policy = if let Some(runtime) = &config.select_runtime
        && !count_only
        && session_id.is_none()
    {
        let limit = policy
            .deadline_ms
            .unwrap_or(3_000)
            .min(3_000)
            .saturating_sub(10);
        ranked = policy.clone().with_prose_scorer(Arc::new(RequestRanker {
            runtime: Arc::clone(runtime),
            attempted: AtomicBool::new(false),
            started,
            limit: Duration::from_millis(limit),
        }));
        &ranked
    } else {
        policy
    };
    let (prepared, injected) = plan_reversible_forwarding_with_provenance(
        format,
        body,
        policy,
        &config.observations,
        session_id.map(|id| (&config.sessions, Some(id))),
        started,
    )
    .map_err(|_| "observation_unavailable")?;
    let (Some((bytes, after)), Some(before)) = (prepared.candidate, prepared.original_tokens)
    else {
        return if prepared.reason == Some("deadline") {
            Err("deadline")
        } else {
            Ok(None)
        };
    };
    if prepared.originals.is_empty() {
        return Ok(None);
    }

    let mut report = CompressionReport::new(
        before,
        after,
        prepared.estimator,
        Status::Compressed,
        mode_label(policy.preset).into(),
        format_label(prepared.format).into(),
        task_scope_label(policy.task_scope).into(),
        Vec::new(),
        Vec::new(),
    );
    report.schema_version = FIDELITY_SCHEMA_VERSION.into();
    report.fidelity = Some(Fidelity::Reversible);
    report.units = prepared.units;
    report.passthrough = prepared.passthrough;
    report.quality = prepared.quality;
    let expired = || {
        policy
            .deadline_ms
            .is_some_and(|ms| started.elapsed() >= Duration::from_millis(ms))
    };
    if count_only {
        let live = config.retrieval_store.confirms_published_batch_until(
            &policy.retrieval_namespace,
            prepared
                .originals
                .iter()
                .map(|item| (item.hash.as_str(), item.bytes.as_slice())),
            policy.retrieval_max_store_bytes(),
            expired,
        );
        // No publication receipt or renewal for a read-only count.
        return match live {
            Some(true) => Ok(Some(ReversibleForward {
                bytes,
                report,
                grants: Vec::new(),
                injected: false,
            })),
            _ if expired() => Err("deadline"),
            _ => Err("count_originals_unavailable"),
        };
    }
    let ttl = policy.retrieval_ttl_seconds.unwrap_or(DEFAULT_TTL_SECONDS);
    let entries: Vec<_> = prepared
        .originals
        .iter()
        .map(|item| {
            (
                item.bytes.as_slice(),
                policy.retrieval_namespace.as_str(),
                Some(ttl),
            )
        })
        .collect();
    report.retrieval = Some(RetrievalReport {
        store_namespace: policy.retrieval_namespace.clone(),
        hash_algorithm: "sha256".into(),
        marker_count: entries.len(),
        ttl_seconds: Some(ttl),
        persisted_original_bytes: entries.iter().map(|(bytes, _, _)| bytes.len()).sum(),
        skipped_original_bytes: 0,
    });
    // Never release the marker-bearing candidate before the whole batch is admitted.
    match config
        .retrieval_store
        .store_batch_with_entry_strategies_until(
            &entries,
            policy.retrieval_max_store_bytes(),
            |index| Some(prepared.originals[index].producer.strategy()),
            expired,
        ) {
        Ok(Some(_)) => Ok(Some(ReversibleForward {
            bytes,
            report,
            injected,
            grants: if config.expansions.is_some()
                || (injected && config.retrieve_tool && config.spend_budget.is_none())
            {
                prepared
                    .originals
                    .into_iter()
                    .map(|item| item.hash)
                    .collect()
            } else {
                Vec::new()
            },
        })),
        Ok(None) => Err("deadline"),
        Err(_) => Err("store_unavailable"),
    }
}

/// Measures the requested model and checks the envelope expected by the selected route.
/// These fields never choose a provider or authorize optional work.
#[derive(Default)]
struct RequestMetadata {
    has_messages: bool,
    has_responses_input: bool,
    has_gemini_contents: bool,
    model: Option<String>,
    anchor: Option<(&'static str, String)>,
    // Retain the admitted document and whether lineage parsing proved it unambiguous.
    cache_document: Option<(Value, bool)>,
}

impl RequestMetadata {
    fn has_body_for(&self, adapter: Option<AdapterFormat>) -> bool {
        if adapter == Some(AdapterFormat::OpenAiResponses) {
            self.has_responses_input
        } else if adapter == Some(AdapterFormat::GeminiGenerateContent) {
            self.has_gemini_contents
        } else {
            self.has_messages
        }
    }
}

fn request_metadata(
    bytes: &[u8],
    expired: Option<&dyn Fn() -> bool>,
) -> Result<Option<RequestMetadata>, serde_json::Error> {
    inspect_request_metadata(bytes, expired, None, false)
}

fn inspect_request_metadata(
    bytes: &[u8],
    expired: Option<&dyn Fn() -> bool>,
    format: Option<AdapterFormat>,
    mut check_cache_layout: bool,
) -> Result<Option<RequestMetadata>, serde_json::Error> {
    let allow = expired.unwrap_or(&|| false);
    let mut anchor = None;
    let mut unambiguous = false;
    let ordinary = || match expired {
        Some(expired) => tokenfold_core::transforms::json::parse_json_checked(bytes, expired),
        None => serde_json::from_slice(bytes).map(Some),
    };
    let value: Option<Value> = if let Some(format) = format {
        match tokenfold_core::safety::parse_unambiguous_json_checked(bytes, allow) {
            Ok(value) => {
                unambiguous = true;
                anchor = value
                    .as_ref()
                    .and_then(|value| provider_lineage_anchor(format, value, allow))
                    .map(|(kind, value)| (kind, value.to_owned()));
                value
            }
            // Neither diagnostics nor identity proof can change forwarding admission.
            Err(_) => {
                check_cache_layout = false;
                ordinary()?
            }
        }
    } else {
        ordinary()?
    };
    let Some(value) = value else {
        return Ok(None);
    };
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Some(RequestMetadata {
        has_messages: value["messages"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        has_responses_input: value["input"].is_array() || value["input"].is_string(),
        has_gemini_contents: value["contents"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        model,
        anchor,
        cache_document: check_cache_layout.then_some((value, unambiguous)),
    }))
}

const LINEAGE_SCOPE_HEADERS: [&str; 10] = [
    "Authorization",
    "X-Api-Key",
    "Api-Key",
    "X-Goog-Api-Key",
    "OpenAI-Organization",
    "OpenAI-Project",
    "ChatGPT-Account-Id",
    "Anthropic-Version",
    "Anthropic-Beta",
    "Cookie",
];

fn lineage_credential_scope(
    headers: &[Header],
) -> Option<[Option<&str>; LINEAGE_SCOPE_HEADERS.len()]> {
    if !matches!(
        provider_auth_kind(headers),
        AuthKind::Bearer | AuthKind::ApiKey
    ) {
        return None;
    }
    let values = provider_scope_headers(headers)?;
    // A bare "Bearer", or an empty key, does not partition credentialed sessions.
    let credential = values[0]
        .and_then(|authorization| authorization.split_ascii_whitespace().nth(1))
        .or_else(|| values[1..4].iter().copied().flatten().next())?;
    (!credential.trim().is_empty()).then_some(values)
}

fn provider_scope_headers(
    headers: &[Header],
) -> Option<[Option<&str>; LINEAGE_SCOPE_HEADERS.len()]> {
    let mut values = [None; LINEAGE_SCOPE_HEADERS.len()];
    for (slot, name) in values.iter_mut().zip(LINEAGE_SCOPE_HEADERS) {
        *slot = single_policy_header(headers, name).ok()?;
    }
    Some(values)
}

fn context_limit_key(
    headers: &[Header],
    uri: &Uri,
    model: &str,
    loopback: bool,
    route_header_scope: Option<&str>,
) -> Option<String> {
    let scope = lineage_credential_scope(headers).or_else(|| {
        if loopback && provider_auth_kind(headers) == AuthKind::None {
            provider_scope_headers(headers)
        } else {
            None
        }
    })?;
    // Includes Anthropic-Beta byte-for-byte; an opted-in window never learns into the base scope.
    let scope = serde_json::to_vec(&("anthropic-context:1", uri.to_string(), model, scope)).ok()?;
    Some(scoped_provider_hash(scope, route_header_scope))
}

fn scoped_provider_hash(mut scope: Vec<u8>, route_header_scope: Option<&str>) -> String {
    if let Some(headers) = route_header_scope {
        scope.push(0);
        scope.extend_from_slice(headers.as_bytes());
    }
    hex_sha256(&scope)
}

fn quota_scope(
    headers: &[Header],
    uri: &Uri,
    body: &[u8],
    route_header_scope: Option<&str>,
) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct RequestModel<'a> {
        #[serde(borrow)]
        model: &'a serde_json::value::RawValue,
    }

    // Skip ambiguous or large input; raw borrowing avoids materializing the prompt. This is
    // advisory only and never changes forwarding or supplies billing/token accounting.
    if body.len() > 256 * 1024
        || body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{')
    {
        return None;
    }
    let credential = lineage_credential_scope(headers)?;
    let model = serde_json::from_slice::<RequestModel<'_>>(body)
        .ok()?
        .model
        .get();
    if model.len() > 6 * 128 + 2 {
        return None;
    }
    let model: String = serde_json::from_str(model).ok()?;
    if model.is_empty() || !metadata_is_safe(&model) {
        return None;
    }
    let scope =
        serde_json::to_vec(&("provider-quota:1", uri.to_string(), model, credential)).ok()?;
    Some(scoped_provider_hash(scope, route_header_scope))
}

// Outer None means ambiguous credentials or an undecodable query.
fn query_credential(uri: &Uri) -> Option<Option<String>> {
    let query = uri.query().unwrap_or_default();
    if query.contains(';') {
        return None;
    }
    let mut query_auth = None;
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = decode_query_component(name)?;
        if name.eq_ignore_ascii_case("key") || name.eq_ignore_ascii_case("access_token") {
            let value = decode_query_component(value)?;
            if query_auth.is_some() || value.trim().is_empty() {
                return None;
            }
            query_auth = Some(value);
        }
    }
    Some(query_auth)
}

fn rate_key(headers: &[Header], uri: &Uri) -> Option<String> {
    let query = query_credential(uri)?;
    let mut credential = query.as_deref().map(str::trim);
    for name in &LINEAGE_SCOPE_HEADERS[..4] {
        if let Some(value) = single_policy_header(headers, name).ok()? {
            if credential.is_some() {
                return None;
            }
            let value = value.trim();
            let secret = if *name == "Authorization" {
                value
                    .split_once([' ', '\t'])
                    .map_or(value, |(_, token)| token.trim())
            } else {
                value
            };
            if secret.is_empty() {
                return None;
            }
            credential = Some(secret);
        }
    }
    Some(credential.map_or_else(String::new, |value| hex_sha256(value.as_bytes())))
}

fn gemini_replay_scope(
    upstream: &crate::upstream::Upstream,
    uri: &Uri,
    headers: &[Header],
) -> Option<String> {
    let id = single_policy_header(headers, "X-TokenFold-Session-Id")
        .ok()??
        .trim();
    if id.is_empty() || id.len() > 4096 || id.chars().any(char::is_control) {
        return None;
    }
    let query_auth = query_credential(uri)?.is_some();
    let credentials = if query_auth {
        if provider_auth_kind(headers) != AuthKind::None {
            return None;
        }
        provider_scope_headers(headers)?
    } else {
        lineage_credential_scope(headers)?
    };
    let scope = serde_json::to_vec(&(
        "gemini-stable:1",
        upstream.fingerprint(),
        uri.to_string(),
        id,
        credentials,
    ))
    .ok()?;
    Some(format!(
        "\0gemini-replay:{}",
        scoped_provider_hash(scope, upstream.route_header_scope())
    ))
}

fn automatic_lineage(
    metadata: &RequestMetadata,
    uri: &Uri,
    count_only: bool,
    credentials: [Option<&str>; LINEAGE_SCOPE_HEADERS.len()],
    route_header_scope: Option<&str>,
) -> Option<String> {
    let model = metadata
        .model
        .as_deref()
        .filter(|model| !model.is_empty() && model.len() <= 192)?;
    let anchor = metadata.anchor.as_ref()?;
    let path = if count_only {
        uri.path().strip_suffix("/count_tokens")?
    } else {
        uri.path()
    };
    let scope = serde_json::to_vec(&(
        "provider-lineage:1",
        uri.scheme_str(),
        uri.authority()?.as_str(),
        path,
        uri.query(),
        model,
        anchor,
        credentials,
    ))
    .ok()?;
    // Internal domain separator cannot be supplied as an explicit session ID.
    Some(format!(
        "\0lineage:{}",
        scoped_provider_hash(scope, route_header_scope)
    ))
}

// ---- provider passthrough ----

fn provider_baseline(
    adapter: Option<AdapterFormat>,
    body: &[u8],
) -> Result<RedactionOutcome, (u16, &'static str)> {
    let safe = recover_private(|| tokenfold_core::pipeline::redact_safe_baseline(body))
        .and_then(Result::ok)
        .ok_or((500, "compression safety fallback failed"))?;
    if adapter == Some(AdapterFormat::AnthropicMessages)
        && safe.redacted_count > 0
        && !thinking::unchanged(body, &safe.bytes)
    {
        return Err(thinking::CONFLICT);
    }
    if adapter == Some(AdapterFormat::GeminiGenerateContent)
        && safe.redacted_count > 0
        && !matches!((gemini_protected_parts(body), gemini_protected_parts(&safe.bytes)),
            (Some(before), Some(after)) if before == after)
    {
        return Err(GEMINI_CONFLICT);
    }
    Ok(safe)
}

fn handle_passthrough<'a>(
    config: &'a ProxyConfig,
    method: Method,
    target: &PathAndQuery,
    headers: &[Header],
    mut body: Vec<u8>,
    allow_stream_projection: bool,
    accounting: &mut ResponseAccounting<'a>,
) -> (u16, Response<BodyReader>) {
    let path = target.path();
    let selection_enabled = config.routes.selection_enabled();
    let upstream = if selection_enabled {
        match single_policy_header(headers, "X-TokenFold-Upstream") {
            Ok(Some(selector)) => {
                let Some(upstream) = config.routes.selected_upstream(selector) else {
                    return error_response(400, "unrecognized X-TokenFold-Upstream selector");
                };
                upstream
            }
            Ok(None) => config.routes.upstream(path),
            Err(error) => return error_response(400, &error),
        }
    } else {
        config.routes.upstream(path)
    };
    let vertex_model = match config.routes.vertex_model(upstream, &method, target) {
        Ok(model) => model,
        Err(message) => return error_response(400, message),
    };
    let Some(uri) = upstream.request_uri(target) else {
        return error_response(400, "invalid HTTP request target");
    };
    if config.routes.codex_chatgpt() {
        if uri.path() != path || body.len() > config.max_compress_bytes {
            return error_response(400, "Codex request outside inspection boundary");
        }
        let Ok(doc) = tokenfold_core::safety::parse_unambiguous_json(&body) else {
            return error_response(400, "invalid Codex JSON");
        };
        if !doc["model"].as_str().is_some_and(|m| !m.trim().is_empty())
            || !(doc["input"].as_array().is_some_and(|a| !a.is_empty())
                || doc["input"].as_str().is_some_and(|s| !s.is_empty()))
            || (body.contains(&b'\\') && thinking::decoded_secret(&doc))
        {
            return error_response(400, "invalid or sensitive Codex request");
        }
    }
    let claude_vertex = config.claude_vertex_prefix.is_some();
    let vertex_count = claude_vertex && path.ends_with("/count-tokens:rawPredict");
    if config.identity.claude_cloud.is_some() {
        if uri.path() != path || body.len() > config.max_compress_bytes {
            return error_response(400, "Claude cloud request outside inspection boundary");
        }
        let Ok(document) = tokenfold_core::safety::parse_unambiguous_json(&body) else {
            return error_response(400, "invalid Claude cloud JSON");
        };
        if document["messages"].as_array().is_none_or(Vec::is_empty)
            || (vertex_count && contains_secret(&body))
            || (body.contains(&b'\\') && thinking::decoded_secret(&document))
        {
            return error_response(400, "invalid or sensitive Claude cloud request");
        }
    }
    if config.identity.copilot_passthrough
        && (uri.path() != path || body.len() > config.max_compress_bytes || !copilot_chat(&body))
    {
        return error_response(400, "Copilot chat could not be safely passed through");
    }
    let inbound_headers = headers;
    let effective_headers = upstream.effective_headers(headers);
    let headers = effective_headers.as_ref();
    let estimated_before = ByteHeuristicEstimator.count_bytes(&body);
    if config.rate_limit.enabled() {
        let Some(key) = rate_key(headers, &uri) else {
            return error_response(400, "invalid or ambiguous rate limit credential");
        };
        if let Err(seconds) = config.rate_limit.admit(key, estimated_before as u64) {
            let (status, mut response) = error_response(429, "local proxy rate limit exceeded");
            response.add_header(Header::from_bytes("Retry-After", seconds.to_string()).unwrap());
            return (status, response);
        }
    }
    let route_header_scope = upstream.route_header_scope();
    // Count uses the generation policy, not its upstream URI or its publication rights.
    let generation = count_generation_path(&method, path);
    let count_only = generation.is_some() || vertex_count;
    // Select the Messages adapter only after checking the owned Vertex route.
    // The actual outbound URI remains the caller's complete, validated target.
    let route = if claude_vertex {
        "/v1/messages"
    } else {
        generation.unwrap_or(path)
    };
    let (preset, target_tokens) = match effective_request_policy(config, headers, None, None) {
        Ok(defaults) => defaults,
        Err(message) => return error_response(400, &message),
    };
    let content_type = header_value(headers, "content-type")
        .unwrap_or("")
        .to_ascii_lowercase();
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    let single_json = media_type == "application/json"
        || media_type
            .split_once('/')
            .is_some_and(|(_, subtype)| subtype.ends_with("+json"));
    let encoded = headers.iter().any(|header| {
        header.field.equiv("Content-Encoding") && has_content_coding(header.value.as_str())
    });
    let bypassed = match client_bypass(headers) {
        Ok(bypassed) => bypassed,
        Err(message) => return error_response(400, &message),
    };
    let keep_turns = match trim::requested(config, headers) {
        Ok(keep) => keep,
        Err(message) => return error_response(400, message),
    };
    let mut trimmed_turns = None;
    let oversized = body.len() > config.max_compress_bytes;
    let cache_request = if let Some(cache) = &config.response_cache
        && method == Method::Post
        && single_json
        && !encoded
        && !bypassed
        && !count_only
        && !oversized
        && !config.observe
        && !config.reversible_forwarding
        && !config.identity.uncompressed_client_usage
        && !original_storage_requested(headers)
        && unsigned_body(headers)
        && lineage_credential_scope(headers).is_some()
        && (provider_adapter(&method, route).is_some()
            || path.ends_with(":generateContent") && gemini_generation(&method, path))
    {
        crate::response_cache::request(&target.to_string(), inbound_headers, &body)
            .map(|hash| (cache, hash))
    } else {
        None
    };
    // Choose the effective model before pricing, counting, session admission and retries.
    let routed_model = if let Some(routes) = &config.model_routes
        && method == Method::Post
        && !oversized
        && !encoded
        && !bypassed
        && single_json
        && target.query().is_none()
        && uri.path() == path
        && config.role_policy.frozen_prefix_messages == 0
        && header_value(headers, "X-TokenFold-Session-Id").is_none()
        && header_value(headers, "Idempotency-Key").is_none()
        && unsigned_body(headers)
    {
        routes.apply(
            path,
            &mut body,
            config.max_compress_bytes.min(config.max_body_bytes),
        )
    } else {
        None
    };
    let native_gemini = vertex_model.or_else(|| {
        (upstream.provider_label.as_deref() == Some("gemini") && uri.path() == path)
            .then(|| gemini_generation_model(&method, path))
            .flatten()
    });
    if let Some(budget) = &config.spend_budget
        && !count_only
        && !matches!(method, Method::Get | Method::Head)
    {
        let Some(permit) = (single_json && !encoded && method == Method::Post)
            .then(|| {
                budget.admit(
                    provider_adapter(&method, route),
                    native_gemini,
                    &body,
                    ByteHeuristicEstimator.count_bytes(&body),
                )
            })
            .flatten()
        else {
            return error_response(429, "local spend budget unavailable or exceeded");
        };
        accounting.spend = Some(permit);
    }
    let stable_gemini = if config.stable_cache
        && native_gemini.is_some()
        && config.compress
        && !config.observe
        && !bypassed
        && header_value(headers, "X-TokenFold-Session-Id").is_some()
    {
        let Some(scope) = gemini_replay_scope(upstream, &uri, headers) else {
            return error_response(
                400,
                "Gemini stable replay requires an unambiguous session and credential",
            );
        };
        Some(scope)
    } else {
        None
    };
    let stable_gemini = if let Some(scope) = stable_gemini.as_deref()
        && (encoded || oversized || !single_json)
    {
        // Resolve history independently of body admission. Never forward an unproved older wire
        // because the growing conversation just crossed the size/encoding/media gate.
        if config
            .sessions
            .replay_has_live_commitment(scope, Instant::now())
            != Some(false)
        {
            return error_response(409, GEMINI_REPLAY_CONFLICT);
        }
        None
    } else {
        stable_gemini
    };
    let gemini_model = native_gemini.filter(|_| !config.stable_cache || stable_gemini.is_some());
    let adapter = gemini_model
        .map(|_| AdapterFormat::GeminiGenerateContent)
        .or_else(|| provider_adapter(&method, route));
    let legacy_format = legacy_input_format(adapter);
    let observation_route = observation_format(config, adapter);
    // Include request metadata inspection and any mandatory baseline work in the
    // same budget as the optional provider rewrite, but not socket/body admission.
    let started = Instant::now();
    // Zero disables optional transforms, not the legacy preflight and baseline accounting.
    let inspection_limit = config
        .deadline_ms
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis);
    let inspection_expired = || inspection_limit.is_some_and(|limit| started.elapsed() >= limit);
    let inspection_clock = inspection_limit.map(|_| &inspection_expired as &dyn Fn() -> bool);
    // Both opaque and large bodies skip even the metadata parse. The compression cap does not
    // reject an already admitted body, and the forwarded bytes must stay untouched.
    let can_compress_json = config.compress
        && !vertex_count
        && !encoded
        && !bypassed
        && !oversized
        && if gemini_model.is_some() {
            single_json
        } else {
            content_type.contains("json")
        };
    if gemini_model.is_some()
        && can_compress_json
        && !config.observe
        && gemini_protected_parts(&body).is_none_or(|parts| {
            parts
                .into_iter()
                .any(|(_, _, raw)| thinking::raw_contains_secret(raw))
        })
    {
        return error_response(GEMINI_CONFLICT.0, GEMINI_CONFLICT.1);
    }
    let explicit_session = header_value(headers, "x-tokenfold-session-id");
    let credential_scope = if config.stable_cache
        && can_compress_json
        && !config.observe
        && observation_route.is_some()
        && explicit_session.is_none()
    {
        lineage_credential_scope(headers)
    } else {
        None
    };
    let mut original_metadata = if encoded || oversized {
        Ok(None)
    } else {
        inspect_request_metadata(
            &body,
            inspection_clock,
            credential_scope.and(observation_route),
            can_compress_json && adapter == Some(AdapterFormat::AnthropicMessages),
        )
    };
    let inferred_session = credential_scope.and_then(|credentials| {
        automatic_lineage(
            original_metadata.as_ref().ok()?.as_ref()?,
            &uri,
            count_only,
            credentials,
            route_header_scope,
        )
    });
    let explicit_session = explicit_session.filter(|id| !id.chars().any(char::is_control));
    let scoped_session = explicit_session
        .filter(|_| config.stable_cache && (selection_enabled || route_header_scope.is_some()))
        .map(|id| {
            let fallback;
            let scope = if let Some(scope) = route_header_scope {
                scope
            } else {
                fallback = upstream.fingerprint();
                &fallback
            };
            format!(
                "\0upstream-session:{}",
                hex_sha256(format!("{scope}\0{id}").as_bytes())
            )
        });
    let session_id = scoped_session
        .as_deref()
        .or(explicit_session)
        .or(inferred_session.as_deref())
        .filter(|_| config.stable_cache);
    let has_provider_body = original_metadata
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .is_some_and(|metadata| metadata.has_body_for(adapter));
    let invalid_json =
        can_compress_json && single_json && !body.is_empty() && original_metadata.is_err();
    let inspection_timed_out = can_compress_json && matches!(&original_metadata, Ok(None));
    // A deadline can skip optional compression, not a broken model configuration.
    // Only repeat interrupted inspection on the configuration-error path.
    if can_compress_json
        && !config.observe
        && stable_gemini.is_none()
        && (legacy_format.is_some() || observation_route.is_some())
        && tokenfold_core::models::configured_registry().is_err()
    {
        let fallback;
        let metadata = if inspection_timed_out {
            fallback = request_metadata(&body, None);
            &fallback
        } else {
            &original_metadata
        };
        if matches!(metadata, Ok(Some(meta)) if (gemini_model.is_some() || meta.model.is_some()) && meta.has_body_for(adapter))
        {
            return error_response(500, "compression configuration unavailable");
        }
    }
    let mut skip_reason = if encoded {
        Some("content_encoding")
    } else if bypassed {
        Some("client_bypass")
    } else if oversized {
        Some("oversized")
    } else if inspection_timed_out {
        Some("deadline")
    } else {
        invalid_json.then_some("invalid_json")
    };
    if stable_gemini.is_some() && skip_reason.is_some() {
        return error_response(409, GEMINI_REPLAY_CONFLICT);
    }

    // Observe and block accounting both need the exact input, not a reserialized candidate.
    let block_format = native_gemini
        .map(|_| AdapterFormat::GeminiGenerateContent)
        .or(adapter)
        .filter(|format| {
            can_compress_json
                && skip_reason.is_none()
                && config.deadline_ms != Some(0)
                && original_metadata
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .is_some_and(|meta| meta.has_body_for(Some(*format)))
        });
    let ledger = config.analytics.store();
    let mut forward_body = Cow::Borrowed(body.as_slice());
    let observe_original =
        config.observe && can_compress_json && !invalid_json && !inspection_timed_out;
    let mut report: Option<CompressionReport> = None;
    let mut grants = Vec::new();
    let mut published_originals = Vec::new();
    let mut expansion_scope = None;
    let mut expanded = false;
    let mut transform_micros: Option<u64> = None;
    let mut observation: Option<ObservationRun> = None;
    let mut unit_passthrough = None;
    let mut effective_observation = None;
    let mut observation_redacted = false;
    let mut compression_panicked = false;
    if invalid_json || inspection_timed_out {
        // Only mandatory work survives a failed inspection. On timeout with a secret,
        // recover the old redaction boundary without enabling transforms or storage.
        let must_mask = !config.observe
            && (invalid_json
                || (contains_secret(&forward_body)
                    && (observation_route.is_some()
                        || request_metadata(&forward_body, None).map_or(
                            single_json,
                            |metadata| {
                                metadata.is_some_and(|metadata| metadata.has_body_for(adapter))
                            },
                        ))));
        if must_mask {
            let redaction = match provider_baseline(adapter, &forward_body) {
                Ok(redaction) => redaction,
                Err((status, message)) => return error_response(status, message),
            };
            if redaction.redacted_count != 0 {
                forward_body = Cow::Owned(redaction.bytes);
            }
        }
        if inspection_timed_out {
            transform_micros = Some(started.elapsed().as_micros() as u64);
            eprintln!("warning: provider request inspection reached its deadline");
        } else {
            eprintln!("warning: invalid JSON provider request forwarded without compression");
        }
    } else if can_compress_json {
        // Only the provider route may authorize optional unit or envelope rewrites.
        if let Some(format) = observation_route {
            // Core's transforms apply to eligible tool results and explicitly approved role
            // text; the provider envelope is never folded. The adapter requires an already-redacted
            // baseline, including when host policy forbids all optional transforms.
            if contains_secret(&forward_body) {
                match provider_baseline(adapter, &forward_body) {
                    Ok(redaction) => {
                        observation_redacted = redaction.redacted_count != 0;
                        forward_body = Cow::Owned(redaction.bytes);
                    }
                    Err(_) if config.observe => skip_reason = Some("observation_unavailable"),
                    Err((status, message)) => return error_response(status, message),
                }
            }
            let mut builder =
                forwarding_compression_builder(config, preset, target_tokens, adapter)
                    .preview(config.observe || count_only);
            let namespace = retrieval_namespace_header(headers);
            let allowed = authorized_namespaces_from_env();
            let namespace_allowed = allowed.is_empty() || allowed.contains(&namespace);
            if namespace_allowed {
                builder = builder
                    .retrieval_namespace(&namespace)
                    .retrieval_store_handle(Arc::clone(&config.retrieval_store));
            }
            if let Some(keep) = keep_turns {
                if skip_reason.is_none()
                    && namespace_allowed
                    && !observation_redacted
                    && unsigned_body(headers)
                    && single_json
                    && block_format == Some(format)
                    && let Ok(policy) = apply_retrieval_overrides(builder, config, headers)
                        .fidelity(Fidelity::Reversible)
                        .preview(true)
                        .pruning(reversible_pruning(config))
                        .build()
                {
                    let result = recover_compression(config, || {
                        trim::prepare(
                            config,
                            format,
                            &forward_body,
                            &policy,
                            keep,
                            count_only,
                            &inspection_expired,
                        )
                    });
                    transform_micros = Some(started.elapsed().as_micros() as u64);
                    match result {
                        Some(Ok((bytes, receipt, dropped))) => {
                            forward_body = Cow::Owned(bytes);
                            report = Some(receipt);
                            trimmed_turns = Some(dropped);
                        }
                        Some(Err(reason)) => skip_reason = Some(reason),
                        None => compression_panicked = true,
                    }
                } else {
                    skip_reason.get_or_insert("trim_unavailable");
                }
            } else if skip_reason.is_none()
                && gemini_model.is_none()
                && config.reversible_forwarding
                && !config.observe
                && !observation_redacted
                && namespace_allowed
                && original_storage_requested(headers)
            {
                if config.expansions.is_some()
                    && !count_only
                    && target_tokens.is_none()
                    && block_format == Some(format)
                    && method == Method::Post
                    && single_json
                    && let Some(model) = original_metadata
                        .as_ref()
                        .ok()
                        .and_then(Option::as_ref)
                        .and_then(|m| m.model.as_deref())
                {
                    expansion_scope =
                        session_originals::scope(headers, &uri, route, route_header_scope, model);
                }
                let reversible = apply_retrieval_overrides(builder, config, headers)
                    .fidelity(Fidelity::Reversible)
                    .preview(true)
                    .pruning(reversible_pruning(config));
                if let Ok(policy) = reversible.build() {
                    let result = recover_compression(config, || {
                        prepare_reversible_forwarding(
                            config,
                            format,
                            &forward_body,
                            &policy,
                            session_id,
                            started,
                            count_only,
                        )
                    });
                    transform_micros = Some(started.elapsed().as_micros() as u64);
                    match result {
                        Some(Ok(Some(ReversibleForward {
                            bytes,
                            report: receipt,
                            grants: published,
                            injected,
                        }))) => {
                            if expansion_scope.is_some() {
                                published_originals = published.clone();
                            }
                            if injected && config.retrieve_tool && config.spend_budget.is_none() {
                                grants = published;
                            }
                            forward_body = Cow::Owned(bytes);
                            report = Some(receipt);
                        }
                        Some(Ok(None)) => {}
                        Some(Err(reason)) => skip_reason = Some(reason),
                        None => compression_panicked = true,
                    }
                } else {
                    skip_reason = Some("store_unavailable");
                }
            } else if skip_reason.is_none()
                && let Ok(policy) = builder.build()
            {
                // Token mode has no session key. Stable can use an explicit or inferred key;
                // either way the adapter treats it only as an opaque ledger identity.
                let session = session_id
                    .filter(|_| !config.observe)
                    .map(|id| (&config.sessions, Some(id)));
                let outcome = if let Some((id, model)) = stable_gemini.as_deref().zip(gemini_model)
                {
                    let Some(Some((outcome, digest, threshold))) =
                        recover_compression(config, || {
                            compress_gemini_stable_since(
                                model,
                                &forward_body,
                                &config.observations,
                                &policy,
                                (&config.sessions, id),
                                started,
                            )
                        })
                    else {
                        return error_response(409, GEMINI_REPLAY_CONFLICT);
                    };
                    Some(Ok((outcome, Some((digest, threshold)))))
                } else {
                    recover_compression(config, || {
                        if let Some(model) = gemini_model {
                            return compress_gemini_observations_since(
                                model,
                                &forward_body,
                                &config.observations,
                                &policy,
                                started,
                            )
                            .map(|outcome| (outcome, None));
                        }
                        compress_observations_with_pin_since(
                            format,
                            &forward_body,
                            &config.observations,
                            &policy,
                            session,
                            started,
                        )
                    })
                }
                .map(|result| {
                    result.map(|(outcome, effective)| {
                        effective_observation = effective;
                        outcome
                    })
                });
                // A plain Responses string has no chat units, but can still declare tools.
                // The stabilization adapter independently checks the unique JSON and input shape.
                let text_response = config.stabilize
                    && format == AdapterFormat::OpenAiResponses
                    && matches!(&outcome, Some(Ok(run)) if run.disposition == Disposition::NotAChatRequest);
                match outcome {
                    Some(Ok(outcome)) if outcome.disposition.is_compressed() => {
                        observation = Some(ObservationRun {
                            revision: Some(observation_policy_revision(format)),
                            compacted_tools: false,
                            stabilization: Vec::new(),
                            min_content_tokens: effective_observation.as_ref().map_or(
                                config.observations.min_content_tokens,
                                |(_, threshold)| *threshold,
                            ),
                            original_tokens: estimated_before,
                            compressed_tokens: ByteHeuristicEstimator.count_bytes(&outcome.bytes),
                        });
                        forward_body = Cow::Owned(outcome.bytes);
                    }
                    // Every other disposition is a normal, forwarded request. The observation module
                    // already returned the baseline bytes; the reason is logged so a kept baseline is
                    // explainable without re-running it.
                    Some(Ok(outcome)) => match outcome.disposition {
                        Disposition::Deadline => {
                            unit_passthrough = Some("deadline");
                            skip_reason = Some("deadline");
                            if !config.observe {
                                eprintln!(
                                    "warning: provider compression deadline reached; forwarding the redacted baseline"
                                );
                            }
                        }
                        Disposition::KeptBaseline { .. } => {
                            unit_passthrough = Some("candidate_rejected");
                            eprintln!("observation kept baseline: candidate rejected");
                        }
                        disposition => {
                            if disposition == Disposition::NoEligibleResult {
                                unit_passthrough = Some("no_eligible_result");
                            }
                            eprintln!("observation kept baseline: {disposition:?}");
                        }
                    },
                    Some(Err(
                        TokenFoldError::SafetyViolation(_) | TokenFoldError::ConfigError(_),
                    )) if config.observe => {
                        skip_reason = Some("observation_unavailable");
                    }
                    Some(Err(TokenFoldError::SafetyViolation(_))) => {
                        return error_response(500, "compression safety fallback failed");
                    }
                    Some(Err(TokenFoldError::ConfigError(_))) => {
                        return error_response(500, "compression configuration unavailable");
                    }
                    Some(Err(_)) => eprintln!("observation error, forwarding baseline"),
                    None => compression_panicked = true,
                }
                // Only operate on an admitted, verified provider baseline or a verified unit rewrite.
                if (config.compact_tools
                    || (config.stabilize
                        && !config.observe
                        && !count_only
                        && single_json
                        && header_value(headers, "idempotency-key").is_none()))
                    && (text_response
                        || observation.is_some()
                        || unit_passthrough == Some("no_eligible_result"))
                    && block_format == Some(format)
                    && !observation_redacted
                    && !config
                        .disabled_compressors
                        .iter()
                        .any(|id| id == "schema_compaction")
                    && unsigned_body(headers)
                    && !inspection_expired()
                    && let Some(Some((candidate, stabilization))) =
                        recover_compression(config, || {
                            if config.stabilize {
                                return tokenfold_adapters::observation::stabilize_tools(
                                    format,
                                    &forward_body,
                                    &inspection_expired,
                                );
                            }
                            tokenfold_adapters::observation::compact_tool_schemas(
                                format,
                                &forward_body,
                                &inspection_expired,
                            )
                            .map(|bytes| (bytes, Vec::new()))
                        })
                    && !inspection_expired()
                {
                    let run = observation.get_or_insert(ObservationRun {
                        revision: None,
                        compacted_tools: false,
                        stabilization: Vec::new(),
                        min_content_tokens: 0,
                        original_tokens: estimated_before,
                        compressed_tokens: 0,
                    });
                    run.compacted_tools = config.compact_tools;
                    run.stabilization = stabilization;
                    run.compressed_tokens = ByteHeuristicEstimator.count_bytes(&candidate);
                    forward_body = Cow::Owned(candidate);
                    unit_passthrough = None;
                }
                transform_micros = Some(started.elapsed().as_micros() as u64);
            } else if stable_gemini.is_some() {
                return error_response(409, GEMINI_REPLAY_CONFLICT);
            }
        } else if has_provider_body && (legacy_format.is_some() || contains_secret(&forward_body)) {
            let protect_thinking =
                adapter == Some(AdapterFormat::AnthropicMessages) && !config.observe;
            // The legacy whole-body pipeline can publish originals. Reject a protected credential
            // before that pipeline runs, not after a possibly persistent operation.
            if protect_thinking
                && contains_secret(&forward_body)
                && thinking::conflict(&forward_body)
            {
                return error_response(thinking::CONFLICT.0, thinking::CONFLICT.1);
            }
            let format =
                legacy_format.unwrap_or(if adapter == Some(AdapterFormat::OpenAiResponses) {
                    InputFormat::OpenAiJson
                } else {
                    InputFormat::Json
                });
            let mut builder = compression_builder(config, preset, target_tokens)
                .preview(config.observe || count_only);
            if legacy_format.is_some() {
                if !config.observe {
                    builder = apply_retrieval_overrides(builder, config, headers);
                    if count_only {
                        builder = builder.store_originals(false);
                    }
                }
            } else {
                // A route without a compression adapter can mask, not compress.
                for entry in tokenfold_core::modes::ALL_ENTRIES {
                    builder = builder.disable(entry.transform_id.as_str());
                }
            }
            if let Ok(policy) = builder.build() {
                let input = CompressionInput {
                    format,
                    bytes: forward_body.to_vec(),
                };
                match recover_compression(config, || {
                    tokenfold_core::pipeline::compress_since(input, &policy, started)
                }) {
                    Some(Ok(output)) => {
                        if output
                            .report
                            .bypass
                            .as_ref()
                            .is_some_and(|bypass| bypass.reason == "deadline")
                        {
                            skip_reason = Some("deadline");
                        }
                        transform_micros = Some(started.elapsed().as_micros() as u64);
                        if protect_thinking && !thinking::unchanged(&forward_body, &output.bytes) {
                            match provider_baseline(adapter, &forward_body) {
                                Ok(baseline) => forward_body = Cow::Owned(baseline.bytes),
                                Err((status, message)) => return error_response(status, message),
                            }
                            skip_reason = Some("protected_thinking");
                        } else {
                            forward_body = Cow::Owned(output.bytes);
                            report = Some(output.report);
                        }
                    }
                    Some(Err(
                        TokenFoldError::SafetyViolation(_) | TokenFoldError::ConfigError(_),
                    )) if config.observe => {
                        skip_reason = Some("observation_unavailable");
                    }
                    Some(Err(TokenFoldError::SafetyViolation(_))) => {
                        return error_response(500, "compression safety fallback failed");
                    }
                    Some(Err(TokenFoldError::ConfigError(_))) => {
                        return error_response(500, "compression configuration unavailable");
                    }
                    Some(Err(_)) => {}
                    None => compression_panicked = true,
                }
            }
        }
    }
    if config.observe && compression_panicked {
        skip_reason = Some("compression_panic");
        eprintln!("warning: provider observation panicked; forwarding original bytes");
    } else if compression_panicked {
        // The observation adapter only borrows the baseline already verified above.
        // Whole-body Core was working on a copy and may have panicked before redaction.
        if observation_route.is_none() {
            let redaction = match provider_baseline(adapter, &forward_body) {
                Ok(redaction) => redaction,
                Err((status, message)) => return error_response(status, message),
            };
            forward_body = Cow::Owned(redaction.bytes);
        }
        skip_reason = Some("compression_panic");
        eprintln!("warning: provider compression panicked; forwarding the redacted baseline");
    }
    let mut projected_saved_tokens = None;
    if observe_original {
        if skip_reason.is_none() {
            projected_saved_tokens = report.as_ref().map(|r| r.saved_tokens).or_else(|| {
                observation.as_ref().map(|_| {
                    estimated_before
                        .saturating_sub(ByteHeuristicEstimator.count_bytes(&forward_body))
                })
            });
        }
        forward_body = Cow::Borrowed(body.as_slice());
    }
    if let (Some(index), Some(scope), Some(format)) =
        (&config.expansions, expansion_scope.as_deref(), block_format)
        && skip_reason.is_none()
        && !compression_panicked
        && !inspection_expired()
        && let Some(Some(candidate)) = recover_compression(config, || {
            index.expand(
                config,
                scope,
                &retrieval_namespace_header(headers),
                format,
                &forward_body,
                inspection_expired,
            )
        })
    {
        let after = ByteHeuristicEstimator.count_bytes(&candidate);
        if let Some(receipt) = &mut report {
            receipt.original_tokens = estimated_before;
            receipt.compressed_tokens = after;
            receipt.saved_tokens = estimated_before.saturating_sub(after);
            receipt.savings_ratio = receipt.saved_tokens as f64 / estimated_before.max(1) as f64;
            receipt.savings_pct = receipt.savings_ratio * 100.;
            receipt.estimator = ByteHeuristicEstimator.info();
        }
        expanded = true;
        forward_body = Cow::Owned(candidate);
    }
    // An explicit conversation key is mandatory. Never reroll from a changing prompt.
    let mut steering = None;
    let mut steered = false;
    if let Some(pins) = &config.steering
        && let Some(format) = block_format
        && format != AdapterFormat::GeminiGenerateContent
        && !count_only
        && !config.observe
        && !compression_panicked
        && !observation_redacted
        && skip_reason.is_none()
        && unsigned_body(headers)
        && (observation.is_some() || unit_passthrough == Some("no_eligible_result"))
        && let Ok(Some(session)) = single_policy_header(headers, "X-TokenFold-Session-Id")
        && !session.trim().is_empty()
        && session.len() <= 256
        && !session.chars().any(char::is_control)
        && !inspection_expired()
    {
        let scope = upstream.fingerprint();
        let key = format!("{scope}\0{session}");
        let Ok(level) = pins.level_for(&key) else {
            return error_response(503, "output steering pin unavailable");
        };
        if let Some(Some(candidate)) = recover_compression(config, || {
            tokenfold_adapters::observation::steer_output(
                format,
                &forward_body,
                level,
                &inspection_expired,
            )
        }) && candidate.len() <= config.max_body_bytes.min(config.max_compress_bytes)
            && !inspection_expired()
        {
            // Skipped requests must not consume a permanent conversation slot.
            let Ok(pin) = pins.pin(&key) else {
                return error_response(503, "output steering pin unavailable");
            };
            if !inspection_expired() {
                steered = pin.arm == tokenfold_core::holdout::Arm::Treatment;
                if steered {
                    if let Some(run) = &mut observation {
                        run.compressed_tokens = ByteHeuristicEstimator.count_bytes(&candidate);
                    }
                    forward_body = Cow::Owned(candidate);
                }
                let arm = if steered { "treatment" } else { "control" };
                steering = Some(format!("v1:{}:{arm}", pin.level));
            }
        }
    }
    let cache_document = original_metadata
        .as_mut()
        .ok()
        .and_then(Option::as_mut)
        .and_then(|metadata| metadata.cache_document.take());
    // Evaluate the final wire document, not the pre-redaction diagnostic snapshot.
    let mut auto_cache = false;
    let mut cache_advice = None;
    if (config.cache_advisor || config.auto_cache_control)
        && block_format == Some(AdapterFormat::AnthropicMessages)
        && method == Method::Post
        && path == "/v1/messages"
        && !count_only
        && !observation_redacted
        && !compression_panicked
        && skip_reason.is_none()
        && unsigned_body(headers)
        && !inspection_expired()
        && let Ok(Some(document)) = tokenfold_core::safety::parse_unambiguous_json_checked(
            &forward_body,
            inspection_expired,
        )
        && let Some(reason) = cache_layout::advice(&document, &inspection_expired)
        && !inspection_expired()
    {
        cache_advice = Some(reason);
        if config.auto_cache_control
            && !config.observe
            && reason == "eligible"
            && (observation.is_some() || unit_passthrough == Some("no_eligible_result"))
            && let Some(candidate) = add_automatic_cache(
                &forward_body,
                config.max_body_bytes.min(config.max_compress_bytes),
            )
            && !inspection_expired()
        {
            if let Some(run) = &mut observation {
                run.compressed_tokens = ByteHeuristicEstimator.count_bytes(&candidate);
            }
            forward_body = Cow::Owned(candidate);
            unit_passthrough = None;
            auto_cache = true;
        }
    }
    let metadata = if !config.observe
        && (report.is_some()
            || observation.is_some()
            || auto_cache
            || steered
            || observation_redacted
            || compression_panicked)
    {
        request_metadata(&forward_body, inspection_clock)
            .ok()
            .flatten()
    } else {
        original_metadata.ok().flatten()
    }
    .unwrap_or_default();
    if let Some(micros) = &mut transform_micros {
        *micros = started.elapsed().as_micros() as u64;
    }

    let client_request_id = header_value(headers, "x-tokenfold-request-id");
    let request_id = request_id_for(client_request_id);
    let mut feature_digest = forwarding_feature_digest(
        config,
        preset,
        target_tokens,
        adapter,
        bypassed,
        (!count_only || config.reversible_forwarding) && original_storage_requested(headers),
        effective_observation
            .as_ref()
            .map(|(digest, threshold)| (digest.as_str(), *threshold)),
    );
    if let Some(model) = routed_model {
        feature_digest = hex_sha256(format!("{feature_digest}:model_route@1:{model}").as_bytes());
    }
    if let Some(label) = &steering {
        feature_digest = hex_sha256(format!("{feature_digest}:output_steering:{label}").as_bytes());
    }
    if expanded {
        feature_digest = hex_sha256(format!("{feature_digest}:session_expansion@1").as_bytes());
    }
    if let Some(keep) = keep_turns {
        feature_digest = hex_sha256(format!("{feature_digest}:trim_turns@1.0.0:{keep}").as_bytes());
    }
    if let Some(run) = observation
        .as_ref()
        .filter(|run| !run.stabilization.is_empty())
    {
        feature_digest = hex_sha256(
            format!(
                "{feature_digest}:stabilize@1:{}",
                run.stabilization.join(",")
            )
            .as_bytes(),
        );
    }
    if auto_cache {
        feature_digest = hex_sha256(format!("{feature_digest}:anthropic_auto_cache@1").as_bytes());
    }
    if let Some(report) = &mut report {
        report.feature_digest = Some(feature_digest.clone());
    }
    let mut spec = measurement_spec(
        &request_id,
        headers,
        if gemini_model.is_some() || vertex_model.is_some() {
            None
        } else {
            metadata.model.as_deref()
        },
        report.as_ref(),
        transform_micros,
        observation.as_ref(),
    );
    if let Some(model) = routed_model {
        spec.model = Some(resolve_model(model));
    }
    if let Some(model) = gemini_model.filter(|model| metadata_is_safe(model)) {
        spec.model = Some(ModelResolution::Unknown {
            requested: model.into(),
        });
    }
    if steering.is_some() || auto_cache || expanded {
        let revision = spec.policy_revision.get_or_insert_with(String::new);
        if !revision.is_empty() {
            revision.push(',');
        }
        if let Some(label) = &steering {
            revision.push_str("output_steering:");
            revision.push_str(label);
        } else {
            revision.push_str(if expanded {
                "session_expansion@1"
            } else {
                "anthropic_auto_cache@1"
            });
        }
        spec.estimator = Some(ByteHeuristicEstimator.info());
        spec.local_before_tokens = Some(estimated_before);
        spec.local_after_tokens = Some(ByteHeuristicEstimator.count_bytes(&forward_body));
    }
    spec.feature_digest = Some(feature_digest.clone());
    spec.provider_label = upstream.provider_label.clone();
    spec.agent_label.clone_from(&config.attribution_agent);
    spec.project_hash = accounting
        .project_hash
        .take()
        .or_else(|| config.attribution_project.clone());
    if config.observe {
        spec.status = Some("observed".into());
        spec.projected_saved_tokens = projected_saved_tokens;
        if observation.is_some() {
            spec.estimator = Some(ByteHeuristicEstimator.info());
            spec.local_before_tokens = Some(ByteHeuristicEstimator.count_bytes(&forward_body));
        }
        spec.local_after_tokens = spec.local_before_tokens;
    }
    // Sample preparation once: upstream retries reuse these bytes without re-compressing.
    config.metrics.record_preparation(
        spec.local_transform_micros,
        spec.local_before_tokens
            .zip(spec.local_after_tokens)
            .filter(|_| {
                !config.observe && spec.estimator.as_ref().is_some_and(|basis| basis.is_exact)
            }),
    );
    if observe_original
        || compression_panicked
        || !unsigned_body(headers)
        || header_value(headers, "idempotency-key").is_some()
    {
        grants.clear();
    }
    let cache_lookup = cache_request
        .filter(|_| grants.is_empty())
        .map(|(cache, hash)| {
            cache.lookup(
                hash,
                &uri.to_string(),
                headers,
                &forward_body,
                &feature_digest,
            )
        });
    if let Some(mut response) = cache_lookup
        .as_ref()
        .and_then(crate::response_cache::Lookup::hit)
    {
        response.add_header(feature_digest_header(&feature_digest));
        return (200, response);
    }
    accounting.ledger = ledger.map(|store| {
        // Client-supplied values never become raw IDs in persistent telemetry.
        let id = client_request_id
            .map_or_else(|| request_id.clone(), |id| format!("tc-{}", opaque_id(id)));
        let timestamp = stats::format_unix_timestamp(stats::now_unix());
        let mut record = if let Some(report) = &report {
            let mut record = stats::record_from_report(report, id, timestamp, None);
            record.estimator_is_exact = Some(report.estimator.is_exact);
            record
        } else {
            let before = estimated_before;
            let after = ByteHeuristicEstimator.count_bytes(&forward_body);
            let saved = before.saturating_sub(after);
            LedgerRecord {
                request_id: id,
                timestamp,
                format: match adapter.filter(|_| metadata.has_body_for(adapter)) {
                    Some(AdapterFormat::OpenAiChat | AdapterFormat::OpenAiResponses) => {
                        "openai_json"
                    }
                    Some(AdapterFormat::AnthropicMessages) => "anthropic_json",
                    Some(AdapterFormat::GeminiGenerateContent) => "gemini_json",
                    _ => "passthrough",
                }
                .into(),
                preset: match preset {
                    Preset::Conservative => "conservative",
                    Preset::Balanced => "balanced",
                    Preset::Aggressive => "aggressive",
                }
                .into(),
                status: if observation.is_some() || expanded || steered || auto_cache {
                    "compressed"
                } else {
                    "passthrough"
                }
                .into(),
                original_tokens: before,
                compressed_tokens: after,
                saved_tokens: saved,
                savings_pct: if before == 0 {
                    0.0
                } else {
                    saved as f64 / before as f64 * 100.0
                },
                bypass_reason: skip_reason.map(str::to_owned),
                estimator_is_exact: Some(false),
                ..LedgerRecord::default()
            }
        };
        if config.observe {
            record.status = "observed".into();
            record.projected_saved_tokens = projected_saved_tokens;
            record.compressed_tokens = record.original_tokens;
            record.saved_tokens = 0;
            record.savings_pct = 0.0;
        }
        record.surface = "proxy".into();
        record.client = config.ledger_client.map(str::to_owned);
        record.session_id.clone_from(&spec.session_id);
        record.provider_label.clone_from(&spec.provider_label);
        record.tag.clone_from(&config.attribution_tag);
        record.agent_label.clone_from(&spec.agent_label);
        record.project_hash.clone_from(&spec.project_hash);
        if vertex_model.is_some() {
            record.route = Some(
                if path.ends_with(":streamGenerateContent") {
                    "/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:streamGenerateContent"
                } else {
                    "/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:generateContent"
                }
                .into(),
            );
            record.model = Some("gemini".into());
        } else if gemini_model.is_some() {
            let prefix = if path.starts_with("/v1beta1/") {
                "/v1beta1/publishers/google/models"
            } else {
                "/v1beta/models"
            };
            let operation = if path.ends_with(":streamGenerateContent") {
                "streamGenerateContent"
            } else {
                "generateContent"
            };
            record.route = Some(format!("{prefix}/{{model}}:{operation}"));
            record.model = Some("gemini".into());
        } else {
            record.route = Some(provider_route(route).into());
            record.model = metadata.model.as_deref().and_then(stats::ledger_model);
        }
        record.transform_ms = spec.local_transform_micros.map(|us| us as f64 / 1000.0);
        ProxyLedgerAttempt {
            store,
            record,
            event: Arc::default(),
        }
    });
    let sink = terminal_sink(accounting.ledger.as_ref(), accounting.attempts.as_ref());
    let response_mode = if method == Method::Head {
        ResponseMode::Head
    } else if count_only {
        ResponseMode::TokenCount
    } else if vertex_model.is_some() || gemini_generation(&method, path) {
        ResponseMode::GeminiUsage
    } else if config.identity.uncompressed_client_usage
        && adapter == Some(AdapterFormat::AnthropicMessages)
        && skip_reason.is_none()
        && !observation_redacted
        && !report
            .as_ref()
            .is_some_and(CompressionReport::redaction_applied)
        && let Some((before, after)) = spec.local_before_tokens.zip(spec.local_after_tokens)
        && before > after
    {
        ResponseMode::AnthropicClientUsage {
            saved: (before - after) as u64,
            allow_stream: allow_stream_projection,
        }
    } else {
        ResponseMode::Standard
    };
    // Diagnostics only use spare inspection time, once forwarding is already decided.
    if let Some((value, unambiguous)) = cache_document
        && let Some((label, reason)) = cache_layout::diagnostic(&value, &inspection_expired)
        && (unambiguous
            || matches!(
                tokenfold_core::safety::parse_unambiguous_json_checked(
                    &forward_body,
                    inspection_expired,
                ),
                Ok(Some(_))
            ))
    {
        eprintln!("warning: {label}: {reason}");
    }
    if let Some(format) = block_format
        && let Some(Some(counts)) = recover_private(|| {
            tokenfold_adapters::observation::estimate_source_blocks(
                format,
                &body,
                &inspection_expired,
            )
        })
    {
        spec.blocks = Some(counts.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
    }
    if let Some(format) = block_format
        && !observation_redacted
        && !report
            .as_ref()
            .is_some_and(CompressionReport::redaction_applied)
        && let Some(Some(prefix)) = recover_private(|| {
            tokenfold_adapters::observation::prefix_diagnostics(
                &body,
                &forward_body,
                format,
                &inspection_expired,
            )
        })
    {
        spec.stable_prefix_sha256 = Some(prefix.stable_prefix_sha256);
        spec.prefix_alignment = Some(prefix.prefix_alignment);
    }
    // Capture only a numeric edit span before dropping the original; publish on response only.
    let applied_report = report.as_ref().filter(|_| !config.observe);
    let pending_receipt = if let Some(id) = accounting.trace_key.as_deref()
        && config.receipts.is_some()
        && !count_only
        && !config.observe
        && !forward_body.is_empty()
        && matches!(method, Method::Post | Method::Put | Method::Patch)
    {
        if let Some(report) = applied_report.filter(|report| report.status == Status::Compressed) {
            Receipt::from_report(opaque_id(id), false, report)
                .map(|receipt| receipt.with_diff(&body, &forward_body))
        } else if expanded || ((steered || auto_cache) && observation.is_none()) {
            Some(Receipt::observation(
                opaque_id(id),
                estimated_before,
                ByteHeuristicEstimator.count_bytes(&forward_body),
                false,
                if steered {
                    Fidelity::Lossy
                } else if expanded {
                    Fidelity::Reversible
                } else {
                    Fidelity::Lossless
                },
                feature_digest.clone(),
            ))
        } else {
            observation.as_ref().map(|observed| {
                Receipt::observation(
                    opaque_id(id),
                    observed.original_tokens,
                    observed.compressed_tokens,
                    observation_redacted,
                    if observed.compacted_tools || !observed.stabilization.is_empty() || steered {
                        Fidelity::Lossy
                    } else {
                        Fidelity::Lossless
                    },
                    feature_digest.clone(),
                )
                .with_stabilization(&observed.stabilization)
            })
        }
    } else {
        None
    };
    if let Some(debug) = &config.wire_debug
        && single_json
        && !encoded
        && !bypassed
        && !count_only
        && !oversized
        && adapter.is_some()
        && let Some(id) = accounting.trace_key.as_deref()
    {
        accounting.snapshot = debug.snapshot(id, &body, &forward_body);
    }
    let mut forward_body = match forward_body {
        Cow::Borrowed(_) => body,
        Cow::Owned(bytes) => {
            drop(body);
            bytes
        }
    };
    let direct = upstream.direct_http
        || (config.direct_default_request && config.routes.is_default(upstream));
    accounting.dispatched = true;
    let dispatched = Instant::now();
    let deadline = if grants.is_empty() && config.retry_max_attempts == 0 {
        None
    } else {
        config
            .upstream_agent
            .config()
            .timeouts()
            .global
            .and_then(|cap| dispatched.checked_add(cap))
    };
    let mut hops = 0;
    let mut remaining = if grants.is_empty() {
        0
    } else {
        max_restore_bytes_from_env()
            .unwrap_or(usize::MAX)
            .min(config.max_body_bytes)
            .min(8 * 1024 * 1024)
    };
    let upstream_result = loop {
        let mut result = forward_with_retries(
            config,
            uri.clone(),
            &method,
            headers,
            &forward_body,
            (&mut spec, accounting.attempts.as_deref()),
            (direct, deadline),
        );
        let (Some(format), Some(retrieval), Ok(response)) = (
            adapter,
            applied_report.and_then(|r| r.retrieval.as_ref()),
            &mut result,
        ) else {
            break result;
        };
        if grants.is_empty() || hops >= 3 || deadline.is_none() {
            break result;
        }
        let bytes = match buffered_tool_response(response) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break result,
            Err(e) => break Err(e.into()),
        };
        let next = crate::tool_loop::followup(format, &forward_body, &bytes, |marker, query| {
            let reference = parse_retrieval_reference(marker).ok()?;
            if reference
                .namespace
                .as_ref()
                .is_some_and(|ns| ns != &retrieval.store_namespace)
            {
                return None;
            }
            if !grants.contains(&reference.hash) {
                return None;
            }
            grants.retain(|h| h != &reference.hash);
            let query = query.map(RetrievalQuery::new).transpose().ok()?;
            let outcome = config
                .retrieval_store
                .retrieve_with_metadata_authorized(
                    &reference.hash,
                    &retrieval.store_namespace,
                    &authorized_namespaces_from_env(),
                    Some(remaining),
                )
                .filtered_by(query.as_ref());
            config.retrieval_activity.record_outcome(&outcome);
            let RetrievalOutcome::Found(entry) = outcome else {
                return None;
            };
            remaining = remaining.checked_sub(entry.bytes.len())?;
            String::from_utf8(entry.bytes).ok()
        });
        let Some(next) = next.filter(|n| {
            n.len() <= config.max_body_bytes
                && deadline.is_some_and(|d| d > Instant::now() + Duration::from_millis(10))
                && (!config.rate_limit.enabled()
                    || rate_key(headers, &uri).is_some_and(|key| {
                        config
                            .rate_limit
                            .admit(key, ByteHeuristicEstimator.count_bytes(n) as u64)
                            .is_ok()
                    }))
        }) else {
            *response.body_mut() = ureq::Body::builder().data(bytes);
            break result;
        };
        let family = if format == AdapterFormat::AnthropicMessages {
            QuotaFamily::Anthropic
        } else {
            QuotaFamily::OpenAi
        };
        config
            .quota
            .observe(family, response.headers(), Instant::now(), || {
                quota_scope(headers, &uri, &forward_body, route_header_scope)
            });
        spec.upstream_status = Some(200);
        let mut measured = MeasurementReader::new(
            Cursor::new(bytes),
            spec.clone(),
            terminal_sink(None, accounting.attempts.as_ref()),
        );
        io::copy(&mut measured, &mut io::sink()).expect("in-memory response");
        spec.upstream_status = None;
        spec.attempt += 1;
        spec.local_transform_micros = None;
        spec.local_before_tokens = None;
        spec.local_after_tokens = None;
        spec.status = Some("retrieval".into());
        forward_body = next;
        hops += 1;
    };
    if upstream_result
        .as_ref()
        .is_ok_and(|response| response.status().as_u16() == 429)
    {
        config.metrics.record_upstream_429();
    }
    // ureq exposes complete headers, not a socket-level first-byte timestamp.
    if upstream_result.is_ok()
        && let Some(ledger) = &mut accounting.ledger
    {
        ledger.record.upstream_ttfb_ms = Some(dispatched.elapsed().as_secs_f64() * 1000.0);
    }
    let check_context = adapter == Some(AdapterFormat::AnthropicMessages)
        && !count_only
        && single_json
        && !encoded
        && upstream_result.as_ref().is_ok_and(|response| {
            response.status().is_success()
                || (response.status().as_u16() == 400 && context_error_headers(response.headers()))
        });
    // Long admitted prompts bypass compression, not this independently bounded advisory check.
    let long_model = (check_context && oversized)
        .then(|| crate::context_limit::request_model(&forward_body))
        .flatten();
    let context_model = long_model
        .as_deref()
        .or_else(|| {
            (check_context && metadata.has_messages)
                .then_some(metadata.model.as_deref())
                .flatten()
        })
        .filter(|model| !model.is_empty() && metadata_is_safe(model));
    let model_is_unambiguous = |model| {
        long_model.is_some()
            || crate::context_limit::request_model(&forward_body).as_deref() == Some(model)
    };
    let context_key = context_model.and_then(|model| {
        context_limit_key(
            headers,
            &uri,
            model,
            upstream.is_numeric_loopback(),
            route_header_scope,
        )
    });
    let (status, mut response) = match upstream_result {
        Ok(response) => {
            if (response.status().is_success() || response.status().as_u16() == 429)
                && let Some(family) = match provider_adapter(&method, path) {
                    Some(AdapterFormat::OpenAiChat | AdapterFormat::OpenAiResponses) => {
                        Some(QuotaFamily::OpenAi)
                    }
                    Some(AdapterFormat::AnthropicMessages) => Some(QuotaFamily::Anthropic),
                    _ => None,
                }
            {
                config
                    .quota
                    .observe(family, response.headers(), Instant::now(), || {
                        quota_scope(headers, &uri, &forward_body, route_header_scope)
                    });
            }
            accounting.receipt = pending_receipt;
            let probe = if response.status().as_u16() == 400
                && let Some((key, model)) = context_key.as_ref().zip(context_model)
                && model_is_unambiguous(model)
            {
                Some(config.context_limits.probe(key.clone()))
            } else {
                None
            };
            build_upstream_response(
                response,
                applied_report,
                &request_id,
                spec,
                sink,
                (
                    if hops > 0 {
                        ResponseMode::Standard
                    } else {
                        response_mode
                    },
                    cache_lookup,
                ),
                probe,
            )
        }
        Err(e) => {
            // An attempt that never reached the provider still gets its terminal event, so the
            // request is visible in accounting instead of silently missing.
            if crate::upstream::timed_out(&e) {
                sink(spec.finish(CompletionState::TimedOut, None, UsageDisposition::Absent));
                error_response(504, "upstream deadline exceeded")
            } else {
                sink(spec.finish(CompletionState::Failed, None, UsageDisposition::Absent));
                error_response(502, "upstream request failed")
            }
        }
    };
    if (200..300).contains(&status)
        && let Some(model) = context_model
    {
        let learned = context_key
            .as_deref()
            .and_then(|key| config.context_limits.get(key));
        let limit = learned.or_else(|| {
            tokenfold_core::models::model_for_id(
                tokenfold_core::models::ModelProvider::Anthropic,
                model,
            )
            .ok()
            .flatten()
            .map(|spec| spec.context_tokens)
        });
        if let Some(limit) = limit
            && let Some(warning) = crate::context_limit::warning(
                ByteHeuristicEstimator.count_bytes(&forward_body),
                limit,
                learned.is_some(),
            )
            && model_is_unambiguous(model)
        {
            response.add_header(warning);
        }
    }
    if (200..300).contains(&status) {
        if let Some(run) = observation
            .as_ref()
            .filter(|run| !run.stabilization.is_empty())
        {
            response.add_header(
                Header::from_bytes("X-TokenFold-Stabilized", run.stabilization.join(",")).unwrap(),
            );
        }
        if config.cache_advisor
            && let Some(reason) = cache_advice
        {
            let advice = match reason {
                "eligible" => "eligible; ttl=5m; write=1.25x; read=0.10x; break_even_full_reads=1",
                _ => reason,
            };
            response.add_header(Header::from_bytes("X-TokenFold-Cache-Advice", advice).unwrap());
        }
        if auto_cache {
            response.add_header(
                Header::from_bytes("X-TokenFold-Auto-Cache-Control", "ephemeral").unwrap(),
            );
        }
    }
    // Only report applied unit work, never projections, counts or rejected upstream calls.
    if (200..300).contains(&status) && !config.observe && !count_only {
        if let (Some(index), Some(scope)) = (&config.expansions, expansion_scope)
            && let Some(ttl) = applied_report
                .and_then(|r| r.retrieval.as_ref())
                .and_then(|r| r.ttl_seconds)
            && let Some(expires) = started.checked_add(Duration::from_secs(ttl))
        {
            index.remember(scope, published_originals, expires);
        }
        if expanded {
            if report.is_none() {
                for header in savings_headers(
                    estimated_before,
                    ByteHeuristicEstimator.count_bytes(&forward_body),
                    0.0,
                    ByteHeuristicEstimator.info().backend,
                    &request_id,
                ) {
                    response.add_header(header);
                }
            }
            response.add_header(Header::from_bytes("X-TokenFold-Expansion", "bm25").unwrap());
        }
        if let Some(dropped) = trimmed_turns {
            response.add_header(
                Header::from_bytes("X-TokenFold-Trimmed-Turns", dropped.to_string()).unwrap(),
            );
        }
        if let Some(label) = steering {
            response.add_header(Header::from_bytes("X-TokenFold-Output-Steering", label).unwrap());
        }
        if let Some(run) = observation {
            let saved = run.original_tokens.saturating_sub(run.compressed_tokens);
            let pct = 100.0 * saved as f64 / run.original_tokens.max(1) as f64;
            for header in savings_headers(
                run.original_tokens,
                run.compressed_tokens,
                pct,
                ByteHeuristicEstimator.info().backend,
                &request_id,
            ) {
                response.add_header(header);
            }
            let format = match observation_route {
                Some(AdapterFormat::AnthropicMessages) => "anthropic_json",
                Some(AdapterFormat::GeminiGenerateContent) => "gemini_json",
                _ => "openai_json",
            };
            for (name, value) in [
                ("X-TokenFold-Status", "compressed"),
                ("X-TokenFold-Applied", run.applied()),
                ("X-TokenFold-Applied-Versions", &run.versions()),
                (
                    "X-TokenFold-Preset",
                    tokenfold_core::pipeline::mode_label(preset),
                ),
                ("X-TokenFold-Format", format),
            ] {
                response.add_header(Header::from_bytes(name, value).unwrap());
            }
        } else if let Some(reason) = unit_passthrough
            && !steered
        {
            response.add_header(Header::from_bytes("X-TokenFold-Status", "passthrough").unwrap());
            skip_reason.get_or_insert(reason);
        }
    }
    response.add_header(feature_digest_header(&feature_digest));
    if let Some(reason) = skip_reason {
        response.add_header(Header::from_bytes("X-TokenFold-Skip-Reason", reason).unwrap());
    }
    (status, response)
}

// The caller verified a nonempty, unambiguous Messages object without cache controls.
// Append before its closing brace to preserve every caller byte and existing prefix.
fn add_automatic_cache(body: &[u8], limit: usize) -> Option<Vec<u8>> {
    const FIELD: &[u8] = br#","cache_control":{"type":"ephemeral"}"#;
    let size = body.len().checked_add(FIELD.len())?;
    if size > limit {
        return None;
    }
    let end = body.trim_ascii_end().strip_suffix(b"}")?.len();
    let mut result = Vec::with_capacity(size);
    result.extend_from_slice(&body[..end]);
    result.extend_from_slice(FIELD);
    result.extend_from_slice(&body[end..]);
    Some(result)
}

#[cfg(test)]
fn panic_if_injected(config: &ProxyConfig) {
    if config.panic_next_compression.swap(false, Ordering::Relaxed) {
        panic!("private panic payload used by the worker test");
    }
}

/// Builds the per-attempt measurement for a forwarded request. `local_transform_micros`
/// includes local compression admission even when the deadline prevents an optional rewrite.
///
/// `observation` is `Some` only when the tool-result adapter rewrote this request. The observation
/// path produces no `CompressionReport` (it compresses inner result strings, not one payload), so
/// without this the attempt would report no policy revision and no local counts at all — an
/// observation run would be indistinguishable in accounting from a pure passthrough.
fn measurement_spec(
    request_id: &str,
    headers: &[Header],
    model: Option<&str>,
    report: Option<&CompressionReport>,
    transform_micros: Option<u64>,
    observation: Option<&ObservationRun>,
) -> MeasurementSpec {
    let mut spec = MeasurementSpec::new(request_id);
    // The session id is caller-supplied and hashed before it is recorded; the raw value never
    // reaches a log line, and `x-tokenfold-*` headers are never forwarded upstream.
    spec.session_id = header_value(headers, "x-tokenfold-session-id").map(opaque_id);
    spec.auth_kind = Some(provider_auth_kind(headers));
    spec.model = model
        .filter(|model| metadata_is_safe(model))
        .map(resolve_model);
    spec.estimator = report.map(|report| report.estimator.clone());
    if let Some(run) = observation {
        // The route does not expose its verified envelope counts here; report only the
        // explicitly labeled whole-body byte heuristic, never the raw bytes as tokens.
        spec.policy_revision = Some(if run.compacted_tools || !run.stabilization.is_empty() {
            run.versions()
        } else {
            format!(
                "observation:{}:min_content_bytes={}",
                run.revision.unwrap_or_default(),
                run.min_content_tokens
            )
        });
        spec.estimator = Some(ByteHeuristicEstimator.info());
        spec.local_before_tokens = Some(run.original_tokens);
        spec.local_after_tokens = Some(run.compressed_tokens);
    } else {
        spec.policy_revision = report
            .map(applied_versions)
            .filter(|versions| !versions.is_empty())
            .map(|versions| versions.join(","));
        spec.local_before_tokens = report.map(|report| report.original_tokens);
        spec.local_after_tokens = report.map(|report| report.compressed_tokens);
    }
    spec.local_transform_micros = transform_micros;
    spec
}

fn provider_auth_kind(headers: &[Header]) -> AuthKind {
    let mut kinds = headers.iter().filter_map(|header| {
        if header.field.equiv("Authorization") {
            let scheme = header.value.as_str().split_ascii_whitespace().next();
            Some(match scheme {
                Some(s) if s.eq_ignore_ascii_case("Bearer") => AuthKind::Bearer,
                Some(s) if s.eq_ignore_ascii_case("Basic") => AuthKind::Basic,
                _ => AuthKind::Other,
            })
        } else if ["X-Api-Key", "Api-Key", "X-Goog-Api-Key"]
            .iter()
            .any(|name| header.field.equiv(name))
        {
            Some(AuthKind::ApiKey)
        } else {
            None
        }
    });
    match (kinds.next(), kinds.next()) {
        (_, Some(_)) => AuthKind::Multiple,
        (first, None) => first.unwrap_or(AuthKind::None),
    }
}

/// What one observation pass did, kept only long enough to label its measurement event.
///
/// Separate from [`ObservationPolicy`] on purpose: the policy is the operator's configuration and
/// is identical for every request, while this is a per-attempt fact.
struct ObservationRun {
    revision: Option<&'static str>,
    compacted_tools: bool,
    stabilization: Vec<&'static str>,
    min_content_tokens: usize,
    original_tokens: usize,
    compressed_tokens: usize,
}

impl ObservationRun {
    fn applied(&self) -> &'static str {
        if !self.stabilization.is_empty() {
            return if self.revision.is_some() {
                "observation,stabilize"
            } else {
                "stabilize"
            };
        }
        match (self.revision, self.compacted_tools) {
            (Some(_), true) => "observation,tool_schema_compaction",
            (None, true) => "tool_schema_compaction",
            _ => "observation",
        }
    }

    fn versions(&self) -> String {
        let mut versions = self
            .revision
            .map(|r| format!("observation@{r}"))
            .into_iter()
            .collect::<Vec<_>>();
        if !self.stabilization.is_empty() {
            versions.push("stabilize@1.0.0".into());
        }
        if self.compacted_tools {
            versions.push("tool_schema_compaction@1.0.0".into());
        }
        versions.join(",")
    }
}

/// Writes the one terminal event per attempt as a single JSON line on stderr, beside the access
/// log. Counters, IDs and revisions only: never payload text, headers, or credentials.
fn log_event(event: &MeasurementEvent, attempts: Option<&Mutex<Vec<MeasurementEvent>>>) {
    if let Some(attempts) = attempts {
        attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.clone());
    }
    if let Ok(line) = format_event_line(event) {
        eprintln!("{line}");
    }
}

fn metadata_is_safe(value: &str) -> bool {
    value.len() <= 128 && !contains_secret(value.as_bytes())
}

struct ProxyLedgerAttempt {
    store: LedgerStore,
    record: LedgerRecord,
    event: Arc<Mutex<Option<MeasurementEvent>>>,
}

struct ResponseAccounting<'a> {
    spend: Option<crate::spend::Permit<'a>>,
    project_hash: Option<String>,
    dispatched: bool,
    ledger: Option<ProxyLedgerAttempt>,
    // Bounded by the retry and retrieval hop limits. Disk writes must not consume the
    // upstream retry budget or interrupt delivery of the response body.
    attempts: Option<Arc<Mutex<Vec<MeasurementEvent>>>>,
    trace_key: Option<String>,
    receipt: Option<Receipt>,
    snapshot: Option<Vec<u8>>,
}

impl ProxyLedgerAttempt {
    // Persist after response handling, so compaction cannot delay this client.
    fn publish(mut self, attempts: Option<&Mutex<Vec<MeasurementEvent>>>) {
        let event = self.event.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(event) = event {
            if event.completion == CompletionState::Completed {
                self.record.provider_usage = event.provider_usage;
            }
            if self.store.append(&self.record).is_err() {
                eprintln!("analytics: could not append proxy ledger row");
            }
            log_event(&event, attempts);
        }
    }
}

fn terminal_sink(
    ledger: Option<&ProxyLedgerAttempt>,
    attempts: Option<&Arc<Mutex<Vec<MeasurementEvent>>>>,
) -> EventSink {
    match ledger {
        Some(ledger) => {
            let pending = Arc::clone(&ledger.event);
            Box::new(move |event| *pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(event))
        }
        None => {
            let attempts = attempts.cloned();
            Box::new(move |event| log_event(&event, attempts.as_deref()))
        }
    }
}

fn buffered_tool_response(
    response: &mut ureq::http::Response<ureq::Body>,
) -> io::Result<Option<Vec<u8>>> {
    let headers = response.headers();
    if response.status().as_u16() != 200
        || headers.contains_key("content-encoding")
        || headers.contains_key("content-range")
        || headers.get_all("content-type").iter().count() != 1
        || !headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
    {
        return Ok(None);
    }
    let Some(len) = response
        .body()
        .content_length()
        .filter(|n| *n <= MAX_BUFFERED_RESPONSE_BYTES as u64)
    else {
        return Ok(None);
    };
    let mut bytes = Vec::with_capacity(len as usize);
    response
        .body_mut()
        .as_reader()
        .take(len + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(bytes))
}

fn forward_with_retries(
    config: &ProxyConfig,
    uri: Uri,
    method: &Method,
    headers: &[Header],
    body: &[u8],
    accounting: (&mut MeasurementSpec, Option<&Mutex<Vec<MeasurementEvent>>>),
    (direct, deadline): (bool, Option<Instant>),
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let (spec, attempts) = accounting;
    const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);
    // The native connector may round a TCP attempt up to 10 ms.
    const MIN_RETRY_BUDGET: Duration = Duration::from_millis(10);
    let agent = &config.upstream_agent;
    let remaining = || deadline?.checked_duration_since(Instant::now());
    let mut result = send_upstream(agent, uri.clone(), method, headers, body, deadline, direct);

    for _ in 0..config.retry_max_attempts {
        let (delay, previous_status, completion) = match &result {
            Ok(response) if matches!(response.status().as_u16(), 429 | 529) => {
                let Some(delay) =
                    crate::upstream::retry_after(response.headers(), SystemTime::now())
                else {
                    break;
                };
                let completion =
                    if *method == Method::Head || response.body().content_length() == Some(0) {
                        CompletionState::Completed
                    } else {
                        CompletionState::Cancelled
                    };
                (delay, Some(response.status().as_u16()), completion)
            }
            Err(error) if crate::upstream::retryable_connect_error(error) => {
                let completion = if crate::upstream::timed_out(error) {
                    CompletionState::TimedOut
                } else {
                    CompletionState::Failed
                };
                (crate::upstream::RETRY_BACKOFF, None, completion)
            }
            _ => break,
        };
        if delay > MAX_RETRY_WAIT
            || remaining().is_none_or(|budget| delay.saturating_add(MIN_RETRY_BUDGET) > budget)
        {
            break;
        }
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        // Keep the intermediate event separate from the client's single analytics row.
        let mut event = spec.finish(completion, None, UsageDisposition::Absent);
        event.upstream_status = previous_status;
        if remaining().is_none_or(|budget| budget < MIN_RETRY_BUDGET) {
            break;
        }
        drop(result);
        spec.attempt += 1;
        spec.local_transform_micros = None; // reuse the admitted bytes without re-compressing
        result = send_upstream(agent, uri.clone(), method, headers, body, deadline, direct);
        log_event(&event, attempts);
    }
    result
}

fn send_upstream(
    agent: &ureq::Agent,
    url: Uri,
    method: &Method,
    headers: &[Header],
    body: &[u8],
    deadline: Option<Instant>,
    direct: bool,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    match method {
        Method::Post => upstream_request(agent.post(url), headers, deadline, direct).send(body),
        Method::Put => upstream_request(agent.put(url), headers, deadline, direct).send(body),
        Method::Patch => upstream_request(agent.patch(url), headers, deadline, direct).send(body),
        Method::Delete if !body.is_empty() => {
            upstream_request(agent.delete(url), headers, deadline, direct)
                .force_send_body()
                .send(body)
        }
        Method::Delete => upstream_request(agent.delete(url), headers, deadline, direct).call(),
        Method::Head => upstream_request(agent.head(url), headers, deadline, direct).call(),
        Method::Options => upstream_request(agent.options(url), headers, deadline, direct).call(),
        _ => upstream_request(agent.get(url), headers, deadline, direct).call(),
    }
}

fn upstream_request<B>(
    mut builder: ureq::RequestBuilder<B>,
    headers: &[Header],
    deadline: Option<Instant>,
    direct: bool,
) -> ureq::RequestBuilder<B> {
    for header in headers {
        let name = header.field.as_str().as_str();
        let lower = name.to_ascii_lowercase();
        if should_forward_header(name)
            // The inbound server has already completed any Expect handshake.
            && !matches!(lower.as_str(), "accept-encoding" | "expect" | "forwarded")
            && !lower.starts_with("x-forwarded-")
        {
            builder = builder.header(name, header.value.as_str());
        }
    }
    if direct || deadline.is_some() {
        let mut request = builder.config();
        if direct {
            request = request.proxy(None);
        }
        if let Some(deadline) = deadline {
            request =
                request.timeout_global(Some(deadline.saturating_duration_since(Instant::now())));
        }
        builder = request.build();
    }
    builder
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResponseMode {
    Standard,
    Head,
    TokenCount,
    GeminiUsage,
    AnthropicClientUsage { saved: u64, allow_stream: bool },
}

fn context_error_headers(headers: &ureq::http::HeaderMap) -> bool {
    let mut types = headers.get_all("content-type").iter();
    types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        && types.next().is_none()
        && !headers
            .get_all("content-encoding")
            .iter()
            .any(|value| value.to_str().map_or(true, has_content_coding))
}

fn build_upstream_response(
    response: ureq::http::Response<ureq::Body>,
    report: Option<&CompressionReport>,
    request_id: &str,
    spec: MeasurementSpec,
    sink: EventSink,
    (mode, cache): (ResponseMode, Option<crate::response_cache::Lookup<'_>>),
    probe: Option<crate::context_limit::Probe>,
) -> (u16, Response<BodyReader>) {
    let (parts, body) = response.into_parts();
    let content_length = body
        .content_length()
        .and_then(|len| usize::try_from(len).ok());
    let body =
        crate::context_limit::observe(crate::upstream::body_reader(body), content_length, probe);
    build_response_from_reader(
        parts,
        (body, content_length),
        report,
        request_id,
        spec,
        sink,
        (mode, cache),
    )
}

fn build_response_from_reader(
    parts: ureq::http::response::Parts,
    (body, content_length): (impl Read + 'static, Option<usize>),
    report: Option<&CompressionReport>,
    request_id: &str,
    mut spec: MeasurementSpec,
    sink: EventSink,
    (mode, cache): (ResponseMode, Option<crate::response_cache::Lookup<'_>>),
) -> (u16, Response<BodyReader>) {
    let status = parts.status.as_u16();
    spec.upstream_status = Some(status);
    let is_success = (200..300).contains(&status);
    let content_type = parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_streaming = content_type.contains("text/event-stream")
        || content_length.is_none_or(|len| len > MAX_BUFFERED_RESPONSE_BYTES);
    let encoded = parts
        .headers
        .get_all("content-encoding")
        .iter()
        .any(|value| value.to_str().map_or(true, has_content_coding));
    let projection = match mode {
        ResponseMode::AnthropicClientUsage {
            saved,
            allow_stream,
        } if status == 200
            && !encoded
            && (!is_streaming || allow_stream)
            && parts.headers.get_all("content-type").iter().count() == 1
            && ![
                "content-range",
                "etag",
                "digest",
                "content-digest",
                "repr-digest",
                "content-md5",
                "signature",
                "signature-input",
                "trailer",
            ]
            .iter()
            .any(|name| parts.headers.contains_key(*name)) =>
        {
            Some(saved)
        }
        _ => None,
    };
    let media_type = content_type.split(';').next().unwrap_or("").trim();

    let mut out_headers: Vec<Header> = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            let name = name.as_str();
            if !should_forward_header(name) {
                return None;
            }
            let value = value.to_str().ok()?;
            Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
        })
        .collect();
    if is_success && let Some(report) = report {
        out_headers.extend(report_headers(report, request_id));
    }

    if mode == ResponseMode::Head || matches!(status, 100..=199 | 204 | 304) {
        // These responses end at the headers regardless of what Content-Length advertises.
        sink(spec.finish(CompletionState::Completed, None, UsageDisposition::Absent));
        let content_length = if status >= 200 && status != 204 {
            let mut lengths = parts.headers.get_all("content-length").iter();
            lengths
                .next()
                .filter(|_| lengths.next().is_none())
                .and_then(|value| value.to_str().ok()?.parse().ok())
        } else {
            Some(0)
        };
        return (
            status,
            Response::new(
                StatusCode(status),
                out_headers,
                Box::new(std::io::empty()) as BodyReader,
                content_length,
                None,
            )
            .with_chunked_threshold(usize::MAX),
        );
    }
    // Forward every byte while measuring the stream without changing its framing.
    let measured = MeasurementReader::new(body, spec, sink);
    let mut measured: BodyReader = Box::new(if encoded || mode == ResponseMode::TokenCount {
        measured.without_usage_scan()
    } else if mode == ResponseMode::GeminiUsage {
        if is_success
            && parts.headers.get_all("content-type").iter().count() == 1
            && matches!(media_type, "application/json" | "text/event-stream")
        {
            measured.with_gemini_usage(media_type == "text/event-stream")
        } else {
            measured.without_usage_scan()
        }
    } else {
        measured
    });
    if is_streaming {
        let mut content_length = content_length;
        if media_type == "text/event-stream"
            && let Some(saved) = projection
        {
            // Measure the original provider bytes; only the client receives the projection.
            measured = Box::new(crate::client_usage::Stream::new(measured, saved));
            out_headers.push(crate::client_usage::header());
            content_length = None;
        }
        (
            status,
            Response::new(
                StatusCode(status),
                out_headers,
                measured,
                content_length,
                None,
            )
            .with_chunked_threshold(usize::MAX),
        )
    } else {
        let mut buf = Vec::new();
        if let Err(error) = measured.read_to_end(&mut buf) {
            let status = if error.kind() == std::io::ErrorKind::TimedOut {
                504
            } else {
                502
            };
            return error_response(status, "upstream response body incomplete");
        }
        if status == 200
            && !encoded
            && projection.is_none()
            && content_length == Some(buf.len())
            && let Some(cache) = cache
        {
            cache.store(&parts.headers, &buf);
        }
        if media_type == "application/json"
            && let Some(saved) = projection
            && crate::client_usage::project(&mut buf, saved)
        {
            out_headers.push(crate::client_usage::header());
        }
        let len = buf.len();
        (
            status,
            Response::new(
                StatusCode(status),
                out_headers,
                Box::new(Cursor::new(buf)) as BodyReader,
                Some(len),
                None,
            ),
        )
    }
}

// ---- /v1/retrieve, /v1/retrieve/{hash}, /v1/retrieve/stats ----

/// `X-TokenFold-Retrieve-Store` selects the namespace to look a bare `hash` up under (a marker
/// carries its own namespace); falls back to `"default"`, the same fallback
/// `CompressionPolicyBuilder::build` uses when nothing sets `retrieval_namespace`.
fn retrieval_namespace_header(headers: &[Header]) -> String {
    header_value(headers, "x-tokenfold-retrieve-store")
        .map(str::to_string)
        .unwrap_or_else(|| "default".to_string())
}

/// Precedence when more than one of `marker`/`hash`/`report_ref` is given: `marker` (it carries
/// its own namespace), then `hash`, then `report_ref` — same precedence as the MCP
/// `tokenfold_retrieve` tool (see `tokenfold_adapters::mcp::run_retrieve`).
fn resolve_retrieve_reference(
    value: &Value,
    default_namespace: &str,
) -> Result<(String, String), String> {
    let marker = value.get("marker").and_then(Value::as_str);
    let hash = value.get("hash").and_then(Value::as_str);
    let report_ref = value.get("report_ref").and_then(Value::as_str);

    if let Some(marker) = marker {
        let reference = parse_retrieval_reference(marker).map_err(|error| error.to_string())?;
        let namespace = reference
            .namespace
            .unwrap_or_else(|| default_namespace.to_string());
        return Ok((reference.hash, namespace));
    }
    if let Some(hash) = hash {
        let reference = parse_retrieval_reference(hash).map_err(|error| error.to_string())?;
        return Ok((reference.hash, default_namespace.to_string()));
    }
    if report_ref.is_some() {
        // `RetrievalReport` (tokenfold_core::report) carries no per-entry content hash, so a
        // report reference alone can never be resolved to a stored hash in the current schema —
        // same limitation the CLI's `tokenfold retrieve <report-path>` already reports.
        return Err(
            "report_ref resolution is not implemented: RetrievalReport carries no per-entry \
             content hash in the current schema; retrieve by `hash` or `marker` instead"
                .to_string(),
        );
    }
    Err("exactly one of `marker`, `hash`, or `report_ref` is required".to_string())
}

/// `source` is honestly `"proxy_store"`: this is the proxy's own retrieval store, not the MCP
/// server's. `found` is `200`; `missing`/`expired` are non-200 (`404`/`410`) so a caller never
/// has to inspect the body to tell success from absence.
fn retrieve_response(
    activity: &RetrievalActivity,
    outcome: RetrievalOutcome<RetrievedOriginal>,
) -> (u16, Response<BodyReader>) {
    activity.record_outcome(&outcome);
    match outcome {
        RetrievalOutcome::Found(entry) => json_response(
            200,
            &json!({
                "status": "found",
                "source": "proxy_store",
                "content": String::from_utf8_lossy(&entry.bytes).into_owned(),
                "strategies": entry.strategies,
            }),
        ),
        RetrievalOutcome::Missing => {
            json_response(404, &json!({"status": "missing", "source": "proxy_store"}))
        }
        RetrievalOutcome::Expired => {
            json_response(410, &json!({"status": "expired", "source": "proxy_store"}))
        }
        // `unauthorized` is 403 and deliberately says nothing about whether the hash exists:
        // a 404 here would turn the status code into an existence oracle for a namespace the
        // caller may not read.
        RetrievalOutcome::Unauthorized => json_response(
            403,
            &json!({"status": "unauthorized", "source": "proxy_store"}),
        ),
        // `over_budget` reports the whole-entry size and the limit, which is the caller's own
        // budget rather than privileged information, and lets it retry with a larger allowance.
        RetrievalOutcome::OverBudget { bytes, limit_bytes } => json_response(
            413,
            &json!({
                "status": "over_budget",
                "source": "proxy_store",
                "bytes": bytes,
                "limit_bytes": limit_bytes,
            }),
        ),
    }
}

fn handle_retrieve_post(
    config: &ProxyConfig,
    headers: &[Header],
    body: &[u8],
) -> (u16, Response<BodyReader>) {
    let value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return error_response(400, &format!("invalid JSON body: {e}")),
    };
    let default_namespace = retrieval_namespace_header(headers);
    let (hash, namespace) = match resolve_retrieve_reference(&value, &default_namespace) {
        Ok(pair) => pair,
        Err(message) => return error_response(400, &message),
    };
    let query = match value.get("query") {
        None | Some(Value::Null) => None,
        Some(Value::String(query)) => match RetrievalQuery::new(query) {
            Ok(query) => Some(query),
            Err(error) => return error_response(400, &error.to_string()),
        },
        Some(_) => return error_response(400, "invalid retrieval query"),
    };
    retrieve_response(
        &config.retrieval_activity,
        config
            .retrieval_store
            .retrieve_with_metadata_authorized(
                &hash,
                &namespace,
                &authorized_namespaces_from_env(),
                max_restore_bytes_from_env(),
            )
            .filtered_by(query.as_ref()),
    )
}

fn handle_retrieve_get(
    config: &ProxyConfig,
    headers: &[Header],
    path: &str,
    url: &str,
) -> (u16, Response<BodyReader>) {
    let hash = path.trim_start_matches("/v1/retrieve/");
    let hash = match parse_retrieval_reference(hash) {
        Ok(reference) => reference.hash,
        Err(error) => return error_response(400, &error.to_string()),
    };
    let namespace = retrieval_namespace_header(headers);
    let query = match retrieval_url_query(url) {
        Ok(value) => value,
        Err(error) => return error_response(400, &error),
    };
    retrieve_response(
        &config.retrieval_activity,
        config
            .retrieval_store
            .retrieve_with_metadata_authorized(
                &hash,
                &namespace,
                &authorized_namespaces_from_env(),
                max_restore_bytes_from_env(),
            )
            .filtered_by(query.as_ref()),
    )
}

fn retrieval_url_query(url: &str) -> Result<Option<RetrievalQuery>, String> {
    let mut query = None;
    if let Some((_, params)) = url.split_once('?') {
        for pair in params.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode_query_component(key).ok_or("invalid retrieval query parameter")?;
            if key != "query" {
                continue;
            }
            if query.is_some() {
                return Err("retrieval query may only be supplied once".into());
            }
            let value = decode_query_component(value).ok_or("invalid retrieval query encoding")?;
            query = Some(RetrievalQuery::new(&value).map_err(|error| error.to_string())?);
        }
    }
    Ok(query)
}

fn decode_query_component(input: &str) -> Option<String> {
    let mut bytes = input.bytes();
    let mut decoded = Vec::with_capacity(input.len());
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'+' => b' ',
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                ((high << 4) | low) as u8
            }
            _ => byte,
        });
    }
    String::from_utf8(decoded).ok()
}

/// The namespaces this proxy may retrieve from, from
/// `TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES` (comma-separated).
///
/// Unset or empty means unrestricted, preserving the pre-EP-05 behavior for every existing
/// deployment. Same environment channel as the MCP server, so one host configures both.
fn authorized_namespaces_from_env() -> Vec<String> {
    std::env::var("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

/// The per-retrieval restored-context byte budget, from `TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES`.
/// Unset or unparseable means unbounded, so a typo cannot take retrieval offline.
fn max_restore_bytes_from_env() -> Option<usize> {
    std::env::var("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
}

/// Combine ledger marker counts with the instance-local outcomes, not a store inventory.
fn handle_retrieve_stats(config: &ProxyConfig) -> (u16, Response<BodyReader>) {
    let summary = stats::aggregate(&ledger_records(config).ok().flatten().unwrap_or_default());
    json_response(
        200,
        &json!({
            "schema_version": stats::SCHEMA_VERSION,
            "retrieval": config.retrieval_activity.with_markers(summary.retrieval.markers),
        }),
    )
}

fn forwarding_mode(config: &ProxyConfig) -> &'static str {
    if !config.compress {
        "passthrough"
    } else if config.observe {
        "observe"
    } else {
        "compress"
    }
}

// Only effective runtime settings with fixed vocabularies or numeric values. No argv or paths.
fn dashboard_settings(config: &ProxyConfig) -> Value {
    json!({
        "mode": forwarding_mode(config),
        "preset": config.preset,
        "representation": config.representation,
        "workers": config.workers,
        "queue_capacity": config.queue_capacity,
        "max_body_bytes": config.max_body_bytes,
        "max_compress_bytes": config.max_compress_bytes,
        "retry_max_attempts": config.retry_max_attempts,
        "deadline_ms": config.deadline_ms,
        "target_tokens": config.target_tokens,
        "analytics_enabled": config.analytics.enabled,
    })
}

fn dashboard_response(config: &ProxyConfig, path: &str) -> (u16, Response<BodyReader>) {
    let (status, mut response) = match path {
        "/config" => json_response(200, &dashboard_settings(config)),
        "/dashboard/style.css" => {
            let (status, mut response) = text_response(200, include_str!("dashboard.css"));
            response
                .add_header(Header::from_bytes("Content-Type", "text/css; charset=utf-8").unwrap());
            (status, response)
        }
        _ => {
            let savings = match ledger_records(config) {
                Ok(Some(rows)) => {
                    let totals = stats::savings_totals(&rows);
                    format!(
                        "<strong>{}</strong> tokens saved<p>{} requests · {} original tokens · {} after compression</p>",
                        totals.saved_tokens,
                        totals.requests,
                        totals.raw_tokens,
                        totals.compressed_tokens
                    )
                }
                Ok(None) => "Analytics disabled. No ledger was read.".into(),
                Err(_) => "Ledger unavailable. Savings cannot be calculated.".into(),
            };
            let process = config.metrics.process();
            let mut settings = String::new();
            for (key, value) in dashboard_settings(config).as_object().unwrap() {
                let text = match value {
                    Value::Null => "Not set".into(),
                    Value::String(label) => label.clone(),
                    _ => value.to_string(),
                };
                settings.push_str(&format!(
                    "<div><dt>{}</dt><dd>{}</dd></div>",
                    key.replace('_', " "),
                    text
                ));
            }
            let html = format!(
                include_str!("dashboard.html"),
                uptime = config.started_at.elapsed().as_secs(),
                processed = process["requests_processed"],
                refused = process["refused_locally"],
                limited = process["upstream_429"],
                queue = process["queue_rejected"],
                savings = savings,
                settings = settings
            );
            let (status, mut response) = text_response(200, &html);
            response.add_header(
                Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap(),
            );
            response.add_header(Header::from_bytes("Content-Security-Policy",
                "default-src 'none'; style-src 'self'; img-src data:; base-uri 'none'; frame-ancestors 'none'; form-action 'none'").unwrap());
            response.add_header(Header::from_bytes("Referrer-Policy", "no-referrer").unwrap());
            (status, response)
        }
    };
    response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
    response.add_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap());
    (status, response)
}

// ---- /stats ----

fn ledger_records(config: &ProxyConfig) -> Result<Option<Vec<LedgerRecord>>, TokenFoldError> {
    config
        .analytics
        .store()
        .map(|store| store.read_all())
        .transpose()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, val) = pair.split_once('=')?;
        (key == name).then(|| val.to_string())
    })
}

fn handle_stats_reset(config: &ProxyConfig, body: &[u8]) -> (u16, Response<BodyReader>) {
    if body.len() > 128
        || tokenfold_core::safety::parse_unambiguous_json(body).ok()
            != Some(json!({"confirm": true}))
    {
        return error_response(400, "stats reset requires explicit confirmation");
    }
    let Some(store) = config.analytics.store() else {
        return error_response(403, "stats reset requires local analytics");
    };
    match config.turns.reset_ledger(&store) {
        Some(removed) => json_response(200, &json!({"removed": removed})),
        None => error_response(409, "could not safely reset the local ledger"),
    }
}

fn handle_stats_history(config: &ProxyConfig, url: &str) -> (u16, Response<BodyReader>) {
    let since = match url.split_once('?') {
        None | Some((_, "")) => "30d",
        Some((_, query)) => query.strip_prefix("since=").unwrap_or(""),
    };
    let Ok(seconds) = stats::parse_duration_secs(since) else {
        return error_response(400, "expected a single since duration");
    };
    let rows = match ledger_records(config) {
        Ok(Some(rows)) => rows,
        Ok(None) => return json_response(200, &json!([])),
        Err(_) => return error_response(500, "could not read analytics ledger"),
    };
    let recent = stats::filter_since(&rows, stats::now_unix(), seconds);
    json_response(200, &json!(stats::bucket(&recent)))
}

fn handle_stats(
    config: &ProxyConfig,
    queue: &Queue<Job>,
    url: &str,
    loopback: bool,
) -> (u16, Response<BodyReader>) {
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let scope = query_param(query, "scope");
    let window = query_param(query, "window");

    let (all, ledger_status) = match ledger_records(config) {
        Ok(Some(rows)) => (rows, "available"),
        Ok(None) => (Vec::new(), "disabled"),
        Err(_) => (Vec::new(), "unavailable"),
    };
    let filtered;
    let records = match &window {
        Some(w) => match tokenfold_core::stats::parse_duration_secs(w) {
            Ok(secs) => {
                filtered = stats::filter_since(&all, stats::now_unix(), secs);
                &filtered
            }
            Err(e) => return error_response(400, &e.to_string()),
        },
        None => &all,
    };

    let mut summary = stats::aggregate(records);
    if scope.is_none() && window.is_none() {
        summary.retrieval = config
            .retrieval_activity
            .with_markers(summary.retrieval.markers);
    }
    if let Some(scope) = scope {
        summary.scope = scope;
    }
    if let Some(window) = window {
        summary.window = window;
    }
    let mut value = serde_json::to_value(&summary).unwrap_or_default();
    value["feature_digest"] = host_feature_digest(config).into();
    if loopback {
        value["quota"] = config.quota.summary(Instant::now());
        if let Some(budget) = &config.spend_budget {
            value["spend_budget"] = budget.summary();
        }
        value["process"] = config.metrics.process();
        value["process"]["queue_depth"] = queue.depth().into();
        value["ledger_status"] = ledger_status.into();
        value["lifetime"] = json!(stats::savings_totals(&all));
        value["by_model"] = json!(stats::breakdown(records, stats::Breakdown::Model));
        value["by_client"] = json!(stats::breakdown(records, stats::Breakdown::Client));
    }
    let (status, mut response) = json_response(200, &value);
    if loopback {
        response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
    }
    (status, response)
}

// ---- shared response/report helpers ----

fn feature_digest_header(digest: &str) -> Header {
    Header::from_bytes("X-TokenFold-Feature-Digest", digest)
        .expect("a feature digest is safe ASCII")
}

fn json_response(status: u16, value: &Value) -> (u16, Response<BodyReader>) {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let len = bytes.len();
    let headers = vec![Header::from_bytes("Content-Type", "application/json").unwrap()];
    (
        status,
        Response::new(
            StatusCode(status),
            headers,
            Box::new(Cursor::new(bytes)) as BodyReader,
            Some(len),
            None,
        ),
    )
}

fn text_response(status: u16, body: &str) -> (u16, Response<BodyReader>) {
    let bytes = body.as_bytes().to_vec();
    let len = bytes.len();
    (
        status,
        Response::new(
            StatusCode(status),
            vec![],
            Box::new(Cursor::new(bytes)) as BodyReader,
            Some(len),
            None,
        ),
    )
}

pub(crate) fn error_response(status: u16, message: &str) -> (u16, Response<BodyReader>) {
    json_response(status, &json!({"error": message}))
}

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generates a `tc-<8 hex>` request id (no dependency on `rand`: a monotonic counter mixed with
/// wall-clock nanos is unique enough for log correlation, which is all this is used for).
fn generate_request_id() -> String {
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let counter = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "tc-{:08x}",
        (seed ^ counter.wrapping_mul(0x9E37_79B9)) as u32
    )
}

fn request_id_for(client_supplied: Option<&str>) -> String {
    client_supplied
        .map(|id| {
            if metadata_is_safe(id) {
                id.to_owned()
            } else {
                format!("tc-{}", opaque_id(id))
            }
        })
        .unwrap_or_else(generate_request_id)
}

/// `id@version` for each transform that actually ran, in report order. Doubles as the attempt's
/// policy revision in the measurement event and as the `X-TokenFold-Applied-Versions` header, so
/// the two can never drift apart.
fn applied_versions(report: &CompressionReport) -> Vec<String> {
    report
        .transforms
        .iter()
        .filter(|t| t.status == TransformStatus::Applied)
        .map(|t| format!("{}@{}", t.id, t.version))
        .collect()
}

fn report_headers(report: &CompressionReport, request_id: &str) -> Vec<Header> {
    let applied: Vec<&str> = report
        .transforms
        .iter()
        .filter(|t| t.status == TransformStatus::Applied)
        .map(|t| t.id.as_str())
        .collect();
    let applied_versions = applied_versions(report);
    let estimator = match &report.estimator.model {
        Some(model) => format!("{}:{model}", report.estimator.backend),
        None => report.estimator.backend.clone(),
    };

    let mut headers = savings_headers(
        report.original_tokens,
        report.compressed_tokens,
        report.savings_pct,
        estimator,
        request_id,
    );
    headers.extend(
        [
            (
                "X-TokenFold-Status",
                status_label(&report.status).to_string(),
            ),
            ("X-TokenFold-Applied", applied.join(",")),
            ("X-TokenFold-Applied-Versions", applied_versions.join(",")),
            ("X-TokenFold-Preset", report.preset.clone()),
            ("X-TokenFold-Format", report.format.clone()),
        ]
        .into_iter()
        .filter_map(|(name, value)| Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()),
    );
    headers
}

fn savings_headers(
    before: usize,
    after: usize,
    pct: f64,
    estimator: String,
    request_id: &str,
) -> Vec<Header> {
    [
        ("X-TokenFold-Original-Tokens", before.to_string()),
        ("X-TokenFold-Compressed-Tokens", after.to_string()),
        ("X-TokenFold-Savings-Pct", format!("{pct:.1}")),
        ("X-TokenFold-Estimator", estimator),
        ("X-TokenFold-Request-Id", request_id.to_string()),
    ]
    .into_iter()
    .filter_map(|(name, value)| Header::from_bytes(name, value).ok())
    .collect()
}

fn status_label(status: &Status) -> &'static str {
    match status {
        Status::Compressed => "compressed",
        Status::Passthrough => "passthrough",
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn claude_cloud_checks_one_provider_credential_and_exact_endpoint() {
        let key = Header::from_bytes("X-Api-Key", "fixture").unwrap();
        let bearer = Header::from_bytes("Authorization", "Bearer fixture").unwrap();
        assert!(launcher_auth(true, std::slice::from_ref(&key)));
        assert!(!launcher_auth(false, std::slice::from_ref(&key)));
        for backend in ["foundry", "vertex"] {
            assert!(launcher_auth(
                backend == "foundry",
                std::slice::from_ref(&bearer)
            ));
            for headers in [
                vec![],
                vec![Header::from_bytes("Authorization", "Bearer   ").unwrap()],
                vec![bearer.clone(), bearer.clone()],
                vec![key.clone(), bearer.clone()],
                vec![key.clone(), key.clone()],
            ] {
                assert!(!launcher_auth(backend == "foundry", &headers));
            }
        }
        let foundry = |target: &str| claude_cloud_path("foundry", None, &target.parse().unwrap());
        assert!(foundry("/anthropic/v1/messages?beta=true"));
        assert!(foundry("/anthropic/v1/messages/count_tokens"));
        assert!(!foundry("/v1/messages"));
        assert!(!foundry("/anthropic/v1/messages?key=fixture"));
        let prefix = "/v1/projects/my-project/locations/us-east5/publishers/anthropic/models/";
        let vertex = |suffix: &str| {
            claude_cloud_path(
                "vertex",
                Some(prefix),
                &format!("{prefix}{suffix}").parse().unwrap(),
            )
        };
        assert!(vertex("claude-sonnet-4-6:streamRawPredict"));
        assert!(vertex("claude-3@20240307:rawPredict"));
        assert!(vertex("count-tokens:rawPredict"));
        for invalid in [
            "claude-sonnet:rawPredict?alt=sse",
            "claude-3/extra:rawPredict",
            "claude-3:generateContent",
            "gemini:rawPredict",
            "count-tokens:streamRawPredict",
        ] {
            assert!(!vertex(invalid));
        }
        assert!(!claude_cloud_path(
            "vertex",
            Some(prefix),
            &format!("{prefix}claude-sonnet:rawPredict")
                .replace("my-project", "other-project")
                .parse()
                .unwrap()
        ));
    }

    #[test]
    fn copilot_requires_unique_chat_json_without_raw_or_escaped_secrets() {
        let media = Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap();
        assert!(plain_launcher_json(std::slice::from_ref(&media)));
        assert!(!plain_launcher_json(&[media.clone(), media.clone()]));
        assert!(!plain_launcher_json(&[
            media,
            Header::from_bytes("Content-Encoding", "gzip").unwrap()
        ]));
        assert!(copilot_chat(
            br#"{"model":"test","messages":[{"content":"hi\u0021"}]}"#
        ));
        for body in [
            r#"{"model":"test","messages":[]}"#,
            r#"{"model":"test","messages":[{"content":"a","content":"b"}]}"#,
            r#"{"model":"test","messages":[{"content":"Bearer private"}]}"#,
            r#"{"model":"test","messages":[{"content":"Bear\u0065r private"}]}"#,
        ] {
            assert!(!copilot_chat(body.as_bytes()));
        }
    }

    #[test]
    fn rate_limit_scope_normalizes_credentials_and_rejects_ambiguity() {
        let auth = Header::from_bytes("Authorization", "bearer   private").unwrap();
        let key = Header::from_bytes("X-Goog-Api-Key", "private").unwrap();
        let plain: Uri = "/v1/models".parse().unwrap();
        let query: Uri = "/v1/models?%6Bey=pr%69vate".parse().unwrap();
        let expected = Some(hex_sha256(b"private"));
        assert_eq!(rate_key(std::slice::from_ref(&auth), &plain), expected);
        assert_eq!(rate_key(std::slice::from_ref(&key), &plain), expected);
        assert_eq!(rate_key(&[], &query), expected);
        assert_eq!(rate_key(std::slice::from_ref(&key), &query), None);
        assert_eq!(rate_key(&[auth, key], &plain), None);
        assert_eq!(
            rate_key(&[], &"/?key=a&access_token=b".parse().unwrap()),
            None
        );
        assert_eq!(rate_key(&[], &"/?key=".parse().unwrap()), None);
    }

    #[test]
    fn cache_diagnostics_do_not_change_the_admission_parse() {
        let body = format!(
            r#"{{"messages":[{{"role":"user","content":"{}","cache_control":null,"cache_control":{{"type":"invalid"}}}}]}}"#,
            "text".repeat(4096),
        );
        let polls = Cell::new(0);
        let clock = || {
            polls.set(polls.get() + 1);
            false
        };
        let ordinary = inspect_request_metadata(body.as_bytes(), Some(&clock), None, false)
            .unwrap()
            .unwrap();
        let admission_polls = polls.replace(0);
        let inspected = inspect_request_metadata(body.as_bytes(), Some(&clock), None, true)
            .unwrap()
            .unwrap();
        assert_eq!(ordinary.has_messages, inspected.has_messages);
        assert_eq!(polls.get(), admission_polls, "diagnostics reran admission");
    }

    #[test]
    fn context_limit_learning_isolates_selected_upstream_path_and_rejects_ambiguous_headers() {
        let original: Uri = "https://one.invalid/a/v1/messages".parse().unwrap();
        let auth = Header::from_bytes("Authorization", "Bearer fixture-principal").unwrap();
        let key = context_limit_key(
            std::slice::from_ref(&auth),
            &original,
            "fixture",
            false,
            None,
        );
        assert!(key.is_some());
        let operator = |scope| {
            context_limit_key(
                std::slice::from_ref(&auth),
                &original,
                "fixture",
                false,
                scope,
            )
        };
        assert_ne!(operator(None), operator(Some("first-route-hash")));
        assert_ne!(
            operator(Some("first-route-hash")),
            operator(Some("second-route-hash"))
        );
        for other in [
            "https://two.invalid/a/v1/messages",
            "https://one.invalid/b/v1/messages",
            "https://one.invalid/a/v1/messages?backend=other",
        ] {
            assert_ne!(
                key,
                context_limit_key(
                    std::slice::from_ref(&auth),
                    &other.parse().unwrap(),
                    "fixture",
                    false,
                    None,
                ),
            );
        }
        let beta = Header::from_bytes("Anthropic-Beta", "context-1m-2025-08-07").unwrap();
        assert!(
            context_limit_key(
                &[auth, beta.clone(), beta],
                &original,
                "fixture",
                false,
                None
            )
            .is_none()
        );
        assert!(context_limit_key(&[], &original, "fixture", false, None).is_none());
    }

    #[test]
    fn automatic_lineage_scopes_count_peer_and_rejects_ambiguous_identifiers() {
        let body = br#"{"model":"fixture","messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_0123456789abcdef"}]}]}"#;
        let format = Some(AdapterFormat::AnthropicMessages);
        let metadata = inspect_request_metadata(body, None, format, false)
            .unwrap()
            .unwrap();
        assert_eq!(
            metadata
                .anchor
                .as_ref()
                .map(|(kind, id)| (*kind, id.as_str())),
            Some(("call", "toolu_0123456789abcdef"))
        );
        let duplicate = std::str::from_utf8(body).unwrap().replace(
            r#""model":"fixture""#,
            r#""model":"other","model":"fixture""#,
        );
        let ambiguous = inspect_request_metadata(duplicate.as_bytes(), None, format, false)
            .unwrap()
            .unwrap();
        assert!(ambiguous.anchor.is_none() && ambiguous.has_messages);
        let auth = Header::from_bytes("X-Api-Key", "fixture-api-principal").unwrap();
        let scope_headers = [auth.clone()];
        let scope = lineage_credential_scope(&scope_headers).unwrap();
        let generation = "https://example.invalid/mounted/v1/messages"
            .parse()
            .unwrap();
        let count = "https://example.invalid/mounted/v1/messages/count_tokens"
            .parse()
            .unwrap();
        let route = "https://second.invalid/mounted/v1/messages"
            .parse()
            .unwrap();
        let project = [
            auth.clone(),
            Header::from_bytes("ChatGPT-Account-Id", "fixture-account").unwrap(),
        ];
        let lineage = automatic_lineage(&metadata, &generation, false, scope, None).unwrap();
        assert_eq!(
            automatic_lineage(&metadata, &count, true, scope, None).as_deref(),
            Some(lineage.as_str())
        );
        assert_ne!(
            automatic_lineage(&metadata, &route, false, scope, None).as_deref(),
            Some(lineage.as_str())
        );
        assert_ne!(
            automatic_lineage(
                &metadata,
                &generation,
                false,
                lineage_credential_scope(&project).unwrap(),
                None,
            )
            .as_deref(),
            Some(lineage.as_str())
        );
        assert!(lineage_credential_scope(&[auth.clone(), auth]).is_none());
        assert!(lineage.starts_with("\0lineage:") && !lineage.contains("fixture"));
    }

    #[test]
    fn request_metadata_polls_inside_opaque_fields() {
        let input = format!(
            r#"{{"opaque":"{}","model":"fixture","messages":[{{"role":"user","content":"hi"}}]}}"#,
            "x".repeat(128 * 1024)
        );
        let polls = Cell::new(0);
        assert!(
            request_metadata(
                input.as_bytes(),
                Some(&|| {
                    polls.set(polls.get() + 1);
                    polls.get() >= 12
                })
            )
            .unwrap()
            .is_none(),
            "an expired inspection must not return model or metadata"
        );
        assert!(polls.get() >= 12);
        assert!(request_metadata(b"{", Some(&|| false)).is_err());
        let metadata = request_metadata(input.as_bytes(), Some(&|| false))
            .unwrap()
            .unwrap();
        assert_eq!(metadata.model.as_deref(), Some("fixture"));
        assert!(metadata.has_messages);
        assert!(!metadata.has_responses_input);
    }

    #[test]
    fn a_panic_payload_with_a_panicking_destructor_stays_contained() {
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("private destructor panic used by the worker test");
            }
        }
        assert!(recover_private(|| panic::panic_any(PanicOnDrop)).is_none());
        assert_eq!(recover_private(|| 8), Some(8));
    }

    #[test]
    fn compression_panic_keeps_the_original_and_the_only_worker_alive() {
        let original =
            br#"{ "model": "fixture", "messages": [{ "role": "user", "content": "hi" }] }"#;
        let secret =
            br#"{"messages":[{"role":"user","content":"sk-TESTONLY0123456789abcdefghijkl"}]}"#;
        let redacted = br#"{"messages":[{"role":"user","content":"[REDACTED:api_key]"}]}"#;
        let mask_crosses_fields = br#"{"messages":[{"role":"user","content":"https://viewer:sample"},{"role":"user","content":"other@example.test"}]}"#;
        for (observations, observe) in [(false, false), (true, false), (false, true), (true, true)]
        {
            let upstream = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let server = ingress::Listener::tcp("127.0.0.1:0".parse().unwrap()).unwrap();
            let timeout = Duration::from_secs(5);
            let timeouts = crate::upstream::Timeouts {
                exchange: timeout,
                connect: None,
                response: None,
                stream: None,
            };
            let config = ProxyConfig {
                claude_vertex_prefix: None,
                mcp_http: false,
                started_at: Instant::now(),
                service_profile: None,
                ledger_client: None,
                attribution_agent: None,
                attribution_project: None,
                attribution_tag: None,
                attempt_log: None,
                receipts: None,
                wire_debug: None,
                context_limits: crate::context_limit::Limits::default(),
                metrics: Metrics::default(),
                quota: Quota::default(),
                model_routes: None,
                response_cache: None,
                spend_budget: None,
                rate_limit: Default::default(),
                identity: ProxyIdentity::new(
                    env!("CARGO_PKG_VERSION"),
                    Preset::Balanced,
                    "fixture".into(),
                    false,
                ),
                idle_exit: None,
                workers: 1,
                queue_capacity: 1,
                upstream_agent: crate::upstream::agent(
                    timeouts,
                    ureq::tls::RootCerts::WebPki,
                    None,
                    false,
                    crate::upstream::PoolLimits::default(),
                ),
                websocket: None,
                direct_default_request: false,
                retry_max_attempts: 0,
                routes: Routes::parse(
                    &format!("http://{}", upstream.server_addr()),
                    &[],
                    &[],
                    true,
                )
                .unwrap(),
                admission: guard::Admission::load(&[], None, false).unwrap(),
                turns: Default::default(),
                analytics: AnalyticsSettings {
                    enabled: false,
                    ledger_path: PathBuf::new(),
                    retention_days: 0,
                    hash_project_paths: true,
                },
                max_body_bytes: 4096,
                max_compress_bytes: 4096,
                compress: true,
                observe,
                preset: Preset::Balanced,
                target_tokens: None,
                default_keep_ratio: None,
                deadline_ms: None,
                thresholds: Default::default(),
                reserve_output_tokens: 0,
                role_policy: Default::default(),
                tool_policy: Default::default(),
                representation: Representation::Json,
                mixed_tool_results: false,
                experimental_line_runs: false,
                disabled_compressors: Vec::new(),
                retrieval_store: Arc::new(RetrievalStore::memory()),
                retrieval_activity: RetrievalActivity::default(),
                retrieval_retention: RetrievalRetention::default(),
                steering: None,
                retrieve_tool: false,
                expansions: None,
                allow_trim: false,
                auto_cache_control: false,
                cache_advisor: false,
                stabilize: false,
                compact_tools: false,
                select_runtime: None,
                reversible_forwarding: false,
                stable_cache: observations,
                envelope_minify: !observations,
                observations: ObservationPolicy {
                    enabled: true,
                    min_content_tokens: 0,
                },
                sessions: SessionLedger::new(timeout, 1),
                panic_next_compression: AtomicBool::new(true),
            };
            if !observations && !observe {
                let malformed = json!({
                    "shape":"openai_responses",
                    "content":r#"{"input":[],"input":"private-audio-canary"}"#
                });
                let (status, error) = run_compress(&config, &[], &malformed).unwrap_err();
                assert_eq!(status, 422);
                assert!(!error.contains("private-audio-canary"));
                assert!(
                    config.panic_next_compression.load(Ordering::Relaxed),
                    "shape validation must reject malformed input before compression"
                );

                let audio = r#"{"model":"gpt-4o","messages":[],"input":[
                    {"type":"message","role":"user","content":[
                        { "type":"input_audio", "input_audio":{"data":"QQ\u003d\u003d","format":"wav"} }
                    ]}
                ]}"#;
                let request = json!({"shape":"openai_responses","content":audio});
                let (result, report) = run_compress(&config, &[], &request).unwrap();
                assert_eq!(result["content"], audio);
                assert_eq!(report.bypass.unwrap().reason, "compression_panic");
                assert_eq!(
                    json!(report.passthrough),
                    json!([{
                        "kind":"audio",
                        "path":"/input/0/content/0",
                        "token_count":{"basis":"unavailable","tokens":null}
                    }]),
                    "panic recovery still needs the explicit Responses shape for audio accounting"
                );
                assert!(!report.estimator.is_exact);
                config.panic_next_compression.store(true, Ordering::Relaxed);
            }
            let config = Arc::new(config);
            let stopping = Arc::new(AtomicBool::new(false));
            let client = crate::upstream::agent(
                timeouts,
                ureq::tls::RootCerts::WebPki,
                None,
                false,
                crate::upstream::PoolLimits::default(),
            );
            let url = format!("http://{}", server.tcp_address().unwrap());
            let (first, second, with_secret, local, blocked_provider, blocked_local, seen) =
                std::thread::scope(|scope| {
                    let capture = scope.spawn(|| {
                        let mut seen = Vec::new();
                        loop {
                            let wait = if seen.len() < if observe { 4 } else { 3 } {
                                timeout
                            } else {
                                Duration::from_millis(150)
                            };
                            let Some(mut request) = upstream.recv_timeout(wait).unwrap() else {
                                break;
                            };
                            let mut bytes = Vec::new();
                            request.as_reader().read_to_end(&mut bytes).unwrap();
                            seen.push(bytes);
                            request.respond(Response::from_string("upstream")).unwrap();
                        }
                        seen
                    });
                    let shutdown = Arc::clone(&stopping);
                    let proxy_config = Arc::clone(&config);
                    scope.spawn(move || run(proxy_config, server, shutdown, timeout).unwrap());
                    let post = |path: &str, body: &[u8]| {
                        client
                            .post(format!("{url}{path}"))
                            .header("Content-Type", "application/json")
                            .send(body)
                            .map(|mut response| {
                                let status = response.status().as_u16();
                                let headers = response.headers().clone();
                                let body = response.body_mut().read_to_string().unwrap_or_default();
                                (status, headers, body)
                            })
                    };
                    let first = post("/v1/chat/completions", original);
                    let second = post("/v1/chat/completions", original);
                    config.panic_next_compression.store(true, Ordering::Relaxed);
                    let with_secret = post("/v1/chat/completions", secret);
                    config.panic_next_compression.store(true, Ordering::Relaxed);
                    let local = post("/v1/compress", secret);
                    config.panic_next_compression.store(true, Ordering::Relaxed);
                    let blocked_provider = post("/v1/chat/completions", mask_crosses_fields);
                    config.panic_next_compression.store(true, Ordering::Relaxed);
                    let blocked_local = post("/v1/compress", mask_crosses_fields);
                    stopping.store(true, Ordering::SeqCst);
                    (
                        first,
                        second,
                        with_secret,
                        local,
                        blocked_provider,
                        blocked_local,
                        capture.join().unwrap(),
                    )
                });
            let first = first.unwrap();
            assert_eq!(first.0, 200);
            assert_eq!(first.1["x-tokenfold-skip-reason"], "compression_panic");
            assert_eq!(first.2, "upstream");
            let second = second.unwrap();
            assert_eq!(second.0, 200);
            if observations && !observe {
                assert_eq!(second.1["x-tokenfold-skip-reason"], "no_eligible_result");
                assert_eq!(second.1["x-tokenfold-status"], "passthrough");
            } else {
                assert!(!second.1.contains_key("x-tokenfold-skip-reason"));
            }
            let with_secret = with_secret.unwrap();
            assert_eq!(with_secret.0, 200);
            assert_eq!(
                with_secret.1["x-tokenfold-skip-reason"],
                "compression_panic"
            );
            assert_eq!(
                seen.len(),
                if observe { 4 } else { 3 },
                "one upstream send for each admitted provider request"
            );
            assert_eq!(seen[0], original);
            if observe {
                assert_eq!(seen[1], original);
                assert_eq!(seen[2], secret);
                assert_eq!(seen[3], mask_crosses_fields);
            } else {
                assert_eq!(seen[2], redacted);
            }
            let local = local.unwrap();
            assert_eq!(local.0, 200);
            assert_eq!(local.1["x-tokenfold-skip-reason"], "compression_panic");
            let value: Value = serde_json::from_str(&local.2).unwrap();
            assert_eq!(value["messages"][0]["content"], "[REDACTED:api_key]");
            assert_eq!(blocked_provider.unwrap().0, if observe { 200 } else { 500 });
            assert_eq!(blocked_local.unwrap().0, 500);
        }
    }

    #[test]
    fn incomplete_buffered_response_keeps_provider_status_only_in_telemetry() {
        struct EarlyEof;
        impl Read for EarlyEof {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::UnexpectedEof.into())
            }
        }
        let (parts, ()) = ureq::http::Response::builder()
            .status(429)
            .body(())
            .unwrap()
            .into_parts();
        let (send, events) = mpsc::channel();
        let (status, response) = build_response_from_reader(
            parts,
            (Cursor::new(b"partial").chain(EarlyEof), Some(9)),
            None,
            "tc-short-test",
            MeasurementSpec::new("tc-short-test"),
            Box::new(move |event| send.send(event).unwrap()),
            (ResponseMode::Standard, None),
        );
        assert_eq!(status, 502);
        let error: Value = serde_json::from_reader(response.into_reader()).unwrap();
        assert_eq!(error["error"], "upstream response body incomplete");
        let event = events.try_recv().unwrap();
        assert_eq!(event.upstream_status, Some(429));
        assert_eq!(event.completion, CompletionState::Cancelled);
        assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn large_response_reader_preserves_every_byte() {
        let bytes = vec![b'a'; MAX_BUFFERED_RESPONSE_BYTES + 1];
        let upstream = ureq::http::Response::builder()
            .status(429)
            .body(ureq::Body::builder().data(bytes.clone()))
            .unwrap();
        let (status, response) = build_upstream_response(
            upstream,
            None,
            "tc-large-test",
            MeasurementSpec::new("tc-large-test"),
            terminal_sink(None, None),
            (ResponseMode::Standard, None),
            None,
        );
        assert_eq!(status, 429);
        assert_eq!(response.data_length(), Some(bytes.len()));
        let mut forwarded = Vec::new();
        response.into_reader().read_to_end(&mut forwarded).unwrap();
        assert_eq!(forwarded, bytes);
    }

    #[test]
    fn client_usage_keeps_sse_framing_without_http_11_and_with_integrity_trailers() {
        let raw = b"data: {\"type\":\"message_start\",\"message\":{\"type\":\"message\",\"usage\":{\"input_tokens\":12}}}\n\n";
        for (allow_stream, trailer) in [(false, None), (true, Some("Content-Digest"))] {
            let mut response = ureq::http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream");
            if let Some(trailer) = trailer {
                response = response.header("trailer", trailer);
            }
            let (parts, ()) = response.body(()).unwrap().into_parts();
            let (_, response) = build_response_from_reader(
                parts,
                (Cursor::new(raw), Some(raw.len())),
                None,
                "tc-stream-test",
                MeasurementSpec::new("tc-stream-test"),
                terminal_sink(None, None),
                (
                    ResponseMode::AnthropicClientUsage {
                        saved: 3,
                        allow_stream,
                    },
                    None,
                ),
            );
            assert_eq!(response.data_length(), Some(raw.len()));
            assert!(header_value(response.headers(), "x-tokenfold-client-usage").is_none());
            let mut forwarded = Vec::new();
            response.into_reader().read_to_end(&mut forwarded).unwrap();
            assert_eq!(forwarded, raw);
        }
    }
}
