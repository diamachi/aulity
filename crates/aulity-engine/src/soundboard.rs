//! Multi-voice soundboard playback on one persistent output stream.
//!
//! Voice commands travel through a lock-free ring and are applied at the top of each audio
//! callback, so the callback never locks a mutex or talks to the control thread. Clips are also
//! held in the library map, which keeps their sample buffers owned by the control side even
//! after a voice is dropped inside the callback.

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

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer};

use crate::player::{Clip, Mixer, OutputStage, choose_output_config};

enum SoundCommand {
    Play(u64, Arc<Clip>, f32, bool),
    Stop(u64),
    StopAll,
}

/// Handle to the soundboard's audio thread. Cloning is not supported; share it by reference.
pub struct Soundboard {
    // The ring producer is only touched by control threads, never by the audio callback.
    commands: Mutex<Producer<SoundCommand>>,
    clips: Mutex<HashMap<u64, Arc<Clip>>>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Soundboard {
    /// Opens the default output device and starts the audio thread.
    pub fn spawn() -> Result<Self, String> {
        let (producer, consumer) = rtrb::RingBuffer::new(64);
        let running = Arc::new(AtomicBool::new(true));
        let (startup, answer) = mpsc::channel();

        let thread_running = Arc::clone(&running);
        let thread = thread::spawn(move || audio_thread(consumer, thread_running, startup));

        match answer.recv() {
            Ok(Ok(())) => Ok(Self {
                commands: Mutex::new(producer),
                clips: Mutex::new(HashMap::new()),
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

    fn lock<'a, T>(mutex: &'a Mutex<T>) -> Result<MutexGuard<'a, T>, String> {
        mutex.lock().map_err(|error| error.to_string())
    }

    /// Stores a clip so it can be triggered by ID later.
    pub fn register_clip(&self, id: u64, clip: Arc<Clip>) -> Result<(), String> {
        Self::lock(&self.clips)?.insert(id, clip);
        Ok(())
    }

    pub fn play(&self, id: u64, gain: f32, looping: bool) -> Result<(), String> {
        let clip = Self::lock(&self.clips)?
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("clip {id} is not registered"))?;
        Self::lock(&self.commands)?
            .push(SoundCommand::Play(id, clip, gain, looping))
            .map_err(|_| "soundboard command queue is full".to_string())
    }

    /// Removes a clip from the library after stopping its voice.
    pub fn unregister_clip(&self, id: u64) -> Result<(), String> {
        self.stop(id)?;
        Self::lock(&self.clips)?.remove(&id);
        Ok(())
    }

    pub fn stop(&self, id: u64) -> Result<(), String> {
        Self::lock(&self.commands)?
            .push(SoundCommand::Stop(id))
            .map_err(|_| "soundboard command queue is full".to_string())
    }

    pub fn stop_all(&self) -> Result<(), String> {
        Self::lock(&self.commands)?
            .push(SoundCommand::StopAll)
            .map_err(|_| "soundboard command queue is full".to_string())
    }
}

impl Drop for Soundboard {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn audio_thread(
    mut commands: Consumer<SoundCommand>,
    running: Arc<AtomicBool>,
    startup: mpsc::Sender<Result<(), String>>,
) {
    let host = cpal::default_host();
    let result = (|| -> Result<cpal::Stream, String> {
        let device = host
            .default_output_device()
            .ok_or_else(|| "no default output device".to_string())?;
        let supported = choose_output_config(&device).map_err(|error| error.to_string())?;
        let stage = OutputStage::new(Mixer::new(), supported.sample_rate().0)
            .map_err(|error| error.to_string())?;
        let mut stage = stage;

        let stream = device
            .build_output_stream(
                &supported.config(),
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    while let Ok(command) = commands.pop() {
                        match command {
                            SoundCommand::Play(id, clip, gain, looping) => {
                                stage.mixer_mut().add_voice(id, clip, gain, looping);
                            }
                            SoundCommand::Stop(id) => stage.mixer_mut().stop(id),
                            SoundCommand::StopAll => stage.mixer_mut().stop_all(),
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
