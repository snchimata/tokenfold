use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use clap::Subcommand;
use serde_json::json;
use tokenfold_core::{TokenFoldError, config::AnalyticsSettings, stats::LedgerStore};

use crate::{GlobalFlags, json_pretty};

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Show whether local analytics is enabled. Nothing is uploaded.
    Show,
    /// Export coarse local analytics for review. Nothing is uploaded.
    Export {
        /// Explicitly consent to creating an anonymous export file.
        #[arg(long, required = true)]
        anonymous: bool,
        /// Create this file; never replace an existing file.
        #[arg(long, value_name = "PATH")]
        output: PathBuf,
    },
}

pub(crate) fn run(global: &GlobalFlags, action: Action) -> Result<i32, TokenFoldError> {
    let settings = AnalyticsSettings::load_host(global.config.as_deref())?;
    match action {
        Action::Show => {
            if global.json {
                println!(
                    "{}",
                    json_pretty(&json!({
                        "automatic_upload": false, "local_analytics_enabled": settings.enabled,
                    }))?
                );
            } else {
                let state = if settings.enabled {
                    "enabled"
                } else {
                    "disabled"
                };
                println!("Automatic uploads: none\nLocal analytics: {state}");
            }
        }
        Action::Export {
            anonymous: _,
            output,
        } => {
            let ledger = LedgerStore::new(settings.ledger_path);
            ledger.validate_export_destination(&output)?;
            let activity = if settings.enabled {
                ledger.anonymous_activity()?
            } else {
                None
            };
            let body = json_pretty(&json!({"schema_version": "1.0", "activity": activity}))? + "\n";
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(output)?;
            file.write_all(body.as_bytes())?;
            if !global.quiet {
                println!("Wrote local telemetry export. Nothing was uploaded.");
            }
        }
    }
    Ok(0)
}
