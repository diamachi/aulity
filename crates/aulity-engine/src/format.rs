//! Canonical audio format shared by every module.
//!
//! Everything that enters the engine is converted to this format at import time, so audio
//! callbacks never decode or resample.

/// Sample rate used by every internal bus and audio callback.
pub const SAMPLE_RATE: u32 = 48_000;

/// Interleaved channel count.
pub const CHANNELS: usize = 2;

/// Samples per channel in one 10 ms frame, which is also RNNoise's frame size.
pub const FRAME_SAMPLES_10MS: usize = SAMPLE_RATE as usize / 100;

/// Converts a duration in milliseconds to a whole number of samples per channel.
///
/// Rounds down, so callers that need an exact boundary should pass values that divide evenly.
pub const fn ms_to_frames(ms: u32) -> usize {
    SAMPLE_RATE as usize * ms as usize / 1_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_millisecond_frame_matches_rnnoise() {
        assert_eq!(FRAME_SAMPLES_10MS, 480);
        assert_eq!(ms_to_frames(10), FRAME_SAMPLES_10MS);
    }

    #[test]
    fn one_second_is_the_sample_rate() {
        assert_eq!(ms_to_frames(1_000), SAMPLE_RATE as usize);
    }

    #[test]
    fn partial_frames_round_down() {
        assert_eq!(ms_to_frames(0), 0);
        assert_eq!(ms_to_frames(1), 48);
    }
}
