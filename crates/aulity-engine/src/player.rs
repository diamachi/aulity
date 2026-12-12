//! Clip playback: voices, a summing mixer, and a cpal output stream.
//!
//! The mixer runs inside the audio callback, so it never allocates, locks or performs I/O.
//! Clips are reference-counted and also held by the [`Player`], which means a finished voice is
//! never the last owner and no sample buffer is freed on the audio thread.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::Consumer;
use rubato::{FftFixedInOut, Resampler};

use crate::{
    decode::CanonicalAudio,
    format::{CHANNELS, SAMPLE_RATE},
    mixer::soft_limit,
};

/// How triggering an already-playing clip ID behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetriggerMode {
    Restart,
    Ignore,
    Overlap,
}

/// An immutable clip in the canonical format, cheap to clone.
#[derive(Debug)]
pub struct Clip {
    samples: Vec<f32>,
}

impl Clip {
    pub fn new(audio: CanonicalAudio) -> Self {
        Self {
            samples: audio.samples,
        }
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / CHANNELS
    }

    /// Downsamples peak amplitude across `buckets` slices for waveform rendering.
    pub fn peaks(&self, buckets: usize) -> Vec<f32> {
        let total = self.frames();
        if buckets == 0 || total == 0 {
            return Vec::new();
        }

        let mut peaks = Vec::with_capacity(buckets);
        for bucket in 0..buckets {
            let start = (bucket * total / buckets).min(total - 1);
            let end = ((bucket + 1) * total / buckets).max(start + 1).min(total);
            let mut max_amp = 0.0_f32;
            for frame in start..end {
                let idx = frame * CHANNELS;
                max_amp = max_amp
                    .max(self.samples[idx].abs())
                    .max(self.samples[idx + 1].abs());
            }
            peaks.push(max_amp);
        }
        peaks
    }
}

#[derive(Debug)]
struct Voice {
    id: u64,
    clip: Arc<Clip>,
    next_frame: usize,
    gain: f32,
    looping: bool,
    finished: bool,
}

impl Voice {
    /// Returns the next stereo frame, or `None` once a non-looping clip is exhausted.
    fn next_stereo_frame(&mut self) -> Option<(f32, f32)> {
        if self.finished {
            return None;
        }
        let total = self.clip.frames();
        if total == 0 {
            self.finished = true;
            return None;
        }
        if self.next_frame >= total {
            if self.looping {
                self.next_frame = 0;
            } else {
                self.finished = true;
                return None;
            }
        }

        let index = self.next_frame * CHANNELS;
        self.next_frame += 1;
        // Mark completion on the last frame itself, so a clip of exactly one buffer still
        // finishes instead of waiting for an extra render call.
        if !self.looping && self.next_frame >= total {
            self.finished = true;
        }
        Some((
            self.clip.samples[index] * self.gain,
            self.clip.samples[index + 1] * self.gain,
        ))
    }
}

/// Sums active voices and an optional auxiliary stream, applying a soft limiter to the bus.
pub struct Mixer {
    voices: Vec<Voice>,
    idle: Arc<AtomicBool>,
    bus_gain: f32,
    aux: Option<Consumer<f32>>,
    aux_gain: f32,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self {
            voices: Vec::new(),
            idle: Arc::new(AtomicBool::new(true)),
            bus_gain: 1.0,
            aux: None,
            aux_gain: 1.0,
        }
    }

    pub fn idle_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.idle)
    }

    pub fn is_idle(&self) -> bool {
        self.idle.load(Ordering::Relaxed)
    }

    pub fn set_bus_gain(&mut self, gain: f32) {
        self.bus_gain = gain.max(0.0);
    }

    pub fn set_aux_consumer(&mut self, consumer: Consumer<f32>) {
        self.aux = Some(consumer);
    }

    pub fn clear_aux_consumer(&mut self) {
        self.aux = None;
    }

    pub fn set_aux_gain(&mut self, gain: f32) {
        self.aux_gain = gain.max(0.0);
    }

    /// Starts a clip. Call from the control thread, not from an audio callback.
    pub fn add_clip(&mut self, clip: Arc<Clip>, gain: f32, looping: bool) {
        self.add_voice(0, clip, gain, looping);
    }

    /// Starts a clip under a caller-chosen ID, restarting any active voice with that ID.
    ///
    /// ID 0 is anonymous: it never replaces another voice, which is how [`Mixer::add_clip`]
    /// allows several clips to overlap.
    pub fn add_voice(&mut self, id: u64, clip: Arc<Clip>, gain: f32, looping: bool) {
        self.add_voice_with(id, clip, gain, looping, RetriggerMode::Restart);
    }

    /// Starts a clip under a caller-chosen ID using the requested retrigger behavior.
    pub fn add_voice_with(
        &mut self,
        id: u64,
        clip: Arc<Clip>,
        gain: f32,
        looping: bool,
        retrigger: RetriggerMode,
    ) {
        if id != 0 {
            match retrigger {
                RetriggerMode::Restart => self.stop(id),
                RetriggerMode::Ignore => {
                    if self
                        .voices
                        .iter()
                        .any(|voice| voice.id == id && !voice.finished)
                    {
                        return;
                    }
                }
                RetriggerMode::Overlap => {}
            }
        }
        self.voices.push(Voice {
            id,
            clip,
            next_frame: 0,
            gain,
            looping,
            finished: false,
        });
        self.idle.store(false, Ordering::Relaxed);
    }

    pub fn stop(&mut self, id: u64) {
        self.voices.retain(|voice| voice.id != id);
        self.idle.store(self.voices.is_empty(), Ordering::Relaxed);
    }

    pub fn stop_all(&mut self) {
        self.voices.clear();
        self.idle.store(true, Ordering::Relaxed);
    }

    /// Renders interleaved stereo into `output`, replacing whatever was there.
    pub fn render(&mut self, output: &mut [f32]) {
        output.fill(0.0);

        for frame in output.as_chunks_mut::<CHANNELS>().0 {
            let mut left = 0.0;
            let mut right = 0.0;
            for voice in &mut self.voices {
                if let Some((voice_left, voice_right)) = voice.next_stereo_frame() {
                    left += voice_left;
                    right += voice_right;
                }
            }
            left *= self.bus_gain;
            right *= self.bus_gain;
            if let Some(aux) = self.aux.as_mut() {
                left += aux.pop().unwrap_or(0.0) * self.aux_gain;
                right += aux.pop().unwrap_or(0.0) * self.aux_gain;
            }
            // Overlapping clips and mixed live mic can sum past full scale, so limit every bus.
            frame[0] = soft_limit(left);
            frame[1] = soft_limit(right);
        }

        self.voices.retain(|voice| !voice.finished);
        self.idle.store(self.voices.is_empty(), Ordering::Relaxed);
    }
}

/// Feeds mixer output to a device, resampling when the device cannot run at 48 kHz.
///
/// Every buffer is allocated up front. The callback only deinterleaves, resamples into provided
/// slices and drains a pending FIFO, so no allocation happens on the audio thread.
pub(crate) struct OutputStage {
    mixer: Mixer,
    resampler: Option<FftFixedInOut<f32>>,
    chunk_in: usize,
    interleaved: Vec<f32>,
    left: Vec<f32>,
    right: Vec<f32>,
    out_left: Vec<f32>,
    out_right: Vec<f32>,
    pending: Vec<f32>,
}

impl OutputStage {
    pub(crate) fn new(mixer: Mixer, device_rate: u32) -> Result<Self, PlayError> {
        if device_rate == SAMPLE_RATE {
            return Ok(Self {
                mixer,
                resampler: None,
                chunk_in: 0,
                interleaved: Vec::new(),
                left: Vec::new(),
                right: Vec::new(),
                out_left: Vec::new(),
                out_right: Vec::new(),
                pending: Vec::new(),
            });
        }

        let resampler =
            FftFixedInOut::<f32>::new(SAMPLE_RATE as usize, device_rate as usize, 1024, 2)
                .map_err(|error| PlayError::Stream(error.to_string()))?;
        let chunk_in = resampler.input_frames_next();
        let chunk_out = resampler.output_frames_next();
        Ok(Self {
            mixer,
            resampler: Some(resampler),
            chunk_in,
            interleaved: vec![0.0; chunk_in * CHANNELS],
            left: vec![0.0; chunk_in],
            right: vec![0.0; chunk_in],
            out_left: vec![0.0; chunk_out],
            out_right: vec![0.0; chunk_out],
            // Generous fixed capacity so the FIFO never has to reallocate mid-stream.
            pending: Vec::with_capacity((chunk_out * CHANNELS * 4).max(65_536)),
        })
    }

    /// Lets the soundboard apply voice commands between callbacks, without sharing the mixer.
    pub(crate) fn mixer_mut(&mut self) -> &mut Mixer {
        &mut self.mixer
    }

    pub(crate) fn render(&mut self, output: &mut [f32]) {
        let Some(resampler) = self.resampler.as_mut() else {
            self.mixer.render(output);
            return;
        };

        while self.pending.len() < output.len() {
            self.mixer.render(&mut self.interleaved);
            for index in 0..self.chunk_in {
                self.left[index] = self.interleaved[index * CHANNELS];
                self.right[index] = self.interleaved[index * CHANNELS + 1];
            }

            let inputs = [self.left.as_slice(), self.right.as_slice()];
            let mut outputs = [self.out_left.as_mut_slice(), self.out_right.as_mut_slice()];
            let (_, written) = match resampler.process_into_buffer(&inputs, &mut outputs, None) {
                Ok(result) => result,
                Err(_) => {
                    // A resampler failure must not spin the callback forever; emit silence.
                    output.fill(0.0);
                    return;
                }
            };
            if written == 0 {
                output.fill(0.0);
                return;
            }
            for index in 0..written {
                self.pending.push(self.out_left[index]);
                self.pending.push(self.out_right[index]);
            }
        }

        output.copy_from_slice(&self.pending[..output.len()]);
        self.pending.drain(..output.len());
    }
}

#[derive(Debug)]
pub enum PlayError {
    NoOutputDevice,
    UnsupportedSampleFormat,
    Stream(String),
}

impl fmt::Display for PlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoOutputDevice => write!(f, "no default output device"),
            Self::UnsupportedSampleFormat => write!(f, "output device is not f32 stereo"),
            Self::Stream(error) => write!(f, "stream error: {error}"),
        }
    }
}

impl std::error::Error for PlayError {}

/// Finds an output device by case-insensitive substring, or returns the default output.
pub(crate) fn find_output_device(name: Option<&str>) -> Result<cpal::Device, PlayError> {
    let host = cpal::default_host();
    let Some(name) = name else {
        return host
            .default_output_device()
            .ok_or(PlayError::NoOutputDevice);
    };

    let needle = name.to_lowercase();
    for device in host
        .devices()
        .map_err(|error| PlayError::Stream(error.to_string()))?
    {
        let device_name = device.name().unwrap_or_default();
        if device_name.to_lowercase().contains(&needle) && device.default_output_config().is_ok() {
            return Ok(device);
        }
    }
    Err(PlayError::Stream(format!(
        "no output device matches {name:?}"
    )))
}

/// Chooses an f32 stereo output configuration, preferring 48 kHz.
///
/// Bluetooth headsets frequently offer only 44.1 kHz, so the device's own rate is a supported
/// fallback rather than an error; [`OutputStage`] resamples in that case.
pub(crate) fn choose_output_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, PlayError> {
    let default = device
        .default_output_config()
        .map_err(|error| PlayError::Stream(error.to_string()))?;
    let ranges: Vec<_> = device
        .supported_output_configs()
        .map_err(|error| PlayError::Stream(error.to_string()))?
        .filter(|range| range.sample_format() == cpal::SampleFormat::F32 && range.channels() == 2)
        .collect();
    if ranges.is_empty() {
        return Err(PlayError::UnsupportedSampleFormat);
    }

    if let Some(range) = ranges.iter().find(|range| {
        range.min_sample_rate().0 <= SAMPLE_RATE && SAMPLE_RATE <= range.max_sample_rate().0
    }) {
        return Ok(range.with_sample_rate(cpal::SampleRate(SAMPLE_RATE)));
    }
    if default.sample_format() == cpal::SampleFormat::F32 && default.channels() == 2 {
        return Ok(default);
    }

    let range = ranges
        .into_iter()
        .max_by_key(|range| range.max_sample_rate().0)
        .ok_or(PlayError::UnsupportedSampleFormat)?;
    Ok(range.with_sample_rate(range.max_sample_rate()))
}

/// A playing output stream. Dropping it stops playback.
///
/// `cpal::Stream` is `!Send`, so a `Player` must be created, used and dropped on one thread.
/// Use [`AudioHandle`] when commands arrive from other threads.
pub struct Player {
    stream: cpal::Stream,
    idle: Arc<AtomicBool>,
    // Keeps the sample buffer alive until the stream is dropped on this thread.
    _clip: Arc<Clip>,
}

impl Player {
    /// Plays a clip once on the default output device.
    ///
    /// The stream runs at 48 kHz when the device supports it, otherwise at the device's own
    /// rate with resampling in the output stage.
    pub fn play(clip: Arc<Clip>, gain: f32) -> Result<Self, PlayError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or(PlayError::NoOutputDevice)?;
        let supported = choose_output_config(&device)?;

        let mut mixer = Mixer::new();
        mixer.add_clip(Arc::clone(&clip), gain, false);
        let idle = mixer.idle_flag();
        let mut stage = OutputStage::new(mixer, supported.sample_rate().0)?;

        let stream = device
            .build_output_stream(
                &supported.config(),
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| stage.render(data),
                |error| eprintln!("playback stream error: {error}"),
                None,
            )
            .map_err(|error| PlayError::Stream(error.to_string()))?;
        stream
            .play()
            .map_err(|error| PlayError::Stream(error.to_string()))?;

        Ok(Self {
            stream,
            idle,
            _clip: clip,
        })
    }

    /// True once the clip has played to the end and the mixer has drained.
    pub fn is_finished(&self) -> bool {
        self.idle.load(Ordering::Relaxed)
    }

    /// Stops playback immediately.
    pub fn stop(self) {
        drop(self.stream);
    }
}

enum AudioCommand {
    Play(Arc<Clip>, f32, mpsc::Sender<Result<(), String>>),
    Stop,
    IsPlaying(mpsc::Sender<bool>),
}

/// Owns the audio thread. Every cpal object is created, used and dropped there.
///
/// Cloning the handle only clones a channel sender, so UI and IPC code can hold it freely even
/// though `Player` itself is `!Send`.
#[derive(Clone)]
pub struct AudioHandle {
    sender: mpsc::Sender<AudioCommand>,
}

impl AudioHandle {
    pub fn spawn() -> Self {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || audio_loop(receiver));
        Self { sender }
    }

    pub fn play(&self, clip: Arc<Clip>, gain: f32) -> Result<(), String> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(AudioCommand::Play(clip, gain, reply))
            .map_err(|_| "audio thread has stopped".to_string())?;
        answer
            .recv()
            .map_err(|_| "audio thread did not answer".to_string())?
    }

    pub fn stop(&self) -> Result<(), String> {
        self.sender
            .send(AudioCommand::Stop)
            .map_err(|_| "audio thread has stopped".to_string())
    }

    pub fn is_playing(&self) -> Result<bool, String> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(AudioCommand::IsPlaying(reply))
            .map_err(|_| "audio thread has stopped".to_string())?;
        answer
            .recv()
            .map_err(|_| "audio thread did not answer".to_string())
    }
}

fn audio_loop(receiver: mpsc::Receiver<AudioCommand>) {
    let mut player: Option<Player> = None;
    while let Ok(command) = receiver.recv() {
        match command {
            AudioCommand::Play(clip, gain, reply) => {
                let result = match Player::play(clip, gain) {
                    Ok(new_player) => {
                        // Dropping the previous player here stops the old stream on the audio
                        // thread, which is the only thread allowed to touch it.
                        player = Some(new_player);
                        Ok(())
                    }
                    Err(error) => Err(error.to_string()),
                };
                let _ = reply.send(result);
            }
            AudioCommand::Stop => {
                player = None;
            }
            AudioCommand::IsPlaying(reply) => {
                if player.as_ref().is_some_and(Player::is_finished) {
                    player = None;
                }
                let _ = reply.send(player.is_some());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One channel-interleaved stereo sine at the requested amplitude.
    fn sine_clip(amplitude: f32, frames: usize) -> Arc<Clip> {
        let mut samples = Vec::with_capacity(frames * CHANNELS);
        for index in 0..frames {
            let value = amplitude
                * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / SAMPLE_RATE as f32).sin();
            samples.push(value);
            samples.push(value);
        }
        Arc::new(Clip::new(CanonicalAudio { samples }))
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |acc, s| acc.max(s.abs()))
    }

    fn rms(samples: &[f32]) -> f32 {
        let sum: f32 = samples.iter().map(|s| s * s).sum();
        (sum / samples.len() as f32).sqrt()
    }

    #[test]
    fn sine_clip_renders_at_the_expected_level() {
        let mut mixer = Mixer::new();
        mixer.add_clip(sine_clip(0.5, 4_800), 1.0, false);

        let mut output = vec![0.0; 4_800 * CHANNELS];
        mixer.render(&mut output);

        assert!((peak(&output) - 0.5).abs() < 0.001);
        // A sine's RMS is amplitude / sqrt(2); allow tolerance for the partial cycle.
        assert!((rms(&output) - 0.353_55).abs() < 0.005);
        assert!(mixer.is_idle());
    }

    #[test]
    fn overlapping_clips_are_limited_not_clipped() {
        let mut mixer = Mixer::new();
        mixer.add_clip(sine_clip(0.9, 480), 1.0, false);
        mixer.add_clip(sine_clip(0.9, 480), 1.0, false);

        let mut output = vec![0.0; 480 * CHANNELS];
        mixer.render(&mut output);

        assert!(peak(&output) <= 1.0);
        assert!(peak(&output) > 0.9, "limiter never engaged");
    }

    #[test]
    fn finished_clips_leave_silence() {
        let mut mixer = Mixer::new();
        mixer.add_clip(sine_clip(0.5, 480), 1.0, false);

        let mut output = vec![0.0; 480 * CHANNELS];
        mixer.render(&mut output);
        mixer.render(&mut output);

        assert_eq!(peak(&output), 0.0);
        assert!(mixer.is_idle());
    }

    #[test]
    fn looping_clips_do_not_finish() {
        let mut mixer = Mixer::new();
        mixer.add_clip(sine_clip(0.5, 480), 1.0, true);

        let mut output = vec![0.0; 480 * CHANNELS];
        mixer.render(&mut output);
        mixer.render(&mut output);

        assert!(peak(&output) > 0.0);
        assert!(!mixer.is_idle());
    }

    #[test]
    fn output_stage_resamples_for_44khz_devices() {
        let mut mixer = Mixer::new();
        mixer.add_clip(sine_clip(0.5, 4_800), 1.0, false);
        let mut stage = OutputStage::new(mixer, 44_100).unwrap();

        let mut output = vec![0.0; 1_024];
        let mut saw_audio = false;
        for _ in 0..12 {
            stage.render(&mut output);
            assert!(output.iter().all(|sample| sample.is_finite()));
            if peak(&output) > 0.1 {
                saw_audio = true;
            }
        }
        assert!(saw_audio, "resampled output stayed silent");
    }

    #[test]
    fn audio_handle_reports_idle_without_touching_a_device() {
        let handle = AudioHandle::spawn();
        assert!(!handle.is_playing().unwrap());
        handle.stop().unwrap();
    }

    #[test]
    fn mixer_sums_aux_stream_with_bus_gain_and_limiter() {
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(64);
        for _ in 0..8 {
            producer.push(0.6).unwrap();
            producer.push(0.6).unwrap();
        }

        let mut mixer = Mixer::new();
        mixer.add_clip(sine_clip(0.5, 8), 1.0, false);
        mixer.set_bus_gain(0.5);
        mixer.set_aux_consumer(consumer);
        mixer.set_aux_gain(1.0);

        let mut output = vec![0.0; 8 * CHANNELS];
        mixer.render(&mut output);

        assert!(peak(&output) <= 1.0);
        // Frame 0 sine is 0.0, so output equals aux sample (0.6) alone.
        assert!((output[0] - 0.6).abs() < 1e-5);
        assert!(peak(&output) > 0.6);
    }

    #[test]
    fn retrigger_ignore_and_overlap_behave_as_configured() {
        let clip = sine_clip(0.3, 480);

        let mut ignore_mixer = Mixer::new();
        ignore_mixer.add_voice_with(7, Arc::clone(&clip), 1.0, false, RetriggerMode::Ignore);
        ignore_mixer.add_voice_with(7, Arc::clone(&clip), 1.0, false, RetriggerMode::Ignore);
        let mut ignore_out = vec![0.0; 480 * CHANNELS];
        ignore_mixer.render(&mut ignore_out);
        assert!((peak(&ignore_out) - 0.3).abs() < 0.01);

        let mut overlap_mixer = Mixer::new();
        overlap_mixer.add_voice_with(7, Arc::clone(&clip), 1.0, false, RetriggerMode::Overlap);
        overlap_mixer.add_voice_with(7, clip, 1.0, false, RetriggerMode::Overlap);
        let mut overlap_out = vec![0.0; 480 * CHANNELS];
        overlap_mixer.render(&mut overlap_out);
        assert!((peak(&overlap_out) - 0.6).abs() < 0.01);
    }

    #[test]
    fn clip_peaks_downsample_into_requested_buckets() {
        let clip = sine_clip(0.5, 4_800);
        let peaks = clip.peaks(16);
        assert_eq!(peaks.len(), 16);
        assert!(peaks.iter().all(|p| *p > 0.4 && *p <= 0.51));
    }
}
