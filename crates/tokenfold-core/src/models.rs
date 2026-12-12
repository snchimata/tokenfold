//! Dated model limits and tokenizer metadata. Unknown IDs are never guessed.

use std::{collections::BTreeMap, path::Path, sync::OnceLock};

use serde::{Deserialize, Serialize};

use crate::{CompressionPolicy, InputFormat, TokenFoldError};

const BUNDLED: &str = include_str!("../models.toml");

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelProvider {
    OpenAi,
    Anthropic,
    Gemini,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelTokenizer {
    O200kBase,
    Cl100kBase,
    Smollm2,
    Estimated,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelSpec {
    pub provider: ModelProvider,
    pub tokenizer: ModelTokenizer,
    /// Exact tokenizer for the actual text, not a claim about provider request framing.
    pub is_exact: bool,
    /// Shared context window, or the standalone input limit for Gemini.
    pub context_tokens: usize,
    pub max_output_tokens: usize,
}

impl ModelSpec {
    pub fn reserved_input_target(&self, policy: &CompressionPolicy) -> Option<usize> {
        if policy.reserve_output_tokens == 0 {
            return None;
        }
        let available = if self.provider == ModelProvider::Gemini {
            if policy.reserve_output_tokens > self.max_output_tokens {
                return Some(0);
            }
            self.context_tokens
        } else {
            self.context_tokens
                .saturating_sub(policy.reserve_output_tokens)
        };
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
            if model.context_tokens == 0
                || model.max_output_tokens == 0
                || (model.provider != ModelProvider::Gemini
                    && model.max_output_tokens > model.context_tokens)
                || (model.is_exact
                    && (model.tokenizer == ModelTokenizer::Estimated
                        || model.provider == ModelProvider::Gemini))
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
    Ok(model_for_request_with(format, body, None::<fn() -> bool>, true)?.flatten())
}

fn request_provider(format: InputFormat) -> Option<ModelProvider> {
    match format {
        InputFormat::OpenAiJson => Some(ModelProvider::OpenAi),
        InputFormat::AnthropicJson => Some(ModelProvider::Anthropic),
        _ => None,
    }
}

// A typed root field rejects duplicate model keys instead of assuming which one wins.
#[derive(Deserialize)]
struct NamedModel {
    model: Option<String>,
}

/// Bounded model lookup for an already validated JSON object. Outer `None` means interrupted.
#[doc(hidden)]
pub fn model_for_request_checked(
    format: InputFormat,
    body: &[u8],
    expired: impl FnMut() -> bool,
) -> Result<Option<Option<&'static ModelSpec>>, TokenFoldError> {
    model_for_request_with(format, body, Some(expired), true)
}

/// An SDK request uses bundled limits unless local model overrides were explicitly requested.
/// The outer option is absent only when the read is interrupted.
#[doc(hidden)]
pub fn model_for_request_with(
    format: InputFormat,
    body: &[u8],
    expired: Option<impl FnMut() -> bool>,
    use_overrides: bool,
) -> Result<Option<Option<&'static ModelSpec>>, TokenFoldError> {
    let Some(provider) = request_provider(format) else {
        return Ok(Some(None));
    };
    let named = match expired {
        Some(expired) => match crate::transforms::json::read_json_checked(body, expired) {
            Ok(None) => return Ok(None),
            Ok(named) => named,
            Err(_) => None,
        },
        None if body.trim_ascii_start().starts_with(b"{") => serde_json::from_slice(body).ok(),
        None => None,
    };
    let Some(NamedModel { model: Some(name) }) = named else {
        return Ok(Some(None));
    };
    let registry = if use_overrides {
        configured_registry()?
    } else {
        bundled_registry()?
    };
    Ok(Some(
        registry
            .get(&name)
            .filter(|model| model.provider == provider),
    ))
}

/// Resolve an exact model ID already selected by the caller's provider protocol.
pub fn model_for_id(
    provider: ModelProvider,
    name: &str,
) -> Result<Option<&'static ModelSpec>, TokenFoldError> {
    Ok(named_profile(name)?.filter(|model| model.provider == provider))
}

/// Resolve an explicit local accounting profile by its exact registry ID.
pub(crate) fn named_profile(name: &str) -> Result<Option<&'static ModelSpec>, TokenFoldError> {
    Ok(configured_registry()?.get(name))
}

/// Prepare the bundled BPE encoders needed by deadline-enabled forwarding.
pub fn prepare_forwarding_estimators() {
    crate::token_estimator::configured_estimator();
    #[cfg(feature = "tiktoken")]
    if configured_registry().is_ok_and(|registry| {
        registry
            .models
            .values()
            .any(|model| model.tokenizer == ModelTokenizer::Cl100kBase)
    }) {
        crate::token_estimator::bundled_encoding("cl100k_base");
    }
}

fn configured_registry() -> Result<&'static ModelRegistry, TokenFoldError> {
    static REGISTRY: OnceLock<Result<ModelRegistry, String>> = OnceLock::new();
    cached_registry(&REGISTRY, || {
        ModelRegistry::load(crate::paths::config_dir().as_deref())
    })
}

fn bundled_registry() -> Result<&'static ModelRegistry, TokenFoldError> {
    static REGISTRY: OnceLock<Result<ModelRegistry, String>> = OnceLock::new();
    cached_registry(&REGISTRY, || ModelRegistry::load(None))
}

fn cached_registry(
    registry: &'static OnceLock<Result<ModelRegistry, String>>,
    load: impl FnOnce() -> Result<ModelRegistry, TokenFoldError>,
) -> Result<&'static ModelRegistry, TokenFoldError> {
    registry
        .get_or_init(|| {
            load().map_err(|error| match error {
                TokenFoldError::ConfigError(message) => message,
                _ => error.to_string(),
            })
        })
        .as_ref()
        .map_err(|message| TokenFoldError::ConfigError(message.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token_estimator::{TokenEstimator, for_model};

    #[test]
    fn bounded_provider_model_lookup_distinguishes_ambiguity_from_interruption() {
        let format = InputFormat::OpenAiJson;
        let overlap = br#"{"model":"unknown","m\u006fdel":"gpt-4o-2024-08-06","messages":[]}"#;
        assert!(matches!(
            model_for_request_checked(format, overlap, || false).unwrap(),
            Some(None)
        ));
        let valid = br#"{"model":"gpt-4o-2024-08-06","messages":[]}"#;
        assert!(
            model_for_request_checked(format, valid, || false)
                .unwrap()
                .flatten()
                .is_some_and(|model| model.is_exact)
        );
        let long = format!(
            r#"{{"model":"gpt-4o-2024-08-06","messages":[{{"content":"{}"}}]}}"#,
            "x".repeat(16_384)
        );
        let mut polls = 0;
        assert!(
            model_for_request_checked(format, long.as_bytes(), || {
                polls += 1;
                polls > 3
            })
            .unwrap()
            .is_none()
        );
    }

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
    fn gemini_split_reserve_keeps_the_published_input_limit() {
        let models = ModelRegistry::load(None).unwrap();
        for id in ["gemini-3.8-flash", "gemini-3.5-flash-lite"] {
            let model = models
                .get(id)
                .unwrap_or_else(|| panic!("bundled model missing: {id}"));
            assert_eq!(model.context_tokens, 1_048_576);
            assert_eq!(model.max_output_tokens, 65_536);
            assert_eq!(model.tokenizer, ModelTokenizer::Estimated);
            assert!(!model.is_exact);
            assert!(!for_model(Some(model)).info().is_exact);
            for (reserve, input_target, expected) in [
                (0, None, None),
                (1, None, Some(1_048_576)),
                (65_536, None, Some(1_048_576)),
                (65_536, Some(1024), Some(1024)),
                (65_537, Some(1024), Some(0)),
            ] {
                let mut policy = CompressionPolicy::builder().reserve_output_tokens(reserve);
                if let Some(target) = input_target {
                    policy = policy.target_tokens(target);
                }
                assert_eq!(
                    model.reserved_input_target(&policy.build().unwrap()),
                    expected
                );
            }
        }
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
