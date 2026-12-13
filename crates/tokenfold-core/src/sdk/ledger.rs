//! Opt-in, process-independent SDK preparation counts. The ledger never receives a payload.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{Code, Decision, ErrorData};
use crate::fit::CountBasis;
use crate::report::SupportMode;
use crate::stats::{self, LedgerRecord, LedgerStore};

const MAX_BYTES: u64 = 16 * 1024 * 1024;

pub(super) struct SdkLedger(LedgerStore);

// Keep the rate at preparation time, without recording model IDs or request content.
#[derive(Serialize, Deserialize)]
struct SdkRow {
    #[serde(flatten)]
    row: LedgerRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_rate_nanos: Option<u64>,
}

#[derive(Default)]
pub(super) struct SavedCost {
    nanos: Option<u128>,
    unpriced: bool,
}

impl SavedCost {
    pub(super) fn record(&mut self, saved: u64, rate: Option<u64>) {
        if let Some(rate) = rate {
            let cost = u128::from(saved) * u128::from(rate);
            self.nanos = self.nanos.unwrap_or(0).checked_add(cost);
            self.unpriced |= self.nanos.is_none();
        } else {
            self.unpriced |= saved != 0;
        }
    }
}

impl Serialize for SavedCost {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let usd = self
            .nanos
            .filter(|_| !self.unpriced)
            .map(|n| n as f64 / 1e9);
        let mut fields = serializer.serialize_struct("SavedCost", 2)?;
        fields.serialize_field("saved_cost", &usd)?;
        fields.serialize_field("saved_cost_basis", &usd.map(|_| "estimated"))?;
        fields.end()
    }
}

#[derive(Default, Serialize)]
pub(super) struct Totals<'a> {
    window: Option<&'a str>,
    recorded_calls: u64,
    changed: u64,
    observed_calls: u64,
    tokens_before: u64,
    tokens_after: u64,
    saved: u64,
    would_save: u64,
    exact_calls: u64,
    #[serde(flatten)]
    cost: SavedCost,
}

impl SdkLedger {
    pub(super) fn new(data_dir: Option<PathBuf>) -> Result<Self, &'static str> {
        let path = data_dir.map_or_else(LedgerStore::default_path, |dir| dir.join("ledger.db"));
        if !path.is_absolute() {
            return Err("bad_option");
        }
        Ok(Self(LedgerStore::new(path)))
    }

    pub(super) fn record(&self, decision: &Decision) {
        let Some((before, after)) = decision.tokens_before.zip(decision.tokens_after) else {
            return;
        };
        if super::sdk_off() || decision.reason.as_deref() == Some("counter_unverified") {
            return;
        }
        let observed = decision.mode == SupportMode::Observe;
        let Ok(before) = usize::try_from(before) else {
            return;
        };
        let Ok(after) = usize::try_from(after) else {
            return;
        };
        let mut row = stats::record_from_report(
            &decision.receipt,
            stats::generate_request_id(),
            stats::format_unix_timestamp(stats::now_unix()),
            None,
        );
        row.surface = "sdk".into();
        row.status = if observed {
            "observed"
        } else if decision.changed {
            "compressed"
        } else {
            "passthrough"
        }
        .into();
        row.original_tokens = before;
        row.compressed_tokens = if observed { before } else { after };
        row.saved_tokens = before.saturating_sub(row.compressed_tokens);
        row.savings_pct = if before == 0 {
            0.0
        } else {
            row.saved_tokens as f64 / before as f64 * 100.0
        };
        row.projected_saved_tokens = observed
            .then_some(decision.would_save)
            .flatten()
            .and_then(|count| usize::try_from(count).ok());
        row.estimator_is_exact = Some(decision.receipt.sdk_accounting.as_ref().map_or(
            decision.exact,
            |counts| {
                counts.original.basis == CountBasis::Exact
                    && counts.output.basis == CountBasis::Exact
            },
        ));
        row.bypass_reason = None;
        let _ = self.0.try_append_sdk(&SdkRow {
            row,
            input_rate_nanos: decision.input_rate_nanos,
        });
    }

    pub(super) fn totals<'a>(&self, since: Option<&'a str>) -> Result<Totals<'a>, ErrorData> {
        let invalid = || ErrorData::new(Code::LedgerUnavailable);
        if since.is_some_and(|window| window.len() > 256) {
            return Err(ErrorData::new(Code::BadOption));
        }
        let window_secs = since
            .map(stats::parse_duration_secs)
            .transpose()
            .map_err(|_| ErrorData::new(Code::BadOption))?;
        let mut totals = Totals {
            window: since,
            ..Totals::default()
        };
        let path = self.0.path();
        let metadata = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(totals),
            Err(_) => return Err(invalid()),
        };
        if !stats::ordinary_probe_file(&metadata) || metadata.len() > MAX_BYTES {
            return Err(invalid());
        }
        let file = fs::File::open(path).map_err(|_| invalid())?;
        if !stats::ordinary_probe_file(&file.metadata().map_err(|_| invalid())?) {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid());
        }
        let now = stats::now_unix();
        for line in bytes
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        {
            let SdkRow {
                row,
                input_rate_nanos,
            } = serde_json::from_slice(line).map_err(|_| invalid())?;
            if row.surface != "sdk" {
                continue;
            }
            let exact = row.estimator_is_exact.ok_or_else(invalid)?;
            let observed = row.status == "observed";
            if !matches!(
                row.status.as_str(),
                "compressed" | "passthrough" | "observed"
            ) || row.saved_tokens != row.original_tokens.saturating_sub(row.compressed_tokens)
                || (observed && row.original_tokens != row.compressed_tokens)
                || (!observed && row.projected_saved_tokens.is_some())
                || row.timestamp.len() != 20
                || row.timestamp.as_bytes()[4] != b'-'
            {
                return Err(invalid());
            }
            let timestamp = stats::parse_timestamp_to_unix(&row.timestamp)
                .filter(|time| *time <= now && stats::format_unix_timestamp(*time) == row.timestamp)
                .ok_or_else(invalid)?;
            if window_secs.is_some_and(|limit| now - timestamp > limit) {
                continue;
            }
            if !observed {
                totals
                    .cost
                    .record(row.saved_tokens as u64, input_rate_nanos);
            }
            totals.recorded_calls += 1;
            totals.changed += u64::from(row.status == "compressed");
            totals.observed_calls += u64::from(observed);
            totals.exact_calls += u64::from(exact);
            for (sum, value) in [
                (&mut totals.tokens_before, row.original_tokens),
                (&mut totals.tokens_after, row.compressed_tokens),
                (&mut totals.saved, row.saved_tokens),
                (
                    &mut totals.would_save,
                    row.projected_saved_tokens.unwrap_or_default(),
                ),
            ] {
                *sum = sum.checked_add(value as u64).ok_or_else(invalid)?;
            }
        }
        Ok(totals)
    }
}
