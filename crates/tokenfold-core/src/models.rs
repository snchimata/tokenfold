//! Dated model limits, standard text prices and tokenizer metadata. Unknown IDs are never guessed.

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

/// Derive a Vertex AI origin from a literal regional location or `global`.
/// This checks the location syntax, not regional service availability.
pub fn vertex_origin_for_location(location: &str) -> Option<String> {
    let lower = |byte: u8| byte.is_ascii_lowercase();
    if location == "global" {
        return Some("https://aiplatform.googleapis.com".into());
    }
    // Standard regional names such as us-central1, not distinct multi-region endpoints.
    let (area, region) = location.split_once('-')?;
    let region_name = region.trim_end_matches(|ch: char| ch.is_ascii_digit());
    (location.len() <= 52
        && !area.is_empty()
        && area.bytes().all(lower)
        && !region_name.is_empty()
        && region_name.bytes().all(lower)
        && region_name.len() < region.len())
    .then(|| format!("https://{location}-aiplatform.googleapis.com"))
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
    /// Bundled standard text rates only; local rates need not share this date.
    #[serde(default)]
    pub pricing_as_of: String,
    models: BTreeMap<String, ModelSpec>,
    #[serde(default)]
    text_prices: BTreeMap<String, TextPrice>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TextPrice {
    input: u64,
    output: u64,
    cached: u64,
    write_5m: Option<u64>,
    write_1h: Option<u64>,
}

/// Accept only bundled, same-provider routes with no reduction in published token limits.
/// Standard text input or output must cost less and no comparable rate may increase.
pub fn cheaper_text_route(from: &str, to: &str) -> Option<ModelProvider> {
    bundled_registry().ok()?.cheaper_text_route(from, to)
}

/// Standard paid text estimate in billionths of a US dollar, not an invoice.
/// Uses only dated bundled rates; no inference from aliases, tool fees or local overrides.
/// Absent cache details mean no reported cache activity. Unsplit Claude writes use 5m.
pub fn estimated_cost_nanos(model: &str, usage: &crate::measurement::ProviderUsage) -> Option<u64> {
    bundled_registry().ok()?.estimated_cost_nanos(model, usage)
}

/// Standard uncached input rate for locally avoided text tokens, never a billed saving.
#[doc(hidden)]
pub fn input_rate_nanos(name: &str, provider: ModelProvider) -> Option<u64> {
    bundled_registry().ok()?.input_rate_nanos(name, provider)
}

impl ModelRegistry {
    /// Check the limits and rates effective in this registry, including any local overrides.
    pub fn cheaper_text_route(&self, from: &str, to: &str) -> Option<ModelProvider> {
        let source = self.get(from)?;
        let target = self.get(to)?;
        let old = self.text_prices.get(from)?;
        let new = self.text_prices.get(to)?;
        let write_ok = |before, after| match (before, after) {
            (None, None) => true,
            (Some(a), Some(b)) => b <= a,
            _ => false,
        };
        (source.provider == target.provider
            && target.context_tokens >= source.context_tokens
            && target.max_output_tokens >= source.max_output_tokens
            && new.input <= old.input
            && new.output <= old.output
            && (new.input < old.input || new.output < old.output)
            && new.cached <= old.cached
            && write_ok(old.write_5m, new.write_5m)
            && write_ok(old.write_1h, new.write_1h))
        .then_some(source.provider)
    }

    /// Compute a text estimate using the effective rates. Unpriced usage has no value.
    pub fn estimated_cost_nanos(
        &self,
        model: &str,
        usage: &crate::measurement::ProviderUsage,
    ) -> Option<u64> {
        let price = self.text_prices.get(model)?;
        let mut input = usage.prompt_tokens?;
        let mut output = usage.completion_tokens?;
        let cached = usage.cache_read_tokens.unwrap_or(0);
        let writes = usage.cache_write_tokens.unwrap_or(0);
        let long = usage.cache_write_1h_tokens.unwrap_or(0);
        let short = writes.checked_sub(long)?;
        match self.get(model)?.provider {
            // Anthropic reports uncached input separately from cache reads and writes.
            ModelProvider::Anthropic => {}
            provider => {
                if writes != 0 {
                    return None;
                }
                if provider == ModelProvider::Gemini {
                    // Unlike OpenAI completion counts, Gemini candidates exclude thoughts.
                    output = output.checked_add(usage.reasoning_tokens.unwrap_or(0))?;
                }
                if let Some(total) = usage.total_tokens
                    && input.checked_add(output)? != total
                {
                    return None;
                }
                input = input.checked_sub(cached)?;
            }
        }
        let mut cost = 0_u64;
        for (count, rate) in [
            (input, Some(price.input)),
            (output, Some(price.output)),
            (cached, Some(price.cached)),
            (short, price.write_5m),
            (long, price.write_1h),
        ] {
            if count != 0 {
                cost = cost.checked_add(u64::try_from(count).ok()?.checked_mul(rate?)?)?;
            }
        }
        Some(cost)
    }

    pub fn input_rate_nanos(&self, name: &str, provider: ModelProvider) -> Option<u64> {
        (self.get(name)?.provider == provider).then_some(self.text_prices.get(name)?.input)
    }

    /// Load the bundled limits and replace/add exact model IDs from `models.toml` in a trusted directory.
    pub fn load(config_dir: Option<&Path>) -> Result<Self, TokenFoldError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Overrides {
            #[serde(default)]
            models: BTreeMap<String, ModelSpec>,
            #[serde(default)]
            pricing: BTreeMap<String, TextPrice>,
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
                    // A repurposed ID cannot inherit another provider's pricing semantics.
                    for (id, model) in overrides.models {
                        if registry
                            .get(&id)
                            .is_some_and(|old| old.provider != model.provider)
                        {
                            registry.text_prices.remove(&id);
                        }
                        registry.models.insert(id, model);
                    }
                    registry.text_prices.extend(overrides.pricing);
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
        for (name, rate) in &registry.text_prices {
            let valid_writes = match registry.get(name).map(|model| model.provider) {
                Some(ModelProvider::Anthropic) => {
                    rate.write_5m.is_some() && rate.write_1h.is_some()
                }
                Some(_) => rate.write_5m.is_none() && rate.write_1h.is_none(),
                None => false,
            };
            if name.is_empty() || rate.input == 0 || rate.output == 0 || !valid_writes {
                return Err(TokenFoldError::ConfigError(
                    "pricing requires a known model, positive input/output and provider-specific cache rates".into(),
                ));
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

/// Process-wide trusted table. Do not call for implicit SDK wire model lookup.
#[doc(hidden)]
pub fn configured_registry() -> Result<&'static ModelRegistry, TokenFoldError> {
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
    fn vertex_origins_require_literal_global_or_regional_locations() {
        assert_eq!(
            vertex_origin_for_location("global").as_deref(),
            Some("https://aiplatform.googleapis.com")
        );
        assert_eq!(
            vertex_origin_for_location("us-central1").as_deref(),
            Some("https://us-central1-aiplatform.googleapis.com")
        );
        for invalid in [
            "",
            "eu",
            "global/",
            "US-east1",
            "us-1",
            "us-east",
            "us-east1-a",
            "us-east1.example",
            "us-east1:443",
            "us-east1/path",
            "us-east1?query",
        ] {
            assert_eq!(vertex_origin_for_location(invalid), None, "{invalid}");
        }
        let longest = format!("us-{}1", "a".repeat(48));
        assert!(vertex_origin_for_location(&longest).is_some());
        assert!(vertex_origin_for_location(&format!("{longest}0")).is_none());
    }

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
    fn pricing_is_complete_for_the_registered_provider_and_never_inherited_across_providers() {
        let dir = std::env::temp_dir().join(format!(
            "tokenfold-price-table-{}",
            crate::stats::generate_request_id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let load = |text: &str| {
            std::fs::write(dir.join("models.toml"), text).unwrap();
            ModelRegistry::load(Some(&dir))
        };
        for invalid in [
            "[pricing.unknown]\ninput=1\noutput=1\ncached=1",
            "[pricing.gpt-4o]\ninput=1\noutput=1",
            "[pricing.gpt-4o]\ninput=1\noutput=0\ncached=1",
            "[pricing.gpt-4o]\ninput=1\noutput=2\ncached=1\nwrite_5m=3",
            "[pricing.claude-sonnet-4-6]\ninput=1\noutput=2\ncached=1\nwrite_5m=3",
        ] {
            assert!(load(invalid).is_err(), "{invalid}");
        }
        let custom = r#"[models.gpt-4o]
provider = "anthropic"
tokenizer = "estimated"
is_exact = false
context_tokens = 10000
max_output_tokens = 1000
"#;
        let unpriced = load(custom).unwrap();
        assert_eq!(
            unpriced.input_rate_nanos("gpt-4o", ModelProvider::Anthropic),
            None
        );
        let priced = load(&format!(
            "{custom}[pricing.gpt-4o]\ninput=10\noutput=20\ncached=0\nwrite_5m=12\nwrite_1h=15"
        ))
        .unwrap();
        assert_eq!(priced.pricing_as_of, "2026-12-13");
        assert_eq!(
            priced.input_rate_nanos("gpt-4o", ModelProvider::Anthropic),
            Some(10)
        );
        assert_eq!(
            priced.input_rate_nanos("gpt-4o", ModelProvider::OpenAi),
            None
        );
        assert_eq!(
            input_rate_nanos("gpt-4o", ModelProvider::OpenAi),
            Some(2500)
        );
        std::fs::remove_file(dir.join("models.toml")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn cheaper_text_routes_require_comparable_bundled_models() {
        assert_eq!(
            cheaper_text_route("gpt-4o", "gpt-4.1"),
            Some(ModelProvider::OpenAi)
        );
        assert_eq!(
            cheaper_text_route("claude-sonnet-4-6", "claude-sonnet-5-5"),
            Some(ModelProvider::Anthropic)
        );
        for (from, to) in [
            ("gpt-4o", "gpt-4o"),
            ("gpt-4o", "gpt-4o-2024-08-06"),
            ("gpt-4.1", "gpt-4o"),
            ("gpt-4o", "gemini-3.5-flash-lite"),
            ("gemini-3.8-flash", "gemini-3.5-flash-lite"),
            ("gpt-4o", "local-alias"),
        ] {
            assert_eq!(cheaper_text_route(from, to), None, "{from} -> {to}");
        }
    }

    #[test]
    fn standard_text_prices_distinguish_inclusive_and_separate_cache_usage() {
        let mut usage = crate::measurement::ProviderUsage {
            prompt_tokens: Some(100),
            completion_tokens: Some(10),
            cache_read_tokens: Some(40),
            reasoning_tokens: Some(3),
            ..Default::default()
        };
        for model in ["gpt-4o", "gpt-4o-2024-08-06"] {
            assert_eq!(estimated_cost_nanos(model, &usage), Some(300_000));
        }
        assert_eq!(estimated_cost_nanos("gpt-4.1", &usage), Some(220_000));
        assert_eq!(
            estimated_cost_nanos("gemini-3.5-flash-lite", &usage),
            Some(51_700)
        );
        usage.cache_write_tokens = Some(20);
        usage.cache_write_1h_tokens = Some(4);
        assert_eq!(
            estimated_cost_nanos("claude-sonnet-4-6", &usage),
            Some(546_000)
        );
        assert_eq!(
            estimated_cost_nanos("claude-sonnet-5-5", &usage),
            Some(360_000)
        );
        assert_eq!(estimated_cost_nanos("gpt-4o", &usage), None);
        usage.cache_write_1h_tokens = Some(21);
        assert_eq!(estimated_cost_nanos("claude-sonnet-4-6", &usage), None);
    }

    #[test]
    fn unpriced_partial_inconsistent_and_overflowing_usage_are_not_free() {
        let mut usage = crate::measurement::ProviderUsage {
            prompt_tokens: Some(0),
            ..Default::default()
        };
        assert_eq!(estimated_cost_nanos("gpt-4o", &usage), None);
        usage.completion_tokens = Some(0);
        assert_eq!(estimated_cost_nanos("gpt-4o", &usage), Some(0));
        assert_eq!(estimated_cost_nanos("gpt-4o-unknown", &usage), None);
        usage.cache_read_tokens = Some(1);
        assert_eq!(estimated_cost_nanos("gpt-4o", &usage), None);
        usage.prompt_tokens = Some(1);
        usage.total_tokens = Some(4);
        assert_eq!(estimated_cost_nanos("gpt-4o", &usage), None);
        #[cfg(target_pointer_width = "64")]
        {
            usage.total_tokens = None;
            usage.prompt_tokens = Some(usize::MAX);
            assert_eq!(estimated_cost_nanos("gpt-4o", &usage), None);
        }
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
