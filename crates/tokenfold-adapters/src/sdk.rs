//! Private entry points shared by both binding crates.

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
