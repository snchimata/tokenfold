//! Shared MCP dispatch. Only the embedding host can grant workspace or retrieval access.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokenfold_core::config::{AnalyticsSettings, RetrievalRetention};
use tokenfold_core::report::CompressionReport;
use tokenfold_core::retrieval_store::{
    RetrievalOutcome, RetrievalQuery, RetrievalStore, RetrievedOriginal, parse_retrieval_reference,
};
use tokenfold_core::stats::{self, RetrievalActivity};
use tokenfold_core::{
    CompressionInput, CompressionPolicy, Fidelity, InputFormat, OutputEncoding, Preset,
    PruningPolicy, Representation, TokenFoldError,
};

pub const PROTOCOL_VERSION: &str = "2025-11-25";

pub trait WorkspaceRead {
    fn descriptor(&self) -> Value;
    fn run(&self, arguments: Value) -> Result<Value, &'static str>;
}

pub struct CompressionSettings {
    pub default_target: Option<usize>,
    pub default_keep_ratio: Option<f64>,
    pub retrieval_ttl_flag: Option<u64>,
    pub deadline_ms: Option<u64>,
    pub thresholds: tokenfold_core::budget::SizeThresholds,
    pub reserve_output_tokens: usize,
    pub role_policy: tokenfold_core::budget::RolePolicy,
    pub tool_policy: tokenfold_core::config::ToolPolicySettings,
    pub disabled: Vec<String>,
    pub task_scope: tokenfold_core::budget::TaskScope,
    pub experimental: bool,
    pub enable: Vec<String>,
    pub store: Option<Arc<RetrievalStore>>,
    pub retention: Option<RetrievalRetention>,
    pub representation: Representation,
}

/// Returns `None` for notifications (no `id`), which per JSON-RPC 2.0 never get a response —
/// this is how `notifications/initialized` is handled, with no special-case on method name.
pub fn handle_request(
    request: &Value,
    analytics: &AnalyticsSettings,
    compression: &CompressionSettings,
    retrieval: &RetrievalActivity,
    read: Option<&dyn WorkspaceRead>,
) -> Option<Value> {
    let id = request.get("id").cloned()?;
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    let params = request.get("params").cloned().unwrap_or(Value::Null);

    let result = match method {
        "initialize" => Ok(handle_initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(handle_tools_list(read)),
        "tools/call" => handle_tools_call(&params, analytics, compression, retrieval, read),
        _ => Err((-32601, format!("method not found: {method}"))),
    };

    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}

fn handle_initialize(params: &Value) -> Value {
    let protocol_version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": protocol_version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "tokenfold", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn tool_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "content": {
                "type": "string",
                "description": "Raw text payload to compress. Exactly one of `content`/`messages` is required.",
            },
            "messages": {
                "type": "array",
                "items": {"type": "object"},
                "description": "Chat messages array (OpenAI/Anthropic style). Exactly one of `content`/`messages` is required.",
            },
            "format": {
                "type": "string",
                "enum": ["auto", "json", "openai_json", "anthropic_json", "plain_text", "command_output", "git_diff"],
            },
            "preset": {"type": "string", "enum": ["conservative", "balanced", "aggressive"]},
            "target_tokens": {"type": "integer", "minimum": 1},
            "encoding": {"type": "string", "enum": ["json", "toon"]},
            "representation": {"type": "string", "enum": ["json", "folded"]},
            "fidelity": {"type": "string", "enum": ["lossless", "reversible"]},
            "preserve_patterns": {
                "type": "array", "items": {"type": "string"}, "maxItems": 32,
                "description": "Bounded regexes on decoded JSON row keys and values; a matching proposed drop keeps the entire array inline."
            },
            "compressors": {
                "type": "array", "items": {"type": "string"},
                "description": "Optional compressor IDs to allow. Can only narrow host settings.",
            },
            "disable": {
                "type": "array", "items": {"type": "string"},
                "description": "Optional compressor IDs to disable. Secret redaction always runs.",
            },
            "pruning": {
                "type": "object",
                "properties": {
                    "keep_ratio": {"type": "number", "exclusiveMinimum": 0, "maximum": 1},
                    "preserve_paths": {"type": "array", "items": {"type": "string"}},
                    "retrieval_store": {"type": "string"},
                    "retrieval_namespace": {"type": "string"}
                }
            },
        },
    })
}

fn retrieve_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "hash": {
                "type": "string",
                "description": "Lowercase hex SHA-256 hash of the stored payload.",
            },
            "marker": {
                "type": "string",
                "description": "A legacy `[tokenfold:retrieve ...]` marker or serialized JSON `$tf_ref` marker.",
            },
            "namespace": {
                "type": "string",
                "description": "Namespace override. Takes precedence over a namespace embedded in `marker`.",
            },
            "report_ref": {
                "type": "string",
                "description": "Reserved; not resolvable in this pass (RetrievalReport carries no per-entry content hash yet).",
            },
            "query": {"type":"string", "description":"Filter an explicit hash or marker without truncation. Without one, rank host-approved evidence from TOKENFOLD_RETRIEVAL_SEARCH_MANIFEST."},
            "top_k": {"type":"integer", "minimum":1, "maximum":20},
        },
    })
}

fn stats_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "scope": {"type": "string", "enum": ["session", "project", "user"]},
            "group_by": {
                "type": "string", "enum": ["session", "agent", "session_agent"],
                "description": "Return aggregate groups only, labeled by opaque identifiers. Cannot be combined with scope."
            },
            "window": {
                "type": "string",
                "description": "Duration shorthand like \"30d\", \"24h\", \"90m\", \"120s\", or a bare integer of seconds.",
            },
        },
    })
}

fn handle_tools_list(read: Option<&dyn WorkspaceRead>) -> Value {
    let mut compress_schema = tool_input_schema();
    for name in ["session_id", "agent_label"] {
        compress_schema["properties"][name] = json!({
            "type": "string", "minLength": 1, "maxLength": 128,
            "description": "Optional nonblank analytics label (at most 128 UTF-8 bytes, no control characters). Only a hash is recorded.",
        });
    }
    let mut tools = vec![
        json!({
            "name": "tokenfold_compress",
            "description": "Compress a text payload or chat-message array to reduce LLM token usage.",
            "inputSchema": compress_schema,
        }),
        json!({
            "name": "tokenfold_inspect",
            "description": "Dry-run preview of achievable token savings; never returns a modified payload.",
            "inputSchema": tool_input_schema(),
        }),
        json!({
            "name": "tokenfold_detect",
            "description": "Classify text without compressing, storing, or returning its contents.",
            "inputSchema": {
                "type": "object",
                "properties": {"content": {"type": "string"}},
                "required": ["content"],
            },
            "annotations": {"readOnlyHint": true},
        }),
        json!({
            "name": "tokenfold_retrieve",
            "description": "Restore an original payload previously persisted to the local retrieval store, by hash or marker. Missing/expired retrieval is explicit, never partial; report references are reserved but not yet resolvable.",
            "inputSchema": retrieve_input_schema(),
        }),
        json!({
            "name": "tokenfold_stats",
            "description": "Aggregate token-savings statistics from the local ledger. Never returns raw payloads or originals.",
            "inputSchema": stats_input_schema(),
        }),
    ];
    if let Some(read) = read {
        tools.push(read.descriptor());
    }
    json!({"tools": tools})
}

fn handle_tools_call(
    params: &Value,
    analytics: &AnalyticsSettings,
    compression: &CompressionSettings,
    retrieval: &RetrievalActivity,
    read: Option<&dyn WorkspaceRead>,
) -> Result<Value, (i32, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing tool name".to_string()))?;
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    match name {
        "tokenfold_compress" => Ok(call_compress(&arguments, false, analytics, compression)),
        "tokenfold_inspect" => Ok(call_compress(&arguments, true, analytics, compression)),
        "tokenfold_detect" => Ok(match arguments.get("content").and_then(Value::as_str) {
            Some(content) => tool_success(json!({
                "kind": tokenfold_core::router::detect(content.as_bytes()).to_string(),
            })),
            None => tool_error("content must be a string".to_string()),
        }),
        "tokenfold_retrieve" => Ok(match run_retrieve(&arguments, retrieval, compression) {
            Ok(value) => tool_success(value),
            Err(message) => tool_error(message),
        }),
        "tokenfold_stats" => Ok(match run_stats(&arguments, analytics, retrieval) {
            Ok(value) => tool_success(value),
            Err(message) => tool_error(message),
        }),
        "tokenfold_read" if let Some(read) = read => Ok(match read.run(arguments) {
            Ok(value) => tool_success(value),
            Err(message) => tool_error(message.into()),
        }),
        other => Err((-32602, format!("unknown tool: {other}"))),
    }
}

/// Tool-level failures (bad arguments, compression errors) are reported as a successful
/// JSON-RPC result with `isError: true`, per MCP convention — only request-shape problems
/// (missing/unknown tool name, in `handle_tools_call`) are JSON-RPC protocol errors.
fn call_compress(
    arguments: &Value,
    is_inspect: bool,
    analytics: &AnalyticsSettings,
    compression: &CompressionSettings,
) -> Value {
    let label = |key: &str| {
        if is_inspect {
            return Ok(None);
        }
        let Some(value) = arguments.get(key) else {
            return Ok(None);
        };
        let Some(text) = value
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        else {
            return Err(format!(
                "{key} must be a nonblank string of up to 128 bytes without control characters"
            ));
        };
        Ok(Some(text))
    };
    let (attempt, session_id, agent_label) = match (label("session_id"), label("agent_label")) {
        (Ok(session), Ok(agent)) => (
            run_compress(arguments, is_inspect, compression),
            session,
            agent,
        ),
        (Err(error), _) | (_, Err(error)) => (Err(error), None, None),
    };
    if !is_inspect && let Some(store) = analytics.store() {
        let request_id = stats::generate_request_id();
        let timestamp = stats::format_unix_timestamp(stats::now_unix());
        let mut record = match &attempt {
            Ok((_, report)) => stats::record_from_report(report, request_id, timestamp, None),
            // No report exists on failure. Count the attempt without recording the error or
            // implying any input or output tokens were measured.
            Err(_) => stats::LedgerRecord {
                request_id,
                timestamp,
                format: "unknown".into(),
                preset: "unknown".into(),
                status: "error".into(),
                ..stats::LedgerRecord::default()
            },
        };
        record.surface = "mcp".into();
        record.session_id = session_id.map(tokenfold_core::measurement::opaque_id);
        record.agent_label = agent_label.map(tokenfold_core::measurement::opaque_id);
        let _ = store.append(&record);
    }
    match attempt {
        Ok((value, _)) => tool_success(value),
        Err(message) => tool_error(message),
    }
}

fn run_compress(
    arguments: &Value,
    is_inspect: bool,
    compression: &CompressionSettings,
) -> Result<(Value, CompressionReport), String> {
    let (input, from_messages) = build_input(arguments)?;
    let policy = build_policy(arguments, is_inspect, compression)?;
    let output =
        crate::observation::compress_local(input, &policy, "mcp").map_err(|error| match error {
            TokenFoldError::ConfigError(_) => "compression configuration unavailable".into(),
            error => error.to_string(),
        })?;

    if is_inspect {
        return Ok((json!({"report": output.report}), output.report));
    }
    let result = if from_messages {
        let value: Value = serde_json::from_slice(&output.bytes).map_err(|e| e.to_string())?;
        let messages = value.get("messages").cloned().unwrap_or_else(|| json!([]));
        json!({"messages": messages, "report": output.report})
    } else {
        let content = String::from_utf8_lossy(&output.bytes).into_owned();
        json!({"content": content, "report": output.report})
    };
    Ok((result, output.report))
}

/// Returns the compression input plus whether it came from `messages` (vs `content`), so the
/// caller gets the same shape back that it sent.
fn build_input(arguments: &Value) -> Result<(CompressionInput, bool), String> {
    let content_present = arguments.get("content").is_some_and(|v| !v.is_null());
    let messages_present = arguments.get("messages").is_some_and(|v| !v.is_null());

    let format = match arguments.get("format").and_then(Value::as_str) {
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "auto" => InputFormat::Auto,
            "openai" | "openai_json" => InputFormat::OpenAiJson,
            "anthropic" | "anthropic_json" => InputFormat::AnthropicJson,
            "json" => InputFormat::Json,
            "text" | "plain_text" => InputFormat::PlainText,
            "command" | "command_output" => InputFormat::CommandOutput,
            "diff" | "git_diff" => InputFormat::GitDiff,
            _ => return Err(format!("invalid variant: {s}")),
        },
        None => InputFormat::Auto,
    };

    match (content_present, messages_present) {
        (true, true) => {
            Err("exactly one of `content` or `messages` is required, not both".to_string())
        }
        (false, false) => Err("exactly one of `content` or `messages` is required".to_string()),
        (true, false) => {
            let text = arguments["content"]
                .as_str()
                .ok_or("`content` must be a string")?;
            let bytes = text.as_bytes().to_vec();
            Ok((CompressionInput { format, bytes }, false))
        }
        (false, true) => {
            if format == InputFormat::Json {
                return Err("format `json` requires `content`, not `messages`".into());
            }
            let messages = arguments["messages"]
                .as_array()
                .ok_or("`messages` must be an array")?;
            let bytes =
                serde_json::to_vec(&json!({"messages": messages})).map_err(|e| e.to_string())?;
            Ok((CompressionInput { format, bytes }, true))
        }
    }
}

fn build_policy(
    arguments: &Value,
    is_inspect: bool,
    compression: &CompressionSettings,
) -> Result<CompressionPolicy, String> {
    if arguments.get("store_originals").is_some() {
        return Err("store_originals was removed; use the typed pruning policy".to_string());
    }
    let preset = match arguments.get("preset").and_then(Value::as_str) {
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "conservative" => Preset::Conservative,
            "balanced" => Preset::Balanced,
            "aggressive" => Preset::Aggressive,
            _ => return Err(format!("invalid variant: {s}")),
        },
        None => Preset::Balanced,
    };
    let fidelity = arguments
        .get("fidelity")
        .map(|value| {
            serde_json::from_value::<Fidelity>(value.clone()).map_err(|_| "invalid fidelity")
        })
        .transpose()?
        .unwrap_or(if arguments.get("pruning").is_some() {
            Fidelity::Reversible
        } else {
            Fidelity::Lossless
        });
    if fidelity == Fidelity::Lossy
        || arguments
            .get("allow_unrecoverable")
            .is_some_and(|value| value.as_bool() != Some(false))
    {
        return Err("MCP cannot authorize unrecoverable compression".into());
    }
    let representation = arguments
        .get("representation")
        .map(|value| {
            serde_json::from_value::<Representation>(value.clone())
                .map_err(|_| "representation must be json or folded")
        })
        .transpose()?
        .unwrap_or(compression.representation);
    let mut builder = CompressionPolicy::builder()
        .fidelity(fidelity)
        .representation(representation)
        .thresholds(compression.thresholds)
        .reserve_output_tokens(compression.reserve_output_tokens)
        .role_policy(compression.role_policy)
        .excluded_tools(compression.tool_policy.excluded_tools.clone())
        .protection_rules(compression.tool_policy.protection_rules.clone())
        .protect_reads(compression.tool_policy.protect_reads.unwrap_or(true))
        .read_lifecycle(compression.tool_policy.read_lifecycle.unwrap_or(false))
        .protect_recent_turns(compression.tool_policy.protect_recent_turns)
        .tool_pruning(compression.tool_policy.pruning.clone())
        .task_scope(compression.task_scope)
        .experimental(compression.experimental)
        .preset(preset)
        .preview(is_inspect)
        .retrieval_max_store_bytes(match &compression.retention {
            Some(limits) => limits.max_store_bytes,
            None => env_u64("TOKENFOLD_RETRIEVAL_MAX_STORE_BYTES")?,
        });
    if let Some(store) = &compression.store {
        builder = builder.retrieval_store_handle(Arc::clone(store));
    }
    if let Some(limits) = &compression.retention {
        builder = builder.retrieval_ttl_seconds(limits.ttl_seconds);
    }
    if let Some(ms) = compression.deadline_ms {
        builder = builder.deadline_ms(ms);
    }
    for id in &compression.enable {
        builder = builder.enable(id.clone());
    }
    let ids_for = |name: &str| {
        arguments
            .get(name)
            .map(|value| {
                serde_json::from_value::<Vec<String>>(value.clone())
                    .map_err(|_| format!("{name} must be an array of strings"))
            })
            .transpose()
    };
    if let Some(allow) = ids_for("compressors")? {
        builder = builder
            .restrict_compressors(&allow)
            .map_err(|e| e.to_string())?;
    }
    for id in compression
        .disabled
        .iter()
        .cloned()
        .chain(ids_for("disable")?.into_iter().flatten())
    {
        builder = builder.disable(id);
    }
    let target = arguments
        .get("target_tokens")
        .map(|value| {
            value
                .as_u64()
                .and_then(|t| usize::try_from(t).ok())
                .ok_or("target_tokens must be a positive integer")
        })
        .transpose()?
        .or(compression.default_target);
    if let Some(t) = target {
        builder = builder.target_tokens(t);
    }
    if let Some(encoding) = arguments.get("encoding").and_then(Value::as_str) {
        builder = builder.encoding(match encoding {
            "json" => OutputEncoding::Json,
            "toon" => OutputEncoding::Toon,
            value => return Err(format!("unknown encoding: {value}")),
        });
    }
    if let Some(value) = arguments.get("preserve_patterns") {
        let patterns = serde_json::from_value::<Vec<String>>(value.clone())
            .map_err(|_| "preserve_patterns must be an array of strings")?;
        builder = builder
            .preserve_patterns(&patterns)
            .map_err(|error| error.to_string())?;
    }
    let default_pruning = json!({});
    let pruning = arguments.get("pruning").or_else(|| {
        (fidelity == Fidelity::Reversible
            && (target.is_some()
                || compression.default_keep_ratio.is_some()
                || !compression.tool_policy.pruning.is_empty()))
        .then_some(&default_pruning)
    });
    if let Some(pruning) = pruning {
        if !pruning.is_object() {
            return Err("pruning must be an object".into());
        }
        // Store location and authorization belong to the host, not model-supplied arguments.
        let trusted_store = match compression.store.as_deref() {
            Some(RetrievalStore::Filesystem { root }) => Some(root.clone()),
            Some(RetrievalStore::Memory(_)) => None,
            None => Some(
                std::env::var_os("TOKENFOLD_RETRIEVAL_STORE_PATH")
                    .map(PathBuf::from)
                    .unwrap_or_else(tokenfold_core::retrieval_store::default_store_path),
            ),
        };
        let string_field = |field: &str| {
            pruning
                .get(field)
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| format!("{field} must be a string"))
                })
                .transpose()
        };
        if string_field("retrieval_store")?
            .is_some_and(|path| Some(Path::new(path)) != trusted_store.as_deref())
        {
            return Err("pruning retrieval_store must match the host-configured store".into());
        }
        let namespace = string_field("retrieval_namespace")?.unwrap_or("default");
        let authorized = authorized_namespaces_from_env();
        if !authorized.is_empty() && !authorized.iter().any(|allowed| allowed == namespace) {
            return Err("pruning namespace is unauthorized".into());
        }
        if compression.store.is_none() {
            builder = builder.retrieval_backend(
                std::env::var("TOKENFOLD_RETRIEVAL_BACKEND")
                    .unwrap_or_else(|_| "filesystem".into()),
            );
        }
        let preserve_paths = pruning
            .get("preserve_paths")
            .map(|value| {
                serde_json::from_value::<Vec<String>>(value.clone())
                    .map_err(|_| "preserve_paths must be an array of strings")
            })
            .transpose()?
            .unwrap_or_default();
        let keep_ratio = pruning
            .get("keep_ratio")
            .map(|value| value.as_f64().ok_or("keep_ratio must be a number"))
            .transpose()?
            .or(compression.default_keep_ratio)
            .or_else(|| {
                (target.is_none() && !compression.tool_policy.pruning.is_empty()).then_some(1.0)
            });
        if compression.retention.is_none() {
            builder = builder.retrieval_ttl_seconds(match compression.retrieval_ttl_flag {
                Some(ttl) => Some(ttl),
                None => env_u64("TOKENFOLD_RETRIEVAL_TTL_SECONDS")?,
            });
        }
        builder = builder.pruning(PruningPolicy {
            keep_ratio,
            preserve_paths,
            retrieval_store: trusted_store,
            retrieval_namespace: Some(namespace.to_owned()),
        });
    }
    builder.build().map_err(|e| e.to_string())
}

fn env_u64(name: &str) -> Result<Option<u64>, String> {
    std::env::var(name)
        .ok()
        .map(|raw| {
            raw.trim()
                .parse::<u64>()
                .map_err(|_| format!("invalid non-negative integer for {name}"))
        })
        .transpose()
}

/// Never reopen a different store when a proxy supplied its active handle.
fn retrieval_store(compression: &CompressionSettings) -> Result<Arc<RetrievalStore>, String> {
    if let Some(store) = &compression.store {
        return Ok(Arc::clone(store));
    }
    let backend =
        std::env::var("TOKENFOLD_RETRIEVAL_BACKEND").unwrap_or_else(|_| "filesystem".to_string());
    let store_path = std::env::var_os("TOKENFOLD_RETRIEVAL_STORE_PATH").map(PathBuf::from);
    RetrievalStore::open(&backend, "sha256", store_path)
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

/// Precedence when more than one of `hash`/`marker`/`report_ref` is given: `marker` (it carries
/// its own namespace), then `hash` (looked up under the `"default"` namespace — the tool schema
/// has no namespace field of its own), then `report_ref`.
fn run_retrieve(
    arguments: &Value,
    retrieval: &RetrievalActivity,
    compression: &CompressionSettings,
) -> Result<Value, String> {
    if arguments.get("query").is_some()
        && arguments.get("hash").is_none()
        && arguments.get("marker").is_none()
    {
        return run_evidence_search(arguments, compression);
    }
    let query = arguments
        .get("query")
        .map(|value| {
            let query = value.as_str().ok_or("invalid retrieval query")?;
            RetrievalQuery::new(query).map_err(|error| error.to_string())
        })
        .transpose()?;
    let marker = arguments.get("marker").and_then(Value::as_str);
    let hash_arg = arguments.get("hash").and_then(Value::as_str);
    let report_ref = arguments.get("report_ref").and_then(Value::as_str);

    let explicit_namespace = arguments.get("namespace").and_then(Value::as_str);
    let reference = if let Some(marker) = marker {
        parse_retrieval_reference(marker).map_err(|error| error.to_string())?
    } else if let Some(hash) = hash_arg {
        parse_retrieval_reference(hash).map_err(|error| error.to_string())?
    } else if report_ref.is_some() {
        // `RetrievalReport` (report.rs) carries no per-entry content hash, so a report
        // reference alone can never be resolved to a stored hash in the current schema —
        // same limitation `tokenfold retrieve <report-path>` already reports (see
        // `main.rs::cmd_retrieve`). No file is read here to reach that conclusion.
        return Err(
            "report_ref resolution is not implemented: RetrievalReport carries no per-entry \
             content hash in the current schema; retrieve by `hash` or `marker` instead"
                .to_string(),
        );
    } else {
        return Err("at least one of `hash`, `marker`, or `report_ref` is required".to_string());
    };
    let namespace = explicit_namespace
        .map(str::to_string)
        .or(reference.namespace)
        .unwrap_or_else(|| "default".to_string());

    let store = retrieval_store(compression)?;
    let outcome = store
        .retrieve_with_metadata_authorized(
            &reference.hash,
            &namespace,
            &authorized_namespaces_from_env(),
            max_restore_bytes_from_env()?,
        )
        .filtered_by(query.as_ref());
    retrieval.record_outcome(&outcome);
    Ok(retrieve_outcome_to_value(outcome))
}

// Publication is a host decision. A model cannot enumerate arbitrary store contents or
// choose a manifest path. Rebuilding each query synchronizes expiry/deletion after restart.
fn run_evidence_search(
    arguments: &Value,
    compression: &CompressionSettings,
) -> Result<Value, String> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .filter(|q| !q.trim().is_empty() && q.len() <= 4096)
        .ok_or("invalid search query")?;
    let namespace = arguments
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let allowed = authorized_namespaces_from_env();
    if !allowed.is_empty() && !allowed.iter().any(|n| n == namespace) {
        return Ok(json!({"status":"unauthorized", "source":"local_mcp"}));
    }
    let path = std::env::var_os("TOKENFOLD_RETRIEVAL_SEARCH_MANIFEST")
        .ok_or("evidence search is not enabled by the host")?;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 65536 {
        return Err("search manifest exceeds 64 KiB".into());
    }
    let manifest: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if manifest.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported search manifest version".into());
    }
    let hashes = manifest
        .get("namespaces")
        .and_then(|v| v.get(namespace))
        .and_then(Value::as_array);
    let store = retrieval_store(compression)?;
    let mut approved = Vec::new();
    let mut indexed_bytes = 0usize;
    if let Some(hashes) = hashes {
        if hashes.len() > 512 {
            return Err("search manifest exceeds 512 entries per namespace".into());
        }
        for hash in hashes {
            let hash = hash.as_str().ok_or("manifest hashes must be strings")?;
            if parse_retrieval_reference(hash)
                .map_err(|e| e.to_string())?
                .hash
                != hash
            {
                return Err("manifest requires bare SHA-256 hashes".into());
            }
            if approved.iter().any(|h| h == hash) {
                continue;
            }
            if let RetrievalOutcome::Found(bytes) =
                store.retrieve_authorized(hash, namespace, &allowed, Some(16384))
            {
                indexed_bytes += bytes.len();
                if indexed_bytes > 1048576 {
                    return Err("search index exceeds 1 MiB".into());
                }
                approved.push(hash.to_owned());
            }
        }
    }
    let top_k = match arguments.get("top_k") {
        None => 5,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=20).contains(n))
            .ok_or("top_k must be 1..20")? as usize,
    };
    let (index, _) = tokenfold_rag::EvidenceIndex::build(&store, namespace, &approved, 16384);
    let mut remaining = env_u64("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES")?
        .unwrap_or(65536)
        .min(65536) as usize;
    let mut hits = Vec::new();
    let mut over_budget = false;
    for hit in index.search(&store, query, top_k, &allowed) {
        // Whole entries only: no snippet can masquerade as a complete original row.
        if hit.text.len() > remaining {
            over_budget = true;
            continue;
        }
        remaining -= hit.text.len();
        hits.push(
            json!({"hash":hit.hash, "namespace":namespace, "content":hit.text, "score":hit.score}),
        );
    }
    Ok(
        json!({"status":if over_budget {"over_budget"} else if hits.is_empty() {"no_match"} else {"found"},
        "source":"local_mcp", "hits":hits}),
    )
}

/// The namespaces this MCP server is permitted to read, from
/// `TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES` (comma-separated).
///
/// Unset or empty means unrestricted, which is the pre-EP-05 behavior. This file deliberately
/// never parses `tokenfold.toml` (see the top-of-file doc comment), so the authorization boundary
/// is configured through the same environment channel that already selects the store itself.
fn authorized_namespaces_from_env() -> Vec<String> {
    std::env::var("TOKENFOLD_RETRIEVAL_AUTHORIZED_NAMESPACES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

/// Per-retrieval byte budget. Malformed configured limits fail closed.
fn max_restore_bytes_from_env() -> Result<Option<usize>, String> {
    env_u64("TOKENFOLD_RETRIEVAL_MAX_RESTORE_BYTES")?
        .map(|n| usize::try_from(n).map_err(|_| "restore budget exceeds platform limits".into()))
        .transpose()
}

/// `source` is honestly always `"local_mcp"`: this tool only ever reads the local retrieval
/// store selected by the host.
fn retrieve_outcome_to_value(outcome: RetrievalOutcome<RetrievedOriginal>) -> Value {
    match outcome {
        RetrievalOutcome::Found(entry) => json!({
            "status": "found",
            "source": "local_mcp",
            "content": String::from_utf8_lossy(&entry.bytes).into_owned(),
            "strategies": entry.strategies,
        }),
        RetrievalOutcome::Missing => json!({"status": "missing", "source": "local_mcp"}),
        RetrievalOutcome::Expired => json!({"status": "expired", "source": "local_mcp"}),
        // `unauthorized` deliberately omits any hint about the hash, so a host cannot use this
        // tool to discover what exists in a namespace it was not granted.
        RetrievalOutcome::Unauthorized => json!({"status": "unauthorized", "source": "local_mcp"}),
        // `over_budget` reports the whole-entry size against the caller's own limit so it can
        // retry deliberately. The content is never partially returned.
        RetrievalOutcome::OverBudget { bytes, limit_bytes } => json!({
            "status": "over_budget",
            "source": "local_mcp",
            "bytes": bytes,
            "limit_bytes": limit_bytes,
        }),
    }
}

/// Grouped reports omit request rows; ungrouped reports keep the standard summary shape.
fn run_stats(
    arguments: &Value,
    analytics: &AnalyticsSettings,
    retrieval: &RetrievalActivity,
) -> Result<Value, String> {
    let group_by = match arguments.get("group_by") {
        None => None,
        Some(_) if arguments.get("scope").is_some() => {
            return Err("group_by cannot be combined with scope".into());
        }
        Some(value) => Some(match value.as_str() {
            Some("session") => stats::Breakdown::Session,
            Some("agent") => stats::Breakdown::Agent,
            Some("session_agent") => stats::Breakdown::SessionAgent,
            _ => return Err("group_by must be session, agent or session_agent".into()),
        }),
    };
    let scope = match arguments.get("scope").and_then(Value::as_str) {
        Some(s @ ("session" | "project" | "user")) => s.to_string(),
        Some(other) => {
            return Err(format!(
                "unknown scope: {other:?}; expected \"session\", \"project\", or \"user\""
            ));
        }
        None => "project".to_string(),
    };
    let window = match arguments.get("window") {
        Some(Value::String(w)) => Some(w.as_str()),
        Some(_) if group_by.is_some() => return Err("window must be a duration string".into()),
        _ => None,
    };

    let all = match analytics.store() {
        Some(store) => store.read_all().map_err(|e| e.to_string())?,
        None => Vec::new(),
    };

    let records = match window {
        Some(w) => {
            let window_secs = stats::parse_duration_secs(w).map_err(|e| {
                if group_by.is_some() {
                    "invalid window duration".to_string()
                } else {
                    e.to_string()
                }
            })?;
            stats::filter_since(&all, stats::now_unix(), window_secs)
        }
        None => all,
    };

    if let Some(dimension) = group_by {
        return Ok(json!({"groups":stats::breakdown(&records, dimension)}));
    }
    let mut summary = stats::aggregate(&records);
    if arguments.get("scope").is_none() && window.is_none() {
        summary.retrieval = retrieval.with_markers(summary.retrieval.markers);
    }
    summary.scope = scope;
    summary.window = window.unwrap_or("all").to_string();
    serde_json::to_value(&summary).map_err(|e| e.to_string())
}

fn tool_success(value: Value) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    json!({"content": [{"type": "text", "text": text}], "structuredContent": value, "isError": false})
}

fn tool_error(message: String) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_keeps_cli_format_aliases() {
        for (short, label, expected) in [
            ("OPENAI", "openai_json", InputFormat::OpenAiJson),
            ("anthropic", "ANTHROPIC_JSON", InputFormat::AnthropicJson),
            ("text", "plain_text", InputFormat::PlainText),
            ("command", "command_output", InputFormat::CommandOutput),
            ("diff", "git_diff", InputFormat::GitDiff),
        ] {
            for format in [short, label] {
                let (input, _) = build_input(&json!({"content":"sample","format":format})).unwrap();
                assert_eq!(input.format, expected);
            }
        }
        assert!(matches!(
            build_input(&json!({"content":"sample","format":"bad"})),
            Err(message) if message == "invalid variant: bad"
        ));
    }

    #[test]
    fn mcp_host_store_and_retention_cannot_be_overridden_by_arguments() {
        let store = Arc::new(RetrievalStore::memory());
        let settings = CompressionSettings {
            default_target: None,
            default_keep_ratio: None,
            retrieval_ttl_flag: Some(999),
            deadline_ms: None,
            thresholds: Default::default(),
            reserve_output_tokens: 0,
            role_policy: Default::default(),
            tool_policy: Default::default(),
            disabled: Vec::new(),
            task_scope: tokenfold_core::budget::TaskScope::All,
            experimental: false,
            enable: Vec::new(),
            store: Some(Arc::clone(&store)),
            retention: Some(RetrievalRetention {
                ttl_seconds: Some(120),
                max_store_bytes: Some(2048),
                ..Default::default()
            }),
            representation: Representation::Json,
        };
        assert!(Arc::ptr_eq(&retrieval_store(&settings).unwrap(), &store));
        let policy = build_policy(&json!({"preset":"BALANCED"}), true, &settings).unwrap();
        assert_eq!(policy.preset, Preset::Balanced);
        assert_eq!(policy.retrieval_ttl_seconds, Some(120));
        assert_eq!(policy.retrieval_max_store_bytes(), Some(2048));
        assert!(matches!(
            build_policy(&json!({"pruning":{"retrieval_store":"untrusted"}}),false,&settings),
            Err(message) if message == "pruning retrieval_store must match the host-configured store"
        ));
    }
}
