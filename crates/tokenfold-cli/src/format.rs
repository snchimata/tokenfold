use clap::ValueEnum;
use tokenfold_core::InputFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    Auto,
    #[value(alias = "openai_json")]
    Openai,
    #[value(alias = "anthropic_json")]
    Anthropic,
    /// Generic JSON data (not an LLM message payload).
    Json,
    #[value(alias = "plain_text")]
    Text,
    #[value(alias = "command_output")]
    Command,
    #[value(alias = "git_diff")]
    Diff,
}

impl FormatArg {
    pub fn to_input_format(self) -> InputFormat {
        match self {
            FormatArg::Auto => InputFormat::Auto,
            FormatArg::Openai => InputFormat::OpenAiJson,
            FormatArg::Anthropic => InputFormat::AnthropicJson,
            FormatArg::Json => InputFormat::Json,
            FormatArg::Text => InputFormat::PlainText,
            FormatArg::Command => InputFormat::CommandOutput,
            FormatArg::Diff => InputFormat::GitDiff,
        }
    }

    /// Accepts both the short CLI flag spellings ("openai") and the long report-label
    /// spellings ("openai_json") that appear in `tokenfold.toml`/env docs.
    pub fn parse(s: &str) -> Result<Self, String> {
        <FormatArg as ValueEnum>::from_str(s, true)
    }
}
