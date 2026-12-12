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
    format::SAMPLE_RATE,
    mic::{self, GateSettings, MicSettings, MicStudio, NoiseSuppressionSettings},
    player::{Clip, RetriggerMode},
    soundboard::{RouteTarget, Soundboard},
};
use db::{AppPref, Database, StoredClip};
use platform::{AppMixer, AppMixerSnapshot};
use serde::Serialize;
use tauri::{
    AppHandle, Manager, State, WindowEvent,
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

const SETTING_SOUNDBOARD_ENABLED: &str = "soundboard_enabled";
const SETTING_PANIC_HOTKEY: &str = "panic_hotkey";

#[derive(Clone, Copy)]
enum HotkeyAction {
    PlayClip(u64),
    StopAll,
}

/// UI-facing state. The database connection is `!Sync`, so it lives behind a mutex.
struct AppState {
    db: Mutex<Database>,
    soundboard: Mutex<Option<Soundboard>>,
    soundboard_enabled: AtomicBool,
    mic: Mutex<Option<MicStudio>>,
    mixer: Mutex<AppMixer>,
    safe_mode_menu: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    hotkeys: Mutex<HashMap<u32, HotkeyAction>>,
}

impl AppState {
    fn new(db: Database) -> Self {
        let saved_prefs = db.list_app_prefs().unwrap_or_default();
        let enabled = db
            .get_setting(SETTING_SOUNDBOARD_ENABLED)
            .ok()
            .flatten()
            .as_deref()
            != Some("false");
        // Skip spawning soundboard threads and memory when the master switch is off.
        let soundboard = if enabled {
            Soundboard::spawn().ok()
        } else {
            None
        };
        Self {
            db: Mutex::new(db),
            soundboard: Mutex::new(soundboard),
            soundboard_enabled: AtomicBool::new(enabled),
            mic: Mutex::new(None),
            mixer: Mutex::new(AppMixer::new(saved_prefs)),
            safe_mode_menu: Mutex::new(None),
            hotkeys: Mutex::new(HashMap::new()),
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

    if !state.soundboard_enabled.load(Ordering::Relaxed) {
        return Ok(());
    }

    let (clips, panic_hotkey) = {
        let db = state.db()?;
        (db.list_clips()?, db.get_setting(SETTING_PANIC_HOTKEY)?)
    };

    let mut actions = HashMap::new();
    if let Some(panic) = panic_hotkey.filter(|s| !s.trim().is_empty()) {
        let shortcut = parse_shortcut(panic.trim())?;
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
    state.with_audio(|audio| {
        audio.set_bus_devices(monitor_device, virtual_device)?;
        audio.set_bus_gains(monitor_gain, virtual_gain)
    })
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

    *state.mic()? = Some(studio);
    Ok(())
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
    rms: f32,
    peak: f32,
}

#[tauri::command]
fn mic_meter(state: State<'_, AppState>) -> Result<MeterInfo, String> {
    let guard = state.mic()?;
    Ok(match guard.as_ref() {
        Some(studio) => {
            let meter = studio.meter();
            MeterInfo {
                running: true,
                rms: meter.rms(),
                peak: meter.peak(),
            }
        }
        None => MeterInfo {
            running: false,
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
        &[&show_hide, &stop_all_item, &safe_mode_item, &quit_item],
    )?;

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
                    if event.state != ShortcutState::Pressed {
                        return;
                    }
                    let state = app.state::<AppState>();
                    let action = state
                        .hotkeys
                        .lock()
                        .ok()
                        .and_then(|map| map.get(&shortcut.id()).copied());
                    match action {
                        Some(HotkeyAction::PlayClip(id)) => {
                            let _ = play_clip_by_id(&state, id, None);
                        }
                        Some(HotkeyAction::StopAll) => {
                            let _ = state.with_audio(|audio| audio.stop_all());
                        }
                        None => {}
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
            start_mic,
            stop_mic,
            mic_meter,
            list_audio_apps,
            set_app_volume,
            set_app_mute,
            set_app_ignored,
            set_app_pinned,
            set_app_mixer_safe_mode
        ])
        .run(tauri::generate_context!())
        .expect("error while running Aulity");
}
