mod backup;
mod db;
mod platform;

use std::{
    collections::HashMap,
    path::Path,
    str::FromStr,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use aulity_engine::{
    decode::{decode_file, to_canonical},
    eq::{self, EqBand, EqFilterType, EqProfile},
    format::SAMPLE_RATE,
    mic::{self, GateSettings, MicSettings, MicStudio, NoiseSuppressionSettings},
    player::{AudioHandle, Clip, RetriggerMode},
    soundboard::{RouteTarget, Soundboard},
};
use db::{AppPref, Database, DeviceProfile, StoredClip};
use platform::{AppMixer, AppMixerSnapshot, AudioDeviceDescriptor, DeviceWatcher};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, State, WindowEvent,
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

const SETTING_SOUNDBOARD_ENABLED: &str = "soundboard_enabled";
const SETTING_PANIC_HOTKEY: &str = "panic_hotkey";
const SETTING_SOUNDBOARD_ROUTING: &str = "soundboard_routing";
const SETTING_MIC_MUTE_HOTKEY: &str = "mic_mute_hotkey";
const SETTING_MIC_PTT_HOTKEY: &str = "mic_ptt_hotkey";
const SETTING_MIC_PTT_MODE: &str = "mic_ptt_mode";
const SETTING_MIC_SETTINGS: &str = "mic_settings";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedMicConfig {
    input: String,
    output: Option<String>,
    gain_db: f32,
    hpf_hz: Option<u32>,
    noise_suppression_strength: Option<f32>,
    gate_threshold_db: Option<f32>,
    gate_release_ms: Option<u32>,
    channel: Option<String>,
    self_monitor: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedRoutingConfig {
    monitor_device: Option<String>,
    virtual_device: Option<String>,
    monitor_gain: f32,
    virtual_gain: f32,
}

#[derive(Clone, Copy)]
enum HotkeyAction {
    PlayClip(u64),
    StopAll,
    ToggleMicMute,
    PushToTalk,
}

/// UI-facing state. The database connection is `!Sync`, so it lives behind a mutex.
struct AppState {
    db: Mutex<Database>,
    soundboard: Mutex<Option<Soundboard>>,
    soundboard_enabled: AtomicBool,
    mic: Mutex<Option<MicStudio>>,
    mic_muted: AtomicBool,
    mic_ptt_mode: AtomicBool,
    mic_mute_menu: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    test_player: AudioHandle,
    mixer: Mutex<AppMixer>,
    safe_mode_menu: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    hotkeys: Mutex<HashMap<u32, HotkeyAction>>,
    last_default_output: Mutex<Option<String>>,
    _device_watcher: Mutex<Option<DeviceWatcher>>,
}

impl AppState {
    fn new(db: Database) -> Self {
        let saved_prefs = db.list_app_prefs().unwrap_or_default();
        let default_output = default_output_key();
        let initial_eq = default_output
            .as_deref()
            .and_then(|key| load_device_eq_from_db(&db, key))
            .unwrap_or_default();
        let enabled = db
            .get_setting(SETTING_SOUNDBOARD_ENABLED)
            .ok()
            .flatten()
            .as_deref()
            != Some("false");
        let ptt_mode = db
            .get_setting(SETTING_MIC_PTT_MODE)
            .ok()
            .flatten()
            .as_deref()
            == Some("true");
        // Skip spawning soundboard threads and memory when the master switch is off.
        let soundboard = if enabled {
            let sb = Soundboard::spawn().ok();
            if let Some(ref board) = sb
                && let Ok(Some(raw)) = db.get_setting(SETTING_SOUNDBOARD_ROUTING)
                && let Ok(cfg) = serde_json::from_str::<SavedRoutingConfig>(&raw)
            {
                let _ = board.set_bus_devices(cfg.monitor_device, cfg.virtual_device);
                let _ = board.set_bus_gains(cfg.monitor_gain, cfg.virtual_gain);
            }
            sb
        } else {
            None
        };
        if let Ok(descriptors) = platform::list_audio_devices() {
            for dev in descriptors {
                let _ = db.upsert_device_profile(
                    &dev.uid,
                    &dev.name,
                    &dev.transport,
                    Some(dev.sample_rate),
                );
            }
        }
        Self {
            db: Mutex::new(db),
            soundboard: Mutex::new(soundboard),
            soundboard_enabled: AtomicBool::new(enabled),
            mic: Mutex::new(None),
            mic_muted: AtomicBool::new(ptt_mode),
            mic_ptt_mode: AtomicBool::new(ptt_mode),
            mic_mute_menu: Mutex::new(None),
            test_player: AudioHandle::spawn(),
            mixer: Mutex::new(AppMixer::new(saved_prefs, initial_eq)),
            safe_mode_menu: Mutex::new(None),
            hotkeys: Mutex::new(HashMap::new()),
            last_default_output: Mutex::new(default_output),
            _device_watcher: Mutex::new(None),
        }
    }

    fn mic(&self) -> Result<MutexGuard<'_, Option<MicStudio>>, String> {
        self.mic.lock().map_err(|error| error.to_string())
    }

    fn db(&self) -> Result<MutexGuard<'_, Database>, String> {
        self.db.lock().map_err(|error| error.to_string())
    }

    fn mixer(&self) -> Result<MutexGuard<'_, AppMixer>, String> {
        self.mixer.lock().map_err(|error| error.to_string())
    }

    fn with_audio<T>(&self, f: impl FnOnce(&Soundboard) -> Result<T, String>) -> Result<T, String> {
        if !self.soundboard_enabled.load(Ordering::Relaxed) {
            return Err("soundboard is disabled".to_string());
        }
        let guard = self.soundboard.lock().map_err(|error| error.to_string())?;
        let audio = guard
            .as_ref()
            .ok_or_else(|| "no output device available".to_string())?;
        f(audio)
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
    gain: f32,
    looping: bool,
    retrigger: String,
    route: String,
    page: u32,
    color: String,
    hotkey: Option<String>,
    peaks: Vec<f32>,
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
    let peaks = clip.peaks(32);
    soundboard.register_clip(stored.id, clip)?;

    Ok(ClipInfo {
        id: stored.id,
        name: stored.name.clone(),
        source_rate,
        source_channels,
        frames,
        seconds: frames as f64 / SAMPLE_RATE as f64,
        gain: stored.gain,
        looping: stored.looping,
        retrigger: stored.retrigger.clone(),
        route: stored.route.clone(),
        page: stored.page,
        color: stored.color.clone(),
        hotkey: stored.hotkey.clone(),
        peaks,
    })
}

#[tauri::command]
fn import_clip(path: String, state: State<'_, AppState>) -> Result<ClipInfo, String> {
    if !state.soundboard_enabled.load(Ordering::Relaxed) {
        return Err("soundboard is disabled".to_string());
    }
    let name = Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    let stored = {
        let db = state.db()?;
        let id = db.add_clip(&name, &path)?;
        db.get_clip(id)?
    };
    state.with_audio(|audio| prepare_clip(&stored, audio))
}

fn restore_clips_with(state: &AppState) -> Result<RestoreResult, String> {
    if !state.soundboard_enabled.load(Ordering::Relaxed) {
        return Ok(RestoreResult {
            clips: Vec::new(),
            skipped: Vec::new(),
        });
    }
    let stored = state.db()?.list_clips()?;
    state.with_audio(|audio| {
        let mut clips = Vec::new();
        let mut skipped = Vec::new();
        for clip in stored {
            match prepare_clip(&clip, audio) {
                Ok(info) => clips.push(info),
                // A moved or deleted file should not hide the rest of the library.
                Err(_) => skipped.push(clip.name),
            }
        }
        Ok(RestoreResult { clips, skipped })
    })
}

#[tauri::command]
fn restore_clips(state: State<'_, AppState>) -> Result<RestoreResult, String> {
    restore_clips_with(&state)
}

#[tauri::command]
fn get_soundboard_enabled(state: State<'_, AppState>) -> bool {
    state.soundboard_enabled.load(Ordering::Relaxed)
}

#[tauri::command]
fn set_soundboard_enabled(
    enabled: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<RestoreResult, String> {
    state.db()?.set_setting(
        SETTING_SOUNDBOARD_ENABLED,
        if enabled { "true" } else { "false" },
    )?;
    state.soundboard_enabled.store(enabled, Ordering::Relaxed);

    if !enabled {
        clear_mic_aux_feeds(&state);
        *state.soundboard.lock().map_err(|error| error.to_string())? = None;
        sync_soundboard_hotkeys(&app)?;
        return Ok(RestoreResult {
            clips: Vec::new(),
            skipped: Vec::new(),
        });
    }

    {
        let mut guard = state.soundboard.lock().map_err(|error| error.to_string())?;
        if guard.is_none() {
            *guard = Some(Soundboard::spawn()?);
        }
    }
    let result = restore_clips_with(&state)?;
    sync_soundboard_hotkeys(&app)?;
    Ok(result)
}

fn parse_route_target(route: Option<&str>) -> Result<RouteTarget, String> {
    match route {
        None | Some("both") => Ok(RouteTarget::Both),
        Some("monitor") => Ok(RouteTarget::Monitor),
        Some("virtual") => Ok(RouteTarget::Virtual),
        Some(other) => Err(format!("unknown soundboard route: {other}")),
    }
}

fn parse_retrigger_mode(retrigger: &str) -> Result<RetriggerMode, String> {
    match retrigger {
        "restart" => Ok(RetriggerMode::Restart),
        "ignore" => Ok(RetriggerMode::Ignore),
        "overlap" => Ok(RetriggerMode::Overlap),
        other => Err(format!("unknown retrigger mode: {other}")),
    }
}

fn play_clip_by_id(state: &AppState, id: u64, route: Option<&str>) -> Result<(), String> {
    let clip = state.db()?.get_clip(id)?;
    let target = match route {
        Some(override_route) => parse_route_target(Some(override_route))?,
        None => parse_route_target(Some(&clip.route))?,
    };
    let retrigger = parse_retrigger_mode(&clip.retrigger)?;
    state.with_audio(|audio| audio.play_configured(id, clip.gain, clip.looping, target, retrigger))
}

#[tauri::command]
fn play_clip(id: u64, route: Option<String>, state: State<'_, AppState>) -> Result<(), String> {
    play_clip_by_id(&state, id, route.as_deref())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn parse_shortcut(accelerator: &str) -> Result<Shortcut, String> {
    Shortcut::from_str(accelerator)
        .map_err(|error| format!("invalid hotkey {accelerator:?}: {error}"))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn sync_soundboard_hotkeys(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    app.global_shortcut()
        .unregister_all()
        .map_err(|error| error.to_string())?;
    state
        .hotkeys
        .lock()
        .map_err(|error| error.to_string())?
        .clear();

    let (clips, panic_hotkey, mic_mute_hotkey, mic_ptt_hotkey) = {
        let db = state.db()?;
        (
            db.list_clips()?,
            db.get_setting(SETTING_PANIC_HOTKEY)?,
            db.get_setting(SETTING_MIC_MUTE_HOTKEY)?,
            db.get_setting(SETTING_MIC_PTT_HOTKEY)?,
        )
    };

    let mut actions = HashMap::new();

    // Mic mute and push-to-talk stay active even when the Soundboard master switch is off.
    for (maybe_hotkey, action) in [
        (mic_mute_hotkey, HotkeyAction::ToggleMicMute),
        (mic_ptt_hotkey, HotkeyAction::PushToTalk),
    ] {
        let Some(hotkey) = maybe_hotkey.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let shortcut = parse_shortcut(hotkey.trim())?;
        if actions.contains_key(&shortcut.id()) {
            return Err(format!("duplicate hotkey {hotkey:?}"));
        }
        app.global_shortcut()
            .register(shortcut)
            .map_err(|error| error.to_string())?;
        actions.insert(shortcut.id(), action);
    }

    if state.soundboard_enabled.load(Ordering::Relaxed) {
        if let Some(panic) = panic_hotkey.filter(|s| !s.trim().is_empty()) {
            let shortcut = parse_shortcut(panic.trim())?;
            if actions.contains_key(&shortcut.id()) {
                return Err(format!("duplicate hotkey {panic:?}"));
            }
            app.global_shortcut()
                .register(shortcut)
                .map_err(|error| error.to_string())?;
            actions.insert(shortcut.id(), HotkeyAction::StopAll);
        }

        for clip in clips {
            let Some(hotkey) = clip.hotkey.filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let shortcut = parse_shortcut(hotkey.trim())?;
            if actions.contains_key(&shortcut.id()) {
                return Err(format!("duplicate hotkey {hotkey:?}"));
            }
            app.global_shortcut()
                .register(shortcut)
                .map_err(|error| error.to_string())?;
            actions.insert(shortcut.id(), HotkeyAction::PlayClip(clip.id));
        }
    }

    *state.hotkeys.lock().map_err(|error| error.to_string())? = actions;
    Ok(())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn sync_soundboard_hotkeys(_app: &AppHandle) -> Result<(), String> {
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn update_clip_settings(
    id: u64,
    name: String,
    gain: f32,
    looping: bool,
    retrigger: String,
    route: String,
    page: u32,
    color: String,
    hotkey: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    parse_retrigger_mode(&retrigger)?;
    parse_route_target(Some(&route))?;
    let normalized_hotkey = hotkey
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref accelerator) = normalized_hotkey {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        parse_shortcut(accelerator)?;
    }

    let clamped_gain = if gain.is_finite() {
        gain.clamp(0.0, 2.0)
    } else {
        1.0
    };
    state.db()?.update_clip_settings(
        id,
        &name,
        clamped_gain,
        looping,
        &retrigger,
        &route,
        page,
        &color,
        normalized_hotkey.as_deref(),
    )?;
    sync_soundboard_hotkeys(&app)
}

#[tauri::command]
fn get_panic_hotkey(state: State<'_, AppState>) -> Result<Option<String>, String> {
    state.db()?.get_setting(SETTING_PANIC_HOTKEY)
}

#[tauri::command]
fn set_panic_hotkey(
    hotkey: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let normalized = hotkey
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref accelerator) = normalized {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        parse_shortcut(accelerator)?;
    }
    state
        .db()?
        .set_setting(SETTING_PANIC_HOTKEY, normalized.as_deref().unwrap_or(""))?;
    sync_soundboard_hotkeys(&app)
}

#[tauri::command]
fn configure_soundboard_routing(
    monitor_device: Option<String>,
    virtual_device: Option<String>,
    monitor_gain: f32,
    virtual_gain: f32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let saved = SavedRoutingConfig {
        monitor_device: monitor_device.clone(),
        virtual_device: virtual_device.clone(),
        monitor_gain,
        virtual_gain,
    };
    state.with_audio(|audio| {
        audio.set_bus_devices(monitor_device, virtual_device)?;
        audio.set_bus_gains(monitor_gain, virtual_gain)
    })?;
    if let Ok(json) = serde_json::to_string(&saved) {
        let _ = state.db()?.set_setting(SETTING_SOUNDBOARD_ROUTING, &json);
    }
    Ok(())
}

#[tauri::command]
fn play_test_tone(route: Option<String>, state: State<'_, AppState>) -> Result<(), String> {
    let target = parse_route_target(route.as_deref())?;
    state.with_audio(|audio| audio.play_test_tone(target))
}

#[tauri::command]
fn stop_clip(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    state.with_audio(|audio| audio.stop(id))
}

#[tauri::command]
fn stop_all(state: State<'_, AppState>) -> Result<(), String> {
    state.with_audio(|audio| audio.stop_all())
}

#[tauri::command]
fn remove_clip(id: u64, app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if state.soundboard_enabled.load(Ordering::Relaxed)
        && let Ok(guard) = state.soundboard.lock()
        && let Some(audio) = guard.as_ref()
    {
        audio.unregister_clip(id)?;
    }
    state.db()?.remove_clip(id)?;
    sync_soundboard_hotkeys(&app)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceListInfo {
    inputs: Vec<String>,
    outputs: Vec<String>,
    default_input: Option<String>,
    default_output: Option<String>,
    virtual_device: Option<String>,
}

#[tauri::command]
fn audio_devices() -> Result<DeviceListInfo, String> {
    let list = mic::device_list()?;
    Ok(DeviceListInfo {
        inputs: list.inputs,
        outputs: list.outputs,
        default_input: list.default_input,
        default_output: list.default_output,
        virtual_device: list.virtual_device,
    })
}

fn parse_channel_mode(channel: Option<&str>) -> Result<mic::ChannelMode, String> {
    match channel {
        None | Some("mix") => Ok(mic::ChannelMode::Mix),
        Some("left") => Ok(mic::ChannelMode::Left),
        Some("right") => Ok(mic::ChannelMode::Right),
        Some(other) => Err(format!("unknown mic channel mode: {other}")),
    }
}

const DEFAULT_GATE_RELEASE_MS: u32 = 120;

fn clear_mic_aux_feeds(state: &AppState) {
    if let Ok(guard) = state.soundboard.lock()
        && let Some(audio) = guard.as_ref()
    {
        let _ = audio.clear_virtual_mic();
        let _ = audio.clear_monitor_mic();
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn start_mic(
    input: String,
    output: Option<String>,
    gain_db: f32,
    hpf_hz: Option<u32>,
    noise_suppression_strength: Option<f32>,
    gate_threshold_db: Option<f32>,
    gate_release_ms: Option<u32>,
    channel: Option<String>,
    self_monitor: Option<bool>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let saved_mic = SavedMicConfig {
        input: input.clone(),
        output: output.clone(),
        gain_db,
        hpf_hz,
        noise_suppression_strength,
        gate_threshold_db,
        gate_release_ms,
        channel: channel.clone(),
        self_monitor,
    };
    let noise_suppression = noise_suppression_strength
        .filter(|strength| *strength > 0.0)
        .map(|strength| NoiseSuppressionSettings { strength });
    let gate = gate_threshold_db.map(|threshold_db| GateSettings {
        threshold_db,
        release_ms: gate_release_ms.unwrap_or(DEFAULT_GATE_RELEASE_MS),
    });
    let settings = MicSettings {
        gain_db,
        hpf_hz,
        noise_suppression,
        gate,
        channel: parse_channel_mode(channel.as_deref())?,
    };

    clear_mic_aux_feeds(&state);
    state.mic()?.take();

    let studio = match output {
        Some(output_name) => MicStudio::start(&input, &output_name, settings)?,
        None => {
            let feeds = state.with_audio(|audio| {
                let mut feeds = vec![audio.attach_virtual_mic()?];
                if self_monitor.unwrap_or(false) {
                    feeds.push(audio.attach_monitor_mic()?);
                }
                Ok(feeds)
            });
            let feeds = match feeds {
                Ok(feeds) => feeds,
                Err(error) => {
                    clear_mic_aux_feeds(&state);
                    return Err(error);
                }
            };

            match MicStudio::start_feeds(&input, settings, feeds) {
                Ok(studio) => studio,
                Err(error) => {
                    clear_mic_aux_feeds(&state);
                    return Err(error);
                }
            }
        }
    };

    studio.set_muted(state.mic_muted.load(Ordering::Relaxed));
    *state.mic()? = Some(studio);
    if let Ok(json) = serde_json::to_string(&saved_mic) {
        let _ = state.db()?.set_setting(SETTING_MIC_SETTINGS, &json);
    }
    Ok(())
}

#[tauri::command]
fn get_mic_settings(state: State<'_, AppState>) -> Result<Option<SavedMicConfig>, String> {
    let Some(raw) = state.db()?.get_setting(SETTING_MIC_SETTINGS)? else {
        return Ok(None);
    };
    Ok(serde_json::from_str(&raw).ok())
}

fn set_mic_mute_state(app: &AppHandle, muted: bool) {
    let state = app.state::<AppState>();
    state.mic_muted.store(muted, Ordering::Relaxed);
    if let Ok(guard) = state.mic()
        && let Some(studio) = guard.as_ref()
    {
        studio.set_muted(muted);
    }
    if let Ok(guard) = state.mic_mute_menu.lock()
        && let Some(item) = guard.as_ref()
    {
        let _ = item.set_checked(muted);
    }
    let _ = app.emit("mic-state-changed", muted);
}

#[tauri::command]
fn set_mic_muted(muted: bool, app: AppHandle) -> Result<(), String> {
    set_mic_mute_state(&app, muted);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MicHotkeysInfo {
    mute_hotkey: Option<String>,
    ptt_hotkey: Option<String>,
    ptt_mode: bool,
}

#[tauri::command]
fn get_mic_hotkeys(state: State<'_, AppState>) -> Result<MicHotkeysInfo, String> {
    let db = state.db()?;
    Ok(MicHotkeysInfo {
        mute_hotkey: db
            .get_setting(SETTING_MIC_MUTE_HOTKEY)?
            .filter(|s| !s.is_empty()),
        ptt_hotkey: db
            .get_setting(SETTING_MIC_PTT_HOTKEY)?
            .filter(|s| !s.is_empty()),
        ptt_mode: state.mic_ptt_mode.load(Ordering::Relaxed),
    })
}

#[tauri::command]
fn set_mic_hotkeys(
    mute_hotkey: Option<String>,
    ptt_hotkey: Option<String>,
    ptt_mode: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let norm_mute = mute_hotkey
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let norm_ptt = ptt_hotkey
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        if let Some(ref s) = norm_mute {
            parse_shortcut(s)?;
        }
        if let Some(ref s) = norm_ptt {
            parse_shortcut(s)?;
        }
    }

    {
        let db = state.db()?;
        db.set_setting(SETTING_MIC_MUTE_HOTKEY, norm_mute.as_deref().unwrap_or(""))?;
        db.set_setting(SETTING_MIC_PTT_HOTKEY, norm_ptt.as_deref().unwrap_or(""))?;
        db.set_setting(
            SETTING_MIC_PTT_MODE,
            if ptt_mode { "true" } else { "false" },
        )?;
    }
    state.mic_ptt_mode.store(ptt_mode, Ordering::Relaxed);
    // In PTT mode the mic rests muted until the PTT key is held.
    set_mic_mute_state(&app, ptt_mode);
    sync_soundboard_hotkeys(&app)
}

#[tauri::command]
fn start_mic_test_recording(state: State<'_, AppState>) -> Result<(), String> {
    let guard = state.mic()?;
    let studio = guard
        .as_ref()
        .ok_or_else(|| "start the mic before recording a test".to_string())?;
    studio.start_test_recording()
}

#[tauri::command]
fn play_mic_test_recording(state: State<'_, AppState>) -> Result<f64, String> {
    let audio = {
        let guard = state.mic()?;
        let studio = guard
            .as_ref()
            .ok_or_else(|| "mic is not running".to_string())?;
        studio.finish_test_recording()?
    };
    let seconds = audio.frames() as f64 / SAMPLE_RATE as f64;
    state.test_player.play(Arc::new(Clip::new(audio)), 1.0)?;
    Ok(seconds)
}

#[tauri::command]
fn stop_mic_test_recording(state: State<'_, AppState>) -> Result<(), String> {
    state.test_player.stop()
}

#[tauri::command]
fn stop_mic(state: State<'_, AppState>) -> Result<(), String> {
    state.mic()?.take();
    clear_mic_aux_feeds(&state);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MeterInfo {
    running: bool,
    muted: bool,
    rms: f32,
    peak: f32,
}

#[tauri::command]
fn mic_meter(state: State<'_, AppState>) -> Result<MeterInfo, String> {
    let guard = state.mic()?;
    let muted = state.mic_muted.load(Ordering::Relaxed);
    Ok(match guard.as_ref() {
        Some(studio) => {
            let meter = studio.meter();
            MeterInfo {
                running: true,
                muted: studio.is_muted(),
                rms: meter.rms(),
                peak: meter.peak(),
            }
        }
        None => MeterInfo {
            running: false,
            muted,
            rms: 0.0,
            peak: 0.0,
        },
    })
}

#[tauri::command]
fn list_audio_apps(state: State<'_, AppState>) -> Result<AppMixerSnapshot, String> {
    state.mixer()?.snapshot()
}

fn update_app_pref(
    state: &AppState,
    update: impl FnOnce(&mut AppMixer) -> AppPref,
) -> Result<(), String> {
    let pref = {
        let mut mixer = state.mixer()?;
        update(&mut mixer)
    };
    state.db()?.upsert_app_pref(&pref)
}

#[tauri::command]
fn set_app_volume(
    app_id: String,
    name: String,
    volume: f32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    update_app_pref(&state, |mixer| mixer.set_volume(&app_id, &name, volume))
}

#[tauri::command]
fn set_app_mute(
    app_id: String,
    name: String,
    muted: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    update_app_pref(&state, |mixer| mixer.set_mute(&app_id, &name, muted))
}

#[tauri::command]
fn set_app_ignored(
    app_id: String,
    name: String,
    ignored: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    update_app_pref(&state, |mixer| mixer.set_ignored(&app_id, &name, ignored))
}

#[tauri::command]
fn set_app_pinned(
    app_id: String,
    name: String,
    pinned: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    update_app_pref(&state, |mixer| mixer.set_pinned(&app_id, &name, pinned))
}

#[tauri::command]
fn set_app_mixer_safe_mode(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    state.mixer()?.set_safe_mode(enabled);
    if let Ok(guard) = state.safe_mode_menu.lock()
        && let Some(item) = guard.as_ref()
    {
        let _ = item.set_checked(enabled);
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EqFilterTypeDto {
    Peaking,
    LowShelf,
    HighShelf,
}

impl From<EqFilterType> for EqFilterTypeDto {
    fn from(value: EqFilterType) -> Self {
        match value {
            EqFilterType::Peaking => Self::Peaking,
            EqFilterType::LowShelf => Self::LowShelf,
            EqFilterType::HighShelf => Self::HighShelf,
        }
    }
}

impl From<EqFilterTypeDto> for EqFilterType {
    fn from(value: EqFilterTypeDto) -> Self {
        match value {
            EqFilterTypeDto::Peaking => Self::Peaking,
            EqFilterTypeDto::LowShelf => Self::LowShelf,
            EqFilterTypeDto::HighShelf => Self::HighShelf,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EqBandDto {
    filter_type: EqFilterTypeDto,
    freq_hz: f32,
    gain_db: f32,
    q: f32,
    enabled: bool,
}

impl From<EqBand> for EqBandDto {
    fn from(band: EqBand) -> Self {
        Self {
            filter_type: band.filter_type.into(),
            freq_hz: band.freq_hz,
            gain_db: band.gain_db,
            q: band.q,
            enabled: band.enabled,
        }
    }
}

impl From<EqBandDto> for EqBand {
    fn from(band: EqBandDto) -> Self {
        Self {
            filter_type: band.filter_type.into(),
            freq_hz: band.freq_hz,
            gain_db: band.gain_db,
            q: band.q,
            enabled: band.enabled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EqProfileDto {
    name: String,
    preamp_db: f32,
    auto_preamp: bool,
    bypass: bool,
    bands: Vec<EqBandDto>,
}

impl From<EqProfile> for EqProfileDto {
    fn from(profile: EqProfile) -> Self {
        Self {
            name: profile.name,
            preamp_db: profile.preamp_db,
            auto_preamp: profile.auto_preamp,
            bypass: profile.bypass,
            bands: profile.bands.into_iter().map(EqBandDto::from).collect(),
        }
    }
}

impl From<EqProfileDto> for EqProfile {
    fn from(profile: EqProfileDto) -> Self {
        Self {
            name: profile.name,
            preamp_db: profile.preamp_db,
            auto_preamp: profile.auto_preamp,
            bypass: profile.bypass,
            bands: profile.bands.into_iter().map(EqBand::from).collect(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EqPresetEntry {
    profile: EqProfileDto,
    built_in: bool,
    raw_text: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EqCurvePoint {
    freq_hz: f32,
    db: f32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceEqState {
    device_key: String,
    profile: EqProfileDto,
    effective_preamp_db: f32,
    curve: Vec<EqCurvePoint>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportedEqPreview {
    profile: EqProfileDto,
    raw_text: String,
    effective_preamp_db: f32,
    curve: Vec<EqCurvePoint>,
}

fn default_output_key() -> Option<String> {
    if let Ok(devices) = platform::list_audio_devices()
        && let Some(default) = devices.into_iter().find(|d| d.is_default_output)
    {
        return Some(default.uid);
    }
    mic::device_list().ok().and_then(|list| list.default_output)
}

fn load_device_eq_from_db(db: &Database, device_key: &str) -> Option<EqProfile> {
    db.get_device_eq(device_key)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<EqProfileDto>(&json).ok())
        .map(EqProfile::from)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceProfileDto {
    device_uid: String,
    name: String,
    transport: String,
    role: Option<String>,
    preferred_rate: Option<u32>,
    last_seen: String,
}

impl From<DeviceProfile> for DeviceProfileDto {
    fn from(profile: DeviceProfile) -> Self {
        Self {
            device_uid: profile.device_uid,
            name: profile.name,
            transport: profile.transport,
            role: profile.role,
            preferred_rate: profile.preferred_rate,
            last_seen: profile.last_seen,
        }
    }
}

#[tauri::command]
fn audio_device_details(state: State<'_, AppState>) -> Result<Vec<AudioDeviceDescriptor>, String> {
    let devices = platform::list_audio_devices()?;
    let db = state.db()?;
    for dev in &devices {
        db.upsert_device_profile(&dev.uid, &dev.name, &dev.transport, Some(dev.sample_rate))?;
    }
    Ok(devices)
}

#[tauri::command]
fn list_device_profiles(state: State<'_, AppState>) -> Result<Vec<DeviceProfileDto>, String> {
    Ok(state
        .db()?
        .list_device_profiles()?
        .into_iter()
        .map(DeviceProfileDto::from)
        .collect())
}

#[tauri::command]
fn set_device_role(
    device_uid: String,
    role: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.db()?.set_device_role(&device_uid, role.as_deref())
}

fn handle_audio_devices_changed(app: &AppHandle) {
    let state = app.state::<AppState>();
    if let Ok(devices) = platform::list_audio_devices()
        && let Ok(db) = state.db()
    {
        for dev in &devices {
            let _ = db.upsert_device_profile(
                &dev.uid,
                &dev.name,
                &dev.transport,
                Some(dev.sample_rate),
            );
        }
    }

    let new_default = default_output_key();
    let changed_default = {
        let mut last = state.last_default_output.lock().ok();
        match last.as_deref_mut() {
            Some(prev) if *prev != new_default => {
                *prev = new_default.clone();
                true
            }
            _ => false,
        }
    };

    if changed_default {
        let next_eq = new_default
            .as_deref()
            .and_then(|key| {
                state
                    .db()
                    .ok()
                    .and_then(|db| load_device_eq_from_db(&db, key))
            })
            .unwrap_or_default();
        if let Ok(mut mixer) = state.mixer() {
            // Reset taps so active tapped apps re-bind to the new default output device.
            mixer.reset_taps();
            mixer.set_eq_profile(next_eq);
        }
    }

    if let Some(raw) = state
        .db()
        .ok()
        .and_then(|db| db.get_setting(SETTING_SOUNDBOARD_ROUTING).ok().flatten())
        && let Ok(cfg) = serde_json::from_str::<SavedRoutingConfig>(&raw)
    {
        let _ = state.with_audio(|audio| {
            let _ = audio.set_bus_devices(cfg.monitor_device, cfg.virtual_device);
            audio.set_bus_gains(cfg.monitor_gain, cfg.virtual_gain)
        });
    }

    let _ = app.emit("audio-devices-changed", new_default);
}

fn build_curve(profile: &EqProfile) -> Vec<EqCurvePoint> {
    eq::curve_points(profile, eq::default_sample_rate())
        .into_iter()
        .map(|(freq_hz, db)| EqCurvePoint { freq_hz, db })
        .collect()
}

#[tauri::command]
fn list_eq_presets(state: State<'_, AppState>) -> Result<Vec<EqPresetEntry>, String> {
    let mut presets: Vec<EqPresetEntry> = eq::built_in_presets()
        .into_iter()
        .map(|profile| EqPresetEntry {
            profile: profile.into(),
            built_in: true,
            raw_text: None,
        })
        .collect();

    for stored in state.db()?.list_eq_presets()? {
        if let Ok(profile) = serde_json::from_str::<EqProfileDto>(&stored.profile_json) {
            presets.push(EqPresetEntry {
                profile,
                built_in: false,
                raw_text: stored.raw_text,
            });
        }
    }
    Ok(presets)
}

#[tauri::command]
fn get_device_eq(device_key: String, state: State<'_, AppState>) -> Result<DeviceEqState, String> {
    let profile = match state.db()?.get_device_eq(&device_key)? {
        Some(json) => {
            serde_json::from_str::<EqProfileDto>(&json).map_err(|error| error.to_string())?
        }
        None => EqProfile::default().into(),
    };
    let engine_profile = EqProfile::from(profile.clone());
    Ok(DeviceEqState {
        device_key,
        profile,
        effective_preamp_db: engine_profile.effective_preamp_db(eq::default_sample_rate() as f32),
        curve: build_curve(&engine_profile),
    })
}

#[tauri::command]
fn set_device_eq(
    device_key: String,
    profile: EqProfileDto,
    state: State<'_, AppState>,
) -> Result<DeviceEqState, String> {
    let json = serde_json::to_string(&profile).map_err(|error| error.to_string())?;
    state.db()?.set_device_eq(&device_key, &json)?;

    let engine_profile = EqProfile::from(profile.clone());
    if default_output_key().as_deref() == Some(device_key.as_str()) {
        state.mixer()?.set_eq_profile(engine_profile.clone());
    }

    Ok(DeviceEqState {
        device_key,
        profile,
        effective_preamp_db: engine_profile.effective_preamp_db(eq::default_sample_rate() as f32),
        curve: build_curve(&engine_profile),
    })
}

#[tauri::command]
fn save_eq_preset(
    profile: EqProfileDto,
    raw_text: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let json = serde_json::to_string(&profile).map_err(|error| error.to_string())?;
    state
        .db()?
        .upsert_eq_preset(&profile.name, &json, raw_text.as_deref())
}

#[tauri::command]
fn delete_eq_preset(name: String, state: State<'_, AppState>) -> Result<(), String> {
    state.db()?.delete_eq_preset(&name)
}

#[tauri::command]
fn import_parametric_eq_file(path: String) -> Result<ImportedEqPreview, String> {
    let raw_text = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let name = Path::new(&path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Imported EQ".to_string());
    let engine_profile = eq::parse_parametric_eq(&raw_text, &name)?;
    Ok(ImportedEqPreview {
        effective_preamp_db: engine_profile.effective_preamp_db(eq::default_sample_rate() as f32),
        curve: build_curve(&engine_profile),
        profile: engine_profile.into(),
        raw_text,
    })
}

#[tauri::command]
fn preview_eq_curve(profile: EqProfileDto) -> Vec<EqCurvePoint> {
    build_curve(&EqProfile::from(profile))
}

#[tauri::command]
fn open_privacy_settings(pane: String) -> Result<(), String> {
    platform::open_privacy_settings(&pane)
}

#[tauri::command]
fn relaunch_app(app: AppHandle) {
    app.restart();
}

fn available_device_keys() -> Vec<String> {
    let mut keys = Vec::new();
    if let Ok(devices) = platform::list_audio_devices() {
        for dev in devices {
            keys.push(dev.uid);
            keys.push(dev.name);
        }
    }
    keys
}

#[tauri::command]
fn export_backup_file(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let db = state.db()?;
    let json = backup::export_backup(&db)?;
    std::fs::write(&path, json).map_err(|error| error.to_string())
}

#[tauri::command]
fn preview_backup_file(path: String) -> Result<backup::BackupPreview, String> {
    let json = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let keys = available_device_keys();
    let (_, preview) = backup::parse_and_preview(&json, &keys)?;
    Ok(preview)
}

#[tauri::command]
fn import_backup_file(
    path: String,
    merge: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<backup::BackupPreview, String> {
    let json = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let keys = available_device_keys();
    let preview = {
        let db = state.db()?;
        backup::apply_backup(&db, &json, merge, &keys)?
    };
    reload_runtime_from_db(&app, &state)?;
    Ok(preview)
}

#[tauri::command]
fn reset_to_defaults(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    clear_mic_aux_feeds(&state);
    state.mic()?.take();
    state.db()?.clear_all_data()?;
    reload_runtime_from_db(&app, &state)
}

fn reload_runtime_from_db(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let (saved_prefs, initial_eq, enabled, ptt_mode, routing_raw) = {
        let db = state.db()?;
        let saved_prefs = db.list_app_prefs()?;
        let initial_eq = default_output_key()
            .as_deref()
            .and_then(|key| load_device_eq_from_db(&db, key))
            .unwrap_or_default();
        let enabled = db.get_setting(SETTING_SOUNDBOARD_ENABLED)?.as_deref() != Some("false");
        let ptt_mode = db.get_setting(SETTING_MIC_PTT_MODE)?.as_deref() == Some("true");
        let routing_raw = db.get_setting(SETTING_SOUNDBOARD_ROUTING)?;
        (saved_prefs, initial_eq, enabled, ptt_mode, routing_raw)
    };

    {
        let mut mixer = state.mixer()?;
        mixer.replace_prefs(saved_prefs);
        mixer.set_eq_profile(initial_eq);
        mixer.set_safe_mode(false);
    }

    state.mic_ptt_mode.store(ptt_mode, Ordering::Relaxed);
    set_mic_mute_state(app, ptt_mode);

    state.soundboard_enabled.store(enabled, Ordering::Relaxed);
    if !enabled {
        clear_mic_aux_feeds(state);
        *state.soundboard.lock().map_err(|error| error.to_string())? = None;
    } else {
        {
            let mut guard = state.soundboard.lock().map_err(|error| error.to_string())?;
            if guard.is_none() {
                *guard = Some(Soundboard::spawn()?);
            }
        }
        if let Some(raw) = routing_raw
            && let Ok(cfg) = serde_json::from_str::<SavedRoutingConfig>(&raw)
        {
            let _ = state.with_audio(|audio| {
                let _ = audio.set_bus_devices(cfg.monitor_device, cfg.virtual_device);
                audio.set_bus_gains(cfg.monitor_gain, cfg.virtual_gain)
            });
        }
        let _ = restore_clips_with(state);
    }

    sync_soundboard_hotkeys(app)
}

fn toggle_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
    } else {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show_hide = MenuItem::with_id(app, "show_hide", "Show / Hide Aulity", true, None::<&str>)?;
    let stop_all_item = MenuItem::with_id(app, "stop_all", "Stop All Sounds", true, None::<&str>)?;
    let initial_mic_muted = app.state::<AppState>().mic_muted.load(Ordering::Relaxed);
    let mute_mic_item = CheckMenuItem::with_id(
        app,
        "mute_mic",
        "Mute Mic",
        true,
        initial_mic_muted,
        None::<&str>,
    )?;
    let safe_mode_item = CheckMenuItem::with_id(
        app,
        "safe_mode",
        "Safe Mode (Disable App Mixer)",
        true,
        false,
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &show_hide,
            &stop_all_item,
            &mute_mic_item,
            &safe_mode_item,
            &quit_item,
        ],
    )?;

    if let Ok(mut guard) = app.state::<AppState>().mic_mute_menu.lock() {
        *guard = Some(mute_mic_item.clone());
    }
    if let Ok(mut guard) = app.state::<AppState>().safe_mode_menu.lock() {
        *guard = Some(safe_mode_item.clone());
    }

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "show_hide" => toggle_main_window(app),
            "stop_all" => {
                let state = app.state::<AppState>();
                let _ = state.with_audio(|audio| audio.stop_all());
            }
            "mute_mic" => {
                let muted = mute_mic_item.is_checked().unwrap_or(false);
                set_mic_mute_state(app, muted);
            }
            "safe_mode" => {
                let enabled = safe_mode_item.is_checked().unwrap_or(false);
                if let Ok(mut mixer) = app.state::<AppState>().mixer() {
                    mixer.set_safe_mode(enabled);
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        builder = builder.plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    let state = app.state::<AppState>();
                    let action = state
                        .hotkeys
                        .lock()
                        .ok()
                        .and_then(|map| map.get(&shortcut.id()).copied());
                    match (action, event.state) {
                        (Some(HotkeyAction::PlayClip(id)), ShortcutState::Pressed) => {
                            let _ = play_clip_by_id(&state, id, None);
                        }
                        (Some(HotkeyAction::StopAll), ShortcutState::Pressed) => {
                            let _ = state.with_audio(|audio| audio.stop_all());
                        }
                        (Some(HotkeyAction::ToggleMicMute), ShortcutState::Pressed) => {
                            let next = !state.mic_muted.load(Ordering::Relaxed);
                            set_mic_mute_state(app, next);
                        }
                        (Some(HotkeyAction::PushToTalk), ShortcutState::Pressed)
                            if state.mic_ptt_mode.load(Ordering::Relaxed) =>
                        {
                            set_mic_mute_state(app, false);
                        }
                        (Some(HotkeyAction::PushToTalk), ShortcutState::Released)
                            if state.mic_ptt_mode.load(Ordering::Relaxed) =>
                        {
                            set_mic_mute_state(app, true);
                        }
                        _ => {}
                    }
                })
                .build(),
        );
    }

    builder
        .setup(|app| {
            let path = app.path().app_data_dir()?.join("aulity.db");
            app.manage(AppState::new(Database::open(&path)?));
            setup_tray(app)?;

            // Register initial shortcuts off the main setup call because macOS registration
            // dispatches synchronously to the main event loop.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let _ = sync_soundboard_hotkeys(&handle);
            });

            let watch_handle = app.handle().clone();
            if let Ok(watcher) = DeviceWatcher::start(move || {
                handle_audio_devices_changed(&watch_handle);
            }) && let Ok(mut guard) = app.state::<AppState>()._device_watcher.lock()
            {
                *guard = Some(watcher);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Hide to tray instead of quitting so soundboard, mic, and mixer audio stay active.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            import_clip,
            restore_clips,
            get_soundboard_enabled,
            set_soundboard_enabled,
            play_clip,
            update_clip_settings,
            get_panic_hotkey,
            set_panic_hotkey,
            configure_soundboard_routing,
            play_test_tone,
            stop_clip,
            stop_all,
            remove_clip,
            audio_devices,
            audio_device_details,
            list_device_profiles,
            set_device_role,
            start_mic,
            stop_mic,
            mic_meter,
            set_mic_muted,
            get_mic_hotkeys,
            set_mic_hotkeys,
            get_mic_settings,
            start_mic_test_recording,
            play_mic_test_recording,
            stop_mic_test_recording,
            list_audio_apps,
            set_app_volume,
            set_app_mute,
            set_app_ignored,
            set_app_pinned,
            set_app_mixer_safe_mode,
            list_eq_presets,
            get_device_eq,
            set_device_eq,
            save_eq_preset,
            delete_eq_preset,
            import_parametric_eq_file,
            preview_eq_curve,
            open_privacy_settings,
            relaunch_app,
            export_backup_file,
            preview_backup_file,
            import_backup_file,
            reset_to_defaults
        ])
        .run(tauri::generate_context!())
        .expect("error while running Aulity");
}
