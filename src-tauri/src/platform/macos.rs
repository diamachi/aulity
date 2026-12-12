//! macOS CoreAudio process discovery and live process-tap audio sessions.

use std::{
    ffi::{CStr, CString},
    os::raw::c_char,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use aulity_engine::mixer::soft_limit;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use super::{AudioApp, RawProcessInfo, group_processes};

static NEXT_TAP_ID: AtomicU64 = AtomicU64::new(1);

#[repr(C)]
struct AulityProcessEntry {
    pid: i32,
    parent_pid: i32,
    object_id: u32,
    running_output: u32,
    bundle_id: [c_char; 256],
    app_name: [c_char; 256],
    parent_bundle_id: [c_char; 256],
    parent_app_name: [c_char; 256],
}

unsafe extern "C" {
    fn AulityCopyProcesses(out_entries: *mut *mut AulityProcessEntry, out_count: *mut u32) -> i32;
    fn AulityFreeProcesses(entries: *mut AulityProcessEntry);
    fn AulityTapCreateForPIDs(
        pids: *const i32,
        count: u32,
        aggregate_name: *const c_char,
        out_tap: *mut u32,
        out_aggregate: *mut u32,
    ) -> i32;
    fn AulityTapDestroy(tap: u32, aggregate: u32) -> i32;
}

fn cstr_to_string(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub fn list_audio_apps() -> Result<Vec<AudioApp>, String> {
    let mut entries_ptr: *mut AulityProcessEntry = std::ptr::null_mut();
    let mut count: u32 = 0;

    let status = unsafe { AulityCopyProcesses(&mut entries_ptr, &mut count) };
    if status != 0 {
        return Err(format!(
            "failed to enumerate audio processes (OSStatus {status})"
        ));
    }

    let raw = if entries_ptr.is_null() || count == 0 {
        Vec::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(entries_ptr, count as usize) };
        let collected = slice
            .iter()
            .map(|entry| RawProcessInfo {
                pid: entry.pid.max(0) as u32,
                bundle_id: cstr_to_string(&entry.bundle_id),
                app_name: cstr_to_string(&entry.app_name),
                parent_bundle_id: cstr_to_string(&entry.parent_bundle_id),
                parent_app_name: cstr_to_string(&entry.parent_app_name),
                running_output: entry.running_output != 0,
            })
            .collect();
        unsafe { AulityFreeProcesses(entries_ptr) };
        collected
    };

    Ok(group_processes(raw, std::process::id()))
}

struct TapGuard {
    tap: u32,
    aggregate: u32,
}

impl TapGuard {
    fn create(pids: &[u32], aggregate_name: &str) -> Result<Self, String> {
        let pids_i32: Vec<i32> = pids.iter().map(|pid| *pid as i32).collect();
        let c_name = CString::new(aggregate_name).map_err(|error| error.to_string())?;
        let mut tap = 0;
        let mut aggregate = 0;
        let status = unsafe {
            AulityTapCreateForPIDs(
                pids_i32.as_ptr(),
                pids_i32.len() as u32,
                c_name.as_ptr(),
                &mut tap,
                &mut aggregate,
            )
        };
        if status != 0 {
            return Err(format!(
                "tap creation failed (OSStatus {status}); grant Screen & System Audio Recording"
            ));
        }
        Ok(Self { tap, aggregate })
    }
}

impl Drop for TapGuard {
    fn drop(&mut self) {
        unsafe {
            AulityTapDestroy(self.tap, self.aggregate);
        }
    }
}

/// Active process-tap re-rendering loop for a single app's PIDs.
pub struct TapSession {
    pids: Vec<u32>,
    gain: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TapSession {
    pub fn start(pids: &[u32], effective_gain: f32) -> Result<Self, String> {
        if pids.is_empty() {
            return Err("cannot tap an app with no active PIDs".to_string());
        }

        let tap_id = NEXT_TAP_ID.fetch_add(1, Ordering::Relaxed);
        let agg_name = format!("AulityTap-{}-{tap_id}", std::process::id());
        let pids_vec = pids.to_vec();
        let running = Arc::new(AtomicBool::new(true));
        let gain = Arc::new(AtomicU32::new(effective_gain.max(0.0).to_bits()));
        let peak = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let (startup, answer) = mpsc::channel();

        let thread_pids = pids_vec.clone();
        let thread_running = Arc::clone(&running);
        let thread_gain = Arc::clone(&gain);
        let thread_peak = Arc::clone(&peak);
        let thread = thread::spawn(move || {
            tap_thread(
                &thread_pids,
                &agg_name,
                thread_running,
                thread_gain,
                thread_peak,
                startup,
            )
        });

        match answer.recv() {
            Ok(Ok(())) => Ok(Self {
                pids: pids_vec,
                gain,
                peak,
                running,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                running.store(false, Ordering::Relaxed);
                let _ = thread.join();
                Err(error)
            }
            Err(_) => Err("tap thread failed to start".to_string()),
        }
    }

    pub fn pids(&self) -> &[u32] {
        &self.pids
    }

    pub fn set_effective_gain(&self, effective_gain: f32) {
        self.gain
            .store(effective_gain.max(0.0).to_bits(), Ordering::Relaxed);
    }

    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

impl Drop for TapSession {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// CoreAudio publishes aggregate devices asynchronously, so scan briefly until cpal sees it.
fn find_tap_device(host: &cpal::Host, aggregate_name: &str) -> Result<cpal::Device, String> {
    for _ in 0..50 {
        for device in host.devices().map_err(|error| error.to_string())? {
            let name = device.name().unwrap_or_default();
            if name == aggregate_name && device.default_input_config().is_ok() {
                return Ok(device);
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err("tap aggregate device did not appear in cpal".to_string())
}

fn tap_thread(
    pids: &[u32],
    aggregate_name: &str,
    running: Arc<AtomicBool>,
    gain: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    startup: mpsc::Sender<Result<(), String>>,
) {
    let result = (|| -> Result<(TapGuard, cpal::Stream, cpal::Stream), String> {
        let guard = TapGuard::create(pids, aggregate_name)?;
        let host = cpal::default_host();
        let tap_device = find_tap_device(&host, aggregate_name)?;
        let output_device = host
            .default_output_device()
            .ok_or_else(|| "no default output device".to_string())?;

        let input_config = tap_device
            .default_input_config()
            .map_err(|error| error.to_string())?;
        let output_config = output_device
            .default_output_config()
            .map_err(|error| error.to_string())?;

        if input_config.sample_format() != cpal::SampleFormat::F32
            || output_config.sample_format() != cpal::SampleFormat::F32
        {
            return Err("tap streams require f32 sample format".to_string());
        }
        if input_config.sample_rate() != output_config.sample_rate() {
            return Err("tap and default output sample rates differ".to_string());
        }
        if input_config.channels() != output_config.channels() {
            return Err("tap and default output channel counts differ".to_string());
        }

        let ring_capacity =
            output_config.sample_rate().0 as usize * output_config.channels() as usize * 2;
        let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(ring_capacity);

        let input_stream = tap_device
            .build_input_stream(
                &input_config.config(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    for &sample in data {
                        let _ = producer.push(sample);
                    }
                },
                |error| eprintln!("tap input error: {error}"),
                None,
            )
            .map_err(|error| error.to_string())?;

        let output_stream = {
            let gain = Arc::clone(&gain);
            let peak = Arc::clone(&peak);
            output_device
                .build_output_stream(
                    &output_config.config(),
                    move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                        let current_gain = f32::from_bits(gain.load(Ordering::Relaxed));
                        let mut block_peak = 0.0_f32;
                        for sample in data.iter_mut() {
                            let input = consumer.pop().unwrap_or(0.0);
                            // Limit boosted app output (>100%) so summing/gain cannot hard-clip.
                            let rendered = soft_limit(input * current_gain);
                            block_peak = block_peak.max(rendered.abs());
                            *sample = rendered;
                        }
                        peak.store(block_peak.to_bits(), Ordering::Relaxed);
                    },
                    |error| eprintln!("tap output error: {error}"),
                    None,
                )
                .map_err(|error| error.to_string())?
        };

        input_stream.play().map_err(|error| error.to_string())?;
        output_stream.play().map_err(|error| error.to_string())?;
        Ok((guard, input_stream, output_stream))
    })();

    match result {
        Ok(resources) => {
            let _ = startup.send(Ok(()));
            while running.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
            drop(resources);
        }
        Err(error) => {
            running.store(false, Ordering::Relaxed);
            let _ = startup.send(Err(error));
        }
    }
}
