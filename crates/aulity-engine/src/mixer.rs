//! Real-time mixing helpers.
//!
//! These run inside audio callbacks, so they take no locks and allocate nothing.

/// Level below which the limiter is transparent.
const LIMITER_THRESHOLD: f32 = 0.9;

/// Applies a soft knee above [`LIMITER_THRESHOLD`] and keeps the output below 1.0.
///
/// A hard clamp would add broadband distortion on boosted material, so the excess above the
/// threshold is compressed with `tanh` instead. Sign is preserved and quiet signals pass
/// through untouched.
pub fn soft_limit(sample: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= LIMITER_THRESHOLD {
        return sample;
    }

    let headroom = 1.0 - LIMITER_THRESHOLD;
    let excess = (magnitude - LIMITER_THRESHOLD) / headroom;
    let limited = LIMITER_THRESHOLD + headroom * excess.tanh();
    limited.copysign(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_signals_pass_through_unchanged() {
        for sample in [-0.8, -0.25, 0.0, 0.5, 0.9] {
            assert_eq!(soft_limit(sample), sample);
        }
    }

    #[test]
    fn loud_signals_stay_within_unit_magnitude() {
        for sample in [-10.0, -2.0, -0.95, 0.95, 2.0, 10.0] {
            assert!(soft_limit(sample).abs() <= 1.0);
        }
    }

    #[test]
    fn sign_is_preserved() {
        assert!(soft_limit(-1.5) < 0.0);
        assert!(soft_limit(1.5) > 0.0);
    }

    #[test]
    fn output_is_monotonic() {
        let mut previous = f32::NEG_INFINITY;
        for step in -200..=200 {
            let current = soft_limit(step as f32 / 100.0);
            assert!(current >= previous, "not monotonic at step {step}");
            previous = current;
        }
    }

    #[test]
    fn knee_compresses_instead_of_clamping() {
        let limited = soft_limit(1.0);
        assert!(limited < 1.0);
        assert!(limited > LIMITER_THRESHOLD);
    }
}
