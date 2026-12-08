//! Private entry points shared by both binding crates.

pub use tokenfold_core::sdk::prepare_json;

pub fn prepare_request_json(wire: &str) -> serde_json::Result<String> {
    tokenfold_core::sdk::prepare_provider_json(wire, crate::observation::prepare_sdk_request)
}
