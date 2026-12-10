mod db;

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

use aulity_engine::{
    decode::{decode_file, to_canonical},
    format::SAMPLE_RATE,
    player::Clip,
    soundboard::Soundboard,
};
use db::{Database, StoredClip};
use serde::Serialize;
use tauri::{Manager, State};

/// UI-facing state. The database connection is `!Sync`, so it lives behind a mutex.
struct AppState {
    db: Mutex<Database>,
    soundboard: Option<Soundboard>,
}

impl AppState {
    fn new(db: Database) -> Self {
        Self {
            db: Mutex::new(db),
            // A missing output device must not kill the UI; commands report it instead.
            soundboard: Soundboard::spawn().ok(),
        }
    }

    fn db(&self) -> Result<MutexGuard<'_, Database>, String> {
        self.db.lock().map_err(|error| error.to_string())
    }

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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoreResult {
    clips: Vec<ClipInfo>,
    skipped: Vec<String>,
}

/// Decodes a file, registers it with the soundboard and describes it to the UI.
fn prepare_clip(stored: &StoredClip, soundboard: &Soundboard) -> Result<ClipInfo, String> {
    let decoded = decode_file(Path::new(&stored.path)).map_err(|error| error.to_string())?;
    let source_rate = decoded.sample_rate;
    let source_channels = decoded.channels;
    let canonical = to_canonical(&decoded).map_err(|error| error.to_string())?;
    let clip = Arc::new(Clip::new(canonical));
    let frames = clip.frames();
    soundboard.register_clip(stored.id, clip)?;

    Ok(ClipInfo {
        id: stored.id,
        name: stored.name.clone(),
        source_rate,
        source_channels,
        frames,
        seconds: frames as f64 / SAMPLE_RATE as f64,
    })
}

#[tauri::command]
fn import_clip(path: String, state: State<'_, AppState>) -> Result<ClipInfo, String> {
    let name = Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    let stored = StoredClip {
        id: state.db()?.add_clip(&name, &path)?,
        name,
        path,
        gain: 1.0,
        looping: false,
    };
    prepare_clip(&stored, state.audio()?)
}

#[tauri::command]
fn restore_clips(state: State<'_, AppState>) -> Result<RestoreResult, String> {
    let stored = state.db()?.list_clips()?;
    let mut clips = Vec::new();
    let mut skipped = Vec::new();
    for clip in stored {
        match prepare_clip(&clip, state.audio()?) {
            Ok(info) => clips.push(info),
            // A moved or deleted file should not hide the rest of the library.
            Err(_) => skipped.push(clip.name),
        }
    }
    Ok(RestoreResult { clips, skipped })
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

#[tauri::command]
fn remove_clip(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    state.audio()?.unregister_clip(id)?;
    state.db()?.remove_clip(id)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let path = app.path().app_data_dir()?.join("aulity.db");
            app.manage(AppState::new(Database::open(&path)?));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            import_clip,
            restore_clips,
            play_clip,
            stop_clip,
            stop_all,
            remove_clip
        ])
        .run(tauri::generate_context!())
        .expect("error while running Aulity");
}
