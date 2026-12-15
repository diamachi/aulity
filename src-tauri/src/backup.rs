//! Versioned JSON backup export, preview, and portable cross-platform import (`aulity-backup-v1.json`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::db::{AppPref, Database, StoredClip};

pub const BACKUP_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupClip {
    pub name: String,
    pub path: String,
    pub gain: f32,
    pub looping: bool,
    pub retrigger: String,
    pub route: String,
    pub page: u32,
    pub color: String,
    pub hotkey: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAppPref {
    pub app_id: String,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
    pub ignored: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupEqPreset {
    pub name: String,
    pub profile: serde_json::Value,
    pub raw_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupDeviceEq {
    pub device_key: String,
    pub profile: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupDeviceProfile {
    pub device_uid: String,
    pub name: String,
    pub transport: String,
    pub role: Option<String>,
    pub preferred_rate: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSetting {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupV1 {
    pub version: u32,
    pub clips: Vec<BackupClip>,
    pub app_mixer_prefs: Vec<BackupAppPref>,
    pub eq_presets: Vec<BackupEqPreset>,
    pub device_eq: Vec<BackupDeviceEq>,
    pub device_profiles: Vec<BackupDeviceProfile>,
    pub app_settings: Vec<BackupSetting>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPreview {
    pub version: u32,
    pub clips_count: usize,
    pub app_prefs_count: usize,
    pub eq_presets_count: usize,
    pub device_eq_count: usize,
    pub device_profiles_count: usize,
    pub settings_count: usize,
    pub skipped_devices: Vec<String>,
}

pub fn export_backup(db: &Database) -> Result<String, String> {
    let clips = db
        .list_clips()?
        .into_iter()
        .map(|c| BackupClip {
            name: c.name,
            path: c.path,
            gain: c.gain,
            looping: c.looping,
            retrigger: c.retrigger,
            route: c.route,
            page: c.page,
            color: c.color,
            hotkey: c.hotkey,
        })
        .collect();

    let app_mixer_prefs = db
        .list_app_prefs()?
        .into_iter()
        .map(|p| BackupAppPref {
            app_id: p.app_id,
            name: p.name,
            volume: p.volume,
            muted: p.muted,
            ignored: p.ignored,
            pinned: p.pinned,
        })
        .collect();

    let eq_presets = db
        .list_eq_presets()?
        .into_iter()
        .filter_map(|p| {
            serde_json::from_str(&p.profile_json)
                .ok()
                .map(|profile| BackupEqPreset {
                    name: p.name,
                    profile,
                    raw_text: p.raw_text,
                })
        })
        .collect();

    let device_eq = db
        .list_device_eq()?
        .into_iter()
        .filter_map(|(device_key, json)| {
            serde_json::from_str(&json)
                .ok()
                .map(|profile| BackupDeviceEq {
                    device_key,
                    profile,
                })
        })
        .collect();

    let device_profiles = db
        .list_device_profiles()?
        .into_iter()
        .map(|d| BackupDeviceProfile {
            device_uid: d.device_uid,
            name: d.name,
            transport: d.transport,
            role: d.role,
            preferred_rate: d.preferred_rate,
        })
        .collect();

    let app_settings = db
        .list_settings()?
        .into_iter()
        .map(|(key, value)| BackupSetting { key, value })
        .collect();

    let payload = BackupV1 {
        version: BACKUP_SCHEMA_VERSION,
        clips,
        app_mixer_prefs,
        eq_presets,
        device_eq,
        device_profiles,
        app_settings,
    };

    serde_json::to_string_pretty(&payload).map_err(|error| error.to_string())
}

pub fn parse_and_preview(
    json: &str,
    available_device_keys: &[String],
) -> Result<(BackupV1, BackupPreview), String> {
    let payload: BackupV1 =
        serde_json::from_str(json).map_err(|error| format!("invalid backup JSON: {error}"))?;
    if payload.version != BACKUP_SCHEMA_VERSION {
        return Err(format!(
            "unsupported backup version {} (expected {BACKUP_SCHEMA_VERSION})",
            payload.version
        ));
    }

    let known: HashSet<&str> = available_device_keys.iter().map(String::as_str).collect();
    let mut skipped_devices = Vec::new();
    let mut kept_device_eq = 0_usize;
    for entry in &payload.device_eq {
        if known.contains(entry.device_key.as_str()) {
            kept_device_eq += 1;
        } else {
            skipped_devices.push(entry.device_key.clone());
        }
    }

    let preview = BackupPreview {
        version: payload.version,
        clips_count: payload.clips.len(),
        app_prefs_count: payload.app_mixer_prefs.len(),
        eq_presets_count: payload.eq_presets.len(),
        device_eq_count: kept_device_eq,
        device_profiles_count: payload.device_profiles.len(),
        settings_count: payload.app_settings.len(),
        skipped_devices,
    };
    Ok((payload, preview))
}

pub fn apply_backup(
    db: &Database,
    json: &str,
    merge: bool,
    available_device_keys: &[String],
) -> Result<BackupPreview, String> {
    let (payload, preview) = parse_and_preview(json, available_device_keys)?;
    if !merge {
        db.clear_all_data()?;
    }

    let existing_paths: HashSet<String> = if merge {
        db.list_clips()?.into_iter().map(|c| c.path).collect()
    } else {
        HashSet::new()
    };

    for clip in payload.clips {
        if merge && existing_paths.contains(&clip.path) {
            continue;
        }
        db.insert_clip_with_settings(&StoredClip {
            id: 0,
            name: clip.name,
            path: clip.path,
            gain: clip.gain,
            looping: clip.looping,
            retrigger: clip.retrigger,
            route: clip.route,
            page: clip.page,
            color: clip.color,
            hotkey: clip.hotkey,
        })?;
    }

    for pref in payload.app_mixer_prefs {
        db.upsert_app_pref(&AppPref {
            app_id: pref.app_id,
            name: pref.name,
            volume: pref.volume,
            muted: pref.muted,
            ignored: pref.ignored,
            pinned: pref.pinned,
        })?;
    }

    for preset in payload.eq_presets {
        let profile_json = serde_json::to_string(&preset.profile).map_err(|e| e.to_string())?;
        db.upsert_eq_preset(&preset.name, &profile_json, preset.raw_text.as_deref())?;
    }

    let known: HashSet<&str> = available_device_keys.iter().map(String::as_str).collect();
    for entry in payload.device_eq {
        if !known.contains(entry.device_key.as_str()) {
            continue;
        }
        let profile_json = serde_json::to_string(&entry.profile).map_err(|e| e.to_string())?;
        db.set_device_eq(&entry.device_key, &profile_json)?;
    }

    for dev in payload.device_profiles {
        db.upsert_device_profile(
            &dev.device_uid,
            &dev.name,
            &dev.transport,
            dev.preferred_rate,
        )?;
        if dev.role.is_some() {
            db.set_device_role(&dev.device_uid, dev.role.as_deref())?;
        }
    }

    for setting in payload.app_settings {
        db.set_setting(&setting.key, &setting.value)?;
    }

    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_export_preview_merge_and_skip_missing_devices() {
        let src = Database::in_memory().unwrap();
        let clip_id = src.add_clip("horn.wav", "/tmp/horn.wav").unwrap();
        src.update_clip_settings(
            clip_id,
            "Airhorn",
            0.8,
            false,
            "overlap",
            "virtual",
            1,
            "#ff0000",
            Some("CmdOrCtrl+1"),
        )
        .unwrap();
        src.upsert_app_pref(&AppPref {
            app_id: "com.spotify.client".to_string(),
            name: "Spotify".to_string(),
            volume: 1.5,
            muted: false,
            ignored: false,
            pinned: true,
        })
        .unwrap();
        src.set_device_eq("PresentUID", "{\"name\":\"Warm\"}")
            .unwrap();
        src.set_device_eq("MissingOtherMacUID", "{\"name\":\"Flat\"}")
            .unwrap();
        src.set_setting("panic_hotkey", "CmdOrCtrl+Shift+X")
            .unwrap();

        let json = export_backup(&src).unwrap();
        let available = vec!["PresentUID".to_string()];

        let (_, preview) = parse_and_preview(&json, &available).unwrap();
        assert_eq!(preview.version, 1);
        assert_eq!(preview.clips_count, 1);
        assert_eq!(preview.device_eq_count, 1);
        assert_eq!(preview.skipped_devices, vec!["MissingOtherMacUID"]);

        let dst = Database::in_memory().unwrap();
        apply_backup(&dst, &json, false, &available).unwrap();
        assert_eq!(dst.list_clips().unwrap()[0].name, "Airhorn");
        assert!(dst.get_device_eq("PresentUID").unwrap().is_some());
        assert!(dst.get_device_eq("MissingOtherMacUID").unwrap().is_none());
        assert_eq!(
            dst.get_setting("panic_hotkey").unwrap().as_deref(),
            Some("CmdOrCtrl+Shift+X")
        );

        // Merging the same backup does not duplicate existing clip paths.
        apply_backup(&dst, &json, true, &available).unwrap();
        assert_eq!(dst.list_clips().unwrap().len(), 1);
    }

    #[test]
    fn backup_rejects_unknown_schema_version() {
        let json = r#"{"version":99,"clips":[],"appMixerPrefs":[],"eqPresets":[],"deviceEq":[],"deviceProfiles":[],"appSettings":[]}"#;
        assert!(parse_and_preview(json, &[]).is_err());
    }
}
