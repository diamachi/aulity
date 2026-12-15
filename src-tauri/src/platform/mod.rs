//! Platform-specific audio integrations (macOS process taps, Windows WASAPI later).

#[cfg(target_os = "macos")]
pub mod macos;

use std::collections::{BTreeMap, HashMap};

use aulity_engine::eq::EqProfile;
use serde::Serialize;

use crate::db::AppPref;

/// Maximum per-app gain multiplier (`4.0` = +12 dB boost on macOS; Windows caps at `1.0`).
#[cfg(target_os = "macos")]
pub const MAX_APP_VOLUME: f32 = 4.0;
#[cfg(not(target_os = "macos"))]
pub const MAX_APP_VOLUME: f32 = 1.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceDescriptor {
    pub uid: String,
    pub name: String,
    pub transport: String,
    pub is_input: bool,
    pub is_output: bool,
    pub is_default_input: bool,
    pub is_default_output: bool,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioApp {
    pub app_id: String,
    pub name: String,
    pub bundle_id: String,
    pub pids: Vec<u32>,
    pub running_output: bool,
    pub volume: f32,
    pub muted: bool,
    pub peak: f32,
    pub ignored: bool,
    pub pinned: bool,
    pub tap_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMixerSnapshot {
    pub apps: Vec<AudioApp>,
    pub safe_mode: bool,
}

/// Snapshot of one OS audio process before helper grouping.
#[derive(Debug, Clone)]
pub struct RawProcessInfo {
    pub pid: u32,
    pub bundle_id: String,
    pub app_name: String,
    pub parent_bundle_id: String,
    pub parent_app_name: String,
    pub running_output: bool,
}

const DEFAULT_IGNORED_EXACT: &[&str] = &[
    "com.apple.FaceTime",
    "com.hnc.Discord",
    "us.zoom.xos",
    "com.microsoft.teams",
    "com.microsoft.teams2",
    "com.ableton.live",
    "com.apple.logic10",
    "com.cockos.reaper",
    "com.avid.ProTools",
    "com.steinberg.cubase",
    "com.image-line.flstudio",
];

const DEFAULT_IGNORED_PREFIXES: &[&str] = &["com.rogueamoeba.", "com.aulity."];

/// Returns true for apps whose echo cancellation or audio routing breaks when tapped.
pub fn is_default_ignored(bundle_id: &str) -> bool {
    let lower = bundle_id.to_lowercase();
    DEFAULT_IGNORED_EXACT
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&lower))
        || DEFAULT_IGNORED_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

fn is_helper_bundle(bundle_id: &str) -> bool {
    let lower = bundle_id.to_lowercase();
    lower.starts_with("com.apple.webkit.")
        || lower.ends_with(".helper")
        || lower.contains(".helper.")
}

/// Groups active audio processes by app identity, folding WebKit/XPC helpers under their parent.
pub fn group_processes(raw: Vec<RawProcessInfo>, self_pid: u32) -> Vec<AudioApp> {
    let mut grouped: BTreeMap<String, AudioApp> = BTreeMap::new();

    for entry in raw {
        if entry.pid == 0 || entry.pid == self_pid || !entry.running_output {
            continue;
        }

        let (bundle_id, name) =
            if is_helper_bundle(&entry.bundle_id) && !entry.parent_bundle_id.is_empty() {
                let parent_name = if entry.parent_app_name.is_empty() {
                    entry.parent_bundle_id.clone()
                } else {
                    entry.parent_app_name
                };
                (entry.parent_bundle_id, parent_name)
            } else {
                let fallback_name = if entry.app_name.is_empty() {
                    if entry.bundle_id.is_empty() {
                        format!("PID {}", entry.pid)
                    } else {
                        entry.bundle_id.clone()
                    }
                } else {
                    entry.app_name
                };
                (entry.bundle_id, fallback_name)
            };

        let app_id = if bundle_id.is_empty() {
            format!("pid:{}", entry.pid)
        } else {
            bundle_id.clone()
        };

        let entry_ref = grouped.entry(app_id.clone()).or_insert_with(|| AudioApp {
            app_id,
            name,
            bundle_id: bundle_id.clone(),
            pids: Vec::new(),
            running_output: true,
            volume: 1.0,
            muted: false,
            peak: 0.0,
            ignored: is_default_ignored(&bundle_id),
            pinned: false,
            tap_error: None,
        });
        if !entry_ref.pids.contains(&entry.pid) {
            entry_ref.pids.push(entry.pid);
        }
    }

    let mut apps: Vec<AudioApp> = grouped.into_values().collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

pub fn clamp_app_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, MAX_APP_VOLUME)
    } else {
        1.0
    }
}

/// Applies persisted preferences to active apps and appends silent pinned apps.
pub fn merge_prefs(mut active: Vec<AudioApp>, prefs: &HashMap<String, AppPref>) -> Vec<AudioApp> {
    let mut seen = HashMap::with_capacity(active.len());
    for app in &mut active {
        if let Some(pref) = prefs.get(&app.app_id) {
            app.volume = clamp_app_volume(pref.volume);
            app.muted = pref.muted;
            app.ignored = pref.ignored;
            app.pinned = pref.pinned;
        }
        seen.insert(app.app_id.clone(), ());
    }

    for pref in prefs.values() {
        if pref.pinned && !seen.contains_key(&pref.app_id) {
            active.push(AudioApp {
                app_id: pref.app_id.clone(),
                name: pref.name.clone(),
                bundle_id: pref.app_id.clone(),
                pids: Vec::new(),
                running_output: false,
                volume: clamp_app_volume(pref.volume),
                muted: pref.muted,
                peak: 0.0,
                ignored: pref.ignored,
                pinned: true,
                tap_error: None,
            });
        }
    }

    active.sort_by_key(|a| a.name.to_lowercase());
    active
}

/// Coordinates per-app preferences, live macOS process taps, active EQ, and Safe Mode.
pub struct AppMixer {
    prefs: HashMap<String, AppPref>,
    active_eq: EqProfile,
    safe_mode: bool,
    #[cfg(target_os = "macos")]
    taps: HashMap<String, macos::TapSession>,
}

impl AppMixer {
    pub fn new(saved_prefs: Vec<AppPref>, initial_eq: EqProfile) -> Self {
        let prefs = saved_prefs
            .into_iter()
            .map(|pref| (pref.app_id.clone(), pref))
            .collect();
        Self {
            prefs,
            active_eq: initial_eq,
            safe_mode: false,
            #[cfg(target_os = "macos")]
            taps: HashMap::new(),
        }
    }

    pub fn set_eq_profile(&mut self, profile: EqProfile) {
        self.active_eq = profile;
        #[cfg(target_os = "macos")]
        for tap in self.taps.values() {
            tap.set_eq(&self.active_eq);
        }
    }

    /// Drops active taps so the next reconciliation re-binds them to the current default output.
    pub fn reset_taps(&mut self) {
        #[cfg(target_os = "macos")]
        self.taps.clear();
    }

    /// Replaces the in-memory app preferences (used after backup import or factory reset).
    pub fn replace_prefs(&mut self, saved_prefs: Vec<AppPref>) {
        self.prefs = saved_prefs
            .into_iter()
            .map(|pref| (pref.app_id.clone(), pref))
            .collect();
        #[cfg(target_os = "macos")]
        self.taps.clear();
    }

    pub fn set_safe_mode(&mut self, enabled: bool) {
        self.safe_mode = enabled;
        #[cfg(target_os = "macos")]
        if enabled {
            // Destroying every tap returns all apps to unmodified OS audio immediately.
            self.taps.clear();
        }
    }

    pub fn snapshot(&mut self) -> Result<AppMixerSnapshot, String> {
        let discovered = discover_active_apps()?;
        let mut apps = merge_prefs(discovered, &self.prefs);
        self.reconcile_taps(&mut apps);
        Ok(AppMixerSnapshot {
            apps,
            safe_mode: self.safe_mode,
        })
    }

    pub fn set_volume(&mut self, app_id: &str, name: &str, volume: f32) -> AppPref {
        let clamped = clamp_app_volume(volume);
        let pref = self.mutate_pref(app_id, name, |entry| entry.volume = clamped);
        self.sync_live_gain(app_id, &pref);
        pref
    }

    pub fn set_mute(&mut self, app_id: &str, name: &str, muted: bool) -> AppPref {
        let pref = self.mutate_pref(app_id, name, |entry| entry.muted = muted);
        self.sync_live_gain(app_id, &pref);
        pref
    }

    pub fn set_ignored(&mut self, app_id: &str, name: &str, ignored: bool) -> AppPref {
        let pref = self.mutate_pref(app_id, name, |entry| entry.ignored = ignored);
        #[cfg(target_os = "macos")]
        if ignored {
            self.taps.remove(app_id);
        }
        pref
    }

    pub fn set_pinned(&mut self, app_id: &str, name: &str, pinned: bool) -> AppPref {
        self.mutate_pref(app_id, name, |entry| entry.pinned = pinned)
    }

    fn mutate_pref(
        &mut self,
        app_id: &str,
        name: &str,
        update: impl FnOnce(&mut AppPref),
    ) -> AppPref {
        let entry = self
            .prefs
            .entry(app_id.to_string())
            .or_insert_with(|| AppPref {
                app_id: app_id.to_string(),
                name: name.to_string(),
                volume: 1.0,
                muted: false,
                ignored: is_default_ignored(app_id),
                pinned: false,
            });
        if !name.is_empty() {
            entry.name = name.to_string();
        }
        update(entry);
        entry.clone()
    }

    fn effective_gain(pref: &AppPref) -> f32 {
        if pref.muted { 0.0 } else { pref.volume }
    }

    #[cfg(target_os = "macos")]
    fn sync_live_gain(&self, app_id: &str, pref: &AppPref) {
        if let Some(tap) = self.taps.get(app_id) {
            tap.set_effective_gain(Self::effective_gain(pref));
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn sync_live_gain(&self, _app_id: &str, _pref: &AppPref) {}

    #[cfg(target_os = "macos")]
    fn reconcile_taps(&mut self, apps: &mut [AudioApp]) {
        if self.safe_mode {
            self.taps.clear();
            return;
        }

        let active_ids: HashMap<String, ()> = apps
            .iter()
            .filter(|app| app.running_output && !app.ignored && !app.pids.is_empty())
            .map(|app| (app.app_id.clone(), ()))
            .collect();
        self.taps.retain(|id, _| active_ids.contains_key(id));

        for app in apps.iter_mut() {
            if !app.running_output || app.ignored || app.pids.is_empty() {
                continue;
            }
            let effective_gain = if app.muted { 0.0 } else { app.volume };
            let needs_restart = self
                .taps
                .get(&app.app_id)
                .is_none_or(|tap| !tap.is_running() || tap.pids() != app.pids.as_slice());

            if needs_restart {
                self.taps.remove(&app.app_id);
                match macos::TapSession::start(
                    &app.pids,
                    &app.bundle_id,
                    effective_gain,
                    &self.active_eq,
                ) {
                    Ok(tap) => {
                        app.peak = tap.peak();
                        self.taps.insert(app.app_id.clone(), tap);
                    }
                    Err(error) => {
                        app.tap_error = Some(error);
                    }
                }
            } else if let Some(tap) = self.taps.get(&app.app_id) {
                tap.set_effective_gain(effective_gain);
                app.peak = tap.peak();
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn reconcile_taps(&mut self, _apps: &mut [AudioApp]) {}
}

fn discover_active_apps() -> Result<Vec<AudioApp>, String> {
    #[cfg(target_os = "macos")]
    {
        macos::list_audio_apps()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Vec::new())
    }
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDescriptor>, String> {
    #[cfg(target_os = "macos")]
    {
        macos::list_audio_devices()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Vec::new())
    }
}

pub fn open_privacy_settings(pane: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let target = match pane {
            "audio_capture" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            "microphone" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
            }
            other => return Err(format!("unknown privacy pane: {other}")),
        };
        std::process::Command::new("open")
            .arg(target)
            .status()
            .map_err(|error| error.to_string())?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pane;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub type DeviceWatcher = macos::DeviceWatcher;

#[cfg(not(target_os = "macos"))]
pub struct DeviceWatcher;

#[cfg(not(target_os = "macos"))]
impl DeviceWatcher {
    pub fn start(_on_change: impl Fn() + Send + 'static) -> Result<Self, String> {
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webkit_gpu_helper_groups_under_safari() {
        let raw = vec![RawProcessInfo {
            pid: 420,
            bundle_id: "com.apple.WebKit.GPU".to_string(),
            app_name: "com.apple.WebKit.GPU".to_string(),
            parent_bundle_id: "com.apple.Safari".to_string(),
            parent_app_name: "Safari".to_string(),
            running_output: true,
        }];

        let apps = group_processes(raw, 999);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].app_id, "com.apple.Safari");
        assert_eq!(apps[0].name, "Safari");
        assert_eq!(apps[0].pids, vec![420]);
        assert!(!apps[0].ignored);
    }

    #[test]
    fn duplicate_bundle_pids_merge_and_inactive_or_self_are_filtered() {
        let raw = vec![
            RawProcessInfo {
                pid: 100,
                bundle_id: "com.spotify.client".to_string(),
                app_name: "Spotify".to_string(),
                parent_bundle_id: String::new(),
                parent_app_name: String::new(),
                running_output: true,
            },
            RawProcessInfo {
                pid: 101,
                bundle_id: "com.spotify.client".to_string(),
                app_name: "Spotify Helper".to_string(),
                parent_bundle_id: String::new(),
                parent_app_name: String::new(),
                running_output: true,
            },
            RawProcessInfo {
                pid: 200,
                bundle_id: "com.apple.Music".to_string(),
                app_name: "Music".to_string(),
                parent_bundle_id: String::new(),
                parent_app_name: String::new(),
                running_output: false,
            },
            RawProcessInfo {
                pid: 999,
                bundle_id: "com.aulity.app".to_string(),
                app_name: "Aulity".to_string(),
                parent_bundle_id: String::new(),
                parent_app_name: String::new(),
                running_output: true,
            },
        ];

        let apps = group_processes(raw, 999);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Spotify");
        assert_eq!(apps[0].pids, vec![100, 101]);
    }

    #[test]
    fn default_ignore_list_flags_daws_and_calling_apps() {
        assert!(is_default_ignored("com.hnc.Discord"));
        assert!(is_default_ignored("com.rogueamoeba.AudioHijack"));
        assert!(is_default_ignored("com.ableton.live"));
        assert!(is_default_ignored("com.aulity.app"));
        assert!(!is_default_ignored("com.spotify.client"));
    }

    #[test]
    fn merge_prefs_applies_saved_values_and_keeps_silent_pinned_apps() {
        let active = vec![AudioApp {
            app_id: "com.spotify.client".to_string(),
            name: "Spotify".to_string(),
            bundle_id: "com.spotify.client".to_string(),
            pids: vec![100],
            running_output: true,
            volume: 1.0,
            muted: false,
            peak: 0.25,
            ignored: false,
            pinned: false,
            tap_error: None,
        }];
        let mut prefs = HashMap::new();
        prefs.insert(
            "com.spotify.client".to_string(),
            AppPref {
                app_id: "com.spotify.client".to_string(),
                name: "Spotify".to_string(),
                volume: 2.0,
                muted: true,
                ignored: false,
                pinned: false,
            },
        );
        prefs.insert(
            "com.apple.Music".to_string(),
            AppPref {
                app_id: "com.apple.Music".to_string(),
                name: "Music".to_string(),
                volume: 0.5,
                muted: false,
                ignored: false,
                pinned: true,
            },
        );

        let merged = merge_prefs(active, &prefs);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, "Music");
        assert!(!merged[0].running_output);
        assert!(merged[0].pinned);
        assert_eq!(merged[1].name, "Spotify");
        assert_eq!(merged[1].volume, clamp_app_volume(2.0));
        assert!(merged[1].muted);
    }

    #[test]
    fn mixer_safe_mode_and_volume_clamping_preserve_prefs() {
        let mut mixer = AppMixer::new(Vec::new(), EqProfile::default());
        let pref = mixer.set_volume("com.spotify.client", "Spotify", 99.0);
        assert_eq!(pref.volume, MAX_APP_VOLUME);

        mixer.set_safe_mode(true);
        assert!(mixer.safe_mode);
        let mute_pref = mixer.set_mute("com.spotify.client", "Spotify", true);
        assert!(mute_pref.muted);
        assert_eq!(mute_pref.volume, MAX_APP_VOLUME);
    }
}
