//! SQLite persistence for the soundboard library.
//!
//! Only metadata lives here. Audio is decoded from the original file on demand, which keeps the
//! database small and makes a restore a metadata query plus a decode.

use std::path::Path;

use rusqlite::{Connection, params};

#[derive(Debug, Clone, PartialEq)]
pub struct StoredClip {
    pub id: u64,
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

#[derive(Debug, Clone, PartialEq)]
pub struct AppPref {
    pub app_id: String,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
    pub ignored: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredEqPreset {
    pub name: String,
    pub profile_json: String,
    pub raw_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceProfile {
    pub device_uid: String,
    pub name: String,
    pub transport: String,
    pub role: Option<String>,
    pub preferred_rate: Option<u32>,
    pub last_seen: String,
}

pub struct Database {
    connection: Connection,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let connection = Connection::open(path).map_err(|error| error.to_string())?;
        Self::new(connection)
    }

    #[cfg(test)]
    pub fn in_memory() -> Result<Self, String> {
        let connection = Connection::open_in_memory().map_err(|error| error.to_string())?;
        Self::new(connection)
    }

    fn new(connection: Connection) -> Result<Self, String> {
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS clips (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    path TEXT NOT NULL,
                    gain REAL NOT NULL DEFAULT 1.0,
                    looping INTEGER NOT NULL DEFAULT 0,
                    retrigger TEXT NOT NULL DEFAULT 'restart',
                    route TEXT NOT NULL DEFAULT 'both',
                    page INTEGER NOT NULL DEFAULT 0,
                    color TEXT NOT NULL DEFAULT '#2d6cdf',
                    hotkey TEXT,
                    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                );
                CREATE TABLE IF NOT EXISTS app_mixer_prefs (
                    app_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    volume REAL NOT NULL DEFAULT 1.0,
                    muted INTEGER NOT NULL DEFAULT 0,
                    ignored INTEGER NOT NULL DEFAULT 0,
                    pinned INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS app_settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS eq_presets (
                    name TEXT PRIMARY KEY,
                    profile_json TEXT NOT NULL,
                    raw_text TEXT
                );
                CREATE TABLE IF NOT EXISTS device_eq (
                    device_key TEXT PRIMARY KEY,
                    profile_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS device_profiles (
                    device_uid TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    transport TEXT NOT NULL,
                    role TEXT,
                    preferred_rate INTEGER,
                    last_seen TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                );",
            )
            .map_err(|error| error.to_string())?;
        Self::ensure_clip_columns(&connection)?;
        Ok(Self { connection })
    }

    fn ensure_clip_columns(connection: &Connection) -> Result<(), String> {
        let mut stmt = connection
            .prepare("PRAGMA table_info(clips)")
            .map_err(|error| error.to_string())?;
        let existing: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| error.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;

        let migrations = [
            ("retrigger", "TEXT NOT NULL DEFAULT 'restart'"),
            ("route", "TEXT NOT NULL DEFAULT 'both'"),
            ("page", "INTEGER NOT NULL DEFAULT 0"),
            ("color", "TEXT NOT NULL DEFAULT '#2d6cdf'"),
            ("hotkey", "TEXT"),
        ];
        for (column, definition) in migrations {
            if !existing.iter().any(|col| col == column) {
                connection
                    .execute(
                        &format!("ALTER TABLE clips ADD COLUMN {column} {definition}"),
                        [],
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    fn map_clip_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredClip> {
        Ok(StoredClip {
            id: row.get::<_, i64>(0)? as u64,
            name: row.get(1)?,
            path: row.get(2)?,
            gain: row.get(3)?,
            looping: row.get::<_, i64>(4)? != 0,
            retrigger: row.get(5)?,
            route: row.get(6)?,
            page: row.get::<_, i64>(7)?.max(0) as u32,
            color: row.get(8)?,
            hotkey: row.get(9)?,
        })
    }

    pub fn add_clip(&self, name: &str, path: &str) -> Result<u64, String> {
        self.connection
            .execute(
                "INSERT INTO clips (name, path) VALUES (?1, ?2)",
                params![name, path],
            )
            .map_err(|error| error.to_string())?;
        Ok(self.connection.last_insert_rowid() as u64)
    }

    pub fn get_clip(&self, id: u64) -> Result<StoredClip, String> {
        self.connection
            .query_row(
                "SELECT id, name, path, gain, looping, retrigger, route, page, color, hotkey
                 FROM clips WHERE id = ?1",
                params![id as i64],
                Self::map_clip_row,
            )
            .map_err(|error| error.to_string())
    }

    pub fn list_clips(&self) -> Result<Vec<StoredClip>, String> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, name, path, gain, looping, retrigger, route, page, color, hotkey
                 FROM clips ORDER BY id",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], Self::map_clip_row)
            .map_err(|error| error.to_string())?;

        let mut clips = Vec::new();
        for row in rows {
            clips.push(row.map_err(|error| error.to_string())?);
        }
        Ok(clips)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_clip_settings(
        &self,
        id: u64,
        name: &str,
        gain: f32,
        looping: bool,
        retrigger: &str,
        route: &str,
        page: u32,
        color: &str,
        hotkey: Option<&str>,
    ) -> Result<(), String> {
        self.connection
            .execute(
                "UPDATE clips SET
                    name = ?1,
                    gain = ?2,
                    looping = ?3,
                    retrigger = ?4,
                    route = ?5,
                    page = ?6,
                    color = ?7,
                    hotkey = ?8
                 WHERE id = ?9",
                params![
                    name,
                    gain,
                    i64::from(looping),
                    retrigger,
                    route,
                    page as i64,
                    color,
                    hotkey,
                    id as i64,
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn remove_clip(&self, id: u64) -> Result<(), String> {
        self.connection
            .execute("DELETE FROM clips WHERE id = ?1", params![id as i64])
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn list_app_prefs(&self) -> Result<Vec<AppPref>, String> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT app_id, name, volume, muted, ignored, pinned
                 FROM app_mixer_prefs ORDER BY app_id",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(AppPref {
                    app_id: row.get(0)?,
                    name: row.get(1)?,
                    volume: row.get(2)?,
                    muted: row.get::<_, i64>(3)? != 0,
                    ignored: row.get::<_, i64>(4)? != 0,
                    pinned: row.get::<_, i64>(5)? != 0,
                })
            })
            .map_err(|error| error.to_string())?;

        let mut prefs = Vec::new();
        for row in rows {
            prefs.push(row.map_err(|error| error.to_string())?);
        }
        Ok(prefs)
    }

    pub fn upsert_app_pref(&self, pref: &AppPref) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT INTO app_mixer_prefs (app_id, name, volume, muted, ignored, pinned)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(app_id) DO UPDATE SET
                     name = excluded.name,
                     volume = excluded.volume,
                     muted = excluded.muted,
                     ignored = excluded.ignored,
                     pinned = excluded.pinned",
                params![
                    pref.app_id,
                    pref.name,
                    pref.volume,
                    i64::from(pref.muted),
                    i64::from(pref.ignored),
                    i64::from(pref.pinned),
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT value FROM app_settings WHERE key = ?1")
            .map_err(|error| error.to_string())?;
        let mut rows = statement
            .query_map(params![key], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?;
        match rows.next() {
            Some(row) => row.map(Some).map_err(|error| error.to_string()),
            None => Ok(None),
        }
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn list_eq_presets(&self) -> Result<Vec<StoredEqPreset>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT name, profile_json, raw_text FROM eq_presets ORDER BY name")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(StoredEqPreset {
                    name: row.get(0)?,
                    profile_json: row.get(1)?,
                    raw_text: row.get(2)?,
                })
            })
            .map_err(|error| error.to_string())?;

        let mut presets = Vec::new();
        for row in rows {
            presets.push(row.map_err(|error| error.to_string())?);
        }
        Ok(presets)
    }

    pub fn upsert_eq_preset(
        &self,
        name: &str,
        profile_json: &str,
        raw_text: Option<&str>,
    ) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT INTO eq_presets (name, profile_json, raw_text) VALUES (?1, ?2, ?3)
                 ON CONFLICT(name) DO UPDATE SET
                     profile_json = excluded.profile_json,
                     raw_text = COALESCE(excluded.raw_text, eq_presets.raw_text)",
                params![name, profile_json, raw_text],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn delete_eq_preset(&self, name: &str) -> Result<(), String> {
        self.connection
            .execute("DELETE FROM eq_presets WHERE name = ?1", params![name])
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn get_device_eq(&self, device_key: &str) -> Result<Option<String>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT profile_json FROM device_eq WHERE device_key = ?1")
            .map_err(|error| error.to_string())?;
        let mut rows = statement
            .query_map(params![device_key], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?;
        match rows.next() {
            Some(row) => row.map(Some).map_err(|error| error.to_string()),
            None => Ok(None),
        }
    }

    pub fn set_device_eq(&self, device_key: &str, profile_json: &str) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT INTO device_eq (device_key, profile_json) VALUES (?1, ?2)
                 ON CONFLICT(device_key) DO UPDATE SET profile_json = excluded.profile_json",
                params![device_key, profile_json],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn upsert_device_profile(
        &self,
        device_uid: &str,
        name: &str,
        transport: &str,
        preferred_rate: Option<u32>,
    ) -> Result<(), String> {
        self.connection
            .execute(
                "INSERT INTO device_profiles (device_uid, name, transport, preferred_rate, last_seen)
                 VALUES (?1, ?2, ?3, ?4, CURRENT_TIMESTAMP)
                 ON CONFLICT(device_uid) DO UPDATE SET
                     name = excluded.name,
                     transport = excluded.transport,
                     preferred_rate = COALESCE(excluded.preferred_rate, device_profiles.preferred_rate),
                     last_seen = CURRENT_TIMESTAMP",
                params![
                    device_uid,
                    name,
                    transport,
                    preferred_rate.map(i64::from),
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn set_device_role(&self, device_uid: &str, role: Option<&str>) -> Result<(), String> {
        self.connection
            .execute(
                "UPDATE device_profiles SET role = ?1 WHERE device_uid = ?2",
                params![role, device_uid],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn list_device_profiles(&self) -> Result<Vec<DeviceProfile>, String> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT device_uid, name, transport, role, preferred_rate, last_seen
                 FROM device_profiles ORDER BY last_seen DESC, name",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(DeviceProfile {
                    device_uid: row.get(0)?,
                    name: row.get(1)?,
                    transport: row.get(2)?,
                    role: row.get(3)?,
                    preferred_rate: row.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u32),
                    last_seen: row.get(5)?,
                })
            })
            .map_err(|error| error.to_string())?;

        let mut profiles = Vec::new();
        for row in rows {
            profiles.push(row.map_err(|error| error.to_string())?);
        }
        Ok(profiles)
    }

    pub fn list_device_eq(&self) -> Result<Vec<(String, String)>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT device_key, profile_json FROM device_eq ORDER BY device_key")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|error| error.to_string())?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row.map_err(|error| error.to_string())?);
        }
        Ok(entries)
    }

    pub fn list_settings(&self) -> Result<Vec<(String, String)>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT key, value FROM app_settings ORDER BY key")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|error| error.to_string())?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row.map_err(|error| error.to_string())?);
        }
        Ok(entries)
    }

    pub fn insert_clip_with_settings(&self, clip: &StoredClip) -> Result<u64, String> {
        self.connection
            .execute(
                "INSERT INTO clips (name, path, gain, looping, retrigger, route, page, color, hotkey)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    clip.name,
                    clip.path,
                    clip.gain,
                    i64::from(clip.looping),
                    clip.retrigger,
                    clip.route,
                    clip.page as i64,
                    clip.color,
                    clip.hotkey,
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(self.connection.last_insert_rowid() as u64)
    }

    pub fn clear_all_data(&self) -> Result<(), String> {
        self.connection
            .execute_batch(
                "BEGIN;
                 DELETE FROM clips;
                 DELETE FROM app_mixer_prefs;
                 DELETE FROM eq_presets;
                 DELETE FROM device_eq;
                 DELETE FROM device_profiles;
                 DELETE FROM app_settings;
                 COMMIT;",
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_round_trip_through_the_database() {
        let db = Database::in_memory().unwrap();
        let first = db.add_clip("airhorn.wav", "/tmp/airhorn.wav").unwrap();
        let second = db.add_clip("rimshot.mp3", "/tmp/rimshot.mp3").unwrap();

        assert_ne!(first, second);
        let clips = db.list_clips().unwrap();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].name, "airhorn.wav");
        assert_eq!(clips[0].gain, 1.0);
        assert!(!clips[0].looping);
        assert_eq!(clips[1].path, "/tmp/rimshot.mp3");
    }

    #[test]
    fn removing_a_clip_deletes_only_that_row() {
        let db = Database::in_memory().unwrap();
        let first = db.add_clip("one.wav", "/tmp/one.wav").unwrap();
        let second = db.add_clip("two.wav", "/tmp/two.wav").unwrap();

        db.remove_clip(first).unwrap();
        let clips = db.list_clips().unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].id, second);
    }

    #[test]
    fn app_prefs_upsert_and_round_trip() {
        let db = Database::in_memory().unwrap();
        let initial = AppPref {
            app_id: "com.spotify.client".to_string(),
            name: "Spotify".to_string(),
            volume: 1.5,
            muted: false,
            ignored: false,
            pinned: true,
        };
        db.upsert_app_pref(&initial).unwrap();

        let updated = AppPref {
            volume: 0.4,
            muted: true,
            ..initial.clone()
        };
        db.upsert_app_pref(&updated).unwrap();

        let prefs = db.list_app_prefs().unwrap();
        assert_eq!(prefs, vec![updated]);
    }

    #[test]
    fn clip_settings_update_and_schema_migration_work() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE clips (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    path TEXT NOT NULL,
                    gain REAL NOT NULL DEFAULT 1.0,
                    looping INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO clips (name, path) VALUES ('legacy.wav', '/tmp/legacy.wav');",
            )
            .unwrap();

        let db = Database::new(connection).unwrap();
        let legacy = db.get_clip(1).unwrap();
        assert_eq!(legacy.retrigger, "restart");
        assert_eq!(legacy.route, "both");

        db.update_clip_settings(
            1,
            "Legacy Horn",
            0.75,
            true,
            "overlap",
            "virtual",
            2,
            "#ff5500",
            Some("CmdOrCtrl+Shift+1"),
        )
        .unwrap();

        let updated = db.get_clip(1).unwrap();
        assert_eq!(updated.name, "Legacy Horn");
        assert_eq!(updated.gain, 0.75);
        assert!(updated.looping);
        assert_eq!(updated.retrigger, "overlap");
        assert_eq!(updated.route, "virtual");
        assert_eq!(updated.page, 2);
        assert_eq!(updated.color, "#ff5500");
        assert_eq!(updated.hotkey.as_deref(), Some("CmdOrCtrl+Shift+1"));
    }

    #[test]
    fn app_settings_round_trip_and_overwrite() {
        let db = Database::in_memory().unwrap();
        assert_eq!(db.get_setting("soundboard_enabled").unwrap(), None);

        db.set_setting("soundboard_enabled", "false").unwrap();
        assert_eq!(
            db.get_setting("soundboard_enabled").unwrap().as_deref(),
            Some("false")
        );

        db.set_setting("soundboard_enabled", "true").unwrap();
        assert_eq!(
            db.get_setting("soundboard_enabled").unwrap().as_deref(),
            Some("true")
        );
    }

    #[test]
    fn eq_presets_and_device_eq_round_trip() {
        let db = Database::in_memory().unwrap();
        db.upsert_eq_preset("HD 650", "{\"name\":\"HD 650\"}", Some("Preamp: -4 dB"))
            .unwrap();
        let presets = db.list_eq_presets().unwrap();
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "HD 650");
        assert_eq!(presets[0].raw_text.as_deref(), Some("Preamp: -4 dB"));

        db.set_device_eq("MacBook Pro Speakers", "{\"name\":\"Warm\"}")
            .unwrap();
        assert_eq!(
            db.get_device_eq("MacBook Pro Speakers").unwrap().as_deref(),
            Some("{\"name\":\"Warm\"}")
        );

        db.delete_eq_preset("HD 650").unwrap();
        assert!(db.list_eq_presets().unwrap().is_empty());
    }

    #[test]
    fn device_profiles_upsert_and_role_update() {
        let db = Database::in_memory().unwrap();
        db.upsert_device_profile(
            "BuiltInSpeakerUID",
            "MacBook Pro Speakers",
            "built-in",
            Some(48_000),
        )
        .unwrap();
        db.set_device_role("BuiltInSpeakerUID", Some("monitor"))
            .unwrap();

        let profiles = db.list_device_profiles().unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].device_uid, "BuiltInSpeakerUID");
        assert_eq!(profiles[0].role.as_deref(), Some("monitor"));
        assert_eq!(profiles[0].preferred_rate, Some(48_000));
    }
}
