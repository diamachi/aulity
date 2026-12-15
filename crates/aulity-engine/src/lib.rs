//! Shell-agnostic audio engine for Aulity.
//!
//! This crate deliberately has no Tauri dependency; the app shell is a thin IPC adapter.

pub mod decode;
pub mod eq;
pub mod format;
pub mod mic;
pub mod mixer;
pub mod player;
pub mod soundboard;
