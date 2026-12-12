//! Local diagnostics shared by the CLI and the two in-process bindings.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tokenfold_core::{
    paths,
    retrieval_store::RetrievalStore,
    sdk::{SdkClient, sdk_off},
    stats::LedgerStore,
    token_estimator::TiktokenEstimator,
};

#[derive(Clone, Copy, Serialize)]
struct Check {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

const OK: Check = Check {
    status: "ok",
    reason: None,
};

fn failed(reason: &'static str) -> Check {
    Check {
        status: "failed",
        reason: Some(reason),
    }
}

fn not_run(reason: &'static str) -> Check {
    Check {
        status: "not_run",
        reason: Some(reason),
    }
}

#[derive(Serialize)]
struct Platform {
    os: &'static str,
    arch: &'static str,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum RuntimeName {
    Python,
    Node,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    name: RuntimeName,
    version: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct ProviderSdks {
    #[serde(skip_serializing_if = "Option::is_none")]
    openai: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    anthropic: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostFacts {
    runtime: Runtime,
    #[serde(default)]
    provider_sdks: ProviderSdks,
}

#[derive(Serialize)]
pub struct DoctorReport {
    native_version: &'static str,
    platform: Platform,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<Runtime>,
    provider_sdks: ProviderSdks,
    sdk_off: bool,
    checks: BTreeMap<&'static str, Check>,
}

fn directory(path: &Path) -> Check {
    if !path.is_absolute() {
        return not_run("path_unavailable");
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if ordinary_directory(&metadata) => (),
        Ok(_) => return failed("not_directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => return not_run("not_created"),
        Err(_) => return failed("not_writable"),
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_nanos();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let probe = path.join(format!(
        ".tokenfold-doctor-{}-{nonce}-{id}",
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let Ok(file) = options.open(&probe) else {
        return failed("not_writable");
    };
    drop(file);
    if fs::remove_file(probe).is_ok() {
        OK
    } else {
        failed("probe_cleanup_failed")
    }
}

fn ordinary_directory(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_dir()
}

/// Perform bounded local checks without opening a store, creating a ledger, or launching tools.
pub fn local(
    data: &Path,
    store: Option<&RetrievalStore>,
    ledger: &Path,
    tokenizer_available: bool,
) -> DoctorReport {
    let store = match store {
        Some(RetrievalStore::Memory(_)) => OK,
        Some(RetrievalStore::Filesystem { root }) => directory(root),
        None => not_run("not_configured"),
    };
    let ledger = if !ledger.is_absolute() {
        not_run("path_unavailable")
    } else {
        match LedgerStore::new(ledger).try_existing_lock() {
            Ok(Some(true)) => OK,
            Ok(Some(false)) => Check {
                status: "warning",
                reason: Some("busy"),
            },
            Ok(None) => not_run("not_created"),
            Err(error) if error.kind() == ErrorKind::Unsupported => not_run("lock_unverifiable"),
            Err(_) => failed("lock_unavailable"),
        }
    };
    DoctorReport {
        native_version: env!("CARGO_PKG_VERSION"),
        platform: Platform {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
        },
        runtime: None,
        provider_sdks: ProviderSdks::default(),
        sdk_off: sdk_off(),
        checks: BTreeMap::from([
            ("data_dir", directory(data)),
            ("store", store),
            ("ledger_lock", ledger),
            (
                "tokenizer",
                if tokenizer_available {
                    OK
                } else {
                    failed("unavailable")
                },
            ),
            ("select_runtime", not_run("not_configured")),
        ]),
    }
}

fn version(value: &str) -> bool {
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let mut fields = value.split('.');
    value.len() <= 64
        && fields.next().is_some_and(numeric)
        && fields.next().is_some_and(numeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        && !tokenfold_core::transforms::redaction::contains_secret(value.as_bytes())
}

/// Hosts supply only runtime/package versions; all paths and checks are determined by Rust.
#[doc(hidden)]
pub fn sdk_json(client: &SdkClient, facts: &str) -> serde_json::Result<String> {
    if facts.len() > 1024 {
        return Err(serde_json::Error::io(ErrorKind::InvalidInput.into()));
    }
    let HostFacts {
        mut runtime,
        mut provider_sdks,
    } = serde_json::from_str(facts)?;
    if !version(&runtime.version) {
        runtime.version = "unknown".into();
    }
    provider_sdks.openai = provider_sdks.openai.filter(|value| version(value));
    provider_sdks.anthropic = provider_sdks.anthropic.filter(|value| version(value));

    let store = client.doctor_store();
    let data = match store {
        Some(RetrievalStore::Filesystem { root }) => root.parent().map(Path::to_path_buf),
        _ => None,
    }
    .unwrap_or_else(paths::data_dir);
    let mut report = local(
        &data,
        store,
        &data.join("ledger.db"),
        TiktokenEstimator::o200k_base().is_ok(),
    );
    report.runtime = Some(runtime);
    report.provider_sdks = provider_sdks;
    for name in ["proxy", "tls", "agent"] {
        report.checks.insert(name, not_run("cli_only"));
    }
    serde_json::to_string(&report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_version_diagnostics_never_echo_unvalidated_metadata() {
        let timestamp = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let data =
            std::env::temp_dir().join(format!("tf-doctor-{}-{timestamp}", std::process::id()));
        let client =
            SdkClient::open(&serde_json::json!({"store":true,"data_dir":data}).to_string())
                .unwrap();
        let report: serde_json::Value = serde_json::from_str(
            &sdk_json(
                &client,
                r#"{"runtime":{"name":"node","version":"1.2./version-canary"},"provider_sdks":{"openai":"2.18.0-rc.1","anthropic":"../../package-canary"}}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(report["runtime"]["version"], "unknown");
        assert_eq!(
            report["provider_sdks"],
            serde_json::json!({"openai":"2.18.0-rc.1"})
        );
        assert!(!report.to_string().contains("canary"));
        assert!(!data.exists());
    }
}
