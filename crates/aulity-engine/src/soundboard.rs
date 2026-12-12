//! Multi-voice dual-bus soundboard playback on persistent output streams.
//!
//! Voice and gain commands travel through lock-free rings and are applied at the top of each
//! audio callback, so callbacks never lock a mutex or talk to the control thread. Clips are
//! held in the library map, which keeps their sample buffers owned by the control side even
//! after a voice is dropped inside a callback.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use cpal::traits::{DeviceTrait, StreamTrait};
use rtrb::{Consumer, Producer};

use crate::{
    decode::CanonicalAudio,
    format::{CHANNELS, FRAME_SAMPLES_10MS, SAMPLE_RATE},
    player::{Clip, Mixer, OutputStage, RetriggerMode, choose_output_config, find_output_device},
};

/// Which output bus(es) a soundboard clip routes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteTarget {
    Monitor,
    Virtual,
    Both,
}

enum SoundCommand {
    Play(u64, Arc<Clip>, f32, bool, RetriggerMode),
    Stop(u64),
    StopAll,
    SetBusGain(f32),
    AttachAux(Option<Consumer<f32>>),
}

struct BusThread {
    commands: Producer<SoundCommand>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl BusThread {
    fn spawn(device_name: Option<String>, initial_gain: f32) -> Result<Self, String> {
        let (producer, consumer) = rtrb::RingBuffer::new(64);
        let running = Arc::new(AtomicBool::new(true));
        let (startup, answer) = mpsc::channel();

        let thread_running = Arc::clone(&running);
        let thread = thread::spawn(move || {
            audio_thread(
                device_name.as_deref(),
                initial_gain,
                consumer,
                thread_running,
                startup,
            )
        });

        match answer.recv() {
            Ok(Ok(())) => Ok(Self {
                commands: producer,
                running,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                running.store(false, Ordering::Relaxed);
                let _ = thread.join();
                Err(error)
            }
            Err(_) => Err("audio thread failed to start".to_string()),
        }
    }

    fn send(&mut self, command: SoundCommand) -> Result<(), String> {
        self.commands
            .push(command)
            .map_err(|_| "soundboard command queue is full".to_string())
    }
}

impl Drop for BusThread {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Handle to the soundboard's monitor and virtual output buses.
pub struct Soundboard {
    monitor: Mutex<Option<BusThread>>,
    virtual_bus: Mutex<Option<BusThread>>,
    clips: Mutex<HashMap<u64, Arc<Clip>>>,
    monitor_gain: Mutex<f32>,
    virtual_gain: Mutex<f32>,
}

impl Soundboard {
    /// Opens the default output device for monitoring and starts the soundboard.
    pub fn spawn() -> Result<Self, String> {
        let monitor = BusThread::spawn(None, 1.0)?;
        Ok(Self {
            monitor: Mutex::new(Some(monitor)),
            virtual_bus: Mutex::new(None),
            clips: Mutex::new(HashMap::new()),
            monitor_gain: Mutex::new(1.0),
            virtual_gain: Mutex::new(1.0),
        })
    }

    fn lock<'a, T>(mutex: &'a Mutex<T>) -> Result<MutexGuard<'a, T>, String> {
        mutex.lock().map_err(|error| error.to_string())
    }

    /// Reconfigures the monitor (`None` = system default) and optional virtual output devices.
    pub fn set_bus_devices(
        &self,
        monitor_device: Option<String>,
        virtual_device: Option<String>,
    ) -> Result<(), String> {
        let monitor_gain = *Self::lock(&self.monitor_gain)?;
        let virtual_gain = *Self::lock(&self.virtual_gain)?;

        let new_monitor = BusThread::spawn(monitor_device, monitor_gain)?;
        let new_virtual = match virtual_device {
            Some(name) => Some(BusThread::spawn(Some(name), virtual_gain)?),
            None => None,
        };

        // Swap only after both new streams open cleanly so a bad device name preserves playback.
        *Self::lock(&self.monitor)? = Some(new_monitor);
        *Self::lock(&self.virtual_bus)? = new_virtual;
        Ok(())
    }

    /// Updates per-bus output gains (`0.0` or higher).
    pub fn set_bus_gains(&self, monitor_gain: f32, virtual_gain: f32) -> Result<(), String> {
        let monitor_gain = monitor_gain.max(0.0);
        let virtual_gain = virtual_gain.max(0.0);
        *Self::lock(&self.monitor_gain)? = monitor_gain;
        *Self::lock(&self.virtual_gain)? = virtual_gain;

        if let Some(bus) = Self::lock(&self.monitor)?.as_mut() {
            bus.send(SoundCommand::SetBusGain(monitor_gain))?;
        }
        if let Some(bus) = Self::lock(&self.virtual_bus)?.as_mut() {
            bus.send(SoundCommand::SetBusGain(virtual_gain))?;
        }
        Ok(())
    }

    /// Stores a clip so it can be triggered by ID later.
    pub fn register_clip(&self, id: u64, clip: Arc<Clip>) -> Result<(), String> {
        Self::lock(&self.clips)?.insert(id, clip);
        Ok(())
    }

    pub fn play(&self, id: u64, gain: f32, looping: bool) -> Result<(), String> {
        self.play_routed(id, gain, looping, RouteTarget::Both)
    }

    pub fn play_routed(
        &self,
        id: u64,
        gain: f32,
        looping: bool,
        route: RouteTarget,
    ) -> Result<(), String> {
        self.play_configured(id, gain, looping, route, RetriggerMode::Restart)
    }

    pub fn play_configured(
        &self,
        id: u64,
        gain: f32,
        looping: bool,
        route: RouteTarget,
        retrigger: RetriggerMode,
    ) -> Result<(), String> {
        let clip = Self::lock(&self.clips)?
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("clip {id} is not registered"))?;
        self.send_play(id, clip, gain, looping, route, retrigger)
    }

    /// Plays a short 440 Hz confirmation tone on the chosen bus for routing setup checks.
    pub fn play_test_tone(&self, route: RouteTarget) -> Result<(), String> {
        self.send_play(
            0,
            Arc::new(test_tone_clip()),
            1.0,
            false,
            route,
            RetriggerMode::Restart,
        )
    }

    fn attach_bus_aux(bus: &Mutex<Option<BusThread>>, role: &str) -> Result<Producer<f32>, String> {
        let mut guard = Self::lock(bus)?;
        let thread = guard
            .as_mut()
            .ok_or_else(|| format!("no {role} output device configured"))?;
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(SAMPLE_RATE as usize * 2);
        thread.send(SoundCommand::AttachAux(Some(consumer)))?;
        Ok(producer)
    }

    fn clear_bus_aux(bus: &Mutex<Option<BusThread>>) -> Result<(), String> {
        if let Some(thread) = Self::lock(bus)?.as_mut() {
            thread.send(SoundCommand::AttachAux(None))?;
        }
        Ok(())
    }

    /// Attaches a live 48 kHz stereo mic stream to the virtual bus and returns its producer.
    pub fn attach_virtual_mic(&self) -> Result<Producer<f32>, String> {
        Self::attach_bus_aux(&self.virtual_bus, "virtual")
    }

    /// Clears any live mic stream attached to the virtual bus.
    pub fn clear_virtual_mic(&self) -> Result<(), String> {
        Self::clear_bus_aux(&self.virtual_bus)
    }

    /// Attaches a live 48 kHz stereo mic stream to the monitor bus and returns its producer.
    pub fn attach_monitor_mic(&self) -> Result<Producer<f32>, String> {
        Self::attach_bus_aux(&self.monitor, "monitor")
    }

    /// Clears any live mic stream attached to the monitor bus.
    pub fn clear_monitor_mic(&self) -> Result<(), String> {
        Self::clear_bus_aux(&self.monitor)
    }

    fn send_play(
        &self,
        id: u64,
        clip: Arc<Clip>,
        gain: f32,
        looping: bool,
        route: RouteTarget,
        retrigger: RetriggerMode,
    ) -> Result<(), String> {
        let send_monitor = matches!(route, RouteTarget::Monitor | RouteTarget::Both);
        let send_virtual = matches!(route, RouteTarget::Virtual | RouteTarget::Both);

        let mut monitor_guard = Self::lock(&self.monitor)?;
        let mut virtual_guard = Self::lock(&self.virtual_bus)?;
        if route == RouteTarget::Monitor && monitor_guard.is_none() {
            return Err("no monitor output device configured".to_string());
        }
        if route == RouteTarget::Virtual && virtual_guard.is_none() {
            return Err("no virtual output device configured".to_string());
        }
        if route == RouteTarget::Both && monitor_guard.is_none() && virtual_guard.is_none() {
            return Err("no output device configured".to_string());
        }

        if send_monitor && let Some(bus) = monitor_guard.as_mut() {
            bus.send(SoundCommand::Play(
                id,
                Arc::clone(&clip),
                gain,
                looping,
                retrigger,
            ))?;
        }
        if send_virtual && let Some(bus) = virtual_guard.as_mut() {
            bus.send(SoundCommand::Play(id, clip, gain, looping, retrigger))?;
        }
        Ok(())
    }

    /// Removes a clip from the library after stopping its voice.
    pub fn unregister_clip(&self, id: u64) -> Result<(), String> {
        self.stop(id)?;
        Self::lock(&self.clips)?.remove(&id);
        Ok(())
    }

    pub fn stop(&self, id: u64) -> Result<(), String> {
        if let Some(bus) = Self::lock(&self.monitor)?.as_mut() {
            bus.send(SoundCommand::Stop(id))?;
        }
        if let Some(bus) = Self::lock(&self.virtual_bus)?.as_mut() {
            bus.send(SoundCommand::Stop(id))?;
        }
        Ok(())
    }

    pub fn stop_all(&self) -> Result<(), String> {
        if let Some(bus) = Self::lock(&self.monitor)?.as_mut() {
            bus.send(SoundCommand::StopAll)?;
        }
        if let Some(bus) = Self::lock(&self.virtual_bus)?.as_mut() {
            bus.send(SoundCommand::StopAll)?;
        }
        Ok(())
    }
}

fn audio_thread(
    device_name: Option<&str>,
    initial_gain: f32,
    mut commands: Consumer<SoundCommand>,
    running: Arc<AtomicBool>,
    startup: mpsc::Sender<Result<(), String>>,
) {
    let result = (|| -> Result<cpal::Stream, String> {
        let device = find_output_device(device_name).map_err(|error| error.to_string())?;
        let supported = choose_output_config(&device).map_err(|error| error.to_string())?;
        let mut mixer = Mixer::new();
        mixer.set_bus_gain(initial_gain);
        let mut stage = OutputStage::new(mixer, supported.sample_rate().0)
            .map_err(|error| error.to_string())?;

        let stream = device
            .build_output_stream(
                &supported.config(),
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    while let Ok(command) = commands.pop() {
                        match command {
                            SoundCommand::Play(id, clip, gain, looping, retrigger) => {
                                stage
                                    .mixer_mut()
                                    .add_voice_with(id, clip, gain, looping, retrigger);
                            }
                            SoundCommand::Stop(id) => stage.mixer_mut().stop(id),
                            SoundCommand::StopAll => stage.mixer_mut().stop_all(),
                            SoundCommand::SetBusGain(gain) => stage.mixer_mut().set_bus_gain(gain),
                            SoundCommand::AttachAux(Some(aux)) => {
                                stage.mixer_mut().set_aux_consumer(aux);
                            }
                            SoundCommand::AttachAux(None) => {
                                stage.mixer_mut().clear_aux_consumer();
                            }
                        }
                    }
                    stage.render(data);
                },
                |error| eprintln!("soundboard stream error: {error}"),
                None,
            )
            .map_err(|error| error.to_string())?;
        stream.play().map_err(|error| error.to_string())?;
        Ok(stream)
    })();

    match result {
        Ok(stream) => {
            let _ = startup.send(Ok(()));
            while running.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
            }
            drop(stream);
        }
        Err(error) => {
            let _ = startup.send(Err(error));
        }
    }
}

/// Generates a 0.5 s 440 Hz stereo sine tone with 10 ms fade edges to avoid clicks.
fn test_tone_clip() -> Clip {
    let frames = SAMPLE_RATE as usize / 2;
    let fade = FRAME_SAMPLES_10MS;
    let mut samples = Vec::with_capacity(frames * CHANNELS);

    for index in 0..frames {
        let envelope = if index < fade {
            index as f32 / fade as f32
        } else if index >= frames - fade {
            (frames - 1 - index) as f32 / fade as f32
        } else {
            1.0
        };
        let value = 0.25
            * envelope
            * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / SAMPLE_RATE as f32).sin();
        samples.push(value);
        samples.push(value);
    }

    Clip::new(CanonicalAudio { samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tone_clip_has_expected_duration_and_silent_edges() {
        let clip = test_tone_clip();
        assert_eq!(clip.frames(), SAMPLE_RATE as usize / 2);

        let mut mixer = Mixer::new();
        mixer.add_clip(Arc::new(clip), 1.0, false);
        let mut output = vec![0.0; (SAMPLE_RATE as usize / 2) * CHANNELS];
        mixer.render(&mut output);

        assert_eq!(output[0], 0.0);
        assert_eq!(output[output.len() - 1], 0.0);
        let peak = output.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()));
        assert!((peak - 0.25).abs() < 0.01);
    }
}
