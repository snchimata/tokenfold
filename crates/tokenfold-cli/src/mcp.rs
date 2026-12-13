//! Newline-delimited MCP JSON-RPC. Workspace access is opt-in and stdio only.

use std::io::{BufRead, Write};
use std::path::Path;

use serde_json::{Value, json};
use tokenfold_adapters::mcp::{CompressionSettings, WorkspaceRead, handle_request};
use tokenfold_core::config::{AnalyticsSettings, CompressorControls, PolicySection};
use tokenfold_core::stats::RetrievalActivity;
use tokenfold_core::{Representation, TokenFoldError};

use crate::config::{CliOverrides, FeatureSelection};

mod read;

impl WorkspaceRead for read::WorkspaceRead {
    fn descriptor(&self) -> Value {
        read::descriptor()
    }

    fn run(&self, arguments: Value) -> Result<Value, &'static str> {
        read::WorkspaceRead::run(self, arguments)
    }
}

pub fn serve(
    config: Option<&Path>,
    overrides: &CliOverrides,
    representation: Representation,
) -> Result<i32, TokenFoldError> {
    let read = read::WorkspaceRead::load()?;
    let analytics = AnalyticsSettings::load_host(config)?;
    let host_policy = PolicySection::load_host(config)?;
    let profile = host_policy.savings_defaults()?;
    let selection = FeatureSelection::load_host(config, overrides)?;
    let compression = CompressionSettings {
        default_target: profile.as_ref().and_then(|p| p.target_tokens),
        default_keep_ratio: host_policy.default_keep_ratio(profile.as_ref())?,
        retrieval_ttl_flag: overrides.retrieval_ttl_seconds,
        deadline_ms: host_policy.deadline_ms()?,
        thresholds: host_policy.thresholds,
        reserve_output_tokens: host_policy.reserve_output_tokens,
        role_policy: host_policy.role_policy,
        tool_policy: host_policy.tool_policy()?,
        disabled: CompressorControls::load_host(config)?
            .resolve(&overrides.compressors, &overrides.disable)?,
        task_scope: selection.task_scope,
        experimental: selection.experimental,
        enable: selection.enable,
        store: None,
        retention: None,
        representation,
    };
    let _maintenance = analytics.start_maintenance();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let retrieval = RetrievalActivity::default();
    for line in stdin.lock().lines() {
        let line = line.map_err(TokenFoldError::Io)?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                write_message(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": {"code": -32700, "message": format!("parse error: {e}")}
                    }),
                )?;
                continue;
            }
        };
        if let Some(response) = handle_request(
            &request,
            &analytics,
            &compression,
            &retrieval,
            read.as_ref().map(|read| read as &dyn WorkspaceRead),
        ) {
            write_message(&mut stdout, &response)?;
        }
    }
    Ok(0)
}

fn write_message(stdout: &mut impl Write, value: &Value) -> Result<(), TokenFoldError> {
    writeln!(stdout, "{value}").map_err(TokenFoldError::Io)?;
    stdout.flush().map_err(TokenFoldError::Io)
}
