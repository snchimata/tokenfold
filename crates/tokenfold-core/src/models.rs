//! Dated model limits and tokenizer metadata. Unknown IDs are never guessed.

use std::{borrow::Cow, collections::BTreeMap, path::Path, sync::OnceLock};

use serde::Deserialize;

use crate::{CompressionPolicy, InputFormat, TokenFoldError};

const BUNDLED: &str = include_str!("../models.toml");

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelProvider {
    OpenAi,
    Anthropic,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelTokenizer {
    O200kBase,
    Cl100kBase,
    Estimated,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelSpec {
    pub provider: ModelProvider,
    pub tokenizer: ModelTokenizer,
    /// Exact tokenizer for the actual text, not a claim about provider request framing.
    pub is_exact: bool,
    pub context_tokens: usize,
    pub max_output_tokens: usize,
}

impl ModelSpec {
    pub fn reserved_input_target(&self, policy: &CompressionPolicy) -> Option<usize> {
        if policy.reserve_output_tokens == 0 {
            return None;
        }
        let available = self
            .context_tokens
            .saturating_sub(policy.reserve_output_tokens);
        Some(
            policy
                .target_tokens
                .map_or(available, |target| target.min(available)),
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRegistry {
    /// Date of the bundled provider limits; overrides do not change it.
    pub as_of: String,
    models: BTreeMap<String, ModelSpec>,
}

impl ModelRegistry {
    /// Load the bundled limits and replace/add exact model IDs from `models.toml` in a trusted directory.
    pub fn load(config_dir: Option<&Path>) -> Result<Self, TokenFoldError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Overrides {
            models: BTreeMap<String, ModelSpec>,
        }
        let mut registry: Self = toml::from_str(BUNDLED).map_err(|error| {
            TokenFoldError::ConfigError(format!("bundled model table: {error}"))
        })?;
        if let Some(dir) = config_dir {
            let path = dir.join("models.toml");
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    let overrides: Overrides = toml::from_str(&text).map_err(|error| {
                        TokenFoldError::ConfigError(format!(
                            "invalid model override at {}: {}",
                            path.display(),
                            error.message()
                        ))
                    })?;
                    registry.models.extend(overrides.models);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(TokenFoldError::ConfigError(format!(
                        "cannot read model override at {}: {error}",
                        path.display()
                    )));
                }
            }
        }
        for model in registry.models.values() {
            if model.max_output_tokens == 0
                || model.max_output_tokens > model.context_tokens
                || (model.tokenizer == ModelTokenizer::Estimated && model.is_exact)
            {
                return Err(TokenFoldError::ConfigError(
                    "model context, output limit, or tokenizer exactness is inconsistent".into(),
                ));
            }
        }
        Ok(registry)
    }

    pub fn get(&self, model: &str) -> Option<&ModelSpec> {
        self.models.get(model)
    }
}

/// Return an adjusted target only when a nonzero reserve applies to a known provider model.
pub fn reserved_input_target(
    format: InputFormat,
    body: &[u8],
    policy: &CompressionPolicy,
) -> Result<Option<usize>, TokenFoldError> {
    if policy.reserve_output_tokens == 0 {
        return Ok(None);
    }
    Ok(model_for_request(format, body)?.and_then(|model| model.reserved_input_target(policy)))
}

/// Match only an unambiguous model ID for the declared provider protocol.
pub fn model_for_request(
    format: InputFormat,
    body: &[u8],
) -> Result<Option<&'static ModelSpec>, TokenFoldError> {
    let provider = match format {
        InputFormat::OpenAiJson => ModelProvider::OpenAi,
        InputFormat::AnthropicJson => ModelProvider::Anthropic,
        _ => return Ok(None),
    };
    if !body.trim_ascii_start().starts_with(b"{") {
        return Ok(None);
    }
    // A typed root field rejects duplicate model keys instead of assuming which one wins.
    #[derive(Deserialize)]
    struct NamedModel<'a> {
        #[serde(borrow)]
        model: Option<Cow<'a, str>>,
    }
    let Ok(NamedModel { model: Some(name) }) = serde_json::from_slice(body) else {
        return Ok(None);
    };
    static REGISTRY: OnceLock<Result<ModelRegistry, String>> = OnceLock::new();
    let registry = REGISTRY
        .get_or_init(|| {
            ModelRegistry::load(crate::config::model_config_dir().as_deref()).map_err(|error| {
                match error {
                    TokenFoldError::ConfigError(message) => message,
                    _ => error.to_string(),
                }
            })
        })
        .as_ref()
        .map_err(|message| TokenFoldError::ConfigError(message.clone()))?;
    Ok(registry
        .get(&name)
        .filter(|model| model.provider == provider))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_model_limits_are_dated_and_only_match_known_ids() {
        let models = ModelRegistry::load(None).unwrap();
        assert_eq!(models.as_of, "2026-12-07");
        let openai = models.get("gpt-4o-2024-08-06").unwrap();
        assert_eq!(openai.context_tokens, 128_000);
        assert_eq!(openai.max_output_tokens, 16_384);
        assert_eq!(openai.tokenizer, ModelTokenizer::O200kBase);
        let anthropic = models.get("claude-sonnet-4-6").unwrap();
        assert!(!anthropic.is_exact);
        assert!(models.get("gpt-4o-unknown").is_none());
    }

    #[test]
    fn a_duplicate_model_field_or_generic_json_does_not_set_a_reserve_target() {
        let policy = CompressionPolicy::builder()
            .reserve_output_tokens(4096)
            .build()
            .unwrap();
        for (format, body) in [
            (
                InputFormat::OpenAiJson,
                br#"{"model":"unknown","model":"gpt-4o"}"#.as_slice(),
            ),
            (
                InputFormat::Json,
                br#"{"model":"gpt-4o","messages":[]}"#.as_slice(),
            ),
        ] {
            assert_eq!(reserved_input_target(format, body, &policy).unwrap(), None);
        }
    }
}
