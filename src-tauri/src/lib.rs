use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use aulity_engine::{
    decode::{decode_file, to_canonical},
    format::SAMPLE_RATE,
    player::Clip,
    soundboard::Soundboard,
};
use serde::Serialize;
use tauri::State;

/// UI-facing state. Audio objects live on the soundboard's own thread; this only hands out IDs.
struct AppState {
    next_id: AtomicU64,
    soundboard: Option<Soundboard>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            // A missing output device must not kill the UI; commands report it instead.
            soundboard: Soundboard::spawn().ok(),
        }
    }
}

impl AppState {
    fn audio(&self) -> Result<&Soundboard, String> {
        self.soundboard
            .as_ref()
            .ok_or_else(|| "no output device available".to_string())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipInfo {
    id: u64,
    name: String,
    source_rate: u32,
    source_channels: usize,
    frames: usize,
    seconds: f64,
}

#[tauri::command]
fn import_clip(path: String, state: State<'_, AppState>) -> Result<ClipInfo, String> {
    let decoded = decode_file(Path::new(&path)).map_err(|error| error.to_string())?;
    let source_rate = decoded.sample_rate;
    let source_channels = decoded.channels;
    let name = Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());

    let canonical = to_canonical(&decoded).map_err(|error| error.to_string())?;
    let clip = Arc::new(Clip::new(canonical));
    let frames = clip.frames();

    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    state.audio()?.register_clip(id, clip)?;

    Ok(ClipInfo {
        id,
        name,
        source_rate,
        source_channels,
        frames,
        seconds: frames as f64 / SAMPLE_RATE as f64,
    })
}

#[tauri::command]
fn play_clip(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    state.audio()?.play(id, 1.0, false)
}

#[tauri::command]
fn stop_clip(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    state.audio()?.stop(id)
}

#[tauri::command]
fn stop_all(state: State<'_, AppState>) -> Result<(), String> {
    state.audio()?.stop_all()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            import_clip,
            play_clip,
            stop_clip,
            stop_all
        ])
        .run(tauri::generate_context!())
        .expect("error while running Aulity");
}
