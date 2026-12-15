//! macOS CoreAudio process discovery and live process-tap audio sessions.

use std::{
    ffi::{CStr, CString},
    os::raw::{c_char, c_void},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use aulity_engine::{
    eq::{EqChain, EqProfile},
    mixer::soft_limit,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer};

use super::{AudioApp, AudioDeviceDescriptor, RawProcessInfo, group_processes};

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

#[repr(C)]
struct AulityDeviceEntry {
    uid: [c_char; 256],
    name: [c_char; 256],
    transport: [c_char; 64],
    is_input: u32,
    is_output: u32,
    is_default_input: u32,
    is_default_output: u32,
    sample_rate: f64,
}

type AulityDeviceChangeCallback = extern "C" fn(*mut c_void);

unsafe extern "C" {
    fn AulityCopyProcesses(out_entries: *mut *mut AulityProcessEntry, out_count: *mut u32) -> i32;
    fn AulityFreeProcesses(entries: *mut AulityProcessEntry);
    fn AulityCopyDevices(out_devices: *mut *mut AulityDeviceEntry, out_count: *mut u32) -> i32;
    fn AulityFreeDevices(devices: *mut AulityDeviceEntry);
    fn AulityStartDeviceListener(callback: AulityDeviceChangeCallback, ctx: *mut c_void) -> i32;
    fn AulityStopDeviceListener();
    fn AulityTapCreateForPIDs(
        pids: *const i32,
        count: u32,
        bundle_id: *const c_char,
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

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDescriptor>, String> {
    let mut devices_ptr: *mut AulityDeviceEntry = std::ptr::null_mut();
    let mut count: u32 = 0;

    let status = unsafe { AulityCopyDevices(&mut devices_ptr, &mut count) };
    if status != 0 {
        return Err(format!(
            "failed to enumerate CoreAudio devices (OSStatus {status})"
        ));
    }

    let devices = if devices_ptr.is_null() || count == 0 {
        Vec::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(devices_ptr, count as usize) };
        let collected = slice
            .iter()
            .map(|entry| {
                let name = cstr_to_string(&entry.name);
                let raw_uid = cstr_to_string(&entry.uid);
                let uid = if raw_uid.is_empty() {
                    name.clone()
                } else {
                    raw_uid
                };
                AudioDeviceDescriptor {
                    uid,
                    name,
                    transport: cstr_to_string(&entry.transport),
                    is_input: entry.is_input != 0,
                    is_output: entry.is_output != 0,
                    is_default_input: entry.is_default_input != 0,
                    is_default_output: entry.is_default_output != 0,
                    sample_rate: entry.sample_rate.round().max(0.0) as u32,
                }
            })
            .collect();
        unsafe { AulityFreeDevices(devices_ptr) };
        collected
    };

    Ok(devices)
}

extern "C" fn on_coreaudio_device_change(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let tx = unsafe { &*(ctx as *const mpsc::SyncSender<()>) };
    let _ = tx.try_send(());
}

/// Watches CoreAudio device & default-device changes and debounces callbacks on a worker thread.
pub struct DeviceWatcher {
    running: Arc<AtomicBool>,
    tx_ptr: *mut mpsc::SyncSender<()>,
    thread: Option<JoinHandle<()>>,
}

unsafe impl Send for DeviceWatcher {}
unsafe impl Sync for DeviceWatcher {}

impl DeviceWatcher {
    pub fn start(on_change: impl Fn() + Send + 'static) -> Result<Self, String> {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let tx_box = Box::new(tx);
        let tx_ptr = Box::into_raw(tx_box);

        let status =
            unsafe { AulityStartDeviceListener(on_coreaudio_device_change, tx_ptr.cast()) };
        if status != 0 {
            unsafe {
                drop(Box::from_raw(tx_ptr));
            }
            return Err(format!(
                "failed to register CoreAudio device listener (OSStatus {status})"
            ));
        }

        let running = Arc::new(AtomicBool::new(true));
        let thread_running = Arc::clone(&running);
        let thread = thread::spawn(move || {
            while let Ok(()) = rx.recv() {
                if !thread_running.load(Ordering::Relaxed) {
                    break;
                }
                // Coalesce rapid CoreAudio notifications (e.g. multi-stream Bluetooth attach).
                thread::sleep(Duration::from_millis(250));
                while rx.try_recv().is_ok() {}
                if !thread_running.load(Ordering::Relaxed) {
                    break;
                }
                on_change();
            }
        });

        Ok(Self {
            running,
            tx_ptr,
            thread: Some(thread),
        })
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        unsafe {
            AulityStopDeviceListener();
            let _ = (&*self.tx_ptr).try_send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        unsafe {
            drop(Box::from_raw(self.tx_ptr));
        }
    }
}

struct TapGuard {
    tap: u32,
    aggregate: u32,
}

impl TapGuard {
    fn create(pids: &[u32], bundle_id: &str, aggregate_name: &str) -> Result<Self, String> {
        let pids_i32: Vec<i32> = pids.iter().map(|pid| *pid as i32).collect();
        let c_bundle = CString::new(bundle_id).unwrap_or_default();
        let c_name = CString::new(aggregate_name).map_err(|error| error.to_string())?;
        let mut tap = 0;
        let mut aggregate = 0;
        let status = unsafe {
            AulityTapCreateForPIDs(
                pids_i32.as_ptr(),
                pids_i32.len() as u32,
                c_bundle.as_ptr(),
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
    sample_rate: u32,
    gain: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    eq_tx: Mutex<Producer<EqChain>>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TapSession {
    pub fn start(
        pids: &[u32],
        bundle_id: &str,
        effective_gain: f32,
        initial_eq: &EqProfile,
    ) -> Result<Self, String> {
        if pids.is_empty() {
            return Err("cannot tap an app with no active PIDs".to_string());
        }

        let tap_id = NEXT_TAP_ID.fetch_add(1, Ordering::Relaxed);
        let agg_name = format!("AulityTap-{}-{tap_id}", std::process::id());
        let pids_vec = pids.to_vec();
        let bundle = bundle_id.to_string();
        let running = Arc::new(AtomicBool::new(true));
        let gain = Arc::new(AtomicU32::new(effective_gain.max(0.0).to_bits()));
        let peak = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let (eq_tx, eq_rx) = rtrb::RingBuffer::<EqChain>::new(8);
        let (startup, answer) = mpsc::channel();

        let thread_pids = pids_vec.clone();
        let thread_running = Arc::clone(&running);
        let thread_gain = Arc::clone(&gain);
        let thread_peak = Arc::clone(&peak);
        let eq_profile = initial_eq.clone();
        let thread = thread::spawn(move || {
            tap_thread(
                &thread_pids,
                &bundle,
                &agg_name,
                eq_profile,
                eq_rx,
                thread_running,
                thread_gain,
                thread_peak,
                startup,
            )
        });

        match answer.recv() {
            Ok(Ok(sample_rate)) => Ok(Self {
                pids: pids_vec,
                sample_rate,
                gain,
                peak,
                eq_tx: Mutex::new(eq_tx),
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

    pub fn set_eq(&self, profile: &EqProfile) {
        if let Ok(mut tx) = self.eq_tx.lock() {
            let _ = tx.push(EqChain::new(profile, self.sample_rate));
        }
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

#[allow(clippy::too_many_arguments)]
fn tap_thread(
    pids: &[u32],
    bundle_id: &str,
    aggregate_name: &str,
    initial_eq: EqProfile,
    mut eq_rx: Consumer<EqChain>,
    running: Arc<AtomicBool>,
    gain: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    startup: mpsc::Sender<Result<u32, String>>,
) {
    let result = (|| -> Result<(u32, TapGuard, cpal::Stream, cpal::Stream), String> {
        let guard = TapGuard::create(pids, bundle_id, aggregate_name)?;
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

        let sample_rate = output_config.sample_rate().0;
        let channels = output_config.channels() as usize;
        let ring_capacity = sample_rate as usize * channels * 2;
        let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(ring_capacity);
        let mut eq_chain = EqChain::new(&initial_eq, sample_rate);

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
                        while let Ok(next_eq) = eq_rx.pop() {
                            eq_chain = next_eq;
                        }
                        let current_gain = f32::from_bits(gain.load(Ordering::Relaxed));
                        let mut block_peak = 0.0_f32;
                        if channels == 2 {
                            for frame in data.as_chunks_mut::<2>().0 {
                                let in_l = consumer.pop().unwrap_or(0.0) * current_gain;
                                let in_r = consumer.pop().unwrap_or(0.0) * current_gain;
                                let (out_l, out_r) = eq_chain.process_frame(in_l, in_r);
                                block_peak = block_peak.max(out_l.abs()).max(out_r.abs());
                                frame[0] = out_l;
                                frame[1] = out_r;
                            }
                        } else {
                            for sample in data.iter_mut() {
                                let input = consumer.pop().unwrap_or(0.0) * current_gain;
                                let rendered = soft_limit(input);
                                block_peak = block_peak.max(rendered.abs());
                                *sample = rendered;
                            }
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
        Ok((sample_rate, guard, input_stream, output_stream))
    })();

    match result {
        Ok((sample_rate, guard, input_stream, output_stream)) => {
            let _ = startup.send(Ok(sample_rate));
            while running.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
            drop((guard, input_stream, output_stream));
        }
        Err(error) => {
            running.store(false, Ordering::Relaxed);
            let _ = startup.send(Err(error));
        }
    }
}
