//! Live microphone chain and routing.
//!
//! Order is deliberate: channel map -> high-pass -> gain -> limiter -> dual-mono. The limiter
//! comes last so the +24 dB gain range cannot clip. Noise suppression and the gate slot in
//! between the high-pass and the gain in a later slice.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use nnnoiseless::DenoiseState;
use rtrb::{Consumer, Producer};
use rubato::{FftFixedInOut, Resampler};

use crate::{
    decode::CanonicalAudio,
    eq::Biquad,
    format::{CHANNELS, FRAME_SAMPLES_10MS, SAMPLE_RATE},
    mixer::soft_limit,
    player::choose_output_config,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    Left,
    Right,
    Mix,
}

#[derive(Debug, Clone, Copy)]
pub struct GateSettings {
    pub threshold_db: f32,
    pub release_ms: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct NoiseSuppressionSettings {
    /// Dry/wet blend in `0.0..=1.0` (`0.0` = dry passthrough, `1.0` = full suppression).
    pub strength: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct MicSettings {
    pub gain_db: f32,
    pub hpf_hz: Option<u32>,
    pub noise_suppression: Option<NoiseSuppressionSettings>,
    pub gate: Option<GateSettings>,
    pub channel: ChannelMode,
}

impl Default for MicSettings {
    fn default() -> Self {
        Self {
            gain_db: 15.0,
            hpf_hz: Some(80),
            noise_suppression: None,
            gate: None,
            channel: ChannelMode::Mix,
        }
    }
}

/// Envelope-following noise gate with smooth attack and release.
#[derive(Debug)]
struct NoiseGate {
    threshold: f32,
    detector_decay: f32,
    attack_coeff: f32,
    release_coeff: f32,
    level: f32,
    gain: f32,
}

impl NoiseGate {
    fn new(settings: GateSettings) -> Self {
        let rate = SAMPLE_RATE as f32;
        let release_secs = settings.release_ms.max(1) as f32 / 1_000.0;
        Self {
            threshold: 10.0_f32.powf(settings.threshold_db / 20.0),
            // Hold peaks across zero crossings of voiced speech so the gate does not chatter.
            detector_decay: (-1.0 / (0.020 * rate)).exp(),
            attack_coeff: (-1.0 / (0.002 * rate)).exp(),
            release_coeff: (-1.0 / (release_secs * rate)).exp(),
            level: 0.0,
            gain: 0.0,
        }
    }

    fn process(&mut self, sample: f32) -> f32 {
        let magnitude = sample.abs();
        if magnitude > self.level {
            self.level = magnitude;
        } else {
            self.level *= self.detector_decay;
        }

        if self.level >= self.threshold {
            self.gain = 1.0 - self.attack_coeff * (1.0 - self.gain);
        } else {
            self.gain *= self.release_coeff;
        }
        sample * self.gain
    }
}

/// RNNoise operates on `f32` samples scaled to signed 16-bit PCM range.
const RNNOISE_PCM_SCALE: f32 = 32_768.0;

/// Fixed-frame RNNoise suppressor (`480` samples / 10 ms at 48 kHz) with dry/wet blend.
struct NoiseSuppressor {
    state: Box<DenoiseState<'static>>,
    strength: f32,
    dry: [f32; FRAME_SAMPLES_10MS],
    scaled_in: [f32; FRAME_SAMPLES_10MS],
    scaled_out: [f32; FRAME_SAMPLES_10MS],
    filled: usize,
}

impl NoiseSuppressor {
    fn new(settings: NoiseSuppressionSettings) -> Self {
        Self {
            state: DenoiseState::new(),
            strength: settings.strength.clamp(0.0, 1.0),
            dry: [0.0; FRAME_SAMPLES_10MS],
            scaled_in: [0.0; FRAME_SAMPLES_10MS],
            scaled_out: [0.0; FRAME_SAMPLES_10MS],
            filled: 0,
        }
    }

    fn push(&mut self, sample: f32, mut on_frame: impl FnMut(&[f32])) {
        self.dry[self.filled] = sample;
        self.scaled_in[self.filled] = sample * RNNOISE_PCM_SCALE;
        self.filled += 1;

        if self.filled < FRAME_SAMPLES_10MS {
            return;
        }
        self.filled = 0;
        self.state
            .process_frame(&mut self.scaled_out, &self.scaled_in);

        let wet_mix = self.strength;
        let dry_mix = 1.0 - wet_mix;
        for index in 0..FRAME_SAMPLES_10MS {
            let wet = self.scaled_out[index] / RNNOISE_PCM_SCALE;
            self.dry[index] = self.dry[index] * dry_mix + wet * wet_mix;
        }
        on_frame(&self.dry);
    }
}

fn apply_tail(sample: f32, gate: Option<&mut NoiseGate>, gain: f32) -> f32 {
    let gated = match gate {
        Some(gate) => gate.process(sample),
        None => sample,
    };
    soft_limit(gated * gain)
}

/// Per-sample/frame microphone processing. No allocation, no locks after construction.
pub struct MicChain {
    highpass: Option<Biquad>,
    noise_suppressor: Option<NoiseSuppressor>,
    gate: Option<NoiseGate>,
    gain: f32,
}

impl MicChain {
    pub fn new(settings: &MicSettings) -> Self {
        Self {
            highpass: settings
                .hpf_hz
                .map(|hz| Biquad::highpass(hz as f32, SAMPLE_RATE as f32)),
            noise_suppressor: settings.noise_suppression.map(NoiseSuppressor::new),
            gate: settings.gate.map(NoiseGate::new),
            gain: 10.0_f32.powf(settings.gain_db / 20.0),
        }
    }

    /// Processes one sample directly (bypasses 480-sample RNNoise framing).
    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let filtered = match self.highpass.as_mut() {
            Some(highpass) => highpass.process(sample),
            None => sample,
        };
        apply_tail(filtered, self.gate.as_mut(), self.gain)
    }

    /// Processes a mono sample through the full chain, emitting processed samples as frames complete.
    pub fn process_into(&mut self, sample: f32, mut emit: impl FnMut(f32)) {
        let filtered = match self.highpass.as_mut() {
            Some(highpass) => highpass.process(sample),
            None => sample,
        };
        let Some(suppressor) = self.noise_suppressor.as_mut() else {
            emit(apply_tail(filtered, self.gate.as_mut(), self.gain));
            return;
        };

        let gate = &mut self.gate;
        let gain = self.gain;
        suppressor.push(filtered, |frame| {
            for &denoised in frame {
                emit(apply_tail(denoised, gate.as_mut(), gain));
            }
        });
    }
}

/// Shared meter values, written by the audio callback and polled by the UI.
#[derive(Default)]
pub struct MicMeter {
    rms: AtomicU32,
    peak: AtomicU32,
}

impl MicMeter {
    pub fn rms(&self) -> f32 {
        f32::from_bits(self.rms.load(Ordering::Relaxed))
    }

    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }

    fn update(&self, rms: f32, peak: f32) {
        self.rms.store(rms.to_bits(), Ordering::Relaxed);
        self.peak.store(peak.to_bits(), Ordering::Relaxed);
    }
}

/// Maximum duration buffered for Mic Studio's test-recording playback (10 seconds).
const TEST_RECORDING_CAPACITY: usize = SAMPLE_RATE as usize * 10;

/// Input and output streams for one running mic session.
pub struct MicStudio {
    running: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
    record_rx: Mutex<Consumer<f32>>,
    thread: Option<JoinHandle<()>>,
    meter: Arc<MicMeter>,
}

impl MicStudio {
    pub fn start(
        input_name: &str,
        output_name: &str,
        settings: MicSettings,
    ) -> Result<Self, String> {
        Self::spawn_internal(
            input_name,
            Some(output_name.to_string()),
            settings,
            Vec::new(),
        )
    }

    /// Captures and processes the microphone, pushing dual-mono 48 kHz stereo into `feeds`.
    pub fn start_feeds(
        input_name: &str,
        settings: MicSettings,
        feeds: Vec<Producer<f32>>,
    ) -> Result<Self, String> {
        Self::spawn_internal(input_name, None, settings, feeds)
    }

    fn spawn_internal(
        input_name: &str,
        output_name: Option<String>,
        settings: MicSettings,
        feeds: Vec<Producer<f32>>,
    ) -> Result<Self, String> {
        let running = Arc::new(AtomicBool::new(true));
        let muted = Arc::new(AtomicBool::new(false));
        let recording = Arc::new(AtomicBool::new(false));
        let (record_tx, record_rx) = rtrb::RingBuffer::<f32>::new(TEST_RECORDING_CAPACITY);
        let meter = Arc::new(MicMeter::default());
        let (startup, answer) = mpsc::channel();

        let thread_running = Arc::clone(&running);
        let thread_muted = Arc::clone(&muted);
        let thread_recording = Arc::clone(&recording);
        let thread_meter = Arc::clone(&meter);
        let input = input_name.to_string();
        let thread = thread::spawn(move || {
            mic_thread(
                &input,
                output_name.as_deref(),
                settings,
                feeds,
                thread_running,
                thread_muted,
                thread_recording,
                record_tx,
                thread_meter,
                startup,
            )
        });

        match answer.recv() {
            Ok(Ok(())) => Ok(Self {
                running,
                muted,
                recording,
                record_rx: Mutex::new(record_rx),
                thread: Some(thread),
                meter,
            }),
            Ok(Err(error)) => {
                running.store(false, Ordering::Relaxed);
                let _ = thread.join();
                Err(error)
            }
            Err(_) => Err("mic thread failed to start".to_string()),
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// Starts capturing processed mono samples into the test-recording ring buffer.
    pub fn start_test_recording(&self) -> Result<(), String> {
        self.recording.store(false, Ordering::Relaxed);
        let mut rx = self.record_rx.lock().map_err(|error| error.to_string())?;
        while rx.pop().is_ok() {}
        self.recording.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Stops test recording and returns the captured dual-mono 48 kHz audio.
    pub fn finish_test_recording(&self) -> Result<CanonicalAudio, String> {
        self.recording.store(false, Ordering::Relaxed);
        let mut rx = self.record_rx.lock().map_err(|error| error.to_string())?;
        collect_dual_mono_recording(&mut rx)
    }

    pub fn meter(&self) -> Arc<MicMeter> {
        Arc::clone(&self.meter)
    }
}

fn collect_dual_mono_recording(rx: &mut Consumer<f32>) -> Result<CanonicalAudio, String> {
    let mut samples = Vec::new();
    while let Ok(sample) = rx.pop() {
        samples.push(sample);
        samples.push(sample);
    }
    if samples.is_empty() {
        return Err("no test audio recorded".to_string());
    }
    Ok(CanonicalAudio { samples })
}

impl Drop for MicStudio {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug)]
pub struct DeviceList {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
    pub virtual_device: Option<String>,
}

/// Detects the platform's guided virtual mic device (`BlackHole 2ch` on macOS, `CABLE Input` on Windows).
pub fn detect_virtual_device(outputs: &[String]) -> Option<String> {
    if cfg!(target_os = "macos") {
        return outputs
            .iter()
            .find(|name| name.to_lowercase().contains("blackhole 2ch"))
            .or_else(|| {
                outputs
                    .iter()
                    .find(|name| name.to_lowercase().contains("blackhole"))
            })
            .cloned();
    }
    if cfg!(target_os = "windows") {
        return outputs
            .iter()
            .find(|name| name.to_lowercase().contains("cable input"))
            .cloned();
    }
    None
}

/// Lists devices that can actually run the canonical 48 kHz format.
pub fn device_list() -> Result<DeviceList, String> {
    let host = cpal::default_host();
    let mut list = DeviceList {
        inputs: Vec::new(),
        outputs: Vec::new(),
        default_input: host.default_input_device().and_then(|d| d.name().ok()),
        default_output: host.default_output_device().and_then(|d| d.name().ok()),
        virtual_device: None,
    };

    for device in host.devices().map_err(|error| error.to_string())? {
        let name = device.name().map_err(|error| error.to_string())?;
        if choose_input_config(&device).is_ok() {
            list.inputs.push(name.clone());
        }
        // Outputs may run at any rate; the mic output stage resamples to match them.
        if choose_output_config(&device).is_ok() {
            list.outputs.push(name);
        }
    }
    list.virtual_device = detect_virtual_device(&list.outputs);
    Ok(list)
}

fn find_device(host: &cpal::Host, name: &str, input: bool) -> Result<cpal::Device, String> {
    let needle = name.to_lowercase();
    for device in host.devices().map_err(|error| error.to_string())? {
        let device_name = device.name().unwrap_or_default();
        if !device_name.to_lowercase().contains(&needle) {
            continue;
        }
        let supported = if input {
            device.default_input_config().is_ok()
        } else {
            device.default_output_config().is_ok()
        };
        if supported {
            return Ok(device);
        }
    }
    let role = if input { "input" } else { "output" };
    Err(format!("no {role} device matches {name:?}"))
}

/// Picks an f32 input configuration, preferring 48 kHz and resampling any other rate.
fn choose_input_config(
    device: &cpal::Device,
) -> Result<(cpal::SupportedStreamConfig, u16), String> {
    let ranges: Vec<_> = device
        .supported_input_configs()
        .map_err(|error| error.to_string())?
        .filter(|range| {
            range.sample_format() == cpal::SampleFormat::F32
                && (range.channels() == 1 || range.channels() == 2)
        })
        .collect();
    if ranges.is_empty() {
        return Err(format!(
            "{} does not support f32 mono/stereo input",
            device.name().unwrap_or_default()
        ));
    }

    for channels in [1_u16, 2_u16] {
        if let Some(range) = ranges.iter().find(|range| {
            range.channels() == channels
                && range.min_sample_rate().0 <= SAMPLE_RATE
                && SAMPLE_RATE <= range.max_sample_rate().0
        }) {
            return Ok((
                range.with_sample_rate(cpal::SampleRate(SAMPLE_RATE)),
                channels,
            ));
        }
    }

    if let Ok(default) = device.default_input_config()
        && default.sample_format() == cpal::SampleFormat::F32
        && (default.channels() == 1 || default.channels() == 2)
    {
        let channels = default.channels();
        return Ok((default, channels));
    }

    let range = ranges
        .into_iter()
        .max_by_key(|range| range.max_sample_rate().0)
        .ok_or_else(|| "no supported input config".to_string())?;
    let channels = range.channels();
    Ok((range.with_sample_rate(range.max_sample_rate()), channels))
}

#[allow(clippy::too_many_arguments)]
fn mic_thread(
    input_name: &str,
    output_name: Option<&str>,
    settings: MicSettings,
    mut feeds: Vec<Producer<f32>>,
    running: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
    record_tx: Producer<f32>,
    meter: Arc<MicMeter>,
    startup: mpsc::Sender<Result<(), String>>,
) {
    let result = (|| -> Result<Vec<cpal::Stream>, String> {
        let host = cpal::default_host();
        let input_device = find_device(&host, input_name, true)?;
        let (input_config, channels) = choose_input_config(&input_device)?;

        let mut streams = Vec::new();
        if let Some(output_name) = output_name {
            let output_device = find_device(&host, output_name, false)?;
            let output_config =
                choose_output_config(&output_device).map_err(|error| error.to_string())?;
            let (producer, consumer) = rtrb::RingBuffer::<f32>::new(SAMPLE_RATE as usize * 2);
            feeds.push(producer);
            let output_stream = open_output(&output_device, &output_config, consumer)?;
            output_stream.play().map_err(|error| error.to_string())?;
            streams.push(output_stream);
        }

        let input_stream = open_input(
            &input_device,
            &input_config,
            channels,
            settings,
            feeds,
            muted,
            recording,
            record_tx,
            meter,
        )?;
        input_stream.play().map_err(|error| error.to_string())?;
        streams.push(input_stream);
        Ok(streams)
    })();

    match result {
        Ok(streams) => {
            let _ = startup.send(Ok(()));
            while running.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
            drop(streams);
        }
        Err(error) => {
            let _ = startup.send(Err(error));
        }
    }
}

/// Preallocated mono resampler converting non-48 kHz inputs (e.g. Bluetooth HFP) to 48 kHz.
struct MicInputResampler {
    resampler: Option<FftFixedInOut<f32>>,
    chunk_in: usize,
    in_buf: Vec<f32>,
    out_buf: Vec<f32>,
    filled: usize,
}

impl MicInputResampler {
    fn new(input_rate: u32) -> Result<Self, String> {
        if input_rate == SAMPLE_RATE {
            return Ok(Self {
                resampler: None,
                chunk_in: 0,
                in_buf: Vec::new(),
                out_buf: Vec::new(),
                filled: 0,
            });
        }

        let resampler =
            FftFixedInOut::<f32>::new(input_rate as usize, SAMPLE_RATE as usize, 1024, 1)
                .map_err(|error| error.to_string())?;
        let chunk_in = resampler.input_frames_next();
        let chunk_out = resampler.output_frames_next();
        Ok(Self {
            resampler: Some(resampler),
            chunk_in,
            in_buf: vec![0.0; chunk_in],
            out_buf: vec![0.0; chunk_out],
            filled: 0,
        })
    }

    fn push(&mut self, mono: f32, mut emit: impl FnMut(f32)) {
        let Some(resampler) = self.resampler.as_mut() else {
            emit(mono);
            return;
        };

        self.in_buf[self.filled] = mono;
        self.filled += 1;
        if self.filled < self.chunk_in {
            return;
        }
        self.filled = 0;

        let inputs = [self.in_buf.as_slice()];
        let mut outputs = [self.out_buf.as_mut_slice()];
        if let Ok((_, written)) = resampler.process_into_buffer(&inputs, &mut outputs, None) {
            for &sample in &self.out_buf[..written] {
                emit(sample);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn open_input(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    channels: u16,
    settings: MicSettings,
    mut feeds: Vec<Producer<f32>>,
    muted: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
    mut record_tx: Producer<f32>,
    meter: Arc<MicMeter>,
) -> Result<cpal::Stream, String> {
    let channels = channels as usize;
    let mut chain = MicChain::new(&settings);
    let mut resampler = MicInputResampler::new(supported.sample_rate().0)?;
    device
        .build_input_stream(
            &supported.config(),
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                let mut peak = 0.0_f32;
                let mut sum_squares = 0.0_f32;
                let mut count = 0_usize;
                let is_muted = muted.load(Ordering::Relaxed);
                let is_recording = recording.load(Ordering::Relaxed);

                for frame in data.chunks(channels) {
                    if frame.len() < channels {
                        continue;
                    }
                    let mono = match (channels, settings.channel) {
                        (1, _) => frame[0],
                        (_, ChannelMode::Left) => frame[0],
                        (_, ChannelMode::Right) => frame[1],
                        (_, ChannelMode::Mix) => (frame[0] + frame[1]) / 2.0,
                    };
                    resampler.push(mono, |resampled| {
                        chain.process_into(resampled, |processed| {
                            // Keep DSP filters warm while muted by zeroing after MicChain.
                            let out = if is_muted { 0.0 } else { processed };
                            peak = peak.max(out.abs());
                            sum_squares += out * out;
                            count += 1;

                            if is_recording {
                                let _ = record_tx.push(out);
                            }

                            // Dual-mono: the processed mic is identical on both channels.
                            for producer in &mut feeds {
                                let _ = producer.push(out);
                                let _ = producer.push(out);
                            }
                        });
                    });
                }

                if count > 0 {
                    meter.update((sum_squares / count as f32).sqrt(), peak);
                }
            },
            |error| eprintln!("mic input error: {error}"),
            None,
        )
        .map_err(|error| error.to_string())
}

/// Consumes 48 kHz interleaved stereo samples and resamples when the output device differs.
///
/// All buffers are preallocated so `render` never allocates inside the audio callback.
struct MicOutputStage {
    consumer: Consumer<f32>,
    resampler: Option<FftFixedInOut<f32>>,
    chunk_in: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    out_left: Vec<f32>,
    out_right: Vec<f32>,
    pending: Vec<f32>,
}

impl MicOutputStage {
    fn new(consumer: Consumer<f32>, device_rate: u32) -> Result<Self, String> {
        if device_rate == SAMPLE_RATE {
            return Ok(Self {
                consumer,
                resampler: None,
                chunk_in: 0,
                left: Vec::new(),
                right: Vec::new(),
                out_left: Vec::new(),
                out_right: Vec::new(),
                pending: Vec::new(),
            });
        }

        let resampler =
            FftFixedInOut::<f32>::new(SAMPLE_RATE as usize, device_rate as usize, 1024, CHANNELS)
                .map_err(|error| error.to_string())?;
        let chunk_in = resampler.input_frames_next();
        let chunk_out = resampler.output_frames_next();
        Ok(Self {
            consumer,
            resampler: Some(resampler),
            chunk_in,
            left: vec![0.0; chunk_in],
            right: vec![0.0; chunk_in],
            out_left: vec![0.0; chunk_out],
            out_right: vec![0.0; chunk_out],
            pending: Vec::with_capacity((chunk_out * CHANNELS * 4).max(65_536)),
        })
    }

    fn render(&mut self, output: &mut [f32]) {
        let Some(resampler) = self.resampler.as_mut() else {
            for sample in output.iter_mut() {
                *sample = self.consumer.pop().unwrap_or(0.0);
            }
            return;
        };

        while self.pending.len() < output.len() {
            // Wait for a complete FFT block rather than zero-padding partial ring data into the
            // resampler, which would introduce audible clicks on startup or jitter.
            if self.consumer.slots() < self.chunk_in * CHANNELS {
                break;
            }
            for index in 0..self.chunk_in {
                self.left[index] = self.consumer.pop().unwrap_or(0.0);
                self.right[index] = self.consumer.pop().unwrap_or(0.0);
            }

            let inputs = [self.left.as_slice(), self.right.as_slice()];
            let mut outputs = [self.out_left.as_mut_slice(), self.out_right.as_mut_slice()];
            let (_, written) = match resampler.process_into_buffer(&inputs, &mut outputs, None) {
                Ok(result) => result,
                Err(_) => {
                    output.fill(0.0);
                    return;
                }
            };
            if written == 0 {
                break;
            }
            for index in 0..written {
                self.pending.push(self.out_left[index]);
                self.pending.push(self.out_right[index]);
            }
        }

        let available = self.pending.len().min(output.len());
        output[..available].copy_from_slice(&self.pending[..available]);
        self.pending.drain(..available);
        output[available..].fill(0.0);
    }
}

fn open_output(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    consumer: Consumer<f32>,
) -> Result<cpal::Stream, String> {
    let mut stage = MicOutputStage::new(consumer, supported.sample_rate().0)?;
    device
        .build_output_stream(
            &supported.config(),
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                stage.render(data);
            },
            |error| eprintln!("mic output error: {error}"),
            None,
        )
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn highpass_removes_dc_offset() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: Some(80),
            noise_suppression: None,
            gate: None,
            channel: ChannelMode::Mix,
        });
        let mut last = 0.0;
        for _ in 0..4_800 {
            last = chain.process_sample(1.0);
        }
        assert!(last.abs() < 0.01, "DC should be filtered out, got {last}");
    }

    #[test]
    fn highpass_keeps_voice_band_content() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: Some(80),
            noise_suppression: None,
            gate: None,
            channel: ChannelMode::Mix,
        });
        let input: Vec<f32> = (0..4_800)
            .map(|index| {
                (2.0 * std::f32::consts::PI * 1_000.0 * index as f32 / SAMPLE_RATE as f32).sin()
                    * 0.5
            })
            .collect();
        let output: Vec<f32> = input.iter().map(|s| chain.process_sample(*s)).collect();

        assert!((rms(&output) - rms(&input)).abs() < 0.01);
    }

    #[test]
    fn large_gain_cannot_clip() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 24.0,
            hpf_hz: None,
            noise_suppression: None,
            gate: None,
            channel: ChannelMode::Mix,
        });
        for _ in 0..480 {
            assert!(chain.process_sample(0.5).abs() <= 1.0);
        }
    }

    #[test]
    fn gate_attenuates_signal_below_threshold() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: None,
            noise_suppression: None,
            gate: Some(GateSettings {
                threshold_db: -30.0,
                release_ms: 20,
            }),
            channel: ChannelMode::Mix,
        });
        let quiet: Vec<f32> = (0..4_800)
            .map(|index| {
                (2.0 * std::f32::consts::PI * 440.0 * index as f32 / SAMPLE_RATE as f32).sin()
                    * 0.005
            })
            .collect();
        let output: Vec<f32> = quiet.iter().map(|s| chain.process_sample(*s)).collect();
        assert!(rms(&output) < 0.0005);
    }

    #[test]
    fn gate_passes_signal_above_threshold_and_closes_after_release() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: None,
            noise_suppression: None,
            gate: Some(GateSettings {
                threshold_db: -30.0,
                release_ms: 20,
            }),
            channel: ChannelMode::Mix,
        });
        let loud: Vec<f32> = (0..4_800)
            .map(|index| {
                (2.0 * std::f32::consts::PI * 1_000.0 * index as f32 / SAMPLE_RATE as f32).sin()
                    * 0.5
            })
            .collect();
        let loud_out: Vec<f32> = loud.iter().map(|s| chain.process_sample(*s)).collect();
        // Skip the initial 2 ms attack ramp (~96 samples).
        assert!((rms(&loud_out[240..]) - rms(&loud[240..])).abs() < 0.01);

        let tail: Vec<f32> = (0..9_600)
            .map(|index| {
                (2.0 * std::f32::consts::PI * 440.0 * index as f32 / SAMPLE_RATE as f32).sin()
                    * 0.005
            })
            .collect();
        let tail_out: Vec<f32> = tail.iter().map(|s| chain.process_sample(*s)).collect();
        assert!(
            rms(&tail_out[7_200..]) < 0.0005,
            "gate did not close after release"
        );
    }

    #[test]
    fn output_stage_resamples_for_44khz_devices() {
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(SAMPLE_RATE as usize);
        for index in 0..4_800 {
            let value = 0.5
                * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / SAMPLE_RATE as f32).sin();
            producer.push(value).unwrap();
            producer.push(value).unwrap();
        }

        let mut stage = MicOutputStage::new(consumer, 44_100).unwrap();
        let mut output = vec![0.0; 1_024];
        let mut saw_audio = false;
        for _ in 0..8 {
            stage.render(&mut output);
            assert!(output.iter().all(|sample| sample.is_finite()));
            if output.iter().any(|sample| sample.abs() > 0.1) {
                saw_audio = true;
            }
        }
        assert!(saw_audio, "resampled mic output stayed silent");
    }

    #[test]
    fn rnnoise_reduces_stationary_noise() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: None,
            noise_suppression: Some(NoiseSuppressionSettings { strength: 1.0 }),
            gate: None,
            channel: ChannelMode::Mix,
        });
        let mut seed = 0x1234_5678_u32;
        let noise: Vec<f32> = (0..FRAME_SAMPLES_10MS * 100)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 16) as f32 / 32_768.0 - 1.0) * 0.02
            })
            .collect();

        let mut output = Vec::with_capacity(noise.len());
        for sample in &noise {
            chain.process_into(*sample, |processed| output.push(processed));
        }
        assert_eq!(output.len(), noise.len());
        // Skip the first 500 ms so the RNN state settles on the stationary noise floor.
        let settled = FRAME_SAMPLES_10MS * 50;
        let out_rms = rms(&output[settled..]);
        let in_rms = rms(&noise[settled..]);
        assert!(
            out_rms < in_rms * 0.5,
            "expected >50% noise reduction: in_rms={in_rms}, out_rms={out_rms}"
        );
    }

    #[test]
    fn rnnoise_strength_zero_passes_dry_signal() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: None,
            noise_suppression: Some(NoiseSuppressionSettings { strength: 0.0 }),
            gate: None,
            channel: ChannelMode::Mix,
        });
        let input: Vec<f32> = (0..FRAME_SAMPLES_10MS * 10)
            .map(|index| {
                (2.0 * std::f32::consts::PI * 1_000.0 * index as f32 / SAMPLE_RATE as f32).sin()
                    * 0.4
            })
            .collect();

        let mut output = Vec::with_capacity(input.len());
        for sample in &input {
            chain.process_into(*sample, |processed| output.push(processed));
        }
        assert_eq!(output.len(), input.len());
        for (got, expected) in output.iter().zip(&input) {
            assert!((got - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn rnnoise_preserves_voice_band_tone() {
        let mut chain = MicChain::new(&MicSettings {
            gain_db: 0.0,
            hpf_hz: None,
            noise_suppression: Some(NoiseSuppressionSettings { strength: 1.0 }),
            gate: None,
            channel: ChannelMode::Mix,
        });
        let input: Vec<f32> = (0..FRAME_SAMPLES_10MS * 20)
            .map(|index| {
                (2.0 * std::f32::consts::PI * 440.0 * index as f32 / SAMPLE_RATE as f32).sin() * 0.3
            })
            .collect();

        let mut output = Vec::with_capacity(input.len());
        for sample in &input {
            chain.process_into(*sample, |processed| output.push(processed));
        }
        let settled = FRAME_SAMPLES_10MS * 2;
        assert!(rms(&output[settled..]) > rms(&input[settled..]) * 0.5);
    }

    #[test]
    fn virtual_device_detection_matches_platform_driver() {
        let outputs = vec![
            "MacBook Pro Speakers".to_string(),
            "BlackHole 16ch".to_string(),
            "BlackHole 2ch".to_string(),
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
        ];
        let detected = detect_virtual_device(&outputs);
        if cfg!(target_os = "macos") {
            assert_eq!(detected.as_deref(), Some("BlackHole 2ch"));
        } else if cfg!(target_os = "windows") {
            assert_eq!(
                detected.as_deref(),
                Some("CABLE Input (VB-Audio Virtual Cable)")
            );
        } else {
            assert_eq!(detected, None);
        }
    }

    #[test]
    fn input_resampler_converts_44khz_to_48khz() {
        let mut resampler = MicInputResampler::new(44_100).unwrap();
        let mut out = Vec::new();
        for index in 0..4_410 {
            let sample = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / 44_100.0).sin();
            resampler.push(sample, |s| out.push(s));
        }
        assert!(!out.is_empty());
        assert!(out.iter().all(|s| s.is_finite()));
        assert!(out.iter().any(|s| s.abs() > 0.2));
    }

    #[test]
    fn test_recording_captures_dual_mono_audio() {
        let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(64);
        tx.push(0.25).unwrap();
        tx.push(-0.5).unwrap();

        let audio = collect_dual_mono_recording(&mut rx).unwrap();
        assert_eq!(audio.frames(), 2);
        assert_eq!(audio.samples, vec![0.25, 0.25, -0.5, -0.5]);
    }
}
