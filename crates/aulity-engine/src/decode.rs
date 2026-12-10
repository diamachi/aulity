//! Decoding and conversion into the canonical engine format.
//!
//! Everything is converted once, at import time, so audio callbacks never decode or resample.

use std::{
    fmt,
    fs::File,
    io::{Cursor, ErrorKind},
    path::Path,
};

use rubato::{FftFixedInOut, Resampler};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::DecoderOptions,
    errors::Error as SymphoniaError,
    formats::FormatOptions,
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    probe::Hint,
};

use crate::format::{CHANNELS, SAMPLE_RATE};

/// Interleaved f32 audio at its original rate and channel count.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

impl DecodedAudio {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }
}

/// Interleaved stereo f32 at 48 kHz, ready for the mixer.
#[derive(Debug, Clone)]
pub struct CanonicalAudio {
    pub samples: Vec<f32>,
}

impl CanonicalAudio {
    pub fn frames(&self) -> usize {
        self.samples.len() / CHANNELS
    }
}

#[derive(Debug)]
pub enum DecodeError {
    Io(std::io::Error),
    Codec(SymphoniaError),
    Resample(String),
    NoDefaultTrack,
    NoAudio,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Codec(error) => write!(f, "decode error: {error}"),
            Self::Resample(error) => write!(f, "resample error: {error}"),
            Self::NoDefaultTrack => write!(f, "no default audio track"),
            Self::NoAudio => write!(f, "file contained no audio frames"),
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<std::io::Error> for DecodeError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<SymphoniaError> for DecodeError {
    fn from(error: SymphoniaError) -> Self {
        Self::Codec(error)
    }
}

/// Decodes a file, using its extension as a format hint.
pub fn decode_file(path: &Path) -> Result<DecodedAudio, DecodeError> {
    let file = File::open(path)?;
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(extension);
    }
    decode(Box::new(file), hint)
}

/// Decodes an in-memory file. Used by tests and by drag-and-drop imports.
pub fn decode_bytes(bytes: Vec<u8>) -> Result<DecodedAudio, DecodeError> {
    decode(Box::new(Cursor::new(bytes)), Hint::new())
}

fn decode(source: Box<dyn MediaSource>, hint: Hint) -> Result<DecodedAudio, DecodeError> {
    let stream = MediaSourceStream::new(source, Default::default());
    let probed = symphonia::default::get_probe().format(
        &hint,
        stream,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;

    let mut format = probed.format;
    let track = format.default_track().ok_or(DecodeError::NoDefaultTrack)?;
    let track_id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let mut samples = Vec::new();
    let mut sample_rate = 0;
    let mut channels = 0;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            // Symphonia reports the end of a file as an I/O error rather than a dedicated
            // variant, so this is the normal termination path.
            Err(SymphoniaError::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => {
                break;
            }
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }

        let decoded = decoder.decode(&packet)?;
        sample_rate = decoded.spec().rate;
        channels = decoded.spec().channels.count();

        let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buffer.copy_interleaved_ref(decoded);
        samples.extend_from_slice(buffer.samples());
    }

    if samples.is_empty() || channels == 0 {
        return Err(DecodeError::NoAudio);
    }
    Ok(DecodedAudio {
        sample_rate,
        channels,
        samples,
    })
}

/// Converts decoded audio to 48 kHz stereo f32.
pub fn to_canonical(decoded: &DecodedAudio) -> Result<CanonicalAudio, DecodeError> {
    let stereo = to_stereo(decoded)?;
    if decoded.sample_rate == SAMPLE_RATE {
        return Ok(CanonicalAudio { samples: stereo });
    }
    resample_stereo(&stereo, decoded.sample_rate)
}

/// Mono is duplicated; anything wider keeps front left and right.
///
/// Surround downmix coefficients are a deliberate non-goal: soundboard clips and EQ sources are
/// mono or stereo in practice, and silently applying a cinema downmix would be surprising.
fn to_stereo(decoded: &DecodedAudio) -> Result<Vec<f32>, DecodeError> {
    if decoded.channels == 0 || decoded.samples.is_empty() {
        return Err(DecodeError::NoAudio);
    }

    let mut stereo = Vec::with_capacity(decoded.frames() * CHANNELS);
    for frame in decoded.samples.chunks_exact(decoded.channels) {
        if decoded.channels == 1 {
            stereo.push(frame[0]);
            stereo.push(frame[0]);
        } else {
            stereo.push(frame[0]);
            stereo.push(frame[1]);
        }
    }
    Ok(stereo)
}

/// Resamples stereo audio with an FFT resampler, processing fixed-size chunks.
fn resample_stereo(stereo: &[f32], source_rate: u32) -> Result<CanonicalAudio, DecodeError> {
    if source_rate == 0 {
        return Err(DecodeError::Resample("source rate is zero".into()));
    }

    let frames = stereo.len() / CHANNELS;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for frame in stereo.as_chunks::<CHANNELS>().0 {
        left.push(frame[0]);
        right.push(frame[1]);
    }

    const CHUNK: usize = 1024;
    let mut resampler =
        FftFixedInOut::<f32>::new(source_rate as usize, SAMPLE_RATE as usize, CHUNK, 2)
            .map_err(|error| DecodeError::Resample(error.to_string()))?;
    // The resampler rounds the requested chunk to a whole number of ratio steps, so chunking
    // must follow its actual input size rather than our request.
    let chunk = resampler.input_frames_next();

    let mut output_left = Vec::new();
    let mut output_right = Vec::new();
    let mut offset = 0;
    while offset < frames {
        let end = (offset + chunk).min(frames);
        let input = vec![left[offset..end].to_vec(), right[offset..end].to_vec()];
        let output = if end - offset == chunk {
            resampler.process(&input, None)
        } else {
            resampler.process_partial(Some(&input), None)
        }
        .map_err(|error| DecodeError::Resample(error.to_string()))?;

        output_left.extend_from_slice(&output[0]);
        output_right.extend_from_slice(&output[1]);
        offset = end;
    }

    // The resampler works in chunks, so its output can differ from the exact ratio by a few
    // frames. Trim or zero-pad to the mathematically expected length for deterministic imports.
    let expected_frames =
        (frames as u64 * SAMPLE_RATE as u64).div_ceil(source_rate as u64) as usize;
    let mut samples = Vec::with_capacity(expected_frames * CHANNELS);
    for index in 0..expected_frames {
        samples.push(output_left.get(index).copied().unwrap_or(0.0));
        samples.push(output_right.get(index).copied().unwrap_or(0.0));
    }
    Ok(CanonicalAudio { samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a 16-bit PCM WAV with a sine wave on every channel.
    fn wav_bytes(rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let data_len = (frames * channels as usize * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());

        for index in 0..frames {
            let value = (0.5
                * f32::sin(2.0 * std::f32::consts::PI * 440.0 * index as f32 / rate as f32)
                * i16::MAX as f32) as i16;
            for _ in 0..channels {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn stereo_48khz_passes_through_unchanged_in_length() {
        let decoded = decode_bytes(wav_bytes(SAMPLE_RATE, 2, 4_800)).unwrap();
        assert_eq!(decoded.sample_rate, SAMPLE_RATE);
        assert_eq!(decoded.channels, 2);

        let canonical = to_canonical(&decoded).unwrap();
        assert_eq!(canonical.frames(), 4_800);
    }

    #[test]
    fn mono_is_duplicated_to_both_channels() {
        let decoded = decode_bytes(wav_bytes(SAMPLE_RATE, 1, 480)).unwrap();
        let canonical = to_canonical(&decoded).unwrap();

        assert_eq!(canonical.frames(), 480);
        for frame in canonical.samples.as_chunks::<2>().0 {
            assert_eq!(frame[0], frame[1]);
        }
    }

    #[test]
    fn cd_rate_audio_is_resampled_to_48khz() {
        let decoded = decode_bytes(wav_bytes(44_100, 1, 4_410)).unwrap();
        let canonical = to_canonical(&decoded).unwrap();

        assert_eq!(canonical.frames(), 4_800);
        assert!(canonical.samples.iter().any(|sample| sample.abs() > 0.1));
    }

    #[test]
    fn empty_input_is_an_error_not_a_panic() {
        assert!(decode_bytes(Vec::new()).is_err());
    }
}
