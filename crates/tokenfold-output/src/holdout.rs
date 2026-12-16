//! Comparison of externally attested provider totals, with each conversation weighted once.

pub const HOLDOUT_RESAMPLES: usize = 2_000;
pub const HOLDOUT_SEED: u64 = 0x1729;
const MIN_CONVERSATIONS_PER_ARM: usize = 30;

#[derive(Debug, PartialEq)]
pub struct HoldoutEstimate {
    pub savings_pct: f64,
    pub confidence_interval_pct: [f64; 2],
}

/// Ratio of arm means, with an approximate 95% percentile bootstrap by conversation.
/// These totals must describe independent conversations under the same experimental scope.
pub fn estimate_holdout_savings(
    control: &[u64],
    treatment: &[u64],
) -> Result<HoldoutEstimate, &'static str> {
    if control.len().min(treatment.len()) < MIN_CONVERSATIONS_PER_ARM {
        return Err("too_few_conversations");
    }
    let mean =
        |arm: &[u64]| arm.iter().map(|&n| u128::from(n)).sum::<u128>() as f64 / arm.len() as f64;
    let savings = |baseline, shaped| 100.0 * (1.0 - shaped / baseline);
    let baseline = mean(control);
    if baseline == 0.0 {
        return Err("zero_control_mean");
    }

    // Canonical order makes the fixed-seed interval independent of input log order.
    let (mut control, mut treatment) = (control.to_vec(), treatment.to_vec());
    control.sort_unstable();
    treatment.sort_unstable();
    let mut state = HOLDOUT_SEED;
    let mut sample_mean = |arm: &[u64]| {
        let total: u128 = (0..arm.len())
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                u128::from(arm[(state % arm.len() as u64) as usize])
            })
            .sum();
        total as f64 / arm.len() as f64
    };
    let mut draws = Vec::with_capacity(HOLDOUT_RESAMPLES);
    for _ in 0..HOLDOUT_RESAMPLES {
        let baseline = sample_mean(&control);
        if baseline == 0.0 {
            // Dropping undefined draws would bias the interval.
            return Err("undefined_interval");
        }
        draws.push(savings(baseline, sample_mean(&treatment)));
    }
    draws.sort_unstable_by(f64::total_cmp);
    let bounds = [
        draws[HOLDOUT_RESAMPLES / 40],
        draws[39 * HOLDOUT_RESAMPLES / 40 - 1],
    ];
    if bounds[0] == bounds[1] {
        return Err("degenerate_interval");
    }
    Ok(HoldoutEstimate {
        savings_pct: savings(baseline, mean(&treatment)),
        confidence_interval_pct: bounds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unequal_arm_sizes_use_means_and_preserve_a_signed_result() {
        let control = [299, 301].repeat(30);
        let mut treatment = [399, 401].repeat(15);
        let result = estimate_holdout_savings(&control, &treatment).unwrap();
        assert!((result.savings_pct + 100.0 / 3.0).abs() < 1e-10);
        assert!(result.confidence_interval_pct[1] < 0.0);
        treatment.reverse();
        assert_eq!(
            estimate_holdout_savings(&control, &treatment).unwrap(),
            result
        );
    }

    #[test]
    fn missing_or_uninformative_uncertainty_produces_no_number() {
        assert_eq!(
            estimate_holdout_savings(&[], &[300; 30]),
            Err("too_few_conversations")
        );
        assert_eq!(
            estimate_holdout_savings(&[0; 30], &[300; 30]),
            Err("zero_control_mean")
        );
        assert_eq!(
            estimate_holdout_savings(&[400; 30], &[300; 30]),
            Err("degenerate_interval")
        );
    }
}
