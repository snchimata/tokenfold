use std::sync::OnceLock;

use super::{EstimatorInfo, TokenEstimator};

pub(super) const SMOLLM2_REVISION: &str = "smollm2-135m-instruct@e682e54cd28b";

static ESTIMATOR: OnceLock<Option<Smollm2>> = OnceLock::new();

pub(super) fn smollm2_ready() -> bool {
    ESTIMATOR.get().is_some_and(Option::is_some)
}

pub(super) fn smollm2() -> Option<&'static dyn TokenEstimator> {
    ESTIMATOR
        .get_or_init(|| {
            tokenizers::Tokenizer::from_bytes(include_bytes!(
                "../../tokenizers/smollm2-135m-instruct.json"
            ))
            .ok()
            .map(Smollm2)
        })
        .as_ref()
        .map(|estimator| estimator as &dyn TokenEstimator)
}

struct Smollm2(tokenizers::Tokenizer);

impl TokenEstimator for Smollm2 {
    fn info(&self) -> EstimatorInfo {
        EstimatorInfo {
            backend: "huggingface".into(),
            model: Some(SMOLLM2_REVISION.into()),
            is_exact: true,
        }
    }

    fn count_bytes(&self, bytes: &[u8]) -> usize {
        // The pinned byte-level vocabulary covers every byte; no padding or truncation.
        self.0
            .encode_fast(String::from_utf8_lossy(bytes).as_ref(), false)
            .expect("pinned byte-level tokenizer accepts all text")
            .len()
    }

    fn count_bytes_until(&self, bytes: &[u8], expired: &mut dyn FnMut() -> bool) -> Option<usize> {
        // shortcut: larger optional counts keep the baseline until the backend can be interrupted.
        if bytes.len() > 65_536 || expired() {
            return None;
        }
        let tokens = self.count_bytes(bytes);
        (!expired()).then_some(tokens)
    }
}
