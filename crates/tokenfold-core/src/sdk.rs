//! Internal native wire contract for 0.7 bindings. The Fit API remains independent.

use serde::{Deserialize, Serialize};

use crate::report::CompressionReport;
use crate::{CompressionInput, CompressionPolicy, Fidelity, InputFormat, Representation};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareCall {
    input: PrepareInput,
    #[serde(default)]
    options: PrepareOptions,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PrepareInput {
    Text { text: String },
    Json { value: serde_json::Value },
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Optimize,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    #[default]
    Auto,
    Json,
    Text,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PreparePolicy {
    deadline_ms: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PrepareOptions {
    mode: Mode,
    format: Format,
    fidelity: Fidelity,
    representation: Representation,
    target_tokens: Option<usize>,
    require_target: bool,
    compressors: Option<Vec<String>>,
    disable: Vec<String>,
    policy: PreparePolicy,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Code {
    BadOption,
    NotJson,
    NeedsStore,
    Unmet,
    Unknown,
    Internal,
}

#[derive(Serialize)]
struct ErrorData {
    code: Code,
    class: &'static str,
    message: &'static str,
    retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<Box<CompressionReport>>,
}

impl ErrorData {
    fn new(code: Code) -> Self {
        let (class, message) = match code {
            Code::BadOption => ("input_error", "invalid or unsupported prepare option"),
            Code::NotJson => ("input_error", "input is not supported JSON"),
            Code::NeedsStore => ("unavailable_error", "reversible preparation needs a store"),
            Code::Unmet => ("budget_error", "required token target was not met"),
            Code::Unknown => (
                "budget_error",
                "required token target could not be verified",
            ),
            Code::Internal => ("tokenfold_error", "native preparation failed"),
        };
        Self {
            code,
            class,
            message,
            retryable: false,
            receipt: None,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Budget {
    Met,
    Unmet,
    Unknown,
}

#[derive(Serialize)]
struct Decision {
    output: String,
    kind: String,
    mode: Mode,
    fidelity: Fidelity,
    changed: bool,
    reason: Option<String>,
    tokens_before: usize,
    tokens_after: usize,
    saved: usize,
    exact: bool,
    budget_status: Option<Budget>,
    receipt: CompressionReport,
}

/// One-shot lossless preparation with the built-in counter; both bindings use this same wire.
pub fn prepare_json(wire: &str) -> serde_json::Result<String> {
    #[derive(Serialize)]
    struct Refusal {
        error: ErrorData,
    }
    match serde_json::from_str(wire)
        .map_err(|_| ErrorData::new(Code::BadOption))
        .and_then(prepare)
    {
        Ok(decision) => serde_json::to_string(&decision),
        Err(error) => serde_json::to_string(&Refusal { error }),
    }
}

fn prepare(call: PrepareCall) -> Result<Decision, ErrorData> {
    let PrepareCall { input, options } = call;
    let bad_option = |_| ErrorData::new(Code::BadOption);
    match options.fidelity {
        Fidelity::Lossless => {}
        Fidelity::Reversible => return Err(ErrorData::new(Code::NeedsStore)),
        Fidelity::Lossy => return Err(ErrorData::new(Code::BadOption)),
    }
    let mut builder = CompressionPolicy::builder()
        .fidelity(options.fidelity)
        .representation(options.representation)
        .require_target(options.require_target);
    if let Some(target) = options.target_tokens {
        if target as u64 > crate::fit::MAX_SAFE_INTEGER {
            return Err(ErrorData::new(Code::BadOption));
        }
        builder = builder.target_tokens(target);
    }
    if let Some(deadline) = options.policy.deadline_ms {
        builder = builder.deadline_ms(deadline);
    }
    if let Some(allowed) = &options.compressors {
        builder = builder.restrict_compressors(allowed).map_err(bad_option)?;
    }
    for id in options.disable {
        builder = builder.disable(id);
    }
    let policy = builder.build().map_err(bad_option)?;

    let (text, typed) = match input {
        PrepareInput::Text { text } => (text, false),
        PrepareInput::Json { value } => {
            let value = crate::fit::canonical_json_snapshot(value)
                .map_err(|_| ErrorData::new(Code::NotJson))?;
            (
                serde_json::to_string(&value).map_err(|_| ErrorData::new(Code::NotJson))?,
                true,
            )
        }
    };
    let (kind, format) = match options.format {
        Format::Text => ("text".into(), InputFormat::PlainText),
        Format::Json => ("json".into(), InputFormat::Json),
        Format::Auto if typed => ("json".into(), InputFormat::Json),
        Format::Auto => match crate::router::detect(text.as_bytes()) {
            crate::router::ContentKind::Json | crate::router::ContentKind::JsonMessages => {
                ("json".into(), InputFormat::Json)
            }
            kind => (kind.to_string(), InputFormat::PlainText),
        },
    };
    let output = crate::compress(
        CompressionInput {
            format,
            bytes: text.as_bytes().to_vec(),
        },
        &policy,
    )
    .map_err(|error| {
        ErrorData::new(match error {
            crate::TokenFoldError::InvalidInput(_) if format == InputFormat::Json => Code::NotJson,
            _ => Code::Internal,
        })
    })?;
    let report = output.report;
    let exact = report.estimator.is_exact;
    let budget_status = options.target_tokens.map(|_| {
        if !exact {
            Budget::Unknown
        } else if report.meets_exact_target() {
            Budget::Met
        } else {
            Budget::Unmet
        }
    });
    if options.require_target && !report.meets_exact_target() {
        let mut error = ErrorData::new(if exact { Code::Unmet } else { Code::Unknown });
        error.receipt = Some(Box::new(report));
        return Err(error);
    }
    let changed = output.bytes != text.as_bytes();
    let reason = report
        .bypass
        .as_ref()
        .map(|bypass| bypass.reason.clone())
        .or_else(|| {
            (!changed).then(|| {
                if format == InputFormat::Json
                    && crate::safety::validated_json_matches_minified(
                        text.as_bytes(),
                        text.as_bytes(),
                        || false,
                    )
                {
                    "already_compact"
                } else {
                    "unchanged"
                }
                .into()
            })
        });
    Ok(Decision {
        output: String::from_utf8(output.bytes).map_err(|_| ErrorData::new(Code::Internal))?,
        kind,
        mode: options.mode,
        fidelity: options.fidelity,
        changed,
        reason,
        tokens_before: report.original_tokens,
        tokens_after: report.compressed_tokens,
        saved: report.saved_tokens,
        exact,
        budget_status,
        receipt: report,
    })
}
