//! M0 spike: tap one process, silence its own output, and re-render it at a chosen gain.
//!
//! The binary is packaged as an .app so macOS attributes the audio-capture permission to it.
//! See package.sh for bundling and signing.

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

const AGGREGATE_NAME: &str = "AulityTapSpike";

unsafe extern "C" {
    fn AulityListProcesses() -> i32;
    fn AulityTapCreateForPID(pid: i32, out_tap: *mut u32, out_aggregate: *mut u32) -> i32;
    fn AulityTapDestroy(tap: u32, aggregate: u32) -> i32;
}

/// Guarantees the tap and aggregate are destroyed even when a later step fails.
///
/// Leaving a tap alive would keep the tapped app silent after the spike exits.
struct TapGuard {
    tap: u32,
    aggregate: u32,
}

impl TapGuard {
    fn create(pid: i32) -> Result<Self, Box<dyn Error>> {
        let mut tap = 0;
        let mut aggregate = 0;
        let status = unsafe { AulityTapCreateForPID(pid, &mut tap, &mut aggregate) };
        if status != 0 {
            return Err(format!(
                "tap creation failed with OSStatus {status}; check Screen & System Audio Recording"
            )
            .into());
        }
        Ok(Self { tap, aggregate })
    }
}

impl Drop for TapGuard {
    fn drop(&mut self) {
        let status = unsafe { AulityTapDestroy(self.tap, self.aggregate) };
        println!("tap destroyed (OSStatus {status}); the tapped app's audio is restored");
    }
}

struct Args {
    list: bool,
    pid: Option<i32>,
    gain: f32,
    seconds: u64,
}

impl Args {
    fn parse() -> Self {
        let mut args = Self {
            list: false,
            pid: None,
            gain: 1.0,
            seconds: 5,
        };
        let mut iter = std::env::args().skip(1);
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--list" => args.list = true,
                "--pid" => args.pid = iter.next().and_then(|v| v.parse().ok()),
                "--gain" => {
                    args.gain = iter.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
                }
                "--seconds" => {
                    args.seconds = iter.next().and_then(|v| v.parse().ok()).unwrap_or(5);
                }
                other => eprintln!("ignoring unknown flag {other}"),
            }
        }
        args
    }
}

#[derive(Default)]
struct Stats {
    frames: AtomicU64,
    audible_frames: AtomicU64,
    dropped: AtomicU64,
    underruns: AtomicU64,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    if args.list {
        let status = unsafe { AulityListProcesses() };
        if status != 0 {
            return Err(format!("process listing failed with OSStatus {status}").into());
        }
        return Ok(());
    }

    let pid = args
        .pid
        .ok_or("usage: aulity-tap-spike --pid <pid> [--gain 0.2] [--seconds 5], or --list")?;
    run(pid, &args)
}

/// Waits for the private aggregate device to show up in cpal's device list.
///
/// CoreAudio publishes new devices asynchronously, so a single immediate scan can miss it.
fn find_tap_device(host: &cpal::Host) -> Result<cpal::Device, Box<dyn Error>> {
    for _ in 0..50 {
        for device in host.devices()? {
            let name = device.name().unwrap_or_default();
            if name.contains(AGGREGATE_NAME) && device.default_input_config().is_ok() {
                return Ok(device);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err("aggregate device never appeared in cpal".into())
}

fn run(pid: i32, args: &Args) -> Result<(), Box<dyn Error>> {
    let _tap = TapGuard::create(pid)?;
    println!("tap created for pid {pid}");

    let host = cpal::default_host();
    let tap_device = find_tap_device(&host)?;
    let output_device = host
        .default_output_device()
        .ok_or("no default output device")?;

    let input_config = tap_device.default_input_config()?;
    let output_config = output_device.default_output_config()?;
    println!(
        "tap input: {} ({:?}, {} ch, {} Hz)",
        tap_device.name()?,
        input_config.sample_format(),
        input_config.channels(),
        input_config.sample_rate().0
    );
    println!(
        "monitor output: {} ({:?}, {} ch, {} Hz)",
        output_device.name()?,
        output_config.sample_format(),
        output_config.channels(),
        output_config.sample_rate().0
    );

    if input_config.sample_format() != cpal::SampleFormat::F32
        || output_config.sample_format() != cpal::SampleFormat::F32
    {
        return Err("spike only handles f32 streams".into());
    }
    if input_config.sample_rate() != output_config.sample_rate() {
        // Resampling is deliberately out of scope for M0; report instead of guessing.
        return Err("tap and output sample rates differ".into());
    }

    let stats = Arc::new(Stats::default());
    let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(48_000 * 2 * 2);

    let input_channels = input_config.channels() as usize;
    let input_stream = {
        let stats = Arc::clone(&stats);
        tap_device.build_input_stream(
            &input_config.config(),
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                for frame in data.chunks(input_channels) {
                    stats.frames.fetch_add(1, Ordering::Relaxed);
                    if frame.iter().any(|sample| sample.abs() > 1e-4) {
                        stats.audible_frames.fetch_add(1, Ordering::Relaxed);
                    }
                    for sample in frame {
                        if producer.push(*sample).is_err() {
                            stats.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            },
            |error| eprintln!("tap input error: {error}"),
            None,
        )?
    };

    let output_stream = {
        let stats = Arc::clone(&stats);
        let gain = args.gain;
        output_device.build_output_stream(
            &output_config.config(),
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                for sample in data.iter_mut() {
                    *sample = match consumer.pop() {
                        Ok(value) => value * gain,
                        Err(_) => {
                            stats.underruns.fetch_add(1, Ordering::Relaxed);
                            0.0
                        }
                    };
                }
            },
            |error| eprintln!("monitor output error: {error}"),
            None,
        )?
    };

    input_stream.play()?;
    output_stream.play()?;
    println!(
        "tapping pid {pid} for {} s at gain {}",
        args.seconds, args.gain
    );
    thread::sleep(Duration::from_secs(args.seconds));

    drop(output_stream);
    drop(input_stream);
    println!(
        "frames={} audible={} dropped={} underruns={}",
        stats.frames.load(Ordering::Relaxed),
        stats.audible_frames.load(Ordering::Relaxed),
        stats.dropped.load(Ordering::Relaxed),
        stats.underruns.load(Ordering::Relaxed)
    );
    Ok(())
}
