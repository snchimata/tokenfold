//! Private entry points shared by both binding crates.

use std::time::Instant;
use tokenfold_core::{
    fit::{CancellationToken, FitAction},
    sdk::{ProviderRestoreError, RestoreProtocol},
};

use crate::select_runtime::{
    OriginalScoringGroup, OriginalScoringRequest, RuntimeError, ScoreTicket, ScorerDispatcher,
};

pub use tokenfold_core::sdk::{PrepareSession, SdkCancellation, SdkClient, prepare_json};

pub fn restore_json(wire: &str) -> serde_json::Result<String> {
    tokenfold_core::sdk::restore_json_with_provider(wire, restore_provider)
}

pub fn client_restore_json(client: &SdkClient, wire: &str) -> serde_json::Result<String> {
    client.restore_json_with_provider(wire, restore_provider)
}

fn restore_provider(protocol: RestoreProtocol, text: &str) -> Result<String, ProviderRestoreError> {
    use crate::{
        AdapterFormat,
        dedup::{BlockError, expand_line_blocks},
    };
    let format = match protocol {
        RestoreProtocol::OpenAiChat => AdapterFormat::OpenAiChat,
        RestoreProtocol::OpenAiResponses => AdapterFormat::OpenAiResponses,
        RestoreProtocol::AnthropicMessages => AdapterFormat::AnthropicMessages,
    };
    let expanded = expand_line_blocks(format, text.as_bytes()).map_err(|error| match error {
        BlockError::OverLimit => ProviderRestoreError::TooLarge,
        BlockError::InvalidFrame | BlockError::Deadline => ProviderRestoreError::BadOption,
    })?;
    String::from_utf8(expanded).map_err(|_| ProviderRestoreError::BadOption)
}

/// Simulate a provider request with the same adapter as native SDK Observe.
pub fn simulate_request(
    client: &SdkClient,
    wire: &str,
) -> Result<tokenfold_core::report::SimulationReport, tokenfold_core::TokenFoldError> {
    client.simulate(wire, Some(crate::observation::prepare_sdk_simulation))
}

pub fn prepare_request_json(wire: &str) -> serde_json::Result<String> {
    tokenfold_core::sdk::prepare_provider_json(wire, crate::observation::prepare_sdk_request)
}

pub fn client_prepare_request_json(client: &SdkClient, wire: &str) -> serde_json::Result<String> {
    client_prepare_request_json_until(client, wire, None)
}

pub fn client_prepare_request_json_until(
    client: &SdkClient,
    wire: &str,
    cancellation: Option<&SdkCancellation>,
) -> serde_json::Result<String> {
    client.prepare_provider_json_until(wire, crate::observation::prepare_sdk_request, cancellation)
}

pub fn client_prepare_wrapper_json(client: &SdkClient, wire: &str) -> serde_json::Result<String> {
    client.prepare_wrapper_json(wire, wrapper_adapter)
}

pub fn client_protection_units_json(
    client: &SdkClient,
    wire: &str,
    wrapper: bool,
    stepped: bool,
) -> serde_json::Result<String> {
    let adapter: tokenfold_core::sdk::ProviderAdapter = if wrapper {
        wrapper_adapter
    } else {
        crate::observation::prepare_sdk_request
    };
    client.protection_units_json(wire, adapter, wrapper, stepped)
}

fn wrapper_adapter(
    protocol: &str,
    payload: tokenfold_core::sdk::ProviderPayload<'_>,
    policy: &tokenfold_core::CompressionPolicy,
    mode: tokenfold_core::report::SupportMode,
    stepped: bool,
    start: Instant,
) -> Result<tokenfold_core::sdk::ProviderPreparation, tokenfold_core::sdk::ProviderError> {
    let tokenfold_core::sdk::ProviderPayload::Wire(payload) = payload else {
        return Err(tokenfold_core::sdk::ProviderError::BadOption);
    };
    if !matches!(
        protocol,
        "openai_chat" | "openai_responses" | "anthropic_messages"
    ) {
        return Err(tokenfold_core::sdk::ProviderError::BadOption);
    }
    crate::observation::prepare_sdk_wrapper(protocol, payload, policy, mode, stepped, start)
}

pub fn client_begin_prepare(
    client: &SdkClient,
    wire: &str,
    counter_id: &str,
    request: bool,
) -> Result<PrepareSession, &'static str> {
    if request {
        client.begin_provider(wire, counter_id, crate::observation::prepare_sdk_request)
    } else {
        client.begin_prepare(wire, counter_id)
    }
}

/// Serialize the app-owned tool definition; unsupported SDK protocols return no definition.
pub fn retrieve_tool_json(protocol: &str) -> Option<String> {
    use crate::AdapterFormat;
    let format = match protocol {
        "openai_chat" => AdapterFormat::OpenAiChat,
        "openai_responses" => AdapterFormat::OpenAiResponses,
        "anthropic_messages" => AdapterFormat::AnthropicMessages,
        _ => return None,
    };
    crate::tools::retrieve_tool(format).map(|tool| tool.to_string())
}

pub fn begin_prepare(
    wire: &str,
    counter_id: &str,
    request: bool,
) -> Result<PrepareSession, &'static str> {
    if request {
        PrepareSession::begin_provider(wire, counter_id, crate::observation::prepare_sdk_request)
    } else {
        PrepareSession::begin(wire, counter_id)
    }
}

/// Submit only a native score action for this already approved local dispatcher.
pub fn submit_score_action(
    dispatcher: &ScorerDispatcher,
    action: FitAction,
    cancellation: CancellationToken,
    deadline: Instant,
) -> Result<ScoreTicket, RuntimeError> {
    let FitAction::Score {
        scorer,
        query,
        groups,
        ..
    } = action
    else {
        return Err(RuntimeError::Config);
    };
    if scorer != dispatcher.scorer_info() {
        return Err(RuntimeError::Config);
    }
    cancellation.check().map_err(|_| RuntimeError::Cancelled)?;
    if deadline <= Instant::now() {
        return Err(RuntimeError::QueueTimeout);
    }
    dispatcher.submit(
        OriginalScoringRequest {
            query,
            groups: groups
                .into_iter()
                .map(|group| OriginalScoringGroup {
                    id: group.id,
                    text: group.scoring_text,
                })
                .collect(),
        },
        cancellation,
        deadline,
    )
}
