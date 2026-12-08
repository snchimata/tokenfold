//! Private entry points shared by both binding crates.

use std::time::Instant;
use tokenfold_core::fit::{CancellationToken, FitAction};

use crate::select_runtime::{
    OriginalScoringGroup, OriginalScoringRequest, RuntimeError, ScoreTicket, ScorerDispatcher,
};

pub use tokenfold_core::sdk::{PrepareSession, prepare_json, restore_json};

pub fn prepare_request_json(wire: &str) -> serde_json::Result<String> {
    tokenfold_core::sdk::prepare_provider_json(wire, crate::observation::prepare_sdk_request)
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
