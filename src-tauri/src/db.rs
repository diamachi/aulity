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
                    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                );",
            )
            .map_err(|error| error.to_string())?;
        Ok(Self { connection })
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

    pub fn list_clips(&self) -> Result<Vec<StoredClip>, String> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name, path, gain, looping FROM clips ORDER BY id")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(StoredClip {
                    id: row.get::<_, i64>(0)? as u64,
                    name: row.get(1)?,
                    path: row.get(2)?,
                    gain: row.get(3)?,
                    looping: row.get::<_, i64>(4)? != 0,
                })
            })
            .map_err(|error| error.to_string())?;

        let mut clips = Vec::new();
        for row in rows {
            clips.push(row.map_err(|error| error.to_string())?);
        }
        Ok(clips)
    }

    pub fn remove_clip(&self, id: u64) -> Result<(), String> {
        self.connection
            .execute("DELETE FROM clips WHERE id = ?1", params![id as i64])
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
}
