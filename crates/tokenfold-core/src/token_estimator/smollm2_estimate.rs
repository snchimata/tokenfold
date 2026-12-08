use super::{EstimatorInfo, OnceLock, TiktokenEstimator, TokenEstimator, bundled_encoding};

pub(super) const BACKEND: &str = "smollm2_estimate_v1";

pub(super) fn estimator() -> Option<&'static dyn TokenEstimator> {
    static ESTIMATOR: OnceLock<Option<Smollm2Estimate>> = OnceLock::new();
    ESTIMATOR
        .get_or_init(|| bundled_encoding("o200k_base").map(Smollm2Estimate))
        .as_ref()
        .map(|estimator| estimator as &dyn TokenEstimator)
}

struct Smollm2Estimate(&'static TiktokenEstimator);

impl TokenEstimator for Smollm2Estimate {
    fn info(&self) -> EstimatorInfo {
        EstimatorInfo {
            backend: BACKEND.into(),
            model: Some("o200k_base".into()),
            is_exact: false,
        }
    }

    fn count_bytes(&self, bytes: &[u8]) -> usize {
        self.0
            .count_bytes(bytes)
            .saturating_add(ascii_digit_adjustment(bytes, &mut || false).unwrap_or_default())
    }

    fn count_bytes_until(&self, bytes: &[u8], expired: &mut dyn FnMut() -> bool) -> Option<usize> {
        let base = self.0.count_bytes_until(bytes, expired)?;
        let extra = ascii_digit_adjustment(bytes, expired)?;
        Some(base.saturating_add(extra))
    }
}

fn ascii_digit_adjustment(bytes: &[u8], expired: &mut dyn FnMut() -> bool) -> Option<usize> {
    // SmolLM2 separates digits individually; o200k groups at most three.
    let mut extra = 0;
    let mut position = 0;
    for chunk in bytes.chunks(1024) {
        if expired() {
            return None;
        }
        for byte in chunk {
            if byte.is_ascii_digit() {
                extra += usize::from(position != 0);
                position = (position + 1) % 3;
            } else {
                position = 0;
            }
        }
    }
    (!expired()).then_some(extra)
}

#[cfg(test)]
mod tests {
    use super::ascii_digit_adjustment;

    #[test]
    fn correction_carries_across_chunks_and_can_be_cancelled() {
        let mut bytes = vec![b'x'; 1023];
        bytes.extend(b"12345 x 123");
        assert_eq!(ascii_digit_adjustment(&bytes, &mut || false), Some(5));
        let mut chunks = 0;
        assert_eq!(
            ascii_digit_adjustment(&bytes, &mut || {
                chunks += 1;
                chunks >= 2
            }),
            None
        );
    }
}
