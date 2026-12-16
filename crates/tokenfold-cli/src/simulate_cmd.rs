use clap::{Args, ValueEnum};
use serde_json::{Map, Value, json};

use crate::{GlobalFlags, Input, TokenFoldError, json_compact, read_input};

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
enum Protocol {
    OpenaiChat,
    OpenaiResponses,
    AnthropicMessages,
    /// Lossless newest-turn Gemini function responses; local counts are estimates.
    GeminiGenerate,
}

impl Protocol {
    fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiChat => "openai_chat",
            Self::OpenaiResponses => "openai_responses",
            Self::AnthropicMessages => "anthropic_messages",
            Self::GeminiGenerate => "gemini_generate",
        }
    }
}

#[derive(Args)]
pub(crate) struct SimulateArgs {
    #[arg(default_value = "-")]
    input: Input,
    /// Treat input as a provider request instead of JSON data.
    #[arg(long, conflicts_with_all = ["format", "json_value"])]
    protocol: Option<Protocol>,
    /// Parse and validate a typed JSON value, as opposed to preparing its source text.
    #[arg(long)]
    json_value: bool,
    /// SDK detector hint for standalone text or data.
    #[arg(long)]
    format: Option<String>,
    /// Optional token target used by the existing SDK planner.
    #[arg(long)]
    target_tokens: Option<usize>,
    /// Local model used for token accounting; never contacts a provider.
    #[arg(long)]
    model: Option<String>,
    /// Optional local preparation deadline in milliseconds.
    #[arg(long)]
    deadline_ms: Option<u64>,
}

pub(crate) fn run(args: SimulateArgs, global: &GlobalFlags) -> Result<i32, TokenFoldError> {
    if global.experimental
        || global.task_scope.is_some()
        || !global.enable.is_empty()
        || global.retrieval_ttl_secs.is_some()
    {
        return Err(TokenFoldError::InvalidInput(
            "simulate accepts lossless SDK policy, not experimental, task-scope, enable, or retrieval flags".into(),
        ));
    }
    let text = String::from_utf8(read_input(&args.input, "simulation input")?)
        .map_err(|_| TokenFoldError::InvalidInput("simulation input must be UTF-8".into()))?;
    let mut options = Map::new();
    if let Some(format) = args.format {
        options.insert("format".into(), format.into());
    }
    if let Some(target) = args.target_tokens {
        options.insert("target_tokens".into(), target.into());
    }
    if let Some(model) = args.model {
        options.insert("model".into(), model.into());
    }
    if let Some(deadline) = args.deadline_ms {
        options.insert("policy".into(), json!({ "deadline_ms": deadline }));
    }
    if !global.compressors.is_empty() {
        options.insert("compressors".into(), json!(global.compressors));
    }
    if !global.disable.is_empty() {
        options.insert("disable".into(), json!(global.disable));
    }
    if global.representation_explicit {
        options.insert("representation".into(), json!(global.representation));
    }
    let config = if let Some(path) = &global.config {
        let path = path.to_str().ok_or_else(|| {
            TokenFoldError::ConfigError("simulation config path must be UTF-8".into())
        })?;
        json!({ "config_path": path })
    } else {
        json!({})
    };
    let client = tokenfold_adapters::sdk::SdkClient::open(&config.to_string())
        .map_err(|_| TokenFoldError::ConfigError("invalid simulation configuration".into()))?;
    let report = if let Some(protocol) = args.protocol {
        tokenfold_adapters::sdk::simulate_request(
            &client,
            &json!({ "protocol": protocol.as_str(), "request": text, "options": options })
                .to_string(),
        )?
    } else {
        let input = if args.json_value {
            let value: Value = tokenfold_core::safety::parse_unambiguous_json(text.as_bytes())
                .map_err(|_| {
                    TokenFoldError::InvalidInput("invalid simulation JSON value".into())
                })?;
            json!({ "kind": "json", "value": value })
        } else {
            json!({ "kind": "text", "text": text })
        };
        client.simulate(
            &json!({ "input": input, "options": options }).to_string(),
            None,
        )?
    };
    println!("{}", json_compact(&report)?);
    Ok(0)
}
