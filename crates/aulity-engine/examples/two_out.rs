//! M0 spike: one input stream and two output streams on separate devices via cpal.
//!
//! Run `cargo run --example two_out -- --list` first to see device names, then
//! `cargo run --example two_out -- --out-b "BlackHole 2ch"` to mix the default microphone into
//! two outputs for a few seconds. Input is attenuated so monitor playback cannot feed back.

use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer};

use aulity_engine::format::{CHANNELS, SAMPLE_RATE};

/// Ring capacity in frames; 100 ms absorbs scheduler jitter without adding audible latency.
const RING_FRAMES: usize = SAMPLE_RATE as usize / 10;

/// Mic monitoring is quiet on purpose: this spike must not create a feedback loop.
const MONITOR_GAIN: f32 = 0.05;

struct Args {
    list: bool,
    seconds: u64,
    input: Option<String>,
    out_a: Option<String>,
    out_b: Option<String>,
}

impl Args {
    fn parse() -> Self {
        let mut args = Self {
            list: false,
            seconds: 5,
            input: None,
            out_a: None,
            out_b: None,
        };
        let mut iter = std::env::args().skip(1);
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--list" => args.list = true,
                "--seconds" => {
                    args.seconds = iter.next().and_then(|v| v.parse().ok()).unwrap_or(5);
                }
                "--in" => args.input = iter.next(),
                "--out-a" => args.out_a = iter.next(),
                "--out-b" => args.out_b = iter.next(),
                other => eprintln!("ignoring unknown flag {other}"),
            }
        }
        args
    }
}

#[derive(Default)]
struct Stats {
    input_frames: AtomicU64,
    dropped_a: AtomicU64,
    dropped_b: AtomicU64,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let host = cpal::default_host();
    if args.list {
        return list_devices(&host);
    }
    run(&host, &args)
}

fn list_devices(host: &cpal::Host) -> Result<(), Box<dyn Error>> {
    let default_in = host.default_input_device().and_then(|d| d.name().ok());
    let default_out = host.default_output_device().and_then(|d| d.name().ok());

    for device in host.devices()? {
        let name = device.name()?;
        let mut roles = Vec::new();
        if device.default_input_config().is_ok() {
            roles.push("input");
        }
        if device.default_output_config().is_ok() {
            roles.push("output");
        }
        if roles.is_empty() {
            continue;
        }

        let mut markers = Vec::new();
        if default_in.as_deref() == Some(name.as_str()) {
            markers.push("default input");
        }
        if default_out.as_deref() == Some(name.as_str()) {
            markers.push("default output");
        }
        let marker_text = if markers.is_empty() {
            String::new()
        } else {
            format!(" ({})", markers.join(", "))
        };
        println!("{name} [{}{marker_text}]", roles.join(", "));
    }
    Ok(())
}

/// Finds a device by case-insensitive substring, skipping one device by exact name.
///
/// `exclude` keeps the two outputs on genuinely different hardware, which is the point of the
/// spike: two streams that do not share a clock.
fn find_device(
    host: &cpal::Host,
    filter: Option<&str>,
    input: bool,
    exclude: Option<&str>,
) -> Result<cpal::Device, Box<dyn Error>> {
    let needle = filter.map(str::to_lowercase);
    for device in host.devices()? {
        let name = device.name()?;
        let supported = if input {
            device.default_input_config().is_ok()
        } else {
            device.default_output_config().is_ok()
        };
        if !supported || exclude == Some(name.as_str()) {
            continue;
        }
        if needle
            .as_ref()
            .is_some_and(|n| !name.to_lowercase().contains(n))
        {
            continue;
        }
        return Ok(device);
    }

    let role = if input { "input" } else { "output" };
    Err(format!("no {role} device matched filter {filter:?}").into())
}

/// Picks an f32 configuration at the canonical sample rate.
///
/// Real devices rarely default to 48 kHz, so the spike selects a supported range instead of
/// trusting `default_*_config`. Resampling is out of scope for M0.
fn stream_config(device: &cpal::Device, input: bool) -> Result<cpal::StreamConfig, Box<dyn Error>> {
    let name = device.name().unwrap_or_else(|_| "<unknown>".into());
    let ranges: Vec<cpal::SupportedStreamConfigRange> = if input {
        device.supported_input_configs()?.collect()
    } else {
        device.supported_output_configs()?.collect()
    };

    let usable: Vec<_> = ranges
        .into_iter()
        .filter(|range| {
            range.sample_format() == cpal::SampleFormat::F32
                && range.min_sample_rate().0 <= SAMPLE_RATE
                && SAMPLE_RATE <= range.max_sample_rate().0
        })
        .collect();

    let wanted_channels: &[u16] = if input { &[2, 1] } else { &[2] };
    for channels in wanted_channels {
        if let Some(range) = usable.iter().find(|range| range.channels() == *channels) {
            let supported = range.with_sample_rate(cpal::SampleRate(SAMPLE_RATE));
            return Ok(supported.config());
        }
    }

    Err(format!(
        "{name} has no f32 {SAMPLE_RATE} Hz configuration with channels {wanted_channels:?}"
    )
    .into())
}

fn open_input(
    device: &cpal::Device,
    mut producer_a: Producer<f32>,
    mut producer_b: Producer<f32>,
    stats: Arc<Stats>,
) -> Result<cpal::Stream, Box<dyn Error>> {
    let config = stream_config(device, true)?;
    let channels = config.channels as usize;
    println!(
        "input: {} ({} ch, {} Hz)",
        device.name()?,
        config.channels,
        config.sample_rate.0
    );

    let stream = device.build_input_stream(
        &config,
        move |data: &[f32], _: &cpal::InputCallbackInfo| {
            for frame in data.chunks(channels) {
                if frame.len() < channels {
                    continue;
                }
                let (left, right) = if channels == 1 {
                    (frame[0], frame[0])
                } else {
                    (frame[0], frame[1])
                };
                stats.input_frames.fetch_add(1, Ordering::Relaxed);

                for sample in [left * MONITOR_GAIN, right * MONITOR_GAIN] {
                    // Both rings must see the same interleaved order, or one output would swap
                    // left and right relative to the other.
                    if producer_a.push(sample).is_err() {
                        stats.dropped_a.fetch_add(1, Ordering::Relaxed);
                    }
                    if producer_b.push(sample).is_err() {
                        stats.dropped_b.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        },
        |error| eprintln!("input stream error: {error}"),
        None,
    )?;
    Ok(stream)
}

fn open_output(
    device: &cpal::Device,
    mut consumer: Consumer<f32>,
    underruns: Arc<AtomicU64>,
) -> Result<cpal::Stream, Box<dyn Error>> {
    let config = stream_config(device, false)?;
    println!(
        "output: {} ({} ch, {} Hz)",
        device.name()?,
        config.channels,
        config.sample_rate.0
    );

    let stream = device.build_output_stream(
        &config,
        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            for sample in data.iter_mut() {
                match consumer.pop() {
                    Ok(value) => *sample = value,
                    Err(_) => {
                        // Silence on an empty ring: replaying stale audio would sound worse.
                        *sample = 0.0;
                        underruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        },
        |error| eprintln!("output stream error: {error}"),
        None,
    )?;
    Ok(stream)
}

fn run(host: &cpal::Host, args: &Args) -> Result<(), Box<dyn Error>> {
    let input = match &args.input {
        Some(filter) => find_device(host, Some(filter), true, None)?,
        None => host
            .default_input_device()
            .ok_or("no default input device")?,
    };
    let out_a = match &args.out_a {
        Some(filter) => find_device(host, Some(filter), false, None)?,
        None => host
            .default_output_device()
            .ok_or("no default output device")?,
    };
    let out_a_name = out_a.name()?;
    let out_b = find_device(host, args.out_b.as_deref(), false, Some(&out_a_name))?;

    let stats = Arc::new(Stats::default());
    let underruns_a = Arc::new(AtomicU64::new(0));
    let underruns_b = Arc::new(AtomicU64::new(0));
    let (producer_a, consumer_a) = rtrb::RingBuffer::<f32>::new(RING_FRAMES * CHANNELS);
    let (producer_b, consumer_b) = rtrb::RingBuffer::<f32>::new(RING_FRAMES * CHANNELS);

    let input_stream = open_input(&input, producer_a, producer_b, Arc::clone(&stats))?;
    let output_a = open_output(&out_a, consumer_a, Arc::clone(&underruns_a))?;
    let output_b = open_output(&out_b, consumer_b, Arc::clone(&underruns_b))?;

    input_stream.play()?;
    output_a.play()?;
    output_b.play()?;

    println!(
        "running for {} s at gain {MONITOR_GAIN}; speak into the microphone",
        args.seconds
    );
    thread::sleep(Duration::from_secs(args.seconds));

    println!(
        "input frames: {}",
        stats.input_frames.load(Ordering::Relaxed)
    );
    println!(
        "dropped samples A/B: {}/{}",
        stats.dropped_a.load(Ordering::Relaxed),
        stats.dropped_b.load(Ordering::Relaxed)
    );
    println!(
        "underrun samples A/B: {}/{}",
        underruns_a.load(Ordering::Relaxed),
        underruns_b.load(Ordering::Relaxed)
    );
    Ok(())
}
