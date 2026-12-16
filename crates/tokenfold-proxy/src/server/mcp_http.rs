//! Stateless Streamable HTTP: one JSON response per request, no server-initiated stream.
use super::{
    BodyReader, ProxyConfig, error_response, json_response, single_policy_header, text_response,
};
use serde_json::json;
use tiny_http::{Header, Method, Response};
use tokenfold_adapters::mcp;
use tokenfold_core::config::RetrievalRetention;

fn supported(version: &str) -> bool {
    matches!(version, "2025-03-26" | "2025-06-18" | mcp::PROTOCOL_VERSION)
}

pub(super) fn check(
    method: &Method,
    headers: &[Header],
    query: bool,
) -> Result<(), Response<BodyReader>> {
    if *method != Method::Post {
        let mut response = error_response(405, "MCP accepts POST only").1;
        response.add_header(Header::from_bytes("Allow", "POST").unwrap());
        return Err(response);
    }
    if query
        || !single_policy_header(headers, "MCP-Protocol-Version")
            .is_ok_and(|v| v.is_none_or(supported))
    {
        return Err(error_response(400, "invalid MCP query or protocol version").1);
    }
    let json = single_policy_header(headers, "Content-Type")
        .ok()
        .flatten()
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    if !json || headers.iter().any(|h| h.field.equiv("Content-Encoding")) {
        return Err(error_response(415, "MCP requires unencoded application/json").1);
    }
    let accepts = |media: &str| {
        headers
            .iter()
            .filter(|h| h.field.equiv("Accept"))
            .flat_map(|h| h.value.as_str().split(','))
            .any(|part| {
                let mut params = part.split(';');
                params
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case(media))
                    && params.all(|param| match param.split_once('=') {
                        Some((name, value)) if name.trim().eq_ignore_ascii_case("q") => value
                            .trim()
                            .parse::<f32>()
                            .is_ok_and(|n| n > 0.0 && n <= 1.0),
                        _ => true,
                    })
            })
    };
    if !accepts("application/json") || !accepts("text/event-stream") {
        return Err(error_response(
            406,
            "MCP clients must accept application/json and text/event-stream",
        )
        .1);
    }
    Ok(())
}

pub(super) fn respond(config: &ProxyConfig, body: &[u8]) -> (u16, Response<BodyReader>) {
    let Ok(mut request) = tokenfold_core::safety::parse_unambiguous_json(body) else {
        return json_response(
            400,
            &json!({"jsonrpc":"2.0","error":{"code":-32700,"message":"invalid JSON"}}),
        );
    };
    if request["jsonrpc"] != "2.0"
        || !request["method"].is_string()
        || request
            .get("id")
            .is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        || request
            .get("params")
            .is_some_and(|params| !params.is_object())
        || request.get("result").is_some()
        || request.get("error").is_some()
    {
        return json_response(
            400,
            &json!({"jsonrpc":"2.0","error":{"code":-32600,"message":"invalid MCP request"}}),
        );
    }
    if request["method"] == "initialize"
        && !request["params"]["protocolVersion"]
            .as_str()
            .is_some_and(supported)
    {
        request["params"]["protocolVersion"] = mcp::PROTOCOL_VERSION.into();
    }
    let retention = &config.retrieval_retention;
    let settings = mcp::CompressionSettings {
        default_target: config.target_tokens,
        default_keep_ratio: config.default_keep_ratio,
        retrieval_ttl_flag: retention.ttl_seconds,
        deadline_ms: config.deadline_ms,
        thresholds: config.thresholds,
        reserve_output_tokens: config.reserve_output_tokens,
        role_policy: config.role_policy,
        tool_policy: config.tool_policy.clone(),
        disabled: config.disabled_compressors.clone(),
        task_scope: tokenfold_core::budget::TaskScope::All,
        experimental: false,
        enable: Vec::new(),
        store: Some(config.retrieval_store.clone()),
        retention: Some(RetrievalRetention {
            ttl_seconds: retention.ttl_seconds,
            max_store_bytes: retention.max_store_bytes,
            gc_interval_secs: retention.gc_interval_secs,
        }),
        representation: config.representation,
    };
    let (status, mut response) = match mcp::handle_request(
        &request,
        &config.analytics,
        &settings,
        &config.retrieval_activity,
        None,
    ) {
        Some(reply) => json_response(200, &reply),
        None => text_response(202, ""),
    };
    response.add_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
    (status, response)
}
